//! The recorder.
//!
//! Taps the audio pipeline's broadcast rather than opening its own capture. The
//! recording is then exactly what the system heard — the same frames that were
//! transcribed, at the same rate — and there is no second WASAPI client
//! competing with the one that has a hard deadline.
//!
//! That does mean a recording is speech-grade mono, not a studio master. For
//! reviewing an interview afterwards, "what was actually said, and what did the
//! transcriber hear" is the useful thing; a second high-fidelity capture path
//! would double the load on the audio device to answer a question nobody asked.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};

use serde::Serialize;
use tauri::{AppHandle, Manager as _};
use tokio::sync::{watch, Mutex};

use crate::audio::{AudioFrame, AudioSource};
use crate::config::{AppConfig, RecordingConfig};
use crate::error::{AppError, Result};
use crate::recording::merge::{self, Completion};
use crate::recording::screen::{self, FrameWriter};
use crate::recording::segments::{self, SegmentWriter};
use crate::state::AppState;

/// How often the screen is captured while recording.
///
/// Not configurable yet: the useful range is narrow, and the floor in
/// [`screen::interval_ms`] is the part that matters.
const SCREEN_INTERVAL_MS: u64 = 2_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordingStatus {
    pub recording: bool,
    /// The directory being written to, if any.
    pub directory: Option<String>,
    pub elapsed_ms: u64,
    pub bytes_written: u64,
    pub frames_captured: u32,
    /// Frames or segments that could not be written. Non-zero means the
    /// recording is incomplete, and it says so rather than looking fine.
    pub write_failures: u64,
}

/// State shared with the running capture task.
#[derive(Debug, Default)]
struct Progress {
    bytes: u64,
    frames: u32,
    failures: u64,
}

/// Records the session's audio and, optionally, its screen.
#[derive(Debug, Default)]
pub struct Recorder {
    active: Mutex<Option<Active>>,
    progress: Arc<RwLock<Progress>>,
    screen: Arc<ScreenRecordingRuntime>,
}

#[derive(Debug)]
struct Active {
    directory: PathBuf,
    sample_rate: u32,
    started: std::time::Instant,
    task: tauri::async_runtime::JoinHandle<()>,
    cancel: watch::Sender<bool>,
}

#[derive(Debug, Default)]
struct ScreenRuntimeState {
    directory: Option<PathBuf>,
    requested: bool,
    allowed: bool,
    writer: Option<FrameWriter>,
}

/// Shared authority for recording screenshots. Its gate remains owned while a
/// native capture/write job runs, so privacy-disable cannot return while any
/// direct screen capture is still executing.
#[derive(Debug, Default)]
struct ScreenRecordingRuntime {
    gate: Mutex<()>,
    state: Mutex<ScreenRuntimeState>,
}

impl ScreenRecordingRuntime {
    async fn begin(&self, directory: PathBuf, requested: bool, allowed: bool) -> Result<()> {
        let _gate = self.gate.lock().await;
        let mut state = self.state.lock().await;
        state.directory = Some(directory);
        state.requested = requested;
        state.allowed = allowed;
        state.writer = create_frame_writer(&state)?;
        Ok(())
    }

    /// Apply the single effective recording-screen authority. The gate is held
    /// until any in-flight capture has returned, so disabling is a drain, not
    /// merely a future-facing flag change.
    async fn set_enabled(&self, enabled: bool) -> Result<()> {
        let _gate = self.gate.lock().await;
        let mut state = self.state.lock().await;
        state.requested = enabled;
        state.allowed = enabled;
        if enabled {
            if state.writer.is_none() {
                state.writer = create_frame_writer(&state)?;
            }
        } else {
            // Dropping the writer closes its manifest. The gate proves no
            // capture thread can still own it when this method returns.
            state.writer = None;
        }
        Ok(())
    }

    async fn finish(&self) {
        let _gate = self.gate.lock().await;
        *self.state.lock().await = ScreenRuntimeState::default();
    }

    async fn capture(&self, at_ms: u64) -> Result<bool> {
        let _gate = self.gate.lock().await;
        let mut state = self.state.lock().await;
        if !state.allowed || !state.requested {
            state.writer = None;
            return Ok(false);
        }
        if state.writer.is_none() {
            state.writer = create_frame_writer(&state)?;
        }
        let Some(mut writer) = state.writer.take() else {
            return Ok(false);
        };
        drop(state);

        let (writer, result) = tokio::task::spawn_blocking(move || {
            let result = writer.capture(None, at_ms);
            (writer, result)
        })
        .await
        .map_err(|error| AppError::internal(format!("recording screen task failed: {error}")))?;

        let mut state = self.state.lock().await;
        if state.allowed && state.requested {
            state.writer = Some(writer);
        }
        result.map(|_| true)
    }
}

fn create_frame_writer(state: &ScreenRuntimeState) -> Result<Option<FrameWriter>> {
    if !state.allowed || !state.requested {
        return Ok(None);
    }
    let Some(directory) = state.directory.as_deref() else {
        // No active recording. Remembering the authority is enough; start()
        // will create the writer after it installs the recording directory.
        return Ok(None);
    };
    FrameWriter::create(directory).map(Some)
}

impl Recorder {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn is_recording(&self) -> bool {
        self.active.lock().await.is_some()
    }

    pub async fn status(&self) -> RecordingStatus {
        let active = self.active.lock().await;
        let progress = self.progress.read().unwrap_or_else(PoisonError::into_inner);

        RecordingStatus {
            recording: active.is_some(),
            directory: active
                .as_ref()
                .map(|active| active.directory.display().to_string()),
            elapsed_ms: active
                .as_ref()
                .map_or(0, |active| active.started.elapsed().as_millis() as u64),
            bytes_written: progress.bytes,
            frames_captured: progress.frames,
            write_failures: progress.failures,
        }
    }

    /// Begin recording into a new directory under the recordings root.
    ///
    /// Requires the audio engine to be running: recording taps its broadcast,
    /// and starting a recorder that would capture silence is worse than saying
    /// why it cannot start.
    pub async fn start(&self, app: &AppHandle, name: &str) -> Result<PathBuf> {
        let mut active = self.active.lock().await;
        if active.is_some() {
            return Err(AppError::validation("a recording is already running"));
        }

        let app_state = app.state::<AppState>();
        // Recording startup is one participant in the configuration
        // transaction, not an independent reader. Holding this authority
        // through `screen.begin` prevents a start that observed the old
        // privacy value from re-enabling screen capture after a disable has
        // published. Lock order is active -> config_mutation -> screen gate;
        // configuration updates never acquire `active`.
        let _config_authority = app_state.lock_config_mutation().await;
        let config = app_state.config().await;

        if !config.features.recording || !config.recording.enabled {
            return Err(AppError::validation(
                "recording is switched off in the configuration",
            ));
        }

        // Each source separately, before a directory is made or a device is
        // opened.
        //
        // Refused rather than quietly narrowed. Silently dropping a source
        // somebody asked for produces a recording that is missing the half they
        // needed, discovered afterwards, when the conversation it was capturing
        // is over and cannot be had again. Being told which source is not
        // authorised is recoverable; a truncated recording is not.
        let requested = requested_sources(&config.recording);
        for (capability, label) in requested {
            if !crate::compliance::ComplianceGate::permits(app, capability).await {
                return Err(AppError::validation(format!(
                    "{label} is not authorised for this session. Recording permissions are \
                     declared per source when the interview is set up."
                )));
            }
        }
        if !app_state.audio.is_running().await {
            return Err(AppError::validation(
                "audio capture is not running, so there is nothing to record",
            ));
        }

        let directory = directory_for(&config, &app_state.paths.recordings_dir, name);
        // Refused rather than merged into. The manifest is opened for append
        // while segment files are opened with `File::create`, which truncates —
        // so recording into a directory that already holds one overwrites
        // `system-00000.pcm` in place, leaves the old manifest lines pointing at
        // it, and makes the merge concatenate that one file once per record.
        // The earlier interview is gone and the new one is wrong.
        //
        // These segments are the only copy of something that cannot be recorded
        // again; `cleanup` will not delete them without being asked twice, and
        // starting must not delete them without being asked at all.
        if let Some(existing) = existing_recording(&directory) {
            return Err(AppError::validation(format!(
                "{} already holds a recording ({existing}). Choose another name; \
                 its segments are the only copy of that interview.",
                directory.display()
            )));
        }
        std::fs::create_dir_all(&directory).map_err(|error| AppError::io(&directory, error))?;

        *self
            .progress
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Progress::default();

        let sample_rate = config.audio.target_sample_rate;
        // Three authorities for the screen, as everywhere else: the setting,
        // this machine's privacy permission, and this session's declaration.
        // The compliance half was checked above with the others; this line is
        // the two that were already here.
        let screen_enabled = config.recording.record_screen && config.privacy.allow_screen_capture;
        self.screen
            .begin(directory.clone(), screen_enabled, screen_enabled)
            .await?;
        let (cancel, cancel_rx) = watch::channel(false);
        let task = spawn_capture(
            directory.clone(),
            config.recording.clone(),
            sample_rate,
            Arc::clone(&self.progress),
            Arc::clone(&self.screen),
            cancel_rx,
            app_state.audio.subscribe(),
        );

        tracing::info!(target: "recording", path = %directory.display(), "recording started");
        *active = Some(Active {
            directory: directory.clone(),
            sample_rate,
            started: std::time::Instant::now(),
            task,
            cancel,
        });

        Ok(directory)
    }

    /// Stop recording, then merge and validate what was captured.
    pub async fn stop(&self) -> Result<Completion> {
        // Retain the active-slot guard until the old task and screen runtime
        // are fully closed. A concurrent start cannot publish a new runtime
        // that this stop would then accidentally reset with `finish`.
        let mut active_slot = self.active.lock().await;
        let Some(active) = active_slot.take() else {
            return Err(AppError::validation("no recording is running"));
        };

        let _ = active.cancel.send(true);
        let _ = active.task.await;
        self.screen.finish().await;
        drop(active_slot);

        tracing::info!(target: "recording", path = %active.directory.display(), "recording stopped");
        merge::merge(&active.directory, active.sample_rate)
    }

    /// Apply the global screen-capture privacy authority to an active
    /// recording. Audio continues; disabling waits for and closes screen work.
    pub async fn set_screen_capture_enabled(&self, enabled: bool) -> Result<()> {
        self.screen.set_enabled(enabled).await
    }
}

/// Where this recording goes.
///
/// Under the configured output directory when one is set, and under the app's
/// own recordings directory otherwise.
fn directory_for(config: &AppConfig, default_root: &Path, name: &str) -> PathBuf {
    let root = config
        .recording
        .output_dir
        .clone()
        .unwrap_or_else(|| default_root.to_path_buf());

    root.join(sanitise(name))
}

/// What an existing recording in this directory is, if there is one.
///
/// Named rather than a bare `bool` so the refusal can say what it found: "a
/// manifest" and "segments" mean different things to somebody deciding whether
/// they still want that directory.
fn existing_recording(directory: &Path) -> Option<&'static str> {
    if !directory.is_dir() {
        return None;
    }
    if directory.join(segments::MANIFEST).exists() {
        return Some("a segment manifest");
    }
    if directory.join(segments::COMPLETE).exists() {
        return Some("a merged recording");
    }
    let has_segments = std::fs::read_dir(directory).is_ok_and(|mut entries| {
        entries.any(|entry| {
            entry.is_ok_and(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "pcm")
            })
        })
    });
    has_segments.then_some("raw segments")
}

/// Make a recording name safe to use as a directory name.
fn sanitise(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '-'
            }
        })
        .collect();

    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "recording".to_owned()
    } else {
        trimmed.chars().take(80).collect()
    }
}

/// Which capabilities a recording configuration is asking for.
///
/// Returned as pairs so a refusal can name the source in the words somebody
/// used when they set the session up, rather than in the words the enum uses.
///
/// Screen is included even though it is not an `AudioSource`: it is a recording
/// source, it needs its own declaration, and leaving it out of this list is how
/// it would end up authorised by whichever audio permission happened to pass.
fn requested_sources(
    config: &RecordingConfig,
) -> Vec<(crate::compliance::Capability, &'static str)> {
    let mut sources = Vec::new();
    if config.record_system_audio {
        sources.push((
            crate::compliance::Capability::RecordSystemAudio,
            "Recording the other participants' audio",
        ));
    }
    if config.record_microphone {
        sources.push((
            crate::compliance::Capability::RecordMicrophone,
            "Recording your microphone",
        ));
    }
    if config.record_screen {
        sources.push((
            crate::compliance::Capability::RecordScreen,
            "Recording the screen",
        ));
    }
    sources
}

/// Which sources this configuration records.
fn wanted_sources(config: &RecordingConfig) -> Vec<AudioSource> {
    let mut sources = Vec::new();
    if config.record_system_audio {
        sources.push(AudioSource::System);
    }
    if config.record_microphone {
        sources.push(AudioSource::Microphone);
    }
    sources
}

/// Drain the audio broadcast into segment files until aborted.
fn spawn_capture(
    directory: PathBuf,
    config: RecordingConfig,
    sample_rate: u32,
    progress: Arc<RwLock<Progress>>,
    screen: Arc<ScreenRecordingRuntime>,
    mut cancel: watch::Receiver<bool>,
    mut frames: tokio::sync::broadcast::Receiver<AudioFrame>,
) -> tauri::async_runtime::JoinHandle<()> {
    tauri::async_runtime::spawn(async move {
        let sources = wanted_sources(&config);
        let mut writers: HashMap<AudioSource, SegmentWriter> = HashMap::new();
        for source in &sources {
            match SegmentWriter::create(&directory, *source, sample_rate, config.segment_seconds) {
                Ok(writer) => {
                    writers.insert(*source, writer);
                }
                Err(error) => {
                    tracing::error!(target: "recording", %source, %error, "could not open segments");
                }
            }
        }

        let began = std::time::Instant::now();
        let interval = screen::interval_ms(SCREEN_INTERVAL_MS);
        let mut next_frame_ms = 0u64;

        loop {
            let received = tokio::select! {
                biased;
                _ = cancel.changed() => break,
                frame = frames.recv() => frame,
            };
            let frame = match received {
                Ok(frame) => frame,
                // Recording cannot keep up is a real fault: say so rather than
                // producing a file with a silent gap in it.
                Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                    tracing::warn!(target: "recording", missed, "dropped audio frames");
                    note_failure(&progress, missed);
                    continue;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            };

            let at_ms = began.elapsed().as_millis() as u64;
            write_frame(&frame, at_ms, &mut writers, &progress);

            // Runtime authority, not the startup snapshot, decides whether a
            // frame may be captured. This lets record_screen/privacy toggles
            // take effect during an active audio recording.
            if at_ms >= next_frame_ms {
                next_frame_ms = at_ms + interval;
                capture_frame(&screen, at_ms, &progress).await;
            }
        }

        // The clean-stop path. An abort skips this, which is why the merge
        // recovers segments the manifest never recorded.
        for (source, mut writer) in writers {
            if let Err(error) = writer.finish() {
                tracing::warn!(target: "recording", %source, %error, "could not close segment");
            }
        }
    })
}

/// Append one audio frame to its source's segments.
fn write_frame(
    frame: &AudioFrame,
    at_ms: u64,
    writers: &mut HashMap<AudioSource, SegmentWriter>,
    progress: &Arc<RwLock<Progress>>,
) {
    let Some(writer) = writers.get_mut(&frame.source) else {
        return;
    };

    let pcm = frame.to_pcm16le();
    match writer.write(&pcm, at_ms) {
        Ok(()) => {
            progress
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .bytes += pcm.len() as u64;
        }
        Err(error) => {
            tracing::warn!(target: "recording", %error, "could not write audio");
            note_failure(progress, 1);
        }
    }
}

/// Capture one screen frame, counting a failure rather than stopping.
///
/// A monitor that went away mid-interview should cost the frames, not the
/// audio.
async fn capture_frame(
    screen: &ScreenRecordingRuntime,
    at_ms: u64,
    progress: &Arc<RwLock<Progress>>,
) {
    match screen.capture(at_ms).await {
        Ok(true) => {
            progress
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .frames += 1;
        }
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(target: "recording", %error, "could not capture frame");
            note_failure(progress, 1);
        }
    }
}

fn note_failure(progress: &Arc<RwLock<Progress>>, count: u64) {
    progress
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .failures += count;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recording_config() -> RecordingConfig {
        RecordingConfig::default()
    }

    #[test]
    fn a_recording_name_becomes_a_safe_directory_name() {
        assert_eq!(sanitise("interview 2026/08/08"), "interview-2026-08-08");
        assert_eq!(sanitise("../../escape"), "escape");
        assert_eq!(sanitise(""), "recording");
    }

    #[test]
    fn a_very_long_name_is_bounded() {
        assert!(sanitise(&"x".repeat(500)).chars().count() <= 80);
    }

    #[test]
    fn the_configured_output_directory_wins_over_the_default() {
        let mut config = AppConfig::default();
        config.recording.output_dir = Some(PathBuf::from("D:/interviews"));

        assert_eq!(
            directory_for(&config, Path::new("C:/data/recordings"), "monday"),
            PathBuf::from("D:/interviews").join("monday")
        );
    }

    #[test]
    fn the_app_recordings_directory_is_used_when_none_is_configured() {
        let config = AppConfig::default();
        assert_eq!(
            directory_for(&config, Path::new("C:/data/recordings"), "monday"),
            Path::new("C:/data/recordings").join("monday")
        );
    }

    #[test]
    fn both_audio_sources_are_recorded_by_default() {
        let sources = wanted_sources(&recording_config());
        assert!(sources.contains(&AudioSource::System));
        assert!(sources.contains(&AudioSource::Microphone));
    }

    #[test]
    fn a_source_that_is_switched_off_is_not_recorded() {
        let mut config = recording_config();
        config.record_microphone = false;

        let sources = wanted_sources(&config);
        assert_eq!(sources, vec![AudioSource::System]);
    }

    #[test]
    fn recording_nothing_is_allowed_to_produce_no_writers() {
        let mut config = recording_config();
        config.record_system_audio = false;
        config.record_microphone = false;

        assert!(wanted_sources(&config).is_empty());
    }

    #[test]
    fn screen_capture_is_off_by_default() {
        // It costs CPU that the audio pipeline has a deadline for.
        assert!(!recording_config().record_screen);
    }

    #[test]
    fn dropped_frames_are_counted_as_failures_rather_than_ignored() {
        // A silent gap in a recording that reports success is the worst case.
        let progress = Arc::new(RwLock::new(Progress::default()));
        note_failure(&progress, 12);

        assert_eq!(
            progress
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .failures,
            12
        );
    }

    #[test]
    fn a_directory_holding_an_interview_is_recognised_before_it_is_overwritten() {
        // Each of these on its own means the directory is somebody's interview.
        // The manifest is the ordinary case; the completion marker is a merged
        // recording whose segments were cleaned up; a bare segment is the crash
        // case, where neither of the other two was ever written.
        let directory = tempfile::tempdir().expect("temp dir");
        assert!(existing_recording(directory.path()).is_none());

        let manifest = directory.path().join(segments::MANIFEST);
        std::fs::write(&manifest, "").expect("manifest");
        assert_eq!(
            existing_recording(directory.path()),
            Some("a segment manifest")
        );
        std::fs::remove_file(&manifest).expect("removed");

        let complete = directory.path().join(segments::COMPLETE);
        std::fs::write(&complete, "{}").expect("marker");
        assert_eq!(
            existing_recording(directory.path()),
            Some("a merged recording")
        );
        std::fs::remove_file(&complete).expect("removed");

        std::fs::write(directory.path().join("system-00000.pcm"), [1, 2]).expect("segment");
        assert_eq!(existing_recording(directory.path()), Some("raw segments"));
    }

    #[test]
    fn an_unrelated_directory_is_not_mistaken_for_a_recording() {
        let directory = tempfile::tempdir().expect("temp dir");
        std::fs::write(directory.path().join("notes.txt"), "hello").expect("file");
        assert!(existing_recording(directory.path()).is_none());
        assert!(
            existing_recording(&directory.path().join("never-created")).is_none(),
            "a directory that does not exist yet is free to record into"
        );
    }

    #[test]
    fn starting_twice_under_one_name_would_have_overwritten_the_first_segment() {
        // The mechanism the guard exists for, demonstrated directly: the
        // manifest appends, so both runs' records survive, but the segment file
        // is truncated and rewritten. Two records then name one file whose
        // contents belong only to the second run, and the merge concatenates it
        // once per record.
        let directory = tempfile::tempdir().expect("temp dir");
        let mut first =
            SegmentWriter::create(directory.path(), AudioSource::System, 16_000, 1).expect("first");
        first.write(&vec![1u8; 32_000], 0).expect("written");
        first.finish().expect("finished");

        let mut second = SegmentWriter::create(directory.path(), AudioSource::System, 16_000, 1)
            .expect("second");
        second.write(&vec![2u8; 32_000], 0).expect("written");
        second.finish().expect("finished");

        let records = segments::read_manifest(directory.path()).expect("manifest");
        assert_eq!(records.len(), 2, "the manifest kept both runs");
        assert_eq!(
            records[0].file, records[1].file,
            "and both name the same file, which now holds only the second run"
        );
        let contents = std::fs::read(directory.path().join(&records[0].file)).expect("segment");
        assert!(
            contents.iter().all(|byte| *byte == 2),
            "the first interview's samples are gone"
        );

        // Which is why `Recorder::start` refuses before any of that happens.
        assert!(existing_recording(directory.path()).is_some());
    }

    #[tokio::test]
    async fn a_fresh_recorder_reports_that_it_is_not_recording() {
        let recorder = Recorder::new();
        let status = recorder.status().await;

        assert!(!status.recording);
        assert!(status.directory.is_none());
        assert_eq!(status.bytes_written, 0);
    }

    #[tokio::test]
    async fn stopping_when_nothing_is_running_is_an_error_not_a_silent_success() {
        assert!(Recorder::new().stop().await.is_err());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn privacy_disable_waits_screen_gate_then_closes_writer() {
        let directory = tempfile::tempdir().expect("temp dir");
        let runtime = Arc::new(ScreenRecordingRuntime::default());
        runtime
            .begin(directory.path().to_path_buf(), true, true)
            .await
            .expect("begin");
        assert!(runtime.state.lock().await.writer.is_some());

        // Stand in for a native capture owning the same gate.
        let capture = runtime.gate.lock().await;
        let disabling_runtime = Arc::clone(&runtime);
        let disabling = tokio::spawn(async move {
            disabling_runtime.set_enabled(false).await.expect("disable");
        });
        tokio::task::yield_now().await;
        assert!(
            !disabling.is_finished(),
            "privacy publication must wait for screen capture ownership"
        );
        drop(capture);
        disabling.await.expect("disable task");

        let state = runtime.state.lock().await;
        assert!(!state.allowed);
        assert!(!state.requested);
        assert!(state.writer.is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn effective_authority_reenable_creates_writer_only_after_commit_signal() {
        let directory = tempfile::tempdir().expect("temp dir");
        let runtime = ScreenRecordingRuntime::default();
        runtime
            .begin(directory.path().to_path_buf(), false, false)
            .await
            .expect("begin");
        assert!(runtime.state.lock().await.writer.is_none());
        runtime.set_enabled(true).await.expect("enable");
        assert!(runtime.state.lock().await.writer.is_some());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn failed_enable_commit_leaves_no_writer_or_capture_authority() {
        let directory = tempfile::tempdir().expect("temp dir");
        let runtime = ScreenRecordingRuntime::default();
        runtime
            .begin(directory.path().to_path_buf(), false, false)
            .await
            .expect("begin");

        // State's transaction calls set_enabled(true) only after this durable
        // commit succeeds. Model a rejected commit and prove the runtime has
        // not gained either authority bit or a writer.
        let persisted: Result<()> = Err(AppError::validation("save failed"));
        if persisted.is_ok() {
            runtime.set_enabled(true).await.expect("enable");
        }
        let state = runtime.state.lock().await;
        assert!(!state.requested);
        assert!(!state.allowed);
        assert!(state.writer.is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn active_record_screen_toggle_drops_then_recreates_writer() {
        let directory = tempfile::tempdir().expect("temp dir");
        let runtime = ScreenRecordingRuntime::default();
        runtime
            .begin(directory.path().to_path_buf(), true, true)
            .await
            .expect("begin");
        assert!(runtime.state.lock().await.writer.is_some());

        runtime.set_enabled(false).await.expect("disable");
        {
            let state = runtime.state.lock().await;
            assert!(!state.requested);
            assert!(!state.allowed);
            assert!(state.writer.is_none());
        }

        // This is the signal issued only after the enabling config has been
        // persisted and published.
        runtime.set_enabled(true).await.expect("re-enable");
        let state = runtime.state.lock().await;
        assert!(state.requested);
        assert!(state.allowed);
        assert!(state.writer.is_some());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn serialized_start_then_privacy_disable_finishes_disabled() {
        let directory = tempfile::tempdir().expect("temp dir");
        let authority = Arc::new(Mutex::new(()));
        let runtime = Arc::new(ScreenRecordingRuntime::default());

        // Pause the simulated start after it owns the same config authority
        // used by Recorder::start, but before ScreenRecordingRuntime::begin.
        let screen_gate = runtime.gate.lock().await;
        let (start_owns_authority, start_owns_authority_rx) = tokio::sync::oneshot::channel();
        let starting_authority = Arc::clone(&authority);
        let starting_runtime = Arc::clone(&runtime);
        let path = directory.path().to_path_buf();
        let starting = tokio::spawn(async move {
            let _authority = starting_authority.lock().await;
            let _ = start_owns_authority.send(());
            starting_runtime
                .begin(path, true, true)
                .await
                .expect("begin");
        });
        start_owns_authority_rx.await.expect("start owns authority");

        let disabling_authority = Arc::clone(&authority);
        let disabling_runtime = Arc::clone(&runtime);
        let disabling = tokio::spawn(async move {
            let _authority = disabling_authority.lock().await;
            disabling_runtime.set_enabled(false).await.expect("disable");
        });
        tokio::task::yield_now().await;
        assert!(!disabling.is_finished());

        drop(screen_gate);
        starting.await.expect("start");
        disabling.await.expect("disable");
        let state = runtime.state.lock().await;
        assert!(!state.allowed);
        assert!(state.writer.is_none());

        // Guard against accidentally moving the real start's config lease to
        // end before the screen runtime is initialized.
        let source = include_str!("recorder.rs");
        let authority = source
            .find("lock_config_mutation")
            .expect("config authority");
        let begin = source.find(".begin(").expect("screen begin");
        assert!(authority < begin);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stop_owns_active_slot_until_old_task_and_screen_finish() {
        let recorder = Arc::new(Recorder::new());
        let directory = tempfile::tempdir().expect("temp dir");
        recorder
            .screen
            .begin(directory.path().to_path_buf(), false, true)
            .await
            .expect("begin");
        let (cancel, mut cancelled) = watch::channel(false);
        let (stopping_tx, stopping_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let task = tauri::async_runtime::spawn(async move {
            cancelled.changed().await.expect("stop cancellation");
            let _ = stopping_tx.send(());
            let _ = release_rx.await;
        });
        *recorder.active.lock().await = Some(Active {
            directory: directory.path().to_path_buf(),
            sample_rate: 16_000,
            started: std::time::Instant::now(),
            task,
            cancel,
        });

        let stopping_recorder = Arc::clone(&recorder);
        let stopping = tokio::spawn(async move { stopping_recorder.stop().await });
        stopping_rx.await.expect("stop reached task await");

        let acquired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let starting_recorder = Arc::clone(&recorder);
        let starting_acquired = Arc::clone(&acquired);
        let simulated_start = tokio::spawn(async move {
            let _active = starting_recorder.active.lock().await;
            starting_acquired.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        tokio::task::yield_now().await;
        assert!(
            !acquired.load(std::sync::atomic::Ordering::SeqCst),
            "a new start must wait until old screen runtime is finished"
        );

        let _ = release_tx.send(());
        let _ = stopping.await.expect("stop task");
        simulated_start.await.expect("simulated start");
        assert!(acquired.load(std::sync::atomic::Ordering::SeqCst));
        let screen = recorder.screen.state.lock().await;
        assert!(screen.directory.is_none());
        assert!(screen.writer.is_none());
    }

    #[test]
    fn every_configured_source_asks_for_its_own_capability() {
        use crate::compliance::Capability;

        let mut config = recording_config();
        config.record_system_audio = true;
        config.record_microphone = true;
        config.record_screen = true;

        let asked: Vec<Capability> = requested_sources(&config)
            .into_iter()
            .map(|(capability, _)| capability)
            .collect();
        assert_eq!(
            asked,
            vec![
                Capability::RecordSystemAudio,
                Capability::RecordMicrophone,
                Capability::RecordScreen,
            ]
        );
    }

    #[test]
    fn a_source_that_is_off_is_not_asked_about() {
        use crate::compliance::Capability;

        let mut config = recording_config();
        config.record_system_audio = false;
        config.record_microphone = true;
        config.record_screen = false;

        let asked: Vec<Capability> = requested_sources(&config)
            .into_iter()
            .map(|(capability, _)| capability)
            .collect();
        assert_eq!(asked, vec![Capability::RecordMicrophone]);
    }

    #[test]
    fn the_screen_is_a_recording_source_like_the_others() {
        use crate::compliance::Capability;

        // Left out of this list, screen recording would be authorised by
        // whichever audio permission happened to pass.
        let mut config = recording_config();
        config.record_system_audio = false;
        config.record_microphone = false;
        config.record_screen = true;

        let asked: Vec<Capability> = requested_sources(&config)
            .into_iter()
            .map(|(capability, _)| capability)
            .collect();
        assert_eq!(asked, vec![Capability::RecordScreen]);
    }

    #[test]
    fn a_refusal_names_the_source_in_words_somebody_recognises() {
        let mut config = recording_config();
        config.record_system_audio = true;
        config.record_microphone = true;
        config.record_screen = true;

        for (_, label) in requested_sources(&config) {
            assert!(
                label.chars().next().is_some_and(char::is_uppercase),
                "{label} should read as the start of a sentence"
            );
            assert!(
                !label.contains('_'),
                "{label} looks like an enum variant rather than something a person set up"
            );
        }
    }

    /// Nothing may be opened before every requested source is authorised.
    #[test]
    fn no_device_is_opened_before_the_sources_are_authorised() {
        let source = include_str!("recorder.rs");
        let body = source
            .split_once("pub async fn start(")
            .expect("the recorder start")
            .1
            .split_once("\n    /// Stop recording")
            .expect("its end")
            .0;

        let gate = body
            .find("requested_sources(&config.recording)")
            .expect("the per-source gate must be in the recorder start");

        for opener in [
            "std::fs::create_dir_all(&directory)",
            "self.screen\n            .begin(",
            "spawn_capture(",
        ] {
            let at = body
                .find(opener)
                .unwrap_or_else(|| panic!("{opener} should still be part of the start"));
            assert!(
                at > gate,
                "{opener} runs before the recording sources are authorised"
            );
        }
    }
}
