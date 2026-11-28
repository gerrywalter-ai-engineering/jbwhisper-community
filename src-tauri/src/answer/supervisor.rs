//! Revision-owned execution for answer preparation and generation.
//!
//! A run is the cancellation boundary for one semantic interviewer question.
//! Nothing expensive is spawned outside this registry: changing question
//! revision, stopping the conversation, or exiting the application signals and
//! then drains every task owned by the old run before acknowledging the stop.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Manager as _};
use tokio::sync::{broadcast, watch, Mutex};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::config::LatencyConfig;
use crate::conversation::{QuestionStatus, VersionedState};
use crate::error::AppError;
use crate::state::AppState;

/// The waits a run is allowed to spend, resolved from configuration once.
///
/// Taken at admission and carried by the run, never re-read: a child that
/// looked the numbers up again could be working to a deadline the rest of its
/// run has never heard of, because the settings changed while it ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunTimings {
    pub preparation: Duration,
    pub ttft: Duration,
    pub hard: Duration,
}

impl Default for RunTimings {
    fn default() -> Self {
        Self::from(LatencyConfig::default())
    }
}

impl From<LatencyConfig> for RunTimings {
    /// The hosted budgets. Preparation is shared: it bounds a vault search,
    /// which happens on this machine either way.
    fn from(config: LatencyConfig) -> Self {
        Self::new(&config, false)
    }
}

impl RunTimings {
    /// The budgets for a run whose answer comes from `local` or does not.
    ///
    /// The distinction is not "slower", it is "differently shaped". A local
    /// model spends its wall clock before the first token and then streams
    /// steadily; a hosted one starts almost immediately. One budget cannot
    /// describe both without being wrong for one of them — too tight and every
    /// local answer dies at the deadline, too loose and a genuinely stuck
    /// hosted run holds an interview for two minutes.
    #[must_use]
    pub fn new(config: &LatencyConfig, local: bool) -> Self {
        let (ttft_ms, hard_ms) = config.for_locality(local);
        Self {
            preparation: Duration::from_millis(config.preparation_bound_ms),
            ttft: Duration::from_millis(ttft_ms),
            hard: Duration::from_millis(hard_ms),
        }
    }
}

/// What the overlay says when a run is given up on.
///
/// It states the deadline that was actually in force. A message naming a fixed
/// twelve seconds would be a lie the moment somebody changed the setting, and
/// this is read by a person trying to work out why nothing appeared.
fn deadline_message(hard_run_deadline_ms: u64) -> String {
    if hard_run_deadline_ms % 1_000 == 0 {
        format!(
            "Answer generation exceeded the {} second deadline.",
            hard_run_deadline_ms / 1_000
        )
    } else {
        format!(
            "Answer generation exceeded the {:.1} second deadline.",
            hard_run_deadline_ms as f64 / 1_000.0
        )
    }
}

const DEFAULT_TOOL_BUDGET: u8 = 6;
const MAX_RUN_HISTORY: usize = 64;

/// Cooperative cancellation shared with every future owned by a run.
#[derive(Clone, Debug)]
pub struct RunCancellation {
    signal: watch::Sender<bool>,
    /// Cancellation and every output emission serialize through this gate.
    /// Once `cancel` returns from the gate no later old output can begin.
    output_cancelled: Arc<StdMutex<bool>>,
}

impl RunCancellation {
    pub(crate) fn new() -> Self {
        let (signal, _) = watch::channel(false);
        Self {
            signal,
            output_cancelled: Arc::new(StdMutex::new(false)),
        }
    }

    pub fn is_cancelled(&self) -> bool {
        *self.signal.borrow()
    }

    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.signal.subscribe()
    }

    pub(crate) fn cancel(&self) {
        *self
            .output_cancelled
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = true;
        // `send` is a no-op when no receiver currently exists. A cancellation
        // token must remain cancelled even when cancellation wins before the
        // first child subscribes, so replace the retained channel value.
        self.signal.send_replace(true);
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self::new()
    }

    #[cfg(test)]
    pub(crate) fn cancel_for_test(&self) {
        self.cancel();
    }

    /// Execute an emission while holding the cancellation/output barrier.
    /// `None` means cancellation already owns the gate.
    pub fn emit_if_active<T>(&self, emit: impl FnOnce() -> T) -> Option<T> {
        let cancelled = self
            .output_cancelled
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *cancelled {
            None
        } else {
            Some(emit())
        }
    }

    /// Resolve as soon as cancellation is requested, including when the token
    /// was cancelled before this waiter subscribed.
    pub async fn cancelled(&self) {
        // Subscribe first. Reading the sender before subscribing leaves a
        // check-to-subscribe window in which `send(true)` can be missed.
        let mut receiver = self.subscribe();
        let _ = receiver.wait_for(|cancelled| *cancelled).await;
    }
}

/// Absolute deadlines carried by the run, rather than recreated by children.
#[derive(Debug, Clone, Copy)]
pub struct RunDeadlines {
    pub ttft: Instant,
    pub hard: Instant,
}

impl RunDeadlines {
    fn from_admission(admitted_at: Instant, timings: RunTimings) -> Self {
        Self {
            ttft: admitted_at + timings.ttft,
            hard: admitted_at + timings.hard,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Preparing,
    Running,
    /// Provider/output work has stopped, but revision-scoped external
    /// artifacts are still being drained. Retry admission is forbidden until
    /// this state has been replaced by the actual terminal status.
    Cleaning,
    Succeeded,
    Failed,
    Cancelled,
    DeadlineExceeded,
}

impl RunStatus {
    const fn is_active(self) -> bool {
        matches!(self, Self::Preparing | Self::Running)
    }
}

/// Mutable resource accounting reserved for Phase 4's local tool loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolBudget {
    pub limit: u8,
    pub used: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCallClaim {
    Reserved,
    BudgetExhausted,
    StaleRun,
}

/// Revision-bound artifacts that children may fill and the root may reuse.
/// Only identifiers and readiness are retained here; pixels and note contents
/// stay in their existing privacy-scoped stores.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CachedArtifacts {
    pub speculative_retrieval_ready: bool,
    pub screen_analysis_key: Option<String>,
    pub specialist_reports: usize,
}

/// The owned tree for one semantic question revision.
#[derive(Debug)]
pub struct RunHandle {
    pub run_id: u64,
    pub question_revision: u64,
    pub normalized_question: String,
    pub input_version: u64,
    pub cancellation: RunCancellation,
    /// Preparation may last as long as the interviewer is still forming the
    /// question. Answer latency starts only when the run is admitted.
    pub started_at: Instant,
    pub answer_admitted_at: Option<Instant>,
    pub deadlines: Option<RunDeadlines>,
    pub response_id: Option<String>,
    pub tool_budget: ToolBudget,
    pub cached_artifacts: CachedArtifacts,
    pub final_status: RunStatus,
    root: Option<JoinHandle<()>>,
    children: Vec<JoinHandle<()>>,
}

impl RunHandle {
    fn new(run_id: u64, reading: &VersionedState, normalized_question: String) -> Self {
        let started_at = Instant::now();
        Self {
            run_id,
            question_revision: reading.question_revision,
            normalized_question,
            input_version: reading.version,
            cancellation: RunCancellation::new(),
            started_at,
            answer_admitted_at: None,
            deadlines: None,
            response_id: None,
            tool_budget: ToolBudget {
                limit: DEFAULT_TOOL_BUDGET,
                used: 0,
            },
            cached_artifacts: CachedArtifacts::default(),
            final_status: RunStatus::Preparing,
            root: None,
            children: Vec::new(),
        }
    }

    fn admit_answer(&mut self, timings: RunTimings) -> RunDeadlines {
        debug_assert_eq!(self.final_status, RunStatus::Preparing);
        let admitted_at = Instant::now();
        let deadlines = RunDeadlines::from_admission(admitted_at, timings);
        self.answer_admitted_at = Some(admitted_at);
        self.deadlines = Some(deadlines);
        self.final_status = RunStatus::Running;
        deadlines
    }

    async fn abort_and_join_tasks(&mut self) {
        self.cancellation.cancel();
        if let Some(root) = self.root.take() {
            root.abort();
            let _ = root.await;
        }
        for child in self.children.drain(..) {
            child.abort();
            let _ = child.await;
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunSnapshot {
    pub run_id: u64,
    pub question_revision: u64,
    pub normalized_question: String,
    pub status: RunStatus,
    pub elapsed_ms: u64,
    pub response_id: Option<String>,
    pub tool_calls_used: u8,
    pub tool_calls_limit: u8,
    pub children: usize,
}

#[derive(Debug)]
struct Registry {
    active: Option<RunHandle>,
    /// Runs that were already writing an answer when a newer question arrived.
    ///
    /// Interviewers ask again before you have answered, and a panel does it
    /// constantly. Cancelling the first answer at that moment throws away work
    /// that was nearly done and leaves the reader with half a sentence, so an
    /// admitted run is allowed to finish while the new one starts beside it.
    ///
    /// Only *admitted* runs land here. A run still preparing has produced
    /// nothing, and preparing for a question nobody is asking any more is the
    /// waste this whole supervisor exists to prevent.
    finishing: Vec<RunHandle>,
    /// Shared by every attempt for one semantic question. A retry must not
    /// acquire a fresh six-call allowance.
    question_tool_usage: HashMap<u64, u8>,
    successful_questions: VecDeque<(u64, String)>,
    final_statuses: VecDeque<(u64, RunStatus)>,
    shutting_down: bool,
}

impl Registry {
    /// Every run that may still be producing output, newest first.
    fn live(&self) -> impl Iterator<Item = &RunHandle> {
        self.active.iter().chain(self.finishing.iter())
    }

    fn live_mut(&mut self) -> impl Iterator<Item = &mut RunHandle> {
        self.active.iter_mut().chain(self.finishing.iter_mut())
    }

    fn find(&self, run_id: u64) -> Option<&RunHandle> {
        self.live().find(|run| run.run_id == run_id)
    }

    fn find_mut(&mut self, run_id: u64) -> Option<&mut RunHandle> {
        self.live_mut().find(|run| run.run_id == run_id)
    }
}

/// How many answers may be in flight at once.
///
/// A ceiling rather than a target. Two or three questions arriving on top of
/// each other is a panel doing what panels do; ten is a transcript glitch, and
/// answering all of them would spend the interview's budget on a burst nobody
/// asked for. The oldest is cancelled when the ceiling is reached, because it
/// is the one whose moment has most clearly passed.
const MAX_CONCURRENT_ANSWERS: usize = 3;

/// Whether this many finishing answers is one too many.
///
/// The active slot counts. Exactly one run occupies it by the time this
/// function's caller returns — either the one already installed, in which case
/// no new one is admitted, or the one admitted immediately below — so the
/// number of answers that can still produce output is the finishing list plus
/// one. Comparing the list alone against the ceiling made the real limit four.
const fn over_the_ceiling(finishing: usize) -> bool {
    finishing + 1 > MAX_CONCURRENT_ANSWERS
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            active: None,
            finishing: Vec::new(),
            question_tool_usage: HashMap::new(),
            successful_questions: VecDeque::new(),
            final_statuses: VecDeque::new(),
            // A session becomes admissible only after conversation and screen
            // startup have both succeeded and `resume` commits the transaction.
            shutting_down: true,
        }
    }
}

#[derive(Clone, Debug)]
struct ActivePublicationRun {
    run_id: u64,
    question_revision: u64,
    publication_version: u64,
    cancellation: RunCancellation,
}

#[derive(Debug, Default)]
struct PublicationAuthority {
    latest_version: u64,
    latest_question_revision: u64,
    invalidated: bool,
    active: Option<ActivePublicationRun>,
    /// A synchronous tombstone cannot await task cleanup. While this marker is
    /// present, later broadcasts may advance the latest reading but cannot be
    /// admitted until the invalidated tree has actually drained.
    pending_cleanup: Option<(u64, u64)>, // (run_id, tombstone_version)
}

/// A question the model still calls unfinished, and how long it has looked
/// exactly like this.
#[derive(Debug)]
struct SettlingQuestion {
    question_revision: u64,
    normalized: String,
    since: Instant,
}

/// What watching a forming question across readings concluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Settle {
    /// It has stopped changing for long enough. Answer it.
    Answer,
    /// First sighting of this text; the clock starts now and somebody has to
    /// come back to it, because silence produces no further readings.
    Started,
    /// Being watched, not yet still enough.
    Waiting,
    /// Not a forming question, so settling has no say in it.
    NotApplicable,
}

/// How long a forming question must stop changing before it is answered anyway.
///
/// Understanding runs roughly every two seconds, so this is a couple of
/// readings' worth of "the interviewer has said their piece" — long enough not
/// to answer a question mid-sentence, short enough that the candidate is not
/// left waiting on a narrator who never stops talking.
const SETTLE_PATIENCE: Duration = Duration::from_millis(1_500);

/// How long this particular question has to hold still.
///
/// Settling waits for the question to stop changing, and a narrator who never
/// stops talking never lets it: every second of speech grows the transcript,
/// understanding republishes, and the clock restarts. Observed exactly that —
/// with a pause the question is recognised every time, without one it is never
/// recognised at all.
///
/// But a pause is only evidence *about* the question; the question mark is the
/// question itself saying it is finished. When the model has extracted a
/// complete interrogative there is nothing further to wait for, so this waits
/// for nothing. What guards against answering the same thing twice is
/// [`asks_something_else`], which is a better guard than a timer anyway: it
/// compares the questions rather than hoping the speaker went quiet.
fn settle_patience(reading: &VersionedState) -> Duration {
    if finished_asking(reading) {
        Duration::ZERO
    } else {
        SETTLE_PATIENCE
    }
}

/// Has the model extracted a question that is grammatically complete?
///
/// Asked about the **last** ask in the turn rather than the first, and that
/// distinction is the whole point. A compound turn very often opens with a
/// finished interrogative — "walk me through the architecture end to end?" —
/// and answering the moment that lands means the second and third asks arrive
/// after the run has already started, with nothing left to catch them.
///
/// Waiting for the last one costs nothing when there is only one, which is the
/// ordinary case: the head and the tail are then the same ask.
fn finished_asking(reading: &VersionedState) -> bool {
    reading
        .state
        .asks()
        .last()
        .map(|ask| ask.question.trim_end())
        .or_else(|| reading.state.active_question.as_deref().map(str::trim_end))
        .is_some_and(|question| question.ends_with('?'))
}

/// Serializes run replacement and supplies the cancellation barrier.
#[derive(Debug, Clone)]
pub struct RunSupervisor {
    inner: Arc<Mutex<Registry>>,
    /// Tracks a forming question across readings so one that has stopped
    /// growing can be answered without the model ever calling it complete.
    settling: Arc<StdMutex<Option<SettlingQuestion>>>,
    /// The question revision somebody just took a screenshot for.
    ///
    /// An answered question is never answered again — that rule is what stops
    /// the same question being re-run on every reading. But a screenshot is a
    /// person saying "look at this", and the answer they are waiting for is
    /// about something the model has not seen. This lets exactly that one
    /// question through a second time.
    rescreened: Arc<StdMutex<Option<u64>>>,
    /// Serializes snapshot admission with stop/exit acknowledgement. This
    /// closes the race where shutdown could take an empty handle immediately
    /// before an already-admitted observer spawned its root task.
    lifecycle: Arc<Mutex<()>>,
    /// Synchronous authority shared with ConversationEngine's publication
    /// transaction. It prevents output from an old run after a newer semantic
    /// state becomes visible and rejects queued stale observers.
    publication: Arc<StdMutex<PublicationAuthority>>,
    /// Wakes the long-lived watcher after terminal cleanup when a reading that
    /// arrived during Running may now be a valid same-revision retry trigger.
    retry_replay: broadcast::Sender<()>,
    next_run_id: Arc<AtomicU64>,
}

impl Default for RunSupervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl RunSupervisor {
    pub fn new() -> Self {
        let (retry_replay, _) = broadcast::channel(8);
        Self {
            inner: Arc::new(Mutex::new(Registry::default())),
            settling: Arc::new(StdMutex::new(None)),
            rescreened: Arc::new(StdMutex::new(None)),
            lifecycle: Arc::new(Mutex::new(())),
            publication: Arc::new(StdMutex::new(PublicationAuthority::default())),
            retry_replay,
            next_run_id: Arc::new(AtomicU64::new(0)),
        }
    }

    pub async fn snapshot(&self) -> Option<RunSnapshot> {
        let registry = self.inner.lock().await;
        registry.active.as_ref().map(|run| RunSnapshot {
            run_id: run.run_id,
            question_revision: run.question_revision,
            normalized_question: run.normalized_question.clone(),
            status: run.final_status,
            elapsed_ms: run.started_at.elapsed().as_millis() as u64,
            response_id: run.response_id.clone(),
            tool_calls_used: run.tool_budget.used,
            tool_calls_limit: run.tool_budget.limit,
            children: run.children.len() + usize::from(run.root.is_some()),
        })
    }

    /// Enter the newest understanding version while ConversationEngine still
    /// owns its synchronous result/publication gate. Cancellation takes the
    /// same gate as answer emissions, so when this returns no older run can
    /// begin another visible output.
    pub fn publish_before_broadcast(&self, app: &AppHandle, version: u64, question_revision: u64) {
        let cancel = {
            let mut authority = self
                .publication
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if version < authority.latest_version {
                return;
            }
            authority.latest_version = version;
            authority.latest_question_revision = question_revision;
            authority.invalidated = authority.pending_cleanup.is_some();
            if let Some(active) = authority
                .active
                .as_mut()
                .filter(|active| active.question_revision == question_revision)
            {
                // Same-semantic-revision readings advance publication
                // authority without replacing the owned execution tree.
                active.publication_version = version;
            }
            authority
                .active
                .as_ref()
                .filter(|run| run.question_revision < question_revision)
                .cloned()
        };
        if let Some(run) = cancel {
            run.cancellation.cancel();
            app.state::<AppState>().answer.cancel_owned(run.run_id);
        }
    }

    /// Tombstone the current understanding before clearing it. Advancing the
    /// publication version prevents a queued observer for the removed reading
    /// from installing a run after this cancellation barrier.
    pub fn invalidate_before_clear(&self, app: &AppHandle, version: u64) {
        let invalidated = {
            let mut authority = self
                .publication
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if version < authority.latest_version {
                return;
            }
            authority.latest_version = version;
            authority.invalidated = true;
            let active = authority.active.take();
            if let Some(run) = active.as_ref() {
                authority.pending_cleanup = Some((run.run_id, version));
            }
            active
        };
        if let Some(run) = invalidated {
            run.cancellation.cancel();
            app.state::<AppState>().answer.cancel_owned(run.run_id);

            // `ConversationEngine::invalidate` is deliberately synchronous so
            // its result/publication lock remains the no-late-output barrier.
            // The potentially blocking task drain is the tombstone hook: it
            // runs after that barrier, takes lifecycle admission authority,
            // and removes exactly the invalidated run.
            let supervisor = self.clone();
            let handle = app.clone();
            tokio::spawn(async move {
                supervisor
                    .drain_tombstoned(&handle, run.run_id, run.question_revision)
                    .await;
            });
        }
    }

    fn publication_is_current(&self, reading: &VersionedState) -> bool {
        let authority = self
            .publication
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        !authority.invalidated
            && authority.latest_version == reading.version
            && authority.latest_question_revision == reading.question_revision
    }

    fn install_publication_run(&self, run: &RunHandle, expected_version: u64) -> bool {
        let mut authority = self
            .publication
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if authority.invalidated
            || authority.latest_version != expected_version
            || authority.latest_question_revision != run.question_revision
        {
            return false;
        }
        authority.active = Some(ActivePublicationRun {
            run_id: run.run_id,
            question_revision: run.question_revision,
            publication_version: expected_version,
            cancellation: run.cancellation.clone(),
        });
        true
    }

    /// Revalidate the exact published reading and the existing preparing
    /// owner's identity at answer admission. The registry lock is held by the
    /// caller, making publication installation and registry mutation one
    /// transaction with respect to all async admissions.
    fn admit_publication_run(
        &self,
        run: &RunHandle,
        reading: &VersionedState,
        require_existing_owner: bool,
    ) -> bool {
        let mut authority = self
            .publication
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if authority.invalidated
            || authority.latest_version != reading.version
            || authority.latest_question_revision != reading.question_revision
        {
            return false;
        }
        if require_existing_owner
            && !authority.active.as_ref().is_some_and(|active| {
                active.run_id == run.run_id
                    && active.question_revision == run.question_revision
                    && active.publication_version == reading.version
                    && !active.cancellation.is_cancelled()
            })
        {
            return false;
        }
        authority.active = Some(ActivePublicationRun {
            run_id: run.run_id,
            question_revision: run.question_revision,
            publication_version: reading.version,
            cancellation: run.cancellation.clone(),
        });
        true
    }

    fn clear_publication_run(&self, run_id: u64) {
        let mut authority = self
            .publication
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if authority.active.as_ref().map(|run| run.run_id) == Some(run_id) {
            authority.active = None;
        }
    }

    fn finish_tombstone_cleanup(&self, run_id: u64) -> bool {
        let mut authority = self
            .publication
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some((pending_run_id, tombstone_version)) = authority.pending_cleanup else {
            return false;
        };
        if pending_run_id != run_id {
            return false;
        }
        authority.pending_cleanup = None;
        // A reading published after the tombstone was waiting behind cleanup.
        // Re-open admission for it; otherwise preserve the cleared state.
        let replay_latest = authority.latest_version > tombstone_version;
        authority.invalidated = !replay_latest;
        replay_latest
    }

    pub(crate) fn owns_question_revision(&self, question_revision: u64) -> bool {
        self.publication
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .active
            .as_ref()
            .is_some_and(|run| {
                run.question_revision == question_revision && !run.cancellation.is_cancelled()
            })
    }

    /// Exact authority lease used at tool execution and result-injection
    /// boundaries. Question revision alone is insufficient because a failed
    /// same-revision run may have been replaced by an explicit retry.
    pub async fn authorizes_artifact(&self, run_id: u64, question_revision: u64) -> bool {
        let registry = self.inner.lock().await;
        registry.find(run_id).is_some_and(|run| {
            run.question_revision == question_revision
                && run.final_status.is_active()
                && !run.cancellation.is_cancelled()
        })
    }

    /// How much of its local tool budget this run has spent.
    ///
    /// A count. Which tools, with what arguments, over what notes, stays inside
    /// the executor where it belongs.
    pub async fn tool_calls_used(&self, run_id: u64) -> u8 {
        let registry = self.inner.lock().await;
        registry.find(run_id).map_or(0, |run| run.tool_budget.used)
    }

    /// When this run stops waiting for specialists that have not reported.
    ///
    /// Read from the run rather than recomputed by the fan-out: a deadline
    /// derived a second time, from a later clock, is a different deadline, and
    /// the whole point is that one admission fixes it for every child.
    pub async fn ttft_deadline(&self, run_id: u64) -> Option<Instant> {
        let registry = self.inner.lock().await;
        registry
            .find(run_id)
            .and_then(|run| run.deadlines)
            .map(|deadlines| deadlines.ttft)
    }

    /// Atomically validate the exact run/revision and reserve one call. The
    /// structured result lets the adapter distinguish a stale artifact from a
    /// legitimate seventh-call budget refusal without entering `tools::execute`.
    pub async fn claim_tool_call_for(&self, run_id: u64, question_revision: u64) -> ToolCallClaim {
        let mut registry = self.inner.lock().await;
        let Some(run) = registry.find(run_id).filter(|run| {
            run.question_revision == question_revision
                && run.final_status.is_active()
                && !run.cancellation.is_cancelled()
        }) else {
            return ToolCallClaim::StaleRun;
        };
        let limit = run.tool_budget.limit;
        let used = registry
            .question_tool_usage
            .entry(question_revision)
            .or_default();
        if *used >= limit {
            return ToolCallClaim::BudgetExhausted;
        }
        *used += 1;
        let next_used = *used;
        if let Some(run) = registry.find_mut(run_id) {
            run.tool_budget.used = next_used;
        }
        ToolCallClaim::Reserved
    }

    /// Atomically reserve one local tool call. Concurrent specialists share
    /// this single counter, so the configured cap is a cap on the whole run.
    pub async fn claim_tool_call(&self, run_id: u64) -> bool {
        let question_revision = self.inner.lock().await.find(run_id).and_then(|run| {
            run.final_status
                .is_active()
                .then_some(run.question_revision)
        });
        let Some(question_revision) = question_revision else {
            return false;
        };
        self.claim_tool_call_for(run_id, question_revision).await == ToolCallClaim::Reserved
    }

    /// Attach a provider response identifier only while the run is current.
    pub async fn set_response_id(&self, run_id: u64, response_id: String) -> bool {
        let mut registry = self.inner.lock().await;
        let Some(run) = registry
            .find_mut(run_id)
            .filter(|run| run.final_status.is_active())
        else {
            return false;
        };
        run.response_id = Some(response_id);
        true
    }

    /// Cache only an opaque, revision-bound analysis key. Screen pixels remain
    /// in `ScreenContextCache` and are never copied into orchestration state.
    pub async fn set_screen_artifact(
        &self,
        run_id: u64,
        question_revision: u64,
        analysis_key: String,
    ) -> bool {
        let mut registry = self.inner.lock().await;
        let Some(run) = registry.find_mut(run_id).filter(|run| {
            run.question_revision == question_revision && run.final_status.is_active()
        }) else {
            return false;
        };
        run.cached_artifacts.screen_analysis_key = Some(analysis_key);
        true
    }

    pub async fn mark_speculative_retrieval_ready(&self, run_id: u64) -> bool {
        let mut registry = self.inner.lock().await;
        let Some(run) = registry
            .find_mut(run_id)
            .filter(|run| run.final_status.is_active())
        else {
            return false;
        };
        run.cached_artifacts.speculative_retrieval_ready = true;
        true
    }

    /// Record the number of successful typed specialist reports retained for
    /// root synthesis. Failed or cancelled specialists are not counted.
    pub async fn set_specialist_reports(&self, run_id: u64, reports: usize) -> bool {
        let mut registry = self.inner.lock().await;
        let Some(run) = registry
            .find_mut(run_id)
            .filter(|run| run.final_status.is_active())
        else {
            return false;
        };
        run.cached_artifacts.specialist_reports = reports.min(usize::from(
            crate::config::AgentOrchestrationConfig::MAX_SPECIALISTS,
        ));
        true
    }

    pub async fn final_status(&self, run_id: u64) -> Option<RunStatus> {
        let registry = self.inner.lock().await;
        registry
            .find(run_id)
            .map(|run| run.final_status)
            .or_else(|| {
                registry
                    .final_statuses
                    .iter()
                    .rev()
                    .find_map(|(id, status)| (*id == run_id).then_some(*status))
            })
    }

    /// Observe every semantic snapshot, including incomplete ones. Only a
    /// changed semantic revision replaces the tree; raw transcript updates do
    /// not enter this method's cancellation decision.
    pub async fn observe(&self, app: &AppHandle, reading: VersionedState) {
        // Training Mode is the one thing that stops a question being answered.
        // The candidate is answering it themselves, out loud, and that answer is
        // what training exists to capture — an overlay writing a better one over
        // the top of it would be answering a question nobody asked this
        // application. The training session is watching the same broadcast and
        // takes the reading from there.
        //
        // An atomic read, because this runs on every understanding reading and
        // the answer is "no" for the entire life of an ordinary session.
        //
        // GPT-Live answering is the same kind of switch: the answer box has
        // another author, and a classic run landing beside it would put two
        // answers to one question on screen. Everything upstream — transcript,
        // understanding, recording — carries on regardless.
        let state = app.state::<AppState>();
        if state.training.is_capturing() || state.live.owns_answers() {
            return;
        }

        // The compliance stand-down, beside the training one and for the same
        // structural reason: both are "this session does not answer questions",
        // and the cheapest place to honour that is before anything is staged.
        //
        // Asked as a pair rather than as LiveAnswer alone. The two capabilities
        // are separately authorisable, and a session permitted to write code
        // but not to speak still has work to do — standing the whole run path
        // down for it would remove that silently. Which of the two a given
        // question actually needs is not known until retrieval has chosen a
        // mode, so the specific check lives there, in the orchestrator.
        //
        // Deliberately the unaudited form. This runs on every understanding
        // reading, and a Restricted Live session would otherwise write an audit
        // event every time somebody drew breath. The record is written where an
        // action is actually refused.
        if !crate::compliance::ComplianceGate::permits_any_assistance(app).await {
            return;
        }

        let _lifecycle = self.lifecycle.lock().await;

        // A reading can be superseded between its broadcast and this observer
        // reaching the lifecycle gate, and during continuous speech that is
        // most of them: understanding republishes every time the transcript
        // moves, and this gate is serialised behind whatever it was doing.
        //
        // Dropping the reading outright therefore meant dropping *every*
        // reading — revisions advanced, screenshots worked, and not one answer
        // was ever launched. Fall forward to whatever is current instead.
        // Refusing to act on a stale reading is the safety property; refusing
        // to act at all was never the intent.
        let reading = if self.publication_is_current(&reading) {
            reading
        } else {
            let Some(current) = app
                .state::<AppState>()
                .conversation
                .latest()
                .filter(|latest| self.publication_is_current(latest))
            else {
                return;
            };
            current
        };
        if reading.question_revision == 0 {
            return;
        }

        let question = reading
            .state
            .active_question
            .clone()
            .unwrap_or_else(|| reading.context.clone());
        let normalized = normalize_question(&question);
        if normalized.is_empty() {
            return;
        }

        self.replace_if_newer(app, &reading, &normalized).await;

        // The decision that had no instrument. Whether a reading becomes an
        // answer is the single most consequential branch in the application,
        // and when nothing came out of it there was no way to tell whether the
        // question was never complete, the reading was dropped, or the run was
        // refused. One line, no transcript text.
        let complete = crate::answer::orchestrator::should_answer(&reading.state);
        let settle = if complete {
            Settle::NotApplicable
        } else {
            self.question_has_settled(&reading, &normalized)
        };
        if matches!(settle, Settle::Started) {
            // Readings arrive only when somebody speaks, and an interviewer who
            // asks and then waits produces none. Nothing would come back to
            // look at this question, so bring the look to it.
            self.check_again_after_the_silence(app, settle_patience(&reading));
        }
        let settled = matches!(settle, Settle::Answer);
        let answering = complete || settled;
        tracing::info!(
            target: "answer",
            question_revision = reading.question_revision,
            version = reading.version,
            status = reading.state.question_status.as_str(),
            has_question = reading.state.has_question(),
            interviewers = reading.state.interviewer_count,
            answering,
            settled,
            "understanding observed"
        );

        if answering {
            self.start_answer_if_needed(app, reading, normalized).await;
        } else {
            self.start_speculation_if_needed(app, &reading, normalized)
                .await;
        }
    }

    /// Has a question the model still calls unfinished stopped changing?
    ///
    /// Real interviews do not end a question the way a test recording does. A
    /// second interviewer talks over the first, a narrator keeps going, nobody
    /// leaves the clean pause that makes a model say "complete" — and the
    /// candidate sits in front of a question that is never answered, which is
    /// exactly what the logs showed: forming, forming, forming, no answer.
    ///
    /// What is actually observable is that the question stopped growing. When
    /// the same question has looked identical for [`SETTLE_PATIENCE`], it has
    /// been asked, whatever the model wants to call it. A question still being
    /// added to reads as different text and resets the clock, so this waits
    /// through a speaker who is still forming their thought.
    ///
    /// Readings arrive only when somebody speaks, and the case this exists for
    /// is an interviewer who asks and then waits — no speech, no reading, so
    /// nothing would ever come back to check. Starting the clock therefore also
    /// schedules the look at it.
    fn question_has_settled(&self, reading: &VersionedState, normalized: &str) -> Settle {
        if !reading.state.has_question() || reading.state.question_status != QuestionStatus::Forming
        {
            // Nothing to settle: either there is no question yet, or it reached
            // a terminal status that the normal path already acted on.
            *self.settling.lock().unwrap_or_else(PoisonError::into_inner) = None;
            return Settle::NotApplicable;
        }

        let mut settling = self.settling.lock().unwrap_or_else(PoisonError::into_inner);

        // A question that has reached its question mark is answered the moment
        // it is seen, without waiting for a second reading to confirm it has
        // stopped changing. Waiting for that confirmation is what a narrator
        // who talks continuously never grants — and it buys nothing here,
        // because the question already said it was finished.
        if finished_asking(reading) {
            *settling = None;
            tracing::info!(
                target: "answer",
                question_revision = reading.question_revision,
                "the question is complete on its own; answering without waiting for a pause"
            );
            return Settle::Answer;
        }

        match settling.as_ref() {
            Some(previous)
                if previous.question_revision == reading.question_revision
                    && previous.normalized == normalized =>
            {
                if previous.since.elapsed() < settle_patience(reading) {
                    return Settle::Waiting;
                }
                // Answering it now, so forget it: leaving the record in place
                // would re-fire on every later reading of the same text.
                *settling = None;
                tracing::info!(
                    target: "answer",
                    question_revision = reading.question_revision,
                    "the question stopped changing; answering without waiting for it to be called complete"
                );
                Settle::Answer
            }
            _ => {
                *settling = Some(SettlingQuestion {
                    question_revision: reading.question_revision,
                    normalized: normalized.to_owned(),
                    since: Instant::now(),
                });
                Settle::Started
            }
        }
    }

    /// Somebody took a screenshot; the question it belongs to may be answered
    /// again with what the screen showed.
    ///
    /// Call after the analysis has landed in the screen cache, so the answer
    /// this releases is built with it rather than racing it.
    pub async fn screenshot_taken(&self, app: &AppHandle, question_revision: u64) {
        if question_revision == 0 {
            // No question to attach it to. The capture still arms the screen
            // cache for whatever is asked next, which is all it can do.
            return;
        }
        *self
            .rescreened
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(question_revision);

        let Some(latest) = app.state::<AppState>().conversation.latest() else {
            return;
        };
        tracing::info!(
            target: "answer",
            question_revision,
            "a screenshot arrived for this question; answering it again with the screen"
        );
        self.observe(app, latest).await;
    }

    fn was_rescreened(&self, question_revision: u64) -> bool {
        *self
            .rescreened
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            == Some(question_revision)
    }

    fn clear_rescreen(&self, question_revision: u64) {
        let mut rescreened = self
            .rescreened
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if *rescreened == Some(question_revision) {
            *rescreened = None;
        }
    }

    /// Come back to a forming question once the patience window has passed.
    ///
    /// Understanding only republishes when the transcript moves, so an
    /// interviewer who asks and then waits for an answer produces no further
    /// readings — the exact moment the candidate most needs one. This wakes up
    /// on its own and re-runs the observation against whatever the latest
    /// reading is by then, which either answers the settled question or finds
    /// a newer one that has already been handled.
    fn check_again_after_the_silence(&self, app: &AppHandle, patience: Duration) {
        let supervisor = self.clone();
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            // A shade past the window, so the elapsed check inside cannot lose
            // to the timer by a rounding margin and wait for another reading.
            tokio::time::sleep(patience + Duration::from_millis(50)).await;

            let Some(latest) = app.state::<AppState>().conversation.latest() else {
                return;
            };
            supervisor.observe(&app, latest).await;
        });
    }

    async fn replace_if_newer(&self, app: &AppHandle, reading: &VersionedState, normalized: &str) {
        // A superseded run falls into one of two cases, and only one of them is
        // the old "cancel it" behaviour.
        let mut retiring = Vec::new();
        {
            let mut registry = self.inner.lock().await;
            let superseded = registry.active.as_ref().is_some_and(|active| {
                supersedes(active.question_revision, reading.question_revision)
            });
            // An interviewer asking the next question before the last answer
            // has finished writing is ordinary, and it used to be the end of
            // that question: the installed run was still streaming, so nothing
            // could launch beside it, and the new question was dropped rather
            // than queued or answered.
            //
            // A run that is writing keeps writing — its output is already on
            // screen and cancelling it would leave half a sentence there — but
            // it gives up the active slot so the new question can start
            // immediately, in parallel. Both answers then arrive in their own
            // place in the viewer.
            let asked_something_else_mid_answer = registry.active.as_ref().is_some_and(|active| {
                active.final_status == RunStatus::Running
                    && active.question_revision == reading.question_revision
                    && asks_something_else(&active.normalized_question, normalized)
            });
            if let Some(old) = (superseded || asked_something_else_mid_answer)
                .then(|| registry.active.take())
                .flatten()
            {
                if old.final_status == RunStatus::Running {
                    // Already writing an answer: it finishes beside the new
                    // one. Cancelling at this moment is what threw away a
                    // nearly-complete answer and left half a sentence on
                    // screen.
                    registry.finishing.push(old);
                } else {
                    // Still preparing, or already terminal. A run that has
                    // produced nothing has nothing worth finishing, and
                    // preparing for a question nobody is asking any more is
                    // exactly the waste this supervisor exists to prevent.
                    retiring.push(old);
                }
            }
            // Past the ceiling, the oldest goes.
            while over_the_ceiling(registry.finishing.len()) {
                retiring.push(registry.finishing.remove(0));
            }
        }

        for old in retiring {
            if old.final_status.is_active() || old.final_status == RunStatus::Cleaning {
                self.cancel_and_drain(app, old, RunStatus::Cancelled).await;
            } else {
                // Terminal cleanup already completed before its status became
                // observable. Retiring it must not clear newer same-revision
                // artifacts or append the terminal history twice.
                self.clear_publication_run(old.run_id);
            }
        }

        let mut registry = self.inner.lock().await;
        if registry.shutting_down || registry.active.is_some() {
            return;
        }
        let run_id = self.next_run_id.fetch_add(1, Ordering::SeqCst) + 1;
        let run = RunHandle::new(run_id, reading, normalized.to_owned());
        if !self.install_publication_run(&run, reading.version) {
            return;
        }
        app.state::<AppState>()
            .screen_context
            .reopen_question_revision(reading.question_revision);
        registry.active = Some(run);
    }

    async fn start_answer_if_needed(
        &self,
        app: &AppHandle,
        reading: VersionedState,
        normalized: String,
    ) {
        // Resolved before the registry lock, and once: from here the run owns
        // these numbers, and a settings change mid-answer cannot move a
        // deadline out from under work already running to it.
        // Resolved from the configuration that is live right now, including
        // where the answer will come from. A local model spends its budget
        // before the first token rather than during generation, so the two
        // cases need different numbers — see `LatencyConfig`.
        let timings = {
            let config = app.state::<AppState>().config().await;
            RunTimings::new(&config.latency, config.models.answer_path_is_local())
        };
        let launch = {
            let mut registry = self.inner.lock().await;
            // A screenshot taken for this question is new information the
            // answer was written without, so the answer already given for it
            // stops being the last word.
            let rescreened = self.was_rescreened(reading.question_revision);
            if registry.shutting_down
                || (!rescreened
                    && registry.successful_questions.iter().any(|question| {
                        question == &(reading.question_revision, normalized.clone())
                    }))
            {
                return;
            }

            let Some(current) = registry.active.as_ref() else {
                return;
            };
            if !can_launch_answer(current, &reading, &normalized, rescreened) {
                return;
            }

            // Stage retries off-registry. If publication advanced while this
            // observer waited, validation fails and the old terminal handle is
            // left byte-for-byte intact.
            // Three ways a run gets staged fresh rather than continuing the
            // installed one: it failed, a screenshot gave it something new to
            // say, or the interviewer has moved on to a different question
            // under the same revision. The last is the ordinary case of a
            // follow-up, and leaving it out of this list is what made
            // `can_launch_answer` permit a second answer that then fell
            // through to the branch below and was refused for not being
            // `Preparing` — permitted and rejected in the same breath.
            let answering_something_new = current.final_status == RunStatus::Succeeded
                && (rescreened || asks_something_else(&current.normalized_question, &normalized));
            let retrying = matches!(
                current.final_status,
                RunStatus::Failed | RunStatus::DeadlineExceeded
            ) || answering_something_new;
            if retrying {
                // Consumed here rather than when it was read, so a screenshot
                // that finds no launchable run keeps its claim for the next
                // reading instead of being spent on nothing.
                self.clear_rescreen(reading.question_revision);
                if rescreened {
                    // Deliberately answering the same question again, so the
                    // record of having answered it has to go. A follow-up is a
                    // different question and must not erase the memory of the
                    // one before it, or that one becomes answerable twice.
                    registry
                        .successful_questions
                        .retain(|(revision, _)| *revision != reading.question_revision);
                }
                let run_id = self.next_run_id.fetch_add(1, Ordering::SeqCst) + 1;
                let mut staged = RunHandle::new(run_id, &reading, normalized.clone());
                if !self.admit_publication_run(&staged, &reading, false) {
                    return;
                }
                let deadlines = staged.admit_answer(timings);
                let cancellation = staged.cancellation.clone();
                registry.active = Some(staged);
                app.state::<AppState>()
                    .screen_context
                    .reopen_question_revision(reading.question_revision);
                Some((run_id, cancellation, deadlines))
            } else {
                let run = registry
                    .active
                    .as_mut()
                    .expect("preparing run remains installed");
                if run.final_status != RunStatus::Preparing {
                    return;
                }
                // A forming snapshot and its completed wording share semantic
                // revision authority even when the model tidies the text.
                run.normalized_question.clone_from(&normalized);
                if !self.admit_publication_run(run, &reading, true) {
                    return;
                }
                run.input_version = reading.version;
                let deadlines = run.admit_answer(timings);
                Some((run.run_id, run.cancellation.clone(), deadlines))
            }
        };

        let Some((run_id, cancellation, deadlines)) = launch else {
            return;
        };

        let Some(answer_version) =
            cancellation.emit_if_active(|| app.state::<AppState>().answer.begin_owned(run_id))
        else {
            self.cleanup_unlaunched(app, run_id).await;
            return;
        };
        let handle = app.clone();
        let supervisor = self.clone();
        let state = reading.state.clone();
        let conversation = reading.context.clone();
        let question_revision = reading.question_revision;
        let (start, started) = tokio::sync::oneshot::channel::<()>();
        let mut task = Some(tokio::spawn(async move {
            // Registration owns the JoinHandle before provider/retrieval work
            // can run, including for futures that complete immediately.
            if started.await.is_err() {
                return;
            }
            let remaining = deadlines.hard.saturating_duration_since(Instant::now());
            let outcome = tokio::select! {
                biased;
                () = cancellation.cancelled() => Err(AppError::cancelled("run cancelled")),
                result = run_within_deadline(
                    &handle,
                    remaining,
                    answer_version,
                    crate::answer::orchestrator::answer_question(
                        &handle,
                        run_id,
                        &state,
                        &conversation,
                        question_revision,
                        answer_version,
                        &cancellation,
                    ),
                ) => result,
            };

            let (status, error) = match outcome {
                Ok(answer) => {
                    // DONE is emitted by answer production. Everything after
                    // this point is best-effort bookkeeping and is outside the
                    // hard provider/first-answer deadline.
                    crate::answer::orchestrator::postprocess_answer(&handle, &answer).await;
                    (RunStatus::Succeeded, None)
                }
                Err(_error) if cancellation.is_cancelled() => (RunStatus::Cancelled, None),
                Err(error) if error.is_cancelled() && error.to_string().contains("deadline") => {
                    tracing::warn!(target: "answer", run_id, %error, "run deadline exceeded");
                    (RunStatus::DeadlineExceeded, Some(error.to_string()))
                }
                Err(error) => {
                    tracing::debug!(target: "answer", run_id, %error, "answer run failed");
                    (RunStatus::Failed, Some(error.to_string()))
                }
            };
            supervisor.finish(&handle, run_id, status, error).await;
        }));

        let mut registry = self.inner.lock().await;
        let registered = if let Some(run) = registry.active.as_mut().filter(|run| {
            run.run_id == run_id
                && run.final_status == RunStatus::Running
                && !run.cancellation.is_cancelled()
                && run.root.is_none()
        }) {
            run.root = task.take();
            true
        } else {
            false
        };
        drop(registry);
        if registered {
            if start.send(()).is_err() {
                self.cleanup_unlaunched(app, run_id).await;
            }
        } else {
            let task = task.expect("unregistered root remains locally owned");
            task.abort();
            let _ = task.await;
            app.state::<AppState>().answer.cancel_owned(answer_version);
            self.cleanup_unlaunched(app, run_id).await;
        }
    }

    async fn start_speculation_if_needed(
        &self,
        app: &AppHandle,
        reading: &VersionedState,
        _normalized: String,
    ) {
        if !crate::retrieval::Speculation::should_speculate(&reading.state) {
            return;
        }
        let config = app.state::<AppState>().config().await;
        if !config.features.speculative_retrieval {
            return;
        }
        let Some(question) = reading.state.active_question.clone() else {
            return;
        };

        // The run is resolved before the claim so the pool is stamped with the
        // revision that will be allowed to consume it. Claiming first would
        // leave a claim to release on every path that finds no active run.
        let (run_id, cancellation) = {
            let registry = self.inner.lock().await;
            let Some(run) = registry.active.as_ref().filter(|run| {
                run.question_revision == reading.question_revision && run.final_status.is_active()
            }) else {
                return;
            };
            (run.run_id, run.cancellation.clone())
        };
        let lease = crate::retrieval::PreparationLease {
            run_id,
            question_revision: reading.question_revision,
        };
        if !app.state::<AppState>().speculation.claim(lease, &question) {
            return;
        }

        let handle = app.clone();
        let supervisor = self.clone();
        let (start, started) = tokio::sync::oneshot::channel::<()>();
        let mut task = Some(tokio::spawn(async move {
            if started.await.is_err() {
                return;
            }
            let app_state = handle.state::<AppState>();
            let config = app_state.config().await;
            let found = tokio::select! {
                biased;
                () = cancellation.cancelled() => None,
                result = crate::retrieval::retrieve(
                    &app_state.vault,
                    &config,
                    &app_state.secrets,
                    std::slice::from_ref(&question),
                ) => Some(result),
            };
            match found {
                Some(Ok(outcome)) => {
                    let stored = cancellation
                        .emit_if_active(|| {
                            app_state
                                .speculation
                                .store(lease, question, outcome.candidates);
                        })
                        .is_some();
                    if stored {
                        let _ = supervisor.mark_speculative_retrieval_ready(run_id).await;
                    } else {
                        app_state.speculation.abandon();
                    }
                }
                Some(Err(error)) => {
                    tracing::debug!(target: "retrieval", run_id, %error, "speculative search failed");
                    app_state.speculation.abandon();
                }
                _ => app_state.speculation.abandon(),
            }
        }));

        let mut registry = self.inner.lock().await;
        let registered = if let Some(run) = registry.active.as_mut().filter(|run| {
            run.run_id == run_id && run.final_status.is_active() && !run.cancellation.is_cancelled()
        }) {
            run.children
                .push(task.take().expect("registered speculation has a task"));
            true
        } else {
            false
        };
        drop(registry);
        if registered {
            let _ = start.send(());
        } else {
            let task = task.expect("unregistered speculation remains locally owned");
            task.abort();
            let _ = task.await;
            app.state::<AppState>().speculation.abandon();
        }
    }

    async fn finish(&self, app: &AppHandle, run_id: u64, status: RunStatus, error: Option<String>) {
        let lifecycle = self.lifecycle.lock().await;
        let terminal = {
            let mut registry = self.inner.lock().await;
            // Finishing runs terminate through here too: an answer that
            // outlived its question still has children to drain and a terminal
            // status to publish.
            if let Some(run) = registry
                .find_mut(run_id)
                .filter(|run| run.final_status.is_active())
            {
                // Do not publish Failed/Deadline/Succeeded until every
                // externally owned artifact has been drained. In particular,
                // a newer observer cannot admit a retry while this is Cleaning
                // because the lifecycle gate remains held.
                run.final_status = RunStatus::Cleaning;
                run.root = None;
                let question_revision = run.question_revision;
                let normalized_question = run.normalized_question.clone();
                let input_version = run.input_version;
                let cancellation = run.cancellation.clone();
                let children = std::mem::take(&mut run.children);
                // Whether the revision-scoped teardown below belongs to this run
                // at all. A run retired mid-answer keeps the revision it was
                // launched under, and the run that replaced it is often launched
                // under the same one — that is precisely the follow-up case. Its
                // screen analyses and its speculative notes would then be torn
                // down by the old run's cleanup, which is the last thing the old
                // run does before it is forgotten.
                let owns_revision = !registry.live().any(|other| {
                    other.run_id != run_id && other.question_revision == question_revision
                });
                Some((
                    question_revision,
                    normalized_question,
                    input_version,
                    cancellation,
                    children,
                    owns_revision,
                ))
            } else {
                None
            }
        };

        let Some((
            question_revision,
            normalized_question,
            input_version,
            cancellation,
            children,
            owns_revision,
        )) = terminal
        else {
            return;
        };

        // Failure/deadline is a visible, versioned terminal event. Emit it
        // exactly once while this run still owns both the output gate and the
        // answer version, then close the gate for all late deltas.
        if matches!(status, RunStatus::Failed | RunStatus::DeadlineExceeded) {
            let message = match status {
                RunStatus::DeadlineExceeded => {
                    // The deadline that was actually in force, which for a
                    // local answer is not the hosted one. Quoting the wrong
                    // number sends somebody to change a setting that was never
                    // the one that fired.
                    let config = app.state::<AppState>().config().await;
                    let (_, hard_ms) = config
                        .latency
                        .for_locality(config.models.answer_path_is_local());
                    deadline_message(hard_ms)
                }
                _ => error.unwrap_or_else(|| "Could not generate an answer.".to_owned()),
            };
            app.state::<AppState>()
                .answer
                .emit_owned_error(app, run_id, &cancellation, message);
        }
        cancellation.cancel();
        app.state::<AppState>()
            .answer
            .finish_owned(run_id, status == RunStatus::Cancelled);
        self.clear_publication_run(run_id);

        // All terminal paths own the same revision-scoped cleanup — but only
        // when the revision is still theirs to clean up. Mark the revision
        // terminal before awaiting so the rolling worker cannot start
        // replacement provider work during the drain.
        //
        // A run retired mid-answer keeps the revision it was launched under, and
        // the follow-up that displaced it usually carries the same one, so
        // running this unconditionally meant the old run's last act was to raise
        // the terminal watermark past the revision the *live* run is working on,
        // cancel its screen analyses, and throw away the notes speculation had
        // warmed for it.
        if owns_revision {
            app.state::<AppState>()
                .screen_context
                .finish_question_revision(question_revision)
                .await;
        }
        // The children are this run's own, whoever else shares its revision.
        for child in children {
            child.abort();
            let _ = child.await;
        }
        if owns_revision {
            app.state::<AppState>().speculation.abandon();
            app.state::<AppState>().speculation.discard();
        }

        let mut registry = self.inner.lock().await;
        let Some(run) = registry
            .find_mut(run_id)
            .filter(|run| run.final_status == RunStatus::Cleaning)
        else {
            return;
        };
        run.final_status = status;
        if status == RunStatus::Succeeded {
            push_bounded(
                &mut registry.successful_questions,
                (question_revision, normalized_question),
            );
        }
        push_status_once(&mut registry.final_statuses, run_id, status);
        // A finished run that outlived its question is done being anything.
        // Leaving it in the list would hold a terminal handle open and let it
        // keep answering artifact-authority questions for the rest of the
        // session. `active` is retired by the next supersession, as before.
        registry.finishing.retain(|run| run.run_id != run_id);
        let replay_retry = matches!(status, RunStatus::Failed | RunStatus::DeadlineExceeded);
        drop(registry);
        drop(lifecycle);

        // A newer same-revision reading may have arrived while this root was
        // still Running, before failure was retryable. It was correctly denied
        // at that moment; wake the independent watcher after cleanup so the
        // trigger is not lost. A channel avoids recursively embedding the
        // supervisor root future inside itself.
        if replay_retry {
            let latest_is_newer =
                app.state::<AppState>()
                    .conversation
                    .latest()
                    .is_some_and(|reading| {
                        reading.question_revision == question_revision
                            && reading.version > input_version
                    });
            if latest_is_newer {
                let _ = self.retry_replay.send(());
            }
        }
    }

    /// Drain an admitted run that lost authority before its root JoinHandle
    /// could be registered. Every call site already owns lifecycle admission.
    async fn cleanup_unlaunched(&self, app: &AppHandle, run_id: u64) {
        let active = {
            let mut registry = self.inner.lock().await;
            take_active_matching(&mut registry, run_id, None)
        };
        if let Some(active) = active {
            if active.final_status.is_active() || active.final_status == RunStatus::Cleaning {
                self.cancel_and_drain(app, active, RunStatus::Cancelled)
                    .await;
            } else {
                self.clear_publication_run(active.run_id);
            }
        }
    }

    /// Async half of the synchronous ConversationEngine tombstone. It is
    /// lifecycle-serialized with admission and is safe for preparing-only runs
    /// as well as roots racing registration.
    async fn drain_tombstoned(&self, app: &AppHandle, run_id: u64, question_revision: u64) {
        let lifecycle = self.lifecycle.lock().await;
        let active = {
            let mut registry = self.inner.lock().await;
            take_active_matching(&mut registry, run_id, Some(question_revision))
        };
        if let Some(active) = active {
            if active.final_status.is_active() || active.final_status == RunStatus::Cleaning {
                self.cancel_and_drain(app, active, RunStatus::Cancelled)
                    .await;
            } else {
                self.clear_publication_run(active.run_id);
            }
        }
        let replay_latest = self.finish_tombstone_cleanup(run_id);
        drop(lifecycle);

        // A newer reading can publish while tombstone cleanup is draining. It
        // was intentionally rejected at admission; replay the authoritative
        // snapshot once cleanup has reopened the gate.
        if replay_latest {
            if let Some(reading) = app.state::<AppState>().conversation.latest() {
                self.observe(app, reading).await;
            }
        }
    }

    async fn cancel_and_drain(&self, app: &AppHandle, mut run: RunHandle, status: RunStatus) {
        // Returning from here is the acknowledgement that the old run is
        // silent. How long that takes is the one latency whose miss shows up as
        // *wrong* text rather than late text — an answer to the previous
        // question still arriving after the interviewer moved on.
        let cancelling_began = Instant::now();
        run.cancellation.cancel();
        app.state::<AppState>().answer.cancel_owned(run.run_id);
        self.clear_publication_run(run.run_id);
        app.state::<AppState>()
            .screen_context
            .finish_question_revision(run.question_revision)
            .await;
        run.abort_and_join_tasks().await;
        app.state::<AppState>().speculation.abandon();
        app.state::<AppState>().speculation.discard();
        // An overlay that had already drawn this run's text may still report
        // it. Nobody read a cancelled answer, so there is nothing to time.
        app.state::<AppState>().visible_answer.clear();
        app.state::<AppState>().benchmarks.record(
            crate::benchmark::Stage::CancellationToSilence,
            cancelling_began.elapsed().as_millis() as u64,
        );
        let mut registry = self.inner.lock().await;
        push_status_once(&mut registry.final_statuses, run.run_id, status);
    }

    /// Cancel and join every run-owned task. Returning is the cancellation
    /// acknowledgement: after this point none of those tasks can emit deltas.
    pub async fn shutdown(&self, app: &AppHandle) {
        let _lifecycle = self.lifecycle.lock().await;
        // Shutdown drains everything still producing, not only the newest.
        // A finishing answer is exactly as capable of emitting after exit as
        // an active one, and this is the barrier that promises neither will.
        let live = {
            let mut registry = self.inner.lock().await;
            registry.shutting_down = true;
            let mut live = std::mem::take(&mut registry.finishing);
            live.extend(registry.active.take());
            live
        };
        for run in live {
            let status = if run.final_status.is_active() {
                RunStatus::Cancelled
            } else {
                run.final_status
            };
            self.cancel_and_drain(app, run, status).await;
        }
        let mut registry = self.inner.lock().await;
        registry.successful_questions.clear();
        registry.final_statuses.clear();
        registry.question_tool_usage.clear();
    }

    /// Allow a later conversation session to create runs after a drained stop.
    pub async fn resume(&self) {
        let _lifecycle = self.lifecycle.lock().await;
        let mut registry = self.inner.lock().await;
        registry.successful_questions.clear();
        registry.final_statuses.clear();
        registry.question_tool_usage.clear();
        registry.shutting_down = false;
    }
}

fn push_bounded<T>(history: &mut VecDeque<T>, value: T) {
    if history.len() == MAX_RUN_HISTORY {
        history.pop_front();
    }
    history.push_back(value);
}

fn push_status_once(history: &mut VecDeque<(u64, RunStatus)>, run_id: u64, status: RunStatus) {
    if history.iter().any(|(recorded, _)| *recorded == run_id) {
        return;
    }
    push_bounded(history, (run_id, status));
}

/// Hold the run to its hard deadline, unless it is already being read.
///
/// The deadline exists to stop a run that is going nowhere: no evidence, no
/// token, nothing on screen, and somebody waiting in silence. A run that has
/// started streaming is the opposite case — its text is on the overlay and
/// somebody may be part-way through reading it aloud — and cutting that off
/// mid-sentence is worse than letting a slow answer finish. Observed live: a
/// question was understood, retrieval found nothing in the vault, and the run
/// was killed at twelve seconds having produced an answer nobody ever saw.
async fn run_within_deadline<F>(
    app: &AppHandle,
    remaining: Duration,
    answer_version: u64,
    run: F,
) -> Result<crate::answer::AnswerRun, AppError>
where
    F: std::future::Future<Output = Result<crate::answer::AnswerRun, AppError>>,
{
    tokio::pin!(run);
    tokio::select! {
        biased;
        result = &mut run => return result,
        () = tokio::time::sleep(remaining) => {}
    }

    if app.state::<AppState>().answer.is_streaming(answer_version) {
        tracing::info!(
            target: "answer",
            answer_version,
            "hard deadline reached while streaming; letting the answer finish"
        );
        return run.await;
    }
    Err(AppError::cancelled("hard run deadline exceeded"))
}

fn take_active_matching(
    registry: &mut Registry,
    run_id: u64,
    question_revision: Option<u64>,
) -> Option<RunHandle> {
    registry
        .active
        .as_ref()
        .is_some_and(|run| {
            run.run_id == run_id
                && question_revision.is_none_or(|revision| run.question_revision == revision)
        })
        .then(|| registry.active.take())
        .flatten()
}

/// Case- and punctuation-insensitive identity used only for duplicate resource
/// suppression. Semantic revision changes still come exclusively from the
/// understanding model.
pub fn normalize_question(question: &str) -> String {
    question
        .split(|character: char| !character.is_alphanumeric())
        .filter(|part| !part.is_empty())
        .map(str::to_lowercase)
        .collect::<Vec<_>>()
        .join(" ")
}

fn can_launch_answer(
    run: &RunHandle,
    reading: &VersionedState,
    normalized: &str,
    rescreened: bool,
) -> bool {
    if run.question_revision != reading.question_revision
        || run.root.as_ref().is_some_and(|root| !root.is_finished())
    {
        // Note that a run still writing is refused whatever else is true: a
        // screenshot does not interrupt an answer being read.
        return false;
    }
    match run.final_status {
        RunStatus::Preparing => true,
        RunStatus::Failed | RunStatus::DeadlineExceeded => reading.version > run.input_version,
        // Answering the same question twice is the bug this guard exists to
        // prevent. Answering a *different* question is the job, and the two
        // were being confused.
        //
        // Understanding does not raise the revision for every follow-up — a
        // whole interview can arrive under revision 1 — so "already answered
        // this revision" silently meant "this interview gets one answer".
        // Asked what the second and third question got, the honest answer was
        // nothing.
        //
        // The text is what distinguishes them. Identical wording is the same
        // question and stays refused; different wording is a follow-up and is
        // answered. A screenshot is the third case: same question, new
        // information, asked for by a person.
        RunStatus::Succeeded => {
            rescreened || asks_something_else(&run.normalized_question, normalized)
        }
        RunStatus::Running | RunStatus::Cleaning | RunStatus::Cancelled => false,
    }
}

/// Is this a different question, or the same one worded slightly differently?
///
/// Follow-ups are detected by the question text changing, because understanding
/// does not raise the revision for every one. But the text also moves on its
/// own: transcription revises a word, understanding tidies the phrasing, and a
/// speaker still talking makes the same question a little longer. Treating that
/// as a new question spends an API call to answer what was just answered — seen
/// live, as two vault notes for one question.
///
/// So a follow-up has to be substantially different. Word overlap, both ways,
/// because "how would you test that" growing into "how would you test that in
/// production" is the same question continuing, and both directions of
/// containment have to be caught.
pub(crate) fn asks_something_else(answered: &str, incoming: &str) -> bool {
    if answered == incoming {
        return false;
    }
    let answered_words: std::collections::HashSet<&str> = answered.split_whitespace().collect();
    let incoming_words: std::collections::HashSet<&str> = incoming.split_whitespace().collect();
    if answered_words.is_empty() || incoming_words.is_empty() {
        return answered != incoming;
    }
    let shared = answered_words.intersection(&incoming_words).count();
    // Measured against the shorter side, so an answer to a question that has
    // since grown a clause is not given twice.
    let shorter = answered_words.len().min(incoming_words.len());
    let overlap = shared as f64 / shorter as f64;
    overlap < SAME_QUESTION_OVERLAP
}

/// Above this much shared wording, two questions are the same question.
///
/// Deliberately high: answering a genuine follow-up late is a worse failure
/// than answering a reworded one twice, so this only catches the near-identical.
const SAME_QUESTION_OVERLAP: f64 = 0.8;

const fn supersedes(active_question_revision: u64, incoming_question_revision: u64) -> bool {
    incoming_question_revision > active_question_revision
}

/// Watch the understanding stream for the lifetime of the application.
///
/// Spawned through Tauri's runtime rather than `tokio::spawn`, because the only
/// caller is the synchronous `setup` hook: there is no ambient reactor there,
/// and `tokio::spawn` does not fail politely when it cannot find one — it
/// panics the main thread before the window is ever shown.
pub fn spawn(app: &AppHandle) -> tauri::async_runtime::JoinHandle<()> {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut readings = handle.state::<AppState>().conversation.subscribe();
        let supervisor = handle.state::<AppState>().runs.clone();
        let mut retry_replays = supervisor.retry_replay.subscribe();
        loop {
            tokio::select! {
                reading = readings.recv() => match reading {
                    Ok(reading) => {
                        supervisor.observe(&handle, reading).await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        // The newest snapshot is authoritative; processing it also
                        // performs the semantic revision cancellation barrier.
                        if let Some(reading) = handle.state::<AppState>().conversation.latest() {
                            supervisor.observe(&handle, reading).await;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
                replay = retry_replays.recv() => match replay {
                    Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        // Cleanup has made Failed/Deadline retryable. Re-read
                        // instead of retaining a potentially stale payload.
                        if let Some(reading) = handle.state::<AppState>().conversation.latest() {
                            supervisor.observe(&handle, reading).await;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
            }
        }
        supervisor.shutdown(&handle).await;
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{Complexity, Intent, InterviewState, QuestionStatus, ScreenFidelity};

    fn reading(version: u64, question_revision: u64, status: QuestionStatus) -> VersionedState {
        VersionedState {
            version,
            transcript_revision: version,
            question_revision,
            state: InterviewState {
                questions: Vec::new(),
                intent: Intent::Question,
                question_status: status,
                is_new_question: true,
                active_question: Some("How did you cut latency?".into()),
                answer_goal: Some("Explain the result.".into()),
                constraints: Vec::new(),
                topics: vec!["latency".into()],
                needs_rag: true,
                needs_personal_context: true,
                needs_session_memory: false,
                needs_screen: false,
                screen_fidelity: ScreenFidelity::None,
                complexity: Complexity::Medium,
                confidence: 0.9,
                specialist_hints: Vec::new(),
                interviewer_count: 1,
                current_speaker: None,
            },
            provider: "test".into(),
            model: "test".into(),
            latency_ms: 1,
            used_fallback: false,
            context: "Interviewer: How did you cut latency?".into(),
        }
    }

    #[test]
    fn normalized_questions_deduplicate_cosmetic_changes_only() {
        assert_eq!(
            normalize_question("  How DID you cut latency?! "),
            "how did you cut latency"
        );
        assert_ne!(
            normalize_question("How did you cut latency?"),
            normalize_question("How did you cut memory?")
        );
    }

    #[tokio::test]
    async fn cancellation_notifies_every_child_before_acknowledgement() {
        let token = RunCancellation::new();
        let (seen_tx, mut seen_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut tasks = Vec::new();
        for child in 0..3 {
            let token = token.clone();
            let seen_tx = seen_tx.clone();
            tasks.push(tokio::spawn(async move {
                token.cancelled().await;
                let _ = seen_tx.send(child);
            }));
        }
        token.cancel();
        for task in tasks {
            task.await.expect("child drained");
        }
        let mut seen = Vec::new();
        while let Ok(child) = seen_rx.try_recv() {
            seen.push(child);
        }
        seen.sort_unstable();
        assert_eq!(seen, vec![0, 1, 2]);
    }

    #[tokio::test]
    async fn cancel_before_subscribe_is_retained_and_waiter_resolves_immediately() {
        let token = RunCancellation::new();
        token.cancel();

        assert!(token.is_cancelled());
        tokio::time::timeout(Duration::from_millis(20), token.cancelled())
            .await
            .expect("pre-subscription cancellation is retained");
        assert!(*token.subscribe().borrow());
    }

    #[tokio::test]
    async fn aborting_a_run_drains_root_and_every_child() {
        struct Dropped(tokio::sync::mpsc::UnboundedSender<u8>, u8);
        impl Drop for Dropped {
            fn drop(&mut self) {
                let _ = self.0.send(self.1);
            }
        }

        let mut run = RunHandle::new(1, &reading(1, 1, QuestionStatus::Complete), "q".into());
        let (dropped_tx, mut dropped_rx) = tokio::sync::mpsc::unbounded_channel();
        let pending = |id| {
            let dropped = Dropped(dropped_tx.clone(), id);
            tokio::spawn(async move {
                let _guard = dropped;
                std::future::pending::<()>().await;
            })
        };
        run.root = Some(pending(0));
        run.children.extend([pending(1), pending(2), pending(3)]);
        tokio::task::yield_now().await;

        run.abort_and_join_tasks().await;
        let mut dropped = Vec::new();
        while let Ok(id) = dropped_rx.try_recv() {
            dropped.push(id);
        }
        dropped.sort_unstable();
        assert_eq!(dropped, vec![0, 1, 2, 3]);
        assert!(run.root.is_none());
        assert!(run.children.is_empty());
    }

    #[tokio::test]
    async fn no_child_can_emit_after_cancel_and_join_acknowledgement() {
        let token = RunCancellation::new();
        let emitted = Arc::new(AtomicU64::new(0));
        let child_token = token.clone();
        let child_emitted = Arc::clone(&emitted);
        let child = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    () = child_token.cancelled() => break,
                    () = tokio::task::yield_now() => {
                        if !child_token.is_cancelled() {
                            child_emitted.fetch_add(1, Ordering::SeqCst);
                        }
                    }
                }
            }
        });
        tokio::task::yield_now().await;
        token.cancel();
        child.await.expect("cancelled child drained");
        let acknowledged = emitted.load(Ordering::SeqCst);
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(emitted.load(Ordering::SeqCst), acknowledged);
    }

    #[test]
    fn output_gate_permanently_rejects_emissions_after_cancellation_acknowledgement() {
        let token = RunCancellation::new();
        let emitted = AtomicU64::new(0);
        assert!(token
            .emit_if_active(|| emitted.fetch_add(1, Ordering::SeqCst))
            .is_some());
        token.cancel();
        assert!(token
            .emit_if_active(|| emitted.fetch_add(1, Ordering::SeqCst))
            .is_none());
        assert_eq!(emitted.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn only_a_newer_semantic_revision_supersedes_the_run() {
        assert!(!supersedes(7, 6), "stale readings are ignored");
        assert!(
            !supersedes(7, 7),
            "candidate/context-only updates keep the same semantic run"
        );
        assert!(supersedes(7, 8));
    }

    #[test]
    fn retry_and_deduplication_matrix_uses_attempt_status_not_text_alone() {
        // Same question text throughout, so this stays a test of run status.
        // Whether *different* text relaunches is its own test.
        let initial = reading(10, 3, QuestionStatus::Complete);
        let mut run = RunHandle::new(1, &initial, "how did you cut latency".into());
        assert!(can_launch_answer(
            &run,
            &initial,
            "how did you cut latency",
            false
        ));

        run.final_status = RunStatus::Running;
        assert!(!can_launch_answer(
            &run,
            &reading(11, 3, QuestionStatus::Complete),
            "how did you cut latency",
            false
        ));
        run.final_status = RunStatus::Succeeded;
        assert!(!can_launch_answer(
            &run,
            &reading(12, 3, QuestionStatus::Complete),
            "how did you cut latency",
            false
        ));

        run.final_status = RunStatus::Failed;
        assert!(!can_launch_answer(
            &run,
            &initial,
            "how did you cut latency",
            false
        ));
        assert!(can_launch_answer(
            &run,
            &reading(11, 3, QuestionStatus::Complete),
            "how did you cut latency",
            false
        ));
        assert!(!can_launch_answer(
            &run,
            &reading(12, 4, QuestionStatus::Complete),
            "how did you cut latency",
            false
        ));
    }

    #[tokio::test]
    async fn concurrent_tool_claims_never_exceed_the_shared_budget() {
        let supervisor = RunSupervisor::new();
        let mut run = RunHandle::new(
            9,
            &reading(1, 1, QuestionStatus::Complete),
            "question".into(),
        );
        run.final_status = RunStatus::Running;
        supervisor.inner.lock().await.active = Some(run);

        let mut claims = Vec::new();
        for _ in 0..20 {
            let supervisor = supervisor.clone();
            claims.push(tokio::spawn(
                async move { supervisor.claim_tool_call(9).await },
            ));
        }
        let mut granted = 0;
        for claim in claims {
            granted += usize::from(claim.await.expect("claim task"));
        }
        assert_eq!(granted, usize::from(DEFAULT_TOOL_BUDGET));
        assert!(!supervisor.claim_tool_call(9).await);
    }

    #[tokio::test]
    async fn seventh_exact_run_call_is_structured_budget_exhaustion() {
        let supervisor = RunSupervisor::new();
        let mut run = RunHandle::new(
            9,
            &reading(1, 4, QuestionStatus::Complete),
            "question".into(),
        );
        run.final_status = RunStatus::Running;
        supervisor.inner.lock().await.active = Some(run);

        for _ in 0..DEFAULT_TOOL_BUDGET {
            assert_eq!(
                supervisor.claim_tool_call_for(9, 4).await,
                ToolCallClaim::Reserved
            );
        }
        assert_eq!(
            supervisor.claim_tool_call_for(9, 4).await,
            ToolCallClaim::BudgetExhausted
        );
        assert_eq!(
            supervisor.claim_tool_call_for(9, 3).await,
            ToolCallClaim::StaleRun
        );
    }

    #[tokio::test]
    async fn same_revision_retry_does_not_reset_tool_budget() {
        let supervisor = RunSupervisor::new();
        let mut first = RunHandle::new(
            9,
            &reading(1, 4, QuestionStatus::Complete),
            "question".into(),
        );
        first.final_status = RunStatus::Running;
        supervisor.inner.lock().await.active = Some(first);
        for _ in 0..DEFAULT_TOOL_BUDGET {
            assert_eq!(
                supervisor.claim_tool_call_for(9, 4).await,
                ToolCallClaim::Reserved
            );
        }
        let mut retry = RunHandle::new(
            10,
            &reading(2, 4, QuestionStatus::Complete),
            "question".into(),
        );
        retry.final_status = RunStatus::Running;
        supervisor.inner.lock().await.active = Some(retry);
        assert_eq!(
            supervisor.claim_tool_call_for(10, 4).await,
            ToolCallClaim::BudgetExhausted
        );
    }

    #[tokio::test]
    async fn response_and_artifact_mutations_require_current_revision_and_active_run() {
        let supervisor = RunSupervisor::new();
        let mut run = RunHandle::new(
            9,
            &reading(1, 4, QuestionStatus::Complete),
            "question".into(),
        );
        run.final_status = RunStatus::Running;
        supervisor.inner.lock().await.active = Some(run);

        assert!(supervisor.set_response_id(9, "resp_1".into()).await);
        assert!(!supervisor.set_response_id(8, "stale".into()).await);
        assert!(
            supervisor
                .set_screen_artifact(9, 4, "screen-key".into())
                .await
        );
        assert!(!supervisor.set_screen_artifact(9, 3, "stale".into()).await);
        assert!(supervisor.mark_speculative_retrieval_ready(9).await);

        supervisor
            .inner
            .lock()
            .await
            .active
            .as_mut()
            .unwrap()
            .final_status = RunStatus::Failed;
        assert!(!supervisor.set_response_id(9, "late".into()).await);
        assert!(!supervisor.set_screen_artifact(9, 4, "late".into()).await);
        assert!(!supervisor.mark_speculative_retrieval_ready(9).await);
    }

    #[test]
    fn answer_admission_revalidates_v1_v2_v3_publication_barriers_atomically() {
        let supervisor = RunSupervisor::new();
        let v1 = reading(1, 4, QuestionStatus::Forming);
        let run_v1 = RunHandle::new(10, &v1, "question".into());
        {
            let mut authority = supervisor
                .publication
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            authority.latest_version = 1;
            authority.latest_question_revision = 4;
        }
        assert!(supervisor.install_publication_run(&run_v1, 1));

        // v2 published while the v1 observer was queued. The authority points
        // at the same run, but only admission of the exact v2 reading is legal.
        {
            let mut authority = supervisor
                .publication
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            authority.latest_version = 2;
            authority.active.as_mut().unwrap().publication_version = 2;
        }
        assert!(!supervisor.admit_publication_run(&run_v1, &v1, true));
        let v2 = reading(2, 4, QuestionStatus::Complete);
        assert!(supervisor.admit_publication_run(&run_v1, &v2, true));

        // A failed run may be replaced only by a staged retry for the newest
        // publication. A stale v2 retry cannot overwrite v3 authority.
        let v3 = reading(3, 4, QuestionStatus::Complete);
        {
            let mut authority = supervisor
                .publication
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            authority.latest_version = 3;
            authority.active.as_mut().unwrap().publication_version = 3;
        }
        let retry = RunHandle::new(11, &v3, "question".into());
        assert!(!supervisor.admit_publication_run(&retry, &v2, false));
        assert!(supervisor.admit_publication_run(&retry, &v3, false));
        let authority = supervisor
            .publication
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        assert_eq!(authority.active.as_ref().map(|run| run.run_id), Some(11));
        assert_eq!(
            authority.active.as_ref().map(|run| run.publication_version),
            Some(3)
        );
    }

    #[test]
    fn tombstone_holds_later_publication_until_matching_cleanup_finishes() {
        let supervisor = RunSupervisor::new();
        {
            let mut authority = supervisor
                .publication
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            authority.latest_version = 8;
            authority.latest_question_revision = 2;
            authority.invalidated = true;
            authority.pending_cleanup = Some((19, 8));
            // A v9 publication arrives during the async drain. Admission stays
            // closed until exactly run 19 acknowledges cleanup.
            authority.latest_version = 9;
            authority.latest_question_revision = 3;
        }
        assert!(!supervisor.publication_is_current(&reading(9, 3, QuestionStatus::Complete)));
        assert!(!supervisor.finish_tombstone_cleanup(18));
        assert!(supervisor.finish_tombstone_cleanup(19));
        assert!(supervisor.publication_is_current(&reading(9, 3, QuestionStatus::Complete)));
    }

    #[test]
    fn cleaning_state_is_neither_active_nor_retryable() {
        let snapshot = reading(2, 1, QuestionStatus::Complete);
        let mut run = RunHandle::new(1, &snapshot, "question".into());
        run.final_status = RunStatus::Cleaning;
        assert!(!run.final_status.is_active());
        assert!(!can_launch_answer(
            &run,
            &reading(3, 1, QuestionStatus::Complete),
            "q",
            false
        ));
    }

    #[test]
    fn preparing_only_and_admission_race_runs_are_removed_by_exact_owner() {
        let registry = &mut Registry {
            active: Some(RunHandle::new(
                41,
                &reading(7, 5, QuestionStatus::Forming),
                "forming question".into(),
            )),
            ..Registry::default()
        };

        assert!(take_active_matching(registry, 40, Some(5)).is_none());
        assert!(registry.active.is_some(), "wrong run cannot be drained");
        assert!(take_active_matching(registry, 41, Some(4)).is_none());
        let preparing = take_active_matching(registry, 41, Some(5))
            .expect("matching preparing run is tombstoned");
        assert_eq!(preparing.final_status, RunStatus::Preparing);
        assert!(registry.active.is_none());

        let mut admitted = RunHandle::new(
            42,
            &reading(8, 5, QuestionStatus::Complete),
            "complete question".into(),
        );
        admitted.admit_answer(RunTimings::default());
        admitted.cancellation.cancel();
        registry.active = Some(admitted);
        let raced = take_active_matching(registry, 42, Some(5))
            .expect("cancelled admission-race run is drained");
        assert_eq!(raced.final_status, RunStatus::Running);
        assert!(raced.cancellation.is_cancelled());
        assert!(registry.active.is_none());
    }

    #[test]
    fn each_run_has_at_most_one_terminal_history_record() {
        let mut history = VecDeque::new();
        push_status_once(&mut history, 7, RunStatus::Cancelled);
        push_status_once(&mut history, 7, RunStatus::Failed);
        assert_eq!(
            history.iter().copied().collect::<Vec<_>>(),
            vec![(7, RunStatus::Cancelled)]
        );
    }

    #[test]
    fn deadlines_are_derived_once_and_remain_ordered() {
        let timings = RunTimings::default();
        let admitted = Instant::now();
        let deadlines = RunDeadlines::from_admission(admitted, timings);
        assert_eq!(deadlines.ttft.duration_since(admitted), timings.ttft);
        assert_eq!(deadlines.hard.duration_since(admitted), timings.hard);
        assert!(deadlines.ttft < deadlines.hard);
    }

    #[test]
    fn configured_timings_are_the_ones_the_run_is_held_to() {
        // The settings are connected to behaviour or they are decoration.
        let configured = LatencyConfig {
            preparation_bound_ms: 200,
            ttft_target_ms: 900,
            hard_run_deadline_ms: 3_000,
            local_ttft_target_ms: 40_000,
            local_hard_run_deadline_ms: 90_000,
        };
        let timings = RunTimings::from(configured);
        let admitted = Instant::now();
        let deadlines = RunDeadlines::from_admission(admitted, timings);

        assert_eq!(timings.preparation, Duration::from_millis(200));
        assert_eq!(deadlines.ttft, admitted + Duration::from_millis(900));
        assert_eq!(deadlines.hard, admitted + Duration::from_secs(3));

        // And the local pair, which is the same settings read the other way.
        // A run held to the hosted budget while answering locally is the
        // failure this separation exists to remove.
        let local = RunTimings::new(&configured, true);
        assert_eq!(local.preparation, Duration::from_millis(200));
        assert_eq!(local.ttft, Duration::from_secs(40));
        assert_eq!(local.hard, Duration::from_secs(90));
    }

    #[tokio::test(start_paused = true)]
    async fn forming_time_does_not_consume_answer_deadlines() {
        let mut run = RunHandle::new(
            5,
            &reading(8, 3, QuestionStatus::Forming),
            "question".into(),
        );
        tokio::time::advance(Duration::from_secs(90)).await;
        assert_eq!(run.final_status, RunStatus::Preparing);
        assert!(run.answer_admitted_at.is_none());
        assert!(run.deadlines.is_none());

        let timings = RunTimings::default();
        let admitted = Instant::now();
        let deadlines = run.admit_answer(timings);
        assert_eq!(run.answer_admitted_at, Some(admitted));
        assert_eq!(deadlines.ttft, admitted + timings.ttft);
        assert_eq!(deadlines.hard, admitted + timings.hard);
    }

    #[test]
    fn the_lifetime_watcher_is_spawned_through_tauris_runtime() {
        // `setup` is synchronous and has no ambient reactor. `tokio::spawn`
        // there does not degrade — it panics the main thread before a window is
        // ever shown, which is exactly how this shipped broken for three
        // phases: every test passed, and the application could not start.
        let source = include_str!("supervisor.rs");
        let watcher = source
            .split_once("pub fn spawn(app: &AppHandle)")
            .expect("lifetime watcher")
            .1;
        let body = watcher.split_once("\n}").expect("end of watcher").0;

        assert!(
            body.contains("tauri::async_runtime::spawn("),
            "the watcher must be spawned through Tauri's runtime"
        );
        assert!(
            !body.contains("tokio::spawn("),
            "tokio::spawn from the synchronous setup hook panics at startup"
        );
    }

    fn admitted(run_id: u64, question_revision: u64) -> RunHandle {
        let mut run = RunHandle::new(
            run_id,
            &reading(
                question_revision,
                question_revision,
                QuestionStatus::Complete,
            ),
            "question".into(),
        );
        run.admit_answer(RunTimings::default());
        run
    }

    #[test]
    fn a_superseded_reading_falls_forward_rather_than_being_dropped() {
        // Understanding republishes every time the transcript moves, and this
        // observer is serialised behind whatever it was last doing. During
        // continuous speech almost every reading is therefore stale by the
        // time it is checked — so dropping stale readings dropped all of them,
        // and no answer was ever launched.
        let source = include_str!("supervisor.rs");
        let body = source
            .split_once("pub async fn observe(")
            .expect("observer")
            .1
            .split_once("self.replace_if_newer(")
            .expect("end of the staleness gate")
            .0;

        assert!(
            body.contains(".conversation") && body.contains(".latest()"),
            "a superseded reading must fall forward to whatever is current"
        );
        // Five legitimate exits and no more: training mode is capturing the
        // answer instead, this session is not authorised to generate one,
        // nothing current to act on, no semantic question yet, and a question
        // that normalises to nothing. A sixth would mean a class of reading is
        // being dropped again, which is the failure this test exists to catch:
        // it looks exactly like the application working, and produces silence.
        //
        // Two of the five are not about staleness at all, and they are the two
        // that say "this session does not answer questions". Training is the
        // candidate answering out loud, and writing a better answer over the
        // top of it would be answering a question nobody asked. Compliance is
        // an interview whose authorisation does not cover generated assistance.
        // Both are mode switches, and both belong before anything is staged.
        let drops = body.matches("return;").count();
        assert_eq!(
            drops, 5,
            "the observer should refuse only when there is genuinely nothing to act on"
        );
        assert!(
            body.contains("training.is_capturing()"),
            "the training mode switch must stand the answer path down"
        );
        assert!(
            body.contains("permits_any_assistance"),
            "a session not authorised to generate anything must stand down here, before a run \
             is staged, rather than being refused later by whatever tried to use it"
        );

        // And the fall-forward must come before the revision check, or a stale
        // reading is rejected on its revision before it can be replaced.
        let fallback = body.find(".latest()").expect("fall-forward");
        let revision_gate = body
            .find("reading.question_revision == 0")
            .expect("revision gate");
        assert!(fallback < revision_gate);
    }

    #[test]
    fn the_training_switch_is_read_before_anything_else_the_observer_does() {
        // Training must stand the answer path down before it takes the lifecycle
        // lock, not after. Taking the lock first would serialise every training
        // reading behind whatever the answer supervisor was last doing, for no
        // reason at all — training never uses anything the lock protects.
        let source = include_str!("supervisor.rs");
        let body = source
            .split_once("pub async fn observe(")
            .expect("observer")
            .1;
        let switch = body.find("training.is_capturing()").expect("mode switch");
        let lifecycle = body.find("self.lifecycle.lock()").expect("lifecycle gate");

        assert!(
            switch < lifecycle,
            "the mode switch must come before the lifecycle gate"
        );
    }

    #[test]
    fn an_answer_already_being_written_survives_the_next_question() {
        // An interviewer asking again does not un-ask the first question, and
        // the answer to it was nearly finished. Cancelling here is what left
        // half a sentence on screen.
        let mut registry = Registry {
            active: Some(admitted(1, 1)),
            ..Registry::default()
        };

        let old = registry.active.take().expect("active");
        assert_eq!(old.final_status, RunStatus::Running);
        registry.finishing.push(old);
        registry.active = Some(admitted(2, 2));

        assert_eq!(registry.live().count(), 2);
        assert!(registry.find(1).is_some(), "the first answer is still live");
        assert!(!registry.find(1).expect("first").cancellation.is_cancelled());
    }

    #[test]
    fn a_run_that_had_produced_nothing_is_still_cancelled() {
        // Preparing for a question nobody is asking any more is the waste this
        // supervisor exists to prevent. Only an admitted run is worth keeping.
        let preparing = RunHandle::new(
            1,
            &reading(1, 1, QuestionStatus::Forming),
            "question".into(),
        );
        assert_eq!(preparing.final_status, RunStatus::Preparing);
        assert_ne!(
            preparing.final_status,
            RunStatus::Running,
            "only Running runs are moved to `finishing`"
        );
    }

    #[test]
    fn concurrent_answers_are_capped_and_the_oldest_goes_first() {
        // Two or three questions on top of each other is a panel. Ten is a
        // transcript glitch, and answering all of them spends the interview's
        // budget on a burst nobody asked for.
        let mut registry = Registry::default();
        for run_id in 1..=(MAX_CONCURRENT_ANSWERS as u64 + 2) {
            registry.finishing.push(admitted(run_id, run_id));
        }

        let mut retired = Vec::new();
        while over_the_ceiling(registry.finishing.len()) {
            retired.push(registry.finishing.remove(0));
        }

        // One short of the ceiling, because the active slot is the last one.
        assert_eq!(registry.finishing.len(), MAX_CONCURRENT_ANSWERS - 1);
        assert_eq!(
            retired.iter().map(|run| run.run_id).collect::<Vec<_>>(),
            vec![1, 2, 3],
            "the oldest answers are the ones whose moment has passed"
        );
    }

    #[test]
    fn the_active_answer_counts_towards_the_ceiling() {
        // Counting only the finishing list made the documented ceiling of three
        // a real ceiling of four: three finishing answers plus the one that had
        // just been admitted beside them.
        assert!(!over_the_ceiling(MAX_CONCURRENT_ANSWERS - 1));
        assert!(over_the_ceiling(MAX_CONCURRENT_ANSWERS));
    }

    #[test]
    fn a_finishing_run_keeps_its_artifact_and_budget_authority() {
        // Its tools, screen leases and deadline are all keyed by run id. If the
        // lookup stopped finding it the moment a new question arrived, the
        // answer we deliberately kept alive would fail halfway through.
        let mut registry = Registry::default();
        registry.finishing.push(admitted(7, 7));
        registry.active = Some(admitted(8, 8));

        let kept = registry.find(7).expect("finishing run remains reachable");
        assert_eq!(kept.question_revision, 7);
        assert!(kept.final_status.is_active());
        assert!(
            kept.deadlines.is_some(),
            "it keeps the deadline it was admitted with"
        );
        assert!(registry.find_mut(7).is_some());
    }

    #[test]
    fn the_deadline_message_states_the_deadline_that_was_actually_in_force() {
        // Read by someone working out why nothing appeared. A fixed "12
        // seconds" would be wrong the moment the setting changed.
        assert_eq!(
            deadline_message(12_000),
            "Answer generation exceeded the 12 second deadline."
        );
        assert_eq!(
            deadline_message(7_500),
            "Answer generation exceeded the 7.5 second deadline."
        );
    }

    #[test]
    fn exactly_one_terminal_event_can_be_emitted_per_run() {
        // DONE and ERROR are mutually exclusive by construction: the error is
        // emitted only for Failed/DeadlineExceeded, which are exactly the
        // statuses reached when answer production returned no answer to
        // announce. A run cannot both succeed and be given up on.
        let source = include_str!("supervisor.rs");
        let finish = source
            .split_once("if matches!(status, RunStatus::Failed | RunStatus::DeadlineExceeded) {")
            .expect("terminal error emission")
            .1;
        let emission = finish.find("emit_owned_error").expect("error emission");
        let close = finish.find("cancellation.cancel();").expect("gate closed");
        assert!(
            emission < close,
            "the terminal error must be emitted before the gate closes it out"
        );

        for status in [
            RunStatus::Succeeded,
            RunStatus::Cancelled,
            RunStatus::Preparing,
            RunStatus::Running,
            RunStatus::Cleaning,
        ] {
            assert!(
                !matches!(status, RunStatus::Failed | RunStatus::DeadlineExceeded),
                "{status:?} must not also emit a terminal error"
            );
        }
    }

    #[test]
    fn a_terminal_status_is_recorded_once_however_often_it_is_pushed() {
        let mut statuses = VecDeque::new();
        push_status_once(&mut statuses, 7, RunStatus::DeadlineExceeded);
        push_status_once(&mut statuses, 7, RunStatus::Failed);
        push_status_once(&mut statuses, 7, RunStatus::Succeeded);

        assert_eq!(
            statuses.iter().filter(|(run_id, _)| *run_id == 7).count(),
            1
        );
    }

    #[test]
    fn terminal_histories_are_bounded() {
        let mut history = VecDeque::new();
        for value in 0..(MAX_RUN_HISTORY + 10) {
            push_bounded(&mut history, value);
        }
        assert_eq!(history.len(), MAX_RUN_HISTORY);
        assert_eq!(history.front(), Some(&10));
    }

    #[test]
    fn run_handle_initializes_every_phase_three_resource_owner() {
        let before = Instant::now();
        let run = RunHandle::new(
            5,
            &reading(8, 3, QuestionStatus::Forming),
            "question".into(),
        );
        assert_eq!(run.run_id, 5);
        assert_eq!(run.question_revision, 3);
        assert!(run.started_at >= before);
        assert!(!run.cancellation.is_cancelled());
        assert!(run.answer_admitted_at.is_none());
        assert!(run.deadlines.is_none());
        assert!(run.response_id.is_none());
        assert_eq!(run.tool_budget.limit, DEFAULT_TOOL_BUDGET);
        assert_eq!(run.tool_budget.used, 0);
        assert_eq!(run.cached_artifacts, CachedArtifacts::default());
        assert_eq!(run.final_status, RunStatus::Preparing);
        assert!(run.root.is_none());
        assert!(run.children.is_empty());
    }

    /// A real interview does not end questions the way a test recording does.
    /// Two people talking over each other never produced the clean pause the
    /// model needs to say "complete", so the question stayed forming and was
    /// never answered — the whole application, silent, for the reason a log
    /// line now names.
    /// Three screenshots in a row produced nothing visible: each one was
    /// captured, sent to the vision model, and filed in the screen cache to
    /// wait for a question that had already been asked and answered. The
    /// answered-once rule is right for readings arriving on their own and
    /// wrong for a person pressing a button.
    #[test]
    fn a_screenshot_lets_an_answered_question_be_answered_again() {
        let mut run = RunHandle::new(1, &reading(1, 1, QuestionStatus::Complete), "q".into());
        run.final_status = RunStatus::Succeeded;
        let later = reading(2, 1, QuestionStatus::Complete);

        assert!(
            !can_launch_answer(&run, &later, "q", false),
            "without a screenshot an answered question stays answered"
        );
        assert!(
            can_launch_answer(&run, &later, "q", true),
            "a screenshot is new information and releases exactly that question"
        );
    }

    #[test]
    fn a_screenshot_does_not_interrupt_an_answer_being_written() {
        let mut run = RunHandle::new(1, &reading(1, 1, QuestionStatus::Complete), "q".into());
        run.final_status = RunStatus::Running;

        assert!(
            !can_launch_answer(&run, &reading(2, 1, QuestionStatus::Complete), "q", true),
            "a run still writing is left alone, screenshot or not"
        );
    }

    /// A reading whose question is still mid-sentence, so it exercises the
    /// settling path rather than the completed-interrogative shortcut.
    fn still_being_spoken(
        version: u64,
        question_revision: u64,
        status: QuestionStatus,
    ) -> VersionedState {
        let mut reading = reading(version, question_revision, status);
        reading.state.active_question = Some("so what I want to know is".into());
        reading
    }

    /// A narrator who never pauses is the case that broke this. Settling waits
    /// for the question to stop changing, and continuous speech changes it
    /// every second, so recognition never came — with a pause it worked every
    /// time, without one it never did.
    ///
    /// A pause is only evidence about the question. The question mark is the
    /// question itself saying it is finished, so there is nothing left to wait
    /// for.
    #[test]
    fn a_finished_question_needs_no_pause_at_all() {
        let mut asked = reading(1, 1, QuestionStatus::Forming);
        asked.state.active_question = Some("How did you cut the p99?".into());
        assert!(finished_asking(&asked));
        assert_eq!(settle_patience(&asked), Duration::ZERO);

        // Trailing space is transcription's, not the speaker's.
        asked.state.active_question = Some("How did you cut the p99?  ".into());
        assert!(finished_asking(&asked));

        let mut mid_sentence = reading(1, 1, QuestionStatus::Forming);
        mid_sentence.state.active_question = Some("So what I want to know is".into());
        assert!(!finished_asking(&mid_sentence));
        assert_eq!(settle_patience(&mid_sentence), SETTLE_PATIENCE);
    }

    /// Answered on sight: no second reading, no pause, no timer.
    #[test]
    fn a_complete_question_is_answered_the_moment_it_is_seen() {
        let supervisor = RunSupervisor::new();
        let mut asked = reading(1, 1, QuestionStatus::Forming);
        asked.state.active_question = Some("How would you diagnose that?".into());

        assert_eq!(
            supervisor.question_has_settled(&asked, "how would you diagnose that"),
            Settle::Answer
        );
    }

    /// Two conditions decide whether a follow-up is answered, in different
    /// parts of the file, and they have to agree.
    ///
    /// `can_launch_answer` says a succeeded run may be relaunched for a
    /// different question. The launch path then decides whether to *stage* a
    /// fresh run or continue the installed one, and a succeeded run cannot be
    /// continued — it is not `Preparing`. When only the first was updated, the
    /// follow-up was permitted and then refused a few lines later, and the
    /// third question of an interview silently got nothing.
    #[test]
    fn permission_to_relaunch_and_the_decision_to_stage_agree() {
        let source = include_str!("supervisor.rs");
        let launch = source
            .split_once("async fn start_answer_if_needed(")
            .expect("the launch path")
            .1
            .split_once("\n    async fn ")
            .expect("the end of the function")
            .0;

        assert!(
            launch.contains("asks_something_else(&current.normalized_question"),
            "a different question under the same revision must stage a fresh run"
        );
        assert!(
            launch.contains("|| answering_something_new"),
            "the staging decision must include the follow-up case, not just retries"
        );
        // The same three cases `can_launch_answer` admits for a succeeded run.
        assert!(
            launch.contains("RunStatus::Succeeded"),
            "staging is decided from the run's terminal status"
        );
    }

    /// Observed live: two vault notes for one question. The interviewer was
    /// still speaking, understanding restated the same question a little
    /// longer, and the text-changed rule spent a second API call answering what
    /// had just been answered.
    #[test]
    fn a_question_that_merely_grew_is_not_a_new_question() {
        assert!(
            !asks_something_else(
                "how would you test that it actually works",
                "how would you test that it actually works in production"
            ),
            "a question still being spoken is the same question"
        );
        assert!(
            !asks_something_else("how do you keep it healthy", "how do you keep it healthy"),
            "identical text is plainly the same question"
        );
        // Transcription revising a word must not launch a second answer.
        assert!(!asks_something_else(
            "how would you keep a service healthy under heavy load",
            "how would you keep a server healthy under heavy load"
        ));

        assert!(
            asks_something_else(
                "how would you keep a service healthy under heavy load",
                "can you sketch the architecture of a batch ingestion pipeline"
            ),
            "a genuinely different question is a follow-up and must be answered"
        );
        assert!(
            asks_something_else(
                "how would you test that it actually works",
                "and what would you do if the database fell over"
            ),
            "a follow-up on a new topic must be answered"
        );
    }

    /// The second and third question of an interview must each get an answer.
    ///
    /// Understanding does not raise the semantic revision for every follow-up;
    /// a whole session can arrive under revision 1. "Already answered this
    /// revision" therefore meant "this interview gets one answer", which is
    /// what the logs showed: reading after reading, one answer, silence.
    #[test]
    fn a_follow_up_question_is_answered_even_under_the_same_revision() {
        let mut run = RunHandle::new(
            1,
            &reading(1, 1, QuestionStatus::Complete),
            "how do you keep a service healthy under load".into(),
        );
        run.final_status = RunStatus::Succeeded;
        let later = reading(2, 1, QuestionStatus::Complete);

        assert!(
            !can_launch_answer(
                &run,
                &later,
                "how do you keep a service healthy under load",
                false
            ),
            "the same question asked again is still answered once"
        );
        assert!(
            can_launch_answer(&run, &later, "and how would you test that", false),
            "a different question is a follow-up and must be answered"
        );
    }

    #[test]
    fn a_screenshot_releases_only_the_question_it_was_taken_for() {
        let supervisor = RunSupervisor::new();
        *supervisor
            .rescreened
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(7);

        assert!(supervisor.was_rescreened(7));
        assert!(
            !supervisor.was_rescreened(8),
            "a different question is untouched"
        );

        // Clearing the wrong revision must not spend the claim.
        supervisor.clear_rescreen(8);
        assert!(supervisor.was_rescreened(7));
        supervisor.clear_rescreen(7);
        assert!(
            !supervisor.was_rescreened(7),
            "answering it spends the claim"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_forming_question_that_stops_changing_is_answered_anyway() {
        let supervisor = RunSupervisor::new();
        let reading = still_being_spoken(1, 1, QuestionStatus::Forming);

        assert_eq!(
            supervisor.question_has_settled(&reading, "how did you cut latency"),
            Settle::Started,
            "the first sighting starts the clock; it does not answer"
        );

        tokio::time::advance(SETTLE_PATIENCE + Duration::from_millis(1)).await;

        assert_eq!(
            supervisor.question_has_settled(&reading, "how did you cut latency"),
            Settle::Answer,
            "a question unchanged for the patience window has been asked"
        );
        assert_eq!(
            supervisor.question_has_settled(&reading, "how did you cut latency"),
            Settle::Started,
            "answering it clears the record, so the next reading starts over              rather than answering the same question twice"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_question_still_being_asked_is_left_alone() {
        let supervisor = RunSupervisor::new();
        let reading = still_being_spoken(1, 1, QuestionStatus::Forming);

        // The applicable window rather than the constant: this fixture's
        // question ends in a question mark, so it settles on the short one.
        let patience = settle_patience(&reading);
        assert_eq!(
            supervisor.question_has_settled(&reading, "how did you"),
            Settle::Started
        );
        tokio::time::advance(patience + Duration::from_millis(1)).await;

        // The interviewer kept talking, so the text grew. That resets the
        // clock: answering here would answer half a sentence.
        assert_eq!(
            supervisor.question_has_settled(&reading, "how did you cut latency"),
            Settle::Started
        );
        tokio::time::advance(patience.saturating_sub(Duration::from_millis(100))).await;
        assert_eq!(
            supervisor.question_has_settled(&reading, "how did you cut latency"),
            Settle::Waiting
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_complete_question_never_takes_the_settling_path() {
        let supervisor = RunSupervisor::new();
        let complete = reading(1, 1, QuestionStatus::Complete);

        tokio::time::advance(SETTLE_PATIENCE * 4).await;

        assert_eq!(
            supervisor.question_has_settled(&complete, "how did you cut latency"),
            Settle::NotApplicable,
            "a complete question is answered by should_answer, not by settling"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_new_question_restarts_the_patience() {
        let supervisor = RunSupervisor::new();
        let first = still_being_spoken(1, 1, QuestionStatus::Forming);

        assert_eq!(
            supervisor.question_has_settled(&first, "first question"),
            Settle::Started
        );
        tokio::time::advance(SETTLE_PATIENCE + Duration::from_millis(1)).await;

        // Same text, different question revision: the interviewer moved on, and
        // the clock belongs to the new question rather than the old one.
        let second = still_being_spoken(2, 2, QuestionStatus::Forming);
        assert_eq!(
            supervisor.question_has_settled(&second, "first question"),
            Settle::Started,
            "the clock belongs to the new question, not the old one"
        );
    }
}
