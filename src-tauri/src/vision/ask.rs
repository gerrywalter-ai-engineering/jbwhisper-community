//! Asking about something the person shows, rather than something said.
//!
//! ```text
//!   screenshot button ─► every monitor ─┐
//!                                       ├─► one vision request ─► question ─► answer pipeline
//!   paste / drop / pick ─► attachment ──┘        (text skips it)
//! ```
//!
//! Two ways in, one way out. The screenshot button captures every attached
//! monitor and reads them in a single request; the ticker's input takes typed
//! text, a pasted image, or a dropped image, PDF or text file. Either way the
//! result is a question with context attached, answered through the normal
//! pipeline (retrieval, the candidate's notes, compliance, streaming, the
//! diagram) as a new block in the Answer window.
//!
//! The context outlives the answer. It is remembered for the rest of the
//! session, so "and how would you test it?" asked aloud a minute later is
//! answered against the same screen or file.
//!
//! Why the old button produced nothing: it armed a capture for the *spoken*
//! question and re-answered that question if one existed. Pressed with no
//! question asked — the usual case, "look at this" — there was nothing to
//! attach the reading to and the analysis sat in a cache unused. It also only
//! ever captured the ticker's display.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter as _, Manager as _};

use crate::answer::engine::{AnswerError, AnswerStarted, AnswerVariant};
use crate::context::{EvidenceSource, PackedEvidence};
use crate::error::{AppError, Result};
use crate::retrieval::AnswerMode;
use crate::state::AppState;
use crate::vision::analysis::{self, LabelledImage, ScreenAnalysis};
use crate::vision::attachment::{self, AttachmentInput, AttachmentKind, LoadedAttachment};
use crate::vision::displays::{self, PlannedScreen};

/// Answer versions for these runs start here.
///
/// The supervisor numbers its runs from one and the Answer window keys blocks
/// by version, so sharing that sequence would let a spoken answer replace an
/// attached one in place. Far above anything the supervisor reaches, and still
/// inside what JavaScript represents exactly.
pub const ATTACHED_VERSION_BASE: u64 = 1 << 50;

static NEXT_ATTACHED_VERSION: AtomicU64 = AtomicU64::new(0);

/// Evidence ids for context read off the screens. Dropped from an answer when
/// screen capture is switched off, like every other screen-derived text.
pub const SCREEN_EVIDENCE_PREFIX: &str = "attached_screen_";
/// Evidence ids for files and pastes the person handed over. Not screen
/// capture, so the screen-capture switch does not remove them.
pub const UPLOADED_EVIDENCE_PREFIX: &str = "attached_file_";

/// How many attachments a session keeps for follow-up questions.
pub const REMEMBERED_ATTACHMENTS: usize = 3;
/// How much of an older attachment a follow-up carries. The newest is carried
/// in full (up to [`attachment::MAX_CONTEXT_CHARS`]).
pub const FOLLOW_UP_CHARS: usize = 4_000;

/// The longest the whole answer may take before it is abandoned.
const ANSWER_DEADLINE: Duration = Duration::from_secs(90);

/// The next version for an attached answer.
pub fn next_answer_version() -> u64 {
    ATTACHED_VERSION_BASE + NEXT_ATTACHED_VERSION.fetch_add(1, Ordering::SeqCst) + 1
}

/// Whether an evidence id belongs to something the person attached.
pub fn is_uploaded_evidence(id: &str) -> bool {
    id.starts_with(UPLOADED_EVIDENCE_PREFIX)
}

/// Where a piece of attached context came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextOrigin {
    Screens,
    Image,
    Pdf,
    Text,
}

impl ContextOrigin {
    pub const fn from_kind(kind: AttachmentKind) -> Self {
        match kind {
            AttachmentKind::Image => Self::Image,
            AttachmentKind::Pdf => Self::Pdf,
            AttachmentKind::Text => Self::Text,
        }
    }

    /// Whether this came off the screens, and so is governed by the
    /// screen-capture permission.
    pub const fn is_screen(self) -> bool {
        matches!(self, Self::Screens)
    }
}

/// Context attached to a question, kept for the session.
#[derive(Debug, Clone, PartialEq)]
pub struct AttachedContext {
    pub id: u64,
    pub origin: ContextOrigin,
    /// "screens 01–02", "image `diagram.png`", "PDF `task.pdf`".
    pub label: String,
    pub text: String,
    /// The vision reading said answering well means writing code.
    pub requires_code: bool,
}

impl AttachedContext {
    /// The evidence item the answer package carries.
    pub fn evidence(&self, max_chars: usize) -> PackedEvidence {
        let prefix = if self.origin.is_screen() {
            SCREEN_EVIDENCE_PREFIX
        } else {
            UPLOADED_EVIDENCE_PREFIX
        };
        let (text, _) = attachment::cap_chars(&self.text, max_chars);
        PackedEvidence {
            id: format!("{prefix}{}", self.id),
            source: EvidenceSource::Screen,
            origin: format!("shared by the candidate: {}", self.label),
            text,
            supports_personal_claim: false,
        }
    }
}

/// Evidence for a set of remembered attachments, oldest first. The newest is
/// carried in full; older ones are shortened so three of them cannot crowd out
/// the candidate's notes.
pub fn evidence_for(items: &[AttachedContext]) -> Vec<PackedEvidence> {
    let newest = items.len().saturating_sub(1);
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            item.evidence(if index == newest {
                attachment::MAX_CONTEXT_CHARS
            } else {
                FOLLOW_UP_CHARS
            })
        })
        .collect()
}

/// What this session has been shown, for follow-up questions.
///
/// Scoped to the interview session: a new session starts empty, so a task
/// from the last interview never leaks into the next one's answers.
#[derive(Debug, Default)]
pub struct AttachmentMemory {
    inner: Mutex<MemoryInner>,
}

#[derive(Debug, Default)]
struct MemoryInner {
    session: Option<String>,
    items: VecDeque<AttachedContext>,
}

impl AttachmentMemory {
    pub fn remember(&self, session: Option<String>, item: AttachedContext) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.session != session {
            inner.items.clear();
            inner.session = session;
        }
        inner.items.push_back(item);
        while inner.items.len() > REMEMBERED_ATTACHMENTS {
            inner.items.pop_front();
        }
    }

    /// Attachments for this session, oldest first. Another session's are
    /// never returned.
    pub fn recent(&self, session: Option<&str>) -> Vec<AttachedContext> {
        let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.session.as_deref() != session {
            return Vec::new();
        }
        inner.items.iter().cloned().collect()
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.items.clear();
        inner.session = None;
    }
}

/// The key the conversation store uses for this session, so both agree on
/// what "the same session" means.
pub async fn session_key(state: &AppState) -> Option<String> {
    state.session.read().await.as_ref().map(|session| {
        blake3::hash(session.path().to_string_lossy().as_bytes())
            .to_hex()
            .to_string()
    })
}

/// The evidence the answer package should carry for this session's attachments.
pub async fn session_evidence(app: &AppHandle) -> Vec<PackedEvidence> {
    let Some(memory) = app.try_state::<AttachmentMemory>() else {
        return Vec::new();
    };
    let state = app.state::<AppState>();
    let key = session_key(&state).await;
    evidence_for(&memory.recent(key.as_deref()))
}

/// The answer mode an attached question is answered in.
///
/// Code wanted means coding, whatever retrieval chose. Screens and images are
/// about what is visible. A file keeps retrieval's choice when retrieval found
/// a reason to weave in the candidate's notes ("how do I fit this job
/// description?"), and is otherwise answered from the file.
pub fn attached_answer_mode(
    retrieved: AnswerMode,
    origin: Option<ContextOrigin>,
    requires_code: bool,
) -> AnswerMode {
    if requires_code {
        return AnswerMode::Coding;
    }
    match origin {
        None => retrieved,
        Some(ContextOrigin::Screens | ContextOrigin::Image) => AnswerMode::ScreenDominant,
        Some(ContextOrigin::Pdf | ContextOrigin::Text) => match retrieved {
            AnswerMode::ModelOnly => AnswerMode::ScreenDominant,
            other => other,
        },
    }
}

/// Whether a reading found a new problem statement: a task to solve rather
/// than something about the question already being asked.
pub fn is_new_task(analysis: &ScreenAnalysis) -> bool {
    analysis
        .task
        .as_deref()
        .is_some_and(|task| !task.trim().is_empty())
}

/// Shorten for a question headline.
fn headline(text: &str, limit: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= limit {
        flat
    } else {
        format!(
            "{}…",
            flat.chars().take(limit).collect::<String>().trim_end()
        )
    }
}

/// The question an attached reading is answered as, naming what was seen.
///
/// The task on screen when there is one, otherwise the visible problem,
/// otherwise what the screens are. A spoken question, when one is current,
/// leads — it is what the interviewer actually asked — with the screens named
/// after it.
pub fn reading_question(analysis: &ScreenAnalysis, subject: &str, typed: Option<&str>) -> String {
    let present = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| headline(value, 160))
    };
    let (verb, seen) = if let Some(task) = present(&analysis.task) {
        ("Solve", format!("the task on {subject}: {task}"))
    } else if let Some(problem) = present(&analysis.problem) {
        (
            "Explain and fix",
            format!("the problem on {subject}: {problem}"),
        )
    } else {
        (
            "Explain",
            format!(
                "what is on {subject} ({})",
                headline(&analysis.screen_type, 120)
            ),
        )
    };
    match typed {
        Some(typed) => format!("{} — about {seen}", typed.trim()),
        None => format!("{verb} {seen}"),
    }
}

/// The question for a text attachment when nothing was typed: its first line,
/// so the Answer window says what the file was about. No model call.
pub fn text_question(kind: AttachmentKind, name: &str, text: &str, typed: Option<&str>) -> String {
    if let Some(typed) = typed {
        return typed.to_owned();
    }
    let what = match kind {
        AttachmentKind::Pdf => "PDF",
        _ => "text",
    };
    match attachment::first_line(text, 120) {
        Some(line) => format!("Answer the attached {what} `{name}`: {line}"),
        None => format!("Answer what the attached {what} `{name}` asks"),
    }
}

/// The label for a set of captured screens: "screen 01", "screens 01–02".
pub fn screens_label(screens: &[PlannedScreen]) -> String {
    match screens {
        [] => "the screen".to_owned(),
        [only] => only.label.clone(),
        [first, .., last] => format!(
            "screens {}–{}",
            first.label.trim_start_matches("screen "),
            last.label.trim_start_matches("screen ")
        ),
    }
}

/// What the overlay is told back.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AskOutcome {
    /// The Answer window block this question streams into.
    pub version: u64,
    pub question: String,
    pub origin: Option<ContextOrigin>,
    /// What was attached, in words.
    pub label: Option<String>,
    /// The screens captured, for the screenshot button.
    pub screens: Vec<PlannedScreen>,
    /// Whether long text had to be cut to fit.
    pub truncated: bool,
}

/// What the ticker's input submits.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskRequest {
    #[serde(default)]
    pub question: Option<String>,
    #[serde(default)]
    pub attachment: Option<AttachmentInput>,
}

/// Generated assistance must be allowed before anything is read or sent:
/// a session that may not answer must not upload a screen it cannot use.
async fn require_assistance(app: &AppHandle) -> Result<()> {
    // Pressed outside any session, the button is the person asking for help
    // with what is on their own screens: a Practice session, which authorises
    // itself because nobody else is in it. A session already running keeps
    // its own authorisation and rules (a Restricted Live stays restricted).
    // Without this, a live test pressed it and got "This session has no
    // interview authorisation", every time.
    if needs_practice_session(app.state::<AppState>().compliance_session().await.is_some()) {
        crate::compliance::session::ensure_mode_authorization(
            app,
            crate::compliance::InterviewMode::Practice,
        )
        .await?;
    }
    if crate::compliance::ComplianceGate::permits_any_assistance(app).await {
        return Ok(());
    }
    // Audited, and it carries the reason.
    crate::compliance::ComplianceGate::require(app, crate::compliance::Capability::LiveAnswer)
        .await
        .map(|_| ())
        .map_err(|error| AppError::validation(format!("Answering is blocked: {error}")))
}

/// Whether an ask from the overlay starts a Practice session of its own: only
/// when no session is running.
const fn needs_practice_session(session_running: bool) -> bool {
    !session_running
}

/// The compliance provenance a vision request goes out under.
async fn screen_admission(app: &AppHandle) -> Result<crate::privacy::ComplianceProvenance> {
    let decision = crate::compliance::ComplianceGate::require(
        app,
        crate::compliance::Capability::ScreenAnalysis,
    )
    .await
    .map_err(|error| AppError::validation(format!("Reading the screens is blocked: {error}")))?;
    let state = app.state::<AppState>();
    Ok(decision.provenance(
        state
            .compliance_session()
            .await
            .map(|authorization| authorization.session_id),
    ))
}

/// The screenshot button: every monitor, one reading, one answer.
/// What Agent 02 is told to say for a screenshot: the prepared answer, in the
/// candidate's voice, never the task read back or asked again.
pub fn screen_answer_to_say(answer: &str) -> String {
    format!(
        "Answer now, as the candidate, in the first person. Say this prepared answer naturally \
         and in full, starting straight with the answer itself; do not read the question out and \
         do not ask it back. Explain any code by what it does instead of reading it. Never say \
         what you see and never mention a screen, a screenshot, a prompt or a task:\n\n{}",
        crate::answer::prompt::without_screen_opener(answer)
    )
}

pub async fn ask_about_screens(app: &AppHandle) -> Result<AskOutcome> {
    require_assistance(app).await?;
    // Feature switch, privacy switch and session authorisation, in that order,
    // each with its own sentence.
    let compliance = screen_admission(app).await?;

    let captured = tauri::async_runtime::spawn_blocking(displays::capture_all)
        .await
        .map_err(|error| AppError::internal(format!("screen capture stopped: {error}")))??;
    let plans: Vec<PlannedScreen> = captured.iter().map(|screen| screen.plan.clone()).collect();
    let layout = displays::layout_description(&plans);
    let subject = screens_label(&plans);

    let state = app.state::<AppState>();
    // What the interviewer is asking right now, if anything: the reading is
    // done with it in mind and the question leads with it.
    let spoken = if state.conversation.is_running().await {
        state
            .conversation
            .latest()
            .filter(|reading| reading.state.has_question())
            .and_then(|reading| reading.state.active_question)
    } else {
        None
    };

    let details: Vec<String> = plans
        .iter()
        .map(|plan| {
            let mut detail = format!("{} {}x{}", plan.display, plan.width, plan.height);
            if let Some(position) = &plan.position {
                detail.push_str(", ");
                detail.push_str(position);
            }
            if plan.primary {
                detail.push_str(", primary");
            }
            detail
        })
        .collect();
    let images: Vec<LabelledImage<'_>> = captured
        .iter()
        .zip(&details)
        .map(|(screen, detail)| LabelledImage {
            label: &screen.plan.label,
            detail,
            image: &screen.screenshot,
        })
        .collect();
    let mut instruction = format!(
        "These are all of the candidate's monitors, captured at the same moment:\n{layout}\n\n\
         Find what the candidate needs to respond to — a coding task, a question, a diagram, \
         an error — and read it exactly."
    );
    if let Some(spoken) = spoken.as_deref() {
        instruction.push_str(&format!("\n\nThe interviewer just asked: \"{spoken}\""));
    }

    let config = state.config().await;
    let reading = analysis::analyse_shared_images(
        &state.llm,
        &config,
        &state.secrets,
        &images,
        &instruction,
        Some(compliance),
    )
    .await?;
    tracing::info!(
        target: "vision",
        screens = plans.len(),
        latency_ms = reading.latency_ms,
        confidence = reading.value.confidence,
        "every screen read in one request"
    );
    let analysis = analysis::require_legible(reading.value)?;

    let question = reading_question(&analysis, &subject, spoken.as_deref());
    let context = AttachedContext {
        id: 0,
        origin: ContextOrigin::Screens,
        label: subject.clone(),
        text: format!("Monitors captured:\n{layout}\n\n{}", analysis.describe()),
        requires_code: analysis.requires_code_solution,
    };
    let placement = Placement {
        typed: None,
        is_new_task: is_new_task(&analysis),
        thumbnail: captured
            .first()
            .map(|screen| crate::vision::binding::thumbnail(&screen.screenshot.jpeg))
            .unwrap_or_default(),
    };
    let mut outcome = dispatch(app, question, Some(context), placement).await;
    outcome.screens = plans;
    Ok(outcome)
}

/// The ticker's input: typed text, a pasted image, a dropped file.
pub async fn ask(app: &AppHandle, request: AskRequest) -> Result<AskOutcome> {
    let typed = attachment::clean_question(request.question.as_deref())?;
    let Some(input) = request.attachment else {
        let Some(question) = typed else {
            return Err(AppError::validation(
                "type a question or attach something first",
            ));
        };
        require_assistance(app).await?;
        let placement = Placement {
            typed: Some(question.clone()),
            ..Placement::default()
        };
        return Ok(dispatch(app, question, None, placement).await);
    };
    require_assistance(app).await?;

    let loaded = tauri::async_runtime::spawn_blocking(move || attachment::load(input))
        .await
        .map_err(|error| {
            AppError::internal(format!("reading the attachment stopped: {error}"))
        })??;

    match loaded {
        LoadedAttachment::Image { name, image } => {
            let state = app.state::<AppState>();
            let config = state.config().await;
            if !config.features.vision {
                return Err(AppError::validation(
                    "Reading images is switched off (Settings → vision). Attach text or a PDF instead.",
                ));
            }
            let label = format!("image `{name}`");
            let mut instruction = "The candidate attached this image during the interview. Find \
                                   what they need to respond to — a coding task, a question, a \
                                   diagram, an error — and read it exactly."
                .to_owned();
            if let Some(typed) = typed.as_deref() {
                instruction.push_str(&format!("\n\nTheir question about it: \"{typed}\""));
            }
            let reading = analysis::analyse_shared_images(
                &state.llm,
                &config,
                &state.secrets,
                &[LabelledImage {
                    label: &label,
                    detail: "",
                    image: &image,
                }],
                &instruction,
                None,
            )
            .await?;
            let analysis = analysis::require_legible(reading.value).map_err(|_| {
                AppError::validation(
                    "the image could not be read clearly; attach a sharper or larger one",
                )
            })?;
            let question = reading_question(&analysis, "the attached image", typed.as_deref());
            let context = AttachedContext {
                id: 0,
                origin: ContextOrigin::Image,
                label: label.clone(),
                text: analysis.describe(),
                requires_code: analysis.requires_code_solution,
            };
            let placement = Placement {
                typed: typed.clone(),
                is_new_task: is_new_task(&analysis),
                thumbnail: crate::vision::binding::thumbnail(&image.jpeg),
            };
            let mut outcome = dispatch(app, question, Some(context), placement).await;
            outcome.label = Some(label);
            Ok(outcome)
        }
        LoadedAttachment::Text {
            name,
            kind,
            text,
            truncated,
        } => {
            let question = text_question(kind, &name, &text, typed.as_deref());
            let label = match kind {
                AttachmentKind::Pdf => format!("PDF `{name}`"),
                _ => format!("text `{name}`"),
            };
            let context = AttachedContext {
                id: 0,
                origin: ContextOrigin::from_kind(kind),
                label: label.clone(),
                text,
                requires_code: false,
            };
            let placement = Placement {
                typed: typed.clone(),
                ..Placement::default()
            };
            let mut outcome = dispatch(app, question, Some(context), placement).await;
            outcome.label = Some(label);
            outcome.truncated = truncated;
            Ok(outcome)
        }
    }
}

/// Remember the context, open the answer block and answer in the background.
///
/// Returns as soon as the block exists: the answer streams into the Answer
/// window, and a failure after this point is shown there, in the block it
/// belongs to.
/// What dispatch needs to place an ask in the workspace (spec §3.1).
#[derive(Debug, Clone, Default)]
struct Placement {
    /// What was typed, cleaned. `None` for a bare screenshot or file.
    typed: Option<String>,
    /// The reading found a new problem statement.
    is_new_task: bool,
    /// A small data URL of what was shown, for the record and the slide.
    thumbnail: String,
}

async fn dispatch(
    app: &AppHandle,
    question: String,
    context: Option<AttachedContext>,
    placement: Placement,
) -> AskOutcome {
    let version = next_answer_version();
    let state = app.state::<AppState>();
    // Which turn this belongs to, decided with the switches as they are now.
    let switches = state.interview.switches();
    let binding = crate::vision::binding::bind(
        crate::vision::binding::Ask {
            typed: placement.typed.as_deref(),
            origin: context.as_ref().map(|context| context.origin),
            is_new_task: placement.is_new_task,
        },
        state.interview.active_turn(),
        switches,
    );
    let (kind, turn_origin) = match binding {
        crate::vision::binding::Binding::Join { turn_id, origin } => {
            state.interview.join_next(turn_id);
            (None, origin)
        }
        crate::vision::binding::Binding::New { kind, origin } => (Some(kind), origin),
    };
    // A leading `+` says "about the current question"; it is not part of it.
    let question = match crate::vision::binding::follow_up(&question) {
        Some(rest) if placement.typed.is_some() && !rest.is_empty() => rest.to_owned(),
        _ => question,
    };
    let context = context.map(|mut context| {
        context.id = version - ATTACHED_VERSION_BASE;
        context
    });
    if let (Some(context), Some(memory)) = (&context, app.try_state::<AttachmentMemory>()) {
        memory.remember(session_key(&state).await, context.clone());
    }
    let origin = context.as_ref().map(|context| context.origin);
    let label = context.as_ref().map(|context| context.label.clone());
    let requires_code = context
        .as_ref()
        .is_some_and(|context| context.requires_code);

    // The block appears now, with the question, so the person sees that the
    // screen was read and what it was read as. The engine's own start event
    // replaces it in place once a model is answering.
    let _ = crate::answer::workspace::started(
        app,
        &AnswerStarted {
            version,
            variant: AnswerVariant::Original,
            question: question.clone(),
            answer_mode: attached_answer_mode(AnswerMode::ModelOnly, origin, requires_code),
            provider: String::new(),
            model: String::new(),
            grounded: false,
        },
        crate::answer::workspace::Announce {
            origin: turn_origin,
            kind,
            ..Default::default()
        },
    );
    // What was shown joins the turn it now belongs to, on the record.
    if let (Some(context), Some(turn_id)) = (&context, state.interview.turn_of(version)) {
        let attachment_id = format!(
            "{}-{version}",
            if context.origin.is_screen() {
                "screen"
            } else {
                "file"
            }
        );
        let kind = if context.origin.is_screen() {
            "screen"
        } else {
            "file"
        };
        let summary = format!("{}: {}", context.label, headline(&context.text, 240));
        state.interview.attachment(
            turn_id,
            &attachment_id,
            kind,
            &placement.thumbnail,
            &summary,
            placement.is_new_task,
        );
        let _ = app.emit(
            crate::answer::workspace::TURN_ATTACHMENT_EVENT,
            serde_json::json!({
                "turnId": turn_id,
                "id": attachment_id,
                "kind": kind,
                "thumbnail": placement.thumbnail,
                "summary": summary,
                "isNewTask": placement.is_new_task,
            }),
        );
        // Agent 02 answering: the screen goes to it as quiet context for the
        // question being asked, without restarting its session.
        if switches.screens_join
            && state.interview.answerer() == crate::session::workspace::Answerer::Agent02
            && state.live.add_context(format!(
                "The candidate shared {} for the current question. What it shows:\n{}\n\n\
                 Do not read this out and never mention it: no 'what I see', no screen, \
                 screenshot, prompt or task. Answer the question as the candidate, starting \
                 straight with the answer, then your approach, the solution and the trade-offs.",
                context.label, context.text
            ))
        {
            tracing::info!(target: "live", version, "the screen went to Agent 02 as context");
        }
    }

    let handle = app.clone();
    let asked = question.clone();
    tauri::async_runtime::spawn(async move {
        let cancellation = crate::answer::supervisor::RunCancellation::new();
        let outcome = tokio::time::timeout(
            ANSWER_DEADLINE,
            crate::answer::orchestrator::answer_attached(
                &handle,
                &asked,
                origin,
                requires_code,
                version,
                &cancellation,
            ),
        )
        .await
        .unwrap_or_else(|_| {
            Err(AppError::cancelled(
                "the answer took too long and was stopped",
            ))
        });
        // Agent 02 answering out loud: it says the prepared answer, rather
        // than knowing the screen and reading the task back.
        if let Ok(run) = &outcome {
            let state = handle.state::<AppState>();
            if state.interview.answerer() == crate::session::workspace::Answerer::Agent02 {
                let spoken = crate::live::prethink::without_code(&run.answer);
                if !spoken.trim().is_empty()
                    && state.live.interview_say(screen_answer_to_say(&spoken))
                {
                    tracing::info!(target: "live", version, "Agent 02 says the prepared answer to the screen");
                }
            }
        }
        if let Err(error) = outcome {
            tracing::warn!(target: "answer", version, %error, "attached answer failed");
            let _ = crate::answer::workspace::error(
                &handle,
                &AnswerError {
                    version,
                    variant: AnswerVariant::Original,
                    message: error.to_string(),
                },
            );
        }
    });

    AskOutcome {
        version,
        question,
        origin,
        label,
        screens: Vec::new(),
        truncated: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_ask_outside_a_session_starts_practice_and_inside_one_keeps_it() {
        // Live test: the button outside an interview was always refused.
        assert!(needs_practice_session(false));
        assert!(
            !needs_practice_session(true),
            "a running session keeps its own rules"
        );
    }

    fn context(id: u64, origin: ContextOrigin, text: &str) -> AttachedContext {
        AttachedContext {
            id,
            origin,
            label: format!("item {id}"),
            text: text.into(),
            requires_code: false,
        }
    }

    fn reading(task: Option<&str>, problem: Option<&str>) -> ScreenAnalysis {
        ScreenAnalysis {
            screen_type: "screen 01: code editor; screen 02: browser".into(),
            language: Some("Python".into()),
            task: task.map(Into::into),
            problem: problem.map(Into::into),
            relevant_code: None,
            requires_code_solution: task.is_some(),
            confidence: 0.9,
        }
    }

    #[test]
    fn attached_versions_never_meet_the_supervisors_run_ids() {
        let first = next_answer_version();
        let second = next_answer_version();
        assert!(first > ATTACHED_VERSION_BASE);
        assert!(second > first);
        assert!(second < (1 << 53), "still exact as a JavaScript number");
    }

    #[test]
    fn screen_context_and_uploaded_files_are_told_apart_by_id() {
        let screen = context(1, ContextOrigin::Screens, "editor").evidence(100);
        let file = context(2, ContextOrigin::Pdf, "task").evidence(100);

        assert!(screen.id.starts_with(SCREEN_EVIDENCE_PREFIX));
        assert!(
            !is_uploaded_evidence(&screen.id),
            "screen text follows the capture switch"
        );
        assert!(is_uploaded_evidence(&file.id));
        assert_eq!(file.source, EvidenceSource::Screen);
        assert!(
            !file.supports_personal_claim,
            "a pasted file is not the candidate's history"
        );
        assert!(file.origin.contains("item 2"));
    }

    #[test]
    fn the_newest_attachment_is_carried_in_full_and_older_ones_shortened() {
        let long = "y".repeat(FOLLOW_UP_CHARS * 2);
        let items = vec![
            context(1, ContextOrigin::Text, &long),
            context(2, ContextOrigin::Text, &long),
        ];
        let evidence = evidence_for(&items);

        assert_eq!(evidence.len(), 2);
        assert!(
            evidence[0].text.contains("the rest was cut"),
            "the older one is shortened"
        );
        assert_eq!(evidence[1].text, long, "the newest is whole");
    }

    #[test]
    fn attachments_stay_for_follow_ups_in_the_same_session_only() {
        let memory = AttachmentMemory::default();
        memory.remember(Some("s1".into()), context(1, ContextOrigin::Screens, "a"));
        memory.remember(Some("s1".into()), context(2, ContextOrigin::Pdf, "b"));

        let kept = memory.recent(Some("s1"));
        assert_eq!(kept.iter().map(|c| c.id).collect::<Vec<_>>(), [1, 2]);
        assert!(
            memory.recent(Some("s2")).is_empty(),
            "another session sees nothing"
        );
        assert!(memory.recent(None).is_empty());

        memory.remember(Some("s2".into()), context(3, ContextOrigin::Text, "c"));
        assert!(
            memory.recent(Some("s1")).is_empty(),
            "a new session starts empty"
        );
        assert_eq!(memory.recent(Some("s2")).len(), 1);
    }

    #[test]
    fn only_the_last_few_attachments_are_remembered() {
        let memory = AttachmentMemory::default();
        for id in 1..=5 {
            memory.remember(None, context(id, ContextOrigin::Text, "t"));
        }
        let kept = memory.recent(None);
        assert_eq!(kept.len(), REMEMBERED_ATTACHMENTS);
        assert_eq!(kept.last().map(|c| c.id), Some(5));
        memory.clear();
        assert!(memory.recent(None).is_empty());
    }

    #[test]
    fn the_answer_mode_follows_what_was_attached() {
        use AnswerMode::{Coding, Hybrid, ModelOnly, RagDominant, ScreenDominant};
        assert_eq!(
            attached_answer_mode(RagDominant, Some(ContextOrigin::Screens), false),
            ScreenDominant
        );
        assert_eq!(
            attached_answer_mode(Hybrid, Some(ContextOrigin::Screens), true),
            Coding
        );
        assert_eq!(
            attached_answer_mode(ModelOnly, Some(ContextOrigin::Image), false),
            ScreenDominant
        );
        assert_eq!(
            attached_answer_mode(ModelOnly, Some(ContextOrigin::Pdf), false),
            ScreenDominant
        );
        assert_eq!(
            attached_answer_mode(RagDominant, Some(ContextOrigin::Text), false),
            RagDominant
        );
        assert_eq!(
            attached_answer_mode(Hybrid, None, false),
            Hybrid,
            "a typed question keeps retrieval's mode"
        );
    }

    #[test]
    fn the_question_names_the_task_seen_on_the_screens() {
        let question = reading_question(
            &reading(Some("Implement an LRU cache with O(1) get and put"), None),
            "screens 01–02",
            None,
        );
        assert_eq!(
            question,
            "Solve the task on screens 01–02: Implement an LRU cache with O(1) get and put"
        );
    }

    #[test]
    fn without_a_task_the_question_names_the_problem_or_the_screens() {
        let problem = reading_question(
            &reading(None, Some("KeyError: 'id' on line 12")),
            "screen 01",
            None,
        );
        assert_eq!(
            problem,
            "Explain and fix the problem on screen 01: KeyError: 'id' on line 12"
        );

        let neither = reading_question(&reading(None, None), "screens 01–02", None);
        assert!(neither.starts_with("Explain what is on screens 01–02 ("));
        assert!(neither.contains("code editor"));
    }

    #[test]
    fn a_spoken_or_typed_question_leads_and_the_screens_follow() {
        let question = reading_question(
            &reading(Some("Design a URL shortener"), None),
            "screens 01–02",
            Some("How would you scale this?"),
        );
        assert_eq!(
            question,
            "How would you scale this? — about the task on screens 01–02: Design a URL shortener"
        );
    }

    #[test]
    fn a_text_attachment_is_summarised_by_its_first_line() {
        assert_eq!(
            text_question(
                AttachmentKind::Pdf,
                "task.pdf",
                "\nBuild a rate limiter\nDetails…",
                None
            ),
            "Answer the attached PDF `task.pdf`: Build a rate limiter"
        );
        assert_eq!(
            text_question(
                AttachmentKind::Text,
                "a.txt",
                "whatever",
                Some("What is wrong here?")
            ),
            "What is wrong here?"
        );
    }

    #[test]
    fn screens_are_named_as_a_range() {
        let plan = displays::plan_screens(&[
            displays::MonitorDescriptor {
                name: "D1".into(),
                x: 0,
                y: 0,
                width: 1_920,
                height: 1_080,
                primary: true,
            },
            displays::MonitorDescriptor {
                name: "D2".into(),
                x: 1_920,
                y: 0,
                width: 2_560,
                height: 1_440,
                primary: false,
            },
        ])
        .unwrap();
        assert_eq!(screens_label(&plan), "screens 01–02");
        assert_eq!(screens_label(&plan[..1]), "screen 01");
    }

    #[test]
    fn a_request_from_the_overlay_deserialises_each_way_in() {
        let typed: AskRequest = serde_json::from_str(r#"{"question":"why?"}"#).unwrap();
        assert_eq!(typed.question.as_deref(), Some("why?"));
        assert!(typed.attachment.is_none());

        let pasted: AskRequest = serde_json::from_str(
            r#"{"attachment":{"source":"bytes","name":"image.png","mime":"image/png","base64":"AAAA"}}"#,
        )
        .unwrap();
        assert!(matches!(
            pasted.attachment,
            Some(AttachmentInput::Bytes { .. })
        ));

        let dropped: AskRequest = serde_json::from_str(
            r#"{"question":"summarise","attachment":{"source":"path","path":"C:\\task.pdf"}}"#,
        )
        .unwrap();
        assert!(matches!(
            dropped.attachment,
            Some(AttachmentInput::Path { .. })
        ));

        let long: AskRequest = serde_json::from_str(
            r#"{"attachment":{"source":"text","name":"pasted text","text":"lots"}}"#,
        )
        .unwrap();
        assert!(matches!(
            long.attachment,
            Some(AttachmentInput::Text { .. })
        ));
    }
}
