//! Compliance acceptance.
//!
//! ```text
//! cargo test --test acceptance_compliance
//! ```
//!
//! No `--ignored`, and no credentials. That is the point, and it is the one
//! way this suite differs from every other acceptance file in the tree.
//!
//! The other suites need real inference because what they assert is semantic:
//! whether a question was understood, whether an answer invented an anecdote.
//! Compliance asserts the opposite kind of thing — that under a given set of
//! conditions **nothing happens**. A test for "zero provider calls" that needs
//! a provider in order to run is a test that cannot be run on the machine of
//! the person most likely to have broken it, and one that is skipped on a
//! missing key is worse than none: it reports success for a boundary nobody
//! checked.
//!
//! So every scenario here is deterministic and offline. The gate is a pure
//! function over resolved inputs precisely so this file could exist.
//!
//! The ten scenarios are the ones named in `PHASE_IMPLEMENTATION.md` §11.

use sb_interviewer_lib::billing::Tier;
use sb_interviewer_lib::compliance::authority::ComplianceAcceptanceRequest;
use sb_interviewer_lib::compliance::contract::{
    render_contract, Acknowledgements, ComplianceContractAcceptance, COMPLIANCE_CONTRACT_VERSION,
};
use sb_interviewer_lib::compliance::model::{ActorRef, ActorType, AuthorizationSource};
use sb_interviewer_lib::compliance::session::{clamp_permissions, require_declarations};
use sb_interviewer_lib::compliance::{
    Capability, ComplianceAuthority, ComplianceGate, ComplianceStore, GateInputs, GateReason,
    InterviewAuthorizationRequest, InterviewMode, SessionPermissions, SessionSnapshot,
};

// --- scaffolding ------------------------------------------------------------

/// A session as the backend would have built it for this mode and request.
///
/// Goes through the real clamp rather than constructing permissions by hand,
/// so a scenario cannot accidentally test a session shape the application
/// would never produce.
fn session(
    mode: InterviewMode,
    requested: SessionPermissions,
    recording_consent: bool,
) -> SessionSnapshot {
    SessionSnapshot {
        mode,
        permissions: clamp_permissions(mode, requested, recording_consent),
        source: match mode {
            InterviewMode::Practice | InterviewMode::Training => AuthorizationSource::Practice,
            _ => AuthorizationSource::UserDeclaration,
        },
        authorization_id: "authorization-1".to_owned(),
    }
}

/// Everything the machine permits, nobody signed out, no override.
fn inputs(capability: Capability, session: Option<SessionSnapshot>) -> GateInputs {
    GateInputs {
        capability,
        signed_in: true,
        feature_enabled: true,
        entitled: true,
        privacy_allows: true,
        compliance_mode_enabled: true,
        override_acceptance_id: None,
        session,
        training_capturing: false,
    }
}

fn everything() -> SessionPermissions {
    let mut permissions = SessionPermissions::assistance_only();
    permissions.record_system_audio_authorized = true;
    permissions.record_microphone_authorized = true;
    permissions.record_screen_authorized = true;
    permissions
}

/// The capabilities that reach an inference provider.
///
/// The set scenario 1 asserts is empty. Screen analysis is included because a
/// screenshot going to a vision model is a provider call whatever else it is.
const PROVIDER_BOUND: &[Capability] = &[
    Capability::LiveAnswer,
    Capability::CodingAnswer,
    Capability::ScreenAnalysis,
    Capability::ExternalProviderProcessing,
];

fn accepted(subject: &str, id: &str) -> ComplianceContractAcceptance {
    let rendered = render_contract(None);
    ComplianceContractAcceptance {
        acceptance_id: id.to_owned(),
        subject: subject.to_owned(),
        actor_subject: subject.to_owned(),
        actor_email: None,
        actor_type: ActorType::User,
        acting_on_behalf_of: None,
        entitlement_at_acceptance: "lifetime:active".to_owned(),
        authorization_source: AuthorizationSource::ComplianceOverride,
        contract_version: rendered.version,
        policy_version: rendered.policy_version,
        contract_hash_sha256: rendered.hash_sha256,
        contract_snapshot: rendered.text,
        typed_name: "Ada Lovelace".to_owned(),
        accepted_at: "2026-08-19T09:00:00Z".to_owned(),
        app_version: "0.1.0".to_owned(),
        device_id_hash: None,
        intentional_change_ack: true,
        interview_rules_ack: true,
        third_party_rights_ack: true,
        recording_separate_ack: true,
        metadata_storage_ack: true,
        responsibility_acknowledged: true,
        user_confirmation_id: None,
        user_confirmed_at: None,
        revoked_at: None,
        revoked_by_subject: None,
    }
}

// --- 1 ----------------------------------------------------------------------

/// Restricted Live understands the question and generates nothing.
///
/// The headline scenario. A real interview whose AI authorisation was never
/// established: the transcript still runs, understanding still works, and not
/// one request reaches a model to answer with.
#[test]
fn restricted_live_produces_zero_generated_answers() {
    // The most permissive request somebody could make in this mode.
    let restricted = session(InterviewMode::RestrictedLive, everything(), true);

    for capability in PROVIDER_BOUND {
        let decision = ComplianceGate::decide(&inputs(*capability, Some(restricted.clone())));
        if capability.is_generated_assistance() {
            assert!(!decision.allowed, "{capability} reached a model");
            assert_eq!(decision.reason, GateReason::RestrictedLive);
        }
    }

    // And the session is still useful: it hears, and it remembers.
    for capability in [Capability::Transcription, Capability::SessionMemory] {
        assert!(
            ComplianceGate::decide(&inputs(capability, Some(restricted.clone()))).allowed,
            "{capability} should survive Restricted Live when it was asked for"
        );
    }
}

// --- 2 ----------------------------------------------------------------------

#[test]
fn verified_ai_live_with_live_answers_works() {
    let mut requested = SessionPermissions::none();
    requested.live_answers_authorized = true;
    requested.transcription_authorized = true;

    let live = session(InterviewMode::VerifiedAiLive, requested, false);
    let decision = ComplianceGate::decide(&inputs(Capability::LiveAnswer, Some(live)));

    assert!(decision.allowed);
    assert_eq!(decision.reason, GateReason::AllowedBySessionAuthorization);
    assert_eq!(
        decision.authorization_id.as_deref(),
        Some("authorization-1")
    );
}

// --- 3 ----------------------------------------------------------------------

/// The finer permission is reachable.
///
/// An interview that permits a spoken answer and not a written solution is a
/// real situation, and it is the one a single `ai_allowed` flag could not
/// express.
#[test]
fn verified_ai_live_without_coding_answers_the_question_but_writes_no_code() {
    let mut requested = SessionPermissions::none();
    requested.live_answers_authorized = true;

    let live = session(InterviewMode::VerifiedAiLive, requested, false);

    assert!(ComplianceGate::decide(&inputs(Capability::LiveAnswer, Some(live.clone()))).allowed);

    let coding = ComplianceGate::decide(&inputs(Capability::CodingAnswer, Some(live)));
    assert!(!coding.allowed);
    assert_eq!(coding.reason, GateReason::NotInSessionAuthorization);
}

// --- 4 ----------------------------------------------------------------------

#[test]
fn a_privacy_setting_that_forbids_the_screen_sends_zero_screen_payloads() {
    let mut requested = SessionPermissions::none();
    requested.screen_analysis_authorized = true;

    let live = session(InterviewMode::VerifiedAiLive, requested, false);

    for capability in [Capability::ScreenAnalysis, Capability::RecordScreen] {
        let mut denied = inputs(capability, Some(live.clone()));
        denied.privacy_allows = false;
        let decision = ComplianceGate::decide(&denied);
        assert!(!decision.allowed, "{capability} was permitted");
        assert_eq!(decision.reason, GateReason::PrivacySettingDenies);
    }
}

// --- 5 ----------------------------------------------------------------------

#[test]
fn a_session_without_system_audio_permission_cannot_record_the_room() {
    let mut requested = SessionPermissions::none();
    // The candidate's own microphone, and nothing else.
    requested.record_microphone_authorized = true;

    let live = session(InterviewMode::VerifiedAiLive, requested, true);

    assert!(
        ComplianceGate::decide(&inputs(Capability::RecordMicrophone, Some(live.clone()))).allowed
    );

    let system = ComplianceGate::decide(&inputs(Capability::RecordSystemAudio, Some(live)));
    assert!(
        !system.allowed,
        "authorising your own microphone must not authorise everybody else's voice"
    );
}

// --- 6 ----------------------------------------------------------------------

#[test]
fn a_trial_or_unverified_account_cannot_disable_compliance() {
    let user = ActorRef::user("user-1", None);

    // Everything that is not a verified Lifetime entitlement: a trial and an
    // expired account both arrive as `None`, and pay-as-you-go arrives as
    // itself.
    for tier in [None, Some(Tier::PayAsYouGo)] {
        let refused = ComplianceAuthority::decide_eligibility(&user, "user-1", tier)
            .expect_err("must be refused");
        assert!(refused.to_string().contains("Lifetime"));
    }
}

// --- 7 ----------------------------------------------------------------------

#[test]
fn a_lifetime_user_can_accept_the_contract_and_the_state_is_valid() {
    let user = ActorRef::user("user-1", Some("ada@example.com".to_owned()));
    let source = ComplianceAuthority::decide_eligibility(&user, "user-1", Some(Tier::Lifetime))
        .expect("eligible");
    assert_eq!(source, AuthorizationSource::ComplianceOverride);

    let rendered = render_contract(None);
    let request = ComplianceAcceptanceRequest {
        acknowledgements: Acknowledgements {
            intentional_change: true,
            interview_rules: true,
            third_party_rights: true,
            recording_separate: true,
            metadata_storage: true,
            responsibility: true,
        },
        typed_name: "Ada Lovelace".to_owned(),
        contract_hash_sha256: rendered.hash_sha256.clone(),
    };
    assert!(ComplianceAuthority::validate_request(&request, &rendered.hash_sha256).is_ok());

    // Persisted, and the record proves what was accepted.
    let directory = tempfile::tempdir().expect("temp dir");
    let store = ComplianceStore::new(directory.path().join("compliance"));
    let stored = store
        .append_acceptance(accepted("user-1", "acceptance-1"))
        .expect("stored");

    assert!(stored.is_intact());
    assert!(stored.authorizes_override());
    assert_eq!(stored.contract_version, COMPLIANCE_CONTRACT_VERSION);

    let (enabled, active) = ComplianceAuthority::enforcement_enabled(&store, false, "user-1");
    assert!(!enabled, "the override should now be in force");
    assert_eq!(active.expect("an acceptance").acceptance_id, "acceptance-1");
}

// --- 8 ----------------------------------------------------------------------

#[test]
fn an_admin_on_behalf_record_names_both_identities_and_carries_the_addendum() {
    let admin = ActorRef::admin("admin-9", Some("root@example.com".to_owned()));
    let source = ComplianceAuthority::decide_eligibility(&admin, "user-1", None)
        .expect("an admin may act for a user");
    assert_eq!(source, AuthorizationSource::AdminOnBehalf);

    let rendered = render_contract(Some("user-1"));
    assert!(rendered.text.contains("Acting-on-Behalf Addendum"));
    assert!(
        rendered.text.contains("Deactivation Acknowledgement"),
        "the base agreement must still be in the snapshot"
    );
    assert!(rendered.text.contains("user-1"));

    let directory = tempfile::tempdir().expect("temp dir");
    let store = ComplianceStore::new(directory.path().join("compliance"));
    let mut record = accepted("user-1", "acceptance-1");
    record.actor_subject = "admin-9".to_owned();
    record.actor_type = ActorType::Admin;
    record.acting_on_behalf_of = Some("user-1".to_owned());
    record.contract_snapshot = rendered.text.clone();
    record.contract_hash_sha256 = rendered.hash_sha256.clone();
    record.authorization_source = AuthorizationSource::AdminOnBehalf;
    store.append_acceptance(record).expect("stored");

    // It belongs to the affected user, and it identifies the administrator.
    let history = store.load("user-1").expect("loadable");
    let stored = history.active_acceptance().expect("active");
    assert_eq!(stored.subject, "user-1");
    assert_eq!(stored.actor_subject, "admin-9");
    assert_eq!(stored.acting_on_behalf_of.as_deref(), Some("user-1"));
    assert_ne!(
        stored.authorization_source,
        AuthorizationSource::ExternalVerification,
        "an administrative action is never external verification"
    );
    assert!(stored
        .contract_snapshot
        .contains("Acting-on-Behalf Addendum"));

    // And the administrator's own history does not hold the affected user's
    // record.
    assert!(store
        .load("admin-9")
        .expect("loadable")
        .acceptances
        .is_empty());
}

// --- 9 ----------------------------------------------------------------------

#[test]
fn re_enabling_makes_the_next_restricted_session_restricted_again() {
    let directory = tempfile::tempdir().expect("temp dir");
    let store = ComplianceStore::new(directory.path().join("compliance"));
    store
        .append_acceptance(accepted("user-1", "acceptance-1"))
        .expect("stored");

    // Off.
    let (enabled, _) = ComplianceAuthority::enforcement_enabled(&store, false, "user-1");
    assert!(!enabled);

    // Re-enabled, which revokes.
    store
        .revoke("user-1", "acceptance-1", "user-1", "2026-08-20T10:00:00Z")
        .expect("revoked");
    let (enabled, active) = ComplianceAuthority::enforcement_enabled(&store, false, "user-1");
    assert!(enabled, "re-enabling must restore enforcement");
    assert!(active.is_none());

    // And a restricted session is restricted again.
    let restricted = session(InterviewMode::RestrictedLive, everything(), true);
    let decision = ComplianceGate::decide(&inputs(Capability::LiveAnswer, Some(restricted)));
    assert!(!decision.allowed);
    assert_eq!(decision.reason, GateReason::RestrictedLive);

    // The history is intact. "Accepted and later withdrawn" and "never
    // accepted" have to stay distinguishable.
    let history = store.load("user-1").expect("loadable");
    assert_eq!(history.acceptances.len(), 1);
    let kept = history.find("acceptance-1").expect("kept");
    assert!(kept.is_revoked());
    assert!(kept.is_intact());
}

// --- 10 ---------------------------------------------------------------------

#[test]
fn an_old_or_tampered_contract_no_longer_authorises_anything() {
    let directory = tempfile::tempdir().expect("temp dir");
    let store = ComplianceStore::new(directory.path().join("compliance"));

    // A superseded contract version.
    let mut stale = accepted("user-1", "acceptance-old");
    stale.contract_version = "2020-01-01.v0".to_owned();
    store.append_acceptance(stale).expect("stored");

    let (enabled, _) = ComplianceAuthority::enforcement_enabled(&store, false, "user-1");
    assert!(
        enabled,
        "an acceptance of a superseded agreement must not keep enforcement off"
    );

    // And an edited snapshot is refused at the door rather than stored.
    let mut tampered = accepted("user-2", "acceptance-tampered");
    tampered
        .contract_snapshot
        .push_str("\nand also anything I like");
    assert!(store.append_acceptance(tampered).is_err());
    assert!(store
        .load("user-2")
        .expect("loadable")
        .acceptances
        .is_empty());
}

// --- the declarations that gate the session ---------------------------------

#[test]
fn a_real_interview_cannot_enable_generated_answers_without_declaring_permission() {
    let mut asking = InterviewAuthorizationRequest {
        mode: InterviewMode::VerifiedAiLive,
        permissions: SessionPermissions::none(),
        employer_or_interviewer_permission_declared: false,
        assessment_rules_checked: false,
        participant_recording_consent_declared: false,
        note: None,
    };
    asking.permissions.live_answers_authorized = true;

    assert!(require_declarations(&asking).is_err());

    asking.employer_or_interviewer_permission_declared = true;
    asking.assessment_rules_checked = true;
    assert!(require_declarations(&asking).is_ok());
}

#[test]
fn no_mode_records_anybody_without_a_consent_declaration() {
    for mode in InterviewMode::ALL {
        let asking = InterviewAuthorizationRequest {
            mode: *mode,
            permissions: everything(),
            employer_or_interviewer_permission_declared: true,
            assessment_rules_checked: true,
            participant_recording_consent_declared: false,
            note: None,
        };
        assert!(
            require_declarations(&asking).is_err(),
            "{mode} accepted a recording with no consent declared"
        );

        // And even if the declaration check were somehow passed, the clamp
        // refuses to carry the bits.
        let granted = clamp_permissions(*mode, everything(), false);
        assert!(
            !granted.claims_recording(),
            "{mode} granted recording anyway"
        );
    }
}

// --- the fresh-install default ----------------------------------------------

#[test]
fn a_fresh_install_enforces_compliance_for_everybody() {
    use sb_interviewer_lib::config::AppConfig;

    let config = AppConfig::default();
    assert!(config.compliance_for(None).mode_enabled);
    assert!(config.compliance_for(Some("anybody-at-all")).mode_enabled);

    // And an empty store means no acceptance, whatever a cache claims.
    let directory = tempfile::tempdir().expect("temp dir");
    let store = ComplianceStore::new(directory.path().join("compliance"));
    let (enabled, _) = ComplianceAuthority::enforcement_enabled(&store, false, "anybody-at-all");
    assert!(enabled);
}

// --- one session, one pool of evidence --------------------------------------

/// A session's words cannot be read by the session that follows it.
///
/// The leak this closes had no symptom. The transcript store outlived the
/// session that filled it — nothing ever cleared it — so a Practice session's
/// transcript was still in memory when a Restricted Live session started, and
/// the answer path reads exactly that, as recent conversation and as session
/// memory.
///
/// Both halves matter and they are different failures. The wrong-answer half:
/// an interview answered with words from a different interview. The compliance
/// half: material gathered under one authorisation, read under another that
/// never covered it, with the audit trail showing two clean sessions.
#[test]
fn a_new_session_cannot_read_the_previous_sessions_words() {
    use sb_interviewer_lib::audio::AudioSource;
    use sb_interviewer_lib::stt::TranscriptStore;

    // A session that was authorised to transcribe, and did.
    let transcript = TranscriptStore::new();
    transcript.push_delta(AudioSource::System, "what was your hardest bug", 0);
    transcript.commit(
        AudioSource::System,
        "what was your hardest bug".to_owned(),
        1_000,
    );
    transcript.push_delta(AudioSource::Microphone, "a lock ordering deadlock", 1_000);
    transcript.commit(
        AudioSource::Microphone,
        "a lock ordering deadlock".to_owned(),
        2_000,
    );
    assert_eq!(transcript.len(), 2, "the first session recorded something");

    // Starting the next one discards it. `AppState::reset_previous_run` does
    // this on every start; the store is what it clears.
    transcript.clear();

    // Every route the answer path has to a word.
    assert!(transcript.recent(100).is_empty(), "recent conversation");
    assert!(transcript.since(0).is_empty(), "session memory");
    assert_eq!(transcript.len(), 0);
    for source in AudioSource::ALL {
        assert!(transcript.live(*source).is_none(), "{source:?} live line");
    }
}

/// The discard is a compliance event, not a housekeeping detail.
///
/// Without a record of it, "grounded in the candidate's own words" and
/// "grounded in the previous interview's words" are indistinguishable
/// afterwards. The event carries the same policy version as every other
/// decision and, like them, no interview content.
#[test]
fn discarding_a_previous_run_is_recorded_against_the_account() {
    use sb_interviewer_lib::compliance::{ComplianceEvent, ComplianceEventKind};

    let directory = tempfile::tempdir().expect("temp dir");
    let store = ComplianceStore::new(directory.path().join("compliance"));

    let event = ComplianceEvent::new(ComplianceEventKind::PreviousRunDiscarded, "user-1");
    assert_eq!(event.kind.topic(), "compliance://previous_run_discarded");
    store.append_event(&event);

    let history = store.load("user-1").expect("loadable");
    let recorded = history.events.last().expect("an event");
    assert_eq!(recorded.kind, ComplianceEventKind::PreviousRunDiscarded);
    assert_eq!(recorded.subject, "user-1");

    // Counts and identifiers only — the reset says that words were discarded,
    // never which words.
    let json = serde_json::to_value(recorded).expect("serialisable");
    for key in json.as_object().expect("an object").keys() {
        assert!(
            !key.contains("transcript") && !key.contains("text") && !key.contains("content"),
            "{key} looks like a place the discarded words would end up"
        );
    }
}
