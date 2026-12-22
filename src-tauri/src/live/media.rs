//! GPT-Live over WebRTC: the window carries the media, Rust keeps control.
//!
//! ```text
//!  engine ── media::connect(role, spec) ──► live-media-open ──► window
//!                                                                │ RTCPeerConnection
//!  live_webrtc_offer(role, sdp) ◄────────────────────────────────┘ (audio + video transceiver)
//!     │ POST …/live/sessions {session, transport:{type:"webrtc", sdp}}
//!     ▼
//!  { session.id, transport.sdp } ──► window: setRemoteDescription(answer)
//!     │
//!     └─► sideband wss://…/live/sessions/{id}/attach ──► today's engine, unchanged
//!
//!  engine audio up   ──► live-pcm-in (20 ms PCM16) ──► window's audio track
//!  window output tap ──► live_output_pcm ──► LiveEvent::OutputAudio, as on the socket
//! ```
//!
//! The engine never learns which transport it got: [`connect`] hands back the
//! same [`LiveSession`] and event stream either way. The WebSocket stays the
//! fallback for any WebRTC failure (no window answer, a refused offer, a peer
//! connection that fails), logged and remembered per role for the rest of the
//! run, so one broken bridge costs one delay rather than one per reconnect.
//!
//! The renderer never sees a key or a token: it hands over SDP and gets SDP
//! back. Every video start is checked here first ([`live_video_state`]).
//!
//! Community Edition: there is no gateway. The create request and the
//! sideband go straight to `https://api.openai.com/v1/live/sessions` with the
//! person's own OpenAI key from Windows Credential Manager, and video exists
//! only in Practice (see [`crate::edition::live_video`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Emitter as _, Manager as _};
use tokio::sync::{mpsc, oneshot};

use crate::compliance::{Capability, InterviewAuthorization, InterviewMode};
use crate::config::{LiveTransport, Provider, SpeechEagerness};
use crate::error::{AppError, Result};
use crate::live::protocol::{self, AppendKind, LiveEvent, SessionSpec, Standby, WebRtcAnswer};
use crate::live::session::{LiveAppender, LiveSession, MediaUplink};
use crate::state::AppState;

pub const MEDIA_OPEN_EVENT: &str = "live-media-open";
pub const PCM_IN_EVENT: &str = "live-pcm-in";
pub const MEDIA_CLOSE_EVENT: &str = "live-media-close";
pub const VIDEO_REVOKE_EVENT: &str = "live-video-revoke";

/// How long the window has to answer `live-media-open` with an offer, and
/// the offer to be exchanged. Past it the role falls back to the WebSocket.
const OFFER_TIMEOUT: Duration = Duration::from_secs(12);
/// The create request itself (inside the offer timeout).
const CREATE_TIMEOUT: Duration = Duration::from_secs(10);
/// 20 ms of 24 kHz mono PCM16: the chunk the window's worklet expects.
pub const PCM_CHUNK_BYTES: usize = 960;

/// One GPT-Live session, named the way the window knows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LiveRole {
    /// The interview answerer in Verified/Restricted Live (Pro; never shown
    /// video here).
    Interview,
    /// The training interviewer.
    Agent01,
    /// The training answerer, and the answerer in Practice.
    Agent02,
    /// The avatar's spare answering session.
    Spare,
}

impl LiveRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Interview => "interview",
            Self::Agent01 => "agent01",
            Self::Agent02 => "agent02",
            Self::Spare => "spare",
        }
    }

    /// Standby (wait for speech, back to standby when idle) for the sessions
    /// that sit quiet most of the time: the spare, and the live answerer
    /// between questions. Agent 01 and Agent 02 talk to each other at a pace
    /// a wake-up delay would break.
    pub const fn uses_standby(self) -> bool {
        matches!(self, Self::Interview | Self::Spare)
    }
}

/// What a video track shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoSource {
    Camera,
    Window,
    Screen,
    /// JBWhisper's whiteboard (or another app-drawn canvas).
    Canvas,
}

impl VideoSource {
    pub const ALL: [Self; 4] = [Self::Camera, Self::Window, Self::Screen, Self::Canvas];

    /// For the sentence GPT-Live is told when sharing starts or stops.
    pub const fn spoken(self) -> &'static str {
        match self {
            Self::Camera => "their camera",
            Self::Window => "a window",
            Self::Screen => "their screen",
            Self::Canvas => "the whiteboard",
        }
    }

    const fn is_screen_capture(self) -> bool {
        matches!(self, Self::Window | Self::Screen)
    }
}

// ---------------------------------------------------------------------------
// Payloads (the fixed contract with the window, spec 01)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaOpen {
    pub role: LiveRole,
    /// Always `"pcm"`: the audio GPT-Live hears comes from Rust as
    /// `live-pcm-in`, never from a microphone the window opens itself.
    pub input_device: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_device: Option<String>,
    pub play_output: bool,
    pub tap_output: bool,
    pub video_allowed: Vec<VideoSource>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PcmIn {
    pub role: LiveRole,
    pub pcm: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaClose {
    pub role: LiveRole,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoRevoke {
    pub role: LiveRole,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OfferAnswer {
    pub session_id: String,
    pub sdp_answer: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoDecision {
    pub allowed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl VideoDecision {
    fn allow() -> Self {
        Self {
            allowed: true,
            reason: None,
        }
    }

    fn deny(reason: &str) -> Self {
        Self {
            allowed: false,
            reason: Some(reason.to_owned()),
        }
    }
}

/// The window's report on its peer connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaState {
    Connected,
    Failed,
    Closed,
}

/// Telemetry for one role's session.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleTelemetry {
    pub role: LiveRole,
    pub transport: &'static str,
    pub session_id: Option<String>,
    /// The reply timing the server reported back, when it did.
    pub speech_eagerness: Option<&'static str>,
    pub video_source: Option<VideoSource>,
    /// Seconds with a live video track, this run.
    pub video_seconds: u64,
    /// WebRTC failed for this role; it runs on the WebSocket until restart.
    pub fell_back: bool,
}

// ---------------------------------------------------------------------------
// Per-role state
// ---------------------------------------------------------------------------

/// Active video time for one role.
#[derive(Debug, Default)]
pub struct VideoMeter {
    active: Option<(VideoSource, Instant)>,
    total: Duration,
}

impl VideoMeter {
    /// Start (or switch source). Switching keeps counting without a gap.
    pub fn start(&mut self, source: VideoSource, now: Instant) {
        match self.active {
            Some((_, since)) => self.active = Some((source, since)),
            None => self.active = Some((source, now)),
        }
    }

    /// Stop; the source that was active, if any.
    pub fn stop(&mut self, now: Instant) -> Option<VideoSource> {
        let (source, since) = self.active.take()?;
        self.total += now.saturating_duration_since(since);
        Some(source)
    }

    pub fn source(&self) -> Option<VideoSource> {
        self.active.map(|(source, _)| source)
    }

    pub fn seconds(&self, now: Instant) -> u64 {
        let running = self
            .active
            .map_or(Duration::ZERO, |(_, since)| now.saturating_duration_since(since));
        (self.total + running).as_secs()
    }
}

struct Pending {
    spec: SessionSpec,
    base_url: String,
    api_key: String,
    reply: oneshot::Sender<Result<WebRtcAnswer>>,
}

#[derive(Default)]
struct RoleState {
    pending: Option<Pending>,
    inject: Option<mpsc::UnboundedSender<LiveEvent>>,
    appender: Option<LiveAppender>,
    session_id: Option<String>,
    transport: Option<LiveTransport>,
    eagerness: Option<SpeechEagerness>,
    video: VideoMeter,
    webrtc_failed: bool,
}

/// Everything the WebRTC bridge knows, per role.
#[derive(Default)]
pub struct MediaBroker {
    roles: Mutex<HashMap<LiveRole, RoleState>>,
}

impl std::fmt::Debug for MediaBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaBroker").finish_non_exhaustive()
    }
}

impl MediaBroker {
    fn with<T>(&self, role: LiveRole, f: impl FnOnce(&mut RoleState) -> T) -> T {
        let mut roles = self.roles.lock().unwrap_or_else(PoisonError::into_inner);
        f(roles.entry(role).or_default())
    }

    pub fn telemetry(&self) -> Vec<RoleTelemetry> {
        let now = Instant::now();
        let roles = self.roles.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out: Vec<RoleTelemetry> = roles
            .iter()
            .map(|(role, state)| RoleTelemetry {
                role: *role,
                transport: state.transport.map_or("none", LiveTransport::as_str),
                session_id: state.session_id.clone(),
                speech_eagerness: state.eagerness.map(SpeechEagerness::as_str),
                video_source: state.video.source(),
                video_seconds: state.video.seconds(now),
                fell_back: state.webrtc_failed,
            })
            .collect();
        out.sort_by_key(|entry| entry.role.as_str());
        out
    }

    /// A new run starts with WebRTC tried again for every role.
    pub fn reset_fallbacks(&self) {
        let mut roles = self.roles.lock().unwrap_or_else(PoisonError::into_inner);
        for state in roles.values_mut() {
            state.webrtc_failed = false;
        }
    }

    /// The id of the role's latest session, after it ended too.
    pub fn last_session_id(&self, role: LiveRole) -> Option<String> {
        self.with(role, |state| state.session_id.clone())
    }

    fn webrtc_failed(&self, role: LiveRole) -> bool {
        self.with(role, |state| state.webrtc_failed)
    }

    fn mark_failed(&self, role: LiveRole) {
        self.with(role, |state| state.webrtc_failed = true);
    }

    fn opened(&self, role: LiveRole, session: &LiveSession) {
        self.with(role, |state| {
            state.inject = session.injector();
            state.appender = Some(session.appender());
            state.session_id = session.session_id().map(str::to_owned);
            state.transport = Some(session.transport());
            state.eagerness = session.speech_eagerness();
        });
    }

    /// The session `session_id` ended. A newer session for the role (a
    /// reconnect that is already up) is left alone. Returns the video that was
    /// still running, with what the report needs.
    fn ended(&self, role: LiveRole, session_id: Option<&str>) -> Option<VideoStop> {
        self.with(role, |state| {
            if state.session_id.as_deref() != session_id {
                return None;
            }
            state.inject = None;
            state.appender = None;
            state.transport = None;
            let source = state.video.stop(Instant::now())?;
            Some(VideoStop {
                source,
                appender: None,
            })
        })
    }

    fn inject(&self, role: LiveRole, event: LiveEvent) -> bool {
        self.with(role, |state| {
            state
                .inject
                .as_ref()
                .is_some_and(|inject| inject.send(event).is_ok())
        })
    }

    /// Roles with a running video track.
    fn sharing(&self) -> Vec<(LiveRole, VideoSource)> {
        let roles = self.roles.lock().unwrap_or_else(PoisonError::into_inner);
        roles
            .iter()
            .filter_map(|(role, state)| state.video.source().map(|source| (*role, source)))
            .collect()
    }

    fn video_start(&self, role: LiveRole, source: VideoSource) -> VideoStop {
        self.with(role, |state| {
            state.video.start(source, Instant::now());
            VideoStop {
                source,
                appender: state.appender.clone(),
            }
        })
    }

    fn video_stop(&self, role: LiveRole) -> Option<VideoStop> {
        self.with(role, |state| {
            let source = state.video.stop(Instant::now())?;
            Some(VideoStop {
                source,
                appender: state.appender.clone(),
            })
        })
    }
}

/// What a video start or stop needs to tell GPT-Live.
struct VideoStop {
    source: VideoSource,
    appender: Option<LiveAppender>,
}

// ---------------------------------------------------------------------------
// Connecting
// ---------------------------------------------------------------------------

/// Whether an OpenAI key is saved: video needs the person's own key.
fn own_openai_key(app: &AppHandle) -> bool {
    app.state::<AppState>().secrets.is_configured(Provider::OpenAi)
}

/// Open a GPT-Live session for `role` on the configured transport.
///
/// WebRTC when configured and not failed before for this role; any WebRTC
/// failure falls back to the WebSocket with the plain spec (no standby, no
/// video rules: neither exists there).
pub async fn connect(
    app: &AppHandle,
    role: LiveRole,
    base_url: &str,
    api_key: &str,
    spec: &SessionSpec,
) -> Result<(LiveSession, mpsc::UnboundedReceiver<LiveEvent>)> {
    let state = app.state::<AppState>();
    let config = state.config().await;
    let broker = &state.live.media;
    let wants_webrtc =
        config.live.transport == LiveTransport::WebRtc && !broker.webrtc_failed(role);
    if wants_webrtc {
        match connect_webrtc(app, role, base_url, api_key, spec, &config).await {
            Ok(connected) => return Ok(connected),
            Err(error) => {
                tracing::warn!(target: "live", role = role.as_str(), %error, "WebRTC failed; this role falls back to the WebSocket");
                broker.mark_failed(role);
                let _ = app.emit(MEDIA_CLOSE_EVENT, &MediaClose { role });
            }
        }
    }
    let (session, events) = LiveSession::connect(base_url, api_key, spec).await?;
    broker.opened(role, &session);
    let id = session.session_id().map(str::to_owned);
    let app_end = app.clone();
    session.on_end(move || {
        let _ = app_end.state::<AppState>().live.media.ended(role, id.as_deref());
    });
    Ok((session, events))
}

/// The spec a WebRTC session gets on top of the engine's: standby for the
/// quiet roles, and the video rules when the role may be shown anything.
pub fn webrtc_spec(
    spec: &SessionSpec,
    role: LiveRole,
    standby_idle_s: u8,
    video_rules: Option<&str>,
) -> SessionSpec {
    let mut spec = spec.clone();
    if role.uses_standby() {
        spec.standby = Some(Standby {
            idle_timeout_s: standby_idle_s.clamp(5, 60),
        });
    }
    if let Some(rules) = video_rules {
        spec.instructions = format!("{}\n\n{rules}", spec.instructions.trim_end());
    }
    spec
}

#[allow(clippy::too_many_arguments)]
async fn connect_webrtc(
    app: &AppHandle,
    role: LiveRole,
    base_url: &str,
    api_key: &str,
    spec: &SessionSpec,
    config: &crate::config::AppConfig,
) -> Result<(LiveSession, mpsc::UnboundedReceiver<LiveEvent>)> {
    let state = app.state::<AppState>();
    let authorization = state.compliance_session().await;
    let screen_ok = config.privacy.allow_screen_capture;
    let own_key = own_openai_key(app);
    let video_allowed: Vec<VideoSource> = VideoSource::ALL
        .into_iter()
        .filter(|source| {
            video_decision(authorization.as_ref(), role, *source, screen_ok, own_key).allowed
        })
        .collect();
    let rules = (!video_allowed.is_empty())
        .then(|| video_rules(authorization.as_ref().map(|a| a.mode), role));
    let spec = webrtc_spec(spec, role, config.live.standby_idle_s, rules.as_deref());

    let (reply, answer) = oneshot::channel();
    state.live.media.with(role, |slot| {
        slot.pending = Some(Pending {
            spec,
            base_url: base_url.to_owned(),
            api_key: api_key.to_owned(),
            reply,
        });
    });
    app.emit(
        MEDIA_OPEN_EVENT,
        &MediaOpen {
            role,
            input_device: "pcm",
            // Rust keeps playing the voice through its own outputs (the same
            // paths as on the WebSocket), fed from the tap; the window plays
            // nothing itself, so nothing is heard twice.
            output_device: None,
            play_output: false,
            tap_output: true,
            video_allowed,
        },
    )
    .map_err(|error| AppError::internal(format!("could not reach the window: {error}")))?;

    let answer = match tokio::time::timeout(OFFER_TIMEOUT, answer).await {
        Ok(Ok(answer)) => answer?,
        Ok(Err(_)) => return Err(AppError::internal("the offer was abandoned")),
        Err(_) => {
            state.live.media.with(role, |slot| slot.pending = None);
            return Err(AppError::internal("the window sent no WebRTC offer in time"));
        }
    };

    let uplink: MediaUplink = {
        let app = app.clone();
        Arc::new(move |pcm: &[u8]| {
            for chunk in pcm.chunks(PCM_CHUNK_BYTES) {
                let _ = app.emit(
                    PCM_IN_EVENT,
                    &PcmIn {
                        role,
                        pcm: BASE64.encode(chunk),
                    },
                );
            }
        })
    };
    let attached = LiveSession::attach(
        base_url,
        api_key,
        &answer.session_id,
        answer.speech_eagerness,
        uplink,
    )
    .await;
    let (session, events) = match attached {
        Ok(attached) => attached,
        Err(error) => {
            // The peer connection is up but nothing controls it: hang up.
            let _ = app.emit(MEDIA_CLOSE_EVENT, &MediaClose { role });
            return Err(error);
        }
    };
    state.live.media.opened(role, &session);
    let id = Some(answer.session_id.clone());
    let app_end = app.clone();
    session.on_end(move || {
        let state = app_end.state::<AppState>();
        if let Some(stop) = state.live.media.ended(role, id.as_deref()) {
            report_video(stop, false);
        }
        let _ = app_end.emit(MEDIA_CLOSE_EVENT, &MediaClose { role });
    });
    tracing::info!(target: "live", role = role.as_str(), session = %answer.session_id, "GPT-Live on WebRTC");
    Ok((session, events))
}

/// `POST {base}/live/sessions` with the offer, and the answer read
/// tolerantly. `base` is `https://api.openai.com/v1` (or the base URL the
/// person configured for OpenAI); the key is theirs and stays in Rust.
/// Public for the mock-server tests.
pub async fn exchange_offer(
    base_url: &str,
    api_key: &str,
    spec: &SessionSpec,
    offer_sdp: &str,
) -> Result<WebRtcAnswer> {
    crate::stt::install_crypto_provider();
    let url = protocol::sessions_url(base_url);
    let body = protocol::webrtc_create_body(spec, offer_sdp);
    let http = reqwest::Client::builder()
        .timeout(CREATE_TIMEOUT)
        .build()
        .unwrap_or_default();
    let response = http
        .post(&url)
        .bearer_auth(api_key)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body.to_string())
        .send()
        .await
        .map_err(|error| AppError::internal(format!("JB-Live session request failed: {error}")))?;
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(AppError::internal(format!(
            "JB-Live refused the WebRTC session ({status}): {}",
            text.chars().take(300).collect::<String>()
        )));
    }
    let value: Value = serde_json::from_str(&text)
        .map_err(|_| AppError::internal("JB-Live answered the offer with no JSON"))?;
    protocol::parse_webrtc_answer(&value)
        .ok_or_else(|| AppError::internal("JB-Live's answer had no session id or SDP"))
}

// ---------------------------------------------------------------------------
// Video rules
// ---------------------------------------------------------------------------

/// What every role is told when it may be shown video (spec 02, rule 3). The
/// limits are OpenAI's own ("may misread small text, or claim you completed a
/// step you actually skipped"); the emotion rule is the EU AI Act line.
pub const VIDEO_RULES: &str = "Video policy: You may be shown live video. Describe only what is \
     visible. Never infer emotions, personality, mood or health from what you see. Do not \
     identify or comment on anybody's face. If small text is unclear, say you can't read it \
     clearly and ask to zoom in instead of guessing. Never say a step is done unless the person \
     says so. When sharing stops, treat earlier images as history.";

/// The real interview adds: the shared task, not the people.
pub const VERIFIED_LIVE_VIDEO_RULE: &str = "Only the shared content matters: ignore any people \
     in the picture. Exact text is read from a screenshot by the application; do not quote small \
     text from the video.";

/// The video rules for a role in a mode.
pub fn video_rules(mode: Option<InterviewMode>, role: LiveRole) -> String {
    let mut rules = VIDEO_RULES.to_owned();
    if mode == Some(InterviewMode::VerifiedAiLive) || role == LiveRole::Interview {
        rules.push(' ');
        rules.push_str(VERIFIED_LIVE_VIDEO_RULE);
    }
    rules
}

/// Whether `role` may send frames from `source` under this authorisation.
///
/// Pure, so the whole table is tested. The compliance gate's own decision
/// (with its audit) runs before this in [`live_video_state`]; this adds the
/// Community Edition's rule (Practice only, own OpenAI key only) and the
/// per-source privacy switch.
pub fn video_decision(
    authorization: Option<&InterviewAuthorization>,
    role: LiveRole,
    source: VideoSource,
    screen_capture_allowed: bool,
    own_openai_key: bool,
) -> VideoDecision {
    let Some(authorization) = authorization else {
        return VideoDecision::deny("Start Practice first.");
    };
    if authorization.mode == InterviewMode::RestrictedLive {
        return VideoDecision::deny("Not available in Restricted Live.");
    }
    if let Err(reason) = crate::edition::live_video(Some(authorization.mode), own_openai_key) {
        return VideoDecision::deny(reason);
    }
    if !authorization.permissions.allows(Capability::LiveVideo) {
        return VideoDecision::deny("Video is not part of this session.");
    }
    if role == LiveRole::Spare {
        return VideoDecision::deny("The spare session never sees video.");
    }
    if source.is_screen_capture() && !screen_capture_allowed {
        return VideoDecision::deny("Screen capture is switched off under Privacy.");
    }
    VideoDecision::allow()
}

/// Tell GPT-Live that sharing started or stopped. The sentence goes up as
/// quiet context (`session.thinking.append`, as in OpenAI's own example).
fn report_video(stop: VideoStop, active: bool) {
    let sentence = if active {
        format!(
            "The candidate started sharing {}. Use new frames for the current view. Don't announce this change.",
            stop.source.spoken()
        )
    } else {
        format!(
            "The candidate stopped sharing {}. Treat earlier images as history; if asked what is visible now, say you have no live view. Don't announce this change.",
            stop.source.spoken()
        )
    };
    if let Some(appender) = &stop.appender {
        if let Err(error) = appender.append(AppendKind::Thinking, &sentence) {
            tracing::warn!(target: "live", %error, "could not tell GPT-Live about the video change");
        }
    }
}

/// After the session's authorisation changed: stop every video it no longer
/// permits, and tell the window at once.
pub async fn revoke_unallowed(app: &AppHandle) {
    let state = app.state::<AppState>();
    let sharing = state.live.media.sharing();
    if sharing.is_empty() {
        return;
    }
    let authorization = state.compliance_session().await;
    let screen_ok = state.config().await.privacy.allow_screen_capture;
    let own_key = own_openai_key(app);
    for (role, source) in sharing {
        let decision = video_decision(authorization.as_ref(), role, source, screen_ok, own_key);
        if decision.allowed {
            continue;
        }
        let reason = decision.reason.unwrap_or_default();
        tracing::info!(target: "live", role = role.as_str(), %reason, "video revoked");
        let _ = app.emit(VIDEO_REVOKE_EVENT, &VideoRevoke { role, reason });
        if let Some(stop) = state.live.media.video_stop(role) {
            report_video(stop, false);
        }
    }
}

// ---------------------------------------------------------------------------
// Commands (the window → Rust half of the contract)
// ---------------------------------------------------------------------------

/// The window's SDP offer for the session `role` is waiting on.
#[tauri::command]
pub async fn live_webrtc_offer(app: AppHandle, role: LiveRole, sdp: String) -> Result<OfferAnswer> {
    if sdp.trim().is_empty() || sdp.len() > 64 * 1024 {
        return Err(AppError::validation("a WebRTC offer is required"));
    }
    let pending = app
        .state::<AppState>()
        .live
        .media
        .with(role, |state| state.pending.take())
        .ok_or_else(|| AppError::validation("no GPT-Live session is waiting for an offer"))?;
    let result =
        exchange_offer(&pending.base_url, &pending.api_key, &pending.spec, &sdp).await;
    let reply = match &result {
        Ok(answer) => Ok(answer.clone()),
        Err(error) => Err(AppError::internal(error.to_string())),
    };
    let _ = pending.reply.send(reply);
    let answer = result?;
    Ok(OfferAnswer {
        session_id: answer.session_id,
        sdp_answer: answer.sdp_answer,
    })
}

/// The peer connection's state. `failed` drops the role's session so the
/// engine reconnects, on the WebSocket from then on.
#[tauri::command]
pub async fn live_media_state(
    app: AppHandle,
    role: LiveRole,
    state: MediaState,
    detail: Option<String>,
) -> Result<()> {
    let broker = &app.state::<AppState>().live.media;
    match state {
        MediaState::Connected => {
            tracing::info!(target: "live", role = role.as_str(), "WebRTC media connected");
        }
        MediaState::Closed => {
            tracing::info!(target: "live", role = role.as_str(), "WebRTC media closed");
        }
        MediaState::Failed => {
            let detail = detail.unwrap_or_else(|| "no detail".to_owned());
            tracing::warn!(target: "live", role = role.as_str(), %detail, "WebRTC media failed; falling back to the WebSocket");
            broker.mark_failed(role);
            broker.inject(
                role,
                LiveEvent::Error {
                    message: format!("WebRTC failed: {detail}"),
                    code: Some("socket".into()),
                    client_event_id: None,
                },
            );
        }
    }
    Ok(())
}

/// Video on or off for a role. Checked before the window sends a frame; a
/// stop is always allowed.
#[tauri::command]
pub async fn live_video_state(
    app: AppHandle,
    role: LiveRole,
    source: VideoSource,
    active: bool,
) -> Result<VideoDecision> {
    let state = app.state::<AppState>();
    if !active {
        if let Some(stop) = state.live.media.video_stop(role) {
            report_video(stop, false);
        }
        return Ok(VideoDecision::allow());
    }
    // The gate first: it knows the session bit, enforcement and the
    // overrides, and it writes the refusal to the compliance record.
    // The gate's own sentence, not the error's "invalid configuration:"
    // prefix: the window shows the reason verbatim.
    if let Err(crate::error::AppError::Validation(message)) =
        crate::compliance::ComplianceGate::require(&app, Capability::LiveVideo).await
    {
        return Ok(VideoDecision::deny(&message));
    }
    let authorization = state.compliance_session().await;
    let screen_ok = state.config().await.privacy.allow_screen_capture;
    let decision = video_decision(
        authorization.as_ref(),
        role,
        source,
        screen_ok,
        own_openai_key(&app),
    );
    if decision.allowed {
        let start = state.live.media.video_start(role, source);
        report_video(start, true);
    }
    Ok(decision)
}

/// The window's tap of the agent's voice: into the session's event stream as
/// output audio, exactly where the WebSocket's audio deltas go.
#[tauri::command]
pub fn live_output_pcm(app: AppHandle, role: LiveRole, pcm: String) -> Result<()> {
    let bytes = BASE64
        .decode(pcm.trim())
        .map_err(|_| AppError::validation("live_output_pcm expects base64 PCM16"))?;
    if bytes.is_empty() || bytes.len() % 2 != 0 {
        return Ok(());
    }
    app.state::<AppState>()
        .live
        .media
        .inject(role, LiveEvent::OutputAudio(bytes));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compliance::{ActorRef, AuthorizationSource, SessionPermissions};

    fn authorization(mode: InterviewMode) -> InterviewAuthorization {
        let permissions = match mode {
            InterviewMode::Practice => SessionPermissions::assistance_only(),
            InterviewMode::Training => SessionPermissions::training(),
            _ => SessionPermissions::none(),
        };
        InterviewAuthorization {
            authorization_id: "a".into(),
            session_id: "s".into(),
            subject: "u".into(),
            mode,
            permissions,
            authorization_source: AuthorizationSource::Practice,
            declared_by: ActorRef::user("u", None),
            declared_at: String::new(),
            employer_or_interviewer_permission_declared: false,
            assessment_rules_checked: false,
            participant_recording_consent_declared: false,
            note: None,
            policy_version: String::new(),
            policy_hash_sha256: String::new(),
        }
    }

    #[test]
    fn practice_with_an_own_key_shares_every_source_but_the_spare_sees_nothing() {
        let auth = authorization(InterviewMode::Practice);
        for source in VideoSource::ALL {
            assert!(video_decision(Some(&auth), LiveRole::Agent02, source, true, true).allowed);
            assert!(!video_decision(Some(&auth), LiveRole::Spare, source, true, true).allowed);
        }
        assert!(!video_decision(None, LiveRole::Agent02, VideoSource::Camera, true, true).allowed);
    }

    #[test]
    fn without_an_own_key_video_asks_for_one() {
        let auth = authorization(InterviewMode::Practice);
        let decision = video_decision(Some(&auth), LiveRole::Agent02, VideoSource::Camera, true, false);
        assert!(!decision.allowed);
        assert_eq!(decision.reason.as_deref(), Some(crate::edition::VIDEO_NEEDS_KEY));
    }

    #[test]
    fn training_and_the_live_interviews_stay_pro_even_with_a_key() {
        for mode in [
            InterviewMode::Training,
            InterviewMode::VerifiedAiLive,
            InterviewMode::RestrictedLive,
        ] {
            let mut auth = authorization(mode);
            // Even a forged bit is refused by the mode.
            auth.permissions.live_video_authorized = true;
            for source in VideoSource::ALL {
                for role in [LiveRole::Interview, LiveRole::Agent01, LiveRole::Agent02] {
                    assert!(!video_decision(Some(&auth), role, source, true, true).allowed);
                }
            }
        }
    }

    #[test]
    fn screen_capture_switched_off_blocks_window_and_screen_only() {
        let auth = authorization(InterviewMode::Practice);
        let decide = |source| video_decision(Some(&auth), LiveRole::Agent02, source, false, true).allowed;
        assert!(!decide(VideoSource::Window));
        assert!(!decide(VideoSource::Screen));
        assert!(decide(VideoSource::Camera));
        assert!(decide(VideoSource::Canvas));
    }

    #[test]
    fn video_rules_are_added_only_when_video_is_allowed() {
        let spec = SessionSpec {
            instructions: "Base.".into(),
            ..SessionSpec::default()
        };
        let without = webrtc_spec(&spec, LiveRole::Agent01, 20, None);
        assert_eq!(without.instructions, "Base.");
        assert!(without.standby.is_none(), "Agent 01 never waits in standby");

        let rules = video_rules(Some(InterviewMode::Practice), LiveRole::Agent02);
        let with = webrtc_spec(&spec, LiveRole::Agent02, 20, Some(&rules));
        assert!(with.instructions.starts_with("Base."));
        assert!(with.instructions.contains("Never infer emotions"));
        assert!(with.instructions.contains("zoom in"));
        assert!(!with.instructions.contains("ignore any people"));

        let live = video_rules(Some(InterviewMode::VerifiedAiLive), LiveRole::Interview);
        assert!(live.contains("ignore any people"));
    }

    #[test]
    fn the_quiet_roles_wait_in_standby_within_the_documented_range() {
        let spec = SessionSpec::default();
        assert_eq!(
            webrtc_spec(&spec, LiveRole::Spare, 90, None).standby,
            Some(Standby { idle_timeout_s: 60 })
        );
        assert_eq!(
            webrtc_spec(&spec, LiveRole::Interview, 20, None).standby,
            Some(Standby { idle_timeout_s: 20 })
        );
        assert!(webrtc_spec(&spec, LiveRole::Agent02, 20, None).standby.is_none());
    }

    #[test]
    fn the_video_meter_counts_only_active_time_and_survives_a_source_switch() {
        let mut meter = VideoMeter::default();
        let t0 = Instant::now();
        meter.start(VideoSource::Camera, t0);
        meter.start(VideoSource::Canvas, t0 + Duration::from_secs(3));
        assert_eq!(meter.source(), Some(VideoSource::Canvas));
        assert_eq!(meter.stop(t0 + Duration::from_secs(5)), Some(VideoSource::Canvas));
        assert_eq!(meter.stop(t0 + Duration::from_secs(9)), None, "a second stop counts nothing");
        assert_eq!(meter.seconds(t0 + Duration::from_secs(100)), 5);
        meter.start(VideoSource::Window, t0 + Duration::from_secs(100));
        assert_eq!(meter.seconds(t0 + Duration::from_secs(102)), 7);
    }

    #[test]
    fn the_contract_names_are_the_ones_the_window_listens_for() {
        assert_eq!(serde_json::to_value(LiveRole::Agent01).unwrap(), "agent01");
        assert_eq!(serde_json::to_value(VideoSource::Canvas).unwrap(), "canvas");
        let open = serde_json::to_value(MediaOpen {
            role: LiveRole::Spare,
            input_device: "pcm",
            output_device: None,
            play_output: false,
            tap_output: true,
            video_allowed: vec![VideoSource::Window],
        })
        .unwrap();
        assert_eq!(open["inputDevice"], "pcm");
        assert_eq!(open["tapOutput"], true);
        assert_eq!(open["videoAllowed"][0], "window");
        assert!(open.get("outputDevice").is_none());
        let state: MediaState = serde_json::from_value(serde_json::json!("failed")).unwrap();
        assert_eq!(state, MediaState::Failed);
        assert_eq!(PCM_CHUNK_BYTES, 24_000 / 50 * 2, "20 ms of 24 kHz PCM16");
    }
}
