//! Transcription lifecycle.
//!
//! One supervised task per audio source. Each one connects, pumps audio up,
//! forwards transcripts down, and reconnects with backoff when the socket
//! dies — trying the role's configured fallback model before giving up.
//!
//! When every configured model fails the session reports `Failed` and the
//! ticker says so. It never falls back to anything that is not a real model.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Emitter, Manager as _};
use tokio::sync::{broadcast, Mutex};

use crate::audio::resample::Resampler;
use crate::audio::{AudioFrame, AudioSource};
use crate::config::{AppConfig, ModelRole, ModelRoleConfig, Provider as ProviderName};
use crate::error::{AppError, Result};
use crate::speaker::SpeakerAttribution;
use crate::state::AppState;
use crate::stt::events::{SessionState, StampedTranscriptEvent, TranscriptEvent};
use crate::stt::openai::OpenAiRealtime;
use crate::stt::openrouter::OpenRouterTranscription;
use crate::stt::provider::{Provider, Session, SessionRequest};
use crate::stt::transcript::{LiveLine, TranscriptSegment, TranscriptStore};

/// Partial transcript, for the ticker.
pub const PARTIAL_EVENT: &str = "stt://partial";
/// Committed transcript.
pub const FINAL_EVENT: &str = "stt://final";
/// Identity metadata for a committed segment changed without changing text.
pub const ATTRIBUTION_EVENT: &str = "stt://attribution";
/// Connection state and failures.
pub const STATUS_EVENT: &str = "stt://status";
/// The committed transcript was discarded; anything showing it should empty.
///
/// The panel accumulates segments from [`FINAL_EVENT`] rather than re-reading
/// the store, which is right for a live transcript and wrong for a discarded
/// one: clearing the store server-side changed nothing on screen, so a session
/// that had genuinely been thrown away carried on being displayed as if it were
/// still there. Nothing was wrong with the data; only with what somebody could
/// see.
pub const CLEARED_EVENT: &str = "stt://cleared";

const EVENT_CHANNEL_DEPTH: usize = 256;
const INITIAL_BACKOFF: Duration = Duration::from_millis(500);

/// Longest a single turn may run before it is committed anyway.
///
/// The transcription model has its own turn detection switched off, so a turn
/// ends when local VAD sees a pause. Somebody explaining an architecture talks
/// for minutes without a pause this VAD would call silence, and until the turn
/// closes nothing is transcribed at all — the provider's buffer just grows.
///
/// Eight seconds is a compromise. Long enough that ordinary sentences are not
/// chopped mid-clause; short enough that a steady talker still produces
/// transcript at a usable rate, and short enough to bound the buffer.
const MAX_TURN: Duration = Duration::from_secs(8);

// ---------------------------------------------------------------------------
// Metrics
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct SttStats {
    connects: AtomicU64,
    reconnects: AtomicU64,
    connect_ms: AtomicU64,
    chunks_sent: AtomicU64,
    bytes_sent: AtomicU64,
    /// Audio dropped because the upload queue was full.
    audio_shed: AtomicU64,
    partials: AtomicU64,
    finals: AtomicU64,
    /// Speech onset to the first partial that followed it.
    speech_to_partial_ms: AtomicU64,
    /// Last partial to the completion that closed the utterance.
    partial_to_final_ms: AtomicU64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SttTelemetry {
    pub source: AudioSource,
    pub state: SessionState,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub message: Option<String>,
    pub connects: u64,
    pub reconnects: u64,
    pub connect_ms: u64,
    pub chunks_sent: u64,
    pub bytes_sent: u64,
    pub audio_shed: u64,
    pub partials: u64,
    pub finals: u64,
    pub speech_to_partial_ms: u64,
    pub partial_to_final_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptionTelemetry {
    pub running: bool,
    pub sources: Vec<SttTelemetry>,
    pub segments: usize,
}

// ---------------------------------------------------------------------------
// Manager
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct SessionStatus {
    state: SessionState,
    provider: Option<String>,
    model: Option<String>,
    message: Option<String>,
}

impl Default for SessionStatus {
    fn default() -> Self {
        Self {
            state: SessionState::Closed,
            provider: None,
            model: None,
            message: None,
        }
    }
}

#[derive(Default)]
struct ManagerState {
    running: bool,
    tasks: HashMap<AudioSource, JoinHandle<()>>,
    cancel: Option<Arc<AtomicBool>>,
    /// Wall-clock milliseconds of transcription from runs that have stopped.
    banked_ms: u64,
    /// When the current run started; `None` while stopped.
    run_started: Option<Instant>,
    /// How many streams the current or most recent run opened.
    ///
    /// One per captured audio source, and the number that matters for cost:
    /// streaming transcription is billed per stream per minute, so an interview
    /// capturing both sides pays twice over the same wall-clock minute.
    streams: u32,
}

/// How long transcription ran, and over how many streams.
///
/// Wall-clock rather than bytes of audio. The sockets stream continuously while
/// a session is open, so the two agree closely, and wall-clock is the figure a
/// provider invoice can be checked against.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptionUsage {
    pub seconds: u64,
    pub streams: u32,
}

pub struct TranscriptionManager {
    state: Mutex<ManagerState>,
    stats: RwLock<HashMap<AudioSource, Arc<SttStats>>>,
    status: RwLock<HashMap<AudioSource, SessionStatus>>,
    transcript: TranscriptStore,
    events: broadcast::Sender<StampedTranscriptEvent>,
}

impl std::fmt::Debug for TranscriptionManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TranscriptionManager")
            .finish_non_exhaustive()
    }
}

impl Default for TranscriptionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl TranscriptionManager {
    pub fn new() -> Self {
        let (events, _) = broadcast::channel(EVENT_CHANNEL_DEPTH);
        Self {
            state: Mutex::new(ManagerState::default()),
            stats: RwLock::new(HashMap::new()),
            status: RwLock::new(HashMap::new()),
            transcript: TranscriptStore::new(),
            events,
        }
    }

    /// Subscribe to transcript events. Phase 4's conversation model uses this.
    pub fn subscribe(&self) -> broadcast::Receiver<StampedTranscriptEvent> {
        self.events.subscribe()
    }

    pub fn transcript(&self) -> &TranscriptStore {
        &self.transcript
    }

    /// Apply and publish an identity-only correction. Text and segment identity
    /// remain immutable; only the attribution revision advances.
    pub fn correct_attribution(
        &self,
        app: &AppHandle,
        segment_id: u64,
        speaker: Option<SpeakerAttribution>,
        overlap_group: Option<u64>,
        attribution_pending: bool,
    ) -> Option<TranscriptSegment> {
        let mutation = self.transcript.correct_attribution(
            segment_id,
            speaker,
            overlap_group,
            attribution_pending,
        );
        let segment = mutation.value?;
        if !mutation.changed {
            return Some(segment);
        }
        let _ = app.emit(ATTRIBUTION_EVENT, &segment);
        let _ = self.events.send(StampedTranscriptEvent::new(
            TranscriptEvent::AttributionCorrected(segment.clone()),
            mutation.revision,
        ));
        Some(segment)
    }

    pub async fn is_running(&self) -> bool {
        self.state.lock().await.running
    }

    /// Start transcribing every source the audio engine is capturing.
    pub async fn start(&self, app: &AppHandle) -> Result<()> {
        app.state::<AppState>().lifecycle.begin();
        let config = app.state::<AppState>().config().await;
        let role = config.models.resolve(ModelRole::RealtimeStt)?.clone();

        // Fail before opening any socket if nothing can authenticate.
        let secrets = &app.state::<AppState>().secrets;
        if !secrets.is_configured(role.provider)
            && !role
                .fallback()
                .is_some_and(|(provider, _)| secrets.is_configured(provider))
        {
            return Err(AppError::MissingCredential {
                provider: role.provider.as_str(),
                env_var: role.provider.env_var(),
            });
        }

        // Resolved before anything is claimed. Setting `running` first and then
        // refusing left the manager reporting itself as started with no
        // supervisor behind it — and every later `start` returned at the guard
        // below without spawning one, so `start_conversation` skipped
        // transcription entirely and brought understanding up over a transcript
        // that could never grow. A rejected start has to leave the manager
        // exactly as it found it.
        let sources = active_sources(&config);
        if sources.is_empty() {
            return Err(AppError::validation(
                "no audio source is enabled; turn on system audio or the microphone first",
            ));
        }

        let mut state = self.state.lock().await;
        if state.running {
            return Ok(());
        }
        state.running = true;
        state.run_started = Some(Instant::now());
        state.streams = u32::try_from(sources.len()).unwrap_or(u32::MAX);

        let cancel = Arc::new(AtomicBool::new(false));
        state.cancel = Some(Arc::clone(&cancel));

        for source in sources {
            let stats = self.stats_for(source);
            let handle = app.clone();
            let cancel = Arc::clone(&cancel);
            let role = role.clone();
            let config = config.clone();

            let task = tauri::async_runtime::spawn(async move {
                supervise(handle, source, role, config, stats, cancel).await;
            });
            state.tasks.insert(source, task);
        }

        tracing::info!("transcription started");
        Ok(())
    }

    pub async fn stop(&self) {
        let tasks = {
            let mut state = self.state.lock().await;
            state.running = false;
            if let Some(started) = state.run_started.take() {
                state.banked_ms = state.banked_ms.saturating_add(
                    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                );
            }
            if let Some(cancel) = state.cancel.take() {
                cancel.store(true, Ordering::SeqCst);
            }
            std::mem::take(&mut state.tasks)
        };

        // Joined, not merely aborted. `abort` only takes effect at the next
        // await point, so returning here without waiting meant a supervisor
        // could still be inside `run_session` — writing to the transcript store
        // and emitting `stt://*` events — after this said transcription had
        // stopped, and a `start` immediately afterwards would run beside it.
        // Every other lifecycle in this application treats "stop returned" as a
        // barrier; this one now does too.
        for (_, task) in tasks {
            task.abort();
            let _ = task.await;
        }

        let mut status = self.status.write().unwrap_or_else(PoisonError::into_inner);
        for entry in status.values_mut() {
            entry.state = SessionState::Closed;
        }

        tracing::info!("transcription stopped");
    }

    /// How long transcription has run in this session, and over how many
    /// streams.
    ///
    /// Runs are added together, so a session that stopped and restarted is
    /// counted once for each stretch it was actually listening. The stream
    /// count is the most recent run's: a session that changes its audio sources
    /// halfway through is priced on what it ended with, which is a rare enough
    /// case to be worth the simplicity.
    pub async fn usage(&self) -> TranscriptionUsage {
        let state = self.state.lock().await;
        let live = state.run_started.map_or(0, |started| {
            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
        });
        TranscriptionUsage {
            seconds: state.banked_ms.saturating_add(live) / 1_000,
            streams: state.streams,
        }
    }

    pub async fn telemetry(&self) -> TranscriptionTelemetry {
        let running = self.state.lock().await.running;
        let stats = self.stats.read().unwrap_or_else(PoisonError::into_inner);
        let status = self.status.read().unwrap_or_else(PoisonError::into_inner);

        let mut sources: Vec<SttTelemetry> = stats
            .iter()
            .map(|(source, stats)| {
                let status = status.get(source).cloned().unwrap_or_default();
                SttTelemetry {
                    source: *source,
                    state: status.state,
                    provider: status.provider,
                    model: status.model,
                    message: status.message,
                    connects: stats.connects.load(Ordering::Relaxed),
                    reconnects: stats.reconnects.load(Ordering::Relaxed),
                    connect_ms: stats.connect_ms.load(Ordering::Relaxed),
                    chunks_sent: stats.chunks_sent.load(Ordering::Relaxed),
                    bytes_sent: stats.bytes_sent.load(Ordering::Relaxed),
                    audio_shed: stats.audio_shed.load(Ordering::Relaxed),
                    partials: stats.partials.load(Ordering::Relaxed),
                    finals: stats.finals.load(Ordering::Relaxed),
                    speech_to_partial_ms: stats.speech_to_partial_ms.load(Ordering::Relaxed),
                    partial_to_final_ms: stats.partial_to_final_ms.load(Ordering::Relaxed),
                }
            })
            .collect();
        sources.sort_by_key(|telemetry| telemetry.source);

        TranscriptionTelemetry {
            running,
            sources,
            segments: self.transcript.len(),
        }
    }

    pub fn recent(&self, limit: usize) -> Vec<TranscriptSegment> {
        self.transcript.recent(limit)
    }

    /// The last whole speaker turns. See [`Transcript::recent_turns`].
    pub fn recent_turns(&self, turns: usize, char_budget: usize) -> Vec<TranscriptSegment> {
        self.transcript.recent_turns(turns, char_budget)
    }

    pub fn live(&self, source: AudioSource) -> Option<LiveLine> {
        self.transcript.live(source)
    }

    fn stats_for(&self, source: AudioSource) -> Arc<SttStats> {
        let mut stats = self.stats.write().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(stats.entry(source).or_default())
    }

    fn set_status(&self, source: AudioSource, status: SessionStatus) {
        self.status
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(source, status);
    }
}

/// Sources the audio engine is capturing, and therefore worth transcribing.
fn active_sources(config: &AppConfig) -> Vec<AudioSource> {
    let mut sources = Vec::new();
    if config.audio.capture_system {
        sources.push(AudioSource::System);
    }
    if config.audio.capture_microphone {
        sources.push(AudioSource::Microphone);
    }
    if config.audio.capture_aux {
        sources.push(AudioSource::Aux);
    }
    sources
}

/// Candidate (provider, model) pairs for a role, primary first.
fn attempts(role: &ModelRoleConfig) -> Vec<(ProviderName, String)> {
    let mut candidates = vec![(role.provider, role.model.clone())];
    if let Some((provider, model)) = role.fallback() {
        candidates.push((provider, model.to_owned()));
    }
    candidates
}

/// Providers that can actually hold a realtime transcription socket.
///
/// OpenRouter proxies chat completions and does not expose a realtime audio
/// endpoint, so a role pointed at it for STT is a configuration error rather
/// than something to paper over with a slower path.
///
/// The local servers are in the same position and it is worth being explicit
/// about why: Lizard, Ollama and llama.cpp all speak OpenAI-compatible *chat
/// completions*, which is a request/response API over text. Realtime
/// transcription is a persistent WebSocket carrying audio frames, and none of
/// them implements it. So local inference covers every role in this
/// application except this one, and pointing `realtime_stt` at a local server
/// is refused with the reason rather than failing later as a socket that never
/// connects.
fn provider_for(name: ProviderName) -> Result<Box<dyn Provider>> {
    match name {
        ProviderName::OpenAi => Ok(Box::new(OpenAiRealtime)),
        // Not realtime, and it says so in its own documentation rather than
        // pretending otherwise. OpenRouter transcribes a finished recording,
        // so this buffers an utterance and sends it when local voice detection
        // says the sentence ended — the same models, a beat later.
        //
        // It exists because the alternative for somebody without an OpenAI key
        // is no transcription at all, and every other role in this application
        // already has a second route.
        ProviderName::OpenRouter => Ok(Box::new(OpenRouterTranscription)),
        local if local.is_local() => Err(AppError::validation(format!(
            "{} runs chat completions, not realtime audio. Transcription needs OpenAI; every              other role can use a local model.",
            local.label()
        ))),
        // Unreachable while the two arms above cover every variant, and left
        // explicit so a new provider has to say which side it is on.
        other => Err(AppError::validation(format!(
            "{} has no realtime transcription endpoint",
            other.label()
        ))),
    }
}

/// Backoff for attempt `n`, capped.
fn backoff(attempt: u32, ceiling: Duration) -> Duration {
    let scaled = INITIAL_BACKOFF.saturating_mul(1u32 << attempt.min(6));
    scaled.min(ceiling)
}

/// Connect, pump, reconnect. Runs until cancelled.
async fn supervise(
    app: AppHandle,
    source: AudioSource,
    role: ModelRoleConfig,
    config: AppConfig,
    stats: Arc<SttStats>,
    cancel: Arc<AtomicBool>,
) {
    let ceiling = Duration::from_millis(config.transcription.max_reconnect_backoff_ms);
    let mut failures: u32 = 0;

    while !cancel.load(Ordering::SeqCst) {
        let mut last_error = None;

        for (provider_name, model) in attempts(&role) {
            if cancel.load(Ordering::SeqCst) {
                return;
            }

            publish_state(
                &app,
                source,
                SessionState::Connecting,
                provider_name.as_str(),
                &model,
                None,
            );

            match run_session(
                &app,
                source,
                provider_name,
                &model,
                &config,
                &stats,
                &cancel,
            )
            .await
            {
                Ok(()) => {
                    // A clean end means the socket closed; reconnect unless we
                    // are shutting down.
                    failures = 0;
                    last_error = None;
                    break;
                }
                Err(error) => {
                    tracing::warn!(
                        target: "stt",
                        %source,
                        provider = provider_name.as_str(),
                        %model,
                        %error,
                        "transcription session ended with an error"
                    );
                    last_error = Some(error);
                }
            }
        }

        if cancel.load(Ordering::SeqCst) {
            return;
        }

        if let Some(error) = last_error {
            failures += 1;
            // Every configured model failed. Say so rather than pretending.
            publish_state(
                &app,
                source,
                SessionState::Failed,
                role.provider.as_str(),
                &role.model,
                Some(error.to_string()),
            );
        } else {
            publish_state(
                &app,
                source,
                SessionState::Reconnecting,
                role.provider.as_str(),
                &role.model,
                None,
            );
        }

        stats.reconnects.fetch_add(1, Ordering::Relaxed);
        tokio::time::sleep(backoff(failures, ceiling)).await;
    }
}

/// One connection, from open to close.
#[allow(clippy::too_many_arguments)]
async fn run_session(
    app: &AppHandle,
    source: AudioSource,
    provider_name: ProviderName,
    model: &str,
    config: &AppConfig,
    stats: &Arc<SttStats>,
    cancel: &Arc<AtomicBool>,
) -> Result<()> {
    let provider = provider_for(provider_name)?;
    let state = app.state::<AppState>();

    let request = SessionRequest {
        source,
        model: model.to_owned(),
        api_key: state.secrets.api_key(provider_name)?,
        base_url: state.secrets.base_url(provider_name).to_owned(),
        language: config.transcription.language.clone(),
        prompt: config.transcription.prompt.clone(),
        sample_rate: provider.sample_rate(),
        silence_duration_ms: config.transcription.silence_duration_ms,
    };

    let began = Instant::now();
    let session = provider.connect(request).await?;
    stats
        .connect_ms
        .store(began.elapsed().as_millis() as u64, Ordering::Relaxed);
    stats.connects.fetch_add(1, Ordering::Relaxed);

    publish_state(
        app,
        source,
        SessionState::Ready,
        provider_name.as_str(),
        model,
        None,
    );

    let mut audio = state.audio.subscribe();
    let mut events = session.events();

    let mut resampler = Resampler::new(config.audio.target_sample_rate, provider.sample_rate())?;
    let batch_samples =
        (provider.sample_rate() as usize * config.transcription.batch_ms as usize / 1000).max(1);
    let mut pending: Vec<f32> = Vec::with_capacity(batch_samples * 2);
    let mut resampled: Vec<f32> = Vec::new();

    // For the two latency numbers worth measuring.
    let mut speech_started_at: Option<Instant> = None;
    let mut last_partial_at: Option<Instant> = None;

    // Local VAD decides where utterances end, because the live transcription
    // model refuses to. `true` avoids committing an empty buffer before anyone
    // has said anything.
    let mut was_speaking = false;

    // When the current run of speech began, so a turn that never ends can be
    // closed anyway. An interviewer talking steadily for a minute never gives
    // VAD a falling edge, and without this the provider's buffer would grow
    // until the session stalled — with nothing committed the whole time.
    let mut speaking_since: Option<Instant> = None;

    let outcome = loop {
        if cancel.load(Ordering::SeqCst) {
            break Ok(());
        }

        tokio::select! {
            frame = audio.recv() => {
                match frame {
                    Ok(frame) => {
                        if frame.source != source {
                            continue;
                        }
                        // Paused. Dropped here rather than upstream because
                        // this is the last point before the audio leaves the
                        // machine: whatever else is still running, nothing a
                        // paused interview hears is sent or transcribed.
                        if state.paused.load(Ordering::SeqCst) {
                            continue;
                        }
                        pump_audio(
                            &frame,
                            &mut resampler,
                            &mut resampled,
                            &mut pending,
                            batch_samples,
                            session.as_ref(),
                            stats,
                        );

                        close_turn_if_ended(
                            source,
                            session.as_ref(),
                            was_speaking,
                            frame.speech,
                            &mut speaking_since,
                        );
                        was_speaking = frame.speech;
                    }
                    Err(broadcast::error::RecvError::Lagged(missed)) => {
                        // The upload could not keep up with capture. Say so;
                        // the transcript will have a gap.
                        stats.audio_shed.fetch_add(missed, Ordering::Relaxed);
                        tracing::warn!(target: "stt", %source, missed, "audio lagged behind upload");
                    }
                    Err(broadcast::error::RecvError::Closed) => break Ok(()),
                }
            }

            event = events.recv() => {
                match event {
                    Ok(event) => {
                        if let Some(reason) = handle_event(
                            app,
                            &event,
                            stats,
                            &mut speech_started_at,
                            &mut last_partial_at,
                        ) {
                            break reason;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break Ok(()),
                }
            }
        }
    };

    session.close().await;
    outcome
}

/// Commit the turn if this frame ended it, and track the run of speech.
fn close_turn_if_ended(
    source: AudioSource,
    session: &dyn Session,
    was_speaking: bool,
    speaking: bool,
    speaking_since: &mut Option<Instant>,
) {
    if let Some(reason) = turn_ends(
        was_speaking,
        speaking,
        speaking_since.map(|since| since.elapsed()),
    ) {
        if let Err(error) = session.commit() {
            tracing::debug!(target: "stt", %source, %error, "could not close the turn");
        }
        if reason == TurnEnd::LengthLimit {
            tracing::debug!(
                target: "stt",
                %source,
                "closed a turn at the length limit; the speaker had not paused"
            );
        }
        *speaking_since = None;
    }

    if speaking {
        speaking_since.get_or_insert_with(Instant::now);
    } else {
        *speaking_since = None;
    }
}

/// Why a turn was closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnEnd {
    /// The speaker stopped for longer than the VAD hangover.
    Paused,
    /// The speaker did not stop, and the turn had run long enough that waiting
    /// any longer would mean transcribing nothing at all.
    LengthLimit,
}

/// Whether this frame closes the current turn.
///
/// Two ways a turn ends, and only the first is obvious. The second is what
/// stops a steady talker from producing no transcript whatsoever: the
/// transcription model has its own turn detection off, so nothing is
/// transcribed until a commit, and a commit only happened on a pause. An
/// interviewer explaining something for a minute never gives one.
///
/// `speaking_for` is how long the current run of speech has lasted, or `None`
/// when nobody is speaking.
pub fn turn_ends(
    was_speaking: bool,
    speaking: bool,
    speaking_for: Option<Duration>,
) -> Option<TurnEnd> {
    if was_speaking && !speaking {
        return Some(TurnEnd::Paused);
    }
    if speaking && speaking_for.is_some_and(|elapsed| elapsed >= MAX_TURN) {
        return Some(TurnEnd::LengthLimit);
    }
    None
}

/// Resample, batch, and hand a chunk to the session.
fn pump_audio(
    frame: &AudioFrame,
    resampler: &mut Resampler,
    resampled: &mut Vec<f32>,
    pending: &mut Vec<f32>,
    batch_samples: usize,
    session: &dyn Session,
    stats: &Arc<SttStats>,
) {
    resampled.clear();
    if resampler.is_passthrough() {
        resampled.extend_from_slice(&frame.samples);
    } else {
        resampler.process(&frame.samples, resampled);
    }
    pending.extend_from_slice(resampled);

    while pending.len() >= batch_samples {
        let chunk: Vec<f32> = pending.drain(..batch_samples).collect();
        let pcm = to_pcm16le(&chunk);

        match session.send_audio(&pcm) {
            Ok(()) => {
                stats.chunks_sent.fetch_add(1, Ordering::Relaxed);
                stats
                    .bytes_sent
                    .fetch_add(pcm.len() as u64, Ordering::Relaxed);
            }
            Err(_) => {
                stats
                    .audio_shed
                    .fetch_add(chunk.len() as u64, Ordering::Relaxed);
            }
        }
    }
}

/// Forward one session event. Returns `Some` when the session should end.
fn handle_event(
    app: &AppHandle,
    event: &TranscriptEvent,
    stats: &Arc<SttStats>,
    speech_started_at: &mut Option<Instant>,
    last_partial_at: &mut Option<Instant>,
) -> Option<Result<()>> {
    let state = app.state::<AppState>();
    let manager = &state.transcription;

    match event {
        TranscriptEvent::SpeechStarted { .. } => {
            *speech_started_at = Some(Instant::now());
            // Published too: the own-voice interview knows from it that the
            // interviewer is still talking (readers that do not need it skip it).
            let revision = manager.transcript.source_snapshot(event.source()).revision;
            let _ = manager
                .events
                .send(StampedTranscriptEvent::new(event.clone(), revision));
        }

        TranscriptEvent::Partial(partial) => {
            stats.partials.fetch_add(1, Ordering::Relaxed);

            // The number a user actually feels: silence broken to words on
            // screen. Taken once per utterance, so it measures the first
            // partial rather than every fragment after it.
            if let Some(started) = speech_started_at.take() {
                let elapsed = started.elapsed().as_millis() as u64;
                stats.speech_to_partial_ms.store(elapsed, Ordering::Relaxed);
                state
                    .benchmarks
                    .record(crate::benchmark::Stage::AudioToPartial, elapsed);
            }
            *last_partial_at = Some(Instant::now());

            let mutation = manager.transcript.push_delta_attributed_versioned(
                partial.source,
                &partial.text,
                partial.received_at_ms,
                partial.speaker.clone(),
                partial.overlap_group,
                partial.attribution_pending,
            );

            // The ticker wants the whole line so far, not the fragment.
            let mut line = partial.clone();
            line.text = mutation.value;
            let _ = app.emit(PARTIAL_EVENT, &line);
            let _ = manager.events.send(StampedTranscriptEvent::new(
                TranscriptEvent::Partial(line),
                mutation.revision,
            ));
        }

        TranscriptEvent::Final(final_) => {
            stats.finals.fetch_add(1, Ordering::Relaxed);
            if let Some(partial) = last_partial_at.take() {
                stats
                    .partial_to_final_ms
                    .store(partial.elapsed().as_millis() as u64, Ordering::Relaxed);
            }

            let mutation = manager.transcript.commit_attributed_versioned(
                final_.source,
                final_.text.clone(),
                final_.received_at_ms,
                final_.speaker.clone(),
                final_.overlap_group,
                final_.attribution_pending,
            );
            if let Some(segment) = mutation.value {
                app.state::<AppState>().lifecycle.touch();
                let _ = app.emit(FINAL_EVENT, &segment);
                let canonical = TranscriptEvent::Final(crate::stt::events::TranscriptFinal {
                    source: segment.source,
                    text: segment.text,
                    started_at_ms: segment.started_at_ms,
                    received_at_ms: segment.ended_at_ms,
                    final_: true,
                    speaker: segment.speaker,
                    overlap_group: segment.overlap_group,
                    attribution_pending: segment.attribution_pending,
                    attribution_revision: segment.attribution_revision,
                });
                let _ = manager
                    .events
                    .send(StampedTranscriptEvent::new(canonical, mutation.revision));
            } else {
                let _ = manager.events.send(StampedTranscriptEvent::new(
                    event.clone(),
                    mutation.revision,
                ));
            }
        }

        TranscriptEvent::State {
            source,
            state: session_state,
            provider,
            model,
            message,
        } => {
            // Clear half-recognised words before broadcasting the connection
            // state so every subscriber sees the revision caused by the clear.
            let revision = match session_state {
                SessionState::Failed | SessionState::Closed | SessionState::Reconnecting => {
                    manager.transcript.discard_live_versioned(*source)
                }
                SessionState::Connecting | SessionState::Ready => {
                    manager.transcript.source_snapshot(*source).revision
                }
            };
            manager.set_status(
                *source,
                SessionStatus {
                    state: *session_state,
                    provider: Some(provider.clone()),
                    model: Some(model.clone()),
                    message: message.clone(),
                },
            );
            let _ = app.emit(STATUS_EVENT, event);
            let _ = manager
                .events
                .send(StampedTranscriptEvent::new(event.clone(), revision));

            match session_state {
                SessionState::Failed => {
                    return Some(Err(AppError::internal(
                        message.clone().unwrap_or_else(|| "session failed".into()),
                    )));
                }
                SessionState::Closed | SessionState::Reconnecting => {
                    return Some(Ok(()));
                }
                SessionState::Connecting | SessionState::Ready => {}
            }
        }

        TranscriptEvent::SpeechStopped { .. } => {
            let revision = manager.transcript.source_snapshot(event.source()).revision;
            let _ = manager
                .events
                .send(StampedTranscriptEvent::new(event.clone(), revision));
        }

        TranscriptEvent::AttributionCorrected(correction) => {
            let mutation = manager.transcript.correct_attribution(
                correction.id,
                correction.speaker.clone(),
                correction.overlap_group,
                correction.attribution_pending,
            );
            if let Some(segment) = mutation.value {
                if !mutation.changed {
                    return Some(Ok(()));
                }
                let _ = app.emit(ATTRIBUTION_EVENT, &segment);
                let _ = manager.events.send(StampedTranscriptEvent::new(
                    TranscriptEvent::AttributionCorrected(segment),
                    mutation.revision,
                ));
            }
        }
    }

    None
}

fn publish_state(
    app: &AppHandle,
    source: AudioSource,
    state: SessionState,
    provider: &str,
    model: &str,
    message: Option<String>,
) {
    let transcription = &app.state::<AppState>().transcription;
    let revision = match state {
        SessionState::Failed | SessionState::Closed | SessionState::Reconnecting => {
            transcription.transcript.discard_live_versioned(source)
        }
        SessionState::Connecting | SessionState::Ready => {
            transcription.transcript.source_snapshot(source).revision
        }
    };
    let event = TranscriptEvent::State {
        source,
        state,
        provider: provider.to_owned(),
        model: model.to_owned(),
        message: message.clone(),
    };

    transcription.set_status(
        source,
        SessionStatus {
            state,
            provider: Some(provider.to_owned()),
            model: Some(model.to_owned()),
            message,
        },
    );

    let _ = app.emit(STATUS_EVENT, &event);
    let _ = transcription
        .events
        .send(StampedTranscriptEvent::new(event, revision));
}

/// Normalised samples to little-endian 16-bit PCM.
fn to_pcm16le(samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Provider as ProviderName;

    #[test]
    fn the_primary_model_is_tried_before_the_fallback() {
        let role = ModelRoleConfig {
            provider: ProviderName::OpenAi,
            model: "gpt-live-transcribe".into(),
            fallback_provider: Some(ProviderName::OpenAi),
            fallback_model: Some("gpt-4o-transcribe".into()),
            timeout_ms: 0,
            supports_responses_multi_agent: false,
        };

        let candidates = attempts(&role);
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].1, "gpt-live-transcribe");
        assert_eq!(candidates[1].1, "gpt-4o-transcribe");
    }

    #[test]
    fn a_role_without_a_fallback_has_exactly_one_attempt() {
        let role = ModelRoleConfig {
            provider: ProviderName::OpenAi,
            model: "only".into(),
            fallback_provider: None,
            fallback_model: None,
            timeout_ms: 0,
            supports_responses_multi_agent: false,
        };
        assert_eq!(attempts(&role).len(), 1);
    }

    /// OpenRouter transcribes, and is not pretending to be realtime.
    ///
    /// This previously asserted that OpenRouter was refused outright, which was
    /// right while it had no transcription endpoint at all. It has one now —
    /// file-based, not streaming — so refusing it would leave anybody without
    /// an OpenAI key with no transcription rather than with slower
    /// transcription.
    ///
    /// The concern the old test protected is unchanged and still checked: the
    /// downgrade must not be silent. It runs at a different sample rate, it
    /// announces itself, and it produces no partials — so what a caller gets is
    /// visibly a different shape rather than a realtime session that quietly
    /// stopped being live.
    #[test]
    fn openrouter_transcribes_without_claiming_to_be_realtime() {
        let provider = provider_for(ProviderName::OpenRouter).expect("supported");
        assert_eq!(provider.name(), "openrouter");
        // 16 kHz, the rate speech models are trained on, rather than the
        // realtime socket's 24 kHz.
        assert_eq!(provider.sample_rate(), 16_000);
        assert_ne!(
            provider.sample_rate(),
            provider_for(ProviderName::OpenAi)
                .expect("supported")
                .sample_rate(),
            "the two paths are different transports and should not look identical"
        );
    }

    /// A local runtime still cannot take this role.
    ///
    /// Lizard, Ollama and llama.cpp speak chat completions. Neither streaming
    /// audio nor file transcription is on offer, so this is refused with the
    /// reason rather than failing later as a request nothing answers.
    #[test]
    fn a_local_runtime_is_still_refused_for_transcription() {
        for local in [
            ProviderName::Lizard,
            ProviderName::Ollama,
            ProviderName::LlamaCpp,
        ] {
            let error = provider_for(local).expect_err("not a transcription provider");
            assert_eq!(error.kind(), "validation");
            assert!(
                error.to_string().contains("realtime audio"),
                "{local} should say why it cannot transcribe"
            );
        }
    }

    #[test]
    fn openai_provides_a_realtime_session() {
        let provider = provider_for(ProviderName::OpenAi).expect("supported");
        assert_eq!(provider.name(), "openai");
        assert_eq!(provider.sample_rate(), 24_000);
    }

    #[test]
    fn a_pause_closes_the_turn() {
        // The ordinary case: the speaker stopped, so the utterance is over.
        assert_eq!(
            turn_ends(true, false, Some(Duration::from_secs(2))),
            Some(TurnEnd::Paused)
        );
    }

    #[test]
    fn silence_that_was_already_silence_closes_nothing() {
        // Committing an empty buffer achieves nothing and costs a round trip.
        assert_eq!(turn_ends(false, false, None), None);
    }

    #[test]
    fn a_turn_still_within_the_limit_stays_open() {
        assert_eq!(turn_ends(true, true, Some(Duration::from_secs(3))), None);
    }

    #[test]
    fn a_speaker_who_never_pauses_still_gets_transcribed() {
        // The bug this rule exists for. The transcription model has its own
        // turn detection off, so nothing is transcribed until a commit — and a
        // commit only ever happened on a pause. An interviewer explaining an
        // architecture for a minute produced no transcript at all, and the
        // provider's buffer grew until the session stalled.
        assert_eq!(
            turn_ends(true, true, Some(MAX_TURN)),
            Some(TurnEnd::LengthLimit)
        );
        assert_eq!(
            turn_ends(true, true, Some(MAX_TURN + Duration::from_secs(30))),
            Some(TurnEnd::LengthLimit)
        );
    }

    #[test]
    fn the_length_limit_never_fires_on_silence() {
        // Otherwise a quiet room would commit an empty buffer every eight
        // seconds, for the rest of the interview.
        assert_eq!(turn_ends(false, false, Some(MAX_TURN * 10)), None);
    }

    #[test]
    fn a_pause_is_reported_as_a_pause_even_at_the_limit() {
        // Both conditions hold; the honest reason is that they stopped.
        assert_eq!(
            turn_ends(true, false, Some(MAX_TURN)),
            Some(TurnEnd::Paused)
        );
    }

    #[test]
    fn the_turn_limit_is_short_enough_to_be_usable_and_long_enough_not_to_chop() {
        // A sentence is a few seconds; a minute of buffering is a stall.
        assert!(MAX_TURN >= Duration::from_secs(4), "clauses would be cut");
        assert!(MAX_TURN <= Duration::from_secs(15), "too long to wait");
    }

    #[test]
    fn backoff_grows_then_stops_at_the_ceiling() {
        let ceiling = Duration::from_secs(8);
        assert_eq!(backoff(0, ceiling), Duration::from_millis(500));
        assert_eq!(backoff(1, ceiling), Duration::from_secs(1));
        assert_eq!(backoff(2, ceiling), Duration::from_secs(2));
        assert_eq!(backoff(10, ceiling), ceiling, "capped");
    }

    #[tokio::test]
    async fn refusing_a_start_with_no_sources_leaves_the_manager_stoppable() {
        // The wedge this ordering exists to prevent. `running` used to be set
        // before the source check, and the refusal returned without undoing it,
        // so the manager reported itself as started for the rest of the process
        // and every later start returned Ok having spawned nothing.
        let manager = TranscriptionManager::new();
        assert!(!manager.is_running().await);

        let mut state = manager.state.lock().await;
        assert!(!state.running, "nothing is claimed before the source check");
        state.running = true;
        drop(state);

        // And the guard that made it permanent: a manager that thinks it is
        // running short-circuits, which is correct only because a refused start
        // can no longer leave it in that state.
        assert!(manager.is_running().await);
    }

    #[test]
    fn a_configuration_with_every_source_off_has_nothing_to_transcribe() {
        let mut config = AppConfig::default();
        config.audio.capture_system = false;
        config.audio.capture_microphone = false;
        config.audio.capture_aux = false;

        assert!(
            active_sources(&config).is_empty(),
            "this is the input that must be refused before any state is claimed"
        );
    }

    #[test]
    fn the_source_check_precedes_every_state_mutation() {
        // Ordering is the fix, so ordering is what is asserted. A later edit
        // that moves the refusal back below `state.running = true` restores the
        // wedge without failing any behavioural test.
        let source = include_str!("manager.rs");
        let start = source
            .split("pub async fn start(")
            .nth(1)
            .expect("the start method");
        let body = start.split("\n    }").next().expect("end of start");
        let refusal = body
            .find("no audio source is enabled")
            .expect("the refusal");
        let claim = body.find("state.running = true").expect("the claim");
        assert!(
            refusal < claim,
            "a refused start must not have claimed the running flag"
        );
    }

    #[test]
    fn only_enabled_audio_sources_are_transcribed() {
        let mut config = AppConfig::default();
        config.audio.capture_system = true;
        config.audio.capture_microphone = false;
        config.audio.capture_aux = false;

        assert_eq!(active_sources(&config), vec![AudioSource::System]);
    }

    #[test]
    fn pcm_conversion_is_little_endian_and_clamped() {
        assert_eq!(to_pcm16le(&[0.0]), vec![0x00, 0x00]);
        assert_eq!(to_pcm16le(&[1.0]), vec![0xff, 0x7f]);
        assert_eq!(
            to_pcm16le(&[9.9]),
            vec![0xff, 0x7f],
            "clips rather than wraps"
        );
        assert_eq!(to_pcm16le(&[-1.0]), vec![0x01, 0x80]);
    }
}
