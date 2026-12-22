//! Building the authorisation one interview runs under.
//!
//! # The request is a proposal, not a decision
//!
//! What arrives from the renderer is what somebody ticked. What gets stored is
//! that proposal after [`clamp_permissions`] has had it, and the two are
//! routinely different — a Restricted Live session that asked for generated
//! answers gets an authorisation that does not carry them, rather than an error
//! telling somebody to go back and untick a box they should not have been
//! offered.
//!
//! Clamping rather than refusing is a deliberate choice for the permission
//! bits. It means the stored record always describes a coherent session, and
//! the UI showing "these will be unavailable" is describing the record rather
//! than predicting it.
//!
//! The declarations are different, and those *are* refused: asking for
//! generated assistance in a real interview without declaring that it is
//! permitted is not a slip to be tidied up, it is the question the whole layer
//! exists to make somebody answer.

use tauri::{AppHandle, Manager as _};

use crate::error::{AppError, Result};
use crate::state::AppState;

use super::audit::{ComplianceEvent, ComplianceEventKind};
use super::authority::ComplianceAuthority;
use super::contract::{policy_hash, COMPLIANCE_POLICY_VERSION};
use super::model::{
    ActorRef, AuthorizationSource, Capability, InterviewAuthorization, InterviewMode,
    SessionPermissions, MAX_NOTE_CHARS,
};

/// What the renderer proposes for a session.
///
/// Carries no subject, no session id, no source and no policy version: those
/// are the backend's to assign, and a caller that could name its own
/// authorisation source could name `ExternalVerification`.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InterviewAuthorizationRequest {
    pub mode: InterviewMode,
    #[serde(default)]
    pub permissions: SessionPermissions,
    #[serde(default)]
    pub employer_or_interviewer_permission_declared: bool,
    #[serde(default)]
    pub assessment_rules_checked: bool,
    #[serde(default)]
    pub participant_recording_consent_declared: bool,
    #[serde(default)]
    pub note: Option<String>,
}

/// Reduce a proposal to what the mode can actually carry.
///
/// Pure, so the whole clamping table is testable without an application.
///
/// Three rules, in order:
///
/// 1. Practice and Training derive their assistance permissions from the mode.
///    There is no third party in either, so there is nobody whose permission
///    could be missing. Training additionally has the generative bits off,
///    which is the mode's entire invariant: the candidate answers, the
///    application listens.
/// 2. Restricted Live cannot carry generated assistance at all.
/// 3. Recording never survives clamping unless participant consent was
///    declared — in any mode, including Practice. A mock interview with another
///    person in it is still another person.
pub fn clamp_permissions(
    mode: InterviewMode,
    requested: SessionPermissions,
    participant_recording_consent: bool,
) -> SessionPermissions {
    let mut permissions = match mode {
        InterviewMode::Practice => SessionPermissions::assistance_only(),
        InterviewMode::Training => SessionPermissions::training(),
        InterviewMode::VerifiedAiLive => SessionPermissions {
            // Recording is re-derived below; taking the assistance bits as
            // asked is the whole point of this mode.
            record_system_audio_authorized: false,
            record_microphone_authorized: false,
            record_screen_authorized: false,
            // GPT-Live never sees video in a real interview here (Community
            // Edition: video is Practice only), whatever the request sent.
            live_video_authorized: false,
            ..requested
        },
        InterviewMode::RestrictedLive => SessionPermissions {
            live_answers_authorized: false,
            coding_assistance_authorized: false,
            record_system_audio_authorized: false,
            record_microphone_authorized: false,
            record_screen_authorized: false,
            live_video_authorized: false,
            ..requested
        },
    };

    // Recording, last, so nothing above can have granted it. Each source is
    // carried across individually: asking for the microphone is not asking for
    // the room.
    if participant_recording_consent {
        permissions.record_system_audio_authorized = requested.record_system_audio_authorized;
        permissions.record_microphone_authorized = requested.record_microphone_authorized;
        permissions.record_screen_authorized = requested.record_screen_authorized;
    }

    permissions
}

/// What a mode implies about who else is involved.
///
/// `Practice` here is the *source* rather than the mode: it says "there was
/// nobody whose permission could be needed", which is true of Training as well.
pub const fn source_for(mode: InterviewMode) -> AuthorizationSource {
    match mode {
        InterviewMode::Practice | InterviewMode::Training => AuthorizationSource::Practice,
        InterviewMode::VerifiedAiLive | InterviewMode::RestrictedLive => {
            AuthorizationSource::UserDeclaration
        }
    }
}

/// The declarations a request has to make for what it is asking for.
///
/// Refused rather than clamped, because these are the questions the layer
/// exists to make somebody answer. Silently proceeding without an answer would
/// be the old behaviour with extra steps.
pub fn require_declarations(request: &InterviewAuthorizationRequest) -> Result<()> {
    let wants_generated = request.permissions.live_answers_authorized
        || request.permissions.coding_assistance_authorized;

    if request.mode == InterviewMode::VerifiedAiLive {
        if !request.employer_or_interviewer_permission_declared && wants_generated {
            return Err(AppError::validation(
                "Confirm that AI assistance is permitted in this interview before enabling \
                 generated answers.",
            ));
        }
        if !request.assessment_rules_checked && wants_generated {
            return Err(AppError::validation(
                "Confirm that you have checked the rules that apply to this interview or \
                 assessment.",
            ));
        }
    }

    if request.permissions.claims_recording() && !request.participant_recording_consent_declared {
        return Err(AppError::validation(
            "Recording needs a separate declaration that the other participants have agreed to \
             it.",
        ));
    }

    if let Some(note) = &request.note {
        if note.chars().count() > MAX_NOTE_CHARS {
            return Err(AppError::validation(format!(
                "Keep the session note under {MAX_NOTE_CHARS} characters. It records why a \
                 capability was enabled, not what was said."
            )));
        }
    }

    Ok(())
}

/// Build and install the authorisation for a session about to start.
///
/// Refuses while anything is running. Changing what a session is permitted to
/// do halfway through it has no clean audit boundary, and nobody watching the
/// screen would see the moment it moved.
pub async fn create(
    app: &AppHandle,
    request: &InterviewAuthorizationRequest,
) -> Result<InterviewAuthorization> {
    let state = app.state::<AppState>();
    let subject = state
        .auth
        .subject()
        .await
        // A debug build with the auth gate compiled out has no subject. It gets
        // a stable placeholder rather than an error, because refusing to start
        // an interview in the one build used for development would make the
        // whole feature untestable by hand.
        .unwrap_or_else(|| "local-development".to_owned());

    ComplianceAuthority::require_nothing_running(app).await?;
    require_declarations(request)?;

    let permissions = clamp_permissions(
        request.mode,
        request.permissions,
        request.participant_recording_consent_declared,
    );

    let authorization = InterviewAuthorization {
        authorization_id: crate::billing::client::new_uuid(),
        session_id: crate::billing::client::new_uuid(),
        subject: subject.clone(),
        mode: request.mode,
        permissions,
        authorization_source: source_for(request.mode),
        declared_by: ActorRef::user(subject.clone(), state.auth.email().await),
        declared_at: crate::ingest::training::now_rfc3339(),
        employer_or_interviewer_permission_declared: request
            .employer_or_interviewer_permission_declared,
        assessment_rules_checked: request.assessment_rules_checked,
        participant_recording_consent_declared: request.participant_recording_consent_declared,
        note: request
            .note
            .as_ref()
            .map(|note| note.trim().to_owned())
            .filter(|note| !note.is_empty()),
        policy_version: COMPLIANCE_POLICY_VERSION.to_owned(),
        policy_hash_sha256: policy_hash(),
    };

    let event = ComplianceEvent::new(ComplianceEventKind::AuthorizationCreated, subject)
        .with_session(&authorization.session_id, authorization.mode)
        .with_actor(authorization.declared_by.clone())
        .with_authorization(&authorization.authorization_id);
    event.trace();
    state.compliance.store().append_event(&event);

    state
        .set_compliance_session(app, Some(authorization.clone()))
        .await;
    Ok(authorization)
}

/// Install the authorisation a mode derives entirely from itself.
///
/// For Practice and Training only, and that restriction is the point. Those two
/// modes have no third party whose permission could be missing, so their
/// permissions follow from the mode with nothing left for anybody to declare —
/// which is what makes it safe to create one without asking.
///
/// It exists because two paths start an interview without a dialog: Training in
/// Live mode, which brings the conversation up underneath itself, and the
/// global hotkey. Training knows exactly what it is and can say so here. The
/// hotkey does not, and deliberately gets nothing.
///
/// An authorisation that already exists is left alone. Somebody who set up a
/// Verified AI Live session and then started training inside it has said
/// something more specific than this could, and overwriting it would quietly
/// widen or narrow what they chose.
pub async fn ensure_mode_authorization(
    app: &AppHandle,
    mode: InterviewMode,
) -> Result<InterviewAuthorization> {
    debug_assert!(
        !mode.is_real_interview(),
        "only a mode with no third party may authorise itself"
    );
    let state = app.state::<AppState>();
    if let Some(existing) = state.compliance_session().await {
        return Ok(existing);
    }
    create(
        app,
        &InterviewAuthorizationRequest {
            mode,
            // Derived by the clamp from the mode, not asked for here.
            permissions: SessionPermissions::none(),
            employer_or_interviewer_permission_declared: false,
            assessment_rules_checked: false,
            participant_recording_consent_declared: false,
            note: None,
        },
    )
    .await
}

/// The capabilities a mode would leave unavailable, for the UI to show before
/// somebody starts.
///
/// Computed from the same clamp the backend will apply, so the list a person
/// reads is the list they get rather than a second implementation of it.
pub fn unavailable_in(mode: InterviewMode, requested: SessionPermissions) -> Vec<Capability> {
    let granted = clamp_permissions(mode, requested, true);
    Capability::ALL
        .iter()
        .filter(|capability| requested.allows(**capability) && !granted.allows(**capability))
        .copied()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(mode: InterviewMode) -> InterviewAuthorizationRequest {
        InterviewAuthorizationRequest {
            mode,
            permissions: SessionPermissions::none(),
            employer_or_interviewer_permission_declared: false,
            assessment_rules_checked: false,
            participant_recording_consent_declared: false,
            note: None,
        }
    }

    fn everything() -> SessionPermissions {
        let mut permissions = SessionPermissions::assistance_only();
        permissions.record_system_audio_authorized = true;
        permissions.record_microphone_authorized = true;
        permissions.record_screen_authorized = true;
        permissions
    }

    #[test]
    fn restricted_live_cannot_be_talked_into_generating_answers() {
        // The request asks for everything; the record carries neither.
        let clamped = clamp_permissions(InterviewMode::RestrictedLive, everything(), true);
        assert!(!clamped.allows(Capability::LiveAnswer));
        assert!(!clamped.allows(Capability::CodingAnswer));
    }

    #[test]
    fn restricted_live_keeps_the_local_capabilities_that_were_asked_for() {
        // The mode is not a blanket off switch, or nobody would ever choose it.
        let clamped = clamp_permissions(InterviewMode::RestrictedLive, everything(), false);
        assert!(clamped.allows(Capability::Transcription));
        assert!(clamped.allows(Capability::SessionMemory));
    }

    #[test]
    fn training_never_carries_the_generative_bits() {
        // The mode's whole invariant: the candidate answers, the application
        // listens.
        let clamped = clamp_permissions(InterviewMode::Training, everything(), true);
        assert!(!clamped.allows(Capability::LiveAnswer));
        assert!(!clamped.allows(Capability::CodingAnswer));
        assert!(clamped.allows(Capability::Transcription));
    }

    #[test]
    fn practice_derives_its_assistance_from_the_mode() {
        // Nobody is being assessed, so there is nobody whose permission could
        // be missing — a request that asks for nothing still gets the mode.
        let clamped = clamp_permissions(InterviewMode::Practice, SessionPermissions::none(), false);
        assert!(clamped.allows(Capability::LiveAnswer));
        assert!(clamped.allows(Capability::Rag));
    }

    #[test]
    fn no_mode_grants_recording_without_participant_consent() {
        // Including Practice. A mock interview with another person in it is
        // still another person.
        for mode in InterviewMode::ALL {
            let clamped = clamp_permissions(*mode, everything(), false);
            assert!(
                !clamped.claims_recording(),
                "{mode} granted recording with no consent declared"
            );
        }
    }

    #[test]
    fn recording_sources_are_carried_across_one_at_a_time() {
        // Asking for the microphone is not asking for the room.
        let mut requested = SessionPermissions::none();
        requested.record_microphone_authorized = true;

        let clamped = clamp_permissions(InterviewMode::VerifiedAiLive, requested, true);
        assert!(clamped.allows(Capability::RecordMicrophone));
        assert!(!clamped.allows(Capability::RecordSystemAudio));
        assert!(!clamped.allows(Capability::RecordScreen));
    }

    #[test]
    fn verified_ai_live_carries_exactly_what_was_asked_for() {
        let mut requested = SessionPermissions::none();
        requested.live_answers_authorized = true;
        requested.transcription_authorized = true;

        let clamped = clamp_permissions(InterviewMode::VerifiedAiLive, requested, false);
        assert!(clamped.allows(Capability::LiveAnswer));
        assert!(clamped.allows(Capability::Transcription));
        assert!(
            !clamped.allows(Capability::CodingAnswer),
            "an unasked-for capability must not appear"
        );
    }

    #[test]
    fn a_real_interview_must_declare_that_ai_is_permitted() {
        let mut asking = request(InterviewMode::VerifiedAiLive);
        asking.permissions.live_answers_authorized = true;

        let error = require_declarations(&asking).expect_err("refused");
        assert!(error.to_string().contains("permitted in this interview"));

        asking.employer_or_interviewer_permission_declared = true;
        let error = require_declarations(&asking).expect_err("still refused");
        assert!(error.to_string().contains("checked the rules"));

        asking.assessment_rules_checked = true;
        assert!(require_declarations(&asking).is_ok());
    }

    #[test]
    fn a_real_interview_that_asks_for_nothing_generated_needs_no_declaration() {
        // Somebody who only wants a transcript is not being asked to attest to
        // an AI-assistance permission they are not using.
        let mut asking = request(InterviewMode::VerifiedAiLive);
        asking.permissions.transcription_authorized = true;
        assert!(require_declarations(&asking).is_ok());
    }

    #[test]
    fn practice_is_never_asked_to_declare_an_employers_permission() {
        // There is no employer. Asking would train people to tick it.
        let mut asking = request(InterviewMode::Practice);
        asking.permissions = SessionPermissions::assistance_only();
        assert!(require_declarations(&asking).is_ok());
    }

    #[test]
    fn recording_always_needs_its_own_declaration() {
        for mode in InterviewMode::ALL {
            let mut asking = request(*mode);
            asking.permissions.record_system_audio_authorized = true;
            let error = require_declarations(&asking).unwrap_err().to_string();
            assert!(
                error.contains("participants have agreed"),
                "{mode} let a recording through without a consent declaration"
            );

            asking.participant_recording_consent_declared = true;
            assert!(require_declarations(&asking).is_ok());
        }
    }

    #[test]
    fn the_note_is_bounded_so_it_cannot_become_a_transcript() {
        let mut asking = request(InterviewMode::Practice);
        asking.note = Some("x".repeat(MAX_NOTE_CHARS + 1));
        let error = require_declarations(&asking).expect_err("refused");
        assert!(error.to_string().contains("not what was said"));

        asking.note = Some("x".repeat(MAX_NOTE_CHARS));
        assert!(require_declarations(&asking).is_ok());
    }

    #[test]
    fn the_source_never_claims_an_external_verification() {
        for mode in InterviewMode::ALL {
            let source = source_for(*mode);
            assert_ne!(source, AuthorizationSource::ExternalVerification);
            assert!(
                source.is_user_requestable(),
                "{mode} produced a source a session flow must not assign"
            );
        }
    }

    #[test]
    fn a_real_interview_is_labelled_as_a_declaration_not_a_verification() {
        assert_eq!(
            source_for(InterviewMode::VerifiedAiLive),
            AuthorizationSource::UserDeclaration,
            "the mode is called Verified AI Live; the authorisation behind it is still somebody \
             ticking a box, and the record has to say so"
        );
    }

    #[test]
    fn the_unavailable_list_matches_what_the_clamp_actually_does() {
        // The UI promise and the backend behaviour come from one function, so
        // they cannot drift.
        let unavailable = unavailable_in(InterviewMode::RestrictedLive, everything());
        assert!(unavailable.contains(&Capability::LiveAnswer));
        assert!(unavailable.contains(&Capability::CodingAnswer));
        assert!(!unavailable.contains(&Capability::Transcription));

        assert!(
            unavailable_in(
                InterviewMode::Practice,
                SessionPermissions::assistance_only()
            )
            .is_empty(),
            "practice withholds nothing that was asked for"
        );
    }

    #[test]
    fn a_request_cannot_name_its_own_source_or_subject() {
        // Structural: the fields are not on the type, so a caller sending them
        // is describing nothing.
        let raw = serde_json::json!({
            "mode": "verified_ai_live",
            "permissions": { "live_answers_authorized": true },
            "authorizationSource": "external_verification",
            "subject": "somebody-else",
            "sessionId": "borrowed",
            "policyVersion": "made-up"
        });
        let parsed: InterviewAuthorizationRequest =
            serde_json::from_value(raw).expect("extra fields ignored");
        assert_eq!(parsed.mode, InterviewMode::VerifiedAiLive);
        assert_eq!(
            source_for(parsed.mode),
            AuthorizationSource::UserDeclaration,
            "the source comes from the mode, not from the request"
        );
    }

    #[test]
    fn an_omitted_permission_block_asks_for_nothing() {
        let parsed: InterviewAuthorizationRequest =
            serde_json::from_value(serde_json::json!({ "mode": "restricted_live" }))
                .expect("parses");
        for capability in Capability::ALL {
            assert!(!parsed.permissions.allows(*capability));
        }
    }
}
