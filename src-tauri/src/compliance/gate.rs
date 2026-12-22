//! The one place a capability decision is made.
//!
//! # Why it is one place
//!
//! Five callers each writing "is vision on, and is screen capture allowed, and
//! does this session permit it" is four chances to write it slightly
//! differently, and the one that is wrong is the one nobody looks at. So every
//! consumer calls [`ComplianceGate::require`] and none of them reproduces the
//! expression.
//!
//! # The decision is a pure function
//!
//! [`ComplianceGate::decide`] takes a [`GateInputs`] and returns a
//! [`GateDecision`]. It reads nothing, locks nothing and awaits nothing, which
//! is what lets the whole permission matrix — every mode against every
//! capability — be proved offline in a table rather than against a running
//! application. [`ComplianceGate::evaluate`] is the thin half that gathers the
//! inputs.
//!
//! # Order matters, because the reason does
//!
//! The checks run in a fixed order and the first refusal wins. That order is
//! chosen so the reason a person is shown is the one they can act on: being
//! told "your plan does not include this" when the real problem is a privacy
//! setting sends them to the wrong screen.
//!
//! # What no amount of configuration can reach
//!
//! Recording is never granted by a mode, an entitlement or the compliance
//! override. It comes from an explicit per-source declaration on the session
//! authorisation or it does not happen. Turning Compliance Mode off relaxes
//! interview-policy enforcement; it does not consent to keeping a copy of
//! somebody's voice.

use tauri::{AppHandle, Manager as _};

use crate::config::AppConfig;
use crate::error::{AppError, Result};
use crate::state::AppState;

use super::audit::{ComplianceEvent, ComplianceEventKind};
use super::authority::ComplianceAuthority;
use super::contract::COMPLIANCE_POLICY_VERSION;
use super::model::{
    AuthorizationSource, Capability, GateDecision, GateReason, HardGuardrail,
    InterviewAuthorization, InterviewMode, SessionPermissions,
};

/// Everything the decision depends on, resolved.
///
/// A struct rather than eight parameters, because the order of eight booleans
/// is a bug waiting for a refactor.
#[derive(Debug, Clone)]
pub struct GateInputs {
    pub capability: Capability,
    /// Whether anybody is signed in. No account, no permissions to read.
    pub signed_in: bool,
    /// The feature flag for this capability.
    pub feature_enabled: bool,
    /// Whether the plan covers paid work.
    pub entitled: bool,
    /// The local privacy setting that applies to this capability. Authoritative
    /// in both directions: it can only ever subtract.
    pub privacy_allows: bool,
    /// Product-level enforcement. `false` only under a valid acceptance.
    pub compliance_mode_enabled: bool,
    /// The acceptance that switched enforcement off, when it is off.
    pub override_acceptance_id: Option<String>,
    /// The running session, if there is one.
    pub session: Option<SessionSnapshot>,
    /// Whether Training Mode is capturing the candidate's own answer.
    pub training_capturing: bool,
}

/// The compliance shape of the running session.
#[derive(Debug, Clone)]
pub struct SessionSnapshot {
    pub mode: InterviewMode,
    pub permissions: SessionPermissions,
    pub source: AuthorizationSource,
    pub authorization_id: String,
}

impl From<&InterviewAuthorization> for SessionSnapshot {
    fn from(authorization: &InterviewAuthorization) -> Self {
        Self {
            mode: authorization.mode,
            permissions: authorization.permissions,
            source: authorization.authorization_source,
            authorization_id: authorization.authorization_id.clone(),
        }
    }
}

/// The decision engine.
#[derive(Debug, Clone, Copy)]
pub struct ComplianceGate;

impl ComplianceGate {
    /// The rule. Pure, exhaustive, and the only thing worth testing hard.
    #[allow(clippy::too_many_lines)]
    pub fn decide(inputs: &GateInputs) -> GateDecision {
        let capability = inputs.capability;
        let authorization_id = inputs
            .session
            .as_ref()
            .map(|session| session.authorization_id.clone());

        let deny = |reason: GateReason| GateDecision {
            capability,
            allowed: false,
            reason,
            policy_version: COMPLIANCE_POLICY_VERSION.to_owned(),
            authorization_id: authorization_id.clone(),
            override_acceptance_id: None,
        };
        let allow = |reason: GateReason, override_id: Option<String>| GateDecision {
            capability,
            allowed: true,
            reason,
            policy_version: COMPLIANCE_POLICY_VERSION.to_owned(),
            authorization_id: authorization_id.clone(),
            override_acceptance_id: override_id,
        };

        // 1. No account, no permissions. Everything below reads state that
        //    belongs to somebody.
        if !inputs.signed_in {
            return deny(GateReason::NotSignedIn);
        }

        // 2-4. The three authorities that existed before compliance did. They
        //      come first because each of them is something the person can see
        //      and change, and being told about a session authorisation when
        //      the real problem is a switch in settings is a wasted trip.
        if !inputs.feature_enabled {
            return deny(GateReason::FeatureDisabled);
        }
        if !inputs.entitled {
            return deny(GateReason::EntitlementMissing);
        }
        if !inputs.privacy_allows {
            // Above the override on purpose. `COMPLIANCE_GATE.md` §12.5: if
            // allow_screen_capture is false, switching compliance enforcement
            // off must not force it true.
            return deny(GateReason::PrivacySettingDenies);
        }

        // 5. Training Mode is capturing the candidate's own answer, and an
        //    overlay writing a better one over the top of it would be answering
        //    a question nobody asked this application.
        if inputs.training_capturing && capability.is_generated_assistance() {
            return deny(GateReason::TrainingModeActive);
        }

        // 6. Recording, before anything that could grant it wholesale.
        //
        //    A hard guardrail rather than an ordinary rule: no mode derives it,
        //    no entitlement implies it, and the compliance override explicitly
        //    does not authorise it. It comes from a per-source declaration on
        //    this session or it does not happen.
        if capability.is_recording() {
            return match &inputs.session {
                Some(session) if session.permissions.allows(capability) => {
                    allow(GateReason::AllowedBySessionAuthorization, None)
                }
                Some(_) => deny(GateReason::NotInSessionAuthorization),
                None => deny(GateReason::HardGuardrail(
                    HardGuardrail::NoAutomaticRecordingFromOverride,
                )),
            };
        }

        // 7. Enforcement off, under an acceptance that still authorises.
        //
        //    Everything above still applied: this relaxes the session-level
        //    interview-policy checks and nothing else.
        if !inputs.compliance_mode_enabled {
            if let Some(acceptance) = inputs.override_acceptance_id.clone() {
                return allow(GateReason::AllowedByComplianceOverride, Some(acceptance));
            }
            // Enforcement is off in the cache with no acceptance behind it.
            // That is not authority, it is a corrupted state, and it fails
            // closed.
        }

        // 8. From here a session authorisation is required. Its absence is the
        //    answer for every restricted capability — least capability, stated
        //    as code.
        let Some(session) = &inputs.session else {
            return deny(GateReason::NoSessionAuthorization);
        };

        // 9. Restricted Live refuses generated assistance outright, whatever
        //    the permission bits happen to say. A session that reached this
        //    mode is one where AI permission was never established, and a bit
        //    set on it would be somebody answering their own question.
        if session.mode == InterviewMode::RestrictedLive && capability.is_generated_assistance() {
            return deny(GateReason::RestrictedLive);
        }

        // 10. The bit itself.
        if session.permissions.allows(capability) {
            // Practice and Training derive their permissions from the mode at
            // the moment the session is authorised, so say so: "allowed in
            // Practice mode" is a truer sentence than "your authorisation
            // covers it" when nobody filled in an authorisation.
            let reason = if session.source == AuthorizationSource::Practice {
                GateReason::AllowedByMode(session.mode)
            } else {
                GateReason::AllowedBySessionAuthorization
            };
            return allow(reason, None);
        }

        deny(GateReason::NotInSessionAuthorization)
    }

    /// Gather the inputs and decide. Writes nothing.
    ///
    /// The unaudited form, and the one the hot paths use. `observe` asks this
    /// on every understanding reading, and a session running under a mode that
    /// permits no generated answer would otherwise append an audit event every
    /// time somebody drew breath. What matters for the record is the moment an
    /// action was actually refused, which is [`Self::require`].
    pub async fn evaluate(app: &AppHandle, capability: Capability) -> GateDecision {
        Self::decide(&Self::inputs(app, capability).await)
    }

    /// Decide, record a refusal, and turn it into an error.
    ///
    /// What every consumer at a genuine action point calls. The error is a
    /// validation error carrying the gate's own sentence, so what a person
    /// reads is what the policy actually said rather than a generic failure
    /// from whatever ran next.
    pub async fn require(app: &AppHandle, capability: Capability) -> Result<GateDecision> {
        let inputs = Self::inputs(app, capability).await;
        let decision = Self::decide(&inputs);
        if decision.allowed {
            Ok(decision)
        } else {
            Self::record_denial(app, &decision, inputs.session.as_ref()).await;
            Err(AppError::validation(decision.message()))
        }
    }

    /// The same question, answered as a boolean for a hot path.
    ///
    /// Used where a denial is not an error to report but a branch not to take —
    /// the answer supervisor deciding whether this session generates answers at
    /// all, for instance. It goes through `decide` like everything else, so
    /// there is no second copy of the rule, and it writes no audit event for
    /// the reason above.
    pub async fn permits(app: &AppHandle, capability: Capability) -> bool {
        Self::evaluate(app, capability).await.allowed
    }

    /// Whether this session may produce generated assistance of any kind.
    ///
    /// The supervisor's question. Asked as a pair rather than as `LiveAnswer`
    /// alone because the two are separately authorisable: a session permitted
    /// to write code but not to speak still has work to do, and standing the
    /// whole run path down would silently remove it.
    pub async fn permits_any_assistance(app: &AppHandle) -> bool {
        Self::permits(app, Capability::LiveAnswer).await
            || Self::permits(app, Capability::CodingAnswer).await
    }

    async fn record_denial(
        app: &AppHandle,
        decision: &GateDecision,
        session: Option<&SessionSnapshot>,
    ) {
        let state = app.state::<AppState>();
        let Some(subject) = state.auth.subject().await else {
            // Nobody to record it against. A signed-out denial is the sign-in
            // gate doing its job, not a compliance event worth a file write.
            return;
        };
        let mut event = ComplianceEvent::new(ComplianceEventKind::CapabilityDenied, subject)
            .with_decision(decision.capability, false, decision.reason.clone());
        if let Some(session) = session {
            event = event.with_authorization(&session.authorization_id);
            event.mode = Some(session.mode);
        }
        event.trace();
        state.compliance.store().append_event(&event);
    }

    async fn inputs(app: &AppHandle, capability: Capability) -> GateInputs {
        let state = app.state::<AppState>();
        let config = state.config().await;
        let signed_in = state.auth.is_signed_in().await;

        // The subject can be absent even while signed in — a debug build with
        // the auth gate compiled out has no identity. Such a build has no
        // per-person compliance state either, so it reads the default, which is
        // enforcement on.
        let subject = state.auth.subject().await;
        let (compliance_mode_enabled, acceptance) = match subject.as_deref() {
            Some(subject) => {
                let cached = config.compliance_for(Some(subject)).mode_enabled;
                let (enabled, acceptance) = ComplianceAuthority::enforcement_enabled(
                    state.compliance.store(),
                    cached,
                    subject,
                );
                (enabled, acceptance.map(|record| record.acceptance_id))
            }
            None => (true, None),
        };

        GateInputs {
            capability,
            signed_in,
            feature_enabled: feature_allows(&config, capability),
            entitled: state.billing.permits_work().await,
            privacy_allows: privacy_allows(&config, capability),
            compliance_mode_enabled,
            override_acceptance_id: acceptance,
            session: state
                .compliance_session()
                .await
                .as_ref()
                .map(SessionSnapshot::from),
            training_capturing: state.training.is_capturing(),
        }
    }
}

/// Which feature flag governs a capability.
///
/// A capability with no flag of its own returns `true` rather than inventing
/// one: the compliance layer adds a permission, it does not add switches.
pub fn feature_allows(config: &AppConfig, capability: Capability) -> bool {
    match capability {
        Capability::ScreenAnalysis => config.features.vision,
        Capability::SessionMemory => config.features.session_memory,
        Capability::RecordSystemAudio | Capability::RecordMicrophone => config.features.recording,
        // Screen recording needs both: it is a recording, and it is vision.
        Capability::RecordScreen => config.features.recording && config.features.vision,
        Capability::Transcription
        | Capability::Rag
        | Capability::LiveAnswer
        | Capability::CodingAnswer
        | Capability::ExternalProviderProcessing
        // The mirror has its own switch -- `bridge.enabled`, off by default --
        // enforced where the listener is started rather than here. A feature
        // flag as well would be a second off switch for one thing, and the
        // failure mode of two is that somebody finds the wrong one.
        | Capability::MirrorSession
        // Video has no feature flag: it exists only while somebody shares,
        // and the session bit plus the per-source check in `live::media`
        // govern it.
        | Capability::LiveVideo => true,
    }
}

/// Which local privacy setting governs a capability.
///
/// These are machine-level permissions and they are authoritative. Compliance
/// can only ever subtract from them, which is why this is a separate input to
/// the decision rather than something the session authorisation could satisfy.
pub fn privacy_allows(config: &AppConfig, capability: Capability) -> bool {
    match capability {
        Capability::ScreenAnalysis | Capability::RecordScreen => {
            config.privacy.allow_screen_capture
        }
        Capability::Rag => config.privacy.allow_vault_access,
        Capability::Transcription
        | Capability::SessionMemory
        | Capability::LiveAnswer
        | Capability::CodingAnswer
        | Capability::ExternalProviderProcessing
        | Capability::RecordSystemAudio
        | Capability::RecordMicrophone
        // The mirror shows what the two overlays are already displaying on
        // this machine. It reads no new source, so no machine-level privacy
        // setting governs it; what governs it is the session authorisation.
        | Capability::MirrorSession
        // Window and screen sharing are checked against
        // `allow_screen_capture` per source in `live::media`; the camera and
        // the whiteboard are not screen captures.
        | Capability::LiveVideo => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(mode: InterviewMode, permissions: SessionPermissions) -> SessionSnapshot {
        SessionSnapshot {
            mode,
            permissions,
            source: match mode {
                InterviewMode::Practice | InterviewMode::Training => AuthorizationSource::Practice,
                _ => AuthorizationSource::UserDeclaration,
            },
            authorization_id: "auth-1".to_owned(),
        }
    }

    /// Everything permitted, nothing running. The starting point each test
    /// spoils in exactly one way, so what the test is about is the diff.
    fn inputs(capability: Capability) -> GateInputs {
        GateInputs {
            capability,
            signed_in: true,
            feature_enabled: true,
            entitled: true,
            privacy_allows: true,
            compliance_mode_enabled: true,
            override_acceptance_id: None,
            session: None,
            training_capturing: false,
        }
    }

    fn allowed(inputs: &GateInputs) -> bool {
        ComplianceGate::decide(inputs).allowed
    }

    #[test]
    fn a_session_that_was_never_authorised_permits_nothing_restricted() {
        // Least capability. "No record" is an answer, not a gap.
        for capability in Capability::ALL {
            let inputs = inputs(*capability);
            assert!(
                !allowed(&inputs),
                "{capability} must be denied without a session authorisation"
            );
        }
    }

    #[test]
    fn restricted_live_never_generates_an_answer() {
        // Even with the bit set, which is the case that matters: a permission
        // on a session where AI authorisation was never established is
        // somebody answering their own question.
        let mut permissions = SessionPermissions::assistance_only();
        permissions.live_answers_authorized = true;
        permissions.coding_assistance_authorized = true;

        for capability in [Capability::LiveAnswer, Capability::CodingAnswer] {
            let mut inputs = inputs(capability);
            inputs.session = Some(session(InterviewMode::RestrictedLive, permissions));
            let decision = ComplianceGate::decide(&inputs);
            assert!(!decision.allowed, "{capability} must be refused");
            assert_eq!(decision.reason, GateReason::RestrictedLive);
        }
    }

    #[test]
    fn restricted_live_can_still_transcribe_when_that_was_authorised() {
        // The mode is not a blanket off switch. Local, non-generative work that
        // was explicitly permitted stays available.
        let mut permissions = SessionPermissions::none();
        permissions.transcription_authorized = true;

        let mut inputs = inputs(Capability::Transcription);
        inputs.session = Some(session(InterviewMode::RestrictedLive, permissions));
        assert!(allowed(&inputs));
    }

    #[test]
    fn verified_ai_live_needs_the_bit_for_each_capability_separately() {
        for capability in Capability::ALL.iter().filter(|c| !c.is_recording()) {
            let mut permissions = SessionPermissions::none();
            permissions.set(*capability, true);

            let mut granted = inputs(*capability);
            granted.session = Some(session(InterviewMode::VerifiedAiLive, permissions));
            assert!(allowed(&granted), "{capability} was authorised and refused");

            let mut withheld = inputs(*capability);
            withheld.session = Some(session(
                InterviewMode::VerifiedAiLive,
                SessionPermissions::none(),
            ));
            assert!(
                !allowed(&withheld),
                "{capability} was not authorised and allowed anyway"
            );
        }
    }

    #[test]
    fn practice_says_it_was_the_mode_that_allowed_it() {
        // A truer sentence than "your authorisation covers it" when nobody
        // filled in an authorisation.
        let mut inputs = inputs(Capability::LiveAnswer);
        inputs.session = Some(session(
            InterviewMode::Practice,
            SessionPermissions::assistance_only(),
        ));
        let decision = ComplianceGate::decide(&inputs);
        assert!(decision.allowed);
        assert_eq!(
            decision.reason,
            GateReason::AllowedByMode(InterviewMode::Practice)
        );
    }

    #[test]
    fn training_stands_down_the_answer_path_but_not_the_listening_one() {
        let mut inputs = inputs(Capability::LiveAnswer);
        inputs.training_capturing = true;
        inputs.session = Some(session(
            InterviewMode::Practice,
            SessionPermissions::assistance_only(),
        ));
        let decision = ComplianceGate::decide(&inputs);
        assert!(!decision.allowed);
        assert_eq!(decision.reason, GateReason::TrainingModeActive);

        let mut listening = inputs.clone();
        listening.capability = Capability::Transcription;
        assert!(allowed(&listening), "training still transcribes");
    }

    // --- recording ---------------------------------------------------------

    #[test]
    fn no_mode_grants_recording() {
        for mode in InterviewMode::ALL {
            for capability in Capability::ALL.iter().filter(|c| c.is_recording()) {
                let mut inputs = inputs(*capability);
                // The most permissive permission set any mode derives.
                inputs.session = Some(session(*mode, SessionPermissions::assistance_only()));
                assert!(
                    !allowed(&inputs),
                    "{mode} must not grant {capability} by itself"
                );
            }
        }
    }

    #[test]
    fn the_override_does_not_start_recording() {
        // COMPLIANCE_GATE.md 12.4. Enforcement being off is not consent to keep
        // a copy of somebody else's voice.
        for capability in Capability::ALL.iter().filter(|c| c.is_recording()) {
            let mut inputs = inputs(*capability);
            inputs.compliance_mode_enabled = false;
            inputs.override_acceptance_id = Some("acc-1".to_owned());
            let decision = ComplianceGate::decide(&inputs);
            assert!(!decision.allowed, "{capability} must stay off");
            assert_eq!(
                decision.reason,
                GateReason::HardGuardrail(HardGuardrail::NoAutomaticRecordingFromOverride)
            );
        }
    }

    #[test]
    fn each_recording_source_is_authorised_on_its_own() {
        // One person's own microphone and another person's voice are different
        // permissions, and a single "recording is on" flag cannot say which was
        // agreed to.
        for capability in Capability::ALL.iter().filter(|c| c.is_recording()) {
            let mut permissions = SessionPermissions::none();
            permissions.set(*capability, true);

            let mut inputs = inputs(*capability);
            inputs.session = Some(session(InterviewMode::VerifiedAiLive, permissions));
            assert!(allowed(&inputs), "{capability} was authorised");

            for other in Capability::ALL.iter().filter(|c| c.is_recording()) {
                if other == capability {
                    continue;
                }
                let mut leaked = inputs.clone();
                leaked.capability = *other;
                assert!(
                    !allowed(&leaked),
                    "authorising {capability} must not authorise {other}"
                );
            }
        }
    }

    // --- the authorities that came first -----------------------------------

    #[test]
    fn a_privacy_setting_outranks_everything_including_the_override() {
        // 12.5: if allow_screen_capture is false, turning enforcement off must
        // not force it true.
        let mut permissions = SessionPermissions::none();
        permissions.screen_analysis_authorized = true;

        let mut inputs = inputs(Capability::ScreenAnalysis);
        inputs.privacy_allows = false;
        inputs.compliance_mode_enabled = false;
        inputs.override_acceptance_id = Some("acc-1".to_owned());
        inputs.session = Some(session(InterviewMode::VerifiedAiLive, permissions));

        let decision = ComplianceGate::decide(&inputs);
        assert!(!decision.allowed);
        assert_eq!(decision.reason, GateReason::PrivacySettingDenies);
    }

    #[test]
    fn the_reason_points_at_the_screen_that_can_fix_it() {
        // A person told "your plan does not include this" when the real problem
        // is a switch in settings goes to the wrong place.
        let mut off = inputs(Capability::ScreenAnalysis);
        off.feature_enabled = false;
        off.entitled = false;
        off.privacy_allows = false;
        assert_eq!(
            ComplianceGate::decide(&off).reason,
            GateReason::FeatureDisabled
        );

        off.feature_enabled = true;
        assert_eq!(
            ComplianceGate::decide(&off).reason,
            GateReason::EntitlementMissing
        );

        off.entitled = true;
        assert_eq!(
            ComplianceGate::decide(&off).reason,
            GateReason::PrivacySettingDenies
        );
    }

    #[test]
    fn signing_out_denies_everything_before_anything_else_is_consulted() {
        for capability in Capability::ALL {
            let mut inputs = inputs(*capability);
            inputs.signed_in = false;
            inputs.session = Some(session(
                InterviewMode::Practice,
                SessionPermissions::assistance_only(),
            ));
            let decision = ComplianceGate::decide(&inputs);
            assert!(!decision.allowed);
            assert_eq!(decision.reason, GateReason::NotSignedIn);
        }
    }

    // --- the override ------------------------------------------------------

    #[test]
    fn a_valid_override_relaxes_the_session_check_and_nothing_else() {
        let mut inputs = inputs(Capability::LiveAnswer);
        inputs.compliance_mode_enabled = false;
        inputs.override_acceptance_id = Some("acc-1".to_owned());
        // No session at all, which without the override is a flat refusal.
        let decision = ComplianceGate::decide(&inputs);
        assert!(decision.allowed);
        assert_eq!(decision.reason, GateReason::AllowedByComplianceOverride);
        assert_eq!(decision.override_acceptance_id.as_deref(), Some("acc-1"));

        // The feature switch still applies.
        let mut feature_off = inputs.clone();
        feature_off.feature_enabled = false;
        assert!(!allowed(&feature_off));
    }

    #[test]
    fn enforcement_off_with_no_acceptance_behind_it_fails_closed() {
        // A corrupted cache is not authority.
        let mut inputs = inputs(Capability::LiveAnswer);
        inputs.compliance_mode_enabled = false;
        inputs.override_acceptance_id = None;
        let decision = ComplianceGate::decide(&inputs);
        assert!(!decision.allowed);
        assert_eq!(decision.reason, GateReason::NoSessionAuthorization);
    }

    // --- the whole matrix ---------------------------------------------------

    #[test]
    fn every_mode_against_every_capability_is_decided_and_none_of_them_panic() {
        // The exhaustive sweep. Its job is not to assert a particular answer
        // but to prove there is one for each of the 40 combinations, that the
        // two invariants hold across all of them, and that a new capability or
        // mode cannot be added without appearing here.
        let mut checked = 0;
        for mode in InterviewMode::ALL {
            for capability in Capability::ALL {
                for permissions in [
                    SessionPermissions::none(),
                    SessionPermissions::assistance_only(),
                    SessionPermissions::training(),
                ] {
                    let mut inputs = inputs(*capability);
                    inputs.session = Some(session(*mode, permissions));
                    let decision = ComplianceGate::decide(&inputs);

                    assert_eq!(decision.capability, *capability);
                    assert_eq!(decision.allowed, decision.reason.is_allow());
                    assert!(!decision.message().is_empty());

                    if capability.is_recording() {
                        assert!(
                            !decision.allowed,
                            "no mode-derived permission set may grant {capability}"
                        );
                    }
                    if *mode == InterviewMode::RestrictedLive
                        && capability.is_generated_assistance()
                    {
                        assert!(!decision.allowed, "{capability} in Restricted Live");
                    }
                    checked += 1;
                }
            }
        }
        assert_eq!(
            checked,
            InterviewMode::ALL.len() * Capability::ALL.len() * 3,
            "the sweep must cover every combination"
        );
    }

    #[test]
    fn a_decision_always_names_the_authorisation_it_was_made_under() {
        let mut inputs = inputs(Capability::LiveAnswer);
        inputs.session = Some(session(
            InterviewMode::VerifiedAiLive,
            SessionPermissions::assistance_only(),
        ));
        let decision = ComplianceGate::decide(&inputs);
        assert_eq!(decision.authorization_id.as_deref(), Some("auth-1"));
        assert_eq!(decision.policy_version, COMPLIANCE_POLICY_VERSION);
    }

    // --- the input resolvers ------------------------------------------------

    #[test]
    fn the_privacy_map_covers_the_two_settings_that_exist() {
        let mut config = AppConfig::default();
        config.privacy.allow_screen_capture = false;
        assert!(!privacy_allows(&config, Capability::ScreenAnalysis));
        assert!(!privacy_allows(&config, Capability::RecordScreen));
        assert!(
            privacy_allows(&config, Capability::RecordMicrophone),
            "a microphone is not a screen"
        );

        config.privacy.allow_screen_capture = true;
        config.privacy.allow_vault_access = false;
        assert!(!privacy_allows(&config, Capability::Rag));
        assert!(
            privacy_allows(&config, Capability::SessionMemory),
            "this session is not the vault"
        );
    }

    #[test]
    fn the_feature_map_follows_the_flags_that_exist() {
        let mut config = AppConfig::default();
        config.features.vision = false;
        assert!(!feature_allows(&config, Capability::ScreenAnalysis));
        assert!(
            !feature_allows(&config, Capability::RecordScreen),
            "screen recording is both a recording and vision"
        );

        config.features.vision = true;
        config.features.recording = false;
        assert!(!feature_allows(&config, Capability::RecordSystemAudio));
        assert!(feature_allows(&config, Capability::Transcription));
    }
}
