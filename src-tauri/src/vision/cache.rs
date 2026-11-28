//! Session-scoped rolling screen context.
//!
//! Captures stay in backend memory. IPC, tools, diagnostics, and logs receive
//! metadata and validated model analysis only; the JPEG is deliberately held
//! behind a private `Arc` that does not implement `Serialize`.

use std::collections::{HashMap, VecDeque};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use futures_util::FutureExt as _;
use serde::Serialize;
use tauri::{AppHandle, Manager as _};
use tokio::sync::{watch, Mutex, Notify};

use crate::conversation::{ScreenFidelity, VersionedState};
use crate::error::{AppError, Result};
use crate::state::AppState;
use crate::vision::analysis::ScreenAnalysis;
use crate::vision::capture::{self, CapturedScreen, Screenshot};

pub const CAPTURE_INTERVAL: Duration = Duration::from_millis(750);
pub const FRAME_FRESHNESS: Duration = Duration::from_secs(3);
pub const MAX_CHANGED_FRAMES: usize = 2;
pub const MAX_CACHED_ANALYSES: usize = 2;

const PREVIEW_WIDTH: u32 = 64;
const PREVIEW_HEIGHT: u32 = 36;
/// Average grayscale movement (0..=255) needed to retain a changed frame.
const MATERIAL_CHANGE_THRESHOLD: f64 = 3.0;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisKey {
    pub question_revision: u64,
    pub display: String,
    pub frame_hash: String,
    pub fidelity: ScreenFidelity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenFrameMetadata {
    pub display: String,
    pub frame_hash: String,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
    pub age_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenContextView {
    pub key: AnalysisKey,
    pub frame: ScreenFrameMetadata,
    pub analysis: ScreenAnalysis,
    /// Backend-only lease proving which screen-session generation and exact
    /// retained frame authorized this reading. Pixels and authority tokens are
    /// never exposed over IPC.
    #[serde(skip)]
    pub(crate) authority: ScreenAuthorityToken,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScreenAuthorityToken {
    generation: u64,
    frame_sequence: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureResult {
    pub changed: bool,
    pub frame: ScreenFrameMetadata,
    /// Present only when this refresh completed a validated analysis for the
    /// exact returned frame and current question revision.
    pub context: Option<ScreenContextView>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenCacheStats {
    pub running: bool,
    pub captures: u64,
    pub changed_frames: u64,
    pub unchanged_frames: u64,
    pub capture_failures: u64,
    pub analyses_started: u64,
    pub analyses_completed: u64,
    pub analysis_failures: u64,
    pub retained_frames: usize,
    pub cached_analyses: usize,
    pub latest_frame: Option<ScreenFrameMetadata>,
    pub last_error: Option<String>,
}

struct Preview {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

#[derive(Clone)]
struct CachedFrame {
    captured_at: Instant,
    hash: String,
    sequence: u64,
    preview: Arc<Preview>,
    screenshot: Arc<Screenshot>,
}

#[derive(Clone)]
struct RetainedCapture {
    result: CaptureResult,
    frame: CachedFrame,
}

#[derive(Debug, Clone, Copy)]
/// Whether this capture must produce an exact image, or may stop at the
/// preview when the screen has not moved.
///
/// Fidelity is deliberately not part of this. It selects the detail the
/// provider is asked for and has no bearing on the bytes `prepare` produces,
/// so letting it reach this decision only ever caused identical images to be
/// encoded again.
struct CapturePolicy {
    force_exact: bool,
}

impl CapturePolicy {
    /// May stop at the preview when the screen has not moved.
    ///
    /// No production caller since the screen became explicit-only; kept
    /// because it is the other half of the policy this type exists to express,
    /// and the tests that pin change-detection are written through it.
    #[cfg_attr(not(test), allow(dead_code))]
    const fn rolling() -> Self {
        Self { force_exact: false }
    }

    const fn explicit() -> Self {
        Self { force_exact: true }
    }
}

enum ProcessedCapture {
    PreviewUnchanged,
    Exact {
        preview: Preview,
        screenshot: Screenshot,
        hash: String,
    },
}

impl std::fmt::Debug for CachedFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedFrame")
            .field("captured_at", &self.captured_at)
            .field("hash", &self.hash)
            .field("info", &self.screenshot.info)
            .finish_non_exhaustive()
    }
}

impl CachedFrame {
    fn metadata(&self, now: Instant) -> ScreenFrameMetadata {
        ScreenFrameMetadata {
            display: self.screenshot.info.display.clone(),
            frame_hash: self.hash.clone(),
            width: self.screenshot.info.width,
            height: self.screenshot.info.height,
            bytes: self.screenshot.info.bytes,
            age_ms: now.saturating_duration_since(self.captured_at).as_millis() as u64,
        }
    }
}

#[derive(Debug, Clone)]
struct CachedAnalysis {
    key: AnalysisKey,
    analysis: ScreenAnalysis,
}

#[derive(Debug, Default)]
struct RevisionState {
    current_revision: u64,
    analyses: VecDeque<CachedAnalysis>,
    automatic_uploads: HashMap<(u64, ScreenFidelity), UploadBudget>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UploadBudget {
    Reserved,
    Consumed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RevisionTransition {
    Current,
    Advanced,
    Stale,
}

#[derive(Debug, Default)]
struct Lifecycle {
    worker: Option<tokio::task::JoinHandle<()>>,
    cancel: Option<watch::Sender<bool>>,
}

/// Owns blocking capture/resize/encode jobs independently of the async caller.
/// Dropping a timed-out tool future drops its JoinHandle, but not this lease;
/// stop/privacy barriers therefore still wait for native capture to finish.
#[derive(Debug, Default)]
struct BlockingJobs {
    active: AtomicU64,
    drained: Notify,
}

impl BlockingJobs {
    fn begin(self: &Arc<Self>) -> BlockingJobLease {
        self.active.fetch_add(1, Ordering::SeqCst);
        BlockingJobLease(Arc::clone(self))
    }

    async fn wait_drained(&self) {
        loop {
            let notified = self.drained.notified();
            if self.active.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }
}

struct BlockingJobLease(Arc<BlockingJobs>);

impl Drop for BlockingJobLease {
    fn drop(&mut self) {
        if self.0.active.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.drained.notify_waiters();
        }
    }
}

// `Ready` is the common case and the large one: it carries the whole validated
// reading. Boxing it to even out the variants would put an allocation on the
// path that succeeds in order to save bytes on the paths that do not.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
enum AnalysisCompletion {
    Ready(ScreenContextView),
    Failed(String),
    Cancelled,
}

#[derive(Debug)]
struct AbortOnDropTask(Option<tokio::task::JoinHandle<()>>);

impl AbortOnDropTask {
    fn new(task: tokio::task::JoinHandle<()>) -> Self {
        Self(Some(task))
    }

    async fn abort_and_wait(mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
            let _ = task.await;
        }
    }

    fn disarm(&mut self) {
        self.0.take();
    }
}

impl Drop for AbortOnDropTask {
    fn drop(&mut self) {
        if let Some(task) = &self.0 {
            task.abort();
        }
    }
}

#[derive(Debug)]
struct CoordinatedAnalysis {
    id: u64,
    generation: u64,
    completion: watch::Sender<Option<AnalysisCompletion>>,
    cancel: watch::Sender<bool>,
    task: AbortOnDropTask,
}

struct AnalysisWaiter {
    completion: watch::Receiver<Option<AnalysisCompletion>>,
    /// Explicit calls own the work they started. Dropping the waiter (notably
    /// when the tool timeout fires) withdraws that ownership immediately.
    cancel_on_drop: Option<watch::Sender<bool>>,
}

impl Drop for AnalysisWaiter {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel_on_drop.take() {
            let _ = cancel.send(true);
        }
    }
}

#[derive(Debug, Default)]
struct AnalysisCoordinator {
    entries: HashMap<AnalysisKey, CoordinatedAnalysis>,
}

/// Local screen cache owned by `AppState`.
#[derive(Debug)]
pub struct ScreenContextCache {
    lifecycle: Mutex<Lifecycle>,
    /// Serializes explicit refreshes and gives stop/privacy-disable a barrier
    /// it can await before clearing retained session data.
    manual_refresh_gate: Mutex<()>,
    capture_gate: Mutex<()>,
    blocking_jobs: Arc<BlockingJobs>,
    analyses: Mutex<AnalysisCoordinator>,
    frame_signal: watch::Sender<u64>,
    frames: RwLock<VecDeque<CachedFrame>>,
    revision: StdMutex<RevisionState>,
    running: AtomicBool,
    /// Whether this session is authorised to look at the screen.
    ///
    /// Cached rather than asked on demand, because the eligibility decision is
    /// consulted from a dozen synchronous places on the capture path and an
    /// async call at each of them would be a dozen new await points in code
    /// whose ordering is the thing that makes it correct.
    ///
    /// It is refreshed where the session boundary moves — start and stop — and
    /// those are the only moments it can change: an authorisation is fixed for
    /// the life of a session, and changing it mid-session is refused by the
    /// mode-change guardrail. Set to `false` on stop, so a cache left behind by
    /// a finished interview permits nothing.
    compliance_permits: AtomicBool,
    generation: AtomicU64,
    /// Highest terminal question revision. A completed/cancelled run must not
    /// be followed by detached rolling provider work for that same revision.
    terminal_question_revision: AtomicU64,
    frame_sequence: AtomicU64,
    analysis_sequence: AtomicU64,
    captures: AtomicU64,
    changed_frames: AtomicU64,
    unchanged_frames: AtomicU64,
    capture_failures: AtomicU64,
    analyses_started: AtomicU64,
    analyses_completed: AtomicU64,
    analysis_failures: AtomicU64,
    /// A screenshot the person explicitly asked for.
    ///
    /// Understanding decides on its own whether a *spoken* question is about
    /// the screen. This is the other direction: somebody pressing the button or
    /// the hotkey is saying "look at this", about something the transcript may
    /// not mention at all. It therefore opens the same gates `needs_screen`
    /// opens — capture, analysis, and admission into an answer — without
    /// touching any privacy gate, which stays exactly where it was.
    manual_request: StdMutex<Option<ManualScreenRequest>>,
    last_error: StdMutex<Option<String>>,
}

/// How long an explicit screenshot stays available to questions.
///
/// Long enough to press the hotkey and then ask about what is on screen, short
/// enough that a screenshot taken before a digression is not still being
/// consulted two topics later.
pub const MANUAL_SCREEN_VALIDITY: Duration = Duration::from_secs(90);

#[derive(Debug, Clone, Copy)]
struct ManualScreenRequest {
    at: Instant,
    fidelity: ScreenFidelity,
}

impl Default for ScreenContextCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ScreenContextCache {
    pub fn new() -> Self {
        let (frame_signal, _) = watch::channel(0);
        Self {
            lifecycle: Mutex::new(Lifecycle::default()),
            manual_refresh_gate: Mutex::new(()),
            capture_gate: Mutex::new(()),
            blocking_jobs: Arc::new(BlockingJobs::default()),
            analyses: Mutex::new(AnalysisCoordinator::default()),
            frame_signal,
            frames: RwLock::new(VecDeque::with_capacity(MAX_CHANGED_FRAMES)),
            revision: StdMutex::new(RevisionState::default()),
            running: AtomicBool::new(false),
            compliance_permits: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            terminal_question_revision: AtomicU64::new(0),
            frame_sequence: AtomicU64::new(0),
            analysis_sequence: AtomicU64::new(0),
            captures: AtomicU64::new(0),
            changed_frames: AtomicU64::new(0),
            unchanged_frames: AtomicU64::new(0),
            capture_failures: AtomicU64::new(0),
            analyses_started: AtomicU64::new(0),
            analyses_completed: AtomicU64::new(0),
            analysis_failures: AtomicU64::new(0),
            manual_request: StdMutex::new(None),
            last_error: StdMutex::new(None),
        }
    }

    /// Whether this session was authorised to look at the screen.
    ///
    /// Read from the verdict cached at session start. `false` outside a
    /// session, which is what makes a stopped interview capture nothing.
    pub fn compliance_permits(&self) -> bool {
        self.compliance_permits.load(Ordering::SeqCst)
    }

    /// Start the session worker when the feature, the privacy setting and this
    /// session's authorisation all allow it.
    ///
    /// Returns whether a worker is running after the call.
    pub async fn start(&self, app: &AppHandle) -> Result<bool> {
        let mut lifecycle = self.lifecycle.lock().await;
        let worker_finished = lifecycle
            .worker
            .as_ref()
            .is_some_and(tauri::async_runtime::TokioJoinHandle::is_finished);
        if worker_slot_should_restart(lifecycle.worker.is_some(), worker_finished) {
            let finished = lifecycle.worker.take();
            lifecycle.cancel.take();
            self.running.store(false, Ordering::SeqCst);
            if let Some(finished) = finished {
                let _ = finished.await;
            }
        }

        // Eligibility is checked while the lifecycle lock is held, so a
        // concurrent stop/start cannot launch a worker using stale settings.
        let state = app.state::<AppState>();
        let config = state.config().await;
        // Resolved once, here, while the lifecycle lock is held. Every
        // synchronous check further down the capture path reads the result, so
        // they all see one verdict rather than each asking at a slightly
        // different moment.
        let permits = crate::compliance::ComplianceGate::permits(
            app,
            crate::compliance::Capability::ScreenAnalysis,
        )
        .await;
        self.compliance_permits.store(permits, Ordering::SeqCst);
        if !session_worker_allowed(&config, state.conversation.is_running().await, permits) {
            self.running.store(false, Ordering::SeqCst);
            self.generation.fetch_add(1, Ordering::SeqCst);
            if let Some(cancel) = lifecycle.cancel.take() {
                let _ = cancel.send(true);
            }
            self.cancel_all_analyses().await;
            if let Some(worker) = lifecycle.worker.take() {
                let _ = worker.await;
            }
            // A refresh may have started before the privacy/config change.
            // Waiting on its gate makes this return a hard retention/upload
            // barrier; its stale generation prevents any late commit.
            let _refresh = self.manual_refresh_gate.lock().await;
            let _capture = self.capture_gate.lock().await;
            self.blocking_jobs.wait_drained().await;
            self.clear_session();
            return Ok(false);
        }
        if lifecycle.worker.is_some() {
            return Ok(true);
        }

        let (cancel, cancel_rx) = watch::channel(false);
        lifecycle.cancel = Some(cancel);
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        self.running.store(true, Ordering::SeqCst);
        let handle = app.clone();
        lifecycle.worker = Some(tokio::spawn(async move {
            worker(handle, cancel_rx, generation).await;
        }));
        // The worker no longer captures on its own schedule — it wakes on this
        // interval only to notice a screenshot somebody asked for. Saying
        // "rolling screen cache started" would read as automatic capture still
        // running, which is the thing that was removed.
        tracing::info!(
            target: "vision",
            interval_ms = CAPTURE_INTERVAL.as_millis(),
            "screen worker started; captures only when asked"
        );
        Ok(true)
    }

    pub async fn stop(&self) {
        // Keep the lifecycle lock until the old task has exited. This makes a
        // racing start wait rather than launching a replacement that the old
        // stop would subsequently mark stopped or clear.
        let mut lifecycle = self.lifecycle.lock().await;
        // Invalidate all worker and explicit-refresh work before awaiting it.
        // Every retention/provider/store boundary validates this token.
        self.running.store(false, Ordering::SeqCst);
        // The last session's authorisation dies with it. Left set, a cache
        // belonging to a finished interview would still report permission, and
        // the next start would evaluate its own eligibility against a stale
        // yes.
        self.compliance_permits.store(false, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
        // A screenshot taken in the last session is not evidence for the next
        // one, and an armed request would start it capturing immediately.
        self.clear_manual_screen();
        let cancel = lifecycle.cancel.take();
        let worker = lifecycle.worker.take();
        if let Some(cancel) = cancel {
            let _ = cancel.send(true);
        }
        // Provider futures are selected against their own cancellation signal.
        // Abort and await every coordinated upload before waiting on capture.
        self.cancel_all_analyses().await;
        if let Some(worker) = worker {
            let _ = worker.await;
        }
        let _refresh = self.manual_refresh_gate.lock().await;
        // A timed-out caller can drop capture_now while spawn_blocking keeps
        // running. Close registration, then drain those backend-owned jobs.
        let _capture = self.capture_gate.lock().await;
        self.blocking_jobs.wait_drained().await;
        self.clear_session();
        drop(lifecycle);
        tracing::info!(target: "vision", "rolling screen cache stopped");
    }

    /// Cancel and drain only provider analyses owned by one semantic question.
    /// Analyses already started for a newer revision remain untouched.
    pub async fn cancel_question_revision(&self, question_revision: u64) {
        let removed = {
            let mut coordinator = self.analyses.lock().await;
            let keys = coordinator
                .entries
                .keys()
                .filter(|key| key.question_revision == question_revision)
                .cloned()
                .collect::<Vec<_>>();
            keys.into_iter()
                .filter_map(|key| coordinator.entries.remove(&key).map(|entry| (key, entry)))
                .collect::<Vec<_>>()
        };
        for (key, entry) in removed {
            entry
                .completion
                .send_replace(Some(AnalysisCompletion::Cancelled));
            let _ = entry.cancel.send(true);
            self.rollback_automatic_upload(&key);
            entry.task.abort_and_wait().await;
        }
    }

    /// Re-open a same-revision retry. Newer revisions are naturally greater
    /// than the terminal watermark and require no mutation.
    pub(crate) fn reopen_question_revision(&self, question_revision: u64) {
        if question_revision == 0 {
            return;
        }
        let _ = self.terminal_question_revision.compare_exchange(
            question_revision,
            question_revision - 1,
            Ordering::SeqCst,
            Ordering::SeqCst,
        );
    }

    /// Make a question terminal before draining its provider analyses. The
    /// watermark closes the cancel-to-respawn window in the rolling worker;
    /// cached derived text for this revision is removed as well.
    pub(crate) async fn finish_question_revision(&self, question_revision: u64) {
        self.terminal_question_revision
            .fetch_max(question_revision, Ordering::SeqCst);
        {
            let mut revision = self.revision.lock().unwrap_or_else(PoisonError::into_inner);
            revision
                .analyses
                .retain(|cached| cached.key.question_revision != question_revision);
            revision
                .automatic_uploads
                .retain(|(revision, _), _| *revision != question_revision);
        }
        self.cancel_question_revision(question_revision).await;
    }

    /// Capture the configured display now. The privacy/session gate belongs to
    /// the caller so tests and tools cannot accidentally bypass it.
    async fn capture_now(
        &self,
        display: Option<String>,
        policy: CapturePolicy,
        generation: u64,
    ) -> Result<RetainedCapture> {
        let _gate = self.capture_gate.lock().await;
        if !self.generation_is_active(generation) {
            return Err(session_ended_error());
        }
        self.captures.fetch_add(1, Ordering::Relaxed);
        let now = Instant::now();
        let previous = self.latest_frame(now);
        let job = self.blocking_jobs.begin();
        let result = tokio::task::spawn_blocking(move || {
            let _job = job;
            let captured = capture::capture_image(display.as_deref())?;
            process_capture(captured, previous.as_ref(), policy, now)
        })
        .await
        .map_err(|error| AppError::internal(format!("screen capture task failed: {error}")))?;

        if !self.generation_is_active(generation) {
            return Err(session_ended_error());
        }
        match result {
            Ok(processed) => self.retain_processed_frame(processed, now),
            Err(error) => {
                self.capture_failures.fetch_add(1, Ordering::Relaxed);
                self.set_error(error.to_string());
                Err(error)
            }
        }
    }

    fn generation_is_active(&self, generation: u64) -> bool {
        self.running.load(Ordering::SeqCst) && self.generation.load(Ordering::SeqCst) == generation
    }

    /// Record that somebody explicitly asked for the screen to be looked at.
    ///
    /// High fidelity, always: an explicit screenshot is somebody pointing at
    /// something specific — a stack trace, a diagram, a line of code — and
    /// coarse detail is the one thing that would make it useless.
    pub fn request_manual_screen(&self) {
        *self
            .manual_request
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(ManualScreenRequest {
            at: Instant::now(),
            fidelity: ScreenFidelity::High,
        });
    }

    /// The fidelity an explicit screenshot is still asking for, if any.
    pub fn manual_screen_fidelity(&self) -> Option<ScreenFidelity> {
        let request = *self
            .manual_request
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        request
            .filter(|request| request.at.elapsed() <= MANUAL_SCREEN_VALIDITY)
            .map(|request| request.fidelity)
    }

    /// Forget any explicit screenshot request. Stopping a session, or revoking
    /// screen permission, must not leave one armed for the next one.
    pub fn clear_manual_screen(&self) {
        *self
            .manual_request
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
    }

    pub fn latest_metadata(&self) -> Option<ScreenFrameMetadata> {
        self.latest_frame(Instant::now())
            .map(|frame| frame.metadata(Instant::now()))
    }

    pub fn latest_metadata_on_selected_display(
        &self,
        selected_display: Option<&str>,
    ) -> Option<ScreenFrameMetadata> {
        let now = Instant::now();
        let frame = self.latest_frame(now)?;
        selected_display_matches(selected_display, &frame.screenshot.info.display)
            .then(|| frame.metadata(now))
    }

    pub fn context(
        &self,
        question_revision: u64,
        fidelity: ScreenFidelity,
    ) -> Option<ScreenContextView> {
        self.context_on_selected_display(question_revision, fidelity, None)
    }

    pub fn context_on_selected_display(
        &self,
        question_revision: u64,
        fidelity: ScreenFidelity,
        selected_display: Option<&str>,
    ) -> Option<ScreenContextView> {
        let now = Instant::now();
        let frame = self.latest_frame(now)?;
        if !selected_display_matches(selected_display, &frame.screenshot.info.display) {
            return None;
        }
        let key = AnalysisKey {
            question_revision,
            display: frame.screenshot.info.display.clone(),
            frame_hash: frame.hash.clone(),
            fidelity,
        };
        let analysis = self
            .revision
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .analyses
            .iter()
            .rev()
            .find(|cached| cached.key == key)
            .map(|cached| cached.analysis.clone())?;
        Some(ScreenContextView {
            key,
            frame: frame.metadata(now),
            analysis,
            authority: ScreenAuthorityToken {
                generation: self.generation.load(Ordering::SeqCst),
                frame_sequence: frame.sequence,
            },
        })
    }

    pub fn stats(&self) -> ScreenCacheStats {
        self.prune(Instant::now());
        // Keep every synchronous guard inside its own block. Rust may retain
        // struct-literal temporaries to the end of the expression, which would
        // deadlock when `latest_metadata` prunes through the write side of the
        // same lock.
        let retained_frames = {
            self.frames
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .len()
        };
        let cached_analyses = {
            self.revision
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .analyses
                .len()
        };
        let latest_frame = self.latest_metadata();
        let last_error = {
            self.last_error
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        };
        ScreenCacheStats {
            running: self.running.load(Ordering::SeqCst),
            captures: self.captures.load(Ordering::Relaxed),
            changed_frames: self.changed_frames.load(Ordering::Relaxed),
            unchanged_frames: self.unchanged_frames.load(Ordering::Relaxed),
            capture_failures: self.capture_failures.load(Ordering::Relaxed),
            analyses_started: self.analyses_started.load(Ordering::Relaxed),
            analyses_completed: self.analyses_completed.load(Ordering::Relaxed),
            analysis_failures: self.analysis_failures.load(Ordering::Relaxed),
            retained_frames,
            cached_analyses,
            latest_frame,
            last_error,
        }
    }

    fn retain_processed_frame(
        &self,
        processed: ProcessedCapture,
        now: Instant,
    ) -> Result<RetainedCapture> {
        if matches!(processed, ProcessedCapture::PreviewUnchanged) {
            self.unchanged_frames.fetch_add(1, Ordering::Relaxed);
            let previous = self.latest_frame(now).ok_or_else(|| {
                AppError::internal("screen frame expired while processing its preview")
            })?;
            // A preview-only comparison is a change gate, not evidence of a
            // new exact capture. Deliberately preserve captured_at and analysis
            // freshness here.
            return Ok(RetainedCapture {
                result: CaptureResult {
                    changed: false,
                    frame: previous.metadata(now),
                    context: None,
                },
                frame: previous,
            });
        }
        let ProcessedCapture::Exact {
            preview,
            screenshot,
            hash,
        } = processed
        else {
            unreachable!()
        };
        let display = screenshot.info.display.clone();
        let mut frames = self.frames.write().unwrap_or_else(PoisonError::into_inner);
        let display_changed = frames
            .back()
            .is_some_and(|previous| previous.screenshot.info.display != display);
        if display_changed {
            frames.clear();
            self.revision
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .analyses
                .clear();
        }

        // Forced/high refreshes may prepare an exact image even when no pixel
        // changed. Exact equality must be established before allocating a
        // sequence or publishing the frame signal: that signal is the
        // cancellation authority for an in-flight rolling analysis.
        let exact_changed = frames.back().is_none_or(|previous| {
            previous.hash != hash || previous.screenshot.info.display != display
        });
        let retained_frame = if exact_changed {
            let frame = CachedFrame {
                captured_at: now,
                hash,
                sequence: self.frame_sequence.fetch_add(1, Ordering::SeqCst) + 1,
                preview: Arc::new(preview),
                screenshot: Arc::new(screenshot),
            };
            frames.push_back(frame.clone());
            frame
        } else if let Some(previous) = frames.back_mut() {
            // A byte-identical exact capture proves that these same pixels are
            // fresh now. Refresh capture metadata, but preserve the exact key,
            // authoritative sequence, cached analysis, and in-flight upload.
            let replacement = CachedFrame {
                captured_at: now,
                hash,
                sequence: previous.sequence,
                preview: Arc::new(preview),
                screenshot: Arc::new(screenshot),
            };
            *previous = replacement.clone();
            replacement
        } else {
            unreachable!("exact equality requires a retained frame")
        };
        while frames.len() > MAX_CHANGED_FRAMES {
            frames.pop_front();
        }
        drop(frames);
        if exact_changed {
            self.frame_signal.send_replace(retained_frame.sequence);
        }
        self.prune_analyses();
        if exact_changed {
            self.changed_frames.fetch_add(1, Ordering::Relaxed);
        } else {
            self.unchanged_frames.fetch_add(1, Ordering::Relaxed);
        }
        *self
            .last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        Ok(RetainedCapture {
            result: CaptureResult {
                changed: exact_changed,
                frame: retained_frame.metadata(now),
                context: None,
            },
            frame: retained_frame,
        })
    }

    #[cfg(test)]
    fn retain_processed(&self, processed: ProcessedCapture, now: Instant) -> Result<CaptureResult> {
        self.retain_processed_frame(processed, now)
            .map(|capture| capture.result)
    }

    #[cfg(test)]
    fn retain_capture(&self, captured: CapturedScreen, now: Instant) -> Result<CaptureResult> {
        let previous = self.latest_frame(now);
        let processed =
            process_capture(captured, previous.as_ref(), CapturePolicy::rolling(), now)?;
        self.retain_processed_frame(processed, now)
            .map(|capture| capture.result)
    }

    fn latest_frame(&self, now: Instant) -> Option<CachedFrame> {
        self.prune(now);
        self.frames
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .back()
            .cloned()
    }

    fn has_analysis(&self, key: &AnalysisKey) -> bool {
        self.revision
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .analyses
            .iter()
            .any(|cached| cached.key == *key)
    }

    /// Whether rolling work for this question has been made terminal.
    ///
    /// An explicit screenshot is exempt, and that exemption is the whole point.
    /// The gate exists to stop *automatic* provider work continuing for a
    /// question that has already been answered — and the ordinary moment to
    /// ask for a screenshot is exactly then: the answer has arrived, nobody
    /// has asked the next question yet, and the person reaches for the button.
    /// Every such request was being refused, which is why no screenshot has
    /// ever been analysed.
    fn rolling_work_is_terminal(&self, question_revision: u64) -> bool {
        question_revision <= self.terminal_question_revision.load(Ordering::SeqCst)
            && self.manual_screen_fidelity().is_none()
    }

    fn begin_revision(&self, question_revision: u64) -> RevisionTransition {
        if self.rolling_work_is_terminal(question_revision) {
            return RevisionTransition::Stale;
        }
        let mut revision = self.revision.lock().unwrap_or_else(PoisonError::into_inner);
        if question_revision < revision.current_revision {
            return RevisionTransition::Stale;
        }
        if question_revision == revision.current_revision {
            return RevisionTransition::Current;
        }
        revision.current_revision = question_revision;
        revision.analyses.clear();
        revision.automatic_uploads.clear();
        RevisionTransition::Advanced
    }

    /// Reserve the sole automatic upload for a question/fidelity pair.
    fn reserve_automatic_upload(&self, key: &AnalysisKey) -> bool {
        let frames = self.frames.read().unwrap_or_else(PoisonError::into_inner);
        if !frame_key_is_current(frames.back(), key) {
            return false;
        }
        let mut revision = self.revision.lock().unwrap_or_else(PoisonError::into_inner);
        if key.question_revision <= self.terminal_question_revision.load(Ordering::SeqCst)
            || revision.current_revision != key.question_revision
        {
            return false;
        }
        let budget_key = (key.question_revision, key.fidelity);
        if revision.automatic_uploads.contains_key(&budget_key) {
            return false;
        }
        revision
            .automatic_uploads
            .insert(budget_key, UploadBudget::Reserved);
        true
    }

    fn consume_automatic_upload(&self, key: &AnalysisKey) -> bool {
        let mut revision = self.revision.lock().unwrap_or_else(PoisonError::into_inner);
        let budget_key = (key.question_revision, key.fidelity);
        if key.question_revision <= self.terminal_question_revision.load(Ordering::SeqCst)
            || revision.current_revision != key.question_revision
            || revision.automatic_uploads.get(&budget_key) != Some(&UploadBudget::Reserved)
        {
            return false;
        }
        revision
            .automatic_uploads
            .insert(budget_key, UploadBudget::Consumed);
        true
    }

    fn rollback_automatic_upload(&self, key: &AnalysisKey) {
        let mut revision = self.revision.lock().unwrap_or_else(PoisonError::into_inner);
        let budget_key = (key.question_revision, key.fidelity);
        if revision.automatic_uploads.get(&budget_key) == Some(&UploadBudget::Reserved) {
            revision.automatic_uploads.remove(&budget_key);
        }
    }

    fn store_analysis(
        &self,
        key: AnalysisKey,
        analysis: ScreenAnalysis,
        require_latest: bool,
    ) -> bool {
        self.prune(Instant::now());
        let frames = self.frames.read().unwrap_or_else(PoisonError::into_inner);
        let frame_present = if require_latest {
            frame_key_is_current(frames.back(), &key)
        } else {
            frames.iter().any(|frame| {
                frame.hash == key.frame_hash && frame.screenshot.info.display == key.display
            })
        };
        if !frame_present {
            return false;
        }
        let mut revision = self.revision.lock().unwrap_or_else(PoisonError::into_inner);
        // Same exemption as `begin_revision`: an analysis the person explicitly
        // asked for is worth keeping even though the question it names has
        // already been answered. Running it and then refusing to store it
        // would be the most expensive way possible to do nothing.
        if self.rolling_work_is_terminal(key.question_revision)
            || revision.current_revision != key.question_revision
        {
            return false;
        }
        revision.analyses.retain(|cached| cached.key != key);
        revision
            .analyses
            .push_back(CachedAnalysis { key, analysis });
        while revision.analyses.len() > MAX_CACHED_ANALYSES {
            revision.analyses.pop_front();
        }
        drop(revision);
        drop(frames);
        self.analyses_completed.fetch_add(1, Ordering::Relaxed);
        true
    }

    fn record_analysis_failure(&self, message: String) {
        self.analysis_failures.fetch_add(1, Ordering::Relaxed);
        self.set_error(message);
    }

    fn set_error(&self, message: String) {
        *self
            .last_error
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(message);
    }

    fn prune(&self, now: Instant) {
        // A screenshot somebody asked for outlives the three-second window,
        // because that window is about how current the *rolling* view is and
        // this frame was never trying to be current. Preparing and analysing it
        // takes longer than three seconds on its own, so pruning on that rule
        // deleted the frame out from under its own analysis.
        //
        // The retention this skips is a memory bound, not a privacy one: stop,
        // privacy revocation and display changes all clear frames outright, and
        // they still do.
        if self.manual_screen_fidelity().is_some() {
            self.prune_analyses();
            return;
        }
        {
            let mut frames = self.frames.write().unwrap_or_else(PoisonError::into_inner);
            prune_frames(&mut frames, now);
        }
        self.prune_analyses();
    }

    fn prune_analyses(&self) {
        let frames = self.frames.read().unwrap_or_else(PoisonError::into_inner);
        self.revision
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .analyses
            .retain(|cached| {
                frames.iter().any(|frame| {
                    frame.hash == cached.key.frame_hash
                        && frame.screenshot.info.display == cached.key.display
                })
            });
    }

    fn clear_session(&self) {
        self.frames
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        *self.revision.lock().unwrap_or_else(PoisonError::into_inner) = RevisionState::default();
    }

    fn context_for_frame(
        &self,
        key: &AnalysisKey,
        frame: &CachedFrame,
    ) -> Option<ScreenContextView> {
        if frame.hash != key.frame_hash || frame.screenshot.info.display != key.display {
            return None;
        }
        let now = Instant::now();
        self.prune(now);
        let retained = self
            .frames
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .rev()
            .find(|retained| {
                retained.hash == key.frame_hash && retained.screenshot.info.display == key.display
            })
            .cloned()?;
        let analysis = self
            .revision
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .analyses
            .iter()
            .rev()
            .find(|cached| cached.key == *key)
            .map(|cached| cached.analysis.clone())?;
        Some(ScreenContextView {
            key: key.clone(),
            frame: retained.metadata(now),
            analysis,
            authority: ScreenAuthorityToken {
                generation: self.generation.load(Ordering::SeqCst),
                frame_sequence: retained.sequence,
            },
        })
    }

    /// Final synchronous validation for a derived screen reading. Call after
    /// every await and immediately before returning it or assembling a provider
    /// request. Generation invalidation is the privacy-disable barrier.
    pub(crate) fn context_authority_is_current(&self, context: &ScreenContextView) -> bool {
        self.context_authority_is_current_at(context, Instant::now())
    }

    fn context_authority_is_current_at(&self, context: &ScreenContextView, now: Instant) -> bool {
        if !self.generation_is_active(context.authority.generation) {
            return false;
        }
        // The three-second window asks "is this still what the screen looks
        // like", which is the right question for rolling capture and the wrong
        // one for a screenshot somebody asked for: that names a moment, and
        // capture plus vision analysis takes longer than the window on its own.
        // So the frame was always too old by the time the answer dispatched,
        // and the person got "screen context authority changed before answer
        // dispatch" instead of an answer.
        //
        // Retention already makes this exception — an armed request stops
        // frames being pruned — and this check simply had not been told. The
        // identity conditions below are untouched: same frame, same sequence,
        // same display.
        let explicitly_requested = self.manual_screen_fidelity().is_some();
        let frames = self.frames.read().unwrap_or_else(PoisonError::into_inner);
        frames.iter().any(|frame| {
            frame.sequence == context.authority.frame_sequence
                && frame.hash == context.key.frame_hash
                && frame.screenshot.info.display == context.key.display
                && (explicitly_requested
                    || now.saturating_duration_since(frame.captured_at) <= FRAME_FRESHNESS)
        }) && self
            .revision
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .analyses
            .iter()
            .any(|cached| cached.key == context.key)
    }

    fn exact_key_is_current(&self, key: &AnalysisKey) -> bool {
        self.exact_key_is_current_at(key, Instant::now())
    }

    fn exact_key_is_current_at(&self, key: &AnalysisKey, now: Instant) -> bool {
        let frames = self.frames.read().unwrap_or_else(PoisonError::into_inner);
        frames.back().is_some_and(|frame| {
            frame_key_is_current(Some(frame), key)
                && now.saturating_duration_since(frame.captured_at) <= FRAME_FRESHNESS
        }) && self
            .revision
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .current_revision
            == key.question_revision
    }

    /// Whether the frame this key names is still held, newest or not.
    ///
    /// The weaker sibling of [`Self::exact_key_is_current`], for work that
    /// named a specific moment rather than asking for the current one.
    fn exact_key_is_retained(&self, key: &AnalysisKey) -> bool {
        self.frames
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|frame| {
                frame.hash == key.frame_hash && frame.screenshot.info.display == key.display
            })
            && self
                .revision
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .current_revision
                == key.question_revision
    }

    fn exact_frame_is_retained(&self, frame: &CachedFrame, selected_display: Option<&str>) -> bool {
        let now = Instant::now();
        self.prune(now);
        selected_display_matches(selected_display, &frame.screenshot.info.display)
            && self
                .frames
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .any(|retained| {
                    retained.hash == frame.hash
                        && retained.screenshot.info.display == frame.screenshot.info.display
                })
    }

    async fn cancel_analyses_except(&self, keep: Option<&AnalysisKey>) {
        let removed = {
            let mut coordinator = self.analyses.lock().await;
            let keys = coordinator
                .entries
                .keys()
                .filter(|key| keep != Some(*key))
                .cloned()
                .collect::<Vec<_>>();
            keys.into_iter()
                .filter_map(|key| coordinator.entries.remove(&key).map(|entry| (key, entry)))
                .collect::<Vec<_>>()
        };
        for (key, entry) in removed {
            entry
                .completion
                .send_replace(Some(AnalysisCompletion::Cancelled));
            let _ = entry.cancel.send(true);
            self.rollback_automatic_upload(&key);
            entry.task.abort_and_wait().await;
        }
    }

    async fn cancel_analyses_outside_request(
        &self,
        question_revision: u64,
        fidelity: ScreenFidelity,
    ) {
        let removed = {
            let mut coordinator = self.analyses.lock().await;
            let keys = coordinator
                .entries
                .keys()
                .filter(|key| {
                    key.question_revision != question_revision || key.fidelity != fidelity
                })
                .cloned()
                .collect::<Vec<_>>();
            keys.into_iter()
                .filter_map(|key| coordinator.entries.remove(&key).map(|entry| (key, entry)))
                .collect::<Vec<_>>()
        };
        for (key, entry) in removed {
            entry
                .completion
                .send_replace(Some(AnalysisCompletion::Cancelled));
            let _ = entry.cancel.send(true);
            self.rollback_automatic_upload(&key);
            entry.task.abort_and_wait().await;
        }
    }

    async fn cancel_all_analyses(&self) {
        self.cancel_analyses_except(None).await;
    }
}

impl Preview {
    fn from_image(image: &image::DynamicImage) -> Self {
        let grayscale = image
            .resize_exact(
                PREVIEW_WIDTH,
                PREVIEW_HEIGHT,
                image::imageops::FilterType::Triangle,
            )
            .to_luma8();
        Self {
            width: grayscale.width(),
            height: grayscale.height(),
            pixels: grayscale.into_raw(),
        }
    }
}

fn materially_changed(previous: &Preview, next: &Preview) -> bool {
    if previous.width != next.width
        || previous.height != next.height
        || previous.pixels.len() != next.pixels.len()
    {
        return true;
    }
    if previous.pixels.is_empty() {
        return false;
    }
    let differences = previous
        .pixels
        .iter()
        .zip(&next.pixels)
        .map(|(left, right)| left.abs_diff(*right));
    let (total_difference, locally_changed) = differences.fold((0_u64, 0_usize), |acc, diff| {
        (acc.0 + u64::from(diff), acc.1 + usize::from(diff >= 16))
    });
    let average = total_difference as f64 / previous.pixels.len() as f64;
    let changed_ratio = locally_changed as f64 / previous.pixels.len() as f64;
    average >= MATERIAL_CHANGE_THRESHOLD || changed_ratio >= 0.005
}

fn exact_frame_hash(screenshot: &Screenshot) -> String {
    let mut hash = blake3::Hasher::new();
    hash.update(screenshot.info.display.as_bytes());
    hash.update(&screenshot.info.source_width.to_le_bytes());
    hash.update(&screenshot.info.source_height.to_le_bytes());
    hash.update(&screenshot.info.width.to_le_bytes());
    hash.update(&screenshot.info.height.to_le_bytes());
    hash.update(&screenshot.jpeg);
    hash.finalize().to_hex().to_string()
}

fn frame_key_is_current(frame: Option<&CachedFrame>, key: &AnalysisKey) -> bool {
    frame.is_some_and(|frame| {
        frame.hash == key.frame_hash && frame.screenshot.info.display == key.display
    })
}

fn selected_display_matches(selected: Option<&str>, actual: &str) -> bool {
    selected.is_none_or(|selected| selected == actual)
}

/// CPU-heavy preview generation, resize/JPEG preparation, and exact hashing.
/// This helper is synchronous by design and is only called from
/// `spawn_blocking`; it never acquires a cache lock.
fn process_capture(
    captured: CapturedScreen,
    previous: Option<&CachedFrame>,
    policy: CapturePolicy,
    now: Instant,
) -> Result<ProcessedCapture> {
    let preview = Preview::from_image(&captured.image);
    // Fidelity is deliberately absent from this decision. It selects the image
    // *detail* the provider is asked for; it does not change a single byte of
    // what `prepare` produces, which is always the same resize and encode.
    // Forcing a re-encode for a high-fidelity reading therefore bought nothing
    // and cost the most expensive operation in the loop on every single tick.
    let must_prepare_exact = policy.force_exact
        || previous.is_none_or(|frame| {
            now.saturating_duration_since(frame.captured_at) > FRAME_FRESHNESS
                || frame.screenshot.info.display != captured.display
                || frame.screenshot.info.source_width != captured.source_width
                || frame.screenshot.info.source_height != captured.source_height
                || materially_changed(&frame.preview, &preview)
        });
    if !must_prepare_exact {
        return Ok(ProcessedCapture::PreviewUnchanged);
    }

    let screenshot = capture::prepare(captured)?;
    let hash = exact_frame_hash(&screenshot);
    Ok(ProcessedCapture::Exact {
        preview,
        screenshot,
        hash,
    })
}

fn prune_frames(frames: &mut VecDeque<CachedFrame>, now: Instant) {
    frames.retain(|frame| now.saturating_duration_since(frame.captured_at) <= FRAME_FRESHNESS);
}

/// The three authorities that have to agree before a pixel is read.
///
/// The feature switch and the privacy setting are this machine's answer; the
/// third is this session's. They are separate arguments rather than one
/// combined flag because they fail for different reasons and a caller reading
/// this needs to see that `allow_screen_capture` is still authoritative — the
/// session can only ever subtract from it, never restore it.
fn worker_allowed(config: &crate::config::AppConfig, compliance_permits: bool) -> bool {
    config.features.vision && config.privacy.allow_screen_capture && compliance_permits
}

fn session_worker_allowed(
    config: &crate::config::AppConfig,
    conversation_running: bool,
    compliance_permits: bool,
) -> bool {
    conversation_running && worker_allowed(config, compliance_permits)
}

const fn worker_slot_should_restart(has_handle: bool, is_finished: bool) -> bool {
    has_handle && is_finished
}

struct RunningFlagGuard<'a>(&'a AtomicBool);

impl Drop for RunningFlagGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

async fn worker(app: AppHandle, mut cancel: watch::Receiver<bool>, generation: u64) {
    let state = app.state::<AppState>();
    // This runs during normal return and unwinding, so a panicked worker never
    // remains advertised as healthy. `start` also reaps finished handles.
    let _running = RunningFlagGuard(&state.screen_context.running);
    let mut readings = state.conversation.subscribe();
    let mut ticker = tokio::time::interval(CAPTURE_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            changed = cancel.changed() => {
                if changed.is_err() || *cancel.borrow() {
                    break;
                }
            }
            reading = readings.recv() => {
                match reading {
                    Ok(reading) => schedule_analysis(&app, &reading, generation).await,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        if let Some(reading) = state.conversation.latest() {
                            schedule_analysis(&app, &reading, generation).await;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
            _ = ticker.tick() => {
                let config = state.config().await;
                if !worker_allowed(&config, state.screen_context.compliance_permits())
                    || !state.conversation.is_running().await
                {
                    state.screen_context.cancel_all_analyses().await;
                    if !worker_allowed(&config, state.screen_context.compliance_permits()) {
                        break;
                    }
                }
                // Nothing is captured here any more. A screen grab, a resize
                // and a JPEG encode cost hundreds of milliseconds in release
                // and several seconds in a debug build, and spending that on a
                // cadence — for a screen nobody had asked anybody to look at —
                // was the largest cost in the loop and the least often wanted.
                //
                // The button and the hotkey take exactly one capture through
                // the explicit refresh, and it stays readable for as long as
                // the request lasts. This tick now only notices that the
                // session or its permissions have gone away, which the guard
                // above does.
            }
        }
    }

    state.screen_context.cancel_all_analyses().await;
}

fn current_screen_reading_for_key(state: &AppState, key: &AnalysisKey) -> Option<VersionedState> {
    let current = state.conversation.latest()?;
    // Run ownership is what stops a *transcript-driven* analysis outliving the
    // question that asked for it. An explicit screenshot has no question to
    // outlive — the usual order is to press the key and then ask — so requiring
    // a run here meant a manual capture was taken, retained, and then never
    // looked at. Privacy, session, display, and revision gates are unchanged.
    let manually_requested = state.screen_context.manual_screen_fidelity().is_some();
    if (!manually_requested && !state.runs.owns_question_revision(key.question_revision))
        || state
            .screen_context
            .begin_revision(current.question_revision)
            == RevisionTransition::Stale
        || current.question_revision != key.question_revision
        || effective_screen_fidelity(state, &current) != Some(key.fidelity)
    {
        return None;
    }
    Some(current)
}

/// The detail this reading's screen analysis should use, or `None` when no
/// screen context is wanted at all.
///
/// An explicit screenshot outranks the transcript. Understanding decides
/// whether a *spoken* question is about the screen, and it is right to; but
/// somebody pressing the hotkey is pointing at something the conversation may
/// never mention, and no amount of reading the transcript will discover that.
fn effective_screen_fidelity(
    state: &AppState,
    _reading: &VersionedState,
) -> Option<ScreenFidelity> {
    // Explicit requests only. Understanding still reports `needs_screen`, and
    // it is still right about it — but acting on it automatically meant a
    // capture, a resize, a JPEG encode and a multimodal upload on the critical
    // path of a question somebody was waiting on, for a screen they had not
    // asked anybody to look at. It was the largest cost in the loop and the
    // least often wanted.
    //
    // The button and the hotkey are the way in. When somebody wants the screen
    // read they say so, and then it is read at full fidelity.
    state.screen_context.manual_screen_fidelity()
}

/// Final provider-boundary validation. Call this only after any upload
/// reservation and immediately before invoking the client. It deliberately
/// re-reads all mutable authorities after awaits: session generation,
/// conversation lifecycle/revision/intent, and privacy/feature config.
async fn provider_send_context(
    state: &AppState,
    key: &AnalysisKey,
    generation: u64,
) -> Option<(crate::config::AppConfig, VersionedState)> {
    if !state.screen_context.generation_is_active(generation)
        || !state.conversation.is_running().await
    {
        return None;
    }
    // Config is the last await. The remaining checks are synchronous and sit
    // directly adjacent to construction of the provider future.
    let config = state.config().await;
    // `exact_key_is_current` asks whether this is still the newest frame and
    // still under three seconds old. That is the right question for rolling
    // work, which is trying to read the screen as it is now. It is the wrong
    // question for a screenshot somebody asked for: that names a moment, and
    // preparing it costs seconds on its own — five or six in a debug build —
    // so the frame is reliably older than the freshness window by the time it
    // is validated, and every explicit request failed here.
    //
    // The gates that matter are all still applied below: same session, same
    // generation, screen capture still permitted, same display, same question.
    let frame_still_valid = if state.screen_context.manual_screen_fidelity().is_some() {
        state.screen_context.exact_key_is_retained(key)
    } else {
        state.screen_context.exact_key_is_current(key)
    };
    if !worker_allowed(&config, state.screen_context.compliance_permits())
        || !selected_display_matches(config.overlay.ticker.display.as_deref(), &key.display)
        || !state.screen_context.generation_is_active(generation)
        || !frame_still_valid
    {
        return None;
    }
    let reading = current_screen_reading_for_key(state, key)?;
    Some((config, reading))
}

fn session_ended_error() -> AppError {
    AppError::validation("the screen session ended before the operation completed")
}

/// Revalidate derived screen text at its final consumer boundary. The final
/// cache-token check occurs after all async configuration/lifecycle reads.
pub(crate) async fn validate_context_authority(
    state: &AppState,
    context: &ScreenContextView,
) -> bool {
    // Every one of these returns reaches the person as the same sentence, so
    // every one of them says which it was. The first version of this
    // instrumentation covered only the conjunction below and left these two
    // silent, which is how a refusal kept appearing with nothing logged.
    let token_current_early = state.screen_context.context_authority_is_current(context);
    let conversation_running = state.conversation.is_running().await;
    if !token_current_early || !conversation_running {
        tracing::warn!(
            target: "vision",
            token_current = token_current_early,
            conversation_running,
            "screen context refused before the authority conjunction"
        );
        return false;
    }
    let config = state.config().await;
    let Some(reading) = state.conversation.latest() else {
        tracing::warn!(
            target: "vision",
            "screen context refused: there is no current understanding reading"
        );
        return false;
    };
    // Two ways a screen may legitimately be attached to an answer, and both
    // have to be honoured here.
    //
    // The model asking for it is one. The person asking for it is the other,
    // and it used to fail: an explicit screenshot was captured, analysed, and
    // then refused at dispatch because `needs_screen` was false — the model
    // had judged a spoken question not to be about the screen, which is
    // precisely the judgement somebody presses the button to overrule. That
    // refusal reached the overlay as "invalid configuration: screen context
    // authority changed before answer dispatch".
    //
    // Everything protective stays: the display must still be the selected one,
    // the revision must still match, permission must still be granted, and the
    // authority token must still be current. Only the question of *who*
    // decided the screen was wanted is widened.
    let wanted_by_the_model =
        reading.state.needs_screen && reading.state.screen_fidelity == context.key.fidelity;
    let manual = state.screen_context.manual_screen_fidelity();
    let wanted_by_the_person = manual == Some(context.key.fidelity);

    let allowed = worker_allowed(&config, state.screen_context.compliance_permits());
    let display_matches = selected_display_matches(
        config.overlay.ticker.display.as_deref(),
        &context.key.display,
    );
    let revision_matches = reading.question_revision == context.key.question_revision;
    let token_current = state.screen_context.context_authority_is_current(context);

    let valid = allowed
        && display_matches
        && revision_matches
        && (wanted_by_the_model || wanted_by_the_person)
        && token_current;

    if !valid {
        // A refusal here reaches the person as "invalid configuration" with no
        // answer and nothing to act on. Five conditions can cause it and the
        // message named none of them, so each one is reported.
        tracing::warn!(
            target: "vision",
            allowed,
            display_matches,
            revision_matches,
            wanted_by_the_model,
            wanted_by_the_person,
            token_current,
            needs_screen = reading.state.needs_screen,
            reading_revision = reading.question_revision,
            context_revision = context.key.question_revision,
            manual = ?manual,
            context_fidelity = ?context.key.fidelity,
            "screen context refused for this answer"
        );
    }
    valid
}

async fn schedule_analysis(app: &AppHandle, reading: &VersionedState, generation: u64) {
    let state = app.state::<AppState>();
    if !state.screen_context.generation_is_active(generation) {
        return;
    }
    let transition = state
        .screen_context
        .begin_revision(reading.question_revision);
    if transition == RevisionTransition::Stale {
        return;
    }
    let Some(fidelity) = effective_screen_fidelity(&state, reading) else {
        state.screen_context.cancel_all_analyses().await;
        return;
    };
    state
        .screen_context
        .cancel_analyses_outside_request(reading.question_revision, fidelity)
        .await;

    let Some(frame) = state.screen_context.latest_frame(Instant::now()) else {
        return;
    };
    schedule_analysis_for_frame(app, reading, frame, generation, true).await;
}

async fn schedule_analysis_for_frame(
    app: &AppHandle,
    reading: &VersionedState,
    frame: CachedFrame,
    generation: u64,
    automatic: bool,
) -> Option<AnalysisWaiter> {
    let state = app.state::<AppState>();
    // Looking at a screen locally and sending it to somebody else's model are
    // two permissions, and this is the second one. Everything above this line
    // has established that the pixels may be read; a screen analysis is the
    // moment they leave the machine, so it asks separately.
    //
    // Checked here rather than at the provider client because a refusal should
    // mean no analysis is ever scheduled — a request that is built and then
    // dropped has already assembled the payload.
    if !crate::compliance::ComplianceGate::permits(
        app,
        crate::compliance::Capability::ExternalProviderProcessing,
    )
    .await
    {
        return None;
    }
    let key = AnalysisKey {
        question_revision: reading.question_revision,
        display: frame.screenshot.info.display.clone(),
        frame_hash: frame.hash.clone(),
        fidelity: effective_screen_fidelity(&state, reading)?,
    };
    // A capture can outlive the reading selected before it started. Do not let
    // that stale reading cancel or consume the budget of a newer question.
    current_screen_reading_for_key(&state, &key)?;
    if !state.screen_context.generation_is_active(generation)
        || state.screen_context.has_analysis(&key)
    {
        return None;
    }

    let mut coordinator = state.screen_context.analyses.lock().await;
    // Close the stop-vs-insert race: stop flips generation before taking this
    // same coordinator lock, so no stale task can appear after its drain.
    if !state.screen_context.generation_is_active(generation)
        || current_screen_reading_for_key(&state, &key).is_none()
    {
        return None;
    }
    if let Some(existing) = coordinator.entries.get(&key) {
        if existing.generation == generation {
            return Some(AnalysisWaiter {
                completion: existing.completion.subscribe(),
                // Joining existing work never grants authority to cancel it.
                cancel_on_drop: None,
            });
        }
    }
    if automatic && !state.screen_context.reserve_automatic_upload(&key) {
        return None;
    }

    let id = state
        .screen_context
        .analysis_sequence
        .fetch_add(1, Ordering::SeqCst)
        + 1;
    let (completion, receiver) = watch::channel(None);
    let (cancel, cancel_rx) = watch::channel(false);
    let cancel_on_drop = (!automatic).then(|| cancel.clone());
    let task_completion = completion.clone();
    let sent_key = key.clone();
    let screenshot = Arc::clone(&frame.screenshot);
    let frame_sequence = frame.sequence;
    let invoked = Arc::new(AtomicBool::new(false));
    let task_invoked = Arc::clone(&invoked);
    let handle = app.clone();
    let task_key = key.clone();
    let (start, started) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let _ = started.await;
        let terminal = match AssertUnwindSafe(run_analysis(
            &handle,
            sent_key.clone(),
            frame,
            screenshot,
            generation,
            frame_sequence,
            automatic,
            cancel_rx,
            task_invoked,
        ))
        .catch_unwind()
        .await
        {
            Ok(terminal) => terminal,
            Err(_) => AnalysisCompletion::Failed("screen analysis task panicked".to_owned()),
        };
        if automatic && !invoked.load(Ordering::SeqCst) {
            handle
                .state::<AppState>()
                .screen_context
                .rollback_automatic_upload(&sent_key);
        }
        task_completion.send_replace(Some(terminal));
        let state = handle.state::<AppState>();
        let mut coordinator = state.screen_context.analyses.lock().await;
        if coordinator.entries.get(&sent_key).map(|entry| entry.id) == Some(id) {
            if let Some(mut finished) = coordinator.entries.remove(&sent_key) {
                // This is the current outer task; dropping its JoinHandle must
                // not abort terminal cleanup.
                finished.task.disarm();
            }
        }
    });
    coordinator.entries.insert(
        task_key,
        CoordinatedAnalysis {
            id,
            generation,
            completion,
            cancel,
            task: AbortOnDropTask::new(task),
        },
    );
    drop(coordinator);
    let _ = start.send(());
    Some(AnalysisWaiter {
        completion: receiver,
        cancel_on_drop,
    })
}

// The analysis carries its exact key, the frame it reads, and the generation
// and session authority that decide whether its result may still be stored.
#[allow(clippy::too_many_arguments)]
async fn run_analysis(
    app: &AppHandle,
    key: AnalysisKey,
    frame: CachedFrame,
    screenshot: Arc<Screenshot>,
    generation: u64,
    frame_sequence: u64,
    automatic: bool,
    mut cancel: watch::Receiver<bool>,
    invoked: Arc<AtomicBool>,
) -> AnalysisCompletion {
    let state = app.state::<AppState>();
    let mut frame_changes = automatic.then(|| state.screen_context.frame_signal.subscribe());
    let Some((config, current)) = provider_send_context(&state, &key, generation).await else {
        return AnalysisCompletion::Cancelled;
    };
    // This is the last synchronous validation before construction/polling of
    // the network future. Rolling work is latest-frame bound; explicit work is
    // bound to its private frame and only to session/revision/privacy authority.
    if !state.screen_context.generation_is_active(generation)
        || (automatic
            && (!state.screen_context.exact_key_is_current(&key)
                || state.screen_context.frame_sequence.load(Ordering::SeqCst) != frame_sequence
                || frame_changes
                    .as_ref()
                    .is_some_and(|changes| *changes.borrow() != frame_sequence)))
    {
        return AnalysisCompletion::Cancelled;
    }
    if automatic && !state.screen_context.consume_automatic_upload(&key) {
        return AnalysisCompletion::Cancelled;
    }
    invoked.store(true, Ordering::SeqCst);
    state
        .screen_context
        .analyses_started
        .fetch_add(1, Ordering::Relaxed);
    // The authority this image is leaving under. Evaluated rather than
    // required: the decision to send was made when the analysis was scheduled,
    // and what this needs is the record of it, not a second refusal point that
    // could abandon work already in flight.
    let admission = crate::compliance::ComplianceGate::evaluate(
        app,
        crate::compliance::Capability::ExternalProviderProcessing,
    )
    .await;
    let session_id = state
        .compliance_session()
        .await
        .map(|authorization| authorization.session_id);
    let provider = crate::vision::analysis::analyse_with_fidelity(
        &state.llm,
        &config,
        &state.secrets,
        &screenshot,
        current.state.active_question.as_deref(),
        key.fidelity,
        Some(admission.provenance(session_id)),
    );
    let result = if automatic {
        let frames = frame_changes
            .as_mut()
            .expect("automatic work has frame authority");
        tokio::select! {
            biased;
            _ = cancel.changed() => return AnalysisCompletion::Cancelled,
            changed = frames.changed() => {
                if changed.is_ok() && *frames.borrow() != frame_sequence {
                    return AnalysisCompletion::Cancelled;
                }
                return AnalysisCompletion::Cancelled;
            }
            result = provider => result,
        }
    } else {
        tokio::select! {
            biased;
            _ = cancel.changed() => return AnalysisCompletion::Cancelled,
            result = provider => result,
        }
    };

    match result {
        Ok(outcome)
            if state.screen_context.generation_is_active(generation)
                && current_screen_reading_for_key(&state, &key).is_some()
                && (!automatic || state.screen_context.exact_key_is_current(&key)) =>
        {
            let analysis = outcome.value;
            if !state
                .screen_context
                .store_analysis(key.clone(), analysis, automatic)
            {
                return AnalysisCompletion::Cancelled;
            }
            if !state.screen_context.generation_is_active(generation) {
                return AnalysisCompletion::Cancelled;
            }
            state
                .screen_context
                .context_for_frame(&key, &frame)
                .map_or(AnalysisCompletion::Cancelled, AnalysisCompletion::Ready)
        }
        // A real failure is worth reporting only while this generation is still
        // the current one. Past that nobody is waiting for the answer it would
        // have produced.
        Err(error) if state.screen_context.generation_is_active(generation) => {
            let message = error.to_string();
            tracing::warn!(target: "vision", %error, "screen analysis failed");
            state
                .screen_context
                .record_analysis_failure(message.clone());
            AnalysisCompletion::Failed(message)
        }
        // A reading that arrived too late and one that was abandoned leave the
        // same thing behind: no analysis for this frame.
        Ok(_) | Err(_) => AnalysisCompletion::Cancelled,
    }
}

/// Explicitly capture the selected display and, when the current understanding
/// asks for screen context, await a matching validated analysis. The caller's
/// tool timeout bounds both operations.
pub async fn refresh_selected_screen(app: &AppHandle) -> Result<CaptureResult> {
    let state = app.state::<AppState>();
    // Stop and privacy-disable both wait for this guard after invalidating the
    // generation. Thus neither can return while a manual capture/provider
    // operation can still retain or store session data.
    let _manual_refresh = state.screen_context.manual_refresh_gate.lock().await;
    let generation = state.screen_context.generation.load(Ordering::SeqCst);
    if !state.screen_context.generation_is_active(generation)
        || !state.conversation.is_running().await
    {
        return Err(session_ended_error());
    }
    let config = state.config().await;
    if !worker_allowed(&config, state.screen_context.compliance_permits()) {
        return Err(AppError::validation(
            "screen capture or screen understanding is disabled",
        ));
    }

    let retained = state
        .screen_context
        .capture_now(
            config.overlay.ticker.display.clone(),
            CapturePolicy::explicit(),
            generation,
        )
        .await?;

    // The capture is intentionally allowed to take time. Never reuse the
    // pre-capture understanding for provider work: take a fresh snapshot and
    // advance the cache revision monotonically.
    let Some(reading) = state
        .conversation
        .latest()
        .filter(|reading| effective_screen_fidelity(&state, reading).is_some())
    else {
        // Even when no upload is needed, never report a completed refresh
        // after stop/privacy disable has invalidated its session.
        let current_config = state.config().await;
        if !state.screen_context.generation_is_active(generation)
            || !state.conversation.is_running().await
            || !worker_allowed(&current_config, state.screen_context.compliance_permits())
            || !state.screen_context.exact_frame_is_retained(
                &retained.frame,
                current_config.overlay.ticker.display.as_deref(),
            )
            || !state.screen_context.generation_is_active(generation)
        {
            return Err(session_ended_error());
        }
        return Ok(retained.result);
    };
    if state
        .screen_context
        .begin_revision(reading.question_revision)
        == RevisionTransition::Stale
    {
        return Err(AppError::validation(
            "the screen request is older than the current question",
        ));
    }
    // Carry the exact private capture through the whole operation. Never
    // re-read `latest_frame`: a rolling capture may have published another
    // image while this explicit refresh was awaiting the provider.
    let frame = retained.frame;
    // The effective fidelity, not the reading's. An explicit screenshot runs at
    // high detail while the transcript may be asking for none at all, and
    // `schedule_analysis_for_frame` keys its analysis the same way. Building
    // this key from the reading instead made the two disagree, so the analysis
    // that came back was never recognised as the one being waited for — which
    // surfaced as "the screen or question changed before analysis completed"
    // and meant no explicit screenshot was ever read.
    let key = AnalysisKey {
        question_revision: reading.question_revision,
        display: frame.screenshot.info.display.clone(),
        frame_hash: frame.hash.clone(),
        fidelity: effective_screen_fidelity(&state, &reading)
            .ok_or_else(|| AppError::validation("screen context is no longer requested"))?,
    };
    let mut capture = retained.result;
    if state
        .screen_context
        .context_for_frame(&key, &frame)
        .is_some()
    {
        let Some(context) = validated_explicit_context(&state, &key, &frame, generation).await
        else {
            return Err(AppError::validation(
                "the session, privacy setting, screen request, or question changed before the refresh completed",
            ));
        };
        capture.context = Some(context);
        return Ok(capture);
    }
    let mut waiter = schedule_analysis_for_frame(app, &reading, frame.clone(), generation, false)
        .await
        .ok_or_else(|| {
            AppError::validation("the screen or question changed before screen analysis started")
        })?;
    loop {
        let done = { waiter.completion.borrow().clone() };
        if let Some(done) = done {
            match done {
                AnalysisCompletion::Ready(context) if context.key == key => {
                    let Some(validated) =
                        validated_explicit_context(&state, &key, &frame, generation).await
                    else {
                        return Err(AppError::validation(
                            "the session, privacy setting, selected display, screen, or question changed before analysis completed",
                        ));
                    };
                    capture.context = Some(validated);
                    break;
                }
                AnalysisCompletion::Ready(other) => {
                    // The analysis came back keyed differently from the one
                    // being waited on, so it cannot be claimed as this
                    // screenshot's result. Which field disagrees is the whole
                    // diagnosis and the message named none of them.
                    tracing::warn!(
                        target: "vision",
                        wanted_revision = key.question_revision,
                        got_revision = other.key.question_revision,
                        wanted_fidelity = ?key.fidelity,
                        got_fidelity = ?other.key.fidelity,
                        same_display = other.key.display == key.display,
                        same_frame = other.key.frame_hash == key.frame_hash,
                        "the analysis that came back was keyed for something else"
                    );
                    return Err(AppError::validation(
                        "the session, privacy setting, screen, or question changed before analysis completed",
                    ));
                }
                AnalysisCompletion::Cancelled => {
                    tracing::warn!(
                        target: "vision",
                        question_revision = key.question_revision,
                        "the screen analysis was cancelled before it could be claimed"
                    );
                    return Err(AppError::validation(
                        "the session, privacy setting, screen, or question changed before analysis completed",
                    ));
                }
                AnalysisCompletion::Failed(message) => {
                    return Err(AppError::internal(message));
                }
            }
        }
        waiter.completion.changed().await.map_err(|_| {
            AppError::validation("screen analysis was cancelled before it completed")
        })?;
    }
    Ok(capture)
}

/// Revalidate every explicit-refresh authority after the provider completed.
/// The returned context is fetched from retained storage rather than trusted
/// from the task notification, so expiry, eviction, display changes, and
/// revision changes all turn into cancellation instead of a stale `Ready`.
async fn validated_explicit_context(
    state: &AppState,
    key: &AnalysisKey,
    frame: &CachedFrame,
    generation: u64,
) -> Option<ScreenContextView> {
    provider_send_context(state, key, generation).await?;
    if !state.screen_context.generation_is_active(generation) {
        return None;
    }
    let context = state.screen_context.context_for_frame(key, frame)?;
    state
        .screen_context
        .generation_is_active(generation)
        .then_some(context)
}

/// Whether a reading asks for the screen at all.
///
/// No longer consulted by the capture path — the screen is explicit-only now —
/// but retained because it is the honest expression of what a reading wants,
/// and the tests that pin that behaviour read better through it.
#[cfg_attr(not(test), allow(dead_code))]
const fn analysis_requested(needs_screen: bool, fidelity: ScreenFidelity) -> bool {
    needs_screen && !matches!(fidelity, ScreenFidelity::None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, Rgba, RgbaImage};

    fn capture_with(display: &str, value: u8) -> CapturedScreen {
        CapturedScreen {
            display: display.to_owned(),
            source_width: 80,
            source_height: 40,
            capture_ms: 1,
            image: DynamicImage::ImageRgba8(RgbaImage::from_pixel(
                80,
                40,
                Rgba([value, value, value, 255]),
            )),
        }
    }

    fn analysis() -> ScreenAnalysis {
        ScreenAnalysis {
            screen_type: "editor".into(),
            language: Some("Rust".into()),
            task: None,
            problem: None,
            relevant_code: Some("fn main() {}".into()),
            requires_code_solution: false,
            confidence: 0.9,
        }
    }

    #[test]
    fn unchanged_previews_are_not_material_changes() {
        let first = Preview::from_image(&capture_with("D", 80).image);
        let same = Preview::from_image(&capture_with("D", 80).image);
        let changed = Preview::from_image(&capture_with("D", 120).image);
        assert!(!materially_changed(&first, &same));
        assert!(materially_changed(&first, &changed));
    }

    #[test]
    fn preview_unchanged_frames_do_not_refresh_timestamp_or_grow_cache() {
        let cache = ScreenContextCache::new();
        let began = Instant::now();
        assert!(
            cache
                .retain_capture(capture_with("D", 80), began)
                .expect("first")
                .changed
        );
        assert!(
            !cache
                .retain_capture(capture_with("D", 80), began + Duration::from_secs(2))
                .expect("same")
                .changed
        );
        assert_eq!(cache.stats().retained_frames, 1);
        assert_eq!(cache.stats().unchanged_frames, 1);
        let retained = cache.frames.read().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(retained.back().expect("frame").captured_at, began);
    }

    #[test]
    fn sparse_localized_changes_pass_the_perceptual_gate() {
        let first = Preview::from_image(&capture_with("D", 0).image);
        let mut changed = RgbaImage::from_pixel(80, 40, Rgba([0, 0, 0, 255]));
        for y in 10..16 {
            for x in 10..16 {
                changed.put_pixel(x, y, Rgba([255, 255, 255, 255]));
            }
        }
        let changed = Preview::from_image(&DynamicImage::ImageRgba8(changed));
        assert!(materially_changed(&first, &changed));
    }

    #[test]
    fn source_dimension_changes_force_exact_preparation() {
        let now = Instant::now();
        let cache = ScreenContextCache::new();
        cache
            .retain_capture(capture_with("D", 80), now)
            .expect("first");
        let previous = cache.latest_frame(now).expect("previous");
        let mut resized_source = capture_with("D", 80);
        resized_source.source_width += 1;

        assert!(matches!(
            process_capture(
                resized_source,
                Some(&previous),
                CapturePolicy::rolling(),
                now + Duration::from_millis(1),
            )
            .expect("processed"),
            ProcessedCapture::Exact { .. }
        ));
    }

    #[test]
    fn fidelity_does_not_decide_whether_an_unchanged_frame_is_re_encoded() {
        // `prepare` takes no fidelity: the same resize and the same JPEG come
        // out whatever detail the provider will later be asked for. Re-encoding
        // an unchanged screen because the reading wants high detail therefore
        // produces a byte-identical image, and it does so on the most expensive
        // operation in the loop — every 750ms, for as long as the question
        // lasts. Both fidelities must skip an unchanged frame alike.
        let now = Instant::now();
        let cache = ScreenContextCache::new();
        cache
            .retain_capture(capture_with("D", 80), now)
            .expect("first");
        let previous = cache.latest_frame(now).expect("previous");
        assert!(matches!(
            process_capture(
                capture_with("D", 80),
                Some(&previous),
                CapturePolicy::rolling(),
                now + Duration::from_millis(1),
            )
            .expect("low"),
            ProcessedCapture::PreviewUnchanged
        ));
        assert!(matches!(
            process_capture(
                capture_with("D", 80),
                Some(&previous),
                CapturePolicy::rolling(),
                now + Duration::from_millis(1),
            )
            .expect("high"),
            ProcessedCapture::PreviewUnchanged
        ));
    }

    #[test]
    fn an_idle_screen_question_free_session_captures_nothing() {
        // The rolling worker used to grab, resize and encode a frame every
        // 750ms for the whole session. In a debug build that is three to eight
        // seconds of CPU per frame, back to back, and it starved the
        // understanding call that the interview was actually waiting on.
        //
        // `analysis_requested` is the gate the worker now gives that decision
        // to. Nothing wants a frame unless a reading asks for the screen.
        assert!(!analysis_requested(false, ScreenFidelity::None));
        assert!(!analysis_requested(false, ScreenFidelity::High));
        assert!(!analysis_requested(true, ScreenFidelity::None));
        assert!(analysis_requested(true, ScreenFidelity::Low));
        assert!(analysis_requested(true, ScreenFidelity::High));
    }

    #[test]
    fn the_periodic_tick_no_longer_captures_anything() {
        // The strongest form of the fix: not "captures less often" but "does
        // not capture". One keypress, one screenshot; the tick is left only to
        // notice that the session or its permissions have gone away.
        let source = include_str!("cache.rs");
        let tick = source
            .split_once("_ = ticker.tick() => {")
            .expect("periodic tick")
            .1
            .split_once("\n            }")
            .expect("end of tick")
            .0;

        assert!(
            !tick.contains("capture_now("),
            "the periodic tick must not take a capture"
        );
        assert!(
            !tick.contains("schedule_analysis_for_frame("),
            "nor schedule an upload of one"
        );
        assert!(
            tick.contains("worker_allowed"),
            "it still watches for the session or its permissions going away"
        );
    }

    #[test]
    fn analysis_hash_is_derived_from_exact_sent_image_bytes() {
        let first = capture::prepare(capture_with("D", 80)).expect("first");
        let second = capture::prepare(capture_with("D", 81)).expect("second");
        assert_ne!(exact_frame_hash(&first), exact_frame_hash(&second));

        let mut byte_changed = first.clone();
        byte_changed.jpeg.push(0);
        assert_ne!(exact_frame_hash(&first), exact_frame_hash(&byte_changed));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn all_preview_resize_jpeg_and_hash_processing_can_run_off_runtime_thread() {
        let runtime_thread = std::thread::current().id();
        let processing_thread = tokio::task::spawn_blocking(move || {
            let thread = std::thread::current().id();
            let processed = process_capture(
                capture_with("D", 80),
                None,
                CapturePolicy::rolling(),
                Instant::now(),
            )
            .expect("processed");
            assert!(matches!(processed, ProcessedCapture::Exact { .. }));
            thread
        })
        .await
        .expect("blocking task");
        assert_ne!(runtime_thread, processing_thread);
    }

    #[test]
    fn only_two_changed_frames_are_retained() {
        let cache = ScreenContextCache::new();
        let began = Instant::now();
        for (offset, value) in [20, 80, 140].into_iter().enumerate() {
            cache
                .retain_capture(
                    capture_with("D", value),
                    began + Duration::from_millis(offset as u64),
                )
                .expect("retained");
        }
        assert_eq!(cache.stats().retained_frames, MAX_CHANGED_FRAMES);
    }

    #[test]
    fn repeated_forced_exact_equal_capture_replaces_in_place_and_keeps_analysis() {
        let cache = ScreenContextCache::new();
        let began = Instant::now();
        cache
            .retain_capture(capture_with("D", 80), began)
            .expect("first");
        let frame = cache.latest_frame(began).expect("frame");
        let key = AnalysisKey {
            question_revision: 4,
            display: "D".into(),
            frame_hash: frame.hash.clone(),
            fidelity: ScreenFidelity::High,
        };
        assert_eq!(cache.begin_revision(4), RevisionTransition::Advanced);
        assert!(cache.store_analysis(key.clone(), analysis(), true));

        for offset in [1, 2, 3] {
            let previous = cache.latest_frame(began).expect("previous");
            let processed = process_capture(
                capture_with("D", 80),
                Some(&previous),
                CapturePolicy::explicit(),
                began + Duration::from_millis(offset),
            )
            .expect("forced exact");
            let result = cache
                .retain_processed(processed, began + Duration::from_millis(offset))
                .expect("retained");
            assert!(!result.changed);
        }

        assert_eq!(cache.stats().retained_frames, 1);
        assert!(cache.context(4, ScreenFidelity::High).is_some());
        assert_eq!(
            cache.latest_frame(Instant::now()).expect("latest").sequence,
            frame.sequence,
            "exact equality must not manufacture a new authoritative frame"
        );
        assert_eq!(
            cache.latest_frame(Instant::now()).expect("latest").hash,
            key.frame_hash
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn provider_outliving_a_tick_survives_an_identical_exact_capture() {
        let cache = ScreenContextCache::new();
        let began = Instant::now();
        cache
            .retain_capture(capture_with("D", 80), began)
            .expect("first");
        let frame = cache.latest_frame(began).expect("frame");
        let key = AnalysisKey {
            question_revision: 12,
            display: "D".into(),
            frame_hash: frame.hash.clone(),
            fidelity: ScreenFidelity::High,
        };
        assert_eq!(cache.begin_revision(12), RevisionTransition::Advanced);
        assert!(cache.reserve_automatic_upload(&key));
        assert!(cache.consume_automatic_upload(&key));

        let (completion, _) = watch::channel(None);
        let (cancel, _) = watch::channel(false);
        cache.analyses.lock().await.entries.insert(
            key.clone(),
            CoordinatedAnalysis {
                id: 1,
                generation: 1,
                completion,
                cancel,
                task: AbortOnDropTask::new(tokio::spawn(std::future::pending::<()>())),
            },
        );
        let signal = cache.frame_signal.subscribe();
        let previous = cache.latest_frame(began).expect("previous");
        let processed = process_capture(
            capture_with("D", 80),
            Some(&previous),
            CapturePolicy::explicit(),
            began + CAPTURE_INTERVAL,
        )
        .expect("forced exact");
        let retained = cache
            .retain_processed_frame(processed, began + CAPTURE_INTERVAL)
            .expect("retained");

        assert!(!retained.result.changed);
        assert_eq!(retained.frame.sequence, frame.sequence);
        assert!(!signal.has_changed().expect("signal remains open"));
        assert!(cache.analyses.lock().await.entries.contains_key(&key));
        assert_eq!(
            cache
                .revision
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .automatic_uploads
                .get(&(12, ScreenFidelity::High)),
            Some(&UploadBudget::Consumed)
        );
        cache.cancel_all_analyses().await;
    }

    #[test]
    fn only_an_explicit_request_ever_reads_the_screen() {
        // A capture, a resize, a JPEG encode and a multimodal upload, on the
        // critical path of a question somebody is waiting on, for a screen
        // nobody asked anybody to look at. Understanding is still right that a
        // question refers to the screen; acting on that automatically was the
        // largest cost in the loop and the least often wanted.
        let source = include_str!("cache.rs");
        let body = source
            .split_once("fn effective_screen_fidelity(")
            .expect("effective fidelity")
            .1
            .split_once("\n}")
            .expect("end of function")
            .0;

        assert!(
            body.contains("manual_screen_fidelity()"),
            "the explicit request is the only way in"
        );
        assert!(
            !body.contains("analysis_requested("),
            "a reading must not be able to open the screen on its own"
        );
        // The reading is not merely ignored by convention — it is unused, and
        // named so the compiler holds that.
        assert!(
            body.contains("_reading: &VersionedState"),
            "the reading must not reach this decision at all"
        );
    }

    #[test]
    fn an_explicit_screenshot_is_not_refused_because_the_question_was_answered() {
        // The moment somebody reaches for the screenshot button is usually
        // right after an answer arrives and before the next question — which
        // is exactly when the revision it names has just been made terminal.
        // Refusing there meant refusing almost every real request.
        let cache = ScreenContextCache::new();
        cache.begin_revision(7);

        // An answer completes: revision 7 becomes terminal.
        cache.terminal_question_revision.store(7, Ordering::SeqCst);
        assert!(
            cache.rolling_work_is_terminal(7),
            "rolling work for an answered question stops"
        );
        assert_eq!(cache.begin_revision(7), RevisionTransition::Stale);

        // The person asks for a screenshot anyway.
        cache.request_manual_screen();
        assert!(
            !cache.rolling_work_is_terminal(7),
            "an explicit request is not rolling work"
        );
        assert_eq!(cache.begin_revision(7), RevisionTransition::Current);

        // And it stops applying again the moment the request lapses.
        cache.clear_manual_screen();
        assert!(cache.rolling_work_is_terminal(7));
    }

    #[test]
    fn an_explicit_frame_outlives_the_rolling_freshness_window() {
        // Preparing and analysing an explicit screenshot takes longer than the
        // three-second window on its own, so pruning on that rule deleted the
        // frame out from under its own analysis — and the request failed with
        // nothing left behind to explain why.
        let cache = ScreenContextCache::new();
        cache.begin_revision(1);
        cache
            .retain_capture(capture_with("D", 80), Instant::now())
            .expect("retained");

        let long_after = Instant::now()
            .checked_add(FRAME_FRESHNESS * 4)
            .expect("a clock with headroom");

        cache.request_manual_screen();
        cache.prune(long_after);
        assert!(
            cache.latest_frame(Instant::now()).is_some(),
            "a frame somebody asked for survives the rolling window"
        );

        // And the ordinary rule returns the moment the request lapses.
        cache.clear_manual_screen();
        cache.prune(long_after);
        assert!(cache.latest_frame(Instant::now()).is_none());
    }

    #[test]
    fn an_explicit_frame_need_only_still_be_held_not_still_be_newest() {
        // `exact_key_is_current` asks whether this is the newest frame and
        // under three seconds old — the right question for rolling work, and
        // the wrong one for a moment somebody named.
        let cache = ScreenContextCache::new();
        cache.begin_revision(1);
        let retained = cache
            .retain_capture(capture_with("D", 80), Instant::now())
            .expect("retained");
        let key = AnalysisKey {
            question_revision: 1,
            display: "D".to_owned(),
            frame_hash: retained.frame.frame_hash.clone(),
            fidelity: ScreenFidelity::High,
        };

        // A later capture makes the explicit frame no longer newest.
        cache
            .retain_capture(capture_with("D", 200), Instant::now())
            .expect("second");

        assert!(!cache.exact_key_is_current(&key), "no longer the newest");
        assert!(cache.exact_key_is_retained(&key), "but still held");
    }

    #[test]
    fn the_automatic_upload_budget_is_never_exempted() {
        // The manual exemption deliberately does not reach the automatic
        // upload budget. Arming a screenshot must not buy the rolling worker a
        // second free upload for a question it already spent one on.
        let source = include_str!("cache.rs");
        for gate in ["fn reserve_automatic_upload", "fn consume_automatic_upload"] {
            let body = source
                .split_once(gate)
                .expect("upload budget gate")
                .1
                .split_once("\n    }")
                .expect("end of gate")
                .0;
            assert!(
                body.contains("self.terminal_question_revision.load("),
                "{gate} must consult the terminal revision directly"
            );
            assert!(
                !body.contains("rolling_work_is_terminal"),
                "{gate} must not inherit the explicit-screenshot exemption"
            );
        }
    }

    #[test]
    fn expired_frames_are_not_current() {
        let cache = ScreenContextCache::new();
        let began = Instant::now()
            .checked_sub(FRAME_FRESHNESS + Duration::from_millis(1))
            .expect("a monotonic clock that has already run for one frame");
        cache
            .retain_capture(capture_with("D", 80), began)
            .expect("retained");
        assert!(cache.latest_metadata().is_none());
    }

    #[test]
    fn analysis_storage_requires_a_fresh_retained_exact_frame() {
        let cache = ScreenContextCache::new();
        let now = Instant::now();
        cache
            .retain_capture(capture_with("D", 80), now)
            .expect("frame");
        let frame = cache.latest_frame(now).expect("frame");
        let key = AnalysisKey {
            question_revision: 2,
            display: "D".into(),
            frame_hash: frame.hash,
            fidelity: ScreenFidelity::High,
        };
        let _ = cache.begin_revision(2);
        cache
            .frames
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        assert!(!cache.store_analysis(key, analysis(), false));
        assert_eq!(cache.stats().cached_analyses, 0);
    }

    #[test]
    fn analyses_are_exactly_keyed_by_revision_display_hash_and_fidelity() {
        let cache = ScreenContextCache::new();
        cache
            .retain_capture(capture_with("D", 80), Instant::now())
            .expect("retained");
        let frame = cache.latest_frame(Instant::now()).expect("frame");
        let key = AnalysisKey {
            question_revision: 7,
            display: "D".into(),
            frame_hash: frame.hash,
            fidelity: ScreenFidelity::High,
        };
        assert_eq!(cache.begin_revision(7), RevisionTransition::Advanced);
        assert!(cache.store_analysis(key, analysis(), true));
        assert!(cache.context(7, ScreenFidelity::High).is_some());
        assert!(cache.context(8, ScreenFidelity::High).is_none());
        assert!(cache.context(7, ScreenFidelity::Low).is_none());

        cache
            .retain_capture(capture_with("D", 140), Instant::now())
            .expect("changed");
        assert!(cache.context(7, ScreenFidelity::High).is_none());
    }

    #[test]
    fn automatic_upload_is_once_per_revision_and_fidelity_and_resets_on_revision() {
        let cache = ScreenContextCache::new();
        cache
            .retain_capture(capture_with("D", 80), Instant::now())
            .expect("frame");
        let frame = cache.latest_frame(Instant::now()).expect("frame");
        let mut key = AnalysisKey {
            question_revision: 7,
            display: "D".into(),
            frame_hash: frame.hash,
            fidelity: ScreenFidelity::Low,
        };
        assert_eq!(cache.begin_revision(7), RevisionTransition::Advanced);
        assert!(cache.reserve_automatic_upload(&key));
        assert!(!cache.reserve_automatic_upload(&key));
        key.fidelity = ScreenFidelity::High;
        assert!(cache.reserve_automatic_upload(&key));

        assert_eq!(cache.begin_revision(8), RevisionTransition::Advanced);
        key.question_revision = 8;
        key.fidelity = ScreenFidelity::Low;
        assert!(cache.reserve_automatic_upload(&key));
        let revision = cache
            .revision
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        assert!(revision
            .automatic_uploads
            .iter()
            .all(|((question_revision, _), _)| *question_revision == 8));
    }

    #[test]
    fn provisional_upload_budget_rolls_back_before_provider_invocation() {
        let cache = ScreenContextCache::new();
        cache
            .retain_capture(capture_with("D", 80), Instant::now())
            .expect("frame");
        let frame = cache.latest_frame(Instant::now()).expect("frame");
        let key = AnalysisKey {
            question_revision: 4,
            display: "D".into(),
            frame_hash: frame.hash,
            fidelity: ScreenFidelity::Low,
        };
        let _ = cache.begin_revision(4);
        assert!(cache.reserve_automatic_upload(&key));
        cache.rollback_automatic_upload(&key);
        assert!(cache.reserve_automatic_upload(&key));
        assert!(cache.consume_automatic_upload(&key));
        cache.rollback_automatic_upload(&key);
        assert!(!cache.reserve_automatic_upload(&key));
    }

    #[test]
    fn revisions_never_regress_and_stale_uploads_cannot_reset_the_budget() {
        let cache = ScreenContextCache::new();
        cache
            .retain_capture(capture_with("D", 80), Instant::now())
            .expect("frame");
        let frame = cache.latest_frame(Instant::now()).expect("frame");
        assert_eq!(cache.begin_revision(8), RevisionTransition::Advanced);
        let current = AnalysisKey {
            question_revision: 8,
            display: "D".into(),
            frame_hash: frame.hash.clone(),
            fidelity: ScreenFidelity::Low,
        };
        assert!(cache.reserve_automatic_upload(&current));

        assert_eq!(cache.begin_revision(7), RevisionTransition::Stale);
        let stale = AnalysisKey {
            question_revision: 7,
            frame_hash: frame.hash,
            ..current.clone()
        };
        assert!(!cache.reserve_automatic_upload(&stale));
        assert!(!cache.reserve_automatic_upload(&current));
        let revision = cache
            .revision
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        assert_eq!(revision.current_revision, 8);
    }

    #[test]
    fn analysis_cache_stays_bounded_and_on_the_current_revision() {
        let cache = ScreenContextCache::new();
        cache
            .retain_capture(capture_with("D", 80), Instant::now())
            .expect("frame");
        let frame = cache.latest_frame(Instant::now()).expect("frame");
        let _ = cache.begin_revision(3);
        for fidelity in [
            ScreenFidelity::None,
            ScreenFidelity::Low,
            ScreenFidelity::High,
        ] {
            assert!(cache.store_analysis(
                AnalysisKey {
                    question_revision: 3,
                    display: "D".into(),
                    frame_hash: frame.hash.clone(),
                    fidelity,
                },
                analysis(),
                true,
            ));
        }
        assert!(cache.stats().cached_analyses <= MAX_CACHED_ANALYSES);
        assert!(cache.context(3, ScreenFidelity::High).is_some());
        assert!(cache.context(3, ScreenFidelity::None).is_none());
        let _ = cache.begin_revision(4);
        assert_eq!(cache.stats().cached_analyses, 0);
    }

    #[test]
    fn stats_with_a_retained_frame_does_not_reenter_the_frame_lock() {
        let cache = ScreenContextCache::new();
        cache
            .retain_capture(capture_with("D", 80), Instant::now())
            .expect("frame");
        let stats = cache.stats();
        assert_eq!(stats.retained_frames, 1);
        assert!(stats.latest_frame.is_some());
    }

    #[test]
    fn display_changes_invalidate_frames_and_analyses() {
        let cache = ScreenContextCache::new();
        cache
            .retain_capture(capture_with("D1", 80), Instant::now())
            .expect("first");
        let frame = cache.latest_frame(Instant::now()).expect("frame");
        assert_eq!(cache.begin_revision(1), RevisionTransition::Advanced);
        cache.store_analysis(
            AnalysisKey {
                question_revision: 1,
                display: "D1".into(),
                frame_hash: frame.hash,
                fidelity: ScreenFidelity::Low,
            },
            analysis(),
            true,
        );
        cache
            .retain_capture(capture_with("D2", 90), Instant::now())
            .expect("second");
        let stats = cache.stats();
        assert_eq!(stats.retained_frames, 1);
        assert_eq!(stats.cached_analyses, 0);
    }

    #[test]
    fn serialized_metadata_and_stats_never_contain_pixels_or_data_uris() {
        let cache = ScreenContextCache::new();
        cache
            .retain_capture(capture_with("D", 80), Instant::now())
            .expect("retained");
        let json = serde_json::to_string(&cache.stats()).expect("serialized");
        assert!(!json.contains("data:image"));
        assert!(!json.contains("jpeg"));
        assert!(!json.contains("pixels"));
    }

    #[test]
    fn disabled_privacy_or_feature_prevents_a_worker() {
        let mut config = crate::config::AppConfig::default();
        assert!(worker_allowed(&config, true));
        config.privacy.allow_screen_capture = false;
        assert!(!worker_allowed(&config, true));
        config.privacy.allow_screen_capture = true;
        config.features.vision = false;
        assert!(!worker_allowed(&config, true));
        config.features.vision = true;
        assert!(!session_worker_allowed(&config, false, true));
        assert!(session_worker_allowed(&config, true, true));
    }

    #[test]
    fn a_session_not_authorised_to_look_at_the_screen_prevents_a_worker() {
        // The third authority. Everything this machine permits is still
        // permitted; what has changed is that this interview did not authorise
        // it, and that is enough on its own.
        let config = crate::config::AppConfig::default();
        assert!(worker_allowed(&config, true));
        assert!(!worker_allowed(&config, false));
        assert!(!session_worker_allowed(&config, true, false));
    }

    #[test]
    fn a_session_authorisation_cannot_restore_a_privacy_setting() {
        // The direction that matters. Compliance subtracts; it never adds. An
        // interview where the candidate declared screen analysis permitted
        // still reads nothing if this machine says the screen is off limits.
        let mut config = crate::config::AppConfig::default();
        config.privacy.allow_screen_capture = false;
        assert!(!worker_allowed(&config, true));

        config.privacy.allow_screen_capture = true;
        config.features.vision = false;
        assert!(
            !worker_allowed(&config, true),
            "nor can it switch a feature back on"
        );
    }

    #[test]
    fn a_fresh_cache_permits_nothing_until_a_session_says_so() {
        // What makes a stopped interview capture nothing: the verdict starts
        // false and is only ever set by a start that evaluated it.
        let cache = ScreenContextCache::new();
        assert!(!cache.compliance_permits());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn finished_worker_slot_is_restartable_but_live_slot_is_not() {
        let finished = tokio::spawn(async {});
        tokio::task::yield_now().await;
        assert!(finished.is_finished());
        assert!(worker_slot_should_restart(true, finished.is_finished()));
        finished.await.expect("finished worker");

        let live = tokio::spawn(std::future::pending::<()>());
        tokio::task::yield_now().await;
        assert!(!live.is_finished());
        assert!(!worker_slot_should_restart(true, live.is_finished()));
        assert!(!worker_slot_should_restart(false, false));
        live.abort();
        let _ = live.await;
    }

    #[test]
    fn stop_or_privacy_generation_invalidation_rejects_late_commits() {
        let cache = ScreenContextCache::new();
        cache.running.store(true, Ordering::SeqCst);
        cache.generation.store(11, Ordering::SeqCst);
        assert!(cache.generation_is_active(11));

        // This is the first operation performed by both stop and the disabled
        // start path, before they wait for capture/refresh work.
        cache.running.store(false, Ordering::SeqCst);
        cache.generation.fetch_add(1, Ordering::SeqCst);
        assert!(!cache.generation_is_active(11));
        assert!(!cache.generation_is_active(12));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stop_invalidates_before_waiting_for_manual_refresh_then_clears() {
        let cache = Arc::new(ScreenContextCache::new());
        cache.running.store(true, Ordering::SeqCst);
        cache.generation.store(21, Ordering::SeqCst);
        cache
            .retain_capture(capture_with("D", 80), Instant::now())
            .expect("retained");

        // Stand in for a refresh paused at a controllable capture/provider
        // barrier while still owning the lifecycle-visible guard.
        let refresh = cache.manual_refresh_gate.lock().await;
        let stopping_cache = Arc::clone(&cache);
        let stopping = tokio::spawn(async move { stopping_cache.stop().await });
        for _ in 0..20 {
            if !cache.generation_is_active(21) {
                break;
            }
            tokio::task::yield_now().await;
        }

        assert!(!cache.generation_is_active(21));
        assert!(!stopping.is_finished(), "stop must wait for refresh guard");
        assert_eq!(cache.stats().retained_frames, 1);
        drop(refresh);
        stopping.await.expect("stop task");
        assert_eq!(cache.stats().retained_frames, 0);
        assert!(!cache.stats().running);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn aborted_capture_caller_does_not_release_backend_job_ownership() {
        let cache = Arc::new(ScreenContextCache::new());
        cache.running.store(true, Ordering::SeqCst);
        cache.generation.store(24, Ordering::SeqCst);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();

        let caller_cache = Arc::clone(&cache);
        let caller = tokio::spawn(async move {
            let _capture = caller_cache.capture_gate.lock().await;
            let lease = caller_cache.blocking_jobs.begin();
            let _ = tokio::task::spawn_blocking(move || {
                let _lease = lease;
                let _ = started_tx.send(());
                let _ = release_rx.recv();
            })
            .await;
        });
        started_rx.await.expect("blocking job started");
        caller.abort();
        let _ = caller.await;

        let stopping_cache = Arc::clone(&cache);
        let stopping = tokio::spawn(async move { stopping_cache.stop().await });
        tokio::task::yield_now().await;
        assert!(
            !stopping.is_finished(),
            "stop must still own and drain the detached blocking job"
        );
        release_tx.send(()).expect("release capture job");
        stopping.await.expect("stop task");
        assert_eq!(cache.blocking_jobs.active.load(Ordering::SeqCst), 0);
    }

    /// A screenshot names a moment, and that moment is older than three
    /// seconds by the time it can be used.
    ///
    /// Capture, then a vision call, then retrieval planning, then dispatch —
    /// each costs seconds. The freshness window is the right question for
    /// rolling capture ("is this still what the screen looks like") and the
    /// wrong one for a screenshot somebody pressed a key for. Frame retention
    /// already made this exception; the authority check did not, so an
    /// explicit screenshot reliably died at dispatch with "screen context
    /// authority changed before answer dispatch" and no answer.
    #[test]
    fn an_explicit_screenshot_survives_the_time_its_own_analysis_takes() {
        let cache = ScreenContextCache::new();
        cache.running.store(true, Ordering::SeqCst);
        let captured_at = Instant::now();
        cache
            .retain_capture(capture_with("D", 80), captured_at)
            .expect("frame");
        let frame = cache.latest_frame(Instant::now()).expect("frame");
        assert_eq!(cache.begin_revision(1), RevisionTransition::Advanced);
        let key = AnalysisKey {
            question_revision: 1,
            display: "D".into(),
            frame_hash: frame.hash,
            fidelity: ScreenFidelity::High,
        };
        assert!(cache.store_analysis(key, analysis(), true));
        let context = cache.context(1, ScreenFidelity::High).expect("context");

        // Well past the window, which is where every real screenshot lands.
        let at_dispatch = captured_at + FRAME_FRESHNESS + Duration::from_secs(5);

        assert!(
            !cache.context_authority_is_current_at(&context, at_dispatch),
            "without an explicit request the window still applies to rolling work"
        );

        cache.request_manual_screen();
        assert!(
            cache.context_authority_is_current_at(&context, at_dispatch),
            "a screenshot somebody asked for is still theirs after the analysis it paid for"
        );

        // The exemption is about age alone. Identity is not negotiable, and a
        // new generation still revokes everything.
        cache.generation.fetch_add(1, Ordering::SeqCst);
        assert!(
            !cache.context_authority_is_current_at(&context, at_dispatch),
            "a new session revokes an explicit screenshot like any other"
        );
    }

    #[test]
    fn authority_token_is_private_and_generation_invalidation_revokes_context() {
        let cache = ScreenContextCache::new();
        cache.running.store(true, Ordering::SeqCst);
        cache.generation.store(41, Ordering::SeqCst);
        let captured_at = Instant::now();
        cache
            .retain_capture(capture_with("D", 80), captured_at)
            .expect("frame");
        let frame = cache.latest_frame(Instant::now()).expect("frame");
        assert_eq!(cache.begin_revision(1), RevisionTransition::Advanced);
        let key = AnalysisKey {
            question_revision: 1,
            display: "D".into(),
            frame_hash: frame.hash,
            fidelity: ScreenFidelity::Low,
        };
        assert!(cache.store_analysis(key.clone(), analysis(), true));
        let context = cache.context(1, ScreenFidelity::Low).expect("context");
        assert!(cache.context_authority_is_current(&context));
        assert!(cache.context_authority_is_current_at(&context, captured_at + FRAME_FRESHNESS));
        assert!(!cache.context_authority_is_current_at(
            &context,
            captured_at + FRAME_FRESHNESS + Duration::from_millis(1)
        ));
        let serialized = serde_json::to_string(&context).expect("serialized context");
        assert!(!serialized.contains("authority"));
        assert!(!serialized.contains("generation"));

        cache.generation.fetch_add(1, Ordering::SeqCst);
        assert!(!cache.context_authority_is_current(&context));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn display_change_barrier_clears_old_pixels_before_a_replacement_capture_can_fail() {
        let cache = ScreenContextCache::new();
        cache.running.store(true, Ordering::SeqCst);
        cache.generation.store(31, Ordering::SeqCst);
        cache
            .retain_capture(capture_with("old-display", 80), Instant::now())
            .expect("old frame");

        // The config transaction executes this barrier before publishing the
        // new selected display. If its first capture then fails, no old-display
        // frame or analysis remains available as a fallback.
        cache.stop().await;
        assert!(cache
            .latest_metadata_on_selected_display(Some("old-display"))
            .is_none());
        assert!(cache
            .latest_metadata_on_selected_display(Some("new-display"))
            .is_none());
        assert_eq!(cache.stats().cached_analyses, 0);
        assert!(!cache.generation_is_active(31));
    }

    #[test]
    fn selected_display_is_part_of_every_cache_read() {
        let cache = ScreenContextCache::new();
        cache
            .retain_capture(capture_with("D1", 80), Instant::now())
            .expect("frame");
        let frame = cache.latest_frame(Instant::now()).expect("frame");
        let key = AnalysisKey {
            question_revision: 5,
            display: "D1".into(),
            frame_hash: frame.hash,
            fidelity: ScreenFidelity::Low,
        };
        let _ = cache.begin_revision(5);
        assert!(cache.store_analysis(key, analysis(), true));

        assert!(cache
            .context_on_selected_display(5, ScreenFidelity::Low, Some("D1"))
            .is_some());
        assert!(cache
            .context_on_selected_display(5, ScreenFidelity::Low, Some("D2"))
            .is_none());
        assert!(cache
            .latest_metadata_on_selected_display(Some("D2"))
            .is_none());
    }

    #[test]
    fn intervening_frame_invalidates_the_exact_provider_key() {
        let cache = ScreenContextCache::new();
        let captured_at = Instant::now();
        cache
            .retain_capture(capture_with("D", 40), captured_at)
            .expect("frame A");
        let frame_a = cache.latest_frame(Instant::now()).expect("frame A");
        let key_a = AnalysisKey {
            question_revision: 1,
            display: frame_a.screenshot.info.display.clone(),
            frame_hash: frame_a.hash.clone(),
            fidelity: ScreenFidelity::Low,
        };
        let _ = cache.begin_revision(1);
        assert!(cache.exact_key_is_current(&key_a));
        assert!(cache.exact_key_is_current_at(&key_a, captured_at + FRAME_FRESHNESS));
        assert!(
            !cache.exact_key_is_current_at(
                &key_a,
                captured_at + FRAME_FRESHNESS + Duration::from_millis(1)
            ),
            "a stalled provider task must not upload or return an expired frame"
        );

        cache
            .retain_capture(capture_with("D", 180), Instant::now())
            .expect("frame B");
        assert!(!cache.exact_key_is_current(&key_a));
    }

    #[test]
    fn explicit_result_carries_frame_a_after_latest_becomes_frame_b() {
        let cache = ScreenContextCache::new();
        let now = Instant::now();
        let first = process_capture(capture_with("D", 40), None, CapturePolicy::explicit(), now)
            .expect("process A");
        let explicit_a = cache.retain_processed_frame(first, now).expect("retain A");
        let a_hash = explicit_a.frame.hash.clone();
        assert_eq!(explicit_a.result.frame.frame_hash, a_hash);

        cache
            .retain_capture(capture_with("D", 180), now + Duration::from_millis(1))
            .expect("retain B");
        assert_ne!(
            cache.latest_frame(Instant::now()).expect("latest B").hash,
            a_hash
        );
        assert_eq!(explicit_a.frame.hash, explicit_a.result.frame.frame_hash);
        let _ = cache.begin_revision(5);
        let key_a = AnalysisKey {
            question_revision: 5,
            display: "D".into(),
            frame_hash: a_hash,
            fidelity: ScreenFidelity::High,
        };
        assert!(cache.store_analysis(key_a.clone(), analysis(), false));
        let pinned = cache
            .context_for_frame(&key_a, &explicit_a.frame)
            .expect("explicit result remains bound to frame A");
        assert_eq!(pinned.frame.frame_hash, explicit_a.result.frame.frame_hash);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn coordinator_cancellation_notifies_joiners_and_awaits_tasks() {
        let cache = ScreenContextCache::new();
        let key = AnalysisKey {
            question_revision: 7,
            display: "D".into(),
            frame_hash: "private-exact-hash".into(),
            fidelity: ScreenFidelity::High,
        };
        let (completion, mut joined) = watch::channel(None);
        let (cancel, _) = watch::channel(false);
        let task = tokio::spawn(std::future::pending::<()>());
        cache.analyses.lock().await.entries.insert(
            key,
            CoordinatedAnalysis {
                id: 1,
                generation: 3,
                completion,
                cancel,
                task: AbortOnDropTask::new(task),
            },
        );

        // Stop, privacy disable, and question/fidelity invalidation all route
        // through this tracked cancellation barrier.
        cache.cancel_all_analyses().await;
        joined.changed().await.expect("cancellation notification");
        assert!(matches!(
            joined.borrow().as_ref(),
            Some(AnalysisCompletion::Cancelled)
        ));
        assert!(cache.analyses.lock().await.entries.is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn abandoning_an_explicit_waiter_signals_cancellation() {
        let (completion, receiver) = watch::channel(None);
        let (cancel, mut cancelled) = watch::channel(false);
        let waiter = AnalysisWaiter {
            completion: receiver,
            cancel_on_drop: Some(cancel),
        };
        drop(waiter);
        cancelled.changed().await.expect("cancel signal");
        assert!(*cancelled.borrow());
        drop(completion);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn revision_change_cancels_work_even_without_a_frame_for_the_new_question() {
        let cache = ScreenContextCache::new();
        let key = AnalysisKey {
            question_revision: 7,
            display: "D".into(),
            frame_hash: "old-frame".into(),
            fidelity: ScreenFidelity::Low,
        };
        let (completion, mut joined) = watch::channel(None);
        let (cancel, _) = watch::channel(false);
        cache.analyses.lock().await.entries.insert(
            key,
            CoordinatedAnalysis {
                id: 1,
                generation: 1,
                completion,
                cancel,
                task: AbortOnDropTask::new(tokio::spawn(std::future::pending::<()>())),
            },
        );
        let _ = cache.begin_revision(8);
        cache
            .cancel_analyses_outside_request(8, ScreenFidelity::High)
            .await;
        joined.changed().await.expect("terminal notification");
        assert!(matches!(
            joined.borrow().as_ref(),
            Some(AnalysisCompletion::Cancelled)
        ));
        assert!(cache.analyses.lock().await.entries.is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn identical_analysis_key_has_one_coordinator_slot_and_many_joiners() {
        let cache = ScreenContextCache::new();
        let key = AnalysisKey {
            question_revision: 9,
            display: "D".into(),
            frame_hash: "same-exact-image".into(),
            fidelity: ScreenFidelity::Low,
        };
        let (completion, first_joiner) = watch::channel(None);
        let (cancel, _) = watch::channel(false);
        let second_joiner = completion.subscribe();
        cache.analyses.lock().await.entries.insert(
            key.clone(),
            CoordinatedAnalysis {
                id: 1,
                generation: 4,
                completion,
                cancel,
                task: AbortOnDropTask::new(tokio::spawn(std::future::pending::<()>())),
            },
        );

        let third_joiner = cache
            .analyses
            .lock()
            .await
            .entries
            .get(&key)
            .expect("one keyed request")
            .completion
            .subscribe();
        assert_eq!(cache.analyses.lock().await.entries.len(), 1);
        assert_eq!(
            first_joiner.borrow().is_some(),
            second_joiner.borrow().is_some()
        );
        assert_eq!(
            second_joiner.borrow().is_some(),
            third_joiner.borrow().is_some()
        );
        cache.cancel_all_analyses().await;
    }

    #[test]
    fn non_screen_understanding_never_requests_provider_analysis() {
        assert!(!analysis_requested(false, ScreenFidelity::None));
        assert!(!analysis_requested(false, ScreenFidelity::High));
        assert!(!analysis_requested(true, ScreenFidelity::None));
        assert!(analysis_requested(true, ScreenFidelity::Low));
        assert!(analysis_requested(true, ScreenFidelity::High));
    }

    #[test]
    fn explicit_refresh_only_calls_provider_for_a_screen_snapshot() {
        assert!(!analysis_requested(false, ScreenFidelity::High));
        assert!(!analysis_requested(true, ScreenFidelity::None));
        assert!(analysis_requested(true, ScreenFidelity::Low));
        assert!(analysis_requested(true, ScreenFidelity::High));
    }

    /// A screenshot somebody asked for must survive the model disagreeing.
    ///
    /// `validate_context_authority` runs against live application state and
    /// cannot be built in a unit test, so this pins the shape of the decision
    /// instead: the person's request is an alternative to the model's, and the
    /// protective conditions remain conjunctions beside it.
    ///
    /// Before this, an explicit screenshot on a question the model judged not
    /// to be about the screen was captured, sent to the vision model, and then
    /// refused at dispatch — surfacing as "invalid configuration" with no
    /// answer, which is what pressing the button did for weeks.
    #[test]
    fn an_explicit_screenshot_is_not_refused_because_the_model_did_not_ask_for_one() {
        let source = include_str!("cache.rs");
        let body = source
            .split_once("pub(crate) async fn validate_context_authority(")
            .expect("the authority check")
            .1
            .split_once(
                "
async fn ",
            )
            .expect("the end of the function")
            .0;

        assert!(
            body.contains("(wanted_by_the_model || wanted_by_the_person)"),
            "an explicit request must stand in for the model's judgement"
        );
        assert!(
            body.contains("manual == Some(context.key.fidelity)"),
            "the person's request still has to be for the fidelity that was captured"
        );
        // The guards that are not about who asked stay mandatory. The first of
        // them now carries the session's authorisation alongside this machine's
        // two switches: an explicit screenshot is somebody saying "look at
        // this", which stands in for the model's judgement and for nothing
        // else.
        for guard in [
            "worker_allowed(&config, state.screen_context.compliance_permits())",
            "selected_display_matches(",
            "reading.question_revision == context.key.question_revision",
            "context_authority_is_current(context)",
            "screen context refused for this answer",
        ] {
            assert!(
                body.contains(guard),
                "widening who may ask must not drop {guard}"
            );
        }
    }
}
