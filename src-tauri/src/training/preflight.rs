//! Whether a training session can actually work, asked before it starts.
//!
//! Specification §7 step 1. Six questions — is there a microphone, is anything
//! reaching it, can speech be transcribed, in which language, may the voice
//! profile learn, and is there somewhere to write — answered from telemetry
//! that already exists. Nothing here starts a stream, opens a socket or polls:
//! it reads the current state of the machine and reports it.
//!
//! Two of those questions can stop a session, and the rest cannot. A session
//! with no microphone captures silence, and a session with nowhere to write
//! loses its own transcript; both are better refused by name than started and
//! discovered ten minutes later. A missing language hint or a switched-off
//! voice profile are worth saying and are nobody's emergency.
//!
//! ## No sentences here
//!
//! [`PreflightCheck`] carries a *value* and a *reason code*, never prose. What
//! "Microphone — no device" says to a candidate is product copy, it belongs in
//! the renderer's one table beside the mode copy phase 1 moved there, and
//! saying it in two languages is how the two come to disagree. The only English
//! in this module is the sentence attached to the refusal when Start is pressed
//! anyway, which is an error rather than a panel.

use std::path::Path;

use serde::Serialize;

use crate::config::ModelRole;
use crate::macros::string_enum;
use crate::state::AppState;

string_enum! {
    /// The things checked before a session starts.
    PreflightCheckId {
        /// A microphone the engine could actually open.
        Microphone => "microphone",
        /// Something arriving on it.
        InputLevel => "input_level",
        /// Speech can be turned into text.
        Transcription => "transcription",
        /// Which language the transcript is expected in.
        Language => "language",
        /// Whether what is captured may teach the voice profile.
        VoiceLearning => "voice_learning",
        /// Somewhere to keep the session.
        Storage => "storage",
    }
}

impl PreflightCheckId {
    /// How this check is named in a refusal.
    ///
    /// Error copy, not panel copy: it appears inside the `AppError` that Start
    /// returns, which is a sentence wherever it is thrown in this application.
    /// The panel renders [`PreflightCheck`] and never this.
    const fn label(self) -> &'static str {
        match self {
            Self::Microphone => "microphone",
            Self::InputLevel => "input level",
            Self::Transcription => "transcription",
            Self::Language => "language",
            Self::VoiceLearning => "voice learning",
            Self::Storage => "storage",
        }
    }
}

string_enum! {
    /// How a check came out.
    PreflightState {
        /// Nothing to say.
        Ready => "ready",
        /// Worth knowing, and never a reason to refuse.
        Warning => "warning",
        /// This will not work.
        Blocked => "blocked",
        /// It could not be established either way.
        ///
        /// Distinct from [`Self::Blocked`] on purpose, and never blocks: an
        /// audio engine that is not running yet cannot report a level, and
        /// refusing to start a session because of that would make the session
        /// impossible to start at all.
        Unknown => "unknown",
    }
}

string_enum! {
    /// Why a check is not ready. A reason code; the wording is the renderer's.
    PreflightProblem {
        /// Nothing is attached, or the configured device is gone.
        NoDevice => "no_device",
        /// A device is attached and nothing is coming out of it.
        Silent => "silent",
        /// The subsystem exists and is not running.
        NotRunning => "not_running",
        /// Nobody has chosen, and something downstream will guess.
        NotConfigured => "not_configured",
        /// The directory cannot be written to.
        Unwritable => "unwritable",
        /// Switched off deliberately.
        Disabled => "disabled",
        /// There is no credential for the provider this needs.
        NoCredential => "no_credential",
    }
}

/// One thing that was checked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreflightCheck {
    pub id: PreflightCheckId,
    pub state: PreflightState,
    /// A value to show, not a sentence: the device name, `en`, `-42 dBFS`.
    pub detail: Option<String>,
    /// Why, when it is not ready.
    pub problem: Option<PreflightProblem>,
    /// Whether a [`PreflightState::Blocked`] result here stops a session.
    pub blocking: bool,
}

impl PreflightCheck {
    fn new(id: PreflightCheckId, state: PreflightState, blocking: bool) -> Self {
        Self {
            id,
            state,
            detail: None,
            problem: None,
            blocking,
        }
    }

    fn ready(id: PreflightCheckId, blocking: bool) -> Self {
        Self::new(id, PreflightState::Ready, blocking)
    }

    fn blocked(id: PreflightCheckId, problem: PreflightProblem) -> Self {
        Self {
            problem: Some(problem),
            ..Self::new(id, PreflightState::Blocked, true)
        }
    }

    fn warning(id: PreflightCheckId, problem: PreflightProblem) -> Self {
        Self {
            problem: Some(problem),
            ..Self::new(id, PreflightState::Warning, false)
        }
    }

    fn unknown(id: PreflightCheckId, blocking: bool) -> Self {
        Self::new(id, PreflightState::Unknown, blocking)
    }

    fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Whether this result would stop a session starting.
    pub fn stops_a_session(&self) -> bool {
        self.blocking && self.state == PreflightState::Blocked
    }
}

/// Everything checked, and whether a session can start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrainingPreflight {
    pub ready: bool,
    pub checks: Vec<PreflightCheck>,
}

impl TrainingPreflight {
    fn of(checks: Vec<PreflightCheck>) -> Self {
        Self {
            ready: !checks.iter().any(PreflightCheck::stops_a_session),
            checks,
        }
    }

    /// The checks that would stop a session, ignoring the ones this session
    /// does not need.
    ///
    /// `exempt` exists for exactly one case and is not a general escape hatch:
    /// a transcript session is an interview playing through the machine, and
    /// the candidate's own microphone is not part of it. Every other mode is
    /// somebody speaking into it, and an answer is only theirs if it came from
    /// there.
    pub fn blockers(&self, exempt: &[PreflightCheckId]) -> Vec<&PreflightCheck> {
        self.checks
            .iter()
            .filter(|check| check.stops_a_session() && !exempt.contains(&check.id))
            .collect()
    }

    /// Why a session cannot start, or `None` when it can.
    ///
    /// The one sentence this module writes, and it is an error rather than a
    /// panel: somebody who pressed Start is owed the reason in the reply,
    /// not only in a readout they may not be looking at.
    pub fn refusal(&self, exempt: &[PreflightCheckId]) -> Option<crate::error::AppError> {
        let blockers = self.blockers(exempt);
        if blockers.is_empty() {
            return None;
        }
        let named: Vec<String> = blockers
            .iter()
            .map(|check| {
                check.problem.map_or_else(
                    || check.id.label().to_owned(),
                    |problem| {
                        format!(
                            "{} ({})",
                            check.id.label(),
                            problem.as_str().replace('_', " ")
                        )
                    },
                )
            })
            .collect();
        Some(crate::error::AppError::validation(format!(
            "training cannot start until this is sorted out: {}",
            named.join(", ")
        )))
    }
}

/// The level below which a microphone is producing nothing worth transcribing.
///
/// Well under the VAD's own speech threshold: this is not "are they talking
/// now", it is "is this device connected to anything at all". A muted input
/// sits at the noise floor and never comes near it.
const SILENT_DBFS: f32 = -55.0;

/// Read the current state of everything a session depends on.
///
/// Never fails. Every question that cannot be answered comes back as
/// [`PreflightState::Unknown`], because a preflight that itself errors tells
/// somebody less than one that says which of six things it could not see.
pub async fn preflight(state: &AppState) -> TrainingPreflight {
    let config = state.config().await;

    TrainingPreflight::of(vec![
        microphone(&config.audio).await,
        input_level(state, &config).await,
        transcription(state, &config),
        language(&config.transcription),
        voice_learning(state, &config.voice),
        storage(&state.paths.training_dir),
    ])
}

/// Is there a microphone, and is the application allowed to open it.
async fn microphone(config: &crate::config::AudioConfig) -> PreflightCheck {
    let id = PreflightCheckId::Microphone;
    if !config.capture_microphone {
        // Switched off rather than missing, and the difference matters: one is
        // a setting and the other is hardware.
        return PreflightCheck::blocked(id, PreflightProblem::Disabled);
    }

    // Enumeration talks to the audio service and blocks, so it goes to the
    // blocking pool the way `list_audio_devices` does.
    let catalogue = tokio::task::spawn_blocking(crate::audio::devices::catalogue).await;
    let Ok(Ok(catalogue)) = catalogue else {
        // The devices could not be listed. That is not the same as there being
        // none, so it does not refuse a session.
        return PreflightCheck::unknown(id, true);
    };

    match config.microphone_device.as_deref() {
        Some(wanted) => {
            if catalogue
                .inputs
                .iter()
                .any(|device| device.name.eq_ignore_ascii_case(wanted))
            {
                PreflightCheck::ready(id, true).with_detail(wanted)
            } else {
                // A device that was chosen and is now gone. Named, because
                // "no device" when one is plugged in reads as a bug.
                PreflightCheck::blocked(id, PreflightProblem::NoDevice).with_detail(wanted)
            }
        }
        None => match catalogue
            .inputs
            .iter()
            .find(|device| device.is_default)
            .or_else(|| catalogue.inputs.first())
        {
            Some(device) => PreflightCheck::ready(id, true).with_detail(device.name.clone()),
            None => PreflightCheck::blocked(id, PreflightProblem::NoDevice),
        },
    }
}

/// Is anything arriving on it.
///
/// Only answerable while the engine is running, which before a session it
/// usually is not — so this is the one check that is [`PreflightState::Unknown`]
/// most of the time, and it never blocks. A level that is present and at the
/// noise floor is worth a warning: the commonest way a training session
/// produces nothing is a muted microphone.
async fn input_level(state: &AppState, config: &crate::config::AppConfig) -> PreflightCheck {
    let id = PreflightCheckId::InputLevel;
    let telemetry = state.audio.telemetry(&config.audio).await;
    if !telemetry.running {
        return PreflightCheck::unknown(id, false);
    }

    let Some(source) = telemetry
        .sources
        .iter()
        .find(|source| source.source == crate::audio::AudioSource::Microphone)
    else {
        return PreflightCheck::warning(id, PreflightProblem::NotRunning);
    };
    if source.frames == 0 {
        // Running, and nothing has arrived yet. The stored level is whatever it
        // was initialised to, and reporting that as a reading would be a made-up
        // number.
        return PreflightCheck::unknown(id, false);
    }

    let detail = format!("{:.0} dBFS", source.level_dbfs);
    if source.level_dbfs <= SILENT_DBFS {
        PreflightCheck::warning(id, PreflightProblem::Silent).with_detail(detail)
    } else {
        PreflightCheck::ready(id, false).with_detail(detail)
    }
}

/// Can speech become text.
///
/// Before a session this is a question about credentials rather than about
/// sockets: transcription is started *by* Start, so "not running" is the normal
/// state and not a problem. What cannot be recovered from is a role with no
/// provider behind it, and that is worth refusing before the audio engine is
/// brought up for nothing.
fn transcription(state: &AppState, config: &crate::config::AppConfig) -> PreflightCheck {
    let id = PreflightCheckId::Transcription;
    let Ok(role) = config.models.resolve(ModelRole::RealtimeStt) else {
        return PreflightCheck::blocked(id, PreflightProblem::NotConfigured);
    };

    let configured = state.secrets.is_configured(role.provider)
        || role
            .fallback()
            .is_some_and(|(provider, _)| state.secrets.is_configured(provider));
    if !configured {
        return PreflightCheck::blocked(id, PreflightProblem::NoCredential)
            .with_detail(role.provider.as_str());
    }

    PreflightCheck::ready(id, true).with_detail(role.provider.as_str())
}

/// Which language the transcript is expected in.
///
/// `None` is a warning rather than a failure: the provider detects, which is
/// what a multilingual interview wants and what somebody who never opened the
/// settings gets.
fn language(config: &crate::config::TranscriptionConfig) -> PreflightCheck {
    let id = PreflightCheckId::Language;
    match config.language.as_deref().map(str::trim) {
        Some(tag) if !tag.is_empty() => PreflightCheck::ready(id, false).with_detail(tag),
        _ => PreflightCheck::warning(id, PreflightProblem::NotConfigured),
    }
}

/// May what is captured teach the voice profile.
///
/// Never blocking here. Somebody training to fill their vault with answers has
/// no need of a voice profile, and refusing their session because it is off
/// would be the style layer overruling the evidence layer. A *calibration* is
/// another matter — it has nothing else to produce — and that refusal lives at
/// the calibration command, where it can say so.
fn voice_learning(state: &AppState, config: &crate::config::VoiceConfig) -> PreflightCheck {
    let id = PreflightCheckId::VoiceLearning;
    let profile = state.voice.profile();
    if !config.enabled || !profile.enabled {
        return PreflightCheck::warning(id, PreflightProblem::Disabled);
    }
    PreflightCheck::ready(id, false).with_detail(profile.examples.len().to_string())
}

/// Is there somewhere to keep the session.
///
/// A real write rather than a permissions calculation: a full disk, a synced
/// folder that has gone read-only and a directory somebody deleted all present
/// differently and all end the same way, and the only reliable question is
/// whether a file can be created right now.
fn storage(training_dir: &Path) -> PreflightCheck {
    let id = PreflightCheckId::Storage;
    let detail = training_dir.display().to_string();
    if std::fs::create_dir_all(training_dir).is_err() {
        return PreflightCheck::blocked(id, PreflightProblem::Unwritable).with_detail(detail);
    }

    let probe = training_dir.join(".preflight");
    match std::fs::write(&probe, b"") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            PreflightCheck::ready(id, true).with_detail(detail)
        }
        Err(_) => PreflightCheck::blocked(id, PreflightProblem::Unwritable).with_detail(detail),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checks(state: PreflightState, blocking: bool) -> TrainingPreflight {
        TrainingPreflight::of(vec![
            PreflightCheck {
                id: PreflightCheckId::Microphone,
                state,
                detail: None,
                problem: Some(PreflightProblem::NoDevice),
                blocking,
            },
            PreflightCheck::ready(PreflightCheckId::Storage, true),
        ])
    }

    #[test]
    fn a_blocking_failure_stops_a_session_and_says_which_one() {
        let preflight = checks(PreflightState::Blocked, true);
        assert!(!preflight.ready);

        let refusal = preflight.refusal(&[]).expect("a refusal");
        assert_eq!(refusal.kind(), "validation");
        let message = refusal.to_string();
        assert!(message.contains("microphone"), "{message}");
        assert!(message.contains("no device"), "{message}");
        assert!(!message.contains("storage"), "{message}");
    }

    #[test]
    fn a_warning_never_stops_a_session() {
        // The distinction the whole type exists for. A missing language hint
        // and a silent microphone are both worth saying and neither is a
        // reason to refuse work somebody asked for.
        let preflight = checks(PreflightState::Warning, false);
        assert!(preflight.ready);
        assert!(preflight.refusal(&[]).is_none());

        // Even a warning on a check that *would* block if it failed.
        let preflight = checks(PreflightState::Warning, true);
        assert!(preflight.ready);
        assert!(preflight.refusal(&[]).is_none());
    }

    #[test]
    fn what_could_not_be_established_is_not_treated_as_a_failure() {
        // Unknown is not Blocked. The audio engine is usually stopped when this
        // runs, and refusing every session because a level cannot be read yet
        // would make training impossible to start from a cold application.
        let preflight = checks(PreflightState::Unknown, true);
        assert!(preflight.ready);
        assert!(preflight.refusal(&[]).is_none());
    }

    #[test]
    fn a_mode_that_does_not_need_the_microphone_is_not_refused_for_one() {
        // Transcript mode is an interview playing through the machine. The
        // candidate's own microphone is not part of it.
        let preflight = checks(PreflightState::Blocked, true);
        assert!(preflight.refusal(&[]).is_some());
        assert!(preflight.refusal(&[PreflightCheckId::Microphone]).is_none());
        assert!(preflight
            .blockers(&[PreflightCheckId::Microphone])
            .is_empty());
    }

    #[test]
    fn a_language_that_was_chosen_is_reported_and_one_that_was_not_is_a_warning() {
        let mut config = crate::config::TranscriptionConfig::default();
        assert_eq!(config.language, None);
        let check = language(&config);
        assert_eq!(check.state, PreflightState::Warning);
        assert_eq!(check.problem, Some(PreflightProblem::NotConfigured));
        assert!(!check.blocking);

        config.language = Some("en".to_owned());
        let check = language(&config);
        assert_eq!(check.state, PreflightState::Ready);
        assert_eq!(
            check.detail.as_deref(),
            Some("en"),
            "a value, not a sentence"
        );
        assert_eq!(check.problem, None);
    }

    #[test]
    fn a_writable_directory_passes_and_a_file_in_its_place_does_not() {
        let temporary = tempfile::tempdir().expect("temp dir");
        let directory = temporary.path().join("training");

        let check = storage(&directory);
        assert_eq!(check.state, PreflightState::Ready);
        assert!(check.blocking);
        assert!(
            !directory.join(".preflight").exists(),
            "the probe cleans up after itself"
        );

        // A file where the directory should be: `create_dir_all` fails, and so
        // does everything a session would try to write.
        let blocked = temporary.path().join("occupied");
        std::fs::write(&blocked, b"not a directory").expect("written");
        let check = storage(&blocked);
        assert_eq!(check.state, PreflightState::Blocked);
        assert_eq!(check.problem, Some(PreflightProblem::Unwritable));
        assert!(check.stops_a_session());
    }

    #[test]
    fn every_check_and_reason_has_a_stable_wire_name() {
        for id in PreflightCheckId::ALL {
            assert_eq!(
                id.as_str()
                    .parse::<PreflightCheckId>()
                    .expect("round trips"),
                *id
            );
            assert!(!id.label().is_empty());
        }
        for state in PreflightState::ALL {
            assert_eq!(
                state
                    .as_str()
                    .parse::<PreflightState>()
                    .expect("round trips"),
                *state
            );
        }
        for problem in PreflightProblem::ALL {
            assert_eq!(
                problem
                    .as_str()
                    .parse::<PreflightProblem>()
                    .expect("round trips"),
                *problem
            );
        }
        assert_eq!(PreflightCheckId::InputLevel.as_str(), "input_level");
        assert_eq!(PreflightProblem::NoCredential.as_str(), "no_credential");
    }

    #[test]
    fn a_check_carries_a_value_and_a_reason_code_rather_than_prose() {
        // Phase 1 settled this for mode copy and it holds here: the core says
        // what is true, the renderer says what it means. A sentence that leaked
        // into `detail` would be a second place to change the wording.
        let check =
            PreflightCheck::blocked(PreflightCheckId::Microphone, PreflightProblem::NoDevice)
                .with_detail("Yeti Nano");
        let json = serde_json::to_string(&check).expect("serialises");

        assert!(json.contains("\"id\":\"microphone\""));
        assert!(json.contains("\"state\":\"blocked\""));
        assert!(json.contains("\"problem\":\"no_device\""));
        assert!(json.contains("\"detail\":\"Yeti Nano\""));
        assert!(json.contains("\"blocking\":true"));
    }
}
