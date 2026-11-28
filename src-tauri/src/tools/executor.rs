//! Executing a tool call.
//!
//! Everything a model asks for arrives here as untrusted JSON and leaves as
//! text. Between those two points:
//!
//! * the tool name must be one we published, or the call is refused;
//! * every argument is validated locally — the provider's schema enforcement is
//!   a convenience, not a guarantee;
//! * a path is resolved through the vault boundary, never joined by hand;
//! * limits are clamped;
//! * the whole call runs under a timeout, so one slow tool cannot eat the
//!   answer's budget.
//!
//! A failure comes back as a *result the model can read*, not an error that
//! aborts the turn. "That note does not exist" is information it can act on;
//! a dropped turn is not.

use std::fmt::Write as _;
use std::future::Future;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Manager as _};

use crate::error::{AppError, Result};
use crate::speaker::attributed_transcript_label;
use crate::state::AppState;
use crate::stt::TranscriptSegment;
use crate::tools::spec::{ToolName, DEFAULT_LIMIT, MAX_LIMIT, MAX_QUERIES};

/// One request from a model.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    /// The provider's identifier for this call, echoed back with the result.
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

impl ToolCall {
    pub fn new(id: impl Into<String>, name: impl Into<String>, arguments: Value) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            arguments,
        }
    }
}

/// What the model gets back.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolOutcome {
    pub id: String,
    pub name: String,
    pub ok: bool,
    /// Rendered for the model to read.
    pub content: String,
    /// How many results, so the orchestrator can tell "nothing found" from
    /// "found things" without parsing prose.
    pub items: usize,
    pub elapsed_ms: u64,
    /// Backend-only exact authority carried into the Responses injection
    /// lease. Never serialized into model-visible tool output.
    #[serde(skip)]
    pub(crate) screen_artifact: Option<ScreenToolArtifact>,
}

#[derive(Debug, Clone)]
pub(crate) struct ScreenToolArtifact {
    pub frame: crate::vision::ScreenFrameMetadata,
    pub analysis_key: Option<crate::vision::AnalysisKey>,
}

impl ToolOutcome {
    fn failure(call: &ToolCall, message: String, began: Instant) -> Self {
        Self {
            id: call.id.clone(),
            name: call.name.clone(),
            ok: false,
            content: message,
            items: 0,
            elapsed_ms: began.elapsed().as_millis() as u64,
            screen_artifact: None,
        }
    }
}

/// Run one tool call.
///
/// Never returns `Err`: a refusal is something the model should read and react
/// to. Only a bug would abort the turn, and there are none to abort here.
pub async fn execute(app: &AppHandle, call: &ToolCall, timeout: Duration) -> ToolOutcome {
    let began = Instant::now();

    let Ok(name) = call.name.parse::<ToolName>() else {
        tracing::warn!(target: "tools", name = %call.name, "model asked for an unknown tool");
        return ToolOutcome::failure(
            call,
            format!(
                "There is no tool called `{}`. Available tools: {}.",
                call.name,
                ToolName::ALL
                    .iter()
                    .map(|tool| tool.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            began,
        );
    };

    if let Err(error) = name.validate_arguments(&call.arguments) {
        tracing::warn!(target: "tools", tool = name.as_str(), %error, "tool arguments rejected");
        return ToolOutcome::failure(call, error.to_string(), began);
    }

    if name.reads_vault()
        && !app
            .state::<AppState>()
            .config()
            .await
            .privacy
            .allow_vault_access
    {
        return ToolOutcome::failure(
            call,
            "Vault access is disabled by the current privacy settings.".to_owned(),
            began,
        );
    }

    if matches!(
        name,
        ToolName::GetCurrentScreenContext | ToolName::CaptureSelectedScreen
    ) {
        let Ok(outcome) =
            within_tool_timeout(timeout, execute_screen_tool(app, call, name, began)).await
        else {
            tracing::warn!(target: "tools", tool = name.as_str(), elapsed_ms = began.elapsed().as_millis() as u64, "screen tool call timed out");
            return ToolOutcome::failure(
                call,
                format!(
                    "`{name}` took longer than {}ms and was abandoned.",
                    timeout.as_millis()
                ),
                began,
            );
        };
        return outcome;
    }

    let handle = app.clone();
    let arguments = call.arguments.clone();

    // Tool work is file and SQLite reads, so it runs on a blocking thread; the
    // timeout means one slow tool cannot take the answer's budget with it.
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    let mut job = BlockingToolJob::spawn(move || {
        let _ = result_tx.send(dispatch(&handle, name, &arguments));
    });
    let outcome = tokio::time::timeout(timeout, result_rx).await;
    // Joining is deliberate even on timeout/cancellation: dropping a Tokio
    // JoinHandle would detach an already-started blocking filesystem/SQLite
    // read beyond the run lifecycle.
    let joined = job.join();

    let elapsed_ms = began.elapsed().as_millis() as u64;
    match outcome {
        Ok(Ok(Ok(rendered))) if joined.is_ok() => {
            if name.reads_vault()
                && !app
                    .state::<AppState>()
                    .config()
                    .await
                    .privacy
                    .allow_vault_access
            {
                return ToolOutcome::failure(
                    call,
                    "Vault access was revoked before the tool result could leave the application."
                        .to_owned(),
                    began,
                );
            }
            tracing::info!(
                target: "tools",
                tool = name.as_str(),
                items = rendered.items,
                elapsed_ms,
                "tool call complete"
            );
            ToolOutcome {
                id: call.id.clone(),
                name: call.name.clone(),
                ok: true,
                content: rendered.content,
                items: rendered.items,
                elapsed_ms,
                screen_artifact: None,
            }
        }
        Ok(Ok(Err(error))) if joined.is_ok() => {
            tracing::warn!(target: "tools", tool = name.as_str(), %error, "tool call failed");
            ToolOutcome::failure(call, safe_tool_error(name, &error), began)
        }
        Ok(Err(_) | Ok(_)) => {
            tracing::error!(target: "tools", tool = name.as_str(), "tool task panicked");
            ToolOutcome::failure(call, format!("`{name}` failed unexpectedly."), began)
        }
        Err(_) => {
            tracing::warn!(target: "tools", tool = name.as_str(), elapsed_ms, "tool call timed out");
            ToolOutcome::failure(
                call,
                format!(
                    "`{name}` took longer than {}ms and was abandoned.",
                    timeout.as_millis()
                ),
                began,
            )
        }
    }
}

struct BlockingToolJob {
    handle: Option<std::thread::JoinHandle<()>>,
}

impl BlockingToolJob {
    fn spawn(work: impl FnOnce() + Send + 'static) -> Self {
        Self {
            handle: Some(std::thread::spawn(work)),
        }
    }

    fn join(&mut self) -> std::thread::Result<()> {
        self.handle
            .take()
            .map_or(Ok(()), std::thread::JoinHandle::join)
    }
}

impl Drop for BlockingToolJob {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn safe_tool_error(name: ToolName, error: &AppError) -> String {
    tracing::debug!(target: "tools", tool = name.as_str(), %error, "redacted local tool error detail");
    match error {
        AppError::Validation(_) => format!("`{name}` rejected the requested input."),
        AppError::Cancelled(_) => format!("`{name}` lost current session authority."),
        _ => format!("`{name}` could not complete its bounded local read."),
    }
}

async fn within_tool_timeout<T>(
    timeout: Duration,
    future: impl Future<Output = T>,
) -> std::result::Result<T, tokio::time::error::Elapsed> {
    tokio::time::timeout(timeout, future).await
}

/// A rendered result, before it is wrapped in an outcome.
struct Rendered {
    content: String,
    items: usize,
}

impl Rendered {
    fn empty(message: &str) -> Self {
        Self {
            content: message.to_owned(),
            items: 0,
        }
    }
}

fn dispatch(app: &AppHandle, name: ToolName, arguments: &Value) -> Result<Rendered> {
    match name {
        ToolName::SearchVault => search_vault(app, arguments),
        ToolName::SearchVaultMulti => search_vault_multi(app, arguments),
        ToolName::GetNote => get_note(app, arguments),
        ToolName::GetNoteSection => get_note_section(app, arguments),
        ToolName::SearchSession => search_session(app, arguments),
        ToolName::GetRecentTurns => Ok(get_recent_turns(app, arguments)),
        ToolName::GetPreviousQuestions => Ok(get_previous_questions(app, arguments)),
        ToolName::GetCandidateProfile => get_candidate_profile(app),
        ToolName::GetProjectContext => get_project_context(app, arguments),
        ToolName::GetCurrentScreenContext | ToolName::CaptureSelectedScreen => Err(
            AppError::internal("screen tools must run through their async privacy gate"),
        ),
    }
}

// ---------------------------------------------------------------------------
// Argument extraction
// ---------------------------------------------------------------------------

/// A required string argument, non-empty after trimming.
fn required_string(arguments: &Value, key: &str) -> Result<String> {
    let value = arguments
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| {
            AppError::validation(format!(
                "`{key}` is required and must be a non-empty string"
            ))
        })?;
    Ok(value.to_owned())
}

/// A `limit`, clamped rather than rejected.
fn limit(arguments: &Value, key: &str) -> usize {
    arguments
        .get(key)
        .and_then(Value::as_u64)
        .map_or(DEFAULT_LIMIT, |value| (value as usize).clamp(1, MAX_LIMIT))
}

// ---------------------------------------------------------------------------
// Vault tools
// ---------------------------------------------------------------------------

fn search_vault(app: &AppHandle, arguments: &Value) -> Result<Rendered> {
    let query = required_string(arguments, "query")?;
    let count = limit(arguments, "limit");

    let state = app.state::<AppState>();
    let hits = state.vault.search_text(&query, count)?;

    if hits.is_empty() {
        return Ok(Rendered::empty(&format!(
            "No notes matched `{query}`. The vault may not cover this, or another wording may work better."
        )));
    }

    let mut content = format!("{} note sections matched `{query}`:\n", hits.len());
    for hit in &hits {
        content.push_str(&render_hit(hit));
    }

    Ok(Rendered {
        content,
        items: hits.len(),
    })
}

fn search_vault_multi(app: &AppHandle, arguments: &Value) -> Result<Rendered> {
    let queries: Vec<String> = arguments
        .get("queries")
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();

    if queries.is_empty() {
        return Err(AppError::validation(
            "`queries` is required and must contain at least one non-empty string",
        ));
    }

    let per_query = limit(arguments, "limit_per_query");
    let state = app.state::<AppState>();

    let mut content = String::new();
    let mut seen: Vec<String> = Vec::new();
    let mut items = 0;

    for query in queries.iter().take(MAX_QUERIES) {
        let hits = state.vault.search_text(query, per_query)?;
        let _ = write!(content, "\n`{query}` matched {}:\n", hits.len());

        for hit in hits {
            // The same section matching two phrasings is one piece of evidence,
            // not two, and repeating it would skew what the judge sees.
            if seen.contains(&hit.id) {
                continue;
            }
            seen.push(hit.id.clone());
            content.push_str(&render_hit(&hit));
            items += 1;
        }
    }

    if items == 0 {
        return Ok(Rendered::empty(
            "None of those phrasings matched anything in the vault.",
        ));
    }

    Ok(Rendered { content, items })
}

fn get_note(app: &AppHandle, arguments: &Value) -> Result<Rendered> {
    let path = required_string(arguments, "path")?;
    let state = app.state::<AppState>();

    // The model supplied this path. `resolve` is what stops it being anything
    // other than a note inside the vault.
    let root = state.vault.root()?;
    let absolute = root.resolve(&path)?;

    let content = std::fs::read_to_string(&absolute).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            AppError::validation(format!("There is no note at `{path}`."))
        } else {
            AppError::io(&absolute, error)
        }
    })?;

    Ok(Rendered {
        content: format!("`{path}`:\n\n{}", truncate(&content, 8_000)),
        items: 1,
    })
}

fn get_note_section(app: &AppHandle, arguments: &Value) -> Result<Rendered> {
    let path = required_string(arguments, "path")?;
    let heading = required_string(arguments, "heading")?;

    let state = app.state::<AppState>();
    let root = state.vault.root()?;
    let absolute = root.resolve(&path)?;

    let content = std::fs::read_to_string(&absolute)
        .map_err(|_| AppError::validation(format!("There is no note at `{path}`.")))?;

    let Some(section) = extract_section(&content, &heading) else {
        return Ok(Rendered::empty(&format!(
            "`{path}` has no section headed `{heading}`."
        )));
    };

    Ok(Rendered {
        content: format!("`{path}` > {heading}:\n\n{}", truncate(&section, 6_000)),
        items: 1,
    })
}

fn get_candidate_profile(app: &AppHandle) -> Result<Rendered> {
    // Convention over configuration: Obsidian users organise by folder, and the
    // plan's recommended layout puts these under `Profile/`.
    let state = app.state::<AppState>();
    let hits = state
        .vault
        .search_text("profile background experience role", 8)?;

    if hits.is_empty() {
        return Ok(Rendered::empty(
            "The vault has no profile notes yet. Answer from what has been said in the interview \
             instead, and do not invent a background.",
        ));
    }

    let mut content = String::from("Candidate profile, from their notes:\n");
    for hit in &hits {
        content.push_str(&render_hit(hit));
    }

    Ok(Rendered {
        content,
        items: hits.len(),
    })
}

fn get_project_context(app: &AppHandle, arguments: &Value) -> Result<Rendered> {
    let project = required_string(arguments, "project")?;
    let count = limit(arguments, "limit");

    let state = app.state::<AppState>();
    let hits = state.vault.search_text(&project, count)?;

    if hits.is_empty() {
        return Ok(Rendered::empty(&format!(
            "The vault says nothing about `{project}`. Do not describe it as the candidate's work."
        )));
    }

    let mut content = format!("What the notes say about `{project}`:\n");
    for hit in &hits {
        content.push_str(&render_hit(hit));
    }

    Ok(Rendered {
        content,
        items: hits.len(),
    })
}

// ---------------------------------------------------------------------------
// Session tools
// ---------------------------------------------------------------------------

fn search_session(app: &AppHandle, arguments: &Value) -> Result<Rendered> {
    let query = required_string(arguments, "query")?;
    let count = limit(arguments, "limit");

    let state = app.state::<AppState>();
    let needle = query.to_lowercase();

    // The session is small enough that scanning it beats indexing it, and a
    // substring match over an hour of talk is honest about what it found.
    let matches: Vec<_> = state
        .transcription
        .recent(500)
        .into_iter()
        .filter(|segment| segment.text.to_lowercase().contains(&needle))
        .rev()
        .take(count)
        .collect();

    if matches.is_empty() {
        return Ok(Rendered::empty(&format!(
            "Nothing said so far in this interview mentions `{query}`."
        )));
    }

    let mut content = format!("Earlier in this interview, about `{query}`:\n");
    for segment in matches.iter().rev() {
        let _ = writeln!(content, "- [{}] {}", speaker(segment), segment.text.trim());
    }

    Ok(Rendered {
        content,
        items: matches.len(),
    })
}

fn get_recent_turns(app: &AppHandle, arguments: &Value) -> Rendered {
    let count = limit(arguments, "limit");
    let state = app.state::<AppState>();
    let segments = state.transcription.recent(count);

    if segments.is_empty() {
        return Rendered::empty("Nothing has been said yet.");
    }

    let mut content = String::from("Most recent turns:\n");
    for segment in &segments {
        let _ = writeln!(content, "- [{}] {}", speaker(segment), segment.text.trim());
    }

    Rendered {
        content,
        items: segments.len(),
    }
}

fn get_previous_questions(app: &AppHandle, arguments: &Value) -> Rendered {
    let count = limit(arguments, "limit");
    let state = app.state::<AppState>();

    // Question identity is semantic model output, not punctuation. This keeps
    // follow-ups and questions without a literal '?' available in long
    // sessions while excluding interviewer statements that happen to contain
    // punctuation.
    let current_revision = state
        .conversation
        .latest()
        .map_or(u64::MAX, |reading| reading.question_revision);
    let questions = state
        .conversation
        .semantic_questions_before(current_revision, count);

    if questions.is_empty() {
        return Rendered::empty("No questions have been asked yet in this interview.");
    }

    let mut content = String::from("Questions asked so far, oldest first:\n");
    for question in &questions {
        let _ = writeln!(
            content,
            "- [revision {}] {}",
            question.question_revision,
            question.question.trim()
        );
    }

    Rendered {
        content,
        items: questions.len(),
    }
}

async fn execute_screen_tool(
    app: &AppHandle,
    call: &ToolCall,
    name: ToolName,
    began: Instant,
) -> ToolOutcome {
    if let Err(error) = require_empty_object(&call.arguments) {
        return ToolOutcome::failure(call, error.to_string(), began);
    }

    let state = app.state::<AppState>();
    let config = state.config().await;
    if !config.privacy.allow_screen_capture {
        return ToolOutcome::failure(
            call,
            "Screen capture is disabled by the privacy settings.".to_owned(),
            began,
        );
    }
    if !config.features.vision {
        return ToolOutcome::failure(call, "Screen understanding is disabled.".to_owned(), began);
    }
    if !state.conversation.is_running().await {
        return ToolOutcome::failure(
            call,
            "No interview conversation is active; the screen cache is session-scoped.".to_owned(),
            began,
        );
    }

    let rendered = match name {
        ToolName::GetCurrentScreenContext => render_screen_context(&state).await,
        ToolName::CaptureSelectedScreen => {
            match crate::vision::cache::refresh_selected_screen(app).await {
                Ok(capture)
                    if capture.context.as_ref().is_none_or(|context| {
                        // Fast check before the async final authority read.
                        state.screen_context.context_authority_is_current(context)
                    }) =>
                {
                    if let Some(context) = capture.context.as_ref() {
                        if !crate::vision::cache::validate_context_authority(&state, context).await
                        {
                            return ToolOutcome::failure(
                                call,
                                "Screen context authority changed before the tool result was returned."
                                    .to_owned(),
                                began,
                            );
                        }
                    }
                    let status = if capture.changed {
                        "Captured an exact refreshed frame"
                    } else {
                        "Captured an exact frame matching the cached pixels"
                    };
                    let analysis = capture.context.as_ref().map_or_else(
                        || {
                            " No screen analysis was requested by the current understanding."
                                .to_owned()
                        },
                        |context| {
                            format!(
                                " Matching analysis for question revision {} at {} fidelity:\n\n{}",
                                context.key.question_revision,
                                context.key.fidelity,
                                context.analysis.describe(),
                            )
                        },
                    );
                    let artifact = ScreenToolArtifact {
                        frame: capture.frame.clone(),
                        analysis_key: capture.context.as_ref().map(|context| context.key.clone()),
                    };
                    Ok((
                        Rendered {
                            content: format!(
                                "{status} on `{}` ({}x{}, hash {}, age {}ms). No pixels are returned.{analysis}",
                                capture.frame.display,
                                capture.frame.width,
                                capture.frame.height,
                                capture.frame.frame_hash,
                                capture.frame.age_ms,
                            ),
                            items: usize::from(capture.context.is_some()),
                        },
                        Some(artifact),
                    ))
                }
                Ok(_) => Err(AppError::validation(
                    "screen context authority changed before the tool result was returned",
                )),
                Err(error) => Err(error),
            }
        }
        _ => unreachable!("only screen tools are routed here"),
    };

    match rendered {
        Ok((rendered, screen_artifact)) => ToolOutcome {
            id: call.id.clone(),
            name: call.name.clone(),
            ok: true,
            content: rendered.content,
            items: rendered.items,
            elapsed_ms: began.elapsed().as_millis() as u64,
            screen_artifact,
        },
        Err(error) => ToolOutcome::failure(call, error.to_string(), began),
    }
}

async fn render_screen_context(state: &AppState) -> Result<(Rendered, Option<ScreenToolArtifact>)> {
    let Some(reading) = state.conversation.latest() else {
        return Ok((
            Rendered::empty(
                "No current conversation understanding exists, so no screen analysis is current.",
            ),
            None,
        ));
    };
    if !reading.state.needs_screen {
        return Ok((
            Rendered::empty(
                "The current understanding does not require screen context; no image was sent for analysis.",
            ),
            None,
        ));
    }
    let config = state.config().await;
    if !config.features.vision || !config.privacy.allow_screen_capture {
        return Err(AppError::validation("screen capture is disabled"));
    }
    let selected_display = config.overlay.ticker.display.as_deref();
    if let Some(context) = state.screen_context.context_on_selected_display(
        reading.question_revision,
        reading.state.screen_fidelity,
        selected_display,
    ) {
        if !crate::vision::cache::validate_context_authority(state, &context).await {
            return Err(AppError::validation(
                "screen context authority changed before the tool result was returned",
            ));
        }
        let artifact = ScreenToolArtifact {
            frame: context.frame.clone(),
            analysis_key: Some(context.key.clone()),
        };
        return Ok((
            Rendered {
                content: format!(
                    "Current screen analysis (display `{}`, frame {}, age {}ms, fidelity {}):\n\n{}",
                    context.frame.display,
                    context.frame.frame_hash,
                    context.frame.age_ms,
                    context.key.fidelity,
                    context.analysis.describe(),
                ),
                items: 1,
            },
            Some(artifact),
        ));
    }

    if let Some(frame) = state
        .screen_context
        .latest_metadata_on_selected_display(selected_display)
    {
        return Ok((
            Rendered::empty(&format!(
                "A fresh local frame exists on `{}` (hash {}, age {}ms), but no validated analysis is ready for question revision {} at {} fidelity yet.",
                frame.display,
                frame.frame_hash,
                frame.age_ms,
                reading.question_revision,
                reading.state.screen_fidelity,
            )),
            Some(ScreenToolArtifact {
                frame,
                analysis_key: None,
            }),
        ));
    }
    Ok((
        Rendered::empty("No fresh frame is available in the session screen cache."),
        None,
    ))
}

fn require_empty_object(arguments: &Value) -> Result<()> {
    match arguments.as_object() {
        Some(object) if object.is_empty() => Ok(()),
        Some(_) => Err(AppError::validation(
            "this screen tool accepts no arguments or extra fields",
        )),
        None => Err(AppError::validation(
            "screen tool arguments must be an empty JSON object",
        )),
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

fn render_hit(hit: &crate::vault::ScoredChunk) -> String {
    let trail = if hit.heading_path.is_empty() {
        String::new()
    } else {
        format!(" > {}", hit.heading_path.join(" > "))
    };

    format!(
        "\n--- `{}`{trail}\n{}\n",
        hit.path,
        truncate(hit.text.trim(), 1_200)
    )
}

fn speaker(segment: &TranscriptSegment) -> String {
    attributed_transcript_label(
        segment.source,
        segment.speaker.as_ref(),
        crate::audio::AudioSource::System,
    )
}

/// Pull one section out of a note, from its heading to the next heading of the
/// same or higher level.
fn extract_section(content: &str, heading: &str) -> Option<String> {
    let wanted = heading.trim().to_lowercase();
    let mut collecting: Option<usize> = None;
    let mut section = String::new();

    for line in content.lines() {
        let trimmed = line.trim_start();
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        let is_heading = (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ');

        if let Some(level) = collecting {
            // A heading at the same or higher level ends the section.
            if is_heading && hashes <= level {
                break;
            }
            section.push_str(line);
            section.push('\n');
            continue;
        }

        if is_heading && trimmed[hashes..].trim().to_lowercase() == wanted {
            collecting = Some(hashes);
            section.push_str(line);
            section.push('\n');
        }
    }

    let trimmed = section.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push_str("\n…(truncated)");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn screen_tool_timeout_wrapper_abandons_slow_work() {
        let result = within_tool_timeout(Duration::from_millis(1), async {
            std::future::pending::<()>().await;
        })
        .await;
        assert!(result.is_err());
    }

    #[test]
    fn a_missing_required_argument_is_reported_clearly() {
        let error = required_string(&json!({}), "query").expect_err("required");
        assert!(error.to_string().contains("`query` is required"));
    }

    #[test]
    fn a_blank_argument_counts_as_missing() {
        assert!(required_string(&json!({ "query": "   " }), "query").is_err());
        assert!(required_string(&json!({ "query": "" }), "query").is_err());
    }

    #[test]
    fn a_non_string_argument_is_refused_rather_than_coerced() {
        assert!(required_string(&json!({ "query": 42 }), "query").is_err());
        assert!(required_string(&json!({ "query": ["a"] }), "query").is_err());
    }

    #[test]
    fn a_present_argument_comes_back_trimmed() {
        assert_eq!(
            required_string(&json!({ "query": "  retry semantics " }), "query").expect("ok"),
            "retry semantics"
        );
    }

    #[test]
    fn an_absent_limit_falls_back_to_the_default() {
        assert_eq!(limit(&json!({}), "limit"), DEFAULT_LIMIT);
    }

    #[test]
    fn an_oversized_limit_is_clamped_rather_than_refused() {
        // A model asking for a thousand results misjudged; failing the call
        // would cost an interview turn for nothing.
        assert_eq!(limit(&json!({ "limit": 1000 }), "limit"), MAX_LIMIT);
        assert_eq!(limit(&json!({ "limit": 0 }), "limit"), 1);
    }

    #[test]
    fn a_nonsense_limit_falls_back_to_the_default() {
        assert_eq!(limit(&json!({ "limit": "lots" }), "limit"), DEFAULT_LIMIT);
        assert_eq!(limit(&json!({ "limit": -5 }), "limit"), DEFAULT_LIMIT);
    }

    #[test]
    fn a_section_runs_to_the_next_heading_of_the_same_level() {
        let note =
            "# Note\n\n## Wanted\n\nThe body of the wanted section.\n\n## Other\n\nNot this.\n";
        let section = extract_section(note, "Wanted").expect("found");

        assert!(section.contains("The body of the wanted section."));
        assert!(!section.contains("Not this."));
    }

    #[test]
    fn a_section_keeps_its_subsections() {
        let note = "## Wanted\n\nIntro.\n\n### Detail\n\nA nested part.\n\n## Other\n\nNo.\n";
        let section = extract_section(note, "Wanted").expect("found");

        assert!(
            section.contains("A nested part."),
            "subsections belong to it"
        );
        assert!(!section.contains("No."));
    }

    #[test]
    fn a_heading_is_matched_regardless_of_case_and_spacing() {
        let note = "## Rollout Plan\n\nContent.\n";
        assert!(extract_section(note, "  rollout plan ").is_some());
    }

    #[test]
    fn a_missing_heading_returns_nothing_rather_than_the_whole_note() {
        let note = "## Present\n\nContent.\n";
        assert!(extract_section(note, "Absent").is_none());
    }

    #[test]
    fn a_section_that_runs_to_the_end_of_the_note_is_still_returned() {
        let note = "## First\n\nA.\n\n## Last\n\nThe final section.\n";
        let section = extract_section(note, "Last").expect("found");
        assert!(section.contains("The final section."));
    }

    #[test]
    fn truncation_marks_where_it_cut() {
        assert_eq!(truncate("short", 10), "short");
        let long = truncate(&"x".repeat(50), 10);
        assert!(long.ends_with("(truncated)"));
        assert!(long.starts_with("xxxxxxxxxx"));
    }

    #[test]
    fn the_speaker_label_matches_the_conversation_engine() {
        // Two different labels for the same source would confuse the model.
        let segment = |source| TranscriptSegment {
            id: 1,
            source,
            text: "text".to_owned(),
            started_at_ms: 0,
            ended_at_ms: 1,
            speaker: None,
            overlap_group: None,
            attribution_pending: false,
            attribution_revision: crate::speaker::AttributionRevision::default(),
        };

        assert_eq!(
            speaker(&segment(crate::audio::AudioSource::System)),
            "interviewer"
        );
        assert_eq!(
            speaker(&segment(crate::audio::AudioSource::Microphone)),
            "candidate"
        );
    }

    #[test]
    fn screen_tools_reject_extra_or_non_object_arguments() {
        assert!(require_empty_object(&json!({})).is_ok());
        assert!(require_empty_object(&json!({ "display": "secret" })).is_err());
        assert!(require_empty_object(&json!(null)).is_err());
    }
}
