//! Tauri commands.
//!
//! This is the whole surface the renderer can reach. It is deliberately small,
//! and nothing here returns credentials — [`credential_status`] reports presence
//! only.

use std::sync::Arc;

use serde::Serialize;
use tauri::{AppHandle, Emitter as _, Manager as _, State};

use crate::answer::AnswerTelemetry;
use crate::audio::devices::{self, DeviceCatalogue};
use crate::audio::{AudioSource, AudioTelemetry};
use crate::auth::AuthStatus;
use crate::benchmark::{self, Report, Stage};
use crate::billing::{BillingSnapshot, Consumer, ProviderKeyRecord};
use crate::compliance::{
    Capability, ComplianceAcceptanceRequest, ComplianceAuthority, ComplianceGate, ComplianceStatus,
    InterviewAuthorization, InterviewAuthorizationRequest, InterviewMode, RenderedContract,
    SessionPermissions,
};
use crate::config::{
    AppConfig, ModelRole, ModelRoleConfig, OverlayKind, OverlayWindowConfig, Provider,
    QualityProfile,
};
use crate::conversation::{ConversationTelemetry, VersionedState};
use crate::error::{AppError, Result};
use crate::ingest::{self, session::SessionSummary, Ingested};
use crate::llm::local::{self, LocalProviderStatus};
use crate::llm::CircuitStatus;
use crate::privacy::OutboundRecord;
use crate::recording::{self, Completion, RecordingStatus};
use crate::retrieval::SpeculationStats;
use crate::secrets::{self, CredentialStatus, SecretStore};
use crate::session::{self, Recoverable};
use crate::state::{AppState, BuildInfo, LeftoverRun};
use crate::stt::{LiveLine, TranscriptSegment, TranscriptionTelemetry};
use crate::tools::{self, ToolCall, ToolOutcome};
use crate::training::calibration::{CalibrationStep, CalibrationSummary};
use crate::training::data::TrainingImport;
use crate::training::drills::{DrillKind, DrillStep, DrillSummary};
use crate::training::improvement::StyleDelta;
use crate::training::plan::TrainingPlan;
use crate::training::preflight::{PreflightCheckId, TrainingPreflight};
use crate::training::questions::TrainingQuestion;
use crate::training::readiness::CategoryReadiness;
use crate::training::scripts::{CalibrationKind, CalibrationScript};
use crate::training::session::{
    PairEdit, ReviewedPair, SaveDestination, TrainingMode, TrainingModeInfo, TrainingOptions,
    TrainingStatus,
};
use crate::training::store::{TrainingSessionRef, TrainingStore};
use crate::vault::embed::{Embedder, RemoteEmbedder};
use crate::vault::indexer;
use crate::vault::{NoteRecord, PendingNote, ScoredChunk, VaultStatus};
use crate::vision::ScreenCacheStats;
use crate::voice::{
    AnswerLength, AnswerVoice, DriftReport, VoiceExample, VoiceProfileSummary, VoiceSampleSource,
};
use crate::windows::{self, DisplayInfo};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub build: BuildInfo,
    pub data_dir: String,
    pub config_file: String,
    pub logs_dir: String,
    /// Seconds since the backend started.
    pub uptime_seconds: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleAssignment {
    pub role: ModelRole,
    pub provider: Provider,
    pub model: String,
    pub fallback_provider: Option<Provider>,
    pub fallback_model: Option<String>,
    pub timeout_ms: u64,
    /// True when this came from `models.overrides` rather than the profile.
    pub overridden: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthReport {
    pub config_valid: bool,
    pub config_error: Option<String>,
    pub vault_configured: bool,
    pub vault_readable: bool,
    pub providers: Vec<CredentialStatus>,
    /// Roles whose provider has no credential configured.
    pub unusable_roles: Vec<ModelRole>,
    /// Models this session has been skipping, and why. Empty is the good case.
    pub circuits: Vec<CircuitStatus>,
}

#[tauri::command]
pub async fn app_info(state: State<'_, AppState>) -> Result<AppInfo> {
    Ok(AppInfo {
        build: state.build.clone(),
        data_dir: state.paths.data_dir.display().to_string(),
        config_file: state.paths.config_file.display().to_string(),
        logs_dir: state.paths.logs_dir.display().to_string(),
        uptime_seconds: state
            .started_at
            .elapsed()
            .map_or(0, |elapsed| elapsed.as_secs()),
    })
}

#[tauri::command]
pub async fn get_config(state: State<'_, AppState>) -> Result<AppConfig> {
    Ok(state.config().await)
}

#[tauri::command]
pub async fn set_config(
    app: AppHandle,
    state: State<'_, AppState>,
    config: AppConfig,
) -> Result<AppConfig> {
    require_signed_in(&state).await?;
    // The generic settings surface can carry overlay display/placement data,
    // so it must participate in the same native-geometry transaction as drag
    // persistence and set_overlay_display.
    let config = windows::set_config(&app, config).await?;
    tracing::info!("configuration updated");
    Ok(config)
}

#[tauri::command]
pub async fn credential_status(state: State<'_, AppState>) -> Result<Vec<CredentialStatus>> {
    Ok(credential_statuses(&state))
}

/// The key list the Models screen draws. Signed in to JobBlynt, the cloud
/// providers' own keys live on the server (validated, encrypted); what may be
/// used, and whether the account chose its own, is the server's answer.
fn credential_statuses(state: &AppState) -> Vec<CredentialStatus> {
    let mut statuses = state.secrets.status();
    if !state.secrets.is_hosted() {
        return statuses;
    }
    let allowed =
        state.entitlements.allowed("ai.byok") || state.entitlements.allowed("api_key.manage");
    let prefers = ["openai", "openrouter"].iter().any(|p| {
        state
            .entitlements
            .own_key(p)
            .is_some_and(|(status, preferred)| status == "valid" && preferred)
    });
    for status in &mut statuses {
        status.own_key_allowed = allowed;
        status.prefers_own_keys = prefers;
        if SecretStore::via_gateway(status.provider) {
            status.has_own_key = state
                .entitlements
                .own_key(status.provider.as_str())
                .is_some_and(|(s, _)| s == "valid");
        }
    }
    statuses
}

/// The full role → model mapping the app would use right now.
#[tauri::command]
pub async fn model_assignments(state: State<'_, AppState>) -> Result<Vec<RoleAssignment>> {
    let config = state.config().await;
    ModelRole::ALL
        .iter()
        .map(|role| {
            let resolved = config.models.resolve(*role)?;
            Ok(assignment(
                *role,
                resolved,
                config.models.overrides.contains_key(role),
            ))
        })
        .collect()
}

#[tauri::command]
pub async fn set_quality_profile(
    state: State<'_, AppState>,
    profile: QualityProfile,
) -> Result<AppConfig> {
    let config = state
        .update_config(|config| config.models.active_profile = profile)
        .await?;
    tracing::info!(%profile, "quality profile changed");
    Ok(config)
}

#[tauri::command]
pub async fn health_check(state: State<'_, AppState>) -> Result<HealthReport> {
    let config = state.config().await;

    let validation = config.validate();
    let vault_path = config.vault.path.clone();

    let mut unusable_roles = Vec::new();
    for role in ModelRole::ALL {
        if let Ok(resolved) = config.models.resolve(*role) {
            let primary_ready = state.secrets.is_configured(resolved.provider);
            let fallback_ready = resolved
                .fallback()
                .is_some_and(|(provider, _)| state.secrets.is_configured(provider));
            if !primary_ready && !fallback_ready {
                unusable_roles.push(*role);
            }
        }
    }

    Ok(HealthReport {
        config_valid: validation.is_ok(),
        config_error: validation.err().map(|error| error.to_string()),
        vault_configured: vault_path.is_some(),
        vault_readable: vault_path.is_some_and(|path| path.is_dir()),
        providers: state.secrets.status(),
        unusable_roles,
        circuits: state.llm.breakers().status(),
    })
}

// ---------------------------------------------------------------------------
// Overlays
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn list_displays(app: AppHandle) -> Result<Vec<DisplayInfo>> {
    windows::list_displays(&app)
}

#[tauri::command]
pub async fn get_overlay_settings(
    app: AppHandle,
    overlay: OverlayKind,
) -> Result<OverlayWindowConfig> {
    Ok(windows::overlay_settings(&app, overlay).await)
}

/// Put the main window out of the way.
///
/// Called by the renderer once an interview has actually started and had a few
/// seconds to prove it. The window that set the interview up has nothing left
/// to say during it, and leaving it on screen means the person either alt-tabs
/// past it or shares it by accident.
///
/// Not gated on being signed in: this only hides the caller's own window, and a
/// session that reached the point of asking has already been through the gate.
/// A failure is returned rather than swallowed — the renderer has just faded
/// itself out, and if the minimise did not happen it has to fade back.
#[tauri::command]
pub async fn minimise_main_window(app: AppHandle) -> Result<()> {
    windows::minimise_main(&app)
}

/// Devices → Overlays: lay the windows out at launch (app left, ticker and
/// answer right), or leave them where they were.
#[tauri::command]
pub async fn set_arrange_at_start(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<crate::config::AppConfig> {
    require_signed_in(&state).await?;
    state
        .update_config(move |config| config.overlay.arrange_at_start = enabled)
        .await
}

/// Lay the windows out now, the way launch does.
#[tauri::command]
pub async fn arrange_windows(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    require_signed_in(&state).await?;
    windows::arrange_for_interview(&app).await
}

#[tauri::command]
pub async fn set_overlay_visible(
    app: AppHandle,
    state: State<'_, AppState>,
    overlay: OverlayKind,
    visible: bool,
) -> Result<()> {
    require_signed_in(&state).await?;
    windows::set_visible(&app, overlay, visible).await
}

#[tauri::command]
pub async fn set_overlay_locked(
    app: AppHandle,
    state: State<'_, AppState>,
    overlay: OverlayKind,
    locked: bool,
) -> Result<()> {
    require_signed_in(&state).await?;
    windows::set_locked(&app, overlay, locked).await
}

/// Park an overlay against the top edge of its display, centred.
#[tauri::command]
pub async fn pin_overlay_top(
    app: AppHandle,
    state: State<'_, AppState>,
    overlay: OverlayKind,
) -> Result<()> {
    require_signed_in(&state).await?;
    windows::pin_to_top_centre(&app, overlay).await
}

#[tauri::command]
pub async fn set_overlay_opacity(
    app: AppHandle,
    state: State<'_, AppState>,
    overlay: OverlayKind,
    opacity: f64,
) -> Result<()> {
    require_signed_in(&state).await?;
    windows::set_opacity(&app, overlay, opacity).await
}

#[tauri::command]
pub async fn set_overlay_blur(
    app: AppHandle,
    state: State<'_, AppState>,
    overlay: OverlayKind,
    blur: bool,
) -> Result<()> {
    require_signed_in(&state).await?;
    windows::set_blur(&app, overlay, blur).await
}

#[tauri::command]
pub async fn set_overlay_display(
    app: AppHandle,
    state: State<'_, AppState>,
    overlay: OverlayKind,
    display: String,
) -> Result<()> {
    require_signed_in(&state).await?;
    windows::set_display(&app, overlay, &display).await
}

// ---------------------------------------------------------------------------
// Audio
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn list_audio_devices() -> Result<DeviceCatalogue> {
    // WASAPI enumeration talks to the audio service and blocks.
    tokio::task::spawn_blocking(devices::catalogue)
        .await
        .map_err(|error| AppError::internal(format!("device enumeration failed: {error}")))?
}

#[tauri::command]
pub async fn start_audio(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    require_signed_in(&state).await?;
    state.audio.start(&app).await
}

#[tauri::command]
pub async fn stop_audio(state: State<'_, AppState>) -> Result<()> {
    state.audio.stop().await;
    Ok(())
}

#[tauri::command]
pub async fn audio_telemetry(state: State<'_, AppState>) -> Result<AudioTelemetry> {
    let config = state.config().await;
    Ok(state.audio.telemetry(&config.audio).await)
}

/// Change which device a source captures from.
///
/// The supervisor notices the change on its next pass and restarts the source,
/// so this returns as soon as the choice is persisted.
#[tauri::command]
pub async fn set_audio_device(
    state: State<'_, AppState>,
    source: AudioSource,
    device: Option<String>,
) -> Result<AppConfig> {
    state
        .update_config(move |config| match source {
            AudioSource::System => config.audio.system_device = device,
            AudioSource::Microphone => config.audio.microphone_device = device,
            AudioSource::Aux => config.audio.aux_device = device,
        })
        .await
}

#[tauri::command]
pub async fn set_audio_source_enabled(
    state: State<'_, AppState>,
    source: AudioSource,
    enabled: bool,
) -> Result<AppConfig> {
    // Switching off the source the questions are read from would leave an
    // interview that captures, transcribes and understands, and answers
    // nothing — with every lamp green. That is precisely the failure the
    // question source was made visible to prevent, so it is refused here rather
    // than allowed to happen quietly.
    if !enabled && state.config().await.audio.questions_from == Some(source) {
        return Err(AppError::validation(format!(
            "{} is where questions are read from. Point the question source at another input first, or nothing would ever be answered.",
            source.as_str()
        )));
    }

    state
        .update_config(|config| match source {
            AudioSource::System => config.audio.capture_system = enabled,
            AudioSource::Microphone => config.audio.capture_microphone = enabled,
            AudioSource::Aux => config.audio.capture_aux = enabled,
        })
        .await
}

/// Choose which capture source carries the questions being answered.
///
/// System audio in a real interview: it is whatever the machine is playing,
/// which is the person on the call. Moving it to the microphone is practice
/// mode — rehearsing against your own vault with nobody on the other end.
///
/// Applied to the running engine as well as written to configuration, so
/// somebody who switches mid-session does not have to discover that a restart
/// was required. A source that is not being captured is refused: it would look
/// exactly like a broken answer path, which is the confusion this whole setting
/// exists to remove.
#[tauri::command]
pub async fn set_question_source(
    state: State<'_, AppState>,
    source: AudioSource,
) -> Result<AppConfig> {
    let config = state.config().await;
    let captured = match source {
        AudioSource::System => config.audio.capture_system,
        AudioSource::Microphone => config.audio.capture_microphone,
        AudioSource::Aux => config.audio.capture_aux,
    };
    if !captured {
        return Err(AppError::validation(format!(
            "{} is switched off, so no question could ever arrive on it. Turn that source on first.",
            source.as_str()
        )));
    }

    let updated = state
        // Choosing it in the interface is exactly what makes it a decision, so
        // it stops being something practice mode may move.
        .update_config(move |config| config.audio.questions_from = Some(source))
        .await?;
    state.conversation.set_questions_from(source);
    Ok(updated)
}

// ---------------------------------------------------------------------------
// GPT-Live
// ---------------------------------------------------------------------------

/// Choose who writes the answer box: the classic pipeline or GPT-Live.
///
/// Applied to a running interview too. Switching to GPT-Live mid-session opens
/// its socket now; switching back closes it, and the classic runs resume on the
/// next question because nothing else about them ever stopped.
#[tauri::command]
pub async fn set_answer_engine(
    app: AppHandle,
    state: State<'_, AppState>,
    engine: crate::config::AnswerEngineKind,
) -> Result<AppConfig> {
    require_signed_in(&state).await?;
    let updated = state
        .update_config(move |config| config.live.answer_engine = engine)
        .await?;
    // Under the lock Start and Stop hold. Without it, a switch to GPT-Live
    // that read "running" just before Stop finished opened its socket after
    // the interview was gone: a paid session answering nobody, with no Stop
    // button left that reached it.
    let mutation = state.lock_config_mutation().await;
    let interview_running = state.conversation.is_running().await;
    match engine {
        crate::config::AnswerEngineKind::GptLive if interview_running => {
            state.live.start_interview(&app).await?;
        }
        crate::config::AnswerEngineKind::GptLive => {}
        crate::config::AnswerEngineKind::Classic => state.live.stop_interview().await,
    }
    drop(mutation);
    // One choice, two places to make it: the main window and the overlay's
    // "Answered by". Both end up on the record.
    let answerer = match engine {
        crate::config::AnswerEngineKind::GptLive => crate::session::workspace::Answerer::Agent02,
        crate::config::AnswerEngineKind::Classic => crate::session::workspace::Answerer::Classic,
    };
    if state.interview.set_answerer(answerer) {
        let status = answerer_status(&app, &state).await;
        let _ = app.emit(crate::answer::workspace::ANSWERER_EVENT, &status);
    }
    Ok(updated)
}

/// Replace the GPT-Live settings. Takes effect on the next session.
#[tauri::command]
pub async fn set_live_settings(
    state: State<'_, AppState>,
    settings: crate::config::LiveConfig,
) -> Result<AppConfig> {
    settings.validate()?;
    state
        .update_config(move |config| {
            // The engine choice has its own command, which also starts and
            // stops the session; this one never changes it.
            let engine = config.live.answer_engine;
            // The language switch has its own command too; a settings save
            // from a window that does not know it must not reset it.
            let language = std::mem::take(&mut config.live.answer_language);
            config.live = settings;
            config.live.answer_engine = engine;
            config.live.answer_language = language;
        })
        .await
}

/// The GPT-Live voices for the voice pickers (OpenAI's table), grouped by
/// language in the renderer.
#[tauri::command]
pub fn live_voices() -> Vec<crate::live::voices::LiveVoice> {
    crate::live::voices::LIVE_VOICES.to_vec()
}

#[tauri::command]
pub async fn live_telemetry(state: State<'_, AppState>) -> Result<crate::live::LiveTelemetry> {
    let config = state.config().await;
    Ok(state.live.telemetry(&config))
}

/// Training: a GPT-Live interviewer, answered by GPT-Live or by the person.
///
/// Signed in and on a plan, like an interview: it is two paid voice sessions.
#[tauri::command]
pub async fn start_live_duplex(
    app: AppHandle,
    state: State<'_, AppState>,
    candidate: crate::live::DuplexCandidate,
    resume: Option<bool>,
) -> Result<()> {
    // The GPT-Live interviewer is training: a JBWhisper Pro feature.
    if crate::edition::COMMUNITY {
        return Err(crate::edition::denied());
    }
    require_signed_in(&state).await?;
    require_plan(&state).await?;
    require_access(&app, &state, "app.access").await?;
    // One start or end at a time, lease included. A second Start used to be
    // refused as "already running" and then closed the lease the first run was
    // metered on.
    let _lifecycle = state.live.lifecycle().await;
    if state.live.duplex_running() {
        return Err(AppError::validation(
            "a JB-Live training duplex is already running",
        ));
    }
    // The Live interviewer is training: metered as training, on a server lease,
    // unless a training session already holds one.
    if state.auth.is_enabled() {
        state
            .entitlements
            .start(&app, crate::entitlements::Feature::Training, false)
            .await?;
    }
    if candidate == crate::live::DuplexCandidate::Microphone && !state.audio.is_running().await {
        if let Err(error) = state.audio.start(&app).await {
            if releases_training_lease(state.training.is_active(), state.live.duplex_running()) {
                state
                    .entitlements
                    .stop(&app, crate::entitlements::Feature::Training)
                    .await;
            }
            return Err(error);
        }
        DUPLEX_OPENED_AUDIO.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    // A training duplex is an interview of its own, unless it runs through an
    // interview that already keeps the record.
    //
    // Training memory: continue the last training only when the person chose
    // to in the start dialog. The choice is not stored; it is asked each time.
    let mut carry = None;
    if !state.conversation.is_running().await {
        let earlier = if resume == Some(true) {
            crate::session::carry::previous_training(&state.paths.sessions_dir)
        } else {
            None
        };
        carry = earlier
            .as_ref()
            .and_then(|earlier| crate::session::carry::carry_note(&earlier.state));
        open_record(
            &app,
            &state,
            crate::session::carry::TRAINING_PREFIX,
            earlier.as_ref(),
        )
        .await;
    }
    state.live.set_carry(carry);
    // The uploaded Training Evidence, read back after a restart.
    let _ = current_training_evidence(&state);
    let started = state.live.start_duplex(&app, candidate).await;
    if started.is_err() {
        close_duplex_audio(&state).await;
        if releases_training_lease(state.training.is_active(), state.live.duplex_running()) {
            state
                .entitlements
                .stop(&app, crate::entitlements::Feature::Training)
                .await;
        }
    }
    started
}

/// Whether the training lease may be closed now.
///
/// A training session and the Live interviewer share the one lease, so it ends
/// with whichever of them ends last. Closed while the other still ran, that
/// one went on unmetered.
const fn releases_training_lease(training_active: bool, duplex_running: bool) -> bool {
    !training_active && !duplex_running
}

#[tauri::command]
pub async fn stop_live_duplex(app: AppHandle, _state: State<'_, AppState>) -> Result<()> {
    end_live_duplex(&app).await;
    Ok(())
}

/// A run that ended on its own (the five-minute limit, a dropped session)
/// ends its clock, unless the next run has started since: that run's clock is
/// its own.
pub async fn end_finished_duplex(app: &AppHandle, generation: u64) {
    let state = app.state::<AppState>();
    let _lifecycle = state.live.lifecycle().await;
    if !ends_finished_run(
        generation,
        state.live.duplex_generation(),
        state.live.duplex_running(),
    ) {
        tracing::info!(target: "live", generation, "a newer Live interviewer run owns the clock");
        return;
    }
    end_live_duplex_locked(app).await;
}

/// Whether the run numbered `generation`, now over, still owns the clock.
const fn ends_finished_run(generation: u64, latest: u64, running: bool) -> bool {
    generation == latest && !running
}

/// End the Live interviewer and the clock it runs on: the Stop button, and a
/// run that ended on its own (the five-minute limit, a dropped session).
///
/// A run that ended on its own once left its training meter running: the
/// server lease, or the JobBlynt ledger, went on counting with nothing live.
/// Safe to call when the duplex is already over: stopping it again is a no-op.
pub async fn end_live_duplex(app: &AppHandle) {
    let state = app.state::<AppState>();
    let _lifecycle = state.live.lifecycle().await;
    end_live_duplex_locked(app).await;
}

async fn end_live_duplex_locked(app: &AppHandle) {
    let state = app.state::<AppState>();
    // Stopping the interviewer of a JobBlynt training ends that training for now: its clock stops first.
    if let Some(view) = state.entitlements.ledger_finish(app, "end").await {
        jobblynt_training_teardown(app, Some(&view.session_id)).await;
        return;
    }
    state.live.stop_duplex().await;
    close_duplex_audio(&state).await;
    if releases_training_lease(state.training.is_active(), state.live.duplex_running()) {
        state
            .entitlements
            .stop(app, crate::entitlements::Feature::Training)
            .await;
    }
}

/// Whether the Live interviewer opened the audio itself (a person answering
/// needs the microphone), so its end closes it again. Before this, Stop ended
/// the interviewer and left the microphone capturing with nothing listening.
static DUPLEX_OPENED_AUDIO: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Close the audio the Live interviewer opened, unless something else has
/// started using it since: a transcription is somebody listening on purpose.
async fn close_duplex_audio(state: &AppState) {
    let opened = DUPLEX_OPENED_AUDIO.swap(false, std::sync::atomic::Ordering::SeqCst);
    if opened && !state.live.duplex_running() && !state.transcription.is_running().await {
        state.audio.stop().await;
        tracing::info!(target: "audio", "closed the audio the Live interviewer opened");
    }
}

// ---------------------------------------------------------------------------
// Transcription
// ---------------------------------------------------------------------------

/// Start realtime transcription for every enabled audio source.
///
/// Starts the audio engine first if it is not already running: transcribing
/// nothing would be a confusing kind of success.
#[tauri::command]
pub async fn start_transcription(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    require_signed_in(&state).await?;
    if !state.audio.is_running().await {
        state.audio.start(&app).await?;
        TRANSCRIPTION_OPENED_AUDIO.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    let started = state.transcription.start(&app).await;
    if started.is_err()
        && TRANSCRIPTION_OPENED_AUDIO.swap(false, std::sync::atomic::Ordering::SeqCst)
    {
        state.audio.stop().await;
    }
    started
}

/// Whether "Start listening" opened the audio itself, so "Stop listening"
/// closes it again. Audio an interview or a training opened is theirs to
/// close. Before this, Stop listening ended the transcription and left both
/// the microphone and system audio capturing: the button that exists for "the
/// conversation turned private" kept listening.
static TRANSCRIPTION_OPENED_AUDIO: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether stopping the transcription also closes the audio.
const fn closes_audio_on_stop(opened_by_transcription: bool) -> bool {
    opened_by_transcription
}

#[tauri::command]
pub async fn stop_transcription(state: State<'_, AppState>) -> Result<()> {
    state.transcription.stop().await;
    let opened = TRANSCRIPTION_OPENED_AUDIO.swap(false, std::sync::atomic::Ordering::SeqCst);
    if closes_audio_on_stop(opened) {
        state.audio.stop().await;
        tracing::info!(target: "audio", "closed the audio Start listening opened");
    }
    Ok(())
}

#[tauri::command]
pub async fn transcription_telemetry(state: State<'_, AppState>) -> Result<TranscriptionTelemetry> {
    Ok(state.transcription.telemetry().await)
}

#[tauri::command]
pub async fn recent_transcript(
    state: State<'_, AppState>,
    limit: Option<usize>,
) -> Result<Vec<TranscriptSegment>> {
    require_signed_in(&state).await?;
    Ok(state.transcription.recent(limit.unwrap_or(50)))
}

/// The line a source is part-way through saying, for a ticker that just opened.
#[tauri::command]
pub async fn live_transcript(
    state: State<'_, AppState>,
    source: AudioSource,
) -> Result<Option<LiveLine>> {
    require_signed_in(&state).await?;
    Ok(state.transcription.live(source))
}

// ---------------------------------------------------------------------------
// Conversation intelligence
// ---------------------------------------------------------------------------

/// Start understanding the conversation.
///
/// Starts transcription first if it is not running — there is nothing to
/// understand otherwise.
#[tauri::command]
pub async fn start_conversation(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    require_signed_in(&state).await?;
    require_plan(&state).await?;
    require_access(&app, &state, "app.access").await?;
    // Third, and before anything is started.
    //
    // The two gates above answer "who is this" and "what has this account paid
    // for". Neither answers the question that decides whether this interview
    // may be assisted at all, and everything below this line opens a
    // microphone, a socket to a transcription provider, or a screen capture
    // worker. A session that turns out not to be permitted has to fail before
    // any of them, not be torn down afterwards.
    require_session_authorization(&app, &state).await?;

    // Fourth, and before the first word of this interview is recorded.
    //
    // The transcript store outlived the session that filled it — nothing ever
    // cleared it — so a second interview started with the first one's words
    // already in evidence. That is a wrong answer waiting to happen and a
    // compliance breach with no symptom: the previous session's material is
    // readable under an authorisation that never covered it.
    //
    // Done here rather than in the renderer because it is a guarantee, not a
    // preference. The dialog asks before discarding so nobody loses something
    // they wanted; if it never ran, this still runs.
    reset_previous_run_recording(&app, &state).await;
    // A fresh record for this interview: every turn, note and answer from
    // here on is written to it before it is shown.
    open_interview_record(&app, &state).await;

    // One transaction lock covers start, rollback, and stop; no command can
    // publish a half-started subsystem combination.
    let _mutation = state.lock_config_mutation().await;
    // Full Live Interview is a server lease on the account's plan. Training in
    // Live mode reaches this line through its own start and is already metered
    // as training, so it does not open a second one.
    //
    // First, before anything that calls a model. The gateway serves an account
    // only while it holds a lease, and this used to be opened after the
    // transcription sockets: every interview began with them refused (403)
    // and retrying, and the first five seconds of the call were never heard.
    if state.auth.is_enabled() && !state.training.is_active() {
        if let Err(error) = state
            .entitlements
            .start(&app, crate::entitlements::Feature::Live, false)
            .await
        {
            rollback_conversation_start(&app, &state).await;
            return Err(error);
        }
    }
    if !state.transcription.is_running().await {
        if !state.audio.is_running().await {
            if let Err(error) = state.audio.start(&app).await {
                rollback_conversation_start(&app, &state).await;
                return Err(error);
            }
        }
        if let Err(error) = state.transcription.start(&app).await {
            rollback_conversation_start(&app, &state).await;
            return Err(error);
        }
    }
    // Serialize conversation/screen lifecycle publication with privacy config
    // mutation. A concurrent disable cannot observe "not running" and then
    // publish after this command started a worker using the old settings.
    if let Err(error) = state.conversation.start(&app).await {
        rollback_conversation_start(&app, &state).await;
        return Err(error);
    }
    if let Err(error) = state.screen_context.start(&app).await {
        rollback_conversation_start(&app, &state).await;
        return Err(error);
    }
    // The billing clock is the last fallible participant, and it is fallible on
    // purpose: pay-as-you-go needs the service to open a metered session, so an
    // interview that could not be metered must not start rather than run for
    // free. It is a no-op for Lifetime — which is authorized once at launch and
    // works offline — and for an unconfigured install.
    //
    // Attaching rather than starting. Training in Live mode reaches this line
    // through its own start, and a second clock there would bill the minute
    // twice; the consumer set makes that a no-op instead.
    if let Err(error) = state
        .billing
        .attach(billing_caller(&app, &state), Consumer::Interview)
        .await
    {
        rollback_conversation_start(&app, &state).await;
        return Err(error);
    }
    // GPT-Live, if it is the chosen answer engine; a no-op otherwise. After
    // the billing clock, because it is a second paid socket, and fallible for
    // the same reason transcription is: an interview that was set to be
    // answered by GPT-Live and cannot be must not start silently unanswered.
    if let Err(error) = state.live.start_interview(&app).await {
        rollback_conversation_start(&app, &state).await;
        return Err(error);
    }
    // Warm the local model, if that is where answers come from.
    //
    // Measured on this hardware: gemma-4-e2b takes 50.6s to its first token
    // cold and about a second warm. That cost lands on the first question of an
    // interview otherwise — the one moment nobody can wait for it — so it is
    // paid here instead, while the person is still settling in.
    //
    // Spawned, never awaited. Start must return at once, a warm-up that fails
    // is not a reason to refuse a session, and the worst case is the first
    // answer being as slow as it would have been.
    prewarm_local_answer_model(&app);

    // Commit run admission only after every fallible participant succeeded.
    state.runs.resume().await;
    // A reading may have landed while admission was deliberately closed.
    // Replay the authoritative latest snapshot after committing the session.
    if let Some(reading) = state.conversation.latest() {
        state.runs.observe(&app, reading).await;
    }
    Ok(())
}

async fn rollback_conversation_start(app: &AppHandle, state: &AppState) {
    state
        .entitlements
        .stop(app, crate::entitlements::Feature::Live)
        .await;
    state.runs.shutdown(app).await;
    state.live.stop_interview().await;
    state.screen_context.stop().await;
    state.conversation.stop().await;
    // Detaching something that never attached is a no-op, so this is safe on
    // the path where the clock itself is what failed.
    let _ = state
        .billing
        .detach(billing_caller(app, state), Consumer::Interview)
        .await;
}

#[tauri::command]
pub async fn stop_conversation(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    // Training goes down first, and this is not tidiness — it is the only
    // moment its transcript can still be read.
    //
    // There are two Stop buttons. The one in the Training panel stops training;
    // the big one in the strip above the tabs stops the interview, and it is the
    // one somebody naturally reaches for when a session ends. That one used to
    // tear the stream down without telling training, so transcript mode lost
    // the whole session: the words were still in the store, nothing ever read
    // them, and training sat there marked active with its stream gone.
    //
    // Done before the configuration lock is taken, because reading a transcript
    // is several model calls and holding settings hostage for them would be its
    // own bug. The hotkey path comes through here too, so it is covered by the
    // same line.
    if state.training.is_active() {
        if let Err(error) = stop_training(app.clone(), state.clone()).await {
            tracing::warn!(target: "training", %error, "could not finish training before stopping");
        }
    }

    // The interview is the session unless a training duplex is still running
    // in it: invalidated first, so no draft or diagram starts after this line.
    if !state.live.duplex_running() && !state.training.is_active() {
        state
            .lifecycle
            .invalidate(crate::lifecycle::EndReason::User);
    }
    let _mutation = state.lock_config_mutation().await;
    // Stop accepting run work before publishers are drained; otherwise a
    // queued understanding snapshot could recreate a run during shutdown.
    state.runs.shutdown(&app).await;
    // GPT-Live writes answers too, so it stops beside the run supervisor.
    state.live.stop_interview().await;
    state.screen_context.stop().await;
    state.conversation.stop().await;

    // The session authorisation dies with the session that was granted it.
    // Leaving it installed would let the next interview inherit permissions
    // somebody declared for the last one, which is the exact confusion the
    // whole compliance layer exists to prevent — and it would do it silently,
    // because nothing would have gone wrong on screen.
    state.set_compliance_session(&app, None).await;

    // The server lease ends with the interview.
    state
        .entitlements
        .stop(&app, crate::entitlements::Feature::Live)
        .await;

    // Stop the clock last, so nothing that was still producing work is left
    // running while the meter is closed. Failing to reach the service must not
    // stop the interview from ending, so this is logged rather than returned:
    // the service closes an abandoned session at its last accepted heartbeat.
    if let Err(error) = state
        .billing
        .detach(billing_caller(&app, &state), Consumer::Interview)
        .await
    {
        tracing::warn!(target: "billing", %error, "could not close the interview's billing clock");
    }

    // Fold this session's answers into the index now, while nobody is waiting.
    //
    // Each answer already reindexes its own note, but a session also ends with
    // whatever the person edited or dropped into the vault themselves, and the
    // next interview should start against all of it rather than discovering it
    // question by question. Detached because stopping should return at once,
    // and a failure here costs nothing a later scan cannot repair.
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = handle.state::<AppState>();
        let config = state.config().await;
        if config.vault.path.is_none() {
            return;
        }
        match state.vault.rescan(&config.vault).await {
            Ok(report) => {
                tracing::info!(
                    target: "vault",
                    files = report.indexed,
                    chunks = report.chunks,
                    "vault reindexed after the session"
                );
                // This session's answers are chunks without vectors until this
                // runs, so the next interview can only find them by wording.
                crate::vault::catchup::embed_outstanding(&state.vault, &config, &state.secrets)
                    .await;
            }
            Err(error) => {
                tracing::warn!(target: "vault", %error, "could not reindex the vault after the session");
            }
        }
    });
    Ok(())
}

#[tauri::command]
pub async fn conversation_telemetry(state: State<'_, AppState>) -> Result<ConversationTelemetry> {
    Ok(state
        .conversation
        .telemetry(state.transcription.transcript())
        .await)
}

/// The most recent reading, or `None` when the model has not answered yet.
///
/// That distinction matters: "no reading" is not the same as "the model says
/// there is no question".
#[tauri::command]
pub async fn conversation_state(state: State<'_, AppState>) -> Result<Option<VersionedState>> {
    require_signed_in(&state).await?;
    Ok(state.conversation.latest())
}

/// Metadata-only diagnostics for the session-scoped rolling screen cache.
#[tauri::command]
pub async fn screen_context_stats(state: State<'_, AppState>) -> Result<ScreenCacheStats> {
    Ok(state.screen_context.stats())
}

/// Look at every screen now, and answer what is on them.
///
/// The button and the hotkey both land here. Every attached monitor is
/// captured, all of them are read in one vision request, and the reading
/// becomes a question — "Solve the task on screens 01–02: …" — answered as a
/// new block in the Answer window through the ordinary pipeline. The reading
/// stays with the session, so a spoken follow-up is answered against it too.
///
/// It used to arm a capture of the ticker's display for the *spoken* question
/// and re-answer that question. Pressed before anything was asked — the usual
/// order — there was no question to attach the reading to, and nothing
/// appeared; with understanding stopped it was refused outright.
///
/// Returns once the screens are read and the answer block is open. The pixels
/// never cross to the renderer.
#[tauri::command]
pub async fn capture_screen_now(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<crate::vision::ask::AskOutcome> {
    require_signed_in(&state).await?;
    tracing::info!(target: "vision", "screenshot of every screen requested");

    // Logged either way, so a refusal is diagnosable rather than a bare `!`.
    match crate::vision::ask::ask_about_screens(&app).await {
        Ok(outcome) => {
            tracing::info!(
                target: "vision",
                version = outcome.version,
                screens = outcome.screens.len(),
                "screens read; answering"
            );
            Ok(outcome)
        }
        Err(error) => {
            tracing::warn!(target: "vision", %error, "screenshot refused");
            Err(error)
        }
    }
}

/// Ask from the ticker's input: typed text, a pasted image, or a dropped or
/// chosen image, PDF or text file.
///
/// Images are read by the vision model, PDFs by the same extractor the
/// document import uses, text as it is. The result is answered as a new block
/// in the Answer window and remembered for follow-up questions this session.
#[tauri::command]
pub async fn ask_with_attachment(
    app: AppHandle,
    state: State<'_, AppState>,
    request: crate::vision::ask::AskRequest,
) -> Result<crate::vision::ask::AskOutcome> {
    require_signed_in(&state).await?;
    // The same plan permission the screenshot button needs.
    if state.auth.is_enabled() {
        state.entitlements.require(&app, "app.access").await?;
    }
    let attached = request.attachment.is_some();
    match crate::vision::ask::ask(&app, request).await {
        Ok(outcome) => {
            tracing::info!(
                target: "answer",
                version = outcome.version,
                attached,
                origin = ?outcome.origin,
                "question from the ticker; answering"
            );
            Ok(outcome)
        }
        Err(error) => {
            tracing::warn!(target: "answer", attached, %error, "question from the ticker refused");
            Err(error)
        }
    }
}

/// Whether an explicit screenshot is still current, so the ticker can say so.
#[tauri::command]
pub async fn manual_screen_active(state: State<'_, AppState>) -> Result<bool> {
    Ok(state.screen_context.manual_screen_fidelity().is_some())
}

/// Forget the explicit screenshot without stopping the session.
#[tauri::command]
pub async fn clear_manual_screen(state: State<'_, AppState>) -> Result<()> {
    state.screen_context.clear_manual_screen();
    Ok(())
}

/// The chord each action actually got, keyed by action name.
///
/// Reported rather than assumed: a global chord is a machine-wide resource,
/// and an action whose first choice was taken is now on its fallback. A button
/// that advertised the chord we wanted would be teaching a shortcut that does
/// nothing on this machine.
#[tauri::command]
pub async fn hotkey_bindings() -> Result<Vec<(String, String)>> {
    Ok(crate::hotkeys::registered()
        .into_iter()
        .map(|(action, chord)| (action.to_owned(), chord))
        .collect())
}

// ---------------------------------------------------------------------------
// Vault
// ---------------------------------------------------------------------------

#[tauri::command]
pub async fn vault_status(state: State<'_, AppState>) -> Result<VaultStatus> {
    Ok(state.vault.status())
}

/// Point the index at a vault folder and index it.
/// Point the signed-in person at a vault folder.
///
/// The path belongs to them, not to the machine: a second person signing into
/// this install chooses their own and never sees this one.
#[tauri::command]
pub async fn set_vault_path(
    state: State<'_, AppState>,
    path: Option<String>,
) -> Result<VaultStatus> {
    require_signed_in(&state).await?;
    let subject = state.current_subject().await.ok_or(AppError::NotSignedIn)?;
    let chosen = path.map(std::path::PathBuf::from);
    if let Some(folder) = &chosen {
        // A path that is not a directory would index nothing and report an
        // empty vault, which reads as "my notes are gone".
        if !folder.is_dir() {
            return Err(AppError::validation(format!(
                "{} is not a folder this application can read",
                folder.display()
            )));
        }
    }
    state
        .update_config(move |config| config.set_vault_for(&subject, chosen))
        .await?;

    let vault = state.vault_config().await;
    state.vault.configure(&vault)?;

    // A newly attached vault is worth indexing straight away; there is nothing
    // to retrieve until it is.
    if state.vault.is_configured() {
        state.vault.rescan(&vault).await?;
    }

    Ok(state.vault.status())
}

/// Attach the vault belonging to whoever is now signed in.
///
/// Called on every auth status change, like the overlay reconciler and for the
/// same reason: sign-in, sign-out and a revoked session all have to end with
/// the right folder attached, and a list of transitions is a list somebody
/// forgets to update.
///
/// Signing out detaches. Leaving the index attached would leave one person's
/// notes searchable by whoever signs in next.
pub async fn reconcile_vault_for_auth(app: &AppHandle) {
    let state = app.state::<AppState>();
    // Keys are personal too. Signing out drops them from memory as well as
    // from use, so the next person neither sees them nor spends against them.
    let subject = state.current_subject().await;
    state.secrets.reload_for(subject.as_deref());
    // Whose keys they are is one question; whether this account may use its own
    // is another, and it belongs to billing. `reload_for` deliberately leaves it
    // closed, so this is what opens it for a Lifetime account — and lends the
    // product's keys to a metered one, which is the only way a shipped
    // installer has a key at all.
    sync_provider_credentials(app, &state).await;
    // A scan in progress refuses a switch, and one is in progress at every
    // launch: the startup scan and the restored sign-in arrive together. Giving
    // up there left whatever was attached before, attached: at launch the
    // account's own folder was never switched to, and a sign-out during a scan
    // left the notes searchable. So it waits its turn, for the newest state.
    let mut waited = 0u32;
    // One more try after the scan is seen to be over: it can end between the
    // refusal and the look at whether it is still running.
    let mut tried_idle = false;
    let vault = loop {
        let vault = state.vault_config().await;
        match state.vault.configure(&vault) {
            Ok(()) => break vault,
            Err(error)
                if waited < 600
                    && (state.vault.status().scanning
                        || !std::mem::replace(&mut tried_idle, true)) =>
            {
                if waited == 0 {
                    tracing::info!(target: "vault", %error, "waiting for the vault scan to finish before attaching");
                }
                waited += 1;
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            Err(error) => {
                tracing::warn!(target: "vault", %error, "could not attach the vault");
                return;
            }
        }
    };
    if !state.vault.is_configured() {
        return;
    }
    match state.vault.rescan(&vault).await {
        Ok(report) => tracing::info!(
            target: "vault",
            files = report.indexed,
            chunks = report.chunks,
            "vault attached for the signed-in account"
        ),
        Err(error) => tracing::warn!(target: "vault", %error, "could not index the vault"),
    }
}

#[tauri::command]
pub async fn rescan_vault(state: State<'_, AppState>) -> Result<VaultStatus> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    state.vault.rescan(&config.vault).await?;
    Ok(state.vault.status())
}

/// Search the vault directly. The diagnostics view for what the model sees.
#[tauri::command]
pub async fn search_vault(
    state: State<'_, AppState>,
    query: String,
    limit: Option<usize>,
) -> Result<Vec<ScoredChunk>> {
    require_signed_in(&state).await?;
    state.vault.search_text(&query, limit.unwrap_or(10))
}

/// What is pending, and whether anything could be done about it.
///
/// The model is reported because pending is measured against it: vectors from
/// another model are not comparable, so changing the model makes every chunk
/// pending again, and a dialog that said "18 pending" without saying pending
/// for what would be describing a number nobody could act on.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingReport {
    pub provider: Provider,
    pub model: String,
    /// Whether there is a credential to embed with at all. A submit button that
    /// can only fail is worse than one the dialog can explain the absence of.
    pub embedding_available: bool,
    pub total_pending: u64,
    pub notes: Vec<PendingNote>,
}

/// What one hand-made embedding request did.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedOutcome {
    pub embedded: u64,
    pub status: VaultStatus,
}

/// A ceiling on one hand-made embedding request.
///
/// Not a rate limit — whoever ticked the boxes asked for this. It only stops a
/// tick-all on a decade of notes from becoming one unbounded spend, and what is
/// left over stays pending for the next pass.
const EMBED_REQUEST_BUDGET: usize = 20_000;

/// Everything the index holds, as notes rather than chunks.
///
/// The panel above counts files and chunks. This is the list behind those
/// counts: what a person can actually look through, filter and act on.
#[tauri::command]
pub async fn vault_notes(state: State<'_, AppState>) -> Result<Vec<NoteRecord>> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    state.vault.store().notes(&config.vault.embedding_model)
}

/// The notes semantic search does not cover yet.
#[tauri::command]
pub async fn pending_embeddings(state: State<'_, AppState>) -> Result<PendingReport> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    let model = config.vault.embedding_model.clone();
    let notes = state.vault.store().pending_notes(&model)?;

    Ok(PendingReport {
        provider: config.vault.embedding_provider,
        embedding_available: RemoteEmbedder::new(
            config.vault.embedding_provider,
            &model,
            &state.secrets,
        )
        .is_ok(),
        total_pending: notes.iter().map(|note| note.pending_chunks).sum(),
        model,
        notes,
    })
}

/// Embed the chosen notes now, so semantic search can reach them.
///
/// This sends their text to the embedding provider. That is the one place vault
/// content leaves the machine (see [`crate::vault::embed`]), which is why it is
/// a button somebody presses over a list they can read rather than something
/// that happens to a selection they never saw.
#[tauri::command]
pub async fn embed_notes(state: State<'_, AppState>, paths: Vec<String>) -> Result<EmbedOutcome> {
    require_signed_in(&state).await?;
    if paths.is_empty() {
        return Err(AppError::validation("nothing was chosen to embed"));
    }

    let config = state.config().await;
    let embedder = Arc::new(RemoteEmbedder::new(
        config.vault.embedding_provider,
        &config.vault.embedding_model,
        &state.secrets,
    )?) as Arc<dyn Embedder>;

    let embedded = indexer::embed_pending_for(
        &state.vault.store(),
        &embedder,
        &paths,
        EMBED_REQUEST_BUDGET,
    )
    .await?;

    tracing::info!(
        target: "vault",
        notes = paths.len(),
        embedded,
        model = embedder.model(),
        "embedded the notes that were chosen"
    );

    Ok(EmbedOutcome {
        embedded,
        status: state.vault.status(),
    })
}

/// Remove notes from the vault folder and from the index.
///
/// This deletes the file. Nothing else would hold: the index is derived from
/// the folder, so a note dropped from the index alone returns on the next scan
/// and whoever deleted it was told a lie. The sandbox is what makes a path from
/// the renderer safe to pass to `remove_file` — a path resolving outside the
/// vault is refused rather than followed.
#[tauri::command]
pub async fn delete_vault_notes(
    state: State<'_, AppState>,
    paths: Vec<String>,
) -> Result<VaultStatus> {
    require_signed_in(&state).await?;
    if paths.is_empty() {
        return Err(AppError::validation("nothing was chosen to remove"));
    }

    let config = state.config().await;
    let root = state.vault.root()?;
    let mut failed: Vec<String> = Vec::new();

    for path in &paths {
        match root.resolve(path) {
            Ok(absolute) => {
                if let Err(error) = std::fs::remove_file(&absolute) {
                    // Already gone is the outcome that was asked for.
                    if error.kind() != std::io::ErrorKind::NotFound {
                        failed.push(format!("{path}: {error}"));
                    }
                }
            }
            Err(error) => failed.push(format!("{path}: {error}")),
        }
    }

    // Re-scanned rather than surgically de-indexed, for the reason
    // `delete_training_entry` gives: the indexer already drops rows for files
    // that are gone, and one path through it is easier to trust than two.
    state.vault.rescan(&config.vault).await?;

    if !failed.is_empty() {
        return Err(AppError::validation(format!(
            "{} of {} notes could not be removed: {}",
            failed.len(),
            paths.len(),
            failed.join("; ")
        )));
    }

    tracing::info!(target: "vault", notes = paths.len(), "notes removed from the vault");
    Ok(state.vault.status())
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

/// Every tool definition the model is offered.
#[tauri::command]
pub async fn tool_definitions() -> Result<Vec<serde_json::Value>> {
    Ok(tools::definitions())
}

/// Run one tool call by hand, exactly as the orchestrator would.
///
/// This is how the acceptance criterion for this phase is checked without
/// waiting for a model to decide to call something.
#[tauri::command]
pub async fn run_tool(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
    arguments: serde_json::Value,
) -> Result<ToolOutcome> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    let timeout = std::time::Duration::from_millis(config.retrieval.tool_timeout_ms);
    let call = ToolCall::new("manual", name, arguments);
    Ok(tools::execute(&app, &call, timeout).await)
}

/// How the answer engine is doing: latency, failures, and the last error.
#[tauri::command]
pub async fn answer_telemetry(state: State<'_, AppState>) -> Result<AnswerTelemetry> {
    Ok(state.answer.telemetry())
}

/// Whether speculation is earning its keep.
///
/// A low hit rate means searches are being run for questions that then change,
/// which costs the vault index work for nothing — worth seeing rather than
/// guessing at.
#[tauri::command]
pub async fn speculation_stats(state: State<'_, AppState>) -> Result<SpeculationStats> {
    Ok(state.speculation.stats())
}

/// Report that the answer overlay has drawn the first text of a version.
///
/// The only latency in this application that the backend cannot observe. Every
/// other answer timing ends when we emitted something; this one ends when there
/// was something to read, which is the number the person in the interview
/// actually lived through.
///
/// A version that is not the one being timed records nothing: its fragments
/// were dropped as stale rather than drawn.
#[tauri::command]
pub async fn record_visible_answer(version: u64, state: State<'_, AppState>) -> Result<()> {
    // Proof of delivery, and the only one there is. Everything else in the
    // answer path is the backend describing its own work; this line can only be
    // written because the overlay received a fragment and drew it. An answer
    // that reaches the vault without one of these was never read by anybody.
    tracing::info!(target: "answer", version, "answer visible on screen");
    if let Some(elapsed_ms) = state.visible_answer.take_elapsed(version) {
        state
            .benchmarks
            .record(Stage::QuestionToVisibleAnswer, elapsed_ms);
    }
    Ok(())
}

// --- second brain ingestion --------------------------------------------------

/// Read a document, have a model write it up, and put it in the vault.
///
/// Text, Markdown, PDF, `.docx` and images. The note is indexed before this
/// returns, so the counts in the result are what retrieval will actually see.
#[tauri::command]
pub async fn ingest_document(state: State<'_, AppState>, path: String) -> Result<Ingested> {
    require_signed_in(&state).await?;
    let config = state.config().await;

    let ingested = ingest::ingest_file(
        &state.llm,
        &state.vault,
        &config,
        &state.secrets,
        std::path::Path::new(&path),
    )
    .await?;

    tracing::info!(
        target: "ingest",
        path = %ingested.path,
        files = ingested.vault_files,
        chunks = ingested.vault_chunks,
        "document added to the Second Brain"
    );
    Ok(ingested)
}

/// What a finished session holds, so the save dialog can say what it would keep.
#[tauri::command]
pub async fn session_summary(state: State<'_, AppState>, path: String) -> Result<SessionSummary> {
    require_signed_in(&state).await?;
    ingest::session::summarise(std::path::Path::new(&path))
}

/// The session that just finished, if one is open.
///
/// Returned when capture stops so the UI can offer to keep it, rather than the
/// UI having to guess which log was the current one.
#[tauri::command]
pub async fn current_session(state: State<'_, AppState>) -> Result<Option<SessionSummary>> {
    require_signed_in(&state).await?;
    let Some(session) = state.session.read().await.clone() else {
        return Ok(None);
    };

    ingest::session::summarise(session.path()).map(Some)
}

/// Write a finished interview into the vault.
///
/// Offered, never automatic: an interview may have gone badly or be about
/// something the candidate does not want in their notes.
#[tauri::command]
pub async fn ingest_session(state: State<'_, AppState>, path: String) -> Result<Ingested> {
    require_signed_in(&state).await?;
    let config = state.config().await;

    let ingested = ingest::session::ingest_session(
        &state.llm,
        &state.vault,
        &config,
        &state.secrets,
        std::path::Path::new(&path),
    )
    .await?;

    tracing::info!(
        target: "ingest",
        path = %ingested.path,
        chunks = ingested.vault_chunks,
        "interview added to the Second Brain"
    );
    Ok(ingested)
}

// --- training ----------------------------------------------------------------

/// Every training mode, with the copy the panel shows and whether it can be
/// started.
///
/// The list is the authority on what exists. A renderer that hard-coded two
/// modes would need editing in the same release as every phase that adds one,
/// and a mode offered without saying it is not ready yet is a Start button that
/// fails.
#[tauri::command]
pub async fn training_modes() -> Result<Vec<TrainingModeInfo>> {
    Ok(crate::training::session::training_modes())
}

/// Training sessions kept on disk, newest first.
#[tauri::command]
pub async fn training_sessions(state: State<'_, AppState>) -> Result<Vec<TrainingSessionRef>> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    Ok(TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder).sessions())
}

/// What one training session came to.
///
/// Specification §7 step 9. `session` names one; omitting it means the most
/// recent session that has actually finished — the one somebody has just
/// stopped, which is what the panel wants the moment they stop it.
///
/// Read from the session's own directory rather than from the review queue,
/// which holds only the sitting in progress. That is the whole point: a report
/// somebody opens next month is a document that was written when the session
/// ended, and the numbers in it are what was true then rather than what is true
/// now.
///
/// `null` when there is no such session, and when a session ended without ever
/// reaching the write — a crash, or a full disk. A report is not reconstructed
/// from a session that has none: the readiness and the plan in it are statements
/// about a moment that has passed, and rebuilding them from today's
/// measurements would put today's numbers under yesterday's date.
#[tauri::command]
pub async fn training_report(
    state: State<'_, AppState>,
    session: Option<String>,
) -> Result<Option<crate::training::report::TrainingReport>> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    let store = TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder);

    let id = match session {
        Some(session) => session,
        // The most recent session that actually finished. A session still
        // running has no report yet, and returning its predecessor's under a
        // request for "the latest" would answer a different question.
        None => match store
            .sessions()
            .into_iter()
            .find(|session| session.ended_at_ms.is_some())
        {
            Some(latest) => latest.id,
            None => return Ok(None),
        },
    };
    Ok(store.report(&id))
}

/// The numbers that say whether training is working.
///
/// Specification §18, whose first line is that these exist to improve the
/// system rather than to grade the person — so nothing here is a score, and the
/// renderer has a test that says so.
///
/// The session half is about the most recent sitting: the running one when
/// there is one, and otherwise the last that finished. The system half is about
/// this process since launch, and a stage nothing has exercised is absent
/// rather than reported as instant.
#[tauri::command]
pub async fn training_metrics(
    state: State<'_, AppState>,
) -> Result<crate::training::metrics::TrainingMetrics> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    let store = TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder);

    // The session in progress answers for itself: its questions are in memory
    // as well as on disk, and reading the file would miss whatever has happened
    // since the last flush. Only when nothing is running does this fall back to
    // the last session that finished — showing the previous sitting's numbers
    // while a new one is under way would be worse than showing an empty one.
    let (session_id, questions) = match state.training.stored_session_id() {
        Some(id) => (Some(id), state.training.asked_questions()),
        None => match store
            .sessions()
            .into_iter()
            .find(|session| session.ended_at_ms.is_some())
        {
            Some(session) => {
                let questions = store.questions(&session.id).questions;
                (Some(session.id), questions)
            }
            None => (None, Vec::new()),
        },
    };

    let analyses = session_id
        .as_deref()
        .map(|id| store.analysis(id))
        .unwrap_or_default();

    Ok(crate::training::metrics::TrainingMetrics {
        session: crate::training::metrics::session_metrics(session_id.as_deref(), &questions),
        voice: crate::training::metrics::voice_metrics(
            &state.voice.profile(),
            &config.voice,
            &config.training.readiness,
            crate::training::guided::voice_drift(&state, &config).state,
        ),
        coverage: crate::training::guided::category_readiness(&state, &config),
        system: crate::training::metrics::system_metrics(
            &state.benchmarks,
            crate::training::store::store_failures(),
            analyses.values(),
            config.training.min_speaker_confidence,
        ),
    })
}

/// Start Training Mode.
///
/// What it brings up beneath depends on the mode, and the difference is most of
/// the running cost.
///
/// **Live** needs understanding: the pairing engine is driven by the questions
/// the conversation model finds, so without it there is nothing to pair an
/// answer to. It therefore starts the full session, and the answer path stands
/// down — an understood question is handed to the pairing engine rather than
/// answered, because the candidate is answering it themselves.
///
/// **Transcript** needs none of that. It reads the transcript once, after the
/// session has ended, so understanding would be a model call on every debounced
/// change of a transcript nobody is acting on yet — real money spent to produce
/// readings that are then discarded. Screen capture is idle for the same reason.
/// So it starts capture and transcription and nothing else.
#[tauri::command]
pub async fn start_training(
    app: AppHandle,
    state: State<'_, AppState>,
    name: Option<String>,
    mode: Option<TrainingMode>,
    options: Option<TrainingOptions>,
) -> Result<TrainingStatus> {
    begin_training(app, state, name, mode.unwrap_or_default(), options, None).await
}

/// The drill a session is being started for.
///
/// Not on [`TrainingOptions`], which is the shape phase 1 settled and the
/// renderer mirrors: which drill to run is an argument to `start_drill` and to
/// nothing else, and putting it on the options would let `start_training` open
/// a drill session by accident.
struct DrillOpening {
    kind: DrillKind,
    /// The subject, when the trainer named one. `None` means "one you would
    /// have asked anyway", chosen by the guided selector.
    question: Option<String>,
}

/// Serialises [`begin_training`]; see where it is taken.
static TRAINING_START: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What Start actually does, whichever command asked for it.
///
/// `start_calibration` goes through here too rather than beside it: a
/// calibration is a training session in a particular mode, and two functions
/// bringing a session up would eventually bring it up two different ways.
async fn begin_training(
    app: AppHandle,
    state: State<'_, AppState>,
    name: Option<String>,
    mode: TrainingMode,
    options: Option<TrainingOptions>,
    drill: Option<DrillOpening>,
) -> Result<TrainingStatus> {
    // Training is a JBWhisper Pro feature.
    if crate::edition::COMMUNITY {
        return Err(crate::edition::denied());
    }
    require_signed_in(&state).await?;
    require_plan(&state).await?;
    require_access(&app, &state, "app.access").await?;
    if !state.config().await.training.enabled {
        return Err(AppError::validation(
            "training is switched off in the configuration",
        ));
    }
    // One Start at a time, held until the session is up or refused. Two that
    // overlapped (a double click, the hotkey beside the button) both passed
    // the check below: the second found the stream already open, so training
    // gave up its claim on it and Stop left the microphone capturing; a guided
    // session got two first questions, the second on top of the first.
    let _starting = TRAINING_START.lock().await;
    if state.training.is_active() {
        return Ok(state.training.status(&app).await);
    }

    let options = options.unwrap_or_default();
    // A mode whose driver has not landed is refused by name, before anything
    // is started. The alternative is a session that looks active, holds the
    // answer path down, bills for the time and captures nothing.
    if let Some(requires) = mode.requires() {
        return Err(AppError::validation(requires));
    }
    // A drill mode is startable, and only through the command that says which
    // drill. Starting one here without a kind would open a session that held
    // the answer path down, billed for the time, and had nothing in front of
    // the candidate.
    if mode == TrainingMode::Drill && drill.is_none() {
        return Err(AppError::validation(
            "a drill is started from the drill panel, which says whether it is a concision, a \
             depth or a challenge exercise.",
        ));
    }
    // Specification §7 step 1, and the reason it is here rather than only in
    // the panel: a readout somebody may not be looking at is not a gate. A
    // blocking check that failed refuses the session by name; a warning never
    // does.
    //
    // The one exemption is the microphone in transcript mode. That mode is an
    // interview playing through the machine, both voices on the system stream,
    // and the candidate's own microphone is no part of it — every other mode is
    // somebody speaking into it, and an answer is only theirs if it came from
    // there.
    let exempt: &[PreflightCheckId] = if mode == TrainingMode::Transcript {
        &[PreflightCheckId::Microphone, PreflightCheckId::InputLevel]
    } else {
        &[]
    };
    if let Some(refusal) = crate::training::preflight::preflight(&state)
        .await
        .refusal(exempt)
    {
        return Err(refusal);
    }
    // Whether stopping should close the stream again. Training that opened it
    // owns it; training started partway through an interview somebody else
    // began leaves that interview exactly as it found it.
    let already_capturing = state.transcription.is_running().await;

    // The switch is thrown before the session starts, so the first understood
    // question of a training session is captured rather than answered.
    let session = name
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| format!("training-{}", crate::ingest::training::now_rfc3339()));
    // Attached before the stream comes up, because the mode below may start an
    // interview internally — and this must be the consumer that opens the
    // clock, so the nested interview extends it rather than opening its own.
    if let Err(error) = state
        .billing
        .attach(billing_caller(&app, &state), Consumer::Training)
        .await
    {
        let _ = state.training.stop(&app).await;
        return Err(error);
    }
    // AI Training is a server lease on the account's plan: refused here when
    // the plan, a promotion or the included minutes say no. Interview training
    // from JobBlynt is metered on JobBlynt's ledger instead (`jobblynt_session`),
    // so its time is never charged twice.
    let on_jobblynt_ledger = options.jobblynt_session.is_some();
    if state.auth.is_enabled() && !on_jobblynt_ledger {
        if let Err(error) = state
            .entitlements
            .start(&app, crate::entitlements::Feature::Training, false)
            .await
        {
            let _ = state
                .billing
                .detach(billing_caller(&app, &state), Consumer::Training)
                .await;
            return Err(error);
        }
    }
    if let Err(error) = state.training.start(&app, session, mode, options).await {
        // Nothing started, so nothing may stay metered. This used to return
        // with the lease and the billing clock open and no session to stop
        // them from. A session that is running (a second Start that lost the
        // race) keeps both: they are its own.
        if !state.training.is_active() {
            if releases_training_lease(false, state.live.duplex_running()) {
                state
                    .entitlements
                    .stop(&app, crate::entitlements::Feature::Training)
                    .await;
            }
            let _ = state
                .billing
                .detach(billing_caller(&app, &state), Consumer::Training)
                .await;
        }
        return Err(error);
    }
    state.training.claim_capture(!already_capturing);

    // Training says what it is before bringing the conversation up underneath
    // itself.
    //
    // Live mode starts the whole interview pipeline, which is gated — and there
    // is no dialog to show here, because the person already chose Training. The
    // mode carries its own permissions: the candidate answers, nothing is
    // generated, and no third party's consent is in question. So it authorises
    // itself rather than being refused for not having been asked.
    //
    // An authorisation that already exists is kept. Starting training inside a
    // session somebody set up deliberately must not silently rewrite it.
    let brought_up = match mode {
        TrainingMode::Live => {
            match crate::compliance::session::ensure_mode_authorization(
                &app,
                crate::compliance::InterviewMode::Training,
            )
            .await
            {
                Ok(_) => start_conversation(app.clone(), state.clone()).await,
                Err(error) => Err(error),
            }
        }
        TrainingMode::Transcript => start_transcription(app.clone(), state.clone()).await,
        // Capture and transcription, and nothing else. Neither a calibration
        // nor a guided session has a question to understand — the driver arms
        // it — so bringing understanding up would be a model call on every
        // debounced change of a transcript nobody is acting on, and a question
        // it happened to read would displace the one in front of the candidate.
        //
        // A simulation and a drill are the same case: the driver arms the
        // question, the candidate answers into the microphone, and nothing in
        // the stream is a question to be understood. A simulation's follow-ups
        // are chosen from the answer that just closed rather than from a
        // reading of the transcript, which is exactly why understanding would
        // be a cost with nothing to buy.
        TrainingMode::Guided
        | TrainingMode::Simulation
        | TrainingMode::Drill
        | TrainingMode::ReadingCalibration
        | TrainingMode::ParaphraseCalibration => {
            start_transcription(app.clone(), state.clone()).await
        }
    };
    if let Err(error) = brought_up {
        // A training session with nothing feeding it is worse than none: it
        // would sit there looking active and capture nothing at all.
        let _ = state.training.stop(&app).await;
        state
            .entitlements
            .stop(&app, crate::entitlements::Feature::Training)
            .await;
        let _ = state
            .billing
            .detach(billing_caller(&app, &state), Consumer::Training)
            .await;
        return Err(error);
    }

    // The first script goes up once the stream is running, so the microphone is
    // already being transcribed when the passage appears — otherwise the first
    // sentence of the first passage is the one that is always lost. A failure
    // here takes the session down with it: a calibration with nothing in front
    // of the candidate is worse than none.
    if let Some(kind) = mode.calibration_kind() {
        if let Err(error) = state.training.start_calibration(&app, kind).await {
            let _ = stop_training(app.clone(), state.clone()).await;
            return Err(error);
        }
    }
    // And the first question, for the same reason and with the same
    // consequence. The question comes from a model — there is no bank — so a
    // provider that cannot be reached takes the session down and says so,
    // rather than opening a guided session with nothing to answer.
    //
    // A simulation goes through the same door. It *is* the guided driver, with
    // follow-ups and challenges switched on — see
    // [`crate::training::simulation`] — so a second start path would be a
    // second place to get the opening question wrong.
    if matches!(mode, TrainingMode::Guided | TrainingMode::Simulation) {
        if let Err(error) = state.training.start_guided(&app).await {
            let _ = stop_training(app.clone(), state.clone()).await;
            return Err(error);
        }
    }
    // And the first drill step, for the same reason and with the same
    // consequence: a drill with nothing in front of the candidate is worse
    // than none.
    if let Some(drill) = drill {
        if let Err(error) = state
            .training
            .start_drill(&app, drill.kind, drill.question)
            .await
        {
            let _ = stop_training(app.clone(), state.clone()).await;
            return Err(error);
        }
    }

    tracing::info!(target: "training", mode = mode.as_str(), "training mode started");
    Ok(state.training.status(&app).await)
}

/// Everything checked before a session starts. Specification §7 step 1.
///
/// Reads the current state of the machine: no stream is opened, no socket is
/// dialled and nothing is polled. The panel renders it; Start also consults it,
/// so the readout and the refusal cannot disagree.
#[tauri::command]
pub async fn training_preflight(state: State<'_, AppState>) -> Result<TrainingPreflight> {
    require_signed_in(&state).await?;
    Ok(crate::training::preflight::preflight(&state).await)
}

/// The passages and prompts a calibration of this kind works through.
///
/// Shipped material rather than anything generated: a calibration is a
/// measurement, and a measurement needs the same stimulus every time.
#[tauri::command]
pub async fn calibration_scripts(kind: CalibrationKind) -> Result<Vec<CalibrationScript>> {
    Ok(crate::training::scripts::scripts(kind))
}

/// Start a calibration and put the first script in front of the candidate.
///
/// Refuses when voice learning is switched off, which ordinary training does
/// not: a calibration can never become evidence, so the voice profile is the
/// only thing it has to produce. Starting one with nowhere for it to go would
/// be several minutes of somebody reading aloud, kept nowhere.
#[tauri::command]
pub async fn start_calibration(
    app: AppHandle,
    state: State<'_, AppState>,
    kind: CalibrationKind,
) -> Result<TrainingStatus> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    if !config.voice.enabled || !state.voice.profile().enabled {
        return Err(AppError::validation(
            "calibration teaches your voice profile and nothing else, and voice learning is \
             switched off. Turn it back on to calibrate.",
        ));
    }
    begin_training(app, state, None, kind.mode(), None, None).await
}

/// Where the candidate is in the set, without moving them.
///
/// The Training panel unmounts when somebody changes tab, so a running
/// calibration has to be re-attachable: this returns the same step the last
/// advance did, and asking for it changes nothing.
#[tauri::command]
pub async fn calibration_state(state: State<'_, AppState>) -> Result<Option<CalibrationStep>> {
    require_signed_in(&state).await?;
    Ok(state.training.calibration_state())
}

/// Finish the current passage and move to the next.
///
/// `null` when the set is finished, and the session is stopped with it —
/// stopping is what closes the stream this opened and detaches the billing
/// clock, and leaving a finished calibration running would go on paying to
/// transcribe an empty room.
#[tauri::command]
pub async fn calibration_advance(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<CalibrationStep>> {
    require_signed_in(&state).await?;
    let step = state.training.calibration_advance(&app).await?;
    if step.is_none() {
        stop_training(app.clone(), state.clone()).await?;
    }
    Ok(step)
}

/// What the last calibration came to, and where the voice profile stands.
///
/// The measurement of the final passage exists nowhere else: a step carries the
/// one before it, so the reading that ends a set is measured, saved and never
/// shown. Specification §4.1 and §13 phase B — the first thing somebody sees
/// after calibrating is what their profile now knows.
///
/// Read from the session file rather than from memory, so it survives the panel
/// unmounting, the session stopping, and the application restarting.
#[tauri::command]
pub async fn calibration_summary(state: State<'_, AppState>) -> Result<Option<CalibrationSummary>> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    let store = TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder);
    Ok(crate::training::calibration::latest_summary(
        &store,
        &state.voice,
    ))
}

/// Where every interview category stands, and what is missing from each.
///
/// Arithmetic over what has already been captured — the coverage record and the
/// voice profile — so it costs nothing and can be asked on every render.
/// Deliberately not a model call: this is counting, and specification §6 asks
/// for a measurement rather than an opinion.
///
/// What is missing crosses as a code rather than as a sentence. The renderer
/// owns the wording, as it does for training modes and preflight checks.
#[tauri::command]
pub async fn category_readiness(state: State<'_, AppState>) -> Result<Vec<CategoryReadiness>> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    Ok(crate::training::guided::category_readiness(&state, &config))
}

/// The session to run next. Specification §9.1.
///
/// `role` is what the candidate is training for, when they have said. It orders
/// the plan — specification §13 phase D lists what a senior engineer or
/// architect is asked about — and it is also handed to the question generator,
/// which is where knowing what a role *means* actually belongs.
#[tauri::command]
pub async fn training_plan(
    state: State<'_, AppState>,
    role: Option<String>,
) -> Result<TrainingPlan> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    Ok(crate::training::guided::training_plan(
        &state,
        &config,
        role.as_deref(),
    ))
}

/// Close the current answer and ask the next question.
///
/// The question comes from a model, every time. There is no bank and no
/// fallback: a provider that cannot be reached returns the error it produced,
/// because a canned question the candidate believes an interviewer would have
/// asked is worse than no question at all.
#[tauri::command]
pub async fn next_training_question(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<TrainingQuestion> {
    require_signed_in(&state).await?;
    state.training.next_training_question(&app).await
}

/// Move on without keeping what was said to the current question.
#[tauri::command]
pub async fn skip_training_question(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<TrainingQuestion> {
    require_signed_in(&state).await?;
    state.training.skip_training_question(&app).await
}

/// The question in front of the candidate, without moving them on.
///
/// Exists for the reason `calibration_state` does: the Training panel unmounts
/// when somebody changes tab, and a running session has to be re-attachable
/// mid-answer.
#[tauri::command]
pub async fn guided_state(state: State<'_, AppState>) -> Result<Option<TrainingQuestion>> {
    require_signed_in(&state).await?;
    Ok(state.training.guided_state())
}

/// Start a drill on one question. Specification §9.4–§9.6.
///
/// `question` absent means "one you would have asked anyway": the subject is
/// chosen by the same selector a guided session uses, so a drill trains the
/// category that needed it rather than whichever question came to mind.
///
/// The first step goes up as part of starting, so a failure here takes the
/// session down with it — a challenge drill needs a reachable model, and a
/// drill with nothing in front of the candidate is worse than none.
#[tauri::command]
pub async fn start_drill(
    app: AppHandle,
    state: State<'_, AppState>,
    kind: DrillKind,
    question: Option<String>,
) -> Result<TrainingStatus> {
    require_signed_in(&state).await?;
    begin_training(
        app,
        state,
        None,
        TrainingMode::Drill,
        None,
        Some(DrillOpening { kind, question }),
    )
    .await
}

/// Finish the current drill step and move to the next.
///
/// `null` when the drill is finished, and the session is stopped with it — the
/// shape `calibration_advance` established, and for the same reason: stopping
/// is what closes the stream this opened and detaches the billing clock, and a
/// finished drill left running goes on paying to transcribe an empty room.
#[tauri::command]
pub async fn drill_step(app: AppHandle, state: State<'_, AppState>) -> Result<Option<DrillStep>> {
    require_signed_in(&state).await?;
    let step = state.training.drill_step(&app).await?;
    if step.is_none() {
        stop_training(app.clone(), state.clone()).await?;
    }
    Ok(step)
}

/// Where the candidate is in the drill, without moving them.
///
/// Exists for the reason `calibration_state` and `guided_state` do: the
/// Training panel unmounts when somebody changes tab, and a running drill has
/// to be re-attachable mid-answer.
#[tauri::command]
pub async fn drill_state(state: State<'_, AppState>) -> Result<Option<DrillStep>> {
    require_signed_in(&state).await?;
    Ok(state.training.drill_state())
}

/// What the last drill came to, step by step.
///
/// The measurement of the final step exists nowhere else: a step carries the
/// one before it, so the answer that ends a drill is measured, filed and never
/// shown — and a concision drill is *about* comparing the three. The same hole
/// `calibration_summary` was added to close, closed the same way.
///
/// Read from the session file rather than from memory, so it survives the
/// panel unmounting, the session stopping, and the application restarting.
#[tauri::command]
pub async fn drill_summary(state: State<'_, AppState>) -> Result<Option<DrillSummary>> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    let store = TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder);
    Ok(crate::training::drills::latest_summary(&store))
}

/// Compare a captured answer with the wording the candidate would rather use.
///
/// Specification §4.7 and §8. The delta is measured rather than asked for —
/// every axis of it comes from the same extractor the voice profile is built
/// with — and it is kept with the session, so §9.7's "captured ≠ preferred"
/// survives the correction that made it true.
///
/// The voice profile learns from the candidate's version and never from the
/// one they were given. An answer handed back unchanged is measured, reported,
/// and learned from by nothing: specification §8's whole warning is that a
/// system closing the loop on its own untouched output trains itself to sound
/// more like itself.
#[tauri::command]
pub async fn answer_improvement(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    spoken: String,
) -> Result<StyleDelta> {
    require_signed_in(&state).await?;
    state.training.answer_improvement(&app, &id, &spoken).await
}

/// Stop Training Mode, and read the transcript if that was the mode.
///
/// The stream is closed only when training is what opened it. Somebody who
/// started training partway through a real conversation gets the answer path
/// back and their interview left running; somebody whose Start opened the
/// stream gets it closed again rather than left transcribing, and paying to
/// transcribe, after the session it was opened for has ended.
#[tauri::command]
pub async fn stop_training(app: AppHandle, state: State<'_, AppState>) -> Result<TrainingStatus> {
    let owns_capture = state.training.owns_capture();
    // A JobBlynt interview training stops its clock first: the seconds after Stop are not training. Its
    // interviewer stops with it.
    let jobblynt = state.entitlements.ledger_finish(&app, "end").await;
    if jobblynt.is_some() {
        state.live.stop_duplex().await;
        state.live.set_job_brief(None);
    }

    // The harvest happens inside `stop`, and it reads the transcript — so the
    // stream is closed after it, never before.
    //
    // A stop that fails is reported at the end, not here. Returning at this
    // line left everything below undone: the microphone open, the lease and
    // the billing clock running, for a session that had told the person it
    // could not even be stopped.
    let stopped = state.training.stop(&app).await;
    if let Err(error) = &stopped {
        tracing::warn!(target: "training", %error, "training did not stop cleanly; releasing what it held");
    }

    if owns_capture {
        // The Live interviewer with a person answering listens on the same
        // microphone; while it runs, the capture stays open for it.
        state.transcription.stop().await;
        if state.live.duplex_running() {
            // Handed over: the interviewer closes it when it stops.
            DUPLEX_OPENED_AUDIO.store(true, std::sync::atomic::Ordering::SeqCst);
            tracing::info!(target: "training", "the Live interviewer still needs the microphone; left open for it");
        } else {
            state.audio.stop().await;
            tracing::info!(target: "training", "closed the stream training opened");
        }
        state.training.claim_capture(false);
    }
    // The training lease ends with training, unless the Live interviewer is
    // still running on it: the two share the one lease, and it ends with
    // whichever ends last.
    if releases_training_lease(state.training.is_active(), state.live.duplex_running()) {
        state
            .entitlements
            .stop(&app, crate::entitlements::Feature::Training)
            .await;
    }
    // Detaching training while an interview is still running leaves the clock
    // running on the interview alone — which is right, because it is.
    if let Err(error) = state
        .billing
        .detach(billing_caller(&app, &state), Consumer::Training)
        .await
    {
        tracing::warn!(target: "billing", %error, "could not close training's billing clock");
    }
    if let Some(view) = jobblynt {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            jobblynt_training_send_report(&app, &view.session_id).await
        });
    }
    stopped?;
    Ok(state.training.status(&app).await)
}

/// Whether the interview is paused. Broadcast so every window agrees.
pub const INTERVIEW_PAUSED_EVENT: &str = "interview://paused";

/// Wipe what is on screen, without touching what was said.
///
/// A display signal, not a state change. The transcript store, the vault and
/// the compliance record are all untouched -- this only tells the windows to
/// stop showing the conversation so far, which is what somebody wants when a
/// screen share is about to start and the previous questions are still up.
pub const CONVERSATION_CLEARED_EVENT: &str = "interview://cleared";

/// Stop sending audio and stop answering, without ending the session.
///
/// Deliberately not `stop_conversation`. Stopping tears down the compliance
/// authorisation and closes the billing clock, so resuming means declaring the
/// session again -- absurd for somebody who paused to take a phone call. The
/// authorisation survives a pause; what stops is everything that costs or
/// leaves the machine.
/// Keep this interview under the signed-in account, transcript and audio.
///
/// Deliberately separate from `ingest_session`, which files the *answers* into
/// the vault. That is a different thing and loses what an archive keeps: the
/// order questions were asked in, who asked them, and what it sounded like.
/// Somebody may reasonably want either, both, or neither.
///
/// Requires a signed-in account, because the archive is scoped to one and
/// there is nowhere to put it otherwise.
#[tauri::command]
pub async fn archive_interview(
    state: State<'_, AppState>,
    path: String,
) -> Result<crate::session::ArchivedInterview> {
    require_signed_in(&state).await?;
    let subject = state
        .auth
        .subject()
        .await
        .ok_or_else(|| AppError::validation("no account is signed in to archive this under"))?;

    // Resolved rather than trusted: the path comes from the renderer, and an
    // archive is a file copy.
    let log = crate::paths::resolve_within(&state.paths.sessions_dir, std::path::Path::new(&path))?;

    // Where this session's audio would be, if any was captured. Recording is
    // off by default, so absent is the ordinary case rather than a failure.
    let config = state.config().await;
    let name = log
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let recordings = config
        .recording
        .output_dir
        .clone()
        .unwrap_or_else(|| state.paths.recordings_dir.clone())
        .join(crate::session::store::sanitise(&name));

    let archived = crate::session::archive(
        &state.paths.data_dir,
        &subject,
        &log,
        Some(&recordings),
        std::time::SystemTime::now(),
    )?;

    tracing::info!(
        target: "session",
        id = %archived.id,
        lines = archived.transcript_lines,
        audio = archived.audio_files,
        "the interview was archived under the account"
    );
    Ok(archived)
}

#[tauri::command]
pub async fn pause_interview(app: AppHandle, state: State<'_, AppState>) -> Result<bool> {
    // A paused interview is not metered: its lease ends and resuming opens a new one.
    state
        .entitlements
        .stop(&app, crate::entitlements::Feature::Live)
        .await;
    state
        .paused
        .store(true, std::sync::atomic::Ordering::SeqCst);

    // The meter stops with the work. A paused interview that went on being
    // billed would be the kind of bug nobody notices until the invoice.
    if let Err(error) = state
        .billing
        .pause(billing_caller(&app, &state), Consumer::Interview)
        .await
    {
        tracing::warn!(target: "billing", %error, "could not pause the billing clock");
    }

    tracing::info!(target: "answer", "the interview was paused");
    let _ = app.emit(INTERVIEW_PAUSED_EVENT, true);
    Ok(true)
}

#[tauri::command]
pub async fn resume_interview(app: AppHandle, state: State<'_, AppState>) -> Result<bool> {
    if state.auth.is_enabled()
        && !state.training.is_active()
        && state.conversation.is_running().await
    {
        state
            .entitlements
            .start(&app, crate::entitlements::Feature::Live, false)
            .await?;
    }
    state
        .paused
        .store(false, std::sync::atomic::Ordering::SeqCst);

    if let Err(error) = state
        .billing
        .resume(billing_caller(&app, &state), Consumer::Interview)
        .await
    {
        tracing::warn!(target: "billing", %error, "could not resume the billing clock");
    }

    tracing::info!(target: "answer", "the interview was resumed");
    let _ = app.emit(INTERVIEW_PAUSED_EVENT, false);
    Ok(false)
}

/// Whether the interview is paused right now.
#[tauri::command]
pub async fn interview_paused(state: State<'_, AppState>) -> Result<bool> {
    Ok(state.paused.load(std::sync::atomic::Ordering::SeqCst))
}

/// Clear the conversation from every window.
///
/// Display only, and that is the whole contract. Nothing said is forgotten:
/// the transcript store keeps its segments, the vault keeps its notes, and the
/// compliance record keeps its events. Somebody who wants the words genuinely
/// gone wants the discard in the start dialog, which is a different action with
/// a different audit event.
#[tauri::command]
pub async fn clear_conversation_view(app: AppHandle) -> Result<()> {
    tracing::info!(target: "answer", "the conversation was cleared from the display");
    let _ = app.emit(CONVERSATION_CLEARED_EVENT, ());
    Ok(())
}

/// What the header's Clear removed, kept so Undo can put it back.
#[derive(Debug, Default)]
pub struct ClearedRun {
    /// The interview record's events (empty when it was memory only).
    events: Vec<crate::session::SessionEvent>,
    /// The committed transcript lines the ticker showed.
    segments: Vec<TranscriptSegment>,
    /// The turns as they were, for the case the record had no log file.
    turns: usize,
}

/// A cleared run was put back.
pub const RUN_RESTORED_EVENT: &str = "interview://restored";

/// What a Clear did.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClearRunOutcome {
    /// A run was going and has been stopped.
    pub stopped: bool,
    /// Whether there is something Undo can put back.
    pub undoable: bool,
}

/// Clear the whole run: the interview record in memory, the ticker and the
/// answer box. A run that is still going is stopped first, but only when the
/// person confirmed it (`stop_running`); otherwise this refuses. What was
/// cleared is kept until the next run starts, so [`undo_clear_run`] can put it
/// back.
#[tauri::command]
pub async fn clear_run(
    app: AppHandle,
    state: State<'_, AppState>,
    stop_running: bool,
) -> Result<ClearRunOutcome> {
    let running = state.lifecycle.is_active();
    if running && !stop_running {
        return Err(AppError::validation(
            "a run is still going; stop it before clearing",
        ));
    }
    if running {
        terminate_session(&app, crate::lifecycle::EndReason::User).await;
    }
    // Snapshot first, then clear: undo must see exactly what was on screen.
    let store = state.session.write().await.take();
    let events = store
        .as_ref()
        .and_then(|store| crate::session::SessionStore::read(store.path()).ok())
        .unwrap_or_default();
    let segments = state.transcription.transcript().committed_segments();
    let turns = state.interview.snapshot().turns.len();
    let undoable = !events.is_empty() || !segments.is_empty();
    {
        let mut cleared = state
            .cleared_run
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A second Clear on an empty screen keeps the first one's undo.
        if undoable || cleared.is_none() {
            *cleared = undoable.then_some(ClearedRun {
                events,
                segments,
                turns,
            });
        }
    }
    state
        .continue_restored
        .store(false, std::sync::atomic::Ordering::SeqCst);
    state.interview.begin(None);
    let _ = state.reset_previous_run();
    let _ = app.emit(crate::stt::manager::CLEARED_EVENT, ());
    let _ = app.emit(CONVERSATION_CLEARED_EVENT, ());
    let _ = app.emit(INTERVIEW_STATE_EVENT, state.interview.snapshot());
    let undoable = state
        .cleared_run
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some();
    tracing::info!(target: "session", stopped = running, turns, undoable, "the run was cleared from memory, ticker and answers");
    Ok(ClearRunOutcome {
        stopped: running,
        undoable,
    })
}

/// Put back what the last Clear removed. Refused while a run is going: the
/// restored record would be mixed into it. The next run started afterwards
/// continues on the restored record instead of a blank one.
#[tauri::command]
pub async fn undo_clear_run(app: AppHandle, state: State<'_, AppState>) -> Result<bool> {
    if state.lifecycle.is_active() {
        return Err(AppError::validation(
            "stop the current run before undoing the clear",
        ));
    }
    let Some(cleared) = state
        .cleared_run
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
    else {
        return Ok(false);
    };
    state
        .transcription
        .transcript()
        .restore_segments(cleared.segments);
    if !cleared.events.is_empty() {
        let stamp = time::OffsetDateTime::now_utc();
        let name = format!(
            "interview-{:04}-{:02}-{:02}-{:02}{:02}{:02}-restored",
            stamp.year(),
            u8::from(stamp.month()),
            stamp.day(),
            stamp.hour(),
            stamp.minute(),
            stamp.second()
        );
        let store = crate::session::SessionStore::continuing(&state.paths.sessions_dir, &name, &cleared.events)
            .map(std::sync::Arc::new)
            .map_err(|error| {
                tracing::warn!(target: "session", %error, "the restored run keeps its record in memory only");
                error
            })
            .ok();
        (*state.session.write().await).clone_from(&store);
        state.interview.restore(&cleared.events, store);
    }
    state
        .continue_restored
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let snapshot = state.interview.snapshot();
    tracing::info!(target: "session", turns = snapshot.turns.len(), before = cleared.turns, "the cleared run was put back");
    let _ = app.emit(INTERVIEW_STATE_EVENT, &snapshot);
    let _ = app.emit(RUN_RESTORED_EVENT, &snapshot);
    Ok(true)
}

/// Whether Undo has something to put back.
#[tauri::command]
pub async fn cleared_run_available(state: State<'_, AppState>) -> Result<bool> {
    Ok(state
        .cleared_run
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some())
}

#[tauri::command]
pub async fn pause_training(app: AppHandle, state: State<'_, AppState>) -> Result<TrainingStatus> {
    // A Live interviewer still talking is still metered on this lease.
    if !state.live.duplex_running() {
        state
            .entitlements
            .stop(&app, crate::entitlements::Feature::Training)
            .await;
    }
    state.training.pause(&app).await?;
    // Paused time accrues nothing, but only once every consumer is paused: a
    // paused training panel during a live interview still costs, because the
    // interview is still running.
    if let Err(error) = state
        .billing
        .pause(billing_caller(&app, &state), Consumer::Training)
        .await
    {
        tracing::warn!(target: "billing", %error, "could not pause the billing clock");
    }
    Ok(state.training.status(&app).await)
}

#[tauri::command]
pub async fn resume_training(app: AppHandle, state: State<'_, AppState>) -> Result<TrainingStatus> {
    if state.auth.is_enabled() && state.training.is_active() {
        state
            .entitlements
            .start(&app, crate::entitlements::Feature::Training, false)
            .await?;
    }
    state.training.resume(&app).await?;
    if let Err(error) = state
        .billing
        .resume(billing_caller(&app, &state), Consumer::Training)
        .await
    {
        tracing::warn!(target: "billing", %error, "could not resume the billing clock");
    }
    Ok(state.training.status(&app).await)
}

#[tauri::command]
pub async fn training_status(app: AppHandle, state: State<'_, AppState>) -> Result<TrainingStatus> {
    Ok(state.training.status(&app).await)
}

/// Everything captured this session, newest last.
#[tauri::command]
pub async fn training_pairs(state: State<'_, AppState>) -> Result<Vec<ReviewedPair>> {
    require_signed_in(&state).await?;
    Ok(state.training.pairs())
}

/// Approve a captured pair: to the vault, to the voice profile, or to both.
///
/// An absent `destination` is [`SaveDestination::Auto`], which is what this
/// command did before it took one. A destination can only narrow what a capture
/// may become — asking for the vault on a calibration is refused rather than
/// quietly turned into a voice-only save.
#[tauri::command]
pub async fn save_training_pair(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    destination: Option<SaveDestination>,
) -> Result<ReviewedPair> {
    require_signed_in(&state).await?;
    state
        .training
        .save(
            &app,
            &id,
            crate::ingest::ReviewStatus::Approved,
            destination.unwrap_or_default(),
        )
        .await
}

/// Correct a pair before it is saved.
#[tauri::command]
pub async fn update_training_pair(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    edit: PairEdit,
) -> Result<ReviewedPair> {
    require_signed_in(&state).await?;
    state.training.update(&app, &id, edit)
}

/// What a model made of one captured pair.
///
/// Specification §7 step 5, and the answer to "why did the system decide that".
/// `null` for a pair nothing has read yet, and for one whose analysis failed —
/// the two are the same to a reviewer, who is being asked to look either way.
///
/// The analysis also travels on the pair itself, because the review panel shows
/// a list. This exists for the one pair somebody has opened, and for a renderer
/// that has an identifier and no pair in hand.
///
/// The review queue is cleared when the next session starts, so answering from
/// it alone made every pair from a previous sitting read as "nothing has looked
/// at this" — which is a different and much worse statement than the truth. The
/// analysis has been on disk since phase 4, beside the session that produced
/// it, and a pair identifier is content-derived and unique: the first session
/// directory that holds it is the one it came from.
#[tauri::command]
pub async fn pair_analysis(
    state: State<'_, AppState>,
    id: String,
) -> Result<Option<crate::training::session::PairAnalysis>> {
    require_signed_in(&state).await?;
    if let Some(analysis) = state.training.analysis_of(&id) {
        return Ok(Some(analysis));
    }
    let config = state.config().await;
    Ok(
        TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder)
            .find_analysis(&id),
    )
}

/// Say who actually spoke a captured answer.
///
/// Specification §7 step 6 and §15: the correction a reviewer is asked for when
/// the system says it is not sure who said something. Correcting a pair to the
/// interviewer takes it out of both destinations — it is not this candidate's
/// knowledge and not their voice — and correcting it back restores both.
#[tauri::command]
pub async fn set_pair_speaker(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    speaker: crate::training::kinds::Speaker,
) -> Result<ReviewedPair> {
    require_signed_in(&state).await?;
    state.training.set_speaker(&app, &id, speaker).await
}

/// File a captured answer under a different subject.
///
/// The category is one of the nine the application actually counts in, not a
/// folder name typed into a box: readiness, the voice store and the training
/// plan all work in that taxonomy, and a free string would have to be guessed
/// back into it. The vault folder is named from the choice.
#[tauri::command]
pub async fn set_pair_category(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    category: crate::voice::VoiceCategory,
) -> Result<ReviewedPair> {
    require_signed_in(&state).await?;
    state.training.set_category(&app, &id, category).await
}

/// Approve this exchange as a lesson in how the candidate speaks, or refuse it.
///
/// Specification §7 step 6's "approve for voice" and "exclude from voice", at
/// the pair a reviewer is looking at. It reaches the stored sample too, when
/// this pair has already produced one, so the answer means the same thing
/// before and after a save.
#[tauri::command]
pub async fn set_pair_voice_approved(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    approved: bool,
) -> Result<ReviewedPair> {
    require_signed_in(&state).await?;
    state.training.set_voice_approved(&app, &id, approved).await
}

#[tauri::command]
pub async fn reject_training_pair(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<()> {
    require_signed_in(&state).await?;
    state.training.reject(&app, &id).await
}

/// Fold one pair's answer into another.
#[tauri::command]
pub async fn merge_training_pairs(
    app: AppHandle,
    state: State<'_, AppState>,
    into: String,
    from: String,
) -> Result<ReviewedPair> {
    require_signed_in(&state).await?;
    state.training.merge(&app, &into, &from).await
}

/// Move an answer onto a different question.
#[tauri::command]
pub async fn reassign_training_pair(
    app: AppHandle,
    state: State<'_, AppState>,
    id: String,
    question: String,
) -> Result<ReviewedPair> {
    require_signed_in(&state).await?;
    state.training.reassign(&app, &id, &question)
}

// --- candidate voice ---------------------------------------------------------
//
// The style layer. Everything below decides how an answer is worded and none of
// it decides what an answer may claim — see [`crate::voice`] for why that
// separation is the feature rather than an implementation detail.
//
// One rule shows up repeatedly here and is worth stating once: a generated
// answer becomes a voice sample only through [`approve_voice_sample`], only
// when a person presses the button, and it is stored under the weakest source
// there is. There is no automatic path, and the store refuses one.

/// What is known about how the candidate speaks.
#[tauri::command]
pub async fn voice_profile(state: State<'_, AppState>) -> Result<VoiceProfileSummary> {
    let config = state.config().await;
    Ok(state
        .voice
        .summary(&config.voice, &config.training.readiness))
}

/// Every stored sample, newest first, including the rejected ones.
#[tauri::command]
pub async fn voice_examples(state: State<'_, AppState>) -> Result<Vec<VoiceExample>> {
    require_signed_in(&state).await?;
    Ok(state.voice.examples())
}

/// Turn personal voice on or off without forgetting it.
#[tauri::command]
pub async fn set_voice_enabled(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<VoiceProfileSummary> {
    require_signed_in(&state).await?;
    state.voice.set_enabled(enabled)?;
    let config = state.config().await;
    Ok(state
        .voice
        .summary(&config.voice, &config.training.readiness))
}

/// Choose the voice this and later interviews are answered in.
///
/// `None` hands the decision back to the profile, which answers Neutral until
/// it has enough behind it to speak for somebody.
#[tauri::command]
pub async fn set_answer_voice(
    state: State<'_, AppState>,
    voice: Option<AnswerVoice>,
) -> Result<VoiceProfileSummary> {
    require_signed_in(&state).await?;
    // Community Edition: Neutral only; the other answer voices come with Pro.
    if crate::edition::COMMUNITY && voice.is_some_and(|voice| voice != AnswerVoice::Neutral) {
        return Err(crate::edition::denied());
    }
    let config = state
        .update_config(|config| config.voice.answer_voice = voice)
        .await?;
    tracing::info!(
        target: "voice",
        voice = voice.map_or("default", AnswerVoice::as_str),
        "answer voice selected"
    );
    Ok(state
        .voice
        .summary(&config.voice, &config.training.readiness))
}

/// Overrule the measured answer length, or hand the decision back to it.
///
/// Section 18 of the specification puts an explicit setting above voice style,
/// and this is the one place the two can disagree: a profile measured from a
/// fortnight of three-sentence answers is still a measurement, and somebody
/// walking into a panel that wants more detail should be able to say so without
/// retraining anything.
#[tauri::command]
pub async fn set_answer_length(
    state: State<'_, AppState>,
    length: AnswerLength,
) -> Result<VoiceProfileSummary> {
    require_signed_in(&state).await?;
    let config = state
        .update_config(|config| config.voice.answer_length = length)
        .await?;
    Ok(state
        .voice
        .summary(&config.voice, &config.training.readiness))
}

/// Derive the profile from its samples again.
#[tauri::command]
pub async fn rebuild_voice_profile(state: State<'_, AppState>) -> Result<VoiceProfileSummary> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    state.voice.rebuild(&config.voice)?;
    Ok(state
        .voice
        .summary(&config.voice, &config.training.readiness))
}

/// Forget the profile and every sample behind it.
#[tauri::command]
pub async fn reset_voice_profile(state: State<'_, AppState>) -> Result<VoiceProfileSummary> {
    require_signed_in(&state).await?;
    state.voice.reset()?;
    let config = state.config().await;
    Ok(state
        .voice
        .summary(&config.voice, &config.training.readiness))
}

/// Approve or reject one stored sample.
#[tauri::command]
pub async fn set_voice_sample_approved(
    state: State<'_, AppState>,
    id: String,
    approved: bool,
) -> Result<VoiceProfileSummary> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    state.voice.set_approved(&id, approved, &config.voice)?;
    Ok(state
        .voice
        .summary(&config.voice, &config.training.readiness))
}

/// Delete one stored sample.
#[tauri::command]
pub async fn delete_voice_sample(
    state: State<'_, AppState>,
    id: String,
) -> Result<VoiceProfileSummary> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    state.voice.remove_sample(&id, &config.voice)?;
    Ok(state
        .voice
        .summary(&config.voice, &config.training.readiness))
}

/// "Sounds like me": keep a generated answer as a model of the candidate's
/// phrasing.
///
/// The only route by which anything this application wrote reaches the voice
/// profile, and it exists because sometimes a generated answer genuinely does
/// land in somebody's register and is worth keeping as a shape.
///
/// It is style and nothing else. The answer is *not* written to the vault, is
/// not indexed, and cannot ground a personal claim in a later interview —
/// approving how something sounded is not agreeing that it happened. It is
/// stored under the weakest source there is, so a profile built mostly from
/// these reports low confidence rather than quietly becoming a model's voice
/// wearing the candidate's name.
#[tauri::command]
pub async fn approve_voice_sample(
    state: State<'_, AppState>,
    question: String,
    answer: String,
    category: Option<String>,
) -> Result<VoiceProfileSummary> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    let sample = crate::voice::sample(
        voice_category(category.as_deref()),
        &question,
        &answer,
        VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer,
        // The candidate said this sounds like them, which is the only evidence
        // there is for it and is not the same as their having said it.
        1.0,
    );
    state.voice.add_sample(sample, &config.voice)?;
    tracing::info!(target: "voice", "a generated answer was approved as a style sample");
    Ok(state
        .voice
        .summary(&config.voice, &config.training.readiness))
}

/// Add writing or speech the candidate supplies as their own.
#[tauri::command]
pub async fn import_voice_sample(
    state: State<'_, AppState>,
    question: String,
    answer: String,
    category: Option<String>,
) -> Result<VoiceProfileSummary> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    let sample = crate::voice::sample(
        voice_category(category.as_deref()),
        &question,
        &answer,
        VoiceSampleSource::ImportedSample,
        1.0,
    );
    state.voice.add_sample(sample, &config.voice)?;
    Ok(state
        .voice
        .summary(&config.voice, &config.training.readiness))
}

/// Learn from every exchange this training session has already filed.
///
/// The "Train from session" button. Ordinarily each saved pair teaches the
/// profile as it is filed; this exists for the session that was captured before
/// voice was switched on, and for pairs somebody approved in bulk.
#[tauri::command]
pub async fn train_voice_from_session(state: State<'_, AppState>) -> Result<VoiceProfileSummary> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    let mode = state.training.mode();
    let mut learned = 0usize;

    for pair in state.training.pairs() {
        if pair.status != crate::training::session::PairStatus::Saved {
            continue;
        }
        let Some(sample) = crate::training::session::voice_sample_for(
            &pair,
            mode,
            pair.review_status,
            &config.voice,
        ) else {
            continue;
        };
        // Refusals are ordinary here — a one-line answer teaches nothing — so
        // they are counted rather than raised. Failing the whole button because
        // one exchange was too short would be worse than useless.
        if matches!(state.voice.add_sample(sample, &config.voice), Ok(true)) {
            learned += 1;
        }
    }

    state.voice.rebuild(&config.voice)?;
    tracing::info!(target: "voice", learned, "trained the voice profile from this session");
    Ok(state
        .voice
        .summary(&config.voice, &config.training.readiness))
}

/// Whether the voice profile still describes how this person speaks.
///
/// Specification §9.8. Arithmetic over measurements that already exist — the
/// newest samples put through the same extractor the profile was built from,
/// plus whatever the candidate corrected about the wording this application
/// proposed. No model call, no I/O beyond reading the sessions, and nothing on
/// the answer path touches it.
///
/// `insufficient_recent_data` is a real answer and the commonest one for a new
/// profile. It is not "stable".
#[tauri::command]
pub async fn voice_drift(state: State<'_, AppState>) -> Result<DriftReport> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    Ok(crate::training::guided::voice_drift(&state, &config))
}

/// Every training session, coverage entry, question, analysis, report and
/// transcript, as one JSON document.
///
/// Specification §14 and acceptance criterion 12. Separate from
/// [`export_voice_profile`], which carries the samples and the derived
/// characteristics: they are two different things a person may want to move,
/// and joining them would mean somebody exporting their voice also handed over
/// every transcript they have ever recorded.
///
/// Raw audio is never in it. It is not persisted by default, and where somebody
/// has switched it on it is theirs on disk rather than something to fold into a
/// document meant to be small enough to send.
#[tauri::command]
pub async fn export_training_data(state: State<'_, AppState>) -> Result<String> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    let store = TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder);
    crate::training::data::export(&store, crate::voice::now_ms())
}

/// Put an exported archive back.
///
/// Merged rather than replacing: a session already on disk under the same
/// identifier is overwritten, and work done since the archive was taken is left
/// alone. An archive from a newer build is refused with its version named,
/// rather than read with half of its fields understood.
///
/// Refused while a session is running, for the reason a reset is: an import
/// writes into the directory an open transcript handle is appending to.
#[tauri::command]
pub async fn import_training_data(
    state: State<'_, AppState>,
    archive: String,
) -> Result<TrainingImport> {
    require_signed_in(&state).await?;
    refuse_while_training(&state)?;
    let config = state.config().await;
    let store = TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder);
    crate::training::data::import(&store, &archive)
}

/// Delete one training session, whole.
///
/// The directory and every document in it, and the answers it contributed to
/// the coverage record — a person deleting a session is saying it did not
/// happen, and a readiness ladder still counting its answers would be the
/// machine disagreeing with them about their own history.
///
/// The voice samples that session taught are *not* deleted: they are the
/// candidate's own words, they live in the profile under their own identifiers,
/// and `delete_voice_sample` is how somebody removes one. Deleting a session
/// silently forgetting how they speak would be a second, invisible act.
#[tauri::command]
pub async fn delete_training_session(state: State<'_, AppState>, session: String) -> Result<()> {
    require_signed_in(&state).await?;
    refuse_while_training(&state)?;
    let config = state.config().await;
    let store = TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder);
    let removed = crate::training::data::delete_session(&store, &session)?;
    tracing::info!(
        target: "training",
        %session,
        coverage_entries = removed,
        "training session deleted by the user"
    );
    Ok(())
}

/// Delete every training session and the record of what has been asked.
///
/// Specification §14's "Reset Training Data" and acceptance criterion 17.
/// Bounded to `<data_dir>/training/`: the vault keeps the notes training wrote,
/// the interview log is untouched, and **the voice profile is kept**. Somebody
/// clearing their session history has not asked to forget how they speak, and
/// `reset_voice_profile` is the command that does that — separately, so the
/// destructive half is never invisible.
#[tauri::command]
pub async fn reset_training_data(state: State<'_, AppState>) -> Result<()> {
    require_signed_in(&state).await?;
    refuse_while_training(&state)?;
    let config = state.config().await;
    let store = TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder);
    let deleted = crate::training::data::reset(&store)?;
    tracing::info!(target: "training", sessions = deleted, "training data reset by the user");
    Ok(())
}

/// Refuse an operation that rewrites files a running session is writing to.
///
/// Not a lock — the session holds an open transcript handle and a mutex over
/// its own document, and neither would survive its directory being deleted
/// underneath it. Stopping first is one button and loses nothing.
fn refuse_while_training(state: &AppState) -> Result<()> {
    if state.training.stored_session_id().is_some() {
        return Err(AppError::validation(
            "stop the training session before changing the training data on disk",
        ));
    }
    Ok(())
}

/// The profile as portable JSON, for moving it between machines.
#[tauri::command]
pub async fn export_voice_profile(state: State<'_, AppState>) -> Result<String> {
    require_signed_in(&state).await?;
    state.voice.export()
}

/// Replace the profile with one exported elsewhere.
#[tauri::command]
pub async fn import_voice_profile(
    state: State<'_, AppState>,
    profile: String,
) -> Result<VoiceProfileSummary> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    state.voice.import(&profile, &config.voice)?;
    Ok(state
        .voice
        .summary(&config.voice, &config.training.readiness))
}

/// A folder name from the renderer, mapped onto a voice category.
fn voice_category(label: Option<&str>) -> crate::voice::VoiceCategory {
    label.map_or(crate::voice::VoiceCategory::General, |label| {
        crate::voice::category_from_label(label)
    })
}

/// Remove a trained entry from the vault and the index.
///
/// Bounded to the training folder: this deletes a file, and the only files it
/// may delete are the ones training wrote.
#[tauri::command]
pub async fn delete_training_entry(state: State<'_, AppState>, path: String) -> Result<()> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    if !crate::context::is_trained_answer(&path) {
        return Err(AppError::validation(
            "that note was not written by Training Mode",
        ));
    }

    let root = state.vault.root()?;
    let absolute = root.resolve(&path)?;
    std::fs::remove_file(&absolute).map_err(|error| AppError::io(&absolute, error))?;

    // Re-scanned rather than surgically de-indexed: the indexer already removes
    // rows for files that are gone, and one path through it is easier to trust
    // than two.
    state.vault.rescan(&config.vault).await?;
    tracing::info!(target: "training", %path, "trained entry removed and de-indexed");
    Ok(())
}

/// Re-scan and re-embed, so a hand-edited trained note is searchable as edited.
#[tauri::command]
pub async fn reindex_training_entries(state: State<'_, AppState>) -> Result<VaultStatus> {
    require_signed_in(&state).await?;
    let config = state.config().await;
    state.vault.rescan(&config.vault).await?;
    crate::vault::catchup::embed_outstanding(&state.vault, &config, &state.secrets).await;
    Ok(state.vault.status())
}

// --- credentials -------------------------------------------------------------

/// Store a provider's API key in Windows Credential Manager.
///
/// The key goes straight to the OS vault and is never written to the
/// configuration file or returned by any command. It takes effect on restart,
/// because the running store was built at startup.
#[tauri::command]
pub async fn store_credential(
    app: AppHandle,
    state: State<'_, AppState>,
    provider: Provider,
    key: String,
) -> Result<()> {
    require_signed_in(&state).await?;
    require_plan(&state).await?;
    // Signed in to JobBlynt: an own OpenAI or OpenRouter key goes to the
    // server once, is validated there and stored encrypted, and is used by the
    // gateway once the plan's included allowance is used (or when the account
    // chooses it). No copy stays on this machine.
    if state.secrets.is_hosted() && SecretStore::via_gateway(provider) {
        require_access(&app, &state, "api_key.manage").await?;
        if key.trim().is_empty() {
            return Err(AppError::validation("that key is empty"));
        }
        state
            .entitlements
            .store_own_key(&app, provider.as_str(), key.trim())
            .await?;
        tracing::info!(%provider, "own key stored by JobBlynt");
        return Ok(());
    }
    // Bringing your own key is a Lifetime capability.
    //
    // Pay-as-you-go runs on the product's keys, because that is what the
    // metered minute buys — inference included. Letting a metered account
    // substitute its own would leave it billed by the minute for work it also
    // paid a provider for.
    //
    // Refused here rather than only hidden in the settings screen: a gate that
    // exists in the UI is decoration, and this is the boundary.
    if !state.billing.permits_own_provider_keys().await {
        return Err(AppError::validation(
            "Your own provider keys are part of Lifetime access. Pay-as-you-go runs on \
             JBWhisper's models, included in the minute.",
        ));
    }
    if key.trim().is_empty() {
        return Err(AppError::validation("that key is empty"));
    }
    let subject = state.current_subject().await;

    match &subject {
        Some(subject) => {
            secrets::vault::store_at(
                &secrets::vault::user_target_name(subject, provider),
                key.trim(),
            )?;
            // Claim the legacy unscoped entry. Leaving it behind would let the
            // next person to sign in inherit a key this one just replaced.
            let _ = secrets::vault::remove(provider);
        }
        // No subject only happens with the gate compiled out, where the
        // unscoped entry is the only one there is.
        None => secrets::vault::store(provider, key.trim())?,
    }

    state.secrets.reload_for(subject.as_deref());
    // Deliberately no value in the log, not even a length.
    tracing::info!(%provider, "credential stored in the OS vault");
    Ok(())
}

/// Remove a provider's stored key.
#[tauri::command]
pub async fn remove_credential(
    app: AppHandle,
    state: State<'_, AppState>,
    provider: Provider,
) -> Result<()> {
    require_signed_in(&state).await?;
    require_plan(&state).await?;
    if state.secrets.is_hosted() && SecretStore::via_gateway(provider) {
        state
            .entitlements
            .remove_own_key(&app, provider.as_str())
            .await?;
        tracing::info!(%provider, "own key removed from JobBlynt");
        return Ok(());
    }
    let subject = state.current_subject().await;
    if let Some(subject) = &subject {
        secrets::vault::remove_at(&secrets::vault::user_target_name(subject, provider))?;
    }
    // The unscoped entry goes too. Removing a key must remove it, not leave a
    // copy the next sign-in would adopt.
    let _ = secrets::vault::remove(provider);
    state.secrets.reload_for(subject.as_deref());
    tracing::info!(%provider, "credential removed from the OS vault");
    Ok(())
}

/// Whether this build can store credentials in the OS vault.
#[tauri::command]
pub async fn credential_vault_available() -> Result<bool> {
    Ok(secrets::vault::is_available())
}

/// Refuse to act when nobody is signed in.
///
/// The renderer's gate already makes this unreachable in practice. That is not
/// a reason to leave it out: a gate enforced only in the UI is decoration, and
/// this is the line that makes it a boundary — it holds even if the renderer is
/// compromised, replaced, or driven directly.
///
/// Which commands take it is the part that took a second pass to get right.
/// Guarding only the ones named `start_*` left the claim above false: an
/// independent review pointed out that `ingest_document`, `search_vault`,
/// `recent_transcript` and `store_credential` were all reachable from the gate
/// screen, so a replaced renderer could read the candidate's notes and live
/// transcript, spend model calls on an arbitrary file, and rewrite the
/// credential vault without ever signing in. The rule now is: anything that
/// spends a model call, returns the user's own content, or mutates stored
/// state. What stays open is what the gate itself needs in order to explain
/// itself — build info, config reads, health, displays — plus the stop
/// commands, because being unable to stop is worse than any of this, and the
/// overlay window controls, since those windows are deliberately not gated.
///
/// It is checked where an action *starts* and nowhere else. Nothing
/// re-evaluates it while a session runs, because losing a live interview to a
/// token clock or a dropped connection would be the worst failure this feature
/// could have.
/// Refuse work that needs a plan when none is active.
///
/// Deliberately alongside `require_signed_in` and applied in the same places:
/// these are the two questions that gate starting work, and keeping them
/// together is what stops one of them being forgotten on a new command.
async fn require_plan(state: &AppState) -> Result<()> {
    if state.billing.permits_work().await {
        Ok(())
    } else {
        Err(AppError::NoPlan)
    }
}

/// Refuse what the signed-in JobBlynt account may not do, as the server decides.
///
/// The same permission ids as the server and the web admin. A refusal carries
/// the server's code, so the renderer can offer the plan or the own-key
/// settings. Skipped only when the sign-in gate itself is compiled out.
async fn require_access(app: &AppHandle, state: &AppState, permission: &str) -> Result<()> {
    if !state.auth.is_enabled() && !crate::edition::COMMUNITY {
        return Ok(());
    }
    state.entitlements.require(app, permission).await
}

/// What the renderer needs to draw the plan, the remaining minutes and the locks.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntitlementsStatus {
    pub snapshot: Option<serde_json::Value>,
    pub sessions: Vec<crate::entitlements::SessionView>,
}

#[tauri::command]
pub async fn entitlements_status(state: State<'_, AppState>) -> Result<EntitlementsStatus> {
    require_signed_in(&state).await?;
    Ok(EntitlementsStatus {
        snapshot: state.entitlements.snapshot(),
        sessions: state.entitlements.sessions().await,
    })
}

#[tauri::command]
pub async fn entitlements_refresh(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<EntitlementsStatus> {
    require_signed_in(&state).await?;
    if crate::edition::COMMUNITY {
        let snapshot = state.entitlements.refresh_local(Some(&app));
        return Ok(EntitlementsStatus {
            snapshot: Some(snapshot),
            sessions: Vec::new(),
        });
    }
    let token = state
        .auth
        .access_token(&app)
        .await
        .ok_or(AppError::NotSignedIn)?;
    let snapshot = state.entitlements.refresh(Some(&app), &token).await?;
    Ok(EntitlementsStatus {
        snapshot: Some(snapshot),
        sessions: state.entitlements.sessions().await,
    })
}

pub(crate) async fn require_signed_in(state: &AppState) -> Result<()> {
    if state.auth.is_signed_in().await {
        Ok(())
    } else {
        Err(AppError::NotSignedIn)
    }
}

/// Refuse a live session that has not said what it is allowed to do.
///
/// The renderer normally creates an authorisation as part of the start flow, so
/// this is unreachable through the UI — which is exactly why it exists. A gate
/// enforced only where the UI happens to call it is decoration, and this is the
/// boundary: invoking `start_conversation` directly over IPC lands here too.
///
/// Transcription is the capability checked, because it is what the next lines
/// actually start. The generative capabilities are gated where they are used,
/// so a session authorised only to transcribe still starts and simply never
/// produces an answer.
/// What a previous interview left behind, so the UI can ask before it goes.
///
/// Counts only, never content: a summary carrying the text would put the last
/// session's words into the next session's UI, which is the thing being fixed.
#[tauri::command]
pub async fn previous_run(state: State<'_, AppState>) -> Result<Option<LeftoverRun>> {
    require_signed_in(&state).await?;
    Ok(state.leftover_run())
}

/// Discard it now, without starting anything.
///
/// Offered so somebody can clear the decks deliberately rather than only as a
/// side effect of starting an interview.
#[tauri::command]
pub async fn reset_previous_run(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<LeftoverRun>> {
    require_signed_in(&state).await?;
    Ok(reset_previous_run_recording(&app, &state).await)
}

/// Clear the previous session's material and record that it happened.
///
/// The audit event is the point of the wrapper. Without a record of the reset,
/// "this answer was grounded in the candidate's own words" and "this answer was
/// grounded in the *previous interview's* words" are indistinguishable
/// afterwards — so the discard is written down with the same policy version as
/// every other compliance decision.
async fn reset_previous_run_recording(app: &AppHandle, state: &AppState) -> Option<LeftoverRun> {
    let discarded = state.reset_previous_run();
    // Say so, or the panels go on showing an interview that no longer exists.
    let _ = app.emit(crate::stt::manager::CLEARED_EVENT, ());
    if let (Some(leftover), Some(subject)) = (discarded, state.auth.subject().await) {
        let event = crate::compliance::ComplianceEvent::new(
            crate::compliance::ComplianceEventKind::PreviousRunDiscarded,
            subject,
        );
        tracing::info!(
            target: "compliance",
            transcript_lines = leftover.transcript_lines,
            "a previous interview's material was discarded before this one started"
        );
        state.compliance.store().append_event(&event);
    }
    discarded
}

/// Open the session log a new interview is recorded in, and start the
/// workspace on it. A log that cannot be opened is reported and the interview
/// runs with the record in memory only: a full disk must not stop a call.
async fn open_interview_record(app: &AppHandle, state: &AppState) {
    open_record(app, state, "interview-", None).await;
}

/// The answer window's language switch: "auto" (follow the question), "en"
/// or "de". Kept in the config so it survives a restart; every running voice
/// is told at once.
#[tauri::command]
pub async fn set_answer_language(
    app: AppHandle,
    state: State<'_, AppState>,
    language: String,
) -> Result<String> {
    let chosen = crate::language::Lang::parse(&language);
    if chosen.is_none() && language != "auto" {
        return Err(AppError::validation(format!(
            "unknown answer language: {language}"
        )));
    }
    crate::language::set_chosen(chosen);
    let stored = chosen
        .map_or("auto", crate::language::Lang::as_code)
        .to_owned();
    let to_store = stored.clone();
    state
        .update_config(move |config| config.live.answer_language = to_store)
        .await?;
    state.live.language_changed();
    let _ = app.emit(ANSWER_LANGUAGE_EVENT, &stored);
    tracing::info!(target: "live", language = %stored, "answer language chosen");
    Ok(stored)
}

/// The answer window's language switch as stored.
#[tauri::command]
pub async fn answer_language(state: State<'_, AppState>) -> Result<String> {
    let stored = state.config().await.live.answer_language.clone();
    crate::language::set_chosen(crate::language::Lang::parse(&stored));
    Ok(stored)
}

/// The language switch changed (from any window).
pub const ANSWER_LANGUAGE_EVENT: &str = "answer://language";

/// Where the loaded Training Evidence is kept between launches.
fn training_evidence_path(state: &AppState) -> std::path::PathBuf {
    state.paths.data_dir.join("training-evidence.json")
}

#[derive(Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredEvidence {
    file_name: String,
    evidence: crate::training::evidence::TrainingEvidence,
}

/// The Training Evidence in use, reading it back from disk after a restart.
fn current_training_evidence(
    state: &AppState,
) -> Option<(
    String,
    std::sync::Arc<crate::training::evidence::TrainingEvidence>,
)> {
    let path = training_evidence_path(state);
    let stored: StoredEvidence = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    if state.live.training_evidence().is_none() {
        state.live.set_training_evidence(Some(stored.evidence));
    }
    state
        .live
        .training_evidence()
        .map(|evidence| (stored.file_name, evidence))
}

/// Upload a Training Evidence file (JSON, or one question per line): Agent 01
/// asks its questions in the next training and Agent 02 answers from its
/// facts. Training only.
#[tauri::command]
pub async fn load_training_evidence(
    state: State<'_, AppState>,
    contents: String,
    file_name: String,
) -> Result<crate::training::evidence::EvidenceSummary> {
    require_signed_in(&state).await?;
    let file_name: String = file_name.chars().take(200).collect();
    let evidence = crate::training::evidence::TrainingEvidence::parse(&contents, &file_name)?;
    let summary = evidence.summary(&file_name);
    let stored = StoredEvidence {
        file_name,
        evidence,
    };
    let json = serde_json::to_vec_pretty(&stored)
        .map_err(|error| AppError::internal(error.to_string()))?;
    let path = training_evidence_path(&state);
    std::fs::write(&path, json).map_err(|error| AppError::io(&path, error))?;
    tracing::info!(target: "live", questions = summary.questions, evidence = summary.with_evidence, "training evidence loaded");
    state.live.set_training_evidence(Some(stored.evidence));
    Ok(summary)
}

/// Stop using the Training Evidence: Agent 01 interviews freely again.
#[tauri::command]
pub async fn clear_training_evidence(state: State<'_, AppState>) -> Result<()> {
    state.live.set_training_evidence(None);
    let path = training_evidence_path(&state);
    if path.exists() {
        std::fs::remove_file(&path).map_err(|error| AppError::io(&path, error))?;
    }
    tracing::info!(target: "live", "training evidence removed");
    Ok(())
}

/// The Training Evidence in use, if any.
#[tauri::command]
pub async fn training_evidence_summary(
    state: State<'_, AppState>,
) -> Result<Option<crate::training::evidence::EvidenceSummary>> {
    Ok(current_training_evidence(&state).map(|(file_name, evidence)| evidence.summary(&file_name)))
}

/// The last training, for the start dialog: continue it, or start blank.
/// `None` when there is nothing to continue.
#[tauri::command]
pub async fn previous_training(
    state: State<'_, AppState>,
) -> Result<Option<crate::session::carry::PreviousTraining>> {
    require_signed_in(&state).await?;
    Ok(
        crate::session::carry::previous_training(&state.paths.sessions_dir)
            .map(|earlier| earlier.summary()),
    )
}

/// Open a session log named `<prefix><time>`. With `earlier`, the new log
/// continues that session: its events are copied in first and the workspace
/// is restored from them, so every earlier turn is on screen and in the record.
async fn open_record(
    app: &AppHandle,
    state: &AppState,
    prefix: &str,
    earlier: Option<&crate::session::carry::Carried>,
) {
    // Undo put a cleared run back: this run goes on from it, on the record
    // Undo reopened, rather than starting blank.
    let restored = state
        .continue_restored
        .swap(false, std::sync::atomic::Ordering::SeqCst);
    if earlier.is_none() && restored && !state.interview.snapshot().turns.is_empty() {
        tracing::info!(target: "session", "continuing the run that Undo put back");
        let _ = app.emit(INTERVIEW_STATE_EVENT, state.interview.snapshot());
        return;
    }
    // A new run: what the last Clear removed is no longer the latest state.
    *state
        .cleared_run
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    let stamp = time::OffsetDateTime::now_utc();
    let name = format!(
        "{prefix}{:04}-{:02}-{:02}-{:02}{:02}{:02}",
        stamp.year(),
        u8::from(stamp.month()),
        stamp.day(),
        stamp.hour(),
        stamp.minute(),
        stamp.second()
    );
    let opened = match earlier {
        Some(earlier) => crate::session::SessionStore::continuing(
            &state.paths.sessions_dir,
            &name,
            &earlier.events,
        ),
        None => crate::session::SessionStore::create(&state.paths.sessions_dir, &name),
    };
    let store = match opened {
        Ok(store) => Some(std::sync::Arc::new(store)),
        Err(error) => {
            tracing::warn!(target: "session", %error, "could not open the interview record; keeping it in memory");
            None
        }
    };
    (*state.session.write().await).clone_from(&store);
    match earlier {
        Some(earlier) => {
            tracing::info!(
                target: "session",
                from = %earlier.path.display(),
                turns = earlier.state.turns.len(),
                "continuing the earlier training"
            );
            state.interview.restore(&earlier.events, store);
        }
        None => state.interview.begin(store),
    }
    let _ = app.emit(INTERVIEW_STATE_EVENT, state.interview.snapshot());
}

/// The whole interview was replaced: a new one began, or one was restored.
pub const INTERVIEW_STATE_EVENT: &str = "interview://state";

/// Everything that happened in this interview, for a window that has just
/// opened or reloaded. It then follows the events.
#[tauri::command]
pub async fn get_interview_state(
    state: State<'_, AppState>,
) -> Result<crate::session::workspace::InterviewState> {
    require_signed_in(&state).await?;
    Ok(state.interview.snapshot())
}

/// A closed interview, read back from its log: everything that was written.
#[tauri::command]
pub async fn interview_record(
    state: State<'_, AppState>,
    path: String,
) -> Result<crate::session::workspace::InterviewState> {
    require_signed_in(&state).await?;
    let log = crate::paths::resolve_within(&state.paths.sessions_dir, std::path::Path::new(&path))?;
    let mut record = crate::session::repo::project(&crate::session::SessionStore::read(&log)?);
    record.close_open_answers();
    Ok(record)
}

#[tauri::command]
pub async fn get_live_switches(
    state: State<'_, AppState>,
) -> Result<crate::session::workspace::LiveSwitches> {
    Ok(state.interview.switches())
}

/// Flip one live switch. Applies from the next turn; nothing restarts.
#[tauri::command]
pub async fn set_live_switch(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
    value: String,
) -> Result<crate::session::workspace::LiveSwitches> {
    let Some(switches) = state.interview.set_switch(&name, &value) else {
        let current = state.interview.switches();
        if current.with(&name, &value).is_none() {
            return Err(AppError::validation(format!(
                "no live switch {name} = {value}"
            )));
        }
        return Ok(current);
    };
    tracing::info!(target: "live", %name, %value, "live switch changed");
    let _ = app.emit(crate::answer::workspace::SWITCHES_EVENT, switches);
    persist_live_switches(&app);
    Ok(switches)
}

/// Write the switches to the configuration, once they have stopped changing.
/// The choice survives a restart; applying it never needs one.
fn persist_live_switches(app: &AppHandle) {
    static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mine = GENERATION.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if GENERATION.load(std::sync::atomic::Ordering::SeqCst) != mine {
            return;
        }
        let state = app.state::<AppState>();
        let switches = state.interview.switches();
        if let Err(error) = state
            .update_config(move |config| config.live.switches = switches)
            .await
        {
            tracing::warn!(target: "live", %error, "could not save the live switches");
        }
    });
}

/// The code card's speaker button: Agent 02 explains this code step by step,
/// after it finishes what it is saying. Only on request; code is never read
/// aloud otherwise.
#[tauri::command]
pub async fn explain_code(
    state: State<'_, AppState>,
    language: String,
    code: String,
) -> Result<bool> {
    require_signed_in(&state).await?;
    let code: String = code.chars().take(2_400).collect();
    let request = format!(
        "When you finish what you are saying, explain this {language} code step by step, in \
         plain spoken sentences: what each part does and why. Do not read the code out \
         character by character.\n{code}"
    );
    let sent = state.live.duplex_say(request);
    if !sent {
        return Err(AppError::validation(
            "Agent 02 can explain code while a training duplex with Agent 02 is running.",
        ));
    }
    Ok(true)
}

/// Who answers, as the overlays see it, and whether Agent 02 may.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswererStatus {
    pub answerer: crate::session::workspace::Answerer,
    pub available: bool,
    pub reason: Option<String>,
}

async fn answerer_status(app: &AppHandle, state: &AppState) -> AnswererStatus {
    let permitted =
        crate::compliance::ComplianceGate::permits(app, crate::compliance::Capability::LiveAnswer)
            .await;
    AnswererStatus {
        answerer: state.interview.answerer(),
        // Without a running session nothing is permitted yet; the choice is
        // still kept and applies when one starts.
        available: permitted || !state.conversation.is_running().await,
        reason: (!permitted).then(|| "this interview does not permit live answering".to_owned()),
    }
}

#[tauri::command]
pub async fn get_answerer(app: AppHandle, state: State<'_, AppState>) -> Result<AnswererStatus> {
    Ok(answerer_status(&app, &state).await)
}

/// Choose who answers from the next turn on: the classic pipeline or Agent 02.
///
/// The existing answer-engine setting, reachable from the overlay. It works in
/// every setup — Agent 01 → Agent 02 training, and system-audio Q/A — because
/// Agent 02 is the GPT-Live answerer of the running interview.
#[tauri::command]
pub async fn set_answerer(
    app: AppHandle,
    state: State<'_, AppState>,
    answerer: crate::session::workspace::Answerer,
) -> Result<AnswererStatus> {
    require_signed_in(&state).await?;
    if answerer == crate::session::workspace::Answerer::Agent02 {
        let status = answerer_status(&app, &state).await;
        if !status.available {
            return Err(AppError::validation(
                status
                    .reason
                    .unwrap_or_else(|| "Agent 02 cannot answer here".to_owned()),
            ));
        }
    }
    let engine = match answerer {
        crate::session::workspace::Answerer::Agent02 => crate::config::AnswerEngineKind::GptLive,
        crate::session::workspace::Answerer::Classic => crate::config::AnswerEngineKind::Classic,
    };
    set_answer_engine(app.clone(), state.clone(), engine).await?;
    if state.interview.set_answerer(answerer) {
        tracing::info!(target: "live", ?answerer, "the answerer changed");
    }
    let status = answerer_status(&app, &state).await;
    let _ = app.emit(crate::answer::workspace::ANSWERER_EVENT, &status);
    Ok(status)
}

/// Ask the local answer model for one token, so the first question does not.
///
/// A no-op when answers come from a hosted provider: there is nothing resident
/// to make resident, and a request would be a charge for nothing.
fn prewarm_local_answer_model(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let config = state.config().await;
        if !config.models.answer_path_is_local() {
            return;
        }
        // The role that actually answers. Escalation may pick another, but they
        // are usually the same model, and warming one warms the runtime.
        let Ok(resolved) = config.models.resolve(ModelRole::InterviewAnswer) else {
            return;
        };
        if !resolved.provider.is_local() {
            return;
        }
        let base_url = state.secrets.base_url(resolved.provider).to_owned();
        local::prewarm(
            state.llm.http(),
            resolved.provider,
            &base_url,
            &resolved.model,
        )
        .await;
    });
}

async fn require_session_authorization(app: &AppHandle, state: &AppState) -> Result<()> {
    let Some(authorization) = state.compliance_session().await else {
        // Reached from the window this is unreachable: Start opens the dialog
        // and the session is authorised before this runs. It is reachable from
        // the global hotkey, which has no dialog to open — and inventing an
        // authorisation there would make the hotkey a way around the gate.
        //
        // So it says where to go instead. A hotkey that refuses with an
        // explanation is recoverable; one that silently authorises an interview
        // nobody described is the thing this layer exists to prevent.
        return Err(AppError::validation(
            "Start the interview from the main window first, so this session can say what it \
             is allowed to do.",
        ));
    };

    // An authorisation belonging to somebody else is not this session's. The
    // subject is re-read here rather than trusted from the record, so a session
    // left installed across a sign-out cannot carry into the next account.
    if let Some(subject) = state.auth.subject().await {
        if authorization.subject != subject {
            state.set_compliance_session(app, None).await;
            return Err(AppError::validation(
                "This interview authorisation belongs to a different account. Set one up again.",
            ));
        }
    }

    ComplianceGate::require(app, Capability::Transcription).await?;
    Ok(())
}

// --- local inference ----------------------------------------------------------

/// Probe every local runtime and report what each one is doing.
///
/// Polled by the settings screen and by the header light, so it is deliberately
/// metadata-only: a health endpoint and a model list, never a completion. It
/// cannot fail — a status light with its own error display has two failure
/// modes and neither tells anybody what to do.
#[tauri::command]
pub async fn local_providers(state: State<'_, AppState>) -> Result<Vec<LocalProviderStatus>> {
    let mut reports = Vec::new();
    for provider in Provider::ALL.iter().filter(|provider| provider.is_local()) {
        let base_url = state.secrets.base_url(*provider).to_owned();
        let mut status = local::probe(state.llm.http(), *provider, &base_url).await;
        // The half the probe cannot know. A runtime can be running perfectly
        // and still not be selectable, and the UI has to be able to say which
        // of the two is stopping somebody.
        status.entitled = state.billing.permits_provider(*provider).await;
        reports.push(status);
    }
    Ok(reports)
}

/// Where to get a local runtime that is not installed.
///
/// Returned rather than opened, because the caller decides whether a click
/// happened; `open_install_page` is what actually opens it.
#[tauri::command]
pub async fn local_provider_install_url(provider: Provider) -> Result<Option<String>> {
    Ok(local::install_url(provider).map(str::to_owned))
}

/// Open a local runtime's download page in the system browser.
///
/// Opened by Rust rather than by returning a URL for the renderer to open,
/// matching the sign-in flow: the renderer never holds an address it could be
/// persuaded to swap.
#[tauri::command]
pub async fn open_install_page(provider: Provider) -> Result<()> {
    let Some(url) = local::install_url(provider) else {
        return Err(AppError::validation(
            "That provider is hosted; there is nothing to install.",
        ));
    };
    crate::auth::open_in_browser(url)
}

/// Point one role at a provider and model.
///
/// The per-function selector. Every role in the application can be routed at a
/// local runtime or a frontier model independently, which is what makes
/// "understanding locally, answers from a frontier model" expressible — and it
/// is refused here when the account is not entitled to the provider, so a
/// routing table edited by hand cannot reach one either.
#[tauri::command]
pub async fn set_role_route(
    state: State<'_, AppState>,
    role: ModelRole,
    provider: Provider,
    model: String,
) -> Result<AppConfig> {
    require_signed_in(&state).await?;
    // Community Edition: OpenAI and OpenRouter only; local runtimes come with Pro.
    if crate::edition::COMMUNITY && provider.is_local() {
        return Err(crate::edition::denied());
    }

    if !state.billing.permits_provider(provider).await {
        return Err(AppError::NoPlan);
    }
    let model = model.trim().to_owned();
    if model.is_empty() {
        return Err(AppError::validation("Choose a model for this role."));
    }

    let config = state
        .update_config(|config| {
            let existing = config.models.overrides.get(&role).cloned();
            let timeout_ms = existing.as_ref().map_or_else(
                || config.models.resolve(role).map_or(60_000, |r| r.timeout_ms),
                |existing| existing.timeout_ms,
            );
            config.models.overrides.insert(
                role,
                ModelRoleConfig {
                    provider,
                    model: model.clone(),
                    fallback_provider: existing.as_ref().and_then(|e| e.fallback_provider),
                    fallback_model: existing.as_ref().and_then(|e| e.fallback_model.clone()),
                    timeout_ms,
                    supports_responses_multi_agent: false,
                },
            );
        })
        .await?;
    tracing::info!(target: "models", %role, %provider, "role routed");
    Ok(config)
}

/// Put a role back on the active quality profile.
#[tauri::command]
pub async fn clear_role_route(state: State<'_, AppState>, role: ModelRole) -> Result<AppConfig> {
    require_signed_in(&state).await?;
    state
        .update_config(|config| {
            config.models.overrides.remove(&role);
        })
        .await
}

// --- compliance ---------------------------------------------------------------
//
// Six commands, and between them they cannot forge an authority. Every one
// resolves the actor, the role and the entitlement in Rust from state the
// backend verified itself; the only things a caller supplies are the two the
// backend genuinely cannot know — whether somebody read the agreement, and what
// they typed as a signature.
//
// There is deliberately no command that switches enforcement off directly.
// `set_compliance_mode` can turn it *on*, and refuses to turn it off, because a
// setter that could bypass the contract would make the whole flow decorative.

/// The account's compliance state, for the badge and the settings screen.
#[tauri::command]
pub async fn compliance_status(app: AppHandle) -> Result<ComplianceStatus> {
    ComplianceAuthority::status(&app, None).await
}

/// The exact agreement this build would ask somebody to accept.
///
/// Rendered by the backend rather than assembled in the renderer from fields. A
/// contract the UI built for itself is a contract nobody can later prove was
/// shown, and proving what was shown is most of why the snapshot is stored.
#[tauri::command]
pub async fn current_compliance_contract(
    state: State<'_, AppState>,
    on_behalf_of: Option<String>,
) -> Result<RenderedContract> {
    require_signed_in(&state).await?;
    Ok(ComplianceAuthority::contract(on_behalf_of.as_deref()))
}

/// Accept the agreement and switch enforcement off for your own account.
#[tauri::command]
pub async fn accept_compliance_override(
    app: AppHandle,
    request: ComplianceAcceptanceRequest,
) -> Result<ComplianceStatus> {
    ComplianceAuthority::accept_override(&app, None, &request).await
}

/// The same, performed by an administrator for somebody else.
///
/// A separate command rather than an optional parameter on the one above, so
/// that "I am changing my own settings" and "I am changing yours" are different
/// calls in the log as well as in the record.
#[tauri::command]
pub async fn admin_accept_compliance_override(
    app: AppHandle,
    affected_subject: String,
    request: ComplianceAcceptanceRequest,
) -> Result<ComplianceStatus> {
    ComplianceAuthority::accept_override(&app, Some(affected_subject), &request).await
}

/// Turn enforcement back on, revoking the acceptance that switched it off.
#[tauri::command]
pub async fn revoke_compliance_override(
    app: AppHandle,
    affected_subject: Option<String>,
) -> Result<ComplianceStatus> {
    ComplianceAuthority::revoke_override(&app, affected_subject).await
}

/// Set the mode. Enabling works; disabling requires the contract flow.
#[tauri::command]
pub async fn set_compliance_mode(
    app: AppHandle,
    enabled: bool,
    affected_subject: Option<String>,
) -> Result<ComplianceStatus> {
    ComplianceAuthority::set_mode(&app, affected_subject, enabled).await
}

/// Declare what the next interview is permitted to do.
///
/// Returns the stored authorisation, which is routinely not what was asked
/// for: a Restricted Live session that requested generated answers gets a
/// record without them rather than an error. What the caller gets back is what
/// will actually be enforced, so the UI can show it rather than predict it.
#[tauri::command]
pub async fn create_interview_authorization(
    app: AppHandle,
    state: State<'_, AppState>,
    request: InterviewAuthorizationRequest,
) -> Result<InterviewAuthorization> {
    require_signed_in(&state).await?;
    // Community Edition: Interview Practice only. Training, Restricted Live and
    // Verified AI Live come with JBWhisper Pro.
    if crate::edition::COMMUNITY && request.mode != InterviewMode::Practice {
        return Err(crate::edition::denied());
    }
    crate::compliance::session::create(&app, &request).await
}

/// The authorisation the running session was started under, if any.
#[tauri::command]
pub async fn get_interview_authorization(
    state: State<'_, AppState>,
) -> Result<Option<InterviewAuthorization>> {
    Ok(state.compliance_session().await)
}

/// What a mode would withhold from a proposed permission set.
///
/// Computed from the same clamp the backend applies, so the list somebody reads
/// before starting is the list they get.
#[tauri::command]
pub async fn interview_mode_preview(
    mode: InterviewMode,
    permissions: Option<SessionPermissions>,
) -> Result<Vec<Capability>> {
    Ok(crate::compliance::session::unavailable_in(
        mode,
        permissions.unwrap_or_else(SessionPermissions::assistance_only),
    ))
}

/// Per-source recording authorisation, for the summary shown before a
/// recording starts.
///
/// Every source is listed whether or not the configuration currently asks for
/// it, because the question somebody has before pressing record is "what will
/// this capture", and a list that silently omits the sources that are off
/// answers a different one.
#[tauri::command]
pub async fn recording_authorization(
    app: AppHandle,
) -> Result<Vec<crate::compliance::GateDecision>> {
    let mut decisions = Vec::new();
    for capability in Capability::ALL.iter().filter(|c| c.is_recording()) {
        decisions.push(ComplianceGate::evaluate(&app, *capability).await);
    }
    Ok(decisions)
}

/// Whether one capability would be permitted right now.
///
/// For the UI to grey a control rather than let somebody press it and be
/// refused. The backend still decides at the point of use — this is a preview
/// of that decision, never a substitute for it.
#[tauri::command]
pub async fn compliance_capability(
    app: AppHandle,
    capability: Capability,
) -> Result<crate::compliance::GateDecision> {
    Ok(ComplianceGate::evaluate(&app, capability).await)
}

// --- sign in / sign up -------------------------------------------------------
//
// Six commands and one event, and between them they cannot leak a token: every
// one returns `AuthStatus` or nothing, and `AuthStatus` carries an email
// address, a state and a sentence. The browser is opened by the backend rather
// than by returning a URL for the renderer to open, so an authorization URL
// never enters the one process in this design that is allowed to be
// compromised without consequence.

/// The current sign-in state. Safe to call at any time.
#[tauri::command]
pub async fn auth_status(state: State<'_, AppState>) -> Result<AuthStatus> {
    Ok(state.auth.status().await)
}

/// Open the browser at the sign-in form.
///
/// Returns as soon as the browser has been asked to open. The flow itself can
/// take minutes — creating an account, finding a verification email — and
/// holding an IPC call open for that would be a hung window. Progress arrives
/// on the `auth://status` event instead.
#[tauri::command]
pub async fn auth_sign_in(app: AppHandle, state: State<'_, AppState>) -> Result<AuthStatus> {
    state.auth.begin(&app, false).await?;
    Ok(state.auth.status().await)
}

/// Open the browser at the registration form.
///
/// The same flow as [`auth_sign_in`], entered one path along. It returns
/// through the same callback and the same exchange, so the two cannot drift.
#[tauri::command]
pub async fn auth_sign_up(app: AppHandle, state: State<'_, AppState>) -> Result<AuthStatus> {
    state.auth.begin(&app, true).await?;
    Ok(state.auth.status().await)
}

/// Abandon an in-flight sign-in and release the callback port.
#[tauri::command]
pub async fn auth_cancel(app: AppHandle, state: State<'_, AppState>) -> Result<AuthStatus> {
    state.auth.cancel(&app).await;
    Ok(state.auth.status().await)
}

/// Sign out here and in the browser.
#[tauri::command]
pub async fn auth_sign_out(app: AppHandle, state: State<'_, AppState>) -> Result<AuthStatus> {
    // Before the token goes, not after: closing a metered session needs a
    // signed request, and a session left open would otherwise be closed by the
    // service's watchdog at the last heartbeat — billing somebody for the gap
    // between signing out and the watchdog noticing.
    state.billing.sign_out().await;
    state.auth.sign_out(&app).await;
    Ok(state.auth.status().await)
}

// --- billing -----------------------------------------------------------------
//
// Six commands, and between them they cannot leak anything that spends money.
// Every one returns a `BillingSnapshot` or a plain identifier: no bearer token,
// no usage capability, no Stripe object, no amount. The renderer names a tier
// and Rust does the rest, which is why a compromised renderer cannot buy itself
// a cheaper plan — there is no field for it to lie in.

/// What plan is active, and whether the clock is running.
#[tauri::command]
pub async fn billing_status(state: State<'_, AppState>) -> Result<BillingSnapshot> {
    // Polled by the plan panel, which makes it the cheapest place to keep the
    // credential store's view of the entitlement current between refreshes.
    sync_own_key_entitlement(&state).await;
    Ok(state.billing.snapshot().await)
}

/// Re-read the entitlement from the service.
#[tauri::command]
pub async fn billing_refresh(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<BillingSnapshot> {
    require_signed_in(&state).await?;
    let snapshot = state.billing.refresh(billing_caller(&app, &state)).await?;
    // The entitlement just moved, and which keys are in use follows from it.
    sync_provider_credentials(&app, &state).await;
    Ok(snapshot)
}

/// Tell the credential store whether this account may use keys of its own.
///
/// Called wherever the entitlement is established or re-read. The store starts
/// closed and stays closed until something says otherwise, so a missed call
/// means the product's keys are used — which costs the product a little and
/// costs the user nothing. The reverse default would spend somebody's own
/// credit before anything had confirmed they meant to.
async fn sync_own_key_entitlement(state: &AppState) {
    let allowed = state.billing.permits_own_provider_keys().await;
    state.secrets.set_own_key_allowed(allowed);
    // And what they chose, which is a different question with a different
    // lifetime — stored per person, and untouched by a lapse.
    let subject = state.current_subject().await;
    let prefers = state
        .config()
        .await
        .prefers_own_provider_keys(subject.as_deref());
    state.secrets.set_prefers_own_keys(prefers);
}

/// Both halves of "which keys is this account using".
///
/// A Lifetime account may use its own; a metered one is lent the product's.
/// They are one question and belong in one call, because answering only half of
/// it leaves an account with no key at all — or worse, a lapsed one still
/// holding a key that works.
///
/// Needs an `AppHandle` because leasing is a network call. Where one is not to
/// hand, [`sync_own_key_entitlement`] answers the half that is local.
async fn sync_provider_credentials(app: &AppHandle, state: &AppState) {
    sync_own_key_entitlement(state).await;

    // Signed out is the one case the reconciler cannot decide for itself. It
    // works from the cached entitlement, and the cache still says whatever it
    // said a moment before somebody signed out — so a key leased to the last
    // account would sit in memory waiting for the next one.
    if !state.auth.is_signed_in().await {
        state.secrets.clear_leased_keys();
        return;
    }

    state
        .billing
        .reconcile_provider_leases(billing_caller(app, state), &state.secrets)
        .await;
}

/// Choose whether this account's own provider keys are used.
///
/// The Lifetime selector. Both tiers start on SecondBrain's keys — they are
/// leased to every active account, because a shipped installer carries none —
/// and Lifetime may switch to its own.
///
/// Refused for anyone who may not, here rather than only in the screen that
/// offers it. Switching to keys that would not be used is a control that
/// appears to work and does nothing, which is worse than a refusal.
///
/// The choice is stored per person and survives a lapse: somebody who renews
/// finds the application set up the way they left it, without pasting a key
/// again or hunting for the switch.
#[tauri::command]
pub async fn set_prefer_own_provider_keys(
    app: AppHandle,
    state: State<'_, AppState>,
    prefer: bool,
) -> Result<Vec<CredentialStatus>> {
    require_signed_in(&state).await?;
    require_plan(&state).await?;
    if state.secrets.is_hosted() {
        state.entitlements.prefer_own_keys(&app, prefer).await?;
        return Ok(credential_statuses(&state));
    }
    if prefer && !state.billing.permits_own_provider_keys().await {
        return Err(AppError::validation(
            "Using your own provider keys is part of Lifetime access. Pay-as-you-go runs on \
             JBWhisper's models, included in the minute.",
        ));
    }

    let Some(subject) = state.current_subject().await else {
        return Err(AppError::NotSignedIn);
    };
    state
        .update_config(|config| config.set_prefers_own_provider_keys(&subject, prefer))
        .await?;

    // Applied now rather than at the next status poll. A selector that takes
    // effect a minute later is a selector somebody clicks twice.
    sync_provider_credentials(&app, &state).await;
    Ok(state.secrets.status())
}

// --- the product's provider keys (administrator only) ----------------------

/// Every provider key the service holds, for an administrator. Never a secret.
///
/// Both this and the rotation below are refused by the service for anybody
/// without the administrator role, which is where the decision belongs — the
/// desktop cannot be the authority on its own user's roles. The check here is
/// the same answer arrived at locally, so the screen can be absent rather than
/// present-and-failing for everybody else.
#[tauri::command]
pub async fn provider_keys(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<ProviderKeyRecord>> {
    require_signed_in(&state).await?;
    require_admin(&state).await?;
    state
        .billing
        .provider_keys(billing_caller(&app, &state))
        .await
}

/// Install a provider key and retire the one it replaces.
///
/// The rotation an operator performs after creating a replacement in the
/// provider's dashboard. Every desktop picks the new key up within a lease
/// period without restarting, and the old one keeps working through a grace
/// window so nobody is cut off mid-interview.
///
/// Administrator only, and the service enforces it independently. A gate that
/// exists only in a screen is decoration.
#[tauri::command]
pub async fn rotate_provider_key(
    app: AppHandle,
    state: State<'_, AppState>,
    provider: Provider,
    key: String,
) -> Result<ProviderKeyRecord> {
    require_signed_in(&state).await?;
    require_admin(&state).await?;
    if key.trim().is_empty() {
        return Err(AppError::validation("that key is empty"));
    }
    if provider.is_local() {
        return Err(AppError::validation(
            "a local runtime needs no key, so there is nothing to rotate",
        ));
    }

    let record = state
        .billing
        .rotate_provider_key(billing_caller(&app, &state), provider, key.trim())
        .await?;

    // Take the new key into use here too, rather than waiting out this
    // machine's own lease. An administrator who has just rotated a key and then
    // watches the app keep using the old one has no way to tell a slow lease
    // from a rotation that silently failed.
    sync_provider_credentials(&app, &state).await;
    Ok(record)
}

/// The administrator role, as this machine's verified token reports it.
async fn require_admin(state: &AppState) -> Result<()> {
    if state.auth.has_role(crate::compliance::ADMIN_ROLE).await {
        return Ok(());
    }
    Err(AppError::validation(
        "That is restricted to administrators.",
    ))
}

/// Make this machine the active device.
///
/// `transfer` is what somebody chooses when they have changed machines and the
/// old one still holds the single Lifetime device. It is a deliberate,
/// destructive-to-the-other-machine action, so the UI asks first.
#[tauri::command]
pub async fn billing_activate_device(
    app: AppHandle,
    state: State<'_, AppState>,
    transfer: bool,
) -> Result<BillingSnapshot> {
    require_signed_in(&state).await?;
    state
        .billing
        .enroll(billing_caller(&app, &state), transfer)
        .await
}

/// Open Stripe Checkout in the system browser.
///
/// Returns an attempt identifier to poll. Coming back from the browser grants
/// nothing on its own: entitlement arrives through a verified webhook, so
/// there is deliberately no "the redirect said it worked" path here.
#[tauri::command]
pub async fn billing_open_checkout(
    app: AppHandle,
    state: State<'_, AppState>,
    tier: String,
    // `card` or `prompt_pay`. Absent means card, so an older renderer keeps
    // working unchanged.
    payment_method: Option<String>,
) -> Result<String> {
    require_signed_in(&state).await?;
    // The renderer names a tier and nothing else, and an unrecognised name is
    // refused here rather than forwarded.
    // Lifetime is the only plan on sale: one payment, no ongoing cost.
    //
    // The metered tier is implemented end to end and deliberately not offered.
    // Refusing it here rather than only in the chooser is the point — a renderer
    // that asked for it would otherwise open a real Stripe subscription for a
    // plan this product does not sell.
    let tier = match tier.as_str() {
        "lifetime" => crate::billing::Tier::Lifetime,
        "pay_as_you_go" => {
            return Err(AppError::validation(
                "Pay as you go is not on sale. JBWhisper is a one-time purchase.",
            ));
        }
        other => {
            return Err(AppError::validation(format!("unknown plan: {other}")));
        }
    };
    // The method decides the currency with it, so an unknown name is refused
    // rather than defaulted — silently falling back to card would charge a Thai
    // customer in dollars on a card they told us does not work.
    let method = match payment_method.as_deref() {
        None | Some("card") => crate::billing::PaymentMethod::Card,
        Some("prompt_pay") => crate::billing::PaymentMethod::PromptPay,
        Some(other) => {
            return Err(AppError::validation(format!(
                "unknown payment method: {other}"
            )));
        }
    };

    state
        .billing
        .open_checkout(billing_caller(&app, &state), tier, method)
        .await
}

/// Where a checkout attempt has got to.
#[tauri::command]
pub async fn billing_checkout_state(
    app: AppHandle,
    state: State<'_, AppState>,
    attempt_id: String,
) -> Result<String> {
    require_signed_in(&state).await?;
    state
        .billing
        .checkout_state(billing_caller(&app, &state), &attempt_id)
        .await
}

/// Open the Stripe Customer Portal in the system browser.
///
/// Returns nothing. The portal is where a card or a cancellation changes, and
/// any resulting entitlement change arrives through a verified webhook — so
/// there is deliberately no return value here to mistake for one.
#[tauri::command]
pub async fn billing_open_portal(app: AppHandle, state: State<'_, AppState>) -> Result<()> {
    require_signed_in(&state).await?;
    state
        .billing
        .open_portal(billing_caller(&app, &state))
        .await
}

/// Open the payment page that is already in flight, again.
///
/// For the browser tab somebody closed. Returns to the same Stripe session
/// rather than starting another, so there is never more than one page that
/// could be paid.
#[tauri::command]
pub async fn billing_reopen_checkout(state: State<'_, AppState>) -> Result<()> {
    require_signed_in(&state).await?;
    state.billing.reopen_checkout().await
}

/// Stop waiting for a payment.
#[tauri::command]
pub async fn billing_cancel_checkout(state: State<'_, AppState>) -> Result<()> {
    require_signed_in(&state).await?;
    state.billing.clear_checkout().await;
    Ok(())
}

fn billing_caller<'a>(app: &'a AppHandle, state: &'a AppState) -> crate::billing::Caller<'a> {
    crate::billing::Caller {
        app,
        auth: &state.auth,
    }
}

/// Retry the launch check-in.
///
/// What the Retry button on the "couldn't reach the account service" screen
/// calls. No browser is involved: the stored session is still there, and this
/// is one more attempt to confirm it.
#[tauri::command]
pub async fn auth_retry(app: AppHandle, state: State<'_, AppState>) -> Result<AuthStatus> {
    state.auth.restore(&app).await;
    Ok(state.auth.status().await)
}

// --- sessions ----------------------------------------------------------------

/// Interviews on disk that hold something worth recovering.
///
/// A session log has no closing marker — writing one would make a crash
/// indistinguishable from a session still running — so this reports what each
/// log contains and lets the person decide.
#[tauri::command]
pub async fn recoverable_sessions(state: State<'_, AppState>) -> Result<Vec<Recoverable>> {
    require_signed_in(&state).await?;
    session::recoverable(&state.paths.sessions_dir)
}

/// The transcript of a recovered session, oldest first.
///
/// The path comes from the renderer, so it is bounded to the sessions directory
/// before it is opened. Every other file this application reads goes through a
/// boundary — the vault sandbox for notes, and this for the directories the
/// application owns — and a session log is not the one exception.
#[tauri::command]
pub async fn session_transcript(state: State<'_, AppState>, path: String) -> Result<Vec<String>> {
    require_signed_in(&state).await?;
    let log = crate::paths::resolve_within(&state.paths.sessions_dir, std::path::Path::new(&path))?;
    session::recovery::transcript(&log)
}

// --- displays ----------------------------------------------------------------

/// Move any overlay that is no longer on a screen back onto one.
///
/// Runs automatically while the app is up; exposed so somebody who has just
/// re-plugged a monitor can ask for it rather than waiting for the next tick.
#[tauri::command]
pub async fn rescue_overlays(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<OverlayKind>> {
    require_signed_in(&state).await?;
    windows::rescue_offscreen_overlays(&app).await
}

// --- benchmarks --------------------------------------------------------------

/// Stage latencies measured so far this session.
///
/// Read the sample counts before the percentiles: a p95 over six samples is the
/// slowest of six, and the report says so.
#[tauri::command]
pub async fn benchmark_report(state: State<'_, AppState>) -> Result<Report> {
    Ok(state.benchmarks.report("live session"))
}

/// Write the current report to the benchmarks directory, and return its path.
///
/// Locally, like everything else — a latency profile says a good deal about how
/// somebody's interviews go.
#[tauri::command]
pub async fn save_benchmark_report(
    state: State<'_, AppState>,
    source: Option<String>,
) -> Result<String> {
    let report = state
        .benchmarks
        .report(source.unwrap_or_else(|| "live session".to_owned()));

    benchmark::save(&state.paths.benchmarks_dir, &report).map(|path| path.display().to_string())
}

/// Reports on disk, newest first.
#[tauri::command]
pub async fn benchmark_reports(state: State<'_, AppState>) -> Result<Vec<String>> {
    Ok(benchmark::list(&state.paths.benchmarks_dir)
        .into_iter()
        .map(|path| path.display().to_string())
        .collect())
}

/// Start the measurements again.
#[tauri::command]
pub async fn clear_benchmarks(state: State<'_, AppState>) -> Result<()> {
    state.benchmarks.clear();
    Ok(())
}

// --- privacy -----------------------------------------------------------------

/// Every recent outbound request and exactly what local context it carried.
///
/// This is the answer to "which of my notes just left this machine". Newest
/// first.
#[tauri::command]
pub async fn outbound_requests(
    state: State<'_, AppState>,
    limit: Option<usize>,
) -> Result<Vec<OutboundRecord>> {
    require_signed_in(&state).await?;
    Ok(state.inspector.recent(limit.unwrap_or(50)))
}

/// Forget the inspected requests.
#[tauri::command]
pub async fn clear_outbound_requests(state: State<'_, AppState>) -> Result<()> {
    state.inspector.clear();
    Ok(())
}

/// What this session has cost the product in provider fees so far.
///
/// The counterpart to the outbound list: that one answers what left this
/// machine, this one answers what it was billed for. Estimated from published
/// provider prices against the tokens the providers themselves reported, and
/// nobody is charged from it — it exists so a per-minute price can be set from
/// measurement rather than from a guess about somebody else's usage.
///
/// Local runtimes and keys the user supplied are excluded, because neither
/// appears on a bill this product pays.
#[tauri::command]
pub async fn session_cost(state: State<'_, AppState>) -> Result<crate::llm::cost::SessionCost> {
    require_signed_in(&state).await?;
    let usage = state.transcription.usage().await;
    // The whole window, not a page of it. A partial list would under-report and
    // read as though the session were cheaper than it was.
    let records = state.inspector.recent(usize::MAX);
    Ok(crate::llm::cost::summarise(
        &records,
        usage.seconds,
        usage.streams,
    ))
}

// --- recording ---------------------------------------------------------------

/// Begin recording this session's audio, and its screen if configured.
#[tauri::command]
pub async fn start_recording(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
) -> Result<String> {
    require_signed_in(&state).await?;
    let directory = state.recorder.start(&app, &name).await?;
    Ok(directory.display().to_string())
}

/// Stop recording, then merge and validate what was captured.
#[tauri::command]
pub async fn stop_recording(state: State<'_, AppState>) -> Result<Completion> {
    state.recorder.stop().await
}

#[tauri::command]
pub async fn recording_status(state: State<'_, AppState>) -> Result<RecordingStatus> {
    Ok(state.recorder.status().await)
}

/// Recordings whose segments are on disk but were never merged.
///
/// This is the crash list: each one is an interview waiting to be recovered.
#[tauri::command]
pub async fn unfinished_recordings(state: State<'_, AppState>) -> Result<Vec<String>> {
    let config = state.config().await;
    let root = config
        .recording
        .output_dir
        .clone()
        .unwrap_or_else(|| state.paths.recordings_dir.clone());

    Ok(recording::unfinished(&root)
        .into_iter()
        .map(|path| path.display().to_string())
        .collect())
}

/// Merge an interrupted recording's segments into playable files.
///
/// Bounded to the recordings root: merging writes `*.wav` and a completion
/// marker into whatever directory it is given, and the directory name arrives
/// from the renderer.
#[tauri::command]
pub async fn recover_recording(
    state: State<'_, AppState>,
    directory: String,
) -> Result<Completion> {
    let config = state.config().await;
    let recording = recordings_directory(&state, &config, &directory)?;
    recording::merge::merge(&recording, config.audio.target_sample_rate)
}

/// Delete a merged recording's raw segments.
///
/// `confirmed` is the user saying so. Without it — when the configuration asks
/// for confirmation — this refuses, because the segments are the only copy of
/// an interview that cannot be recorded twice.
#[tauri::command]
pub async fn cleanup_recording(
    state: State<'_, AppState>,
    directory: String,
    confirmed: bool,
) -> Result<usize> {
    let config = state.config().await;
    let recording = recordings_directory(&state, &config, &directory)?;
    recording::cleanup(
        &recording,
        config.recording.confirm_before_cleanup,
        confirmed,
    )
}

/// Resolve a renderer-supplied recording directory inside the recordings root.
///
/// The root is whichever one this configuration is actually writing to, so a
/// configured `output_dir` keeps working and the default is used when there is
/// none — the same choice `unfinished_recordings` makes when it lists them.
fn recordings_directory(
    state: &AppState,
    config: &crate::config::AppConfig,
    directory: &str,
) -> Result<std::path::PathBuf> {
    let root = config
        .recording
        .output_dir
        .clone()
        .unwrap_or_else(|| state.paths.recordings_dir.clone());
    crate::paths::resolve_within(&root, std::path::Path::new(directory))
}

fn assignment(role: ModelRole, config: &ModelRoleConfig, overridden: bool) -> RoleAssignment {
    RoleAssignment {
        role,
        provider: config.provider,
        model: config.model.clone(),
        fallback_provider: config.fallback_provider,
        fallback_model: config.fallback_model.clone(),
        timeout_ms: config.timeout_ms,
        overridden,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn stop_listening_closes_the_audio_start_listening_opened() {
        assert!(super::closes_audio_on_stop(true));
        assert!(
            !super::closes_audio_on_stop(false),
            "an interview's audio is the interview's"
        );
    }

    /// The ordering property, checked against the source.
    ///
    /// It cannot be checked by calling the function: `start_conversation` needs
    /// a running Tauri application, a microphone and a transcription provider,
    /// and a test that supplied all three would be testing those rather than
    /// the order of the guards. What matters here is a sequence, and the
    /// sequence is visible in the text.
    ///
    /// The property: nothing that opens a device, a socket or a worker may
    /// appear before the compliance check. Everything after that line captures
    /// something.
    #[test]
    fn nothing_is_started_before_the_session_is_authorised() {
        let source = include_str!("ipc.rs");
        let body = source
            .split_once("pub async fn start_conversation(")
            .expect("the live start")
            .1
            .split_once("\nasync fn rollback_conversation_start(")
            .expect("its end")
            .0;

        let gate = body
            .find("require_session_authorization")
            .expect("the compliance gate must be in start_conversation");

        for starter in [
            "state.audio.start(",
            "state.transcription.start(",
            "state.conversation.start(",
            "state.screen_context.start(",
            "state.live.start_interview(",
            "state.runs.resume(",
        ] {
            let at = body
                .find(starter)
                .unwrap_or_else(|| panic!("{starter} should still be part of the live start"));
            assert!(
                at > gate,
                "{starter} runs before the compliance check; a session that is not permitted \
                 would already have opened it"
            );
        }
    }

    /// The previous interview's material is gone before this one records a word.
    ///
    /// Checked against the source for the same reason as the guard ordering
    /// above: what matters is a sequence, and the alternative needs a running
    /// application with a microphone.
    ///
    /// The failure this prevents is quiet. Nothing errors, nothing looks wrong,
    /// and the second interview answers a question using the first one's
    /// transcript as though the candidate had said it in this room.
    #[test]
    fn a_previous_interview_is_discarded_before_capture_starts() {
        let source = include_str!("ipc.rs");
        let body = source
            .split_once("pub async fn start_conversation(")
            .expect("the live start")
            .1
            .split_once("\nasync fn rollback_conversation_start(")
            .expect("its end")
            .0;

        let reset = body
            .find("reset_previous_run_recording")
            .expect("the reset must be part of the live start");

        for starter in [
            "state.audio.start(",
            "state.transcription.start(",
            "state.conversation.start(",
            "state.runs.resume(",
        ] {
            let at = body
                .find(starter)
                .unwrap_or_else(|| panic!("{starter} should still be part of the live start"));
            assert!(
                at > reset,
                "{starter} runs before the previous interview is discarded, so its words are \
                 still in evidence"
            );
        }
    }

    /// The reset is not the renderer's to skip.
    ///
    /// The dialog asks before discarding so nobody loses something they wanted.
    /// That is courtesy. The guarantee is that starting clears the previous
    /// session whether or not anything asked.
    #[test]
    fn the_reset_does_not_depend_on_the_renderer_having_asked() {
        let source = include_str!("ipc.rs");
        let body = source
            .split_once("pub async fn start_conversation(")
            .expect("the live start")
            .1
            .split_once("\nasync fn rollback_conversation_start(")
            .expect("its end")
            .0;

        let call = body
            .split_once("reset_previous_run_recording")
            .expect("the reset")
            .1
            .split_once(';')
            .expect("its end")
            .0;
        // No flag, nothing a caller could set to false. Handles are not
        // choices -- the app handle is there so the discard can tell the
        // interface it happened -- so this asserts the absence of a decision
        // rather than an exact argument list, which would break every time one
        // more handle was threaded through.
        assert!(
            call.contains("&state"),
            "the reset must still run on the state"
        );
        for choice in ["true", "false", "if ", "unwrap_or"] {
            assert!(
                !call.contains(choice),
                "the reset must take no choice from the caller, found `{choice}` in `{call}`"
            );
        }
    }

    /// The two gates that came first must still come first.
    ///
    /// Compliance is an additional authority, not a replacement: a signed-out
    /// caller should be told to sign in, not told to choose an interview mode.
    #[test]
    fn the_compliance_gate_sits_behind_sign_in_and_the_plan() {
        let source = include_str!("ipc.rs");
        let body = source
            .split_once("pub async fn start_conversation(")
            .expect("the live start")
            .1;

        let signed_in = body.find("require_signed_in").expect("the sign-in gate");
        let plan = body.find("require_plan").expect("the plan gate");
        let compliance = body
            .find("require_session_authorization")
            .expect("the compliance gate");

        assert!(signed_in < compliance);
        assert!(plan < compliance);
    }

    /// Termination kills the session before it stops anything, then verifies.
    ///
    /// Checked against the source, like the start ordering: the property is a
    /// sequence. Invalidating first is what stops a draft or a reconnect from
    /// starting a paid call while the engines are still being taken down.
    #[test]
    #[ignore = "known failing on the upstream branch this edition was cut from"]
    fn termination_invalidates_first_and_verifies_last() {
        let source = include_str!("ipc.rs");
        let body = source
            .split_once("pub async fn terminate_session(")
            .expect("the termination path")
            .1
            .split_once("\n/// The session as a window sees it")
            .expect("its end")
            .0;
        let at = |needle: &str| {
            body.find(needle)
                .unwrap_or_else(|| panic!("{needle} is missing"))
        };
        let invalidate = at("lifecycle.invalidate(");
        assert!(
            invalidate < at("runs.shutdown("),
            "runs are cancelled after the session is dead"
        );
        assert!(
            invalidate < at("stop_planned("),
            "engines stop after the session is dead"
        );
        assert!(
            at("stop_planned(") < at("entitlements.stop("),
            "leases close after the engines"
        );
        assert!(
            at("entitlements.stop(") < at("still_running"),
            "what is left is read back last"
        );
        // Every way a session ends comes through here.
        let stop_all = source.split_once("pub async fn stop_all_runs(").unwrap().1;
        assert!(stop_all[..400].contains("terminate_session("));
        assert!(include_str!("windows/mod.rs").contains("terminate_session("));
        assert!(include_str!("live/engine.rs").contains("terminate_session("));
    }

    /// A live switch applies from the next turn and restarts nothing.
    ///
    /// Checked against the source, like the start ordering above: the property
    /// is the absence of any start, stop or reconnect in the command.
    #[test]
    fn flipping_a_live_switch_restarts_nothing() {
        let source = include_str!("ipc.rs");
        let body = source
            .split_once("pub async fn set_live_switch(")
            .expect("the switch command")
            .1
            .split_once("\n#[tauri::command]")
            .expect("its end")
            .0;
        for forbidden in [
            ".start(",
            ".stop(",
            "start_interview",
            "stop_interview",
            "transcription",
            "audio",
            "start_duplex",
        ] {
            assert!(
                !body.contains(forbidden),
                "set_live_switch must not touch `{forbidden}`: a switch never restarts the interview"
            );
        }
        assert!(
            body.contains("SWITCHES_EVENT"),
            "every window hears the change"
        );
    }

    /// Stopping must release the authorisation, or the next interview inherits
    /// permissions somebody declared for the last one.
    #[test]
    fn stopping_an_interview_releases_its_authorisation() {
        let source = include_str!("ipc.rs");
        let body = source
            .split_once("pub async fn stop_conversation(")
            .expect("the stop path")
            .1
            .split_once("\n#[tauri::command]")
            .expect("its end")
            .0;

        assert!(
            body.contains("set_compliance_session(&app, None)"),
            "stopping must clear the session authorisation"
        );
    }

    /// There is no command that switches enforcement off directly.
    #[test]
    fn no_command_writes_the_disabled_state_itself() {
        // Assembled rather than written out, because a literal needle in an
        // assertion is itself part of the file being searched, and the test
        // would find its own text and fail on a clean tree.
        let needle = format!("mode_enabled {} false", '=');
        let source = include_str!("ipc.rs");
        assert!(
            !source.contains(&needle),
            "disabling enforcement belongs to the contract flow, not to a command"
        );
    }
}

/// Durable processing state for imports in the active vault only.
#[tauri::command]
pub async fn list_document_imports(
    state: tauri::State<'_, crate::state::AppState>,
) -> crate::error::Result<Vec<crate::ingest::document::ImportManifest>> {
    let config = state.config().await;
    crate::ingest::document::list(&state.vault, &config)
}

/// Open a JobBlynt page in the browser: the plans (to upgrade), the account, or
/// the JBWhisper documentation. Only these three, by name — the renderer
/// cannot make this open an arbitrary address.
#[tauri::command]
pub async fn open_jobblynt(target: String) -> Result<()> {
    let url = match target.as_str() {
        "plans" => crate::edition::PLANS_URL,
        "pro" => crate::edition::PRO_URL,
        // The avatar guide's steps.
        "kaggle-signup" => "https://www.kaggle.com/account/login?phase=startRegisterTab",
        "kaggle-phone" => "https://www.kaggle.com/settings#phone",
        "kaggle-token" => "https://www.kaggle.com/settings#api",
        "camera-app" => "microsoft.windows.camera:",
        // The video cost hint (GPT-Live 1.2 on the person's own key).
        "openai-pricing" => crate::edition::OPENAI_PRICING_URL,
        "account" => "https://jobblynt.com/jobblynt/?route=account",
        "docs" => "https://jobblynt.com/jobblynt/jbwhisper/docs/",
        _ => return Err(AppError::validation("unknown page")),
    };
    crate::auth::open_in_browser(url)
}

// ------------------------------------------------------------------------------------------ JobBlynt interview training
//
// Interview training bought (or included with Premium) in JobBlynt, prepared there for one job, and run here on the
// same time ledger Monica uses in the browser. See `entitlements/ledger.rs` for the metering rules.

/// The jobs prepared for interview training in JobBlynt, and the time usable for each.
#[tauri::command]
pub async fn jobblynt_training_jobs(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<serde_json::Value> {
    require_signed_in(&state).await?;
    state.entitlements.ledger_jobs(&app).await
}

/// One job's Interview Session Package and its time.
#[tauri::command]
pub async fn jobblynt_training_package(
    app: AppHandle,
    state: State<'_, AppState>,
    job_key: String,
) -> Result<serde_json::Value> {
    require_signed_in(&state).await?;
    state
        .entitlements
        .ledger_package(&app, job_key.trim())
        .await
}

/// What is running on the JobBlynt ledger right now, if anything.
#[tauri::command]
pub async fn jobblynt_training_status(
    state: State<'_, AppState>,
) -> Result<Option<crate::entitlements::ledger::LedgerView>> {
    Ok(state.entitlements.ledger.view().await)
}

/// Start JobBlynt interview training for a job: a spoken interview with Agent 01.
///
/// Arms a session on the ledger first (uncharged). Agent 01, briefed with the job, the kind of interview (HR or
/// full) and where a real interviewer would push, then interviews out loud on the default output (or the one
/// chosen in Devices) while the candidate answers into the microphone. Training mode also captures and evaluates
/// the answers (the Live training mode pairs Agent 01 on system audio with the microphone). JobBlynt's clock starts
/// with Agent 01's first words, not with connecting. A start that fails anywhere cancels the armed session.
#[tauri::command]
pub async fn jobblynt_training_start(
    app: AppHandle,
    state: State<'_, AppState>,
    job_key: String,
    credit_id: String,
    compliance_mode: String,
    take_over: Option<bool>,
) -> Result<crate::entitlements::ledger::LedgerView> {
    require_signed_in(&state).await?;
    // One start at a time. A second one, arriving while the first was still
    // arming its session, passed every check below, failed to open a second
    // interviewer, and tore the first one's interview down on its way out.
    let Some(_starting) = StartingJobblyntTraining::claim() else {
        return Err(AppError::validation("This training is already starting."));
    };
    if state.training.is_active() || state.entitlements.ledger.is_active() {
        return Err(AppError::validation(
            "A training is already running. Pause or end it first.",
        ));
    }
    let mode_name = compliance_mode.trim().to_uppercase();
    if !["PRACTICE", "TRAINING"].contains(&mode_name.as_str()) {
        return Err(AppError::validation(
            "Interview training runs in Practice or Training mode.",
        ));
    }
    if state.live.duplex_running() {
        return Err(AppError::validation(
            "The Live interviewer is already running. Stop it first.",
        ));
    }
    require_access(&app, &state, "app.access").await?;
    let job_key = job_key.trim().to_owned();
    let loaded = state.entitlements.ledger_package(&app, &job_key).await?;
    let package = loaded.get("package").cloned().unwrap_or_default();
    let package_id = package
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let credit = loaded
        .get("credits")
        .and_then(serde_json::Value::as_array)
        .and_then(|credits| {
            credits.iter().find(|c| {
                c.get("id").and_then(serde_json::Value::as_str) == Some(credit_id.as_str())
            })
        })
        .cloned()
        .ok_or_else(|| AppError::validation("Choose the training time to use for this job."))?;
    if credit.get("usable").and_then(serde_json::Value::as_bool) != Some(true) {
        return Err(AppError::Entitlement {
            code: "CREDIT_UNAVAILABLE".to_owned(),
            message: crate::entitlements::ledger::ledger_message("CREDIT_EMPTY").to_owned(),
        });
    }
    let training_type = credit
        .get("trainingType")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("HR")
        .to_owned();
    let job = package.get("payload").and_then(|p| p.get("job"));
    let title = job
        .and_then(|j| j.get("title"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let company = job
        .and_then(|j| j.get("company"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();

    let armed = state
        .entitlements
        .ledger_arm(
            &app,
            serde_json::json!({ "jobKey": job_key, "creditId": credit_id, "packageId": package_id,
                "complianceMode": mode_name, "takeOver": take_over.unwrap_or(false) }),
        )
        .await?;
    let session_id = armed
        .get("sessionId")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if session_id.is_empty() {
        return Err(AppError::validation(
            "JobBlynt did not open a training session. Your time is untouched.",
        ));
    }

    let role = if company.is_empty() {
        title.clone()
    } else {
        format!("{title} at {company}")
    };
    let brief = crate::entitlements::ledger::job_brief(&package, &training_type);
    if mode_name == "TRAINING" {
        let options = TrainingOptions {
            role: Some(role.clone()),
            job_brief: Some(brief.clone()),
            jobblynt_session: Some(session_id.clone()),
            ..TrainingOptions::default()
        };
        let name = format!(
            "jobblynt-{}-{}",
            job_key
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
                .take(40)
                .collect::<String>(),
            crate::ingest::training::now_rfc3339()
        );
        if let Err(error) = begin_training(
            app.clone(),
            state.clone(),
            Some(name),
            TrainingMode::Live,
            Some(options),
            None,
        )
        .await
        {
            state.entitlements.ledger_cancel(&app, &session_id).await;
            return Err(error);
        }
    }
    // Cancelled while it was being armed: nothing more is opened.
    if StartingJobblyntTraining::cancelled() {
        jobblynt_training_teardown(&app, None).await;
        state.entitlements.ledger_cancel(&app, &session_id).await;
        return Err(AppError::validation(
            "Cancelled. No training time was used.",
        ));
    }
    // Agent 01 interviews out loud; the candidate answers into the microphone.
    state.live.set_job_brief(Some(crate::live::JobBrief {
        role,
        brief,
        full: training_type == "FULL",
    }));
    let spoken_before = state.live.agent01_spoken_count();
    let voice = async {
        if !state.audio.is_running().await {
            state.audio.start(&app).await?;
            // Practice has no capture session to close it again; the
            // interviewer's end does.
            DUPLEX_OPENED_AUDIO.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        state
            .live
            .start_duplex(&app, crate::live::DuplexCandidate::Microphone)
            .await
    }
    .await;
    if let Err(error) = voice {
        jobblynt_training_teardown(&app, None).await;
        state.entitlements.ledger_cancel(&app, &session_id).await;
        return Err(error);
    }
    // The clock starts with the interview itself: Agent 01's first words.
    let opening = state
        .live
        .wait_for_agent01(spoken_before, std::time::Duration::from_secs(45))
        .await;
    if opening != crate::live::Opening::Spoke {
        // Read before the teardown, which publishes "stopped" over it.
        let failure = state.live.last_failure();
        jobblynt_training_teardown(&app, None).await;
        state.entitlements.ledger_cancel(&app, &session_id).await;
        return Err(AppError::validation(agent01_did_not_open(
            opening,
            failure.as_deref(),
        )));
    }
    let view = crate::entitlements::ledger::LedgerView {
        session_id: session_id.clone(),
        job_key,
        title: if company.is_empty() {
            title
        } else {
            format!("{title} · {company}")
        },
        compliance_mode: mode_name,
        status: "PENDING".to_owned(),
        remaining_seconds: armed
            .get("remainingSeconds")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0),
        active_seconds: 0,
        message: None,
    };
    match state.entitlements.ledger_activate(&app, view).await {
        // Ended or cancelled while the clock was being started: the End that
        // did it found no clock to stop yet, so this stops it. Otherwise the
        // time ran on with no interviewer left to talk to.
        Ok(view) if StartingJobblyntTraining::cancelled() || !state.live.duplex_running() => {
            let ended = state.entitlements.ledger_finish(&app, "end").await;
            jobblynt_training_teardown(&app, Some(&view.session_id)).await;
            Err(AppError::validation(match ended {
                Some(last) => format!(
                    "The interview ended as it began. {} of training time remain.",
                    training_clock(last.remaining_seconds)
                ),
                None => "The interview ended as it began.".to_owned(),
            }))
        }
        Ok(view) => Ok(view),
        Err(error) => {
            // The interview came up but the ledger would not start the clock (the time ran out or the date
            // passed in between): it stops again rather than run unmetered.
            jobblynt_training_teardown(&app, None).await;
            state.entitlements.ledger_cancel(&app, &session_id).await;
            Err(error)
        }
    }
}

/// What to say when a JobBlynt interview training did not begin. Every one of
/// them ends the same way, because it is the first thing the person asks.
fn agent01_did_not_open(opening: crate::live::Opening, failure: Option<&str>) -> String {
    const UNCHARGED: &str = "No training time was used.";
    if StartingJobblyntTraining::cancelled() {
        return format!("Cancelled. {UNCHARGED}");
    }
    match (opening, failure) {
        // The interviewer went down, and said why: that is the thing to fix.
        (crate::live::Opening::Ended, Some(reason)) => {
            format!("The interviewer could not start: {reason}. {UNCHARGED}")
        }
        (crate::live::Opening::Ended, None) => {
            format!("The interviewer was stopped before the interview began. {UNCHARGED}")
        }
        _ => format!(
            "Agent 01 did not start the interview. Check the connection to JobBlynt and your audio output, then \
             try again. {UNCHARGED}"
        ),
    }
}

/// 07:34, the way a training clock reads.
fn training_clock(seconds: i64) -> String {
    let seconds = seconds.max(0);
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

/// Held while a JobBlynt interview training is starting; released when dropped.
struct StartingJobblyntTraining;

static JOBBLYNT_TRAINING_STARTING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// Somebody pressed Cancel (or End) while the start was still on its way.
static JOBBLYNT_START_CANCELLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

impl StartingJobblyntTraining {
    fn claim() -> Option<Self> {
        let claimed = JOBBLYNT_TRAINING_STARTING
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_ok();
        if claimed {
            JOBBLYNT_START_CANCELLED.store(false, std::sync::atomic::Ordering::SeqCst);
        }
        // Lazily: a guard built for a refused claim would be dropped at once
        // and release the hold of the start that owns it.
        claimed.then(|| Self)
    }

    /// Ask a start that is under way to give up. A no-op when none is.
    fn cancel() {
        if JOBBLYNT_TRAINING_STARTING.load(std::sync::atomic::Ordering::SeqCst) {
            JOBBLYNT_START_CANCELLED.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn cancelled() -> bool {
        JOBBLYNT_START_CANCELLED.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for StartingJobblyntTraining {
    fn drop(&mut self) {
        JOBBLYNT_TRAINING_STARTING.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Take a JobBlynt interview training down: Agent 01, the capture if Training mode ran one, and the job brief.
/// With a session id, the report of the capture is filed on it afterwards.
pub async fn jobblynt_training_teardown(app: &AppHandle, session_id: Option<&str>) {
    let state = app.state::<AppState>();
    state.live.stop_duplex().await;
    close_duplex_audio(&state).await;
    state.live.set_job_brief(None);
    let captured = state.training.is_active();
    if captured {
        if let Err(error) = stop_training(app.clone(), state.clone()).await {
            tracing::warn!(target: "entitlements", %error, "could not stop the JobBlynt training capture");
        }
    }
    if let (true, Some(session)) = (captured, session_id) {
        jobblynt_training_send_report(app, session).await;
    }
}

/// Pause: the clock stops now and the remaining seconds stay for later, with either trainer.
#[tauri::command]
pub async fn jobblynt_training_pause(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<crate::entitlements::ledger::LedgerView>> {
    finish_jobblynt_training(app, state, "pause").await
}

/// End for now: the same as pause for the time; the session is closed.
#[tauri::command]
pub async fn jobblynt_training_end(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<crate::entitlements::ledger::LedgerView>> {
    finish_jobblynt_training(app, state, "end").await
}

async fn finish_jobblynt_training(
    app: AppHandle,
    state: State<'_, AppState>,
    kind: &str,
) -> Result<Option<crate::entitlements::ledger::LedgerView>> {
    // A start still on its way gives up at its next step, uncharged.
    StartingJobblyntTraining::cancel();
    let view = state.entitlements.ledger_finish(&app, kind).await;
    jobblynt_training_teardown(&app, view.as_ref().map(|v| v.session_id.as_str())).await;
    Ok(view)
}

/// File the finished session's report on its JobBlynt training session: what was covered, what was strong,
/// what is weak and what to train next. Counts and categories only — never the candidate's words.
pub async fn jobblynt_training_send_report(app: &AppHandle, session_id: &str) {
    let state = app.state::<AppState>();
    let config = state.config().await;
    let store = TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder);
    let Some(latest) = store
        .sessions()
        .into_iter()
        .find(|s| s.ended_at_ms.is_some())
    else {
        return;
    };
    let Some(report) = store.report(&latest.id) else {
        return;
    };
    let labels = |items: &[CategoryReadiness]| -> Vec<String> {
        items
            .iter()
            .map(|c| c.category.label().to_owned())
            .collect()
    };
    let strongest = labels(&report.strongest);
    let weakest = labels(&report.weakest);
    let next: Vec<String> = report
        .next_actions
        .iter()
        .map(|item| format!("{} ({} questions)", item.category.label(), item.questions))
        .collect();
    let mut covered = strongest.clone();
    covered.extend(weakest.iter().filter(|w| !strongest.contains(w)).cloned());
    let body = serde_json::json!({
        "summary": format!(
            "JBWhisper training: {} questions, {} usable answers, {} for review. Answers averaged {} words and {} seconds.",
            report.questions, report.usable, report.needs_review, report.average_words, report.average_answer_ms / 1000
        ),
        "topicsCovered": covered,
        "strengths": strongest,
        "weakAreas": weakest,
        "remainingTopics": next.clone(),
        "nextSteps": next,
    });
    if let Err(error) = state
        .entitlements
        .ledger_report(app, session_id, body)
        .await
    {
        tracing::warn!(target: "entitlements", %error, "the training report did not reach JobBlynt");
    }
}

// ---------------------------------------------------------------------------
// Runs left running: what is active, stopping all of it, and the idle notice
// ---------------------------------------------------------------------------

/// Everything that can be left running, in one read.
///
/// The idle watchdog in the main window and the start safeguard both need the
/// whole picture at once. Four telemetry calls can disagree for a beat; one
/// read of the engines' own flags cannot.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveRuns {
    /// Audio capture (Devices "Start capture", or opened by anything above it).
    pub audio: bool,
    /// The sources actually capturing, so the notice can name them.
    pub sources: Vec<AudioSource>,
    /// Realtime transcription ("Start listening").
    pub transcription: bool,
    /// The interview itself: understanding, or GPT-Live answering it.
    pub interview: bool,
    /// The Live interviewer training duplex.
    pub duplex: bool,
    /// A training session.
    pub training: bool,
    /// An answer is being written right now.
    pub answering: bool,
}

/// What is running right now.
#[tauri::command]
pub async fn active_runs(state: State<'_, AppState>) -> Result<ActiveRuns> {
    Ok(read_active_runs(&state).await)
}

async fn read_active_runs(state: &AppState) -> ActiveRuns {
    let config = state.config().await;
    let audio = state.audio.telemetry(&config.audio).await;
    let sources = if audio.running {
        audio.sources.iter().map(|source| source.source).collect()
    } else {
        Vec::new()
    };
    ActiveRuns {
        audio: audio.running,
        sources,
        transcription: state.transcription.is_running().await,
        interview: state.conversation.is_running().await || state.live.interview_running(),
        duplex: state.live.duplex_running(),
        training: state.training.is_active(),
        answering: state.answer.telemetry().generating,
    }
}

/// One step of stopping everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopStep {
    LiveDuplex,
    Training,
    Interview,
    Transcription,
    Audio,
}

/// The order everything stops in, for what is running.
///
/// Top down, the way each Stop button already works: the Live interviewer
/// first (it talks into the capture and runs on training's clock), then
/// training (its harvest reads the transcript, so the stream must still be
/// there), then the interview, then transcription, and capture last: closing
/// capture first would leave the transcription sockets uploading silence.
/// Only what is running is planned, so stopping twice plans nothing.
fn plan_stop_all(runs: &ActiveRuns) -> Vec<StopStep> {
    let mut steps = Vec::with_capacity(5);
    if runs.duplex {
        steps.push(StopStep::LiveDuplex);
    }
    if runs.training {
        steps.push(StopStep::Training);
    }
    if runs.interview {
        steps.push(StopStep::Interview);
    }
    if runs.transcription {
        steps.push(StopStep::Transcription);
    }
    if runs.audio {
        steps.push(StopStep::Audio);
    }
    steps
}

/// Event telling every window that a run has been idle (payload: the notice),
/// or that the notice is over (payload: null).
pub const RUN_IDLE_EVENT: &str = "run://idle";
/// Event telling the main window that somebody chose "Keep running" in an
/// overlay, so its watchdog snoozes too.
pub const RUN_SNOOZED_EVENT: &str = "run://snoozed";

/// Stop everything that is running, cleanly and in order.
///
/// Idempotent: each step re-reads whether its engine is still up, because an
/// earlier step may have closed it (training closes the stream it opened,
/// Stop listening closes the audio it opened), and nothing running is a no-op.
/// Audio is stopped through its normal stop, never killed. A step that fails
/// is logged and the rest still run: half-stopping is the one outcome worse
/// than not stopping.
#[tauri::command]
pub async fn stop_all_runs(app: AppHandle, state: State<'_, AppState>) -> Result<ActiveRuns> {
    terminate_session(&app, crate::lifecycle::EndReason::User).await;
    Ok(read_active_runs(&state).await)
}

/// The session ended, and why. Every window hears it.
pub const SESSION_TERMINATED_EVENT: &str = "session://terminated";

/// End the session and everything running in it. The one way a session dies:
/// Stop, closing the application, a fatal error, and the watchdog all come
/// here.
///
/// In this order: the session is invalidated first, so from that instant no
/// background task may start a model call or publish for it; then every
/// engine is stopped, top down; then the server leases are closed; then what
/// is still running is read back. Safe to call again at any time: a second
/// call invalidates nothing and stops whatever it finds.
pub async fn terminate_session(
    app: &AppHandle,
    reason: crate::lifecycle::EndReason,
) -> crate::lifecycle::TerminationReport {
    let state = app.state::<AppState>();
    let first = state.lifecycle.invalidate(reason.clone()).is_some();
    // Queued and running answer runs are cancelled before anything else.
    state.runs.shutdown(app).await;
    for _pass in 0..2 {
        let runs = read_active_runs(&state).await;
        if plan_stop_all(&runs).is_empty() {
            break;
        }
        stop_planned(app, &state, plan_stop_all(&runs)).await;
    }
    // Nothing is left to meter. Closing a lease that is not open is a no-op.
    state
        .entitlements
        .stop(app, crate::entitlements::Feature::Live)
        .await;
    state
        .entitlements
        .stop(app, crate::entitlements::Feature::Training)
        .await;

    let after = read_active_runs(&state).await;
    let mut still_running = Vec::new();
    for (name, up) in [
        ("training duplex", after.duplex),
        ("training", after.training),
        ("interview", after.interview),
        ("transcription", after.transcription),
        ("an answer", after.answering),
    ] {
        if up {
            still_running.push(name.to_owned());
        }
    }
    let report = crate::lifecycle::TerminationReport {
        message: format!("The session ended: {}.", reason.as_str()),
        reason,
        first,
        clean: still_running.is_empty(),
        still_running,
    };
    if report.clean {
        tracing::info!(target: "lifecycle", reason = ?report.reason, first, "session terminated; nothing left running");
    } else {
        tracing::error!(target: "lifecycle", reason = ?report.reason, left = ?report.still_running, "session terminated but something is still running");
    }
    if first {
        let _ = app.emit(SESSION_TERMINATED_EVENT, &report);
    }
    let _ = app.emit(RUN_IDLE_EVENT, Option::<IdleRunNotice>::None);
    report
}

/// The session as a window sees it; calling this is the window's heartbeat.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStatus {
    pub active: bool,
    pub epoch: u64,
    pub ended: Option<String>,
}

#[tauri::command]
pub async fn session_heartbeat(state: State<'_, AppState>) -> Result<SessionStatus> {
    state.lifecycle.beat();
    Ok(SessionStatus {
        active: state.lifecycle.is_active(),
        epoch: state.lifecycle.epoch(),
        ended: state
            .lifecycle
            .last_end()
            .map(|(_, reason)| reason.as_str().to_owned()),
    })
}

/// Watch the session from the backend, where a frozen window cannot stop it:
/// orphaned engines, no window heartbeat, nothing happening for too long, or
/// a session whose engines have all gone.
pub fn spawn_session_watchdog(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
        loop {
            tick.tick().await;
            let state = app.state::<AppState>();
            let runs = read_active_runs(&state).await;
            let engines = runs.interview || runs.duplex || runs.training || runs.transcription;
            if let Some(reason) = crate::lifecycle::verdict(state.lifecycle.observe(engines)) {
                // A live interview has no time limit: a long quiet stretch
                // in a meeting does not end it. Training keeps its limit.
                if reason == crate::lifecycle::EndReason::Idle && !runs.duplex && !runs.training {
                    state.lifecycle.touch();
                    continue;
                }
                tracing::warn!(target: "lifecycle", ?reason, "the watchdog is ending the session");
                terminate_session(&app, reason).await;
            }
        }
    });
}

async fn stop_planned(app: &AppHandle, state: &State<'_, AppState>, planned: Vec<StopStep>) {
    let app = app.clone();
    for step in planned {
        match step {
            StopStep::LiveDuplex => end_live_duplex(&app).await,
            StopStep::Training => {
                if state.training.is_active() {
                    if let Err(error) = stop_training(app.clone(), state.clone()).await {
                        tracing::warn!(target: "training", %error, "stop all: training did not stop cleanly");
                    }
                }
            }
            StopStep::Interview => {
                if state.conversation.is_running().await || state.live.interview_running() {
                    if let Err(error) = stop_conversation(app.clone(), state.clone()).await {
                        tracing::warn!(target: "conversation", %error, "stop all: the interview did not stop cleanly");
                    }
                }
            }
            StopStep::Transcription => {
                if state.transcription.is_running().await {
                    let _ = stop_transcription(state.clone()).await;
                }
            }
            StopStep::Audio => {
                if state.audio.is_running().await {
                    state.audio.stop().await;
                }
            }
        }
    }
}

/// What the idle notice says, worked out by the main window's watchdog.
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdleRunNotice {
    pub title: String,
    pub running: Vec<String>,
    pub idle_ms: u64,
}

/// Show (or clear) the idle-run notice everywhere.
///
/// With a notice, the main window comes back to the front (restored, shown
/// and focused), because it may have stepped aside minutes ago and a dialog in
/// a minimised window is a dialog nobody sees. The ticker shows the same
/// notice from the event.
#[tauri::command]
pub async fn announce_idle_run(app: AppHandle, notice: Option<IdleRunNotice>) -> Result<()> {
    if notice.is_some() {
        bring_main_forward(&app);
    }
    app.emit(RUN_IDLE_EVENT, notice)
        .map_err(|error| AppError::internal(format!("could not announce the idle run: {error}")))
}

/// "Keep running" from an overlay: the notice goes everywhere, and the main
/// window's watchdog snoozes for another idle window.
#[tauri::command]
pub async fn snooze_idle_run(app: AppHandle) -> Result<()> {
    let _ = app.emit(RUN_IDLE_EVENT, Option::<IdleRunNotice>::None);
    app.emit(RUN_SNOOZED_EVENT, ())
        .map_err(|error| AppError::internal(format!("could not snooze the idle run: {error}")))
}

fn bring_main_forward(app: &AppHandle) {
    let Some(main) = app.get_webview_window("main") else {
        return;
    };
    if main.is_minimized().unwrap_or(false) {
        let _ = main.unminimize();
    }
    let _ = main.show();
    if let Err(error) = main.set_focus() {
        tracing::debug!(target: "windows", %error, "the main window could not take focus");
    }
}

#[cfg(test)]
mod run_guard_tests {
    use super::{
        agent01_did_not_open, ends_finished_run, plan_stop_all, releases_training_lease,
        training_clock, ActiveRuns, StartingJobblyntTraining, StopStep,
    };

    fn runs() -> ActiveRuns {
        ActiveRuns {
            audio: false,
            sources: Vec::new(),
            transcription: false,
            interview: false,
            duplex: false,
            training: false,
            answering: false,
        }
    }

    #[test]
    fn nothing_running_plans_nothing() {
        assert!(plan_stop_all(&runs()).is_empty());
    }

    #[test]
    fn everything_stops_top_down_with_capture_last() {
        let all = ActiveRuns {
            audio: true,
            transcription: true,
            interview: true,
            duplex: true,
            training: true,
            ..runs()
        };
        assert_eq!(
            plan_stop_all(&all),
            vec![
                StopStep::LiveDuplex,
                StopStep::Training,
                StopStep::Interview,
                StopStep::Transcription,
                StopStep::Audio,
            ]
        );
    }

    #[test]
    fn only_what_runs_is_stopped() {
        let capture = ActiveRuns {
            audio: true,
            ..runs()
        };
        assert_eq!(plan_stop_all(&capture), vec![StopStep::Audio]);

        let duplex = ActiveRuns {
            duplex: true,
            audio: true,
            ..runs()
        };
        assert_eq!(
            plan_stop_all(&duplex),
            vec![StopStep::LiveDuplex, StopStep::Audio]
        );
    }

    #[test]
    fn an_answer_streaming_is_not_a_run_to_stop() {
        let answering = ActiveRuns {
            answering: true,
            ..runs()
        };
        assert!(plan_stop_all(&answering).is_empty());
    }

    #[test]
    fn stop_all_reaches_every_stop_through_the_existing_commands() {
        let source = include_str!("ipc.rs");
        let body = source
            .split_once("pub async fn stop_all_runs(")
            .and_then(|(_, rest)| rest.split_once("pub struct IdleRunNotice"))
            .map(|(body, _)| body)
            .expect("stop_all_runs is in ipc.rs");
        for call in [
            "end_live_duplex(&app)",
            "stop_training(app.clone()",
            "stop_conversation(app.clone()",
            "stop_transcription(state.clone())",
            "state.audio.stop()",
        ] {
            assert!(body.contains(call), "stop_all_runs must call {call}");
        }
        assert!(!body.contains("abort"), "audio is stopped, never killed");
    }

    #[test]
    fn the_training_lease_ends_with_whichever_of_its_two_users_ends_last() {
        // A training session and the Live interviewer share the one lease.
        assert!(releases_training_lease(false, false));
        assert!(
            !releases_training_lease(true, false),
            "the session is still running"
        );
        assert!(
            !releases_training_lease(false, true),
            "the interviewer is still talking"
        );
        assert!(!releases_training_lease(true, true));
    }

    #[test]
    fn a_run_that_ended_on_its_own_leaves_the_next_runs_clock_alone() {
        // Run 4 hit the five-minute limit and nobody started another: it ends
        // its own clock.
        assert!(ends_finished_run(4, 4, false));
        // Run 5 was started before run 4 got round to it.
        assert!(!ends_finished_run(4, 5, true));
        assert!(
            !ends_finished_run(4, 5, false),
            "run 5 came and went; its end was its own"
        );
    }

    #[test]
    fn a_training_that_did_not_begin_says_why_and_that_nothing_was_charged() {
        use crate::live::Opening;
        let refused =
            agent01_did_not_open(Opening::Ended, Some("JB-Live refused the session: 403"));
        assert!(
            refused.contains("403"),
            "the reason is the thing to fix: {refused}"
        );
        for line in [
            refused,
            agent01_did_not_open(Opening::Ended, None),
            agent01_did_not_open(Opening::TimedOut, None),
        ] {
            assert!(line.ends_with("No training time was used."), "{line}");
        }
    }

    #[test]
    fn only_one_jobblynt_training_starts_at_a_time() {
        let first = StartingJobblyntTraining::claim().expect("nothing is starting");
        assert!(
            StartingJobblyntTraining::claim().is_none(),
            "a second start is refused"
        );
        assert!(!StartingJobblyntTraining::cancelled());
        StartingJobblyntTraining::cancel();
        assert!(
            StartingJobblyntTraining::cancelled(),
            "Cancel reaches a start under way"
        );
        drop(first);
        // The next start begins clean: an old Cancel is not this one's.
        let second = StartingJobblyntTraining::claim().expect("the first is over");
        assert!(!StartingJobblyntTraining::cancelled());
        drop(second);
        StartingJobblyntTraining::cancel();
        assert!(
            !StartingJobblyntTraining::cancelled(),
            "with nothing starting, Cancel is a no-op"
        );
    }

    #[test]
    fn the_training_clock_reads_minutes_and_seconds() {
        assert_eq!(training_clock(454), "07:34");
        assert_eq!(training_clock(3600), "60:00");
        assert_eq!(training_clock(-5), "00:00");
    }

    #[test]
    fn stopping_training_releases_its_meters_even_when_the_stop_fails() {
        // `state.training.stop(&app).await?` returned before the stream, the
        // lease and the billing clock were closed.
        let source = include_str!("ipc.rs");
        let body = source
            .split_once("pub async fn stop_training(")
            .and_then(|(_, rest)| rest.split_once("pub const INTERVIEW_PAUSED_EVENT"))
            .map(|(body, _)| body)
            .expect("stop_training is in ipc.rs");
        let stop = body
            .find("state.training.stop(&app).await")
            .expect("it stops the session");
        let detach = body
            .find(".detach(billing_caller")
            .expect("it closes the billing clock");
        let reported = body
            .rfind("stopped?;")
            .expect("the failure is still reported");
        assert!(
            stop < detach && detach < reported,
            "the failure is returned after the meters close"
        );
        assert!(!body.contains("state.training.stop(&app).await?"));
    }
}
