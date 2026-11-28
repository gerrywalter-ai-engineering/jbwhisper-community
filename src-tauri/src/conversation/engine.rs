//! Conversation intelligence.
//!
//! Watches the transcript and asks a real model, continuously, what is going
//! on: is this a question yet, what kind, what is it about, and does answering
//! it need the vault, the session, or the screen.
//!
//! Three things make it usable during a live conversation rather than after it:
//!
//! * **Debounce.** Transcript deltas arrive many times a second. Evaluating
//!   each one would spend an interview's budget on half-words, so a change
//!   waits for a short quiet period first.
//! * **Cancellation.** A newer transcript makes an in-flight request pointless.
//!   It is aborted rather than awaited, and a late reply carrying an old
//!   version is dropped.
//! * **Versioning.** Every reading is numbered, so the phases above can tell
//!   "the model has not answered yet" from "the model says there is no
//!   question" — two very different things.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{PoisonError, RwLock};
use std::time::Duration;

use serde::Serialize;
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Emitter, Manager as _};
use tokio::sync::{broadcast, watch as cancel_watch, Mutex};

use crate::audio::AudioSource;
use crate::benchmark::Stage;
use crate::compliance::InterviewMode;
use crate::config::ModelRole;
use crate::conversation::state::{schema, InterviewState, QuestionStatus, VersionedState};
use crate::error::Result;
use crate::llm::{ChatMessage, ChatRequest};
use crate::privacy::Provenance;
use crate::speaker::attributed_transcript_label;
use crate::state::AppState;
use crate::stt::events::{SessionState, StampedTranscriptEvent};
use crate::stt::transcript::{TranscriptRevision, TranscriptSourceSnapshot, TranscriptStore};
use crate::stt::TranscriptEvent;

/// A new reading of the conversation.
pub const STATE_EVENT: &str = "conversation://state";
/// A reading could not be made. Surfaced rather than hidden.
pub const ERROR_EVENT: &str = "conversation://error";

/// How long the transcript must sit still before it is worth a request.
///
/// Short enough that a completed question is picked up almost immediately, long
/// enough that a burst of deltas costs one call rather than twenty.
const DEBOUNCE: Duration = Duration::from_millis(180);

/// Committed segments included as context.
///
/// The whole session is never sent: phase 16 gives the model tools to search
/// further back when it decides it needs to.
const CONTEXT_SEGMENTS: usize = 8;
/// Hard request-size bound in Unicode scalar values.
const CONTEXT_MAX_CHARACTERS: usize = 6_000;
/// Conservative token estimate used in addition to the segment limit.
const CONTEXT_MAX_ESTIMATED_TOKENS: usize = 1_800;
const CHARACTERS_PER_ESTIMATED_TOKEN: usize = 4;

const EVENT_CHANNEL_DEPTH: usize = 64;
const SEMANTIC_QUESTION_HISTORY: usize = 256;

/// The production prompt.
///
/// Public so the acceptance suite can exercise exactly what ships rather than
/// a paraphrase of it — a test against a different prompt proves nothing about
/// this one.
pub const SYSTEM_PROMPT: &str = "\
You read a live interview transcript and report what is happening right now.

You are given recent committed lines and, when there is one, a line still being \
spoken. Judge the most recent thing the INTERVIEWER is doing.

Rules:
- A question that is still being spoken is `forming`. One that has been fully \
asked is `complete`. Report `forming` as soon as it is clear a question is \
under way, even mid-sentence, so preparation can begin.
- `questions` lists every distinct thing the interviewer asked in this turn, in \
the order asked. Empty when there is no question.

  Two clauses are two questions when answering one of them well would still \
leave the other unanswered. That is the whole test, and it is about the answer \
rather than the grammar — question marks and 'and' are not evidence either way. \
Most turns hold exactly one ask.

  A shared setup does NOT merge separate asks. An interviewer routinely states \
one scenario and then asks several different things about it. The scenario is \
context for all of them; each ask is still its own. 'Suppose you are running \
this at fifty thousand users with a sub-second budget. Walk me through the \
architecture end to end. Then tell me how you would handle model drift without \
a full re-index. And finally, how would you stop the reranker becoming the \
bottleneck?' is THREE asks, not one, because a complete answer to the \
architecture says nothing about drift and nothing about the reranker. Length \
and a shared subject are not evidence that a turn holds one ask.

  'Then tell me', 'and finally', 'secondly', 'also', 'one more thing' and \
'my other question' usually introduce a further ask. Weigh them against the \
test above rather than trusting them on their own.

  NOT separate questions: a constraint, scale or example attached to a question \
('how would you design a rate limiter — say, for a public API at ten thousand \
requests a second' — one ask, and the scale is a constraint); a restatement \
where the speaker replaced their own wording mid-breath ('what went wrong \
there? I mean, what would you do differently'); clauses that are facets of one \
answer about one thing ('tell me about the outage — what was the blast radius, \
how long, who noticed' — one incident, and telling that story answers all three \
together); a rhetorical question the speaker then answers themselves.

  Separate questions: asks whose answers are genuinely different ('what is your \
experience with Kafka, and have you run it in production' — the second can be \
answered no while the first takes three minutes); several distinct things asked \
about one shared scenario; a second interviewer taking over with their own \
subject.

  When the speaker retracts an ask and replaces it ('how would you shard this? \
actually, forget sharding — how would you avoid needing to'), keep only what \
replaced it. Answering something the interviewer withdrew is worse than missing \
it.

  Write each ask as a sentence that stands on its own. Complete it from the \
earlier conversation when the words alone would be meaningless: after 'we used \
a single-producer ring buffer', a bare 'why that one?' is written out as 'why \
did you choose a single-producer single-consumer ring buffer?'. Carry the \
shared scenario into the ask that needs it rather than leaving it behind. \
Somebody reading one entry with no other context must know what is being asked.

  Write every ask, `active_question` and `answer_goal` in the language the \
interviewer is speaking (German stays German, English stays English). Never \
translate the question.

  Each entry carries its own `answer_goal` — what a useful answer to that \
particular ask must accomplish — and `asked_by` when a panel can be told apart.
- `active_question` is the first entry of `questions`, repeated as a plain \
string. If the question is still forming, write your best reading of it so far. \
Null when there is no question.
- `is_new_question` is true only when the actionable interviewer question is \
semantically different from the previous active interviewer question supplied \
with the transcript. A clarification, correction, rewording, or continuation of \
that question is not new. When there is no previous active question, the first \
actionable question is new. It is false when there is no actionable question.
- `answer_goal` says what the answer must accomplish. `constraints` contains \
only requirements or limits the interviewer actually stated.
- `needs_personal_context` is true when a good answer must describe the \
candidate's own work rather than general knowledge.
- `needs_rag` is true when answering well means searching the candidate's own \
notes. The candidate's history — their projects, decisions, measurements and \
incidents — is recorded in a personal notes vault, and that vault is the only \
place it can be looked up. So whenever `needs_personal_context` is true, \
`needs_rag` is true as well.
- `needs_session_memory` is true when the answer depends on something said \
earlier in this conversation.
- `needs_screen` is true when the speaker refers to something visible, such as \
'this code' or 'what you see here'.
- `screen_fidelity` is `none` when screen context is not needed, `low` for a \
coarse visual reference, and `high` for exact code, text, diagrams, or UI detail.
- `complexity` is how much reasoning a good answer needs, not how long the \
question is.
- `confidence` is between 0 and 1. `specialist_hints` contains at most three \
independent capabilities that could help, and may be empty.
- `interviewer_count` is how many distinct interviewers have spoken so far, \
judged from the conversation itself: names used, hand-offs such as 'I'll pass \
you to', and who asks about what. Do not count the candidate. Use 1 for an \
ordinary one-to-one interview, and only report more when the transcript \
actually shows another interviewer speaking — a name being mentioned is not \
the same as its owner being in the room.
- `current_speaker` is a short label for whoever spoke the most recent \
interviewer material: a name if one has been used, otherwise a role such as \
'the recruiter' or 'the engineer'. Null when they cannot be told apart.

IMPORTANT: `[interviewer]` is a channel, not a person. Everything played \
through the machine arrives under that one label, however many people are in \
the room — a recruiter and an engineer, a narrator and a developer, a whole \
panel. Two consecutive `[interviewer]` lines may be two different people. \
Judge from the content: a change of subject, a hand-off, a self-introduction, \
a different way of speaking. A question asked by the second voice is still a \
question, and reading it as a continuation of the first voice's sentence is \
how it ends up unanswered. `[candidate]` is the person using this application.

Report only what the transcript supports. If the interviewer is making a \
remark rather than asking something, say so: `intent` `statement`, \
`question_status` `none`.";

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationTelemetry {
    pub running: bool,
    /// Readings the model has produced.
    pub evaluations: u64,
    /// Requests abandoned because the transcript moved on.
    pub cancelled: u64,
    pub failures: u64,
    pub last_latency_ms: u64,
    /// Newest meaningful transcript input stored before event broadcast.
    pub transcript_revision: u64,
    /// Transcript revision represented by the latest published state.
    pub published_transcript_revision: u64,
    /// Current semantic interviewer-question revision.
    pub question_revision: u64,
    /// Current ingestion-owned interviewer source revision. Kept under the
    /// existing telemetry field name for renderer compatibility.
    pub evaluation_revision: u64,
    /// Confidence of the newest published understanding, if one exists.
    pub confidence: Option<f64>,
    pub last_cancellation_reason: Option<String>,
    pub last_error: Option<String>,
    pub state: Option<VersionedState>,
}

/// One application-owned semantic question event. Unlike transcript
/// punctuation, this identity comes from the validated understanding model and
/// therefore survives long sessions, rewording, and questions without a final
/// question mark.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticQuestionEvent {
    pub question_revision: u64,
    pub published_version: u64,
    pub transcript_revision: u64,
    pub status: QuestionStatus,
    pub question: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Lifecycle {
    #[default]
    Stopped,
    Running,
    Stopping,
}

impl Lifecycle {
    const fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }

    fn start(&mut self) -> bool {
        match self {
            Self::Stopped => {
                *self = Self::Running;
                true
            }
            Self::Running | Self::Stopping => false,
        }
    }

    fn begin_stop(&mut self) -> bool {
        if self.is_running() {
            *self = Self::Stopping;
            true
        } else {
            false
        }
    }

    fn finish_stop(&mut self) {
        debug_assert_eq!(*self, Self::Stopping);
        *self = Self::Stopped;
    }
}

#[derive(Default)]
struct EngineState {
    lifecycle: Lifecycle,
    watcher: Option<JoinHandle<()>>,
    cancel: Option<cancel_watch::Sender<bool>>,
}

pub struct ConversationEngine {
    inner: Mutex<EngineState>,
    result_gate: std::sync::Mutex<()>,
    running: AtomicBool,
    latest: RwLock<Option<VersionedState>>,
    semantic_questions: RwLock<VecDeque<SemanticQuestionEvent>>,
    last_error: RwLock<Option<String>>,
    version: AtomicU64,
    question_revision: AtomicU64,
    /// The question revision whose turn is on the record: a reading of a
    /// newer one opens a turn, a reading of the same one revises it.
    turn_revision: AtomicU64,
    evaluations: AtomicU64,
    cancelled: AtomicU64,
    failures: AtomicU64,
    last_latency_ms: AtomicU64,
    last_cancellation_reason: RwLock<Option<String>>,
    events: broadcast::Sender<VersionedState>,
    /// Which capture source is treated as the interviewer for this run.
    ///
    /// Held here rather than read from configuration at each use because the
    /// staleness checks in `publish` and `record_failure` are synchronous and
    /// run under a lock, and because a run has to keep the source it started
    /// with: a revision counter that changed source mid-evaluation would
    /// compare two different sequences and drop every reading as stale.
    questions_from: RwLock<AudioSource>,
}

impl std::fmt::Debug for ConversationEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConversationEngine").finish_non_exhaustive()
    }
}

impl Default for ConversationEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl ConversationEngine {
    pub fn new() -> Self {
        let (events, _) = broadcast::channel(EVENT_CHANNEL_DEPTH);
        Self {
            inner: Mutex::new(EngineState::default()),
            result_gate: std::sync::Mutex::new(()),
            running: AtomicBool::new(false),
            latest: RwLock::new(None),
            semantic_questions: RwLock::new(VecDeque::new()),
            last_error: RwLock::new(None),
            version: AtomicU64::new(0),
            question_revision: AtomicU64::new(0),
            turn_revision: AtomicU64::new(0),
            evaluations: AtomicU64::new(0),
            cancelled: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            last_latency_ms: AtomicU64::new(0),
            last_cancellation_reason: RwLock::new(None),
            questions_from: RwLock::new(AudioSource::System),
            events,
        }
    }

    /// Which capture source is being read as the interviewer.
    pub fn questions_from(&self) -> AudioSource {
        *self
            .questions_from
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Point the engine at a different question source.
    ///
    /// Applied to a running engine as well as a stopped one, so somebody who
    /// switches to practice mode mid-session does not have to work out that a
    /// restart was required. The revision counters are per source and were
    /// already being maintained for both, so the next transcript event simply
    /// arrives on the new sequence; readings taken against the old one fail the
    /// staleness check and are dropped, which is the correct outcome — they
    /// describe a speaker who is no longer the one asking.
    pub fn set_questions_from(&self, source: AudioSource) {
        let mut current = self
            .questions_from
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if *current == source {
            return;
        }
        *current = source;
        tracing::info!(
            target: "conversation",
            source = source.as_str(),
            "questions are now read from this source"
        );
    }

    /// Subscribe to readings. Phase 7's retrieval planner uses this.
    pub fn subscribe(&self) -> broadcast::Receiver<VersionedState> {
        self.events.subscribe()
    }

    pub fn latest(&self) -> Option<VersionedState> {
        self.latest
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Semantic questions in chronological order, bounded independently of the
    /// raw transcript. A later publication of the same revision updates its
    /// wording/status rather than fabricating another question.
    pub fn semantic_questions(&self, limit: usize) -> Vec<SemanticQuestionEvent> {
        let questions = self
            .semantic_questions
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let start = questions.len().saturating_sub(limit);
        questions.iter().skip(start).cloned().collect()
    }

    pub fn semantic_questions_before(
        &self,
        question_revision: u64,
        limit: usize,
    ) -> Vec<SemanticQuestionEvent> {
        let questions = self
            .semantic_questions
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        questions
            .iter()
            .filter(|event| event.question_revision < question_revision)
            .rev()
            .take(limit)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }

    fn clear_session_history(&self) {
        self.latest
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        self.semantic_questions
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.question_revision.store(0, Ordering::SeqCst);
    }

    fn retain_semantic_question(&self, reading: &VersionedState) {
        if reading.question_revision > 0 && !reading.state.has_question() {
            self.semantic_questions
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|event| event.question_revision != reading.question_revision);
            return;
        }
        let Some(question) = reading
            .state
            .active_question
            .as_deref()
            .map(str::trim)
            .filter(|question| !question.is_empty())
        else {
            return;
        };
        if reading.question_revision == 0 || !reading.state.has_question() {
            return;
        }
        let mut questions = self
            .semantic_questions
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let event = SemanticQuestionEvent {
            question_revision: reading.question_revision,
            published_version: reading.version,
            transcript_revision: reading.transcript_revision,
            status: reading.state.question_status,
            question: question.to_owned(),
        };
        if let Some(existing) = questions
            .iter_mut()
            .rev()
            .find(|existing| existing.question_revision == reading.question_revision)
        {
            *existing = event;
        } else {
            questions.push_back(event);
            while questions.len() > SEMANTIC_QUESTION_HISTORY {
                questions.pop_front();
            }
        }
    }

    pub async fn is_running(&self) -> bool {
        self.inner.lock().await.lifecycle.is_running()
    }

    /// Start watching the transcript.
    pub async fn start(&self, app: &AppHandle) -> Result<()> {
        app.state::<AppState>().lifecycle.begin();
        // Fail before starting if the role cannot resolve or authenticate.
        let config = app.state::<AppState>().config().await;
        let role = config.models.resolve(ModelRole::ConversationIntelligence)?;
        let secrets = &app.state::<AppState>().secrets;
        if !secrets.is_configured(role.provider)
            && !role
                .fallback()
                .is_some_and(|(provider, _)| secrets.is_configured(provider))
        {
            return Err(crate::error::AppError::MissingCredential {
                provider: role.provider.as_str(),
                env_var: role.provider.env_var(),
            });
        }

        // Which source is asking, for this run.
        //
        // System audio is the interviewer in every mode, Practice included:
        // the questions arrive on the call (or a played recording) and nothing
        // speaks for the interviewer. Practice differs only in who answers —
        // the person on the microphone, or Agent 02 — chosen in the start
        // dialog. A source somebody chose on purpose is kept.
        let questions_from = questions_for(
            config.audio.questions_from,
            app.state::<AppState>()
                .compliance_session()
                .await
                .map(|session| session.mode),
            config.audio.capture_microphone,
        );
        self.set_questions_from(questions_from);

        let mut inner = self.inner.lock().await;
        if !inner.lifecycle.start() {
            return Ok(());
        }
        self.clear_session_history();

        let (cancel, cancel_rx) = cancel_watch::channel(false);
        inner.cancel = Some(cancel);

        let handle = app.clone();
        self.running.store(true, Ordering::SeqCst);
        inner.watcher = Some(tauri::async_runtime::spawn(async move {
            watch(handle, cancel_rx).await;
        }));

        tracing::info!(
            questions_from = questions_from.as_str(),
            // "unset" rather than a value, so the log distinguishes a source
            // somebody chose from one the mode filled in.
            configured = config
                .audio
                .questions_from
                .map_or("unset", crate::audio::AudioSource::as_str),
            "conversation intelligence started"
        );
        Ok(())
    }

    pub async fn stop(&self) {
        // Keep lifecycle ownership through the drain. A concurrent start must
        // wait until this watcher and its evaluation have fully exited.
        let mut inner = self.inner.lock().await;
        if !inner.lifecycle.begin_stop() {
            self.clear_session_history();
            return;
        }
        {
            let _gate = self
                .result_gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            self.running.store(false, Ordering::SeqCst);
        }
        if let Some(cancel) = inner.cancel.take() {
            let _ = cancel.send(true);
        }
        if let Some(watcher) = inner.watcher.take() {
            let _ = watcher.await;
        }
        self.clear_session_history();
        inner.lifecycle.finish_stop();
        tracing::info!("conversation intelligence stopped");
    }

    pub async fn telemetry(&self, transcript: &TranscriptStore) -> ConversationTelemetry {
        ConversationTelemetry {
            running: self.inner.lock().await.lifecycle.is_running(),
            evaluations: self.evaluations.load(Ordering::Relaxed),
            cancelled: self.cancelled.load(Ordering::Relaxed),
            failures: self.failures.load(Ordering::Relaxed),
            last_latency_ms: self.last_latency_ms.load(Ordering::Relaxed),
            transcript_revision: transcript.revision(),
            published_transcript_revision: self
                .latest()
                .map_or(0, |reading| reading.transcript_revision),
            question_revision: self.question_revision.load(Ordering::SeqCst),
            evaluation_revision: transcript.source_revision(self.questions_from()),
            confidence: self.latest().map(|reading| reading.state.confidence),
            last_cancellation_reason: self
                .last_cancellation_reason
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            last_error: self
                .last_error
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            state: self.latest(),
        }
    }

    fn next_version(&self) -> u64 {
        self.version.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn record_cancellation(&self, reason: &'static str) {
        self.cancelled.fetch_add(1, Ordering::Relaxed);
        *self
            .last_cancellation_reason
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(reason.to_owned());
    }

    /// Publish a reading, unless something newer already landed.
    ///
    /// The arguments are the evidence that this reading may be published: the
    /// revisions it was derived from, the version it claims, and the timings
    /// that describe it. Passing them separately is what lets the staleness
    /// check compare them against what has since been published.
    #[allow(clippy::too_many_arguments)]
    fn publish(
        &self,
        app: &AppHandle,
        stamp: EvaluationStamp,
        state: InterviewState,
        provider: String,
        model: String,
        latency_ms: u64,
        used_fallback: bool,
        context: String,
    ) {
        // Pair the lifecycle check with publication. TranscriptStore holds its
        // read guard across the closure below, so ingestion cannot slip between
        // the authoritative interviewer-revision check and event publication.
        let _gate = self
            .result_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let running = self.running.load(Ordering::SeqCst);
        let app_state = app.state::<AppState>();
        let transcript = app_state.transcription.transcript();
        let questions_from = self.questions_from();
        let current_interviewer_revision = transcript.source_revision(questions_from);
        if !evaluation_result_is_current(running, current_interviewer_revision, stamp) {
            if running {
                self.record_cancellation("stale_interviewer_evaluation");
            }
            return;
        }

        let published =
            transcript.with_source_revision(questions_from, stamp.interviewer_revision, || {
                let reading;
                {
                    let mut latest = self.latest.write().unwrap_or_else(PoisonError::into_inner);
                    let current_question_revision = self.question_revision.load(Ordering::SeqCst);
                    let question_revision =
                        next_question_revision(current_question_revision, &state);
                    self.question_revision
                        .store(question_revision, Ordering::SeqCst);

                    reading = VersionedState {
                        version: self.next_version(),
                        transcript_revision: stamp.transcript_revision,
                        question_revision,
                        state,
                        provider,
                        model,
                        latency_ms,
                        used_fallback,
                        context,
                    };
                    // This synchronous barrier is part of the same
                    // transcript/result-gated publication transaction. It
                    // cancels old output before the newer semantic state can
                    // become visible and records the version so queued stale
                    // observers cannot install a run afterwards.
                    app_state.runs.publish_before_broadcast(
                        app,
                        reading.version,
                        reading.question_revision,
                    );
                    self.retain_semantic_question(&reading);
                    *latest = Some(reading.clone());
                }

                self.evaluations.fetch_add(1, Ordering::Relaxed);
                self.last_latency_ms
                    .store(reading.latency_ms, Ordering::Relaxed);
                *self
                    .last_error
                    .write()
                    .unwrap_or_else(PoisonError::into_inner) = None;

                let _ = self.events.send(reading.clone());
                if let Err(error) = app.emit(STATE_EVENT, &reading) {
                    tracing::warn!(%error, "could not publish conversation state");
                }
                self.put_question_on_record(app, &reading);
            });
        if published.is_none() {
            self.record_cancellation("stale_interviewer_evaluation");
        }
    }

    /// A complete question heard on the call goes on the interview record now,
    /// as its own turn, so the ticker and the answer field show it like a
    /// training shows Agent 01's question — answered or not, by Agent 02 or by
    /// the person. A question still forming waits: nothing is processed on
    /// half a sentence.
    fn put_question_on_record(&self, app: &AppHandle, reading: &VersionedState) {
        if reading.state.question_status != QuestionStatus::Complete {
            return;
        }
        // Agent 02 answering on GPT-Live records its own turns as it answers;
        // a second turn from here for the same question was a duplicate.
        if app.state::<AppState>().live.interview_running() {
            return;
        }
        let state = app.state::<AppState>();
        let recorded: Vec<String> = state
            .interview
            .snapshot()
            .turns
            .iter()
            .map(|turn| plain(&turn.question))
            .collect();
        // An ask the interview has already answered is not this turn's
        // question: the reader keeps it at the head of the list while the
        // next one is asked, and the coding task's turn got both.
        let asks: Vec<&str> = reading
            .state
            .questions
            .iter()
            .map(|ask| ask.question.as_str())
            .filter(|ask| state.interview.answered_before(ask).is_none())
            .collect();
        // Every ask answered already: nothing new to put on the record (not the
        // active question again, which is the head of that same list).
        if asks.is_empty() && !reading.state.questions.is_empty() {
            return;
        }
        let Some(question) =
            question_to_record(&asks, reading.state.active_question.as_deref(), &recorded)
        else {
            return;
        };
        let question = question.as_str();
        let is_new = self.turn_revision.load(Ordering::SeqCst) != reading.question_revision;
        let kind = crate::retrieval::kind::classify(question);
        if let Some(opened) = state.interview.question_heard(question, kind, is_new) {
            self.turn_revision
                .store(reading.question_revision, Ordering::SeqCst);
            tracing::info!(target: "conversation", turn = opened.turn_id, "a question from the call is on the record");
            crate::answer::workspace::turn_committed(app, Some(&opened));
        }
    }

    fn record_failure(&self, app: &AppHandle, stamp: EvaluationStamp, message: String) -> bool {
        let _gate = self
            .result_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let running = self.running.load(Ordering::SeqCst);
        let app_state = app.state::<AppState>();
        let transcript = app_state.transcription.transcript();
        let questions_from = self.questions_from();
        let current_interviewer_revision = transcript.source_revision(questions_from);
        if !evaluation_result_is_current(running, current_interviewer_revision, stamp) {
            return false;
        }

        transcript
            .with_source_revision(questions_from, stamp.interviewer_revision, || {
                self.failures.fetch_add(1, Ordering::Relaxed);
                *self
                    .last_error
                    .write()
                    .unwrap_or_else(PoisonError::into_inner) = Some(message.clone());
                // Visible, not swallowed: an interview where understanding has
                // stopped is worth knowing about.
                if let Err(error) = app.emit(ERROR_EVENT, &message) {
                    tracing::warn!(%error, "could not publish conversation error");
                }
            })
            .is_some()
    }

    /// Remove a reading whose only supporting text was discarded by ingestion.
    fn invalidate(&self, app: &AppHandle, transcript: &TranscriptStore, stamp: EvaluationStamp) {
        let _gate = self
            .result_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !self.running.load(Ordering::SeqCst) {
            return;
        }
        let _ = transcript.with_source_revision(
            self.questions_from(),
            stamp.interviewer_revision,
            || {
                let tombstone_version = self.next_version();
                app.state::<AppState>()
                    .runs
                    .invalidate_before_clear(app, tombstone_version);
                *self.latest.write().unwrap_or_else(PoisonError::into_inner) = None;
            },
        );
    }
}

/// A question's words, lower-cased, without punctuation: how two wordings of
/// one question are told to be the same.
fn plain(text: &str) -> String {
    text.split_whitespace()
        .map(|word| {
            word.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// What of a reading goes on the record as the question: its asks that are not
/// there yet, in order. The reader lists every ask of the turn and names the
/// first one the "active question"; a follow-up is appended to that list, so
/// taking the active question gave the old question again and the follow-up
/// never got a turn of its own (live run: three questions, one turn).
fn question_to_record(asks: &[&str], active: Option<&str>, recorded: &[String]) -> Option<String> {
    let new: Vec<&str> = asks
        .iter()
        .copied()
        .map(str::trim)
        .filter(|ask| !ask.is_empty() && !recorded.contains(&plain(ask)))
        .collect();
    if !new.is_empty() {
        return Some(new.join(" "));
    }
    if asks.is_empty() {
        return active.map(str::to_owned);
    }
    // Every ask is on the record already: the reading changes nothing.
    None
}

const fn evaluation_result_is_current(
    running: bool,
    current_interviewer_revision: u64,
    stamp: EvaluationStamp,
) -> bool {
    running && current_interviewer_revision == stamp.interviewer_revision
}

/// Which source asks, given the configured default and the interview mode.
///
/// System audio, in every mode: it is the interviewer — the call, or a
/// recording played into it. Practice used to move the questions to the
/// microphone (you ask, it answers you); it no longer does. In Practice the
/// questions still come from system audio, and the start dialog chooses who
/// answers them: you on the microphone, or Agent 02.
///
/// A source somebody chose (`Some(_)`) is a decision and survives every mode.
const fn questions_for(
    configured: Option<AudioSource>,
    _mode: Option<InterviewMode>,
    _microphone_captured: bool,
) -> AudioSource {
    if let Some(chosen) = configured {
        return chosen;
    }
    AudioSource::System
}

fn next_question_revision(current: u64, state: &InterviewState) -> u64 {
    if state.has_question() && (current == 0 || state.is_new_question) {
        current.saturating_add(1)
    } else {
        current
    }
}

// ---------------------------------------------------------------------------
// Watcher
// ---------------------------------------------------------------------------

/// Follow the transcript, debounce, and evaluate.
async fn watch(app: AppHandle, mut cancel: cancel_watch::Receiver<bool>) {
    let mut transcripts = app.state::<AppState>().transcription.subscribe();
    // Re-read per event, not once for the whole watch.
    //
    // Reading it once was wrong and quietly so. `publish` and `record_failure`
    // check staleness against the *live* value, so after somebody changed the
    // source mid-session the watcher went on scheduling against the old one and
    // every reading it produced failed the check and was dropped as stale. The
    // session did not fail; it just stopped answering, which is the exact
    // symptom this setting exists to remove.
    //
    // One value still governs one evaluation: it is read once per iteration and
    // used consistently within it. A change between iterations cancels whatever
    // is in flight and resets the revision counter, because the counters are per
    // source and the new source's numbering has nothing to do with the old
    // one's — carrying it over would skip the first question asked on it.
    let mut questions_from = app.state::<AppState>().conversation.questions_from();
    // Subscribe before taking the snapshot so an event arriving during startup
    // is queued and cannot make pre-subscription transcript text disappear.
    let initial = app
        .state::<AppState>()
        .transcription
        .transcript()
        .source_snapshot(questions_from);
    let mut last_interviewer_revision = initial.revision.source_revision;
    let mut in_flight = if let Some(scheduled) = initial_evaluation(initial, questions_from) {
        Some(spawn_evaluation(
            app.clone(),
            scheduled.stamp,
            scheduled.trigger,
        ))
    } else {
        // A restart after a provider-side clear must not retain the previous
        // run's reading merely because no new event can replay that clear.
        app.state::<AppState>().conversation.invalidate(
            &app,
            app.state::<AppState>().transcription.transcript(),
            EvaluationStamp::from(initial.revision),
        );
        None
    };

    loop {
        if *cancel.borrow() {
            break;
        }

        let event = tokio::select! {
            changed = cancel.changed() => {
                if changed.is_err() || *cancel.borrow() {
                    break;
                }
                continue;
            }
            event = transcripts.recv() => event,
        };

        {
            let state = app.state::<AppState>();
            let current = state.conversation.questions_from();
            if current != questions_from {
                tracing::info!(
                    target: "conversation",
                    from = questions_from.as_str(),
                    to = current.as_str(),
                    "the question source changed mid-session"
                );
                questions_from = current;
                last_interviewer_revision = 0;
                if let Some(task) = in_flight.take() {
                    cancel_evaluation(&state.conversation, task, "question_source_changed").await;
                }
            }
        }

        match event {
            Ok(event) => {
                let Some(scheduled) = scheduled_evaluation(&event) else {
                    continue;
                };
                if scheduled.trigger.source != questions_from {
                    // Everything else is retained by TranscriptStore for the
                    // next request, but it cannot own or invalidate an
                    // interviewer evaluation already in flight. In an ordinary
                    // interview that is the candidate's own voice, and
                    // generating an answer to it would mean answering their
                    // answers.
                    continue;
                }

                if scheduled.stamp.interviewer_revision == 0
                    || scheduled.stamp.interviewer_revision == last_interviewer_revision
                {
                    continue;
                }
                last_interviewer_revision = scheduled.stamp.interviewer_revision;
                let state = app.state::<AppState>();
                let engine = &state.conversation;
                if let Some(task) = in_flight.take() {
                    cancel_evaluation(engine, task, "newer_interviewer_input").await;
                }

                // Finals are authoritative and must not sit behind the partial
                // debounce. Partials are coalesced by aborting this sleeping
                // task when another meaningful input arrives.
                in_flight = Some(spawn_evaluation(
                    app.clone(),
                    scheduled.stamp,
                    scheduled.trigger,
                ));
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                let state = app.state::<AppState>();
                let snapshot = state
                    .transcription
                    .transcript()
                    .source_snapshot(questions_from);
                let stamp = EvaluationStamp::from(snapshot.revision);
                if stamp.interviewer_revision == 0
                    || stamp.interviewer_revision == last_interviewer_revision
                {
                    continue;
                }
                last_interviewer_revision = stamp.interviewer_revision;
                let engine = &state.conversation;
                if let Some(task) = in_flight.take() {
                    cancel_evaluation(engine, task, "transcript_channel_lagged").await;
                }
                in_flight = Some(spawn_evaluation(
                    app.clone(),
                    stamp,
                    EvaluationTrigger {
                        source: questions_from,
                        final_: false,
                    },
                ));
            }
            Err(broadcast::error::RecvError::Closed) => break,
        }
    }

    if let Some(task) = in_flight {
        cancel_evaluation(
            &app.state::<AppState>().conversation,
            task,
            "conversation_stopped",
        )
        .await;
    }
}

async fn cancel_evaluation(
    engine: &ConversationEngine,
    task: JoinHandle<()>,
    reason: &'static str,
) -> bool {
    task.abort();
    match task.await {
        Err(tauri::Error::JoinError(error)) if error.is_cancelled() => {
            engine.record_cancellation(reason);
            true
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EvaluationStamp {
    transcript_revision: u64,
    interviewer_revision: u64,
}

impl From<TranscriptRevision> for EvaluationStamp {
    fn from(revision: TranscriptRevision) -> Self {
        Self {
            transcript_revision: revision.transcript_revision,
            interviewer_revision: revision.source_revision,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EvaluationTrigger {
    source: AudioSource,
    final_: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ScheduledEvaluation {
    stamp: EvaluationStamp,
    trigger: EvaluationTrigger,
}

fn initial_evaluation(
    snapshot: TranscriptSourceSnapshot,
    questions_from: AudioSource,
) -> Option<ScheduledEvaluation> {
    (snapshot.has_content && snapshot.revision.source_revision > 0).then(|| {
        ScheduledEvaluation {
            stamp: EvaluationStamp::from(snapshot.revision),
            // Existing text has already survived ingestion; do not impose a
            // fresh partial debounce merely because the watcher started late.
            trigger: EvaluationTrigger {
                source: questions_from,
                final_: true,
            },
        }
    })
}

fn scheduled_evaluation(event: &StampedTranscriptEvent) -> Option<ScheduledEvaluation> {
    evaluation_trigger(&event.event).map(|trigger| ScheduledEvaluation {
        stamp: EvaluationStamp {
            transcript_revision: event.transcript_revision,
            interviewer_revision: event.source_revision,
        },
        trigger,
    })
}

fn evaluation_trigger(event: &TranscriptEvent) -> Option<EvaluationTrigger> {
    let (source, meaningful, final_) = match event {
        TranscriptEvent::Partial(partial) => {
            (partial.source, !partial.text.trim().is_empty(), false)
        }
        // A blank final may authoritatively remove nonblank live text. The
        // stamped source revision determines whether that was meaningful.
        TranscriptEvent::Final(final_) => (final_.source, true, true),
        TranscriptEvent::State {
            source,
            state: SessionState::Failed | SessionState::Reconnecting | SessionState::Closed,
            ..
        } => (*source, true, true),
        _ => return None,
    };
    if !meaningful {
        return None;
    }
    Some(EvaluationTrigger { source, final_ })
}

fn spawn_evaluation(
    app: AppHandle,
    stamp: EvaluationStamp,
    trigger: EvaluationTrigger,
) -> JoinHandle<()> {
    tauri::async_runtime::spawn(async move {
        let delay = evaluation_delay(trigger);
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        // Paused. The transcript cannot grow while paused either, so this is
        // belt and braces -- but a reading already in flight when the pause
        // arrived would otherwise land afterwards and be answered, which is
        // exactly the surprise a pause button exists to prevent.
        if app
            .state::<AppState>()
            .paused
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return;
        }
        if let Err(error) = evaluate(&app, stamp).await {
            tracing::warn!(target: "conversation", %error, "evaluation failed");
            app.state::<AppState>()
                .conversation
                .record_failure(&app, stamp, error.to_string());
        }
    })
}

const fn evaluation_delay(trigger: EvaluationTrigger) -> Duration {
    if trigger.final_ {
        Duration::ZERO
    } else {
        DEBOUNCE
    }
}

/// One reading of the current transcript.
async fn evaluate(app: &AppHandle, stamp: EvaluationStamp) -> Result<()> {
    let state = app.state::<AppState>();
    let context = build_context(app);

    // Nothing said yet is not a question the model needs to answer.
    if context.trim().is_empty() {
        state
            .conversation
            .invalidate(app, state.transcription.transcript(), stamp);
        return Ok(());
    }

    let config = state.config().await;
    let previous = state.conversation.latest();
    let request = state_request_with_previous(
        &context,
        previous
            .as_ref()
            .and_then(|reading| reading.state.active_question.as_deref()),
        previous
            .as_ref()
            .map_or(0, |reading| reading.question_revision),
    );

    let reading = state.benchmarks.start(Stage::TranscriptToQuestion);
    let outcome = state
        .llm
        .complete::<InterviewState>(&config, &state.secrets, &request)
        .await?;
    // Recorded only on success: a failed reading is a reliability number, not
    // a latency one, and letting it land here would report the timeout as how
    // long question detection takes.
    reading.finish();

    let mut understood = outcome.value;
    understood.normalize();
    understood
        .validate()
        .map_err(crate::error::AppError::validation)?;

    // The watcher usually aborts stale calls before they return. This second
    // check closes the race where a request completes just as a newer input is
    // received.
    state.conversation.publish(
        app,
        stamp,
        understood,
        outcome.provider.as_str().to_owned(),
        outcome.model,
        outcome.latency_ms,
        outcome.used_fallback,
        context,
    );

    Ok(())
}

/// The request that reads a transcript.
///
/// One function so the acceptance suite and production send the same prompt,
/// the same schema and the same sampling settings.
pub fn state_request(context: &str) -> ChatRequest {
    state_request_with_previous(context, None, 0)
}

/// Build a reading request with the previous semantic question made explicit.
/// The model, rather than application string comparison, owns the decision
/// whether the current wording is a new question.
pub fn state_request_with_previous(
    context: &str,
    previous_question: Option<&str>,
    previous_question_revision: u64,
) -> ChatRequest {
    let previous = previous_question.map_or_else(
        || "none".to_owned(),
        |question| format!("revision {previous_question_revision}: {question}"),
    );
    ChatRequest::new(
        ModelRole::ConversationIntelligence,
        vec![
            ChatMessage::system(SYSTEM_PROMPT),
            ChatMessage::user(format!(
                "Previous active interviewer question: {previous}\n\nTranscript so far:\n\n{context}"
            )),
        ],
    )
    .with_schema(schema())
    // Low, not zero: this is a judgement, and a little sampling recovers from
    // an occasional malformed reply on retry.
    .with_temperature(0.1)
    .with_max_output_tokens(600)
    // The transcript is this interview's own words: local content, and the
    // inspector should say so even though no note was involved.
    .with_provenance(Provenance {
        session_turns: context
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count(),
        ..Provenance::default()
    })
}

/// The transcript the model is shown: recent committed lines plus what is
/// currently being said.
fn build_context(app: &AppHandle) -> String {
    // Bound to a name: the transcript borrows from the managed state, so the
    // guard has to outlive it.
    let state = app.state::<AppState>();
    let transcript = state.transcription.transcript();
    // The prompt tells the model to judge what the INTERVIEWER is doing, so
    // which source wears that label decides what it answers. Getting this wrong
    // in practice mode would label the only speaker "candidate" and the model
    // would correctly report that no interviewer has asked anything.
    let questions_from = state.conversation.questions_from();
    let mut lines = Vec::new();

    for segment in transcript.recent(CONTEXT_SEGMENTS) {
        lines.push(format!(
            "[{}] {}",
            attributed_transcript_label(segment.source, segment.speaker.as_ref(), questions_from,),
            segment.text.trim()
        ));
    }

    for source in AudioSource::ALL {
        if let Some(live) = transcript.live(*source) {
            let text = live.text.trim();
            if !text.is_empty() {
                lines.push(format!(
                    "[{}, still speaking] {text}",
                    attributed_transcript_label(*source, live.speaker.as_ref(), questions_from,)
                ));
            }
        }
    }

    bound_context(lines)
}

fn estimated_tokens(character_count: usize) -> usize {
    character_count.div_ceil(CHARACTERS_PER_ESTIMATED_TOKEN)
}

/// Keep the newest transcript material within both character and conservative
/// token-estimate limits. All slicing is performed over `char`s, so multi-byte
/// UTF-8 text can never be split into an invalid string.
fn bound_context(lines: Vec<String>) -> String {
    let effective_character_limit = CONTEXT_MAX_CHARACTERS
        .min(CONTEXT_MAX_ESTIMATED_TOKENS.saturating_mul(CHARACTERS_PER_ESTIMATED_TOKEN));
    let mut remaining = effective_character_limit;
    let mut kept = Vec::new();

    for line in lines.into_iter().rev() {
        if remaining == 0 {
            break;
        }
        let separator = usize::from(!kept.is_empty());
        if remaining <= separator {
            break;
        }
        remaining -= separator;

        let character_count = line.chars().count();
        let keep = character_count.min(remaining);
        let bounded = if keep == character_count {
            line
        } else {
            line.chars()
                .skip(character_count - keep)
                .collect::<String>()
        };
        remaining -= keep;
        kept.push(bounded);
    }

    kept.reverse();
    let context = kept.join("\n");
    debug_assert!(context.chars().count() <= CONTEXT_MAX_CHARACTERS);
    debug_assert!(estimated_tokens(context.chars().count()) <= CONTEXT_MAX_ESTIMATED_TOKENS);
    context
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::speaker_label;
    use crate::conversation::state::{Complexity, Intent, QuestionStatus, ScreenFidelity};
    use crate::stt::events::{SessionState, TranscriptFinal, TranscriptPartial};

    fn stamped(
        event: TranscriptEvent,
        transcript_revision: u64,
        source_revision: u64,
    ) -> StampedTranscriptEvent {
        StampedTranscriptEvent {
            event,
            transcript_revision,
            source_revision,
            attribution_revision: crate::speaker::AttributionRevision::default(),
        }
    }

    fn question_state(question: &str, is_new_question: bool) -> InterviewState {
        InterviewState {
            questions: Vec::new(),
            intent: Intent::Question,
            question_status: QuestionStatus::Complete,
            is_new_question,
            active_question: Some(question.to_owned()),
            answer_goal: Some("Answer the question".into()),
            constraints: Vec::new(),
            topics: Vec::new(),
            needs_rag: false,
            needs_personal_context: false,
            needs_session_memory: false,
            needs_screen: false,
            screen_fidelity: ScreenFidelity::None,
            complexity: Complexity::Low,
            confidence: 1.0,
            specialist_hints: Vec::new(),
            interviewer_count: 1,
            current_speaker: None,
        }
    }

    #[test]
    fn system_audio_is_the_interviewer() {
        // The whole premise: their voice is being played, not spoken into a mic.
        assert_eq!(
            speaker_label(AudioSource::System, AudioSource::System),
            "interviewer"
        );
        assert_eq!(
            speaker_label(AudioSource::Microphone, AudioSource::System),
            "candidate"
        );
    }

    #[test]
    fn transcript_events_trigger_a_reading() {
        let partial = TranscriptEvent::Partial(TranscriptPartial {
            source: AudioSource::System,
            text: "could you".into(),
            started_at_ms: 0,
            received_at_ms: 0,
            speaker: None,
            overlap_group: None,
            attribution_pending: false,
            attribution_revision: crate::speaker::AttributionRevision::default(),
        });
        assert_eq!(
            evaluation_trigger(&partial),
            Some(EvaluationTrigger {
                source: AudioSource::System,
                final_: false
            })
        );

        let final_ = TranscriptEvent::Final(TranscriptFinal {
            source: AudioSource::System,
            text: "could you explain?".into(),
            started_at_ms: 0,
            received_at_ms: 0,
            final_: true,
            speaker: None,
            overlap_group: None,
            attribution_pending: false,
            attribution_revision: crate::speaker::AttributionRevision::default(),
        });
        assert_eq!(
            evaluation_trigger(&final_),
            Some(EvaluationTrigger {
                source: AudioSource::System,
                final_: true
            })
        );
    }

    #[test]
    fn a_reconnect_is_an_immediate_clear_trigger() {
        let state = TranscriptEvent::State {
            source: AudioSource::System,
            state: SessionState::Reconnecting,
            provider: "openai".into(),
            model: "m".into(),
            message: None,
        };
        assert_eq!(
            evaluation_trigger(&state),
            Some(EvaluationTrigger {
                source: AudioSource::System,
                final_: true,
            })
        );

        let speech = TranscriptEvent::SpeechStarted {
            source: AudioSource::System,
            at_ms: 0,
        };
        assert!(evaluation_trigger(&speech).is_none());
    }

    #[test]
    fn versions_increase_so_a_late_reply_can_be_recognised_as_stale() {
        let engine = ConversationEngine::new();
        assert_eq!(engine.next_version(), 1);
        assert_eq!(engine.next_version(), 2);
        assert_eq!(engine.next_version(), 3);
    }

    #[test]
    fn a_new_engine_has_no_reading_yet() {
        // Distinct from "the model says there is no question".
        assert!(ConversationEngine::new().latest().is_none());
    }

    #[test]
    fn the_system_prompt_asks_for_forming_questions_explicitly() {
        // Speculative retrieval in phase 17 depends on this behaviour.
        assert!(SYSTEM_PROMPT.contains("forming"));
        assert!(SYSTEM_PROMPT.contains("mid-sentence"));
    }

    #[test]
    fn the_debounce_is_short_enough_to_feel_immediate() {
        assert_eq!(DEBOUNCE, Duration::from_millis(180));
        assert_eq!(
            evaluation_delay(EvaluationTrigger {
                source: AudioSource::System,
                final_: false,
            }),
            DEBOUNCE
        );
        assert_eq!(
            evaluation_delay(EvaluationTrigger {
                source: AudioSource::System,
                final_: true,
            }),
            Duration::ZERO,
            "finals must evaluate immediately"
        );
    }

    #[test]
    fn queued_partial_then_final_keeps_the_final_immediate() {
        let partial = stamped(
            TranscriptEvent::Partial(TranscriptPartial {
                source: AudioSource::System,
                text: "could you".into(),
                started_at_ms: 0,
                received_at_ms: 1,
                speaker: None,
                overlap_group: None,
                attribution_pending: false,
                attribution_revision: crate::speaker::AttributionRevision::default(),
            }),
            4,
            2,
        );
        let final_ = stamped(
            TranscriptEvent::Final(TranscriptFinal {
                source: AudioSource::System,
                text: "Could you explain?".into(),
                started_at_ms: 0,
                received_at_ms: 2,
                final_: true,
                speaker: None,
                overlap_group: None,
                attribution_pending: false,
                attribution_revision: crate::speaker::AttributionRevision::default(),
            }),
            5,
            3,
        );

        let partial_schedule = scheduled_evaluation(&partial).expect("partial schedules");
        let final_schedule = scheduled_evaluation(&final_).expect("final schedules");
        assert_eq!(partial_schedule.stamp.interviewer_revision, 2);
        assert_eq!(evaluation_delay(partial_schedule.trigger), DEBOUNCE);
        assert_eq!(final_schedule.stamp.interviewer_revision, 3);
        assert_eq!(evaluation_delay(final_schedule.trigger), Duration::ZERO);
    }

    #[test]
    fn queued_final_then_new_partial_keeps_the_partial_debounced() {
        let final_ = stamped(
            TranscriptEvent::Final(TranscriptFinal {
                source: AudioSource::System,
                text: "First question?".into(),
                started_at_ms: 0,
                received_at_ms: 1,
                final_: true,
                speaker: None,
                overlap_group: None,
                attribution_pending: false,
                attribution_revision: crate::speaker::AttributionRevision::default(),
            }),
            7,
            4,
        );
        let partial = stamped(
            TranscriptEvent::Partial(TranscriptPartial {
                source: AudioSource::System,
                text: "and a follow".into(),
                started_at_ms: 2,
                received_at_ms: 3,
                speaker: None,
                overlap_group: None,
                attribution_pending: false,
                attribution_revision: crate::speaker::AttributionRevision::default(),
            }),
            8,
            5,
        );

        let final_schedule = scheduled_evaluation(&final_).expect("final schedules");
        let partial_schedule = scheduled_evaluation(&partial).expect("partial schedules");
        assert_eq!(evaluation_delay(final_schedule.trigger), Duration::ZERO);
        assert_eq!(final_schedule.stamp.interviewer_revision, 4);
        assert_eq!(evaluation_delay(partial_schedule.trigger), DEBOUNCE);
        assert_eq!(partial_schedule.stamp.interviewer_revision, 5);
    }

    #[test]
    fn source_snapshot_supports_pre_subscription_initial_evaluation() {
        let transcript = TranscriptStore::new();
        transcript.push_delta(AudioSource::System, "question already present", 1);

        let initial = transcript.source_snapshot(AudioSource::System);
        let scheduled =
            initial_evaluation(initial, AudioSource::System).expect("stored context schedules");
        assert_eq!(
            scheduled.stamp,
            EvaluationStamp {
                transcript_revision: 1,
                interviewer_revision: 1,
            }
        );
        assert_eq!(evaluation_delay(scheduled.trigger), Duration::ZERO);

        let empty = TranscriptStore::new().source_snapshot(AudioSource::System);
        assert!(initial_evaluation(empty, AudioSource::System).is_none());
    }

    #[test]
    fn blank_partials_do_not_trigger_input() {
        let blank = TranscriptEvent::Partial(TranscriptPartial {
            source: AudioSource::System,
            text: "   ".into(),
            started_at_ms: 0,
            received_at_ms: 0,
            speaker: None,
            overlap_group: None,
            attribution_pending: false,
            attribution_revision: crate::speaker::AttributionRevision::default(),
        });
        assert!(evaluation_trigger(&blank).is_none());
    }

    #[test]
    fn candidate_input_remains_distinct_from_interviewer_input() {
        let candidate = TranscriptEvent::Final(TranscriptFinal {
            source: AudioSource::Microphone,
            text: "I would start with metrics.".into(),
            started_at_ms: 0,
            received_at_ms: 0,
            final_: true,
            speaker: None,
            overlap_group: None,
            attribution_pending: false,
            attribution_revision: crate::speaker::AttributionRevision::default(),
        });
        assert_eq!(
            evaluation_trigger(&candidate)
                .expect("meaningful candidate context")
                .source,
            AudioSource::Microphone
        );
    }

    #[test]
    fn candidate_input_advances_raw_context_without_invalidating_interviewer_work() {
        let transcript = TranscriptStore::new();
        transcript.push_delta(AudioSource::System, "question", 1);
        let interviewer =
            EvaluationStamp::from(transcript.source_snapshot(AudioSource::System).revision);
        transcript.push_delta(AudioSource::Microphone, "answer", 2);
        transcript.push_delta(AudioSource::Aux, "aside", 3);

        assert_eq!(interviewer.transcript_revision, 1);
        assert_eq!(transcript.revision(), 3);
        assert!(evaluation_result_is_current(
            true,
            transcript.source_revision(AudioSource::System),
            interviewer
        ));

        transcript.push_delta(AudioSource::System, " continued", 4);
        assert!(!evaluation_result_is_current(
            true,
            transcript.source_revision(AudioSource::System),
            interviewer
        ));
    }

    #[test]
    fn stale_or_stopped_results_and_failures_are_rejected() {
        let stamp = EvaluationStamp {
            transcript_revision: 7,
            interviewer_revision: 3,
        };
        assert!(evaluation_result_is_current(true, 3, stamp));
        assert!(!evaluation_result_is_current(true, 4, stamp));
        assert!(!evaluation_result_is_current(false, 3, stamp));
    }

    #[test]
    fn a_follow_up_appended_to_the_asks_gets_its_own_turn() {
        let q1 = "Walk me through the orchestration layer.";
        let f1 = "And what happens when an agent fails halfway?";
        // First reading: one ask, nothing recorded yet.
        assert_eq!(
            question_to_record(&[q1], Some(q1), &[]).as_deref(),
            Some(q1)
        );
        // The follow-up is appended; the active question is still the first.
        let recorded = vec![plain(q1)];
        assert_eq!(
            question_to_record(&[q1, f1], Some(q1), &recorded).as_deref(),
            Some(f1)
        );
        // Read again with both on the record: nothing new.
        let both = vec![plain(q1), plain(f1)];
        assert_eq!(question_to_record(&[q1, f1], Some(q1), &both), None);
        // A wording that differs only in case and punctuation is the same ask.
        assert_eq!(
            question_to_record(
                &["walk me through the orchestration layer"],
                None,
                &recorded
            ),
            None
        );
        // Two asks at once, neither recorded: one turn holding both.
        assert_eq!(
            question_to_record(&[q1, f1], Some(q1), &[]).as_deref(),
            Some(format!("{q1} {f1}").as_str())
        );
        // An older reading with no list falls back to the active question.
        assert_eq!(question_to_record(&[], Some(q1), &[]).as_deref(), Some(q1));
    }

    #[test]
    fn practice_reads_the_questions_from_system_audio() {
        // Practice is system audio as the interviewer, with no agent asking;
        // who answers is a separate choice (microphone or Agent 02).
        for microphone in [true, false] {
            assert_eq!(
                questions_for(None, Some(InterviewMode::Practice), microphone),
                AudioSource::System
            );
        }
    }

    #[test]
    fn a_source_somebody_chose_survives_practice_mode() {
        // The regression, and it was a real interview that found it. An
        // interviewer arrives on system audio -- a call, a meeting, a recording
        // being played -- and the candidate answers into the microphone. That
        // is the ordinary arrangement, and choosing it used to be undone the
        // moment a practice session started, because a deliberate `system` and
        // an unset `system` were the same value. The application then read the
        // candidate's own voice as the interviewer and answered them.
        assert_eq!(
            questions_for(
                Some(AudioSource::System),
                Some(InterviewMode::Practice),
                true
            ),
            AudioSource::System,
            "a chosen source is a decision, not a default to be overridden"
        );

        // Every other choice survives too, for the same reason.
        for chosen in [AudioSource::Microphone, AudioSource::Aux] {
            assert_eq!(
                questions_for(Some(chosen), Some(InterviewMode::Practice), true),
                chosen,
                "{chosen:?} was chosen and must be kept"
            );
        }
    }

    #[test]
    fn every_other_mode_leaves_the_question_source_alone() {
        for mode in [
            InterviewMode::Training,
            InterviewMode::VerifiedAiLive,
            InterviewMode::RestrictedLive,
        ] {
            assert_eq!(
                questions_for(None, Some(mode), true),
                AudioSource::System,
                "{mode:?} must not move the question source"
            );
        }

        // No session authorised yet is not Practice either.
        assert_eq!(questions_for(None, None, true), AudioSource::System);
    }

    #[test]
    fn an_engine_reads_system_audio_as_the_interviewer_until_told_otherwise() {
        // The interview default has to survive a fresh engine with no
        // configuration read yet: a default of "microphone" would answer the
        // candidate's own words in the seconds before `start` sets it.
        let engine = ConversationEngine::new();
        assert_eq!(engine.questions_from(), AudioSource::System);

        engine.set_questions_from(AudioSource::Microphone);
        assert_eq!(engine.questions_from(), AudioSource::Microphone);

        // Setting the same source twice is not a change, and must not be
        // reported as one.
        engine.set_questions_from(AudioSource::Microphone);
        assert_eq!(engine.questions_from(), AudioSource::Microphone);

        engine.set_questions_from(AudioSource::System);
        assert_eq!(engine.questions_from(), AudioSource::System);
    }

    #[test]
    fn only_the_question_source_schedules_an_evaluation() {
        // The bug this whole setting exists for: a question spoken into the
        // microphone was transcribed, shown on the ticker, and never answered,
        // because the watcher compares the trigger source against one source
        // and drops everything else.
        let spoken = |source| {
            scheduled_evaluation(&StampedTranscriptEvent {
                event: TranscriptEvent::Final(TranscriptFinal {
                    source,
                    text: "why does it not work?".into(),
                    started_at_ms: 0,
                    received_at_ms: 0,
                    final_: true,
                    speaker: None,
                    overlap_group: None,
                    attribution_pending: false,
                    attribution_revision: crate::speaker::AttributionRevision::default(),
                }),
                transcript_revision: 2,
                source_revision: 1,
                attribution_revision: crate::speaker::AttributionRevision::default(),
            })
            .expect("a final always schedules")
            .trigger
            .source
        };

        // In an ordinary interview the microphone is refused and system audio
        // accepted; in practice mode it is the other way round.
        assert_eq!(spoken(AudioSource::Microphone), AudioSource::Microphone);
        assert_ne!(spoken(AudioSource::Microphone), AudioSource::System);
        assert_eq!(spoken(AudioSource::System), AudioSource::System);
    }

    #[test]
    fn lifecycle_transitions_prevent_start_while_stopping() {
        let mut lifecycle = Lifecycle::Stopped;
        assert!(lifecycle.start());
        assert!(!lifecycle.start());
        assert!(lifecycle.begin_stop());
        assert!(!lifecycle.start(), "stopping cannot be restarted");
        lifecycle.finish_stop();
        assert!(lifecycle.start(), "restart is allowed after the drain");
    }

    #[test]
    fn telemetry_revision_fields_serialize_as_camel_case() {
        let telemetry = ConversationTelemetry {
            running: true,
            evaluations: 1,
            cancelled: 2,
            failures: 3,
            last_latency_ms: 4,
            transcript_revision: 5,
            published_transcript_revision: 4,
            question_revision: 2,
            evaluation_revision: 3,
            confidence: Some(0.75),
            last_cancellation_reason: None,
            last_error: None,
            state: None,
        };
        let value = serde_json::to_value(telemetry).expect("telemetry serializes");
        assert_eq!(value["transcriptRevision"], 5);
        assert_eq!(value["publishedTranscriptRevision"], 4);
        assert_eq!(value["evaluationRevision"], 3);
        assert_eq!(value["confidence"], 0.75);
        assert!(value.get("transcript_revision").is_none());
    }

    #[test]
    fn model_signal_is_authoritative_for_semantic_question_revision() {
        let first = question_state("How do retries work?", false);
        assert_eq!(
            next_question_revision(0, &first),
            1,
            "the first question is revision one"
        );

        let continuation = question_state("And how do retries work under load?", false);
        assert_eq!(
            next_question_revision(7, &continuation),
            7,
            "changed wording cannot override the model's continuation judgement"
        );

        let semantically_new = question_state("How do retries work?", true);
        assert_eq!(
            next_question_revision(7, &semantically_new),
            8,
            "equivalent wording still advances when the model identifies a new turn"
        );
    }

    #[test]
    fn semantic_question_history_does_not_depend_on_punctuation() {
        let engine = ConversationEngine::new();
        let reading = |version, question_revision, question: &str| VersionedState {
            version,
            transcript_revision: version,
            question_revision,
            state: question_state(question, question_revision > 1),
            provider: "test".to_owned(),
            model: "test".to_owned(),
            latency_ms: 1,
            used_fallback: false,
            context: question.to_owned(),
        };

        engine.retain_semantic_question(&reading(1, 1, "Tell me about your retry design"));
        engine.retain_semantic_question(&reading(2, 1, "Tell me about that retry design"));
        engine.retain_semantic_question(&reading(3, 2, "How did it behave under load"));

        let questions = engine.semantic_questions(20);
        assert_eq!(questions.len(), 2, "same-revision wording is updated");
        assert_eq!(questions[0].question, "Tell me about that retry design");
        assert_eq!(questions[1].question_revision, 2);
        assert_eq!(
            engine.semantic_questions_before(2, 20)[0].question_revision,
            1
        );
    }

    #[test]
    fn semantic_history_removes_invalidated_revision_and_resets_with_session() {
        let engine = ConversationEngine::new();
        let mut reading = VersionedState {
            version: 1,
            transcript_revision: 1,
            question_revision: 1,
            state: question_state("Tell me about the migration", true),
            provider: "test".to_owned(),
            model: "test".to_owned(),
            latency_ms: 1,
            used_fallback: false,
            context: String::new(),
        };
        engine.retain_semantic_question(&reading);
        reading.state.question_status = QuestionStatus::None;
        reading.state.active_question = None;
        engine.retain_semantic_question(&reading);
        assert!(engine.semantic_questions(10).is_empty());

        reading.state = question_state("Another question", true);
        engine.retain_semantic_question(&reading);
        engine.clear_session_history();
        assert!(engine.latest().is_none());
        assert!(engine.semantic_questions(10).is_empty());
        assert_eq!(engine.question_revision.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn request_includes_previous_question_for_model_comparison() {
        let request = state_request_with_previous(
            "[interviewer] Could you continue?",
            Some("Explain your retry design."),
            4,
        );
        let user = &request.messages[1].content;
        assert!(user.contains("revision 4: Explain your retry design."));
        assert!(user.contains("[interviewer] Could you continue?"));
    }

    #[test]
    fn context_is_bounded_and_utf8_safe() {
        let newest = format!("[interviewer] {}", "🦀".repeat(CONTEXT_MAX_CHARACTERS * 2));
        let context = bound_context(vec!["[candidate] old".into(), newest]);
        let characters = context.chars().count();
        assert!(characters <= CONTEXT_MAX_CHARACTERS);
        assert!(estimated_tokens(characters) <= CONTEXT_MAX_ESTIMATED_TOKENS);
        assert!(context.is_char_boundary(context.len()));
        assert!(context.ends_with('🦀'));
        assert!(!context.contains("old"), "newest material wins the bound");
    }

    #[tokio::test]
    async fn completed_evaluation_is_not_counted_as_cancelled() {
        let engine = ConversationEngine::new();
        let task = tauri::async_runtime::spawn(async {});
        tokio::time::timeout(Duration::from_secs(1), async {
            while !task.inner().is_finished() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("evaluation should finish");

        assert!(!cancel_evaluation(&engine, task, "test").await);
        assert_eq!(engine.cancelled.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn active_evaluation_is_aborted_awaited_and_counted_once() {
        let engine = ConversationEngine::new();
        let task = tauri::async_runtime::spawn(async {
            std::future::pending::<()>().await;
        });

        assert!(cancel_evaluation(&engine, task, "test").await);
        assert_eq!(engine.cancelled.load(Ordering::Relaxed), 1);
    }
}
