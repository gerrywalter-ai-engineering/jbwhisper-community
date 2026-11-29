//! Experimental: the live avatar for Practice and Training.
//!
//! The intelligence and the voices stay GPT-Live's. This module only carries
//! an agent's outgoing PCM — the bytes GPT-Live sent, never a speaker loopback —
//! to a separate window that moves a face in sync. Which face is the window's
//! business (the built-in photo puppet, Simli, or a self-hosted MuseTalk
//! worker); see `docs/live-avatar.md`.
//!
//! The avatar is always Agent 02, the answerer (Practice, or Training with
//! Agent 02 answering Agent 01). The window owns Agent 02's playback, so the
//! backend does not open its own Agent 02 speaker and the voice is never heard
//! twice. Agent 01 stays voice only.

pub mod camera;
pub mod cloud;
pub mod kaggle;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine as _;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};

use crate::config::{AppConfig, AvatarConfig, EnhanceParts};
use crate::error::{AppError, Result};
use crate::secrets::vault;
use crate::state::AppState;

/// Agent 02's voice: `{ "pcm": base64 PCM16 LE mono, "rate": 24000 }`.
pub const AUDIO_EVENT: &str = "avatar://audio";
/// The other side spoke while the avatar may still be talking.
pub const BARGE_EVENT: &str = "avatar://barge";
/// The other side is talking (a transcript arrived): look attentive.
pub const LISTENING_EVENT: &str = "avatar://listening";
/// The avatar was switched on or off.
pub const ACTIVE_EVENT: &str = "avatar://active";
/// The avatar preferences changed: the window reconnects with them.
pub const SETTINGS_EVENT: &str = "avatar://settings";
/// The experimental lip-sync enhancement changed. Never a reconnect: the
/// window tells its worker, which applies it from the next window.
pub const ENHANCE_EVENT: &str = "avatar://enhance";
/// Experimental own voice switched on or off (the window sends the voice
/// samples to its worker when on).
pub const OWN_VOICE_EVENT: &str = "avatar://own-voice";
/// Agent 02's answer text to speak in the person's own voice:
/// `{ "id": n, "lang": "de"|"en", "text": … }`.
pub const SAY_EVENT: &str = "avatar://say";
/// The opener clip: GPT-Live's own "Hmm", recorded silently at the start.
pub const OPENER_CLIP_EVENT: &str = "avatar://opener-clip";
/// Play the opener clip now: the question has just ended.
pub const OPENER_PLAY_EVENT: &str = "avatar://opener-play";
/// Stop speaking the current own-voice answer.
pub const SAY_CANCEL_EVENT: &str = "avatar://say-cancel";
/// Where the person's voice samples live: `<lang>.flac` (or `.wav`) and the
/// transcript `<lang>.txt`, one pair per language.
const VOICES_DIR: &str = "avatar/voices";

/// The own-voice switch (the setting, kept here for the live engine).
static OWN_VOICE: AtomicBool = AtomicBool::new(false);
/// The avatar window's worker reported its voice service ready.
static OWN_VOICE_READY: AtomicBool = AtomicBool::new(false);
/// Own-voice speech the window played, for the live engine (Agent 01 hears
/// Agent 02 through it).
static OWN_VOICE_TX: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>> =
    std::sync::Mutex::new(None);

/// The worker on this PC.
const LOCAL_WORKER: &str = "ws://127.0.0.1:8765";
/// Where the Kaggle starter leaves the running worker's tunnel address.
const KAGGLE_URL_FILE: &str = "avatar/kaggle-worker-url.txt";

/// The window's label, and its `?window=` route.
pub const WINDOW_LABEL: &str = "avatar";

/// Credential Manager target for the Simli key.
const SIMLI_KEY_TARGET: &str = "avatar/simli";
const SIMLI_API: &str = "https://api.simli.ai";
/// The face used when none is set: a public Simli face (version 3) chosen
/// for testing, checked with `GET /face/{id}` on 2026-11-20.
pub const SIMLI_DEFAULT_FACE: &str = "3dcb9c78-8822-4e6e-913f-b629c602524a";

/// A margin on top of the backend's echo hangover while the avatar plays, for
/// the moment between the window's last report and its audio really ending.
/// The window reports when its (video-synchronised) playback ends, see
/// [`voice_playing`]; this only covers the gap between reports.
pub const PROVIDER_LATENCY: Duration = Duration::from_millis(300);

/// The largest portrait the photo puppet will load.
const MAX_PHOTO_BYTES: u64 = 8 * 1024 * 1024;

static ACTIVE: AtomicBool = AtomicBool::new(false);

/// When the window's GPT-Live audio will have finished playing, as it last
/// reported. The window holds each answer's audio until its video shows, so
/// only the window knows when the voice is really over.
static VOICE_UNTIL: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

/// Whether the avatar window is still playing Agent 02's voice (held or
/// sounding), with `hangover` added for the output device and the room.
pub fn voice_playing(hangover: Duration) -> bool {
    let until = *VOICE_UNTIL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    until.is_some_and(|until| std::time::Instant::now() < until + hangover)
}

/// The window reports how much GPT-Live audio it still has to play.
#[tauri::command]
pub fn avatar_voice_remaining(ms: u32) {
    let now = std::time::Instant::now();
    let mut until = VOICE_UNTIL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *until = next_voice_until(*until, now, ms);
}

/// The voice's end after a report of `ms` still to play.
///
/// "Nothing left" never moves the end forward: GPT-Live streams silence
/// between answers and the window reports 0 for every chunk of it, ten times a
/// second. Each of those set the end to "now", so the voice counted as just
/// ended for good and the echo guard never let the interviewer through to a
/// listening GPT-Live (the avatar's direct route heard nothing, 2026-11-24).
fn next_voice_until(
    current: Option<std::time::Instant>,
    now: std::time::Instant,
    ms: u32,
) -> Option<std::time::Instant> {
    if ms == 0 {
        // Cut short (an interruption): the voice ends now; otherwise as it was.
        return current.map(|until| until.min(now));
    }
    Some(now + Duration::from_millis(u64::from(ms.min(60_000))))
}

#[cfg(test)]
mod voice_until_tests {
    use super::*;

    #[test]
    fn silence_reports_do_not_keep_the_voice_playing() {
        let now = std::time::Instant::now();
        let ended = now - Duration::from_secs(5);
        assert_eq!(next_voice_until(Some(ended), now, 0), Some(ended));
        assert_eq!(next_voice_until(None, now, 0), None);
        let later = now + Duration::from_secs(2);
        assert_eq!(
            next_voice_until(Some(later), now, 0),
            Some(now),
            "cut short: ends now"
        );
        assert_eq!(
            next_voice_until(None, now, 500),
            Some(now + Duration::from_millis(500))
        );
    }
}

/// Whether the avatar is the way Agent 02 is heard right now.
pub fn is_active() -> bool {
    ACTIVE.load(Ordering::SeqCst)
}

/// Whether the own voice is switched on (Live Avatar page), ready or not.
pub fn own_voice_on() -> bool {
    OWN_VOICE.load(Ordering::SeqCst) && !ON_KAGGLE.load(Ordering::SeqCst)
}

/// The avatar runs on Kaggle, where there is no own voice (GPT-Live speaks).
static ON_KAGGLE: AtomicBool = AtomicBool::new(false);

/// The avatar window is connected to its worker and shows video.
static WINDOW_CONNECTED: AtomicBool = AtomicBool::new(false);

/// Whether the avatar window is connected to its worker and shows video.
pub fn window_connected() -> bool {
    is_active() && WINDOW_CONNECTED.load(Ordering::SeqCst)
}

/// The window reports whether it is connected with video.
#[tauri::command]
pub fn avatar_window_state(connected: bool) {
    if WINDOW_CONNECTED.swap(connected, Ordering::SeqCst) != connected {
        tracing::info!(target: "live", connected, "avatar window");
    }
}

/// Start the audio-file test (it waits for the interview and the worker).
#[tauri::command]
pub fn run_avatar_audio_test(app: AppHandle) {
    crate::live::audio_test::start(&app);
}

/// Whether an answer handed over now is spoken in the person's own voice:
/// the avatar runs, the switch is on, and the worker's voice is ready.
/// Decided per answer, so the switch works live.
pub fn own_voice_active() -> bool {
    is_active() && own_voice_on() && OWN_VOICE_READY.load(Ordering::SeqCst)
}

/// The live engine's end of the own-voice speech (a new receiver replaces
/// the last one: one training at a time).
pub fn own_voice_receiver() -> tokio::sync::mpsc::UnboundedReceiver<Vec<u8>> {
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    *OWN_VOICE_TX
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sender);
    receiver
}

/// Hand an answer (or more of it) to the window, to speak in the own voice.
pub fn say(app: &AppHandle, id: u64, lang: &str, text: &str) {
    let payload = serde_json::json!({ "id": id, "lang": lang, "text": text });
    let _ = app.emit_to(WINDOW_LABEL, SAY_EVENT, payload);
}

/// Hand the window the opener clip (PCM16 at `rate`).
pub fn set_opener(app: &AppHandle, pcm16: &[u8], rate: u32) {
    let payload = serde_json::json!({
        "pcm": base64::engine::general_purpose::STANDARD.encode(pcm16),
        "rate": rate,
    });
    let _ = app.emit_to(WINDOW_LABEL, OPENER_CLIP_EVENT, payload);
}

/// The question has ended: the window says the opener at once.
pub fn play_opener(app: &AppHandle) {
    let _ = app.emit_to(WINDOW_LABEL, OPENER_PLAY_EVENT, ());
}

/// Stop the own-voice answer that is being spoken.
pub fn say_cancel(app: &AppHandle) {
    let _ = app.emit_to(WINDOW_LABEL, SAY_CANCEL_EVENT, ());
}

/// Hand one chunk of Agent 02's voice to the window. Cheap when off.
pub fn send_audio(app: &AppHandle, pcm16: &[u8], rate: u32) {
    if !is_active() {
        return;
    }
    let payload = serde_json::json!({
        "pcm": base64::engine::general_purpose::STANDARD.encode(pcm16),
        "rate": rate,
    });
    let _ = app.emit_to(WINDOW_LABEL, AUDIO_EVENT, payload);
}

/// The interviewer (a person on system audio, or Agent 01 in Training) is
/// speaking. `barge` when Agent 02's voice may still be queued in the window,
/// so it stops talking over them.
pub fn other_side_speaking(app: &AppHandle, barge: bool) {
    if !is_active() {
        return;
    }
    let _ = app.emit_to(WINDOW_LABEL, LISTENING_EVENT, ());
    if barge {
        let _ = app.emit_to(WINDOW_LABEL, BARGE_EVENT, ());
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvatarStatus {
    pub active: bool,
    /// Where the MuseTalk worker is, for the host chosen; `None` while a
    /// Kaggle worker has not reported an address (it is not running).
    pub musetalk_url: Option<String>,
    pub settings: AvatarConfig,
    pub simli_key_stored: bool,
}

fn simli_key() -> Option<String> {
    vault::read_at(&vault::namespaced(SIMLI_KEY_TARGET))
        .ok()
        .flatten()
        .filter(|key| !key.trim().is_empty())
}

/// The MuseTalk worker's address for the chosen host.
fn musetalk_url(state: &AppState, settings: &AvatarConfig) -> Option<String> {
    use crate::config::MusetalkHost;
    let url = match settings.musetalk_host {
        MusetalkHost::Local => LOCAL_WORKER.to_owned(),
        MusetalkHost::Colab | MusetalkHost::Custom => settings.worker_url.trim().to_owned(),
        MusetalkHost::Kaggle => std::fs::read_to_string(state.paths.data_dir.join(KAGGLE_URL_FILE))
            .unwrap_or_default()
            .trim()
            .to_owned(),
    };
    (url.starts_with("ws://") || url.starts_with("wss://")).then_some(url)
}

pub(crate) async fn status(state: &AppState) -> AvatarStatus {
    let settings = state.config().await.live.avatar;
    AvatarStatus {
        active: is_active(),
        musetalk_url: musetalk_url(state, &settings),
        settings,
        simli_key_stored: simli_key().is_some(),
    }
}

/// Tell every window the avatar settings or the worker address changed (the
/// avatar window reconnects, the preferences show the new address).
pub(crate) async fn announce_settings(app: &AppHandle) {
    let state = app.state::<AppState>();
    let status = status(&state).await;
    let _ = app.emit(SETTINGS_EVENT, &status);
}

/// MuseTalk on Kaggle: JBWhisper runs the worker itself, and the avatar window
/// stays open (idle face, also on the system camera) whenever it is connected,
/// not only during an interview.
pub(crate) fn kaggle_mode(settings: &AvatarConfig) -> bool {
    settings.provider == crate::config::AvatarProvider::Worker
        && settings.musetalk_host == crate::config::MusetalkHost::Kaggle
}

/// Open the avatar window, or bring it forward.
pub(crate) fn show_window(app: &AppHandle) -> Result<()> {
    if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
        let _ = window.show();
        let _ = window.set_focus();
        return Ok(());
    }
    WebviewWindowBuilder::new(
        app,
        WINDOW_LABEL,
        WebviewUrl::App(format!("index.html?window={WINDOW_LABEL}").into()),
    )
    .title("JBWhisper – Live Avatar (experimental)")
    .inner_size(520.0, 640.0)
    .min_inner_size(320.0, 400.0)
    .resizable(true)
    .always_on_top(true)
    .build()
    .map(|_| ())
    .map_err(|error| AppError::internal(format!("could not open the avatar window: {error}")))
}

fn hide_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
        let _ = window.destroy();
    }
}

/// The camera media source shipped with the app (installer resources), or the
/// build output when running from the source tree.
fn bundled_camera_dll(app: &AppHandle) -> Option<std::path::PathBuf> {
    let name = format!("avatar-camera/{}", camera::DLL_NAME);
    app.path()
        .resource_dir()
        .ok()
        .map(|dir| dir.join(&name))
        .filter(|path| path.exists())
        .or_else(|| {
            Some(
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("resources")
                    .join(&name),
            )
        })
}

/// At launch. MuseTalk on Kaggle: start (or pick up) the worker and open the
/// avatar window, which shows the worker's state and then the idle face.
/// Camera wanted: register it with Windows right away (no prompt), so apps
/// list "JBWhisper Avatar" before the avatar starts. It shows a waiting card
/// until frames come, and disappears when JBWhisper exits.
pub fn start_at_launch(app: &AppHandle) {
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = handle.state::<AppState>();
        let settings = state.config().await.live.avatar;
        OWN_VOICE.store(settings.own_voice, Ordering::SeqCst);
        ON_KAGGLE.store(kaggle_mode(&settings), Ordering::SeqCst);
        // Own cloud GPU: started with JBWhisper (it rests stopped meanwhile).
        if cloud::cloud_mode(&settings) {
            cloud::ensure_started(&handle);
        }
        // MuseTalk on Kaggle: start the worker and show its window right away;
        // the window shows the worker's state until the face is connected.
        if kaggle_mode(&settings) {
            // Community Edition, avatar not set up yet: the avatar window
            // opens with the step-by-step guide, and no GPU is started.
            if crate::edition::COMMUNITY && !kaggle::setup_complete(&state.paths.data_dir) {
                if let Err(error) = show_window(&handle) {
                    tracing::warn!(target: "live", %error, "avatar guide window did not open at launch");
                }
                return;
            }
            kaggle::ensure_started(&handle);
            if let Err(error) = show_window(&handle) {
                tracing::warn!(target: "live", %error, "avatar window did not open at launch");
            }
        }
        if !settings.camera {
            return;
        }
        let dll = bundled_camera_dll(&handle);
        match tauri::async_runtime::spawn_blocking(move || camera::start_if_installed(dll)).await {
            Ok(Ok(Some(_))) => {}
            Ok(Ok(None)) => {
                tracing::info!(target: "live", "avatar camera waits for the avatar (setup or update pending)")
            }
            Ok(Err(error)) => {
                tracing::warn!(target: "live", %error, "avatar camera did not start at launch")
            }
            Err(error) => tracing::warn!(target: "live", %error, "avatar camera start task failed"),
        }
    });
}

#[tauri::command]
pub async fn avatar_camera_status() -> Result<camera::CameraStatus> {
    Ok(camera::status())
}

/// Turn the "JBWhisper Avatar" system camera on or off (and remember it).
#[tauri::command]
pub async fn set_avatar_camera(
    app: AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<camera::CameraStatus> {
    crate::ipc::require_signed_in(&state).await?;
    // Community Edition: the system camera comes with JBWhisper Pro.
    if crate::edition::COMMUNITY && enabled {
        return Err(crate::edition::denied());
    }
    state
        .update_config(move |config: &mut AppConfig| config.live.avatar.camera = enabled)
        .await?;
    if !enabled {
        return Ok(camera::stop());
    }
    let dll = bundled_camera_dll(&app);
    // Registration may wait on an administrator prompt: off the async runtime.
    tauri::async_runtime::spawn_blocking(move || camera::start(dll))
        .await
        .map_err(|error| AppError::internal(format!("camera start: {error}")))?
}

/// One frame the avatar window shows, as JPEG bytes (raw IPC body).
#[tauri::command]
pub fn avatar_camera_frame(request: tauri::ipc::Request<'_>) -> Result<()> {
    if let tauri::ipc::InvokeBody::Raw(bytes) = request.body() {
        camera::submit(bytes.clone());
    }
    Ok(())
}

#[tauri::command]
pub async fn avatar_status(state: State<'_, AppState>) -> Result<AvatarStatus> {
    Ok(status(&state).await)
}

/// Switch the avatar on for `subject` (opening its window) or off (closing it).
///
/// Set before the interview or training starts, so the first answer already
/// goes to the avatar. Also from the window's own close.
#[tauri::command]
pub async fn set_avatar_active(
    app: AppHandle,
    state: State<'_, AppState>,
    active: bool,
) -> Result<AvatarStatus> {
    crate::ipc::require_signed_in(&state).await?;
    // Community Edition: the live avatar runs on the person's own Kaggle GPU only.
    if active && crate::edition::COMMUNITY && !crate::edition::kaggle_ready() {
        return Err(AppError::validation(
            "Add your own Kaggle API token under Live avatar first: the avatar runs on your free Kaggle GPU.",
        ));
    }
    let was = ACTIVE.swap(active, Ordering::SeqCst);
    if active {
        show_window(&app)?;
        // The system camera comes up with the avatar when it is wanted, and
        // stays registered until JBWhisper exits, so a call keeps its device.
        if state.config().await.live.avatar.camera && !camera::status().running {
            let dll = bundled_camera_dll(&app);
            tauri::async_runtime::spawn_blocking(move || {
                if let Err(error) = camera::start(dll) {
                    tracing::warn!(target: "live", %error, "avatar camera did not start");
                }
            });
        }
    } else if !kaggle_mode(&state.config().await.live.avatar) {
        hide_window(&app);
    }
    if was != active {
        tracing::info!(target: "live", active, "live avatar switched");
        // The interview loop opens its speaker once, at start; a running
        // Agent 02 picks the change up on its next restart. Say so in the log
        // rather than restarting a paid session behind somebody's back.
        if state.conversation.is_running().await || state.live.duplex_running() {
            tracing::info!(target: "live", "avatar change applies when the agents next start");
        }
    }
    let status = status(&state).await;
    let _ = app.emit(ACTIVE_EVENT, &status);
    Ok(status)
}

/// The person closed the avatar window: switch the avatar off and close it,
/// also in the Kaggle mode where the window otherwise stays open in idle.
#[tauri::command]
pub async fn close_avatar_window(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    ACTIVE.store(false, Ordering::SeqCst);
    hide_window(&app);
    let status = status(&state).await;
    let _ = app.emit(ACTIVE_EVENT, &status);
    Ok(())
}

#[tauri::command]
pub async fn set_avatar_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    settings: AvatarConfig,
) -> Result<AvatarStatus> {
    crate::ipc::require_signed_in(&state).await?;
    // Community Edition: MuseTalk on the person's own Kaggle notebook, nothing else.
    let mut settings = settings;
    if crate::edition::COMMUNITY {
        settings.provider = crate::config::AvatarProvider::Worker;
        settings.musetalk_host = crate::config::MusetalkHost::Kaggle;
        settings.cloud_relay = String::new();
        settings.cloud_instance = String::new();
    }
    let current = state.config().await.live.avatar;
    let worker = settings.worker_url.trim();
    if !worker.is_empty() && !(worker.starts_with("ws://") || worker.starts_with("wss://")) {
        return Err(AppError::validation(
            "The worker URL must start with ws:// or wss://",
        ));
    }
    let settings = AvatarConfig {
        worker_url: worker.to_owned(),
        simli_face_id: settings.simli_face_id.trim().to_owned(),
        musetalk_avatar_id: {
            let id = settings.musetalk_avatar_id.trim();
            if id.is_empty() {
                "me".to_owned()
            } else {
                id.to_owned()
            }
        },
        kaggle_kernel: settings.kaggle_kernel.trim().to_owned(),
        worker_delay_ms: settings.worker_delay_ms.min(5_000),
        // The enhancement has its own live switch: a form saved with an older
        // copy of it never turns it back.
        enhance: current.enhance,
        enhance_parts: current.enhance_parts,
        own_voice: current.own_voice,
        cloud_relay: if settings.cloud_relay.trim().is_empty() {
            current.cloud_relay.clone()
        } else {
            settings.cloud_relay.trim().to_owned()
        },
        // The Live Avatar page does not carry the instance: kept, so saving
        // there never drops (and stops) the cloud GPU.
        cloud_instance: if settings.cloud_instance.trim().is_empty() {
            current.cloud_instance.clone()
        } else {
            settings.cloud_instance.trim().to_owned()
        },
        ..settings
    };
    // A face ID that Simli would refuse is caught here, with Simli's reason,
    // rather than as a session that never starts.
    if settings.provider == crate::config::AvatarProvider::Simli
        && !settings.simli_face_id.is_empty()
    {
        if let Some(key) = simli_key() {
            check_simli_face(&key, &settings.simli_face_id).await?;
        }
    }
    // Kaggle and the own cloud GPU exclude each other: leaving one stops it.
    ON_KAGGLE.store(kaggle_mode(&settings), Ordering::SeqCst);
    let was_kaggle = kaggle_mode(&current);
    let was_cloud = cloud::cloud_mode(&current);
    let now_cloud = cloud::cloud_mode(&settings);
    let now_kaggle = kaggle_mode(&settings);
    state
        .update_config(move |config: &mut AppConfig| config.live.avatar = settings)
        .await?;
    if was_kaggle && !now_kaggle {
        kaggle::stop_worker(&state.paths.data_dir).await;
        kaggle::spawn_stop_helper(&state.paths.data_dir);
    }
    if was_cloud && !now_cloud {
        cloud::stop(&current).await;
    }
    if now_cloud {
        cloud::ensure_started(&app);
    }
    let status = status(&state).await;
    let _ = app.emit(SETTINGS_EVENT, &status);
    if kaggle_mode(&status.settings) {
        kaggle::ensure_started(&app);
        let _ = show_window(&app);
    }
    Ok(status)
}

/// Switch the MuseTalk lip-sync enhancement on or off, or change
/// its parts. Saved, and sent to the avatar window, which passes it to its
/// worker without reconnecting (the voice is never touched).
#[tauri::command]
pub async fn set_avatar_enhance(
    app: AppHandle,
    state: State<'_, AppState>,
    enhance: bool,
    parts: EnhanceParts,
) -> Result<AvatarStatus> {
    crate::ipc::require_signed_in(&state).await?;
    // Community Edition: the enhancement comes with JBWhisper Pro.
    let enhance = enhance && !crate::edition::COMMUNITY;
    state
        .update_config(move |config: &mut AppConfig| {
            config.live.avatar.enhance = enhance;
            config.live.avatar.enhance_parts = parts;
        })
        .await?;
    let status = status(&state).await;
    tracing::info!(target: "live", enhance, ?parts, "avatar enhancement changed");
    let _ = app.emit(ENHANCE_EVENT, &status);
    Ok(status)
}

/// Experimental: speak Agent 02's answers in the person's own voice. Live: it
/// counts from the next answer.
#[tauri::command]
pub async fn set_avatar_own_voice(
    app: AppHandle,
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<AvatarStatus> {
    crate::ipc::require_signed_in(&state).await?;
    state
        .update_config(move |config: &mut AppConfig| config.live.avatar.own_voice = enabled)
        .await?;
    OWN_VOICE.store(enabled, Ordering::SeqCst);
    tracing::info!(target: "live", enabled, "own voice switched");
    let status = status(&state).await;
    let _ = app.emit(OWN_VOICE_EVENT, &status);
    Ok(status)
}

/// One voice sample of the person, for the worker.
#[derive(Debug, Clone, Serialize)]
pub struct VoiceSample {
    pub lang: String,
    /// What is said in the sample, word for word.
    pub text: String,
    /// The recording (flac or wav), base64.
    pub audio: String,
}

/// The person's voice samples (only their own recordings).
#[tauri::command]
pub async fn avatar_voice_samples(state: State<'_, AppState>) -> Result<Vec<VoiceSample>> {
    Ok(voice_samples(&state.paths.data_dir.join(VOICES_DIR)))
}

fn voice_samples(dir: &std::path::Path) -> Vec<VoiceSample> {
    let mut samples = Vec::new();
    for lang in ["de", "en"] {
        let text = std::fs::read_to_string(dir.join(format!("{lang}.txt"))).unwrap_or_default();
        let audio = ["flac", "wav"]
            .iter()
            .find_map(|extension| std::fs::read(dir.join(format!("{lang}.{extension}"))).ok());
        if let (false, Some(audio)) = (text.trim().is_empty(), audio) {
            samples.push(VoiceSample {
                lang: lang.to_owned(),
                text: text.trim().to_owned(),
                audio: base64::engine::general_purpose::STANDARD.encode(audio),
            });
        }
    }
    samples
}

/// The window reports whether its worker's voice is ready.
#[tauri::command]
pub fn avatar_own_voice_ready(ready: bool, state: Option<String>, detail: Option<String>) {
    static LAST: std::sync::Mutex<(String, String)> =
        std::sync::Mutex::new((String::new(), String::new()));
    if OWN_VOICE_READY.swap(ready, Ordering::SeqCst) != ready {
        tracing::info!(target: "live", ready, "own voice ready");
    }
    // Each new state once, with its reason: "error" with the worker's words,
    // so a failure on Kaggle is told apart from warming up.
    let now = (state.unwrap_or_default(), detail.unwrap_or_default());
    let mut last = LAST
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if now.0 != last.0 || now.1 != last.1 {
        if now.0 == "error" {
            tracing::warn!(target: "live", detail = %now.1, "own voice error");
        } else if !now.0.is_empty() {
            tracing::info!(target: "live", state = %now.0, detail = %now.1, "own voice state");
        }
        *last = now;
    }
}

/// Own-voice speech the window received (PCM16 LE mono 24 kHz, raw body).
#[tauri::command]
pub fn avatar_own_voice_audio(request: tauri::ipc::Request<'_>) -> Result<()> {
    if let tauri::ipc::InvokeBody::Raw(bytes) = request.body() {
        if let Some(sender) = OWN_VOICE_TX
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            let _ = sender.send(bytes.clone());
        }
    }
    Ok(())
}

/// Store (or, with an empty key, remove) the person's own Simli key.
#[tauri::command]
pub async fn set_avatar_simli_key(state: State<'_, AppState>, key: String) -> Result<AvatarStatus> {
    crate::ipc::require_signed_in(&state).await?;
    let target = vault::namespaced(SIMLI_KEY_TARGET);
    let key = key.trim();
    if key.is_empty() {
        vault::remove_at(&target)?;
    } else {
        vault::store_at(&target, key)?;
    }
    Ok(status(&state).await)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SimliSession {
    pub session_token: String,
    pub ice_servers: serde_json::Value,
}

/// A Simli session token and ICE servers. The key stays in Rust; only the
/// short-lived token reaches the window.
#[tauri::command]
pub async fn avatar_simli_session(state: State<'_, AppState>) -> Result<SimliSession> {
    crate::ipc::require_signed_in(&state).await?;
    let key = simli_key().ok_or_else(|| {
        AppError::validation("Add your Simli API key in the avatar settings first")
    })?;
    let face = {
        let configured = state.config().await.live.avatar.simli_face_id;
        if configured.is_empty() {
            SIMLI_DEFAULT_FACE.to_owned()
        } else {
            configured
        }
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|error| AppError::internal(format!("http client: {error}")))?;
    let token = client
        .post(format!("{SIMLI_API}/compose/token"))
        .header("x-simli-api-key", &key)
        .json(&serde_json::json!({
            "faceId": face,
            "handleSilence": true,
            // Free plans are measured in minutes: short sessions, quick idle end.
            "maxSessionLength": 600,
            "maxIdleTime": 120,
        }))
        .send()
        .await
        .map_err(|error| AppError::internal(format!("Simli did not answer: {error}")))?;
    if !token.status().is_success() {
        let code = token.status();
        let body = token.text().await.unwrap_or_default();
        let body: String = body.chars().take(300).collect();
        return Err(AppError::validation(format!(
            "Simli refused the session ({code}): {body}"
        )));
    }
    let token: serde_json::Value = token
        .json()
        .await
        .map_err(|error| AppError::internal(format!("Simli answered oddly: {error}")))?;
    let session_token = token
        .get("session_token")
        .and_then(|value| value.as_str())
        .ok_or_else(|| AppError::internal("Simli sent no session token"))?
        .to_owned();
    let ice_servers = match client
        .get(format!("{SIMLI_API}/compose/ice"))
        .header("x-simli-api-key", &key)
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => {
            response.json().await.unwrap_or_else(|_| default_ice())
        }
        _ => default_ice(),
    };
    Ok(SimliSession {
        session_token,
        ice_servers,
    })
}

/// Whether this key may use the face: Simli's `GET /face/{id}` (the face is
/// the account's own, or public). Network trouble is not a reason to refuse
/// the setting; only Simli saying no is.
async fn check_simli_face(key: &str, face: &str) -> Result<()> {
    let valid_uuid = face.len() == 36 && face.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    if !valid_uuid {
        return Err(AppError::validation(
            "A Simli face ID looks like 3dcb9c78-8822-4e6e-913f-b629c602524a",
        ));
    }
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
    else {
        return Ok(());
    };
    let Ok(response) = client
        .get(format!("{SIMLI_API}/face/{face}"))
        .header("x-simli-api-key", key)
        .send()
        .await
    else {
        return Ok(());
    };
    match response.status().as_u16() {
        200 => Ok(()),
        403 => Err(AppError::validation(
            "This Simli face is not yours and is not public",
        )),
        404 => Err(AppError::validation("Simli has no face with this ID")),
        _ => Ok(()),
    }
}

fn default_ice() -> serde_json::Value {
    serde_json::json!([{ "urls": ["stun:stun.l.google.com:19302"] }])
}

/// The photo puppet's portrait as a data URL, or `None` without one.
#[tauri::command]
pub async fn avatar_photo(state: State<'_, AppState>) -> Result<Option<String>> {
    let Some(path) = state.config().await.live.avatar.photo_path else {
        return Ok(None);
    };
    photo_data_url(std::path::Path::new(&path)).map(Some)
}

fn photo_data_url(path: &std::path::Path) -> Result<String> {
    let mime = match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        _ => {
            return Err(AppError::validation(
                "The portrait must be a JPG, PNG or WebP image",
            ))
        }
    };
    let size = std::fs::metadata(path)
        .map_err(|error| AppError::io(path, error))?
        .len();
    if size > MAX_PHOTO_BYTES {
        return Err(AppError::validation("The portrait is larger than 8 MB"));
    }
    let bytes = std::fs::read(path).map_err(|error| AppError::io(path, error))?;
    Ok(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_while_off() {
        ACTIVE.store(false, Ordering::SeqCst);
        assert!(!is_active());
    }

    #[test]
    fn the_window_says_when_the_voice_is_over() {
        avatar_voice_remaining(500);
        assert!(voice_playing(Duration::ZERO));
        avatar_voice_remaining(0);
        assert!(!voice_playing(Duration::ZERO));
        assert!(
            voice_playing(Duration::from_millis(200)),
            "the hangover still counts"
        );
    }

    #[test]
    fn portrait_must_be_an_image() {
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("notes.txt");
        std::fs::write(&text, "hello").unwrap();
        assert!(photo_data_url(&text).is_err());

        let png = dir.path().join("me.png");
        std::fs::write(&png, [0x89, b'P', b'N', b'G']).unwrap();
        let url = photo_data_url(&png).unwrap();
        assert!(url.starts_with("data:image/png;base64,"));
    }

    #[test]
    fn a_malformed_face_id_is_refused_before_asking_simli() {
        let refused = tauri::async_runtime::block_on(check_simli_face("key", "not-a-face"));
        assert!(refused.is_err());
    }

    #[test]
    fn the_old_worker_name_still_loads() {
        let settings: AvatarConfig = toml::from_str("provider = \"worker\"").unwrap();
        assert_eq!(settings.provider, crate::config::AvatarProvider::Worker);
        let saved = toml::to_string(&settings).unwrap();
        assert!(saved.contains("provider = \"musetalk\""), "{saved}");
        assert_eq!(settings.musetalk_host, crate::config::MusetalkHost::Kaggle);
    }

    #[test]
    fn the_test_face_is_the_default() {
        assert_eq!(AvatarConfig::default().simli_face_id, SIMLI_DEFAULT_FACE);
    }

    #[test]
    fn defaults_are_free_and_local() {
        let settings = AvatarConfig::default();
        // The offline photo until somebody chooses; MuseTalk on the free
        // Kaggle GPU with the avatar "me" when they do.
        assert_eq!(settings.provider, crate::config::AvatarProvider::Photo);
        assert_eq!(settings.musetalk_host, crate::config::MusetalkHost::Kaggle);
        assert_eq!(settings.musetalk_avatar_id, "me");
    }

    #[test]
    fn own_voice_is_off_by_default_and_uses_only_the_persons_samples() {
        assert!(
            !AvatarConfig::default().own_voice,
            "experimental: off by default"
        );
        let dir = std::env::temp_dir().join(format!("jbw-voices-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(voice_samples(&dir).is_empty(), "no recordings, no voice");
        std::fs::write(dir.join("de.flac"), b"fLaC-test").unwrap();
        assert!(
            voice_samples(&dir).is_empty(),
            "a recording without its transcript is not used"
        );
        std::fs::write(dir.join("de.txt"), "  Guten Tag.  ").unwrap();
        std::fs::write(dir.join("en.wav"), b"RIFF-test").unwrap();
        std::fs::write(dir.join("en.txt"), "Hello.").unwrap();
        let samples = voice_samples(&dir);
        assert_eq!(
            samples.iter().map(|s| s.lang.as_str()).collect::<Vec<_>>(),
            ["de", "en"]
        );
        assert_eq!(samples[0].text, "Guten Tag.");
        let _ = std::fs::remove_dir_all(&dir);
        // Not active until switched on and the worker's voice is ready.
        assert!(!own_voice_active());
    }

    #[test]
    fn the_enhancement_is_off_until_switched_on_and_old_settings_still_load() {
        let settings = AvatarConfig::default();
        assert!(!settings.enhance, "experimental: off by default");
        assert_eq!(
            settings.enhance_parts,
            EnhanceParts {
                sharp: false,
                detail: true,
                crisp: true,
                smooth: false
            }
        );
        // Settings saved before the enhancement existed.
        let old: AvatarConfig =
            toml::from_str("provider = \"musetalk\"\nmusetalk_avatar_id = \"MyAvatar\"\n").unwrap();
        assert!(!old.enhance);
        assert_eq!(old.enhance_parts, EnhanceParts::default());
        assert_eq!(old.musetalk_avatar_id, "MyAvatar");
        // A partial parts table keeps the other defaults.
        let partial: AvatarConfig =
            toml::from_str("enhance = true\n[enhance_parts]\nsmooth = true\n").unwrap();
        assert!(partial.enhance);
        assert_eq!(
            partial.enhance_parts,
            EnhanceParts {
                sharp: false,
                detail: true,
                crisp: true,
                smooth: true
            }
        );
        // The window reads the setting from the status (camelCase is not used
        // inside settings: they keep the config's names).
        let json = serde_json::to_value(&partial).unwrap();
        assert_eq!(json["enhance"], true);
        assert_eq!(json["enhance_parts"]["smooth"], true);
    }
}
