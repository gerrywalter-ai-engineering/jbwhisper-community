//! The audio engine.
//!
//! One capture thread per source feeding a lock-free ring, and one async task
//! per source draining it: downmix to mono, resample to the pipeline rate, cut
//! into fixed frames, run VAD, publish.
//!
//! Frames are published on a broadcast channel rather than pushed at a
//! particular consumer, because several things want them at once — phase 3's
//! transcriber, phase 20's recorder, and the level meters in the UI — and none
//! of them should be able to stall the others.
//!
//! A supervisor reconciles what is running against what the configuration asks
//! for, every couple of seconds. That single loop covers starting, stopping,
//! device changes, and recovering a source whose device was unplugged.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{broadcast, Mutex};

use crate::audio::capture::{self, Capture};
use crate::audio::devices;
use crate::audio::frame::{downmix_to_mono, AudioFrame, AudioSource, StreamFormat};
use crate::audio::resample::Resampler;
use crate::audio::vad::segmenter::{SpeechSegmenter, SpeechSpanEvent, SpeechSpanSummary};
use crate::audio::vad::Vad;
use crate::config::{AppConfig, AudioConfig, VadBackendKind};
use crate::error::{AppError, Result};
use crate::state::AppState;

/// Frames are published here as they are produced.
pub const FRAME_EVENT: &str = "audio://frame";
/// Throttled level and speech state, for meters.
pub const LEVEL_EVENT: &str = "audio://level";
/// Emitted when the attached devices change.
pub const DEVICES_EVENT: &str = "audio://devices";
/// Emitted when a source starts, stops or fails.
pub const STATUS_EVENT: &str = "audio://status";
/// A source-local speech span opened.
pub const SPEECH_STARTED_EVENT: &str = "audio://speech-started";
/// A source-local speech span grew.
pub const SPEECH_UPDATED_EVENT: &str = "audio://speech-updated";
/// A source-local speech span closed.
pub const SPEECH_STOPPED_EVENT: &str = "audio://speech-stopped";

/// How often the drain task looks for new samples. Well under a frame, so it
/// never becomes the reason a frame is late.
const DRAIN_POLL: Duration = Duration::from_millis(4);

/// How often the supervisor reconciles and re-enumerates devices.
const SUPERVISE_INTERVAL: Duration = Duration::from_secs(2);

/// Level meters do not need 50 updates a second.
const LEVEL_EVENT_INTERVAL: Duration = Duration::from_millis(100);

/// Frames buffered for slow subscribers before they start missing some.
const FRAME_CHANNEL_CAPACITY: usize = 256;

// ---------------------------------------------------------------------------
// Telemetry
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct SourceStats {
    frames: AtomicU64,
    samples: AtomicU64,
    /// Samples the driver produced that did not fit in the ring.
    dropped: AtomicU64,
    /// dBFS in hundredths, so it fits an integer atomic.
    level_centibel: AtomicI64,
    speech: AtomicBool,
    /// Ring occupancy at the last drain, in samples.
    queue_depth: AtomicU64,
    peak_queue_depth: AtomicU64,
    process_ns_total: AtomicU64,
    process_ns_peak: AtomicU64,
    speech_started: AtomicU64,
    speech_updated: AtomicU64,
    speech_stopped: AtomicU64,
    speech_truncated: AtomicU64,
}

impl SourceStats {
    fn record_frame(&self, samples: usize, level_dbfs: f32, speech: bool, process_ns: u64) {
        self.frames.fetch_add(1, Ordering::Relaxed);
        self.samples.fetch_add(samples as u64, Ordering::Relaxed);
        self.level_centibel
            .store((f64::from(level_dbfs) * 100.0) as i64, Ordering::Relaxed);
        self.speech.store(speech, Ordering::Relaxed);
        self.process_ns_total
            .fetch_add(process_ns, Ordering::Relaxed);
        self.process_ns_peak
            .fetch_max(process_ns, Ordering::Relaxed);
    }

    fn record_queue_depth(&self, depth: usize) {
        let depth = depth as u64;
        self.queue_depth.store(depth, Ordering::Relaxed);
        self.peak_queue_depth.fetch_max(depth, Ordering::Relaxed);
    }

    fn record_span_event(&self, event: &SpeechSpanEvent) {
        match event {
            SpeechSpanEvent::Started(_) => {
                self.speech_started.fetch_add(1, Ordering::Relaxed);
            }
            SpeechSpanEvent::Updated(_) => {
                self.speech_updated.fetch_add(1, Ordering::Relaxed);
            }
            SpeechSpanEvent::Stopped(span) => {
                self.speech_stopped.fetch_add(1, Ordering::Relaxed);
                if span.truncated {
                    self.speech_truncated.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    fn snapshot(
        &self,
        source: AudioSource,
        format: Option<&StreamFormat>,
        vad_config: &crate::config::VadConfig,
    ) -> SourceTelemetry {
        let frames = self.frames.load(Ordering::Relaxed);
        let process_ns_total = self.process_ns_total.load(Ordering::Relaxed);

        SourceTelemetry {
            source,
            device: format.map(|format| format.device.clone()),
            device_sample_rate: format.map(|format| format.sample_rate),
            device_channels: format.map(|format| format.channels),
            frames,
            samples: self.samples.load(Ordering::Relaxed),
            dropped_samples: self.dropped.load(Ordering::Relaxed),
            level_dbfs: self.level_centibel.load(Ordering::Relaxed) as f32 / 100.0,
            speech: self.speech.load(Ordering::Relaxed),
            queue_depth: self.queue_depth.load(Ordering::Relaxed),
            peak_queue_depth: self.peak_queue_depth.load(Ordering::Relaxed),
            mean_process_us: if frames == 0 {
                0.0
            } else {
                process_ns_total as f64 / frames as f64 / 1000.0
            },
            peak_process_us: self.process_ns_peak.load(Ordering::Relaxed) as f64 / 1000.0,
            vad_configured_backend: vad_config.backend,
            vad_active_backend: effective_vad_backend(vad_config.backend, vad_config.enabled),
            vad_backend_version: effective_vad_backend_version(
                vad_config.backend,
                vad_config.enabled,
            ),
            speech_started: self.speech_started.load(Ordering::Relaxed),
            speech_updated: self.speech_updated.load(Ordering::Relaxed),
            speech_stopped: self.speech_stopped.load(Ordering::Relaxed),
            speech_truncated: self.speech_truncated.load(Ordering::Relaxed),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceTelemetry {
    pub source: AudioSource,
    pub device: Option<String>,
    pub device_sample_rate: Option<u32>,
    pub device_channels: Option<u16>,
    pub frames: u64,
    pub samples: u64,
    pub dropped_samples: u64,
    pub level_dbfs: f32,
    pub speech: bool,
    pub queue_depth: u64,
    pub peak_queue_depth: u64,
    pub mean_process_us: f64,
    pub peak_process_us: f64,
    pub vad_configured_backend: VadBackendKind,
    pub vad_active_backend: VadBackendKind,
    pub vad_backend_version: &'static str,
    pub speech_started: u64,
    pub speech_updated: u64,
    pub speech_stopped: u64,
    pub speech_truncated: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioTelemetry {
    pub running: bool,
    pub sample_rate: u32,
    pub frame_ms: u32,
    pub uptime_ms: u64,
    pub sources: Vec<SourceTelemetry>,
}

/// Pushed to the UI as levels change.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct LevelEvent {
    source: AudioSource,
    level_dbfs: f32,
    speech: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct StatusEvent {
    source: AudioSource,
    state: &'static str,
    device: Option<String>,
    message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SpeechEvent {
    span: SpeechSpanSummary,
}

// ---------------------------------------------------------------------------
// Engine
// ---------------------------------------------------------------------------

struct RunningSource {
    capture: Capture,
    task: JoinHandle<()>,
    cancel: Arc<AtomicBool>,
    device_name: Option<String>,
    /// Since when this source has heard no speech (see [`follow_playing_output`]).
    quiet_since: Instant,
    /// The speech-span count when `quiet_since` was last reset.
    seen_speech: u64,
}

impl RunningSource {
    async fn shutdown(mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        // Stop the driver first so the drain task sees a closed ring and exits.
        self.capture.stop();
        let _ = self.task.await;
    }
}

#[derive(Default)]
struct EngineState {
    running: bool,
    started_at: Option<Instant>,
    sources: HashMap<AudioSource, RunningSource>,
    supervisor: Option<JoinHandle<()>>,
    device_fingerprint: String,
    /// When the default output was last probed for a silent system source.
    last_output_probe: Option<Instant>,
}

pub struct AudioEngine {
    state: Mutex<EngineState>,
    stats: RwLock<HashMap<AudioSource, Arc<SourceStats>>>,
    formats: RwLock<HashMap<AudioSource, StreamFormat>>,
    frames: broadcast::Sender<AudioFrame>,
    /// Sources whose real capture is muted because something is speaking into
    /// them in-process — a GPT-Live agent in training. One bit per source.
    injected: Arc<AtomicU8>,
}

/// The bit a source occupies in [`AudioEngine::injected`].
const fn source_bit(source: AudioSource) -> u8 {
    match source {
        AudioSource::System => 1,
        AudioSource::Microphone => 2,
        AudioSource::Aux => 4,
    }
}

impl std::fmt::Debug for AudioEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioEngine").finish_non_exhaustive()
    }
}

impl Default for AudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioEngine {
    pub fn new() -> Self {
        let (frames, _) = broadcast::channel(FRAME_CHANNEL_CAPACITY);
        Self {
            state: Mutex::new(EngineState::default()),
            stats: RwLock::new(HashMap::new()),
            formats: RwLock::new(HashMap::new()),
            frames,
            injected: Arc::new(AtomicU8::new(0)),
        }
    }

    /// Publish a frame that did not come from a device.
    ///
    /// Everything downstream — transcription, understanding, recording — reads
    /// this channel and cannot tell the difference, which is the point: a
    /// training agent is heard exactly as a person on that source would be.
    pub fn inject(&self, frame: AudioFrame) {
        let _ = self.frames.send(frame);
    }

    /// Mute (or restore) a source's real capture while something is injected
    /// into it, so two signals never interleave on one source.
    pub fn set_injected(&self, source: AudioSource, injected: bool) {
        let bit = source_bit(source);
        if injected {
            self.injected.fetch_or(bit, Ordering::SeqCst);
        } else {
            self.injected.fetch_and(!bit, Ordering::SeqCst);
        }
    }

    pub fn is_injected(&self, source: AudioSource) -> bool {
        self.injected.load(Ordering::SeqCst) & source_bit(source) != 0
    }

    /// Subscribe to the frame stream.
    ///
    /// A subscriber that falls behind misses frames rather than blocking the
    /// producer — losing a slow consumer's frames is always better than
    /// stalling capture.
    pub fn subscribe(&self) -> broadcast::Receiver<AudioFrame> {
        self.frames.subscribe()
    }

    pub async fn is_running(&self) -> bool {
        self.state.lock().await.running
    }

    /// Start capturing everything the configuration asks for.
    pub async fn start(&self, app: &AppHandle) -> Result<()> {
        {
            let mut state = self.state.lock().await;
            if state.running {
                return Ok(());
            }
            state.running = true;
            state.started_at = Some(Instant::now());
        }

        if let Err(error) = self.reconcile(app).await {
            self.stop().await;
            return Err(error);
        }
        self.spawn_supervisor(app).await;

        tracing::info!("audio engine started");
        Ok(())
    }

    pub async fn stop(&self) {
        let (sources, supervisor) = {
            let mut state = self.state.lock().await;
            state.running = false;
            state.started_at = None;
            (std::mem::take(&mut state.sources), state.supervisor.take())
        };

        if let Some(supervisor) = supervisor {
            // Joined rather than merely aborted. `abort` lands at the next await
            // point, and the supervisor's awaits are inside `reconcile` — which
            // can be part-way through retiring a source, having already removed
            // it from the map but not yet run its shutdown. Waiting here means
            // the sources drained below are the only ones left.
            supervisor.abort();
            let _ = supervisor.await;
        }
        for (_, source) in sources {
            source.shutdown().await;
        }

        self.formats
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        tracing::info!("audio engine stopped");
    }

    pub async fn telemetry(&self, config: &AudioConfig) -> AudioTelemetry {
        let state = self.state.lock().await;
        let stats = self.stats.read().unwrap_or_else(PoisonError::into_inner);
        let formats = self.formats.read().unwrap_or_else(PoisonError::into_inner);

        let mut sources: Vec<SourceTelemetry> = stats
            .iter()
            .map(|(source, stats)| stats.snapshot(*source, formats.get(source), &config.vad))
            .collect();
        sources.sort_by_key(|telemetry| telemetry.source);

        AudioTelemetry {
            running: state.running,
            sample_rate: config.target_sample_rate,
            frame_ms: config.frame_ms,
            uptime_ms: state
                .started_at
                .map_or(0, |started| started.elapsed().as_millis() as u64),
            sources,
        }
    }

    /// Bring what is running into line with what the configuration asks for.
    ///
    /// Idempotent, so the supervisor can simply call it on a timer: it starts
    /// missing sources, stops unwanted ones, restarts a source whose device
    /// selection changed, and recovers one whose device failed.
    async fn reconcile(&self, app: &AppHandle) -> Result<()> {
        let config = app.state::<AppState>().config().await;
        let desired = desired_sources(&config);

        let mut state = self.state.lock().await;
        if !state.running {
            return Ok(());
        }
        let engine_started = state.started_at.unwrap_or_else(Instant::now);

        // Stop anything no longer wanted, whose device selection changed, or
        // that has failed.
        let mut retire = Vec::new();
        for (source, running) in &state.sources {
            let wanted = desired.get(source);
            let stale = match wanted {
                None => true,
                Some(device) => device != &running.device_name || running.capture.has_failed(),
            };
            if stale {
                retire.push(*source);
            }
        }

        for source in retire {
            if let Some(running) = state.sources.remove(&source) {
                let failed = running.capture.has_failed();
                running.shutdown().await;
                emit_status(
                    app,
                    source,
                    if failed { "failed" } else { "stopped" },
                    None,
                    None,
                );
                tracing::info!(%source, failed, "source retired");
            }
        }

        // Start anything missing.
        for (source, device_name) in desired {
            if state.sources.contains_key(&source) {
                continue;
            }

            match self
                .start_source(app, source, device_name.clone(), &config, engine_started)
                .await
            {
                Ok(running) => {
                    emit_status(
                        app,
                        source,
                        "running",
                        Some(running.capture.format.device.clone()),
                        None,
                    );
                    state.sources.insert(source, running);
                }
                Err(error) => {
                    // A missing device is a normal state, not a crash: the
                    // supervisor will pick it up when it is plugged back in.
                    tracing::warn!(%source, %error, "could not start source");
                    emit_status(app, source, "unavailable", None, Some(error.to_string()));
                }
            }
        }

        Ok(())
    }

    async fn start_source(
        &self,
        app: &AppHandle,
        source: AudioSource,
        device_name: Option<String>,
        config: &AppConfig,
        engine_started: Instant,
    ) -> Result<RunningSource> {
        let buffer_ms = config.audio.ring_buffer_ms;
        let requested = device_name.clone();

        // Opening a WASAPI endpoint talks to the audio service and blocks.
        let (capture, consumer) =
            tokio::task::spawn_blocking(move || capture::start(source, requested, buffer_ms))
                .await
                .map_err(|error| AppError::internal(format!("capture task failed: {error}")))??;

        let stats = self.stats_for(source);
        self.formats
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(source, capture.format.clone());

        let cancel = Arc::new(AtomicBool::new(false));
        let task = spawn_drain(
            app.clone(),
            source,
            capture.format.clone(),
            consumer,
            Arc::clone(&capture.dropped_samples),
            Arc::clone(&stats),
            Arc::clone(&cancel),
            self.frames.clone(),
            Arc::clone(&self.injected),
            config.audio.clone(),
            engine_started,
        )?;

        Ok(RunningSource {
            capture,
            task,
            cancel,
            device_name,
            quiet_since: Instant::now(),
            seen_speech: stats.speech_started.load(Ordering::Relaxed),
        })
    }

    fn stats_for(&self, source: AudioSource) -> Arc<SourceStats> {
        let mut stats = self.stats.write().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(stats.entry(source).or_default())
    }

    async fn spawn_supervisor(&self, app: &AppHandle) {
        let handle = app.clone();
        let supervisor = tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(SUPERVISE_INTERVAL).await;

                let state = handle.state::<AppState>();
                if !state.audio.is_running().await {
                    break;
                }

                state.audio.poll_devices(&handle).await;
                state.audio.follow_playing_output(&handle).await;
                if let Err(error) = state.audio.reconcile(&handle).await {
                    tracing::warn!(%error, "audio reconcile failed");
                }
            }
        });

        self.state.lock().await.supervisor = Some(supervisor);
    }

    /// Move system audio to the output Windows actually plays on, when the
    /// chosen one is silent.
    ///
    /// System audio is a loopback of one output. If the call (or the practice
    /// interviewer) plays on the Windows default output while the chosen
    /// system device is another one, nothing is ever heard: no transcript, no
    /// question, no answer — and nothing says why. So when the chosen output
    /// has carried no speech for [`SILENT_SYSTEM_AFTER`], the default output
    /// is listened to briefly; if speech is playing there, the choice moves to
    /// it (persisted, so Devices shows it). Never onto Agent 02's own output —
    /// it would hear itself — and never while an agent is injected.
    async fn follow_playing_output(&self, app: &AppHandle) {
        if self.is_injected(AudioSource::System) {
            return;
        }
        let stats = self.stats_for(AudioSource::System);
        let chosen = {
            let mut state = self.state.lock().await;
            if !state.running {
                return;
            }
            let recently_probed = state
                .last_output_probe
                .is_some_and(|at| at.elapsed() < OUTPUT_PROBE_EVERY);
            let Some(running) = state.sources.get_mut(&AudioSource::System) else {
                return;
            };
            // Following the default already: nothing to move to.
            let Some(chosen) = running.device_name.clone() else {
                return;
            };
            let spans = stats.speech_started.load(Ordering::Relaxed);
            if spans != running.seen_speech || stats.speech.load(Ordering::Relaxed) {
                running.seen_speech = spans;
                running.quiet_since = Instant::now();
                return;
            }
            if running.quiet_since.elapsed() < SILENT_SYSTEM_AFTER || recently_probed {
                return;
            }
            state.last_output_probe = Some(Instant::now());
            chosen
        };

        let config = app.state::<AppState>().config().await;
        let threshold = config.audio.vad.speech_threshold_dbfs;
        let agent_output = config.live.answerer_output_device.clone();
        let buffer_ms = config.audio.ring_buffer_ms;
        let probe = tokio::task::spawn_blocking(move || {
            probe_default_output(&chosen, agent_output.as_deref(), threshold, buffer_ms)
        })
        .await;
        let Ok(Some((playing, peak_dbfs))) = probe else {
            return;
        };

        tracing::warn!(
            from = %config.audio.system_device.as_deref().unwrap_or("-"),
            to = %playing,
            peak_dbfs,
            "system audio was silent while the Windows default output plays speech; following it"
        );
        let next = Some(playing.clone());
        if let Err(error) = app
            .state::<AppState>()
            .update_config(move |config| config.audio.system_device = next)
            .await
        {
            tracing::warn!(%error, "could not move system audio to the playing output");
            return;
        }
        emit_status(
            app,
            AudioSource::System,
            "running",
            Some(playing.clone()),
            Some(format!(
                "System audio now listens to {playing}: the chosen output was silent while this one played."
            )),
        );
    }

    /// Re-enumerate devices and tell the UI when the set changed.
    ///
    /// This is how hot-plug is noticed: WASAPI has no portable change
    /// notification through cpal, and polling every couple of seconds is
    /// cheap enough and fast enough for someone plugging in a headset.
    async fn poll_devices(&self, app: &AppHandle) {
        let Ok(Ok(catalogue)) = tokio::task::spawn_blocking(devices::catalogue).await else {
            return;
        };

        let fingerprint = catalogue.fingerprint();
        let mut state = self.state.lock().await;
        if state.device_fingerprint == fingerprint {
            return;
        }
        state.device_fingerprint = fingerprint;
        drop(state);

        tracing::info!("audio devices changed");
        if let Err(error) = app.emit(DEVICES_EVENT, &catalogue) {
            tracing::warn!(%error, "could not publish device change");
        }
    }
}

/// How long the chosen system output may carry no speech before the default
/// output is checked.
const SILENT_SYSTEM_AFTER: Duration = Duration::from_secs(8);

/// How often, at most, the default output is checked.
const OUTPUT_PROBE_EVERY: Duration = Duration::from_secs(20);

/// How long the default output is listened to.
const OUTPUT_PROBE_FOR: Duration = Duration::from_millis(1500);

/// Listen briefly to the Windows default output; its name and peak level if
/// speech is playing there and it is a place system audio may move to.
///
/// Blocking: it opens a loopback stream. Never the output already chosen, and
/// never Agent 02's own output.
fn probe_default_output(
    chosen: &str,
    agent_output: Option<&str>,
    speech_threshold_dbfs: f32,
    buffer_ms: u32,
) -> Option<(String, f32)> {
    let default = devices::resolve(devices::DeviceDirection::Output, None).ok()?;
    let name = devices::device_name(&default)?;
    if !may_follow(&name, chosen, agent_output) {
        return None;
    }
    let (mut capture, mut consumer) =
        capture::start(AudioSource::System, Some(name.clone()), buffer_ms.max(500)).ok()?;
    let mut peak = 0.0_f32;
    let until = Instant::now() + OUTPUT_PROBE_FOR;
    while Instant::now() < until {
        while let Ok(sample) = consumer.pop() {
            peak = peak.max(sample.abs());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    capture.stop();
    let peak_dbfs = peak_to_dbfs(peak);
    (peak_dbfs >= speech_threshold_dbfs).then_some((name, peak_dbfs))
}

/// Whether system audio may move from `chosen` to the default output `default`.
fn may_follow(default: &str, chosen: &str, agent_output: Option<&str>) -> bool {
    default != chosen && agent_output != Some(default)
}

fn peak_to_dbfs(peak: f32) -> f32 {
    if peak <= 0.0 {
        f32::NEG_INFINITY
    } else {
        20.0 * peak.log10()
    }
}

/// Sources the configuration asks for, with the device each should use.
fn desired_sources(config: &AppConfig) -> HashMap<AudioSource, Option<String>> {
    let audio = &config.audio;
    let mut desired = HashMap::new();

    if audio.capture_system {
        desired.insert(AudioSource::System, audio.system_device.clone());
    }
    if audio.capture_microphone {
        desired.insert(AudioSource::Microphone, audio.microphone_device.clone());
    }
    if audio.capture_aux {
        desired.insert(AudioSource::Aux, audio.aux_device.clone());
    }

    desired
}

fn emit_status(
    app: &AppHandle,
    source: AudioSource,
    state: &'static str,
    device: Option<String>,
    message: Option<String>,
) {
    let event = StatusEvent {
        source,
        state,
        device,
        message,
    };
    if let Err(error) = app.emit(STATUS_EVENT, &event) {
        tracing::warn!(%error, "could not publish audio status");
    }
}

// ---------------------------------------------------------------------------
// Drain
// ---------------------------------------------------------------------------

/// Drain one source's ring: mono, resample, frame, VAD, publish.
#[allow(clippy::too_many_arguments)]
fn spawn_drain(
    app: AppHandle,
    source: AudioSource,
    format: StreamFormat,
    mut consumer: rtrb::Consumer<f32>,
    dropped: Arc<AtomicU64>,
    stats: Arc<SourceStats>,
    cancel: Arc<AtomicBool>,
    frames: broadcast::Sender<AudioFrame>,
    injected: Arc<AtomicU8>,
    config: AudioConfig,
    engine_started: Instant,
) -> Result<JoinHandle<()>> {
    let mut resampler = Resampler::new(format.sample_rate, config.target_sample_rate)?;
    let mut vad = Vad::new(config.vad.clone());
    let mut segmenter = SpeechSegmenter::new(
        source,
        config.target_sample_rate,
        config.frame_ms,
        &config.vad,
    );

    let frame_len = frame_length(config.target_sample_rate, config.frame_ms);
    let sample_rate = config.target_sample_rate;
    let frame_ms = config.frame_ms;
    let channels = format.channels;

    Ok(tauri::async_runtime::spawn(async move {
        // Where this source sits on the engine's timeline. Sources that start
        // at different moments stay aligned with each other.
        let start_offset_ns = u64::try_from(engine_started.elapsed().as_nanos()).unwrap_or(0);

        let mut interleaved: Vec<f32> = Vec::new();
        let mut mono: Vec<f32> = Vec::new();
        let mut resampled: Vec<f32> = Vec::new();
        let mut pending: Vec<f32> = Vec::with_capacity(frame_len * 2);
        let mut emitted_samples: u64 = 0;
        // `None` so the first frame always reports, without arithmetic on an
        // `Instant` that may be younger than the interval.
        let mut last_level_event: Option<Instant> = None;

        loop {
            if cancel.load(Ordering::SeqCst) {
                break;
            }

            let available = consumer.slots();
            if available == 0 {
                if consumer.is_abandoned() {
                    break;
                }
                tokio::time::sleep(DRAIN_POLL).await;
                continue;
            }

            stats.record_queue_depth(available);
            stats
                .dropped
                .store(dropped.load(Ordering::Relaxed), Ordering::Relaxed);

            let began = Instant::now();

            // Whole device frames only, so a stereo pair never gets split.
            let usable = available - (available % usize::from(channels.max(1)));
            if usable == 0 {
                tokio::time::sleep(DRAIN_POLL).await;
                continue;
            }

            interleaved.resize(usable, 0.0);
            let (first, second) = consumer.pop_partial_slice(&mut interleaved);
            let taken = first.len();
            debug_assert!(
                second.is_empty(),
                "the ring reported {usable} readable slots"
            );

            mono.clear();
            downmix_to_mono(&interleaved[..taken], channels, &mut mono);

            resampled.clear();
            resampler.process(&mono, &mut resampled);
            pending.extend_from_slice(&resampled);

            let process_ns = began.elapsed().as_nanos() as u64;

            while pending.len() >= frame_len {
                let samples: Arc<[f32]> = Arc::from(&pending[..frame_len]);
                pending.drain(..frame_len);

                let decision = vad.process(&samples, frame_ms);

                // Timestamps are counted in samples rather than read off the
                // wall clock: sample-accurate, monotonic, immune to a late
                // drain, and comparable across sources because every source
                // measures its offset from the same engine start.
                let timestamp_ns =
                    start_offset_ns + emitted_samples * 1_000_000_000 / u64::from(sample_rate);
                emitted_samples += frame_len as u64;

                stats.record_frame(
                    frame_len,
                    decision.level_dbfs,
                    decision.is_speech(),
                    process_ns,
                );

                let frame = AudioFrame {
                    source,
                    timestamp_ns,
                    sample_rate,
                    channels: 1,
                    samples: Arc::clone(&samples),
                    speech: decision.is_speech(),
                    level_dbfs: decision.level_dbfs,
                };

                for event in segmenter.process_frame(timestamp_ns, samples, decision) {
                    stats.record_span_event(&event);
                    emit_speech_event(&app, event);
                }

                // Muted while a training agent speaks into this source; the
                // meters and spans above still describe the real device.
                if injected.load(Ordering::Relaxed) & source_bit(source) == 0 {
                    // No subscribers yet is normal before phase 3.
                    let _ = frames.send(frame);
                }

                let now = Instant::now();
                let due = last_level_event
                    .is_none_or(|last| now.duration_since(last) >= LEVEL_EVENT_INTERVAL);
                if decision.changed || due {
                    last_level_event = Some(now);
                    let event = LevelEvent {
                        source,
                        level_dbfs: decision.level_dbfs,
                        speech: decision.is_speech(),
                    };
                    if let Err(error) = app.emit(LEVEL_EVENT, &event) {
                        tracing::debug!(%error, "could not publish audio level");
                    }
                }
            }
        }

        let ended_at_ns =
            start_offset_ns + emitted_samples * 1_000_000_000 / u64::from(sample_rate);
        if let Some(event) = segmenter.close_truncated(ended_at_ns) {
            stats.record_span_event(&event);
            emit_speech_event(&app, event);
        }

        tracing::debug!(%source, "drain task finished");
    }))
}

fn emit_speech_event(app: &AppHandle, event: SpeechSpanEvent) {
    let (name, span) = match event {
        SpeechSpanEvent::Started(span) => (SPEECH_STARTED_EVENT, span),
        SpeechSpanEvent::Updated(span) => (SPEECH_UPDATED_EVENT, span),
        SpeechSpanEvent::Stopped(span) => (SPEECH_STOPPED_EVENT, span),
    };
    let event = SpeechEvent {
        span: span.summary(),
    };
    if let Err(error) = app.emit(name, &event) {
        tracing::debug!(%error, "could not publish speech span event");
    }
}

const fn effective_vad_backend(configured: VadBackendKind, enabled: bool) -> VadBackendKind {
    if !enabled || matches!(configured, VadBackendKind::Disabled) {
        VadBackendKind::Disabled
    } else {
        configured
    }
}

const fn effective_vad_backend_version(configured: VadBackendKind, enabled: bool) -> &'static str {
    match effective_vad_backend(configured, enabled) {
        VadBackendKind::Energy => "energy_dbfs_hysteresis",
        VadBackendKind::Disabled => "disabled_pass_through",
    }
}

/// Samples per frame at the pipeline rate.
pub const fn frame_length(sample_rate: u32, frame_ms: u32) -> usize {
    let length = sample_rate as usize * frame_ms as usize / 1000;
    if length == 0 {
        1
    } else {
        length
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_audio_follows_the_default_output_but_never_onto_agent_02() {
        // The case seen on 2026-11-27: the call plays on Realtek, system audio
        // listens to the UR22C, Agent 02 speaks on the UR22C.
        assert!(may_follow(
            "Speaker (Realtek(R) Audio)",
            "Music (Steinberg UR22C)",
            Some("Music (Steinberg UR22C)"),
        ));
        assert!(!may_follow(
            "Music (Steinberg UR22C)",
            "Music (Steinberg UR22C)",
            None
        ));
        assert!(!may_follow(
            "Speaker (Realtek(R) Audio)",
            "Music (Steinberg UR22C)",
            Some("Speaker (Realtek(R) Audio)"),
        ));
        assert!(peak_to_dbfs(0.0).is_infinite());
        assert!((peak_to_dbfs(1.0)).abs() < 1e-6);
        assert!(peak_to_dbfs(0.01) < -38.0);
    }

    #[tokio::test]
    async fn an_injected_frame_reaches_subscribers_and_a_source_can_be_muted() {
        let engine = AudioEngine::new();
        let mut frames = engine.subscribe();
        engine.inject(AudioFrame {
            source: AudioSource::System,
            timestamp_ns: 0,
            sample_rate: 16_000,
            channels: 1,
            samples: Arc::from(vec![0.0f32; 320]),
            speech: false,
            level_dbfs: -90.0,
        });
        assert_eq!(frames.recv().await.unwrap().source, AudioSource::System);

        assert!(!engine.is_injected(AudioSource::Microphone));
        engine.set_injected(AudioSource::Microphone, true);
        engine.set_injected(AudioSource::System, true);
        assert!(engine.is_injected(AudioSource::Microphone));
        engine.set_injected(AudioSource::Microphone, false);
        assert!(!engine.is_injected(AudioSource::Microphone));
        assert!(
            engine.is_injected(AudioSource::System),
            "bits are independent"
        );
    }

    #[test]
    fn a_twenty_millisecond_frame_at_sixteen_kilohertz_is_320_samples() {
        assert_eq!(frame_length(16_000, 20), 320);
        assert_eq!(frame_length(48_000, 10), 480);
    }

    #[test]
    fn frame_length_is_never_zero() {
        assert_eq!(frame_length(16_000, 0), 1);
        assert_eq!(frame_length(0, 20), 1);
    }

    #[test]
    fn desired_sources_follow_the_configuration_switches() {
        let mut config = AppConfig::default();
        config.audio.capture_system = true;
        config.audio.capture_microphone = true;
        config.audio.capture_aux = false;
        config.audio.microphone_device = Some("Headset".into());

        let desired = desired_sources(&config);

        assert_eq!(desired.len(), 2);
        assert_eq!(desired.get(&AudioSource::System), Some(&None));
        assert_eq!(
            desired.get(&AudioSource::Microphone),
            Some(&Some("Headset".to_owned()))
        );
        assert!(!desired.contains_key(&AudioSource::Aux));
    }

    #[test]
    fn everything_off_means_nothing_to_capture() {
        let mut config = AppConfig::default();
        config.audio.capture_system = false;
        config.audio.capture_microphone = false;
        config.audio.capture_aux = false;

        assert!(desired_sources(&config).is_empty());
    }

    #[test]
    fn telemetry_reports_level_and_speech_from_the_last_frame() {
        let stats = SourceStats::default();
        stats.record_frame(320, -23.5, true, 12_000);
        stats.record_queue_depth(4_096);

        let snapshot = stats.snapshot(
            AudioSource::Microphone,
            None,
            &crate::config::VadConfig::default(),
        );

        assert_eq!(snapshot.frames, 1);
        assert_eq!(snapshot.samples, 320);
        assert!(snapshot.speech);
        assert!((snapshot.level_dbfs - -23.5).abs() < 0.01);
        assert_eq!(snapshot.queue_depth, 4_096);
        assert!((snapshot.mean_process_us - 12.0).abs() < 0.01);
    }

    #[test]
    fn peak_queue_depth_remembers_the_worst_moment() {
        let stats = SourceStats::default();
        stats.record_queue_depth(1_000);
        stats.record_queue_depth(9_000);
        stats.record_queue_depth(200);

        let snapshot = stats.snapshot(
            AudioSource::System,
            None,
            &crate::config::VadConfig::default(),
        );
        assert_eq!(snapshot.queue_depth, 200);
        assert_eq!(snapshot.peak_queue_depth, 9_000);
    }
}
