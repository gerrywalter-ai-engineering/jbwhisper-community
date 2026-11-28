//! The answer engine.
//!
//! Streams a spoken-style answer onto the overlay as it is generated. Time to
//! *first useful sentence* is what matters here, not total time: someone
//! reading this aloud can begin the moment the first clause lands, and waiting
//! for a complete paragraph would put them a sentence behind the conversation.
//!
//! Failure is visible. When every configured model fails, the overlay says so.
//! There is no canned answer, no cached phrase, no "I'd approach this by…"
//! filler — those would be read aloud by someone who trusted them.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError, RwLock};

use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager as _};

use crate::answer::supervisor::RunCancellation;
use crate::answer::workspace::{self, Announce, PartSplitter};
use crate::config::{AppConfig, ModelRole, Provider};
use crate::context::ContextPackage;
use crate::error::{AppError, Result};
use crate::privacy::{Inspector, Outbound, Outcome};
use crate::retrieval::AnswerMode;
use crate::secrets::SecretStore;
use crate::session::workspace::Part;
use crate::state::AppState;

/// A fragment of a streaming answer.
pub const DELTA_EVENT: &str = "answer://delta";
/// The answer is complete.
pub const DONE_EVENT: &str = "answer://done";
/// Generation failed, visibly.
pub const ERROR_EVENT: &str = "answer://error";
/// A new answer has started; the overlay clears.
pub const STARTED_EVENT: &str = "answer://started";

/// How many recently streamed answers are remembered.
///
/// Only a run still inside its hard deadline ever asks, and the supervisor caps
/// concurrent answers well below this. The overlay keeps six on screen; matching
/// that means the question "did this one reach the reader" is answerable for
/// everything still visible.
const STREAMED_HISTORY: usize = 8;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerStarted {
    pub version: u64,
    pub variant: AnswerVariant,
    pub question: String,
    pub answer_mode: AnswerMode,
    pub provider: String,
    pub model: String,
    /// Whether anything grounds a personal claim. The overlay shows this, so
    /// the person reading knows whether they are on their own memory.
    pub grounded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AnswerVariant {
    Original,
    Grounded,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerDelta {
    pub version: u64,
    pub variant: AnswerVariant,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerDone {
    pub version: u64,
    pub variant: AnswerVariant,
    pub text: String,
    pub first_token_ms: u64,
    pub total_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerError {
    pub version: u64,
    pub variant: AnswerVariant,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerTelemetry {
    pub generating: bool,
    pub version: u64,
    pub answers: u64,
    pub failures: u64,
    pub cancelled: u64,
    pub last_first_token_ms: u64,
    pub last_total_ms: u64,
    pub last_error: Option<String>,
    pub last_answer: Option<String>,
}

/// Generates answers, one at a time.
pub struct AnswerEngine {
    version: AtomicU64,
    /// Zero while idle; otherwise the version/run ID that exclusively owns
    /// the generating flag. Compare-and-clear prevents an old completion from
    /// making a newer run appear idle.
    generating_owner: AtomicU64,
    /// The runs whose first visible fragment has reached the overlay.
    ///
    /// Once text is on screen a run has stopped being a gamble and started
    /// being something somebody is reading aloud. The hard deadline uses this
    /// to tell those two situations apart. Bounded, because run identifiers are
    /// never reused and only the most recent few can still be deadline-checked.
    streaming: StdMutex<VecDeque<u64>>,
    answers: AtomicU64,
    failures: AtomicU64,
    cancelled: AtomicU64,
    first_token_ms: AtomicU64,
    total_ms: AtomicU64,
    last_error: RwLock<Option<String>>,
    last_answer: RwLock<Option<String>>,
    http: reqwest::Client,
    /// Shared with the chat client, so the diagnostics are one list.
    inspector: Arc<Inspector>,
}

impl std::fmt::Debug for AnswerEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnswerEngine").finish_non_exhaustive()
    }
}

impl Default for AnswerEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AnswerEngine {
    pub fn new() -> Self {
        Self::with_inspector(Arc::new(Inspector::new()))
    }

    /// Share an inspector with the chat client, so the diagnostics are one list
    /// rather than two halves of one.
    pub fn with_inspector(inspector: Arc<Inspector>) -> Self {
        Self {
            version: AtomicU64::new(0),
            generating_owner: AtomicU64::new(0),
            streaming: StdMutex::new(VecDeque::with_capacity(STREAMED_HISTORY)),
            answers: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            cancelled: AtomicU64::new(0),
            first_token_ms: AtomicU64::new(0),
            total_ms: AtomicU64::new(0),
            last_error: RwLock::new(None),
            last_answer: RwLock::new(None),
            http: reqwest::Client::new(),
            inspector,
        }
    }

    pub fn inspector(&self) -> &Arc<Inspector> {
        &self.inspector
    }

    /// Claim the next version, superseding anything in flight.
    ///
    /// The question changed, so whatever is streaming is about the old one. It
    /// is abandoned rather than shown: a stale answer presented as current is
    /// worse than no answer.
    pub fn begin(&self) -> u64 {
        let version = self.version.fetch_add(1, Ordering::SeqCst) + 1;
        self.generating_owner.store(version, Ordering::SeqCst);
        version
    }

    /// Whether this run has already put text on the reader's screen.
    ///
    /// The hard deadline exists to stop a run that is going nowhere. A run that
    /// is streaming is not going nowhere — it is being read aloud — and killing
    /// it mid-sentence is the one outcome worse than being slow.
    pub fn is_streaming(&self, version: u64) -> bool {
        self.streaming
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&version)
    }

    /// Publish supervisor ownership before any retrieval/provider future can
    /// run. Run IDs are monotonic and are also the public answer version.
    pub fn begin_owned(&self, run_id: u64) -> u64 {
        self.version.store(run_id, Ordering::SeqCst);
        self.generating_owner.store(run_id, Ordering::SeqCst);
        run_id
    }

    /// Clear generation only if this run still owns it.
    pub fn finish_owned(&self, run_id: u64, cancelled: bool) {
        if self
            .generating_owner
            .compare_exchange(run_id, 0, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
            && cancelled
        {
            self.cancelled.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Synchronous invalidation used before the supervisor drains the task.
    pub fn cancel_owned(&self, run_id: u64) {
        self.finish_owned(run_id, true);
    }

    /// Emit the supervisor-owned terminal failure while the run still owns
    /// both its public version and cancellation/output gate. The supervisor is
    /// the sole caller for owned runs, guaranteeing one visible error even
    /// when failure happens before the streaming engine starts.
    pub fn emit_owned_error(
        &self,
        app: &AppHandle,
        run_id: u64,
        cancellation: &RunCancellation,
        message: String,
    ) -> bool {
        // The run's own token, not the engine's version counter. A run that
        // outlived its question and then genuinely failed still owes the reader
        // an explanation, and `is_current` refused to give one the moment a
        // newer run existed — which left a truncated answer on the overlay with
        // a cursor blinking under it and nothing said about why.
        if !self.generation_is_live(run_id, Some(cancellation)) {
            return false;
        }
        cancellation
            .emit_if_active(|| {
                self.failures.fetch_add(1, Ordering::Relaxed);
                *self
                    .last_error
                    .write()
                    .unwrap_or_else(PoisonError::into_inner) = Some(message.clone());
                let _ = workspace::error(
                    app,
                    &AnswerError {
                        version: run_id,
                        variant: AnswerVariant::Original,
                        message,
                    },
                );
            })
            .is_some()
    }

    pub fn current_version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    /// Open an answer written by something other than this engine — GPT-Live.
    ///
    /// It shares the version counter, so the overlay, the phone and the
    /// telemetry cannot tell the two paths apart except by the model named in
    /// the started event.
    pub fn external_started(
        &self,
        app: &AppHandle,
        mut started: AnswerStarted,
        how: Announce,
    ) -> u64 {
        let version = self.begin();
        started.version = version;
        let _ = workspace::started(app, &started, how);
        version
    }

    pub fn external_delta(&self, app: &AppHandle, version: u64, text: String, part: Part) {
        self.record_streaming(version);
        let _ = workspace::delta(
            app,
            &AnswerDelta {
                version,
                variant: AnswerVariant::Original,
                text,
            },
            part,
        );
    }

    pub fn external_done(
        &self,
        app: &AppHandle,
        version: u64,
        text: String,
        first_token_ms: u64,
        total_ms: u64,
    ) {
        self.finish_owned(version, false);
        self.answers.fetch_add(1, Ordering::Relaxed);
        self.first_token_ms.store(first_token_ms, Ordering::Relaxed);
        self.total_ms.store(total_ms, Ordering::Relaxed);
        *self
            .last_answer
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(text.clone());
        let _ = workspace::done(
            app,
            &AnswerDone {
                version,
                variant: AnswerVariant::Original,
                text,
                first_token_ms,
                total_ms,
            },
            "",
        );
    }

    pub fn external_error(&self, app: &AppHandle, version: u64, message: String) {
        self.finish_owned(version, false);
        self.failures.fetch_add(1, Ordering::Relaxed);
        *self
            .last_error
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(message.clone());
        let _ = workspace::error(
            app,
            &AnswerError {
                version,
                variant: AnswerVariant::Original,
                message,
            },
        );
    }

    /// Whether this generation is still the current one.
    pub(crate) fn is_current(&self, version: u64) -> bool {
        self.current_version() == version
    }

    /// Whether this generation may still produce output.
    ///
    /// Two authorities, because there are two kinds of generation and only one
    /// of them is alone in the world.
    ///
    /// A supervisor-owned run carries a [`RunCancellation`], and the supervisor
    /// is precise with it: it cancels a run superseded while still preparing, a
    /// tombstoned one, one past the concurrency ceiling, and everything at
    /// shutdown — and it deliberately does *not* cancel a run that is already
    /// writing, because that answer is on the overlay and somebody may be
    /// part-way through reading it aloud. Its token is therefore the authority.
    ///
    /// `version` is not, for exactly that case. This engine keeps one counter
    /// and `begin_owned` stores the newest run into it, so an older run that
    /// the supervisor kept alive on purpose would fail `is_current` the instant
    /// the next question started — and stop mid-sentence, which is the outcome
    /// the whole `finishing` mechanism exists to avoid.
    ///
    /// A standalone generation has no token, and the version is all there is.
    fn generation_is_live(&self, version: u64, cancellation: Option<&RunCancellation>) -> bool {
        cancellation.map_or_else(
            || self.is_current(version),
            |cancellation| !cancellation.is_cancelled(),
        )
    }

    /// Whether this version has put a visible fragment on the reader's screen.
    ///
    /// A list rather than a single slot: several answers stream at once, and a
    /// slot would let the newest one's first token make the older one — the one
    /// actually being read aloud — look like it had never started, which is
    /// precisely what the hard deadline consults this to decide.
    fn record_streaming(&self, version: u64) {
        let mut streaming = self
            .streaming
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if streaming.contains(&version) {
            return;
        }
        if streaming.len() == STREAMED_HISTORY {
            streaming.pop_front();
        }
        streaming.push_back(version);
    }

    pub fn telemetry(&self) -> AnswerTelemetry {
        AnswerTelemetry {
            generating: self.generating_owner.load(Ordering::SeqCst) != 0,
            version: self.current_version(),
            answers: self.answers.load(Ordering::Relaxed),
            failures: self.failures.load(Ordering::Relaxed),
            cancelled: self.cancelled.load(Ordering::Relaxed),
            last_first_token_ms: self.first_token_ms.load(Ordering::Relaxed),
            last_total_ms: self.total_ms.load(Ordering::Relaxed),
            last_error: self
                .last_error
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            last_answer: self
                .last_answer
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        }
    }

    /// Generate an answer for this package, streaming as it arrives.
    pub async fn answer(
        &self,
        app: &AppHandle,
        config: &AppConfig,
        secrets: &SecretStore,
        generation: &Generation<'_>,
    ) -> Result<String> {
        let package = generation.package;
        let version = generation.version;
        let candidates = candidates(config, generation.role)?;
        let began = std::time::Instant::now();
        // No model call for a session that has ended, and none after it ends.
        let session = app.state::<AppState>().lifecycle.token();

        let mut failures = Vec::new();

        for (provider, model, timeout_ms) in candidates {
            if generation.is_cancelled() || !session.live() {
                self.finish_owned(version, true);
                return Err(AppError::cancelled("answer run cancelled"));
            }
            if !secrets.is_configured(provider) {
                failures.push(format!("{provider}/{model}: no credential"));
                continue;
            }
            if !self.generation_is_live(version, generation.cancellation.as_ref()) {
                self.finish_owned(version, true);
                return Err(AppError::cancelled("superseded by a newer question"));
            }
            // Derived screen text carries a backend-only authority lease.
            // Revalidate after all preceding awaits and immediately before
            // provider request assembly; an invalid lease cancels instead of
            // sending a package built under revoked privacy/display/revision.
            if let Some(context) = generation.screen_authority {
                let state = app.state::<AppState>();
                if !crate::vision::cache::validate_context_authority(&state, context).await {
                    self.finish_owned(version, true);
                    return Err(AppError::validation(
                        "screen context authority changed before answer dispatch",
                    ));
                }
            }
            let messages = generation.messages();
            let two_part = generation.splits_parts();

            if !self.emit_if_current(generation, || {
                workspace::started(
                    app,
                    &AnswerStarted {
                        version,
                        variant: generation.variant,
                        question: package.question.clone(),
                        answer_mode: package.answer_mode,
                        provider: provider.as_str().to_owned(),
                        model: model.clone(),
                        grounded: package.has_personal_evidence(),
                    },
                    Announce {
                        evidence_only: two_part || generation.announce.evidence_only,
                        ..generation.announce
                    },
                )
            }) {
                self.finish_owned(version, true);
                return Err(AppError::cancelled("answer run cancelled before start"));
            }

            // The streaming path does not go through `LlmClient`, so it records
            // its own line. An answer is the request most worth inspecting —
            // it is the one that carries the notes.
            let noted = self.note(config, secrets, generation, provider, &model);
            let attempt_began = std::time::Instant::now();

            match self
                .stream(
                    app,
                    secrets,
                    &messages,
                    provider,
                    &model,
                    timeout_ms,
                    version,
                    generation.variant,
                    began,
                    generation.screen_authority,
                    generation.cancellation.as_ref(),
                    generation.package,
                    generation.cite_sources,
                    generation.text_sink.as_ref(),
                    two_part,
                )
                .await
            {
                Ok(text) => {
                    self.note_outcome(
                        noted,
                        Outcome::Succeeded {
                            latency_ms: attempt_began.elapsed().as_millis() as u64,
                            // Streamed responses do not carry a usage block.
                            prompt_tokens: None,
                            completion_tokens: None,
                        },
                    );
                    self.finish_owned(version, false);
                    self.answers.fetch_add(1, Ordering::Relaxed);
                    self.total_ms
                        .store(began.elapsed().as_millis() as u64, Ordering::Relaxed);
                    *self
                        .last_answer
                        .write()
                        .unwrap_or_else(PoisonError::into_inner) = Some(text.clone());
                    *self
                        .last_error
                        .write()
                        .unwrap_or_else(PoisonError::into_inner) = None;
                    return Ok(text);
                }
                Err(error) => {
                    self.note_outcome(
                        noted,
                        Outcome::Failed {
                            latency_ms: attempt_began.elapsed().as_millis() as u64,
                            error: error.to_string(),
                        },
                    );
                    if error.is_cancelled()
                        || !self.generation_is_live(version, generation.cancellation.as_ref())
                    {
                        self.finish_owned(version, true);
                        return Err(AppError::cancelled("answer run cancelled"));
                    }
                    tracing::warn!(target: "answer", %provider, %model, %error, "generation failed");
                    failures.push(format!("{provider}/{model}: {error}"));
                }
            }
        }

        self.finish_owned(version, false);
        if generation.cancellation.is_none() {
            self.failures.fetch_add(1, Ordering::Relaxed);
        }

        // Every real model failed. Say so; do not put words in someone's mouth.
        let message = format!("Could not generate an answer. {}", failures.join("; "));
        *self
            .last_error
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(message.clone());
        // Supervisor-owned generations publish their one terminal event from
        // the unified run cleanup path. Standalone generations retain the
        // engine-owned behavior.
        if generation.cancellation.is_none() {
            let error = AnswerError {
                version,
                variant: generation.variant,
                message: message.clone(),
            };
            let _ = self.emit_if_current(generation, || workspace::error(app, &error));
        }

        Err(AppError::internal(message))
    }

    fn emit_if_current(
        &self,
        generation: &Generation<'_>,
        emit: impl FnOnce() -> tauri::Result<()>,
    ) -> bool {
        if !self.generation_is_live(generation.version, generation.cancellation.as_ref()) {
            return false;
        }
        if let Some(permit) = generation.cancellation.as_ref() {
            permit.emit_if_active(emit).is_some()
        } else {
            let _ = emit();
            true
        }
    }

    /// Note a streaming request going out, if the inspector is switched on.
    fn note(
        &self,
        config: &AppConfig,
        secrets: &SecretStore,
        generation: &Generation<'_>,
        provider: Provider,
        model: &str,
    ) -> Option<u64> {
        if !config.privacy.outbound_inspector {
            return None;
        }

        let rendered = crate::answer::prompt::user_message(generation.package);
        let payload = config
            .privacy
            .log_outbound_payloads
            .then(|| crate::privacy::redact(secrets, config.privacy.redact_secrets, &rendered));

        Some(self.inspector.record(Outbound {
            role: generation.role,
            provider,
            model: model.to_owned(),
            // The engine walks its candidates in order; anything past the first
            // is a fallback.
            used_fallback: false,
            provenance: generation.package.provenance(),
            messages: 2,
            prompt_chars: rendered.chars().count(),
            payload,
        }))
    }

    fn note_outcome(&self, id: Option<u64>, outcome: Outcome) {
        if let Some(id) = id {
            self.inspector.complete(id, outcome);
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn stream(
        &self,
        app: &AppHandle,
        secrets: &SecretStore,
        messages: &Value,
        provider: Provider,
        model: &str,
        timeout_ms: u64,
        version: u64,
        variant: AnswerVariant,
        began: std::time::Instant,
        screen_authority: Option<&crate::vision::ScreenContextView>,
        cancellation: Option<&crate::answer::supervisor::RunCancellation>,
        package: &ContextPackage,
        cite_sources: bool,
        text_sink: Option<&tokio::sync::mpsc::UnboundedSender<String>>,
        two_part: bool,
    ) -> Result<String> {
        let validate_sources = requires_citations(package, cite_sources);
        let url = format!(
            "{}/chat/completions",
            secrets.base_url(provider).trim_end_matches('/')
        );

        let body = json!({
            "model": model,
            "stream": true,
            "messages": messages,
        });

        let mut request = self
            .http
            .post(&url)
            .bearer_auth(secrets.api_key(provider)?)
            .json(&body);
        if timeout_ms > 0 {
            request = request.timeout(std::time::Duration::from_millis(timeout_ms));
        }

        // Hold configuration authority from the final lease check until the
        // HTTP client has transmitted the request and received response
        // headers. A privacy/display mutation therefore cannot return in the
        // narrow window between validation and outbound dispatch. Once headers
        // arrive, the request body (including derived screen text) is already
        // sent, so the mutation may proceed while response tokens stream back.
        let state = app.state::<AppState>();
        let screen_config_guard = if let Some(context) = screen_authority {
            let guard = state.lock_config_mutation().await;
            if !crate::vision::cache::validate_context_authority(&state, context).await {
                return Err(AppError::validation(
                    "screen context authority changed before provider dispatch",
                ));
            }
            Some(guard)
        } else {
            None
        };

        let response = if let Some(cancellation) = cancellation {
            tokio::select! {
                biased;
                () = cancellation.cancelled() => {
                    return Err(AppError::cancelled("answer request cancelled"));
                }
                response = request.send() => response,
            }
        } else {
            request.send().await
        }
        .map_err(|error| AppError::internal(format!("request failed: {error}")))?;
        drop(screen_config_guard);

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            return Err(AppError::internal(format!(
                "{status}: {}",
                body.chars().take(200).collect::<String>()
            )));
        }

        let mut stream = response.bytes_stream();
        let mut buffer = String::new();
        let mut answer = String::new();
        let mut first_token = false;
        let mut splitter = PartSplitter::new(two_part);
        let session = app.state::<AppState>().lifecycle.token();

        loop {
            let chunk = if let Some(cancellation) = cancellation {
                tokio::select! {
                    biased;
                    () = cancellation.cancelled() => {
                        return Err(AppError::cancelled("answer stream cancelled"));
                    }
                    chunk = stream.next() => chunk,
                }
            } else {
                stream.next().await
            };
            let Some(chunk) = chunk else { break };
            if !session.live() {
                // Dropping the stream here closes the request: the provider
                // stops generating, and nothing more is paid for.
                return Err(AppError::cancelled("the session ended"));
            }
            if !self.generation_is_live(version, cancellation) {
                // The question moved on. Stop paying for an answer nobody wants.
                return Err(AppError::cancelled("superseded by a newer question"));
            }

            let chunk =
                chunk.map_err(|error| AppError::internal(format!("stream broke: {error}")))?;
            buffer.push_str(&String::from_utf8_lossy(&chunk));

            // Server-sent events are separated by a blank line; a partial event
            // stays in the buffer until the rest of it arrives.
            while let Some(index) = buffer.find("\n\n") {
                let event: String = buffer.drain(..index + 2).collect();
                let Some(delta) = parse_sse_delta(&event) else {
                    continue;
                };

                if !self.generation_is_live(version, cancellation) {
                    return Err(AppError::cancelled("answer stream cancelled"));
                }

                if !first_token {
                    first_token = true;
                    self.first_token_ms
                        .store(began.elapsed().as_millis() as u64, Ordering::Relaxed);
                }

                if validate_sources {
                    // Grounded source claims are published only after citation
                    // validation; an invalid provider answer can safely retry.
                    answer.push_str(&delta);
                    continue;
                }
                // The marker between the notes part and the live part never
                // reaches the reader; the splitter holds back what could
                // still turn out to be one.
                let pieces = splitter.push(&delta);
                let publish = || {
                    answer.push_str(&delta);
                    if let Some(sink) = text_sink {
                        let _ = sink.send(delta.clone());
                    }
                    self.record_streaming(version);
                    for (part, text) in pieces {
                        let _ = workspace::delta(
                            app,
                            &AnswerDelta {
                                version,
                                variant,
                                text,
                            },
                            part,
                        );
                    }
                };
                let emitted = if let Some(permit) = cancellation {
                    permit.emit_if_active(publish).is_some()
                } else {
                    publish();
                    true
                };
                if !emitted {
                    return Err(AppError::cancelled("answer stream cancelled"));
                }
            }
        }

        if answer.trim().is_empty() {
            return Err(AppError::internal("the model returned nothing"));
        }

        if validate_sources {
            // A missing citation is a fault in the formatting, not in the
            // answer. Thrown away and retried, it left a live interview with
            // "No answer" on screen after both models missed one paragraph's
            // marker (live run: gpt-5.4-mini, then gpt-5.4-nano). The answer is
            // shown with the citations it has; the miss is logged.
            if let Err(error) = crate::answer::prompt::validate_source_citations(&answer, package) {
                tracing::warn!(target: "answer", version, %error, "citations incomplete; the answer is shown anyway");
            }
            if !self.generation_is_live(version, cancellation) {
                return Err(AppError::cancelled(
                    "answer cancelled before citation validation completed",
                ));
            }
            self.record_streaming(version);
            self.first_token_ms
                .store(began.elapsed().as_millis() as u64, Ordering::Relaxed);
        }
        // The two parts, as the reader keeps them: what the notes say, held to
        // its length, and what the model added. One part when the answer was
        // not asked for two.
        // The interview-only rule, enforced on the text as well as asked for.
        let answer = crate::answer::prompt::guard_identity(&answer);
        let (text, live_text) = if two_part {
            let (grounded, live) = workspace::split_parts(&answer);
            let (kept, dropped) =
                workspace::first_sentences(&grounded, crate::answer::prompt::GROUNDED_SENTENCES);
            if !dropped.is_empty() {
                tracing::info!(target: "answer", version, "grounded answer cut to its length");
            }
            (kept, live)
        } else {
            (answer.clone(), String::new())
        };
        let done = AnswerDone {
            version,
            variant,
            text: text.clone(),
            first_token_ms: self.first_token_ms.load(Ordering::Relaxed),
            total_ms: began.elapsed().as_millis() as u64,
        };
        let tail = splitter.finish();
        let publish = || {
            if !validate_sources {
                for (part, text) in tail {
                    let _ = workspace::delta(
                        app,
                        &AnswerDelta {
                            version,
                            variant,
                            text,
                        },
                        part,
                    );
                }
            }
            workspace::done(app, &done, &live_text)
        };
        let emitted = if let Some(permit) = cancellation {
            permit.emit_if_active(publish).is_some()
        } else {
            let _ = publish();
            true
        };
        if !emitted {
            return Err(AppError::cancelled("answer completion cancelled"));
        }

        // Paired with "answer visible on screen". Both lines, and the answer
        // was delivered; this one alone, and the text exists but nothing drew
        // it — which is the difference between a model that failed and a
        // window that did.
        tracing::info!(
            target: "answer",
            version,
            characters = done.text.chars().count(),
            first_token_ms = done.first_token_ms,
            total_ms = done.total_ms,
            "answer emitted"
        );

        Ok(if live_text.is_empty() {
            text
        } else {
            format!("{text}\n\n{live_text}")
        })
    }
}

/// Whether an answer must cite its vault evidence before it may be shown.
/// Citation-checked answers are held back until complete; others stream.
fn requires_citations(package: &ContextPackage, cite_sources: bool) -> bool {
    cite_sources
        && package
            .evidence
            .iter()
            .any(|e| e.source == crate::context::EvidenceSource::Vault)
}

/// One generation: what to answer, which model answers it, and under which
/// version.
///
/// The prompt is separated from the package because deliberation's final pass
/// asks a different question — "which of these two answers is better?" — about
/// the same context.
#[derive(Debug)]
pub struct Generation<'a> {
    pub package: &'a ContextPackage,
    /// The model to use. Ordinarily [`role_for`], but escalation may raise it.
    pub role: ModelRole,
    /// Replaces the default answer prompt. Used by adjudication.
    pub messages: Option<Vec<(String, String)>>,
    pub version: u64,
    pub variant: AnswerVariant,
    pub(crate) screen_authority: Option<&'a crate::vision::ScreenContextView>,
    pub(crate) cancellation: Option<crate::answer::supervisor::RunCancellation>,
    /// Whether vault-grounded output must carry `[id]` citations. A spoken
    /// answer (the live interviewer's Agent 02) is read aloud and never does.
    pub(crate) cite_sources: bool,
    /// Receives the answer's text as it streams, for a caller that acts on
    /// it before it is complete (the live interviewer's hand-off).
    pub(crate) text_sink: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    /// Write the short answer from the notes first, then what the model adds.
    pub(crate) two_part: bool,
    /// Who is answering and how the question arrived, for the record.
    pub(crate) announce: Announce,
    /// A structure the turn's kind calls for: the staff coding sections, or
    /// the architecture shape. Placed before the ordinary message.
    pub(crate) instruction: Option<&'static str>,
}

impl<'a> Generation<'a> {
    /// The ordinary path: answer this package with the mode's usual model.
    pub fn new(package: &'a ContextPackage, version: u64) -> Self {
        Self {
            role: role_for(package.answer_mode),
            package,
            messages: None,
            version,
            variant: AnswerVariant::Original,
            screen_authority: None,
            cancellation: None,
            cite_sources: true,
            text_sink: None,
            two_part: false,
            announce: Announce::default(),
            instruction: None,
        }
    }

    #[must_use]
    pub const fn with_instruction(mut self, instruction: Option<&'static str>) -> Self {
        self.instruction = instruction;
        self
    }

    /// Answer in two parts: from the notes, then live. Only meaningful when
    /// the package holds vault notes and the ordinary prompt is used.
    #[must_use]
    pub const fn with_two_part(mut self, two_part: bool) -> Self {
        self.two_part = two_part;
        self
    }

    #[must_use]
    pub const fn with_announce(mut self, announce: Announce) -> Self {
        self.announce = announce;
        self
    }

    /// Whether this generation really writes two parts: asked to, and using
    /// the prompt that says how.
    pub(crate) const fn splits_parts(&self) -> bool {
        self.two_part && self.messages.is_none() && matches!(self.variant, AnswerVariant::Original)
    }

    #[must_use]
    pub fn with_text_sink(mut self, sink: tokio::sync::mpsc::UnboundedSender<String>) -> Self {
        self.text_sink = Some(sink);
        self
    }

    /// An answer that will be spoken: grounded in the notes, but without the
    /// `[id]` citations a written answer carries, so it streams as it comes.
    #[must_use]
    pub const fn spoken(mut self) -> Self {
        self.cite_sources = false;
        self
    }

    #[must_use]
    pub const fn with_role(mut self, role: ModelRole) -> Self {
        self.role = role;
        self
    }

    #[must_use]
    pub fn with_messages(mut self, messages: Vec<(String, String)>) -> Self {
        self.messages = Some(messages);
        self
    }

    #[must_use]
    pub const fn with_variant(mut self, variant: AnswerVariant) -> Self {
        self.variant = variant;
        self
    }

    #[must_use]
    pub const fn with_screen_authority(
        mut self,
        authority: Option<&'a crate::vision::ScreenContextView>,
    ) -> Self {
        self.screen_authority = authority;
        self
    }

    #[must_use]
    pub fn with_cancellation(
        mut self,
        cancellation: crate::answer::supervisor::RunCancellation,
    ) -> Self {
        self.cancellation = Some(cancellation);
        self
    }

    fn is_cancelled(&self) -> bool {
        self.cancellation
            .as_ref()
            .is_some_and(crate::answer::supervisor::RunCancellation::is_cancelled)
    }

    /// The user message of the ordinary prompt: the turn's structure, the
    /// two-part contract when it applies, then the rendered context.
    fn user_content(&self) -> String {
        let message = if self.splits_parts() {
            crate::answer::prompt::two_part_message(self.package)
        } else {
            crate::answer::prompt::user_message(self.package)
        };
        let message = match self.instruction {
            Some(instruction) => format!("{instruction}\n\n{message}"),
            None => message,
        };
        match self.language() {
            Some(lang) => format!("{message}\n\n{}", crate::language::answer_rule(lang)),
            None => message,
        }
    }

    /// The language this answer is written in: the question's, or the
    /// interview's latest when the question is too short to tell.
    fn language(&self) -> Option<crate::language::Lang> {
        crate::language::for_question(&self.package.question)
    }

    /// The chat messages to send.
    fn messages(&self) -> Value {
        self.messages.as_ref().map_or_else(
            || {
                json!([
                    { "role": "system", "content": crate::answer::prompt::system_prompt() },
                    { "role": "user", "content": self.user_content() },
                ])
            },
            |messages| {
                // The language rule rides on the last user message, so a
                // custom prompt is written in the interview's language too.
                let rule = self.language().map(crate::language::answer_rule);
                let last_user = messages.iter().rposition(|(role, _)| role == "user");
                Value::Array(
                    messages
                        .iter()
                        .enumerate()
                        .map(|(index, (role, content))| match (&rule, Some(index) == last_user) {
                            (Some(rule), true) => json!({ "role": role, "content": format!("{content}\n\n{rule}") }),
                            _ => json!({ "role": role, "content": content }),
                        })
                        .collect(),
                )
            },
        )
    }
}

/// Which role answers in this mode.
///
/// Coding and hard reasoning get their own models; everything else uses the
/// interview answer role.
pub const fn role_for(mode: AnswerMode) -> ModelRole {
    match mode {
        AnswerMode::Coding => ModelRole::Coding,
        AnswerMode::DeepReasoning => ModelRole::DeepReasoning,
        _ => ModelRole::InterviewAnswer,
    }
}

fn candidates(config: &AppConfig, role: ModelRole) -> Result<Vec<(Provider, String, u64)>> {
    let resolved = config.models.resolve(role)?;
    let mut candidates = vec![(
        resolved.provider,
        resolved.model.clone(),
        resolved.timeout_ms,
    )];
    if let Some((provider, model)) = resolved.fallback() {
        candidates.push((provider, model.to_owned(), resolved.timeout_ms));
    }
    if role != ModelRole::Fallback {
        if let Ok(global) = config.models.resolve(ModelRole::Fallback) {
            let duplicate = candidates
                .iter()
                .any(|(p, m, _)| *p == global.provider && m == &global.model);
            if !duplicate {
                candidates.push((global.provider, global.model.clone(), global.timeout_ms));
            }
        }
    }
    Ok(candidates)
}

/// The text fragment inside one server-sent event, if it carries one.
fn parse_sse_delta(event: &str) -> Option<String> {
    for line in event.lines() {
        let data = line.strip_prefix("data:")?.trim();
        if data == "[DONE]" {
            return None;
        }

        let value: Value = serde_json::from_str(data).ok()?;
        let text = value
            .get("choices")?
            .get(0)?
            .get("delta")?
            .get("content")?
            .as_str()?;

        if !text.is_empty() {
            return Some(text.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spoken_answer_keeps_its_notes_but_needs_no_citations() {
        // Live drafts carry vault notes; once every one was rejected for
        // having no [id] citations, and none streamed while it was checked.
        let note = crate::retrieval::overview::from_chunk(crate::vault::ScoredChunk {
            id: "abc123abc123".into(),
            path: "doc.md".into(),
            heading_path: vec![],
            text: "Led the order platform migration.".into(),
            modified_at: "now".into(),
            score: 1.0,
        });
        let package = crate::context::ContextBuilder::new("Design it", AnswerMode::Hybrid, 2_000)
            .with_vault_evidence(&[note])
            .build();
        assert!(
            package.has_personal_evidence(),
            "the box shows it as grounded"
        );
        let written = Generation::new(&package, 1);
        assert!(requires_citations(&package, written.cite_sources));
        let spoken = Generation::new(&package, 1).spoken();
        assert!(
            !requires_citations(&package, spoken.cite_sources),
            "it streams"
        );
    }

    #[test]
    fn a_text_delta_is_extracted() {
        let event = "data: {\"choices\":[{\"delta\":{\"content\":\"We replaced\"}}]}\n\n";
        assert_eq!(parse_sse_delta(event).as_deref(), Some("We replaced"));
    }

    #[test]
    fn the_terminator_yields_nothing() {
        assert!(parse_sse_delta("data: [DONE]\n\n").is_none());
    }

    #[test]
    fn an_empty_delta_yields_nothing() {
        // The first event of a stream usually carries only a role.
        let event = "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n";
        assert!(parse_sse_delta(event).is_none());
    }

    #[test]
    fn a_malformed_event_does_not_panic() {
        assert!(parse_sse_delta("data: not json\n\n").is_none());
        assert!(parse_sse_delta(": keep-alive comment\n\n").is_none());
        assert!(parse_sse_delta("\n\n").is_none());
    }

    #[test]
    fn coding_and_deep_reasoning_get_their_own_models() {
        assert_eq!(role_for(AnswerMode::Coding), ModelRole::Coding);
        assert_eq!(
            role_for(AnswerMode::DeepReasoning),
            ModelRole::DeepReasoning
        );
        assert_eq!(
            role_for(AnswerMode::RagDominant),
            ModelRole::InterviewAnswer
        );
        assert_eq!(role_for(AnswerMode::ModelOnly), ModelRole::InterviewAnswer);
    }

    #[test]
    fn a_role_falls_back_through_its_own_fallback_then_the_global_one() {
        let config = AppConfig::default();
        let candidates = candidates(&config, ModelRole::InterviewAnswer).expect("resolves");
        assert!(candidates.len() >= 2);
    }

    #[test]
    fn versions_increase_so_a_newer_question_supersedes_an_older_answer() {
        let engine = AnswerEngine::new();
        let first = engine.begin();
        let second = engine.begin();

        assert!(second > first);
        assert!(engine.is_current(second));
        assert!(
            !engine.is_current(first),
            "the older generation must know it is stale"
        );
    }

    #[test]
    fn a_finishing_answer_keeps_writing_after_a_newer_one_claims_the_version() {
        // The supervisor moves a run that is already writing into `finishing`
        // rather than cancelling it, so its text — which somebody may be
        // part-way through reading aloud — is not cut off mid-sentence. That
        // only holds if the engine agrees: it keeps one version counter, and
        // consulting it here stopped the older stream at its very next chunk.
        let engine = AnswerEngine::new();
        let still_writing = RunCancellation::for_test();
        engine.begin_owned(5);
        engine.begin_owned(6);

        assert!(
            engine.generation_is_live(5, Some(&still_writing)),
            "an answer already on the overlay must finish beside the new one"
        );
        assert!(engine.generation_is_live(6, Some(&RunCancellation::for_test())));

        still_writing.cancel_for_test();
        assert!(
            !engine.generation_is_live(5, Some(&still_writing)),
            "a run the supervisor really did cancel still stops"
        );
    }

    #[test]
    fn a_generation_without_a_token_still_defers_to_the_version() {
        // Standalone generations have no supervisor and no cancellation, so the
        // version counter remains the only thing that can retire them.
        let engine = AnswerEngine::new();
        let first = engine.begin();
        let second = engine.begin();

        assert!(engine.generation_is_live(second, None));
        assert!(!engine.generation_is_live(first, None));
    }

    #[test]
    fn two_answers_can_be_on_screen_at_once() {
        // The hard deadline asks this to tell "going nowhere" from "being read
        // aloud". A single slot meant the newer answer's first token made the
        // older one look as though it had never started.
        let engine = AnswerEngine::new();
        engine.record_streaming(5);
        engine.record_streaming(6);

        assert!(engine.is_streaming(5));
        assert!(engine.is_streaming(6));
        assert!(!engine.is_streaming(7));
    }

    #[test]
    fn the_streaming_record_is_bounded() {
        let engine = AnswerEngine::new();
        let last = STREAMED_HISTORY as u64 + 3;
        for version in 0..=last {
            engine.record_streaming(version);
            // Repeats must not consume a slot each.
            engine.record_streaming(version);
        }

        assert!(engine.is_streaming(last));
        assert!(!engine.is_streaming(0), "the oldest is forgotten");
    }

    #[test]
    fn a_new_engine_has_produced_nothing() {
        let telemetry = AnswerEngine::new().telemetry();
        assert!(!telemetry.generating);
        assert_eq!(telemetry.answers, 0);
        assert!(telemetry.last_answer.is_none());
        assert!(telemetry.last_error.is_none());
    }

    #[test]
    fn an_old_completion_cannot_clear_a_newer_runs_generating_lease() {
        let engine = AnswerEngine::new();
        engine.begin_owned(41);
        engine.begin_owned(42);

        engine.finish_owned(41, false);
        assert!(engine.telemetry().generating);
        assert_eq!(engine.telemetry().version, 42);

        engine.finish_owned(42, false);
        assert!(!engine.telemetry().generating);
    }

    #[test]
    fn cancelling_a_run_counts_once_even_if_cleanup_repeats() {
        let engine = AnswerEngine::new();
        engine.begin_owned(7);
        engine.cancel_owned(7);
        engine.finish_owned(7, true);
        assert_eq!(engine.telemetry().cancelled, 1);
        assert!(!engine.telemetry().generating);
    }
}
