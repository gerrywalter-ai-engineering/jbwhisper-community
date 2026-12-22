//! The compliance vocabulary.
//!
//! Plain data, no I/O, no locks. Everything here serialises, because the same
//! shapes are written to the audit file, cached in configuration and shown in
//! the renderer, and three near-identical types would drift.
//!
//! The one design rule worth stating: the permission bits are never collapsed.
//! `record_system_audio_authorized` and `record_microphone_authorized` look
//! redundant until you notice that one of them is somebody else's voice and the
//! other is your own, and that several jurisdictions treat those differently.
//! The same goes for looking at a screen and keeping a copy of it.

use serde::{Deserialize, Serialize};

/// What kind of session is running, which is the coarsest permission input.
///
/// Not a synonym for "which features are on". A practice session and a real
/// interview can want the identical capability set; what differs is who else is
/// in the room and whether they agreed to any of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterviewMode {
    /// A mock interview or private preparation. Nobody is being assessed.
    Practice,
    /// Training Mode: the candidate answers, the application listens.
    Training,
    /// A real interview where AI assistance has been declared or verified as
    /// permitted. Capabilities come from the session authorisation, one bit at
    /// a time.
    VerifiedAiLive,
    /// A real interview where that has not been established. The safe default,
    /// and the one a session falls back to rather than guessing.
    RestrictedLive,
}

impl InterviewMode {
    pub const ALL: &'static [Self] = &[
        Self::Practice,
        Self::Training,
        Self::VerifiedAiLive,
        Self::RestrictedLive,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Practice => "practice",
            Self::Training => "training",
            Self::VerifiedAiLive => "verified_ai_live",
            Self::RestrictedLive => "restricted_live",
        }
    }

    /// Whether this mode describes a real assessment with another party in it.
    ///
    /// The distinction that matters most: a practice session cannot breach an
    /// interview's rules because there is no interview.
    pub const fn is_real_interview(self) -> bool {
        matches!(self, Self::VerifiedAiLive | Self::RestrictedLive)
    }

    /// What the UI calls it. Never "Verified" for a self-declaration — see
    /// [`AuthorizationSource::label`].
    pub const fn label(self) -> &'static str {
        match self {
            Self::Practice => "Practice",
            Self::Training => "Training",
            Self::VerifiedAiLive => "Verified AI Live",
            Self::RestrictedLive => "Restricted Live",
        }
    }
}

impl std::fmt::Display for InterviewMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// One thing the application can do that somebody might not be allowed to do.
///
/// Deliberately finer-grained than the feature flags. `Rag` and `SessionMemory`
/// are both "reading context", but one is a person's own notes from before the
/// interview and the other is what was said inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    Transcription,
    Rag,
    SessionMemory,
    LiveAnswer,
    CodingAnswer,
    ScreenAnalysis,
    ExternalProviderProcessing,
    RecordSystemAudio,
    RecordMicrophone,
    RecordScreen,
    /// Show this session's transcript and answers on a paired phone.
    ///
    /// Its own capability rather than part of `LiveAnswer` because it is a
    /// different question. `LiveAnswer` asks whether an answer may be produced;
    /// this asks whether what is already on screen may also appear on a second
    /// device. A session can reasonably authorise one and not the other.
    MirrorSession,
    /// GPT-Live sees a live video track (camera, window, screen or the
    /// whiteboard) over WebRTC. In the Community Edition only Practice grants
    /// it, and only with the person's own OpenAI key (see `edition.rs`);
    /// real interviews never.
    LiveVideo,
}

impl Capability {
    pub const ALL: &'static [Self] = &[
        Self::Transcription,
        Self::Rag,
        Self::SessionMemory,
        Self::LiveAnswer,
        Self::CodingAnswer,
        Self::ScreenAnalysis,
        Self::ExternalProviderProcessing,
        Self::RecordSystemAudio,
        Self::RecordMicrophone,
        Self::RecordScreen,
        Self::MirrorSession,
        Self::LiveVideo,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Transcription => "transcription",
            Self::Rag => "rag",
            Self::SessionMemory => "session_memory",
            Self::LiveAnswer => "live_answer",
            Self::CodingAnswer => "coding_answer",
            Self::ScreenAnalysis => "screen_analysis",
            Self::ExternalProviderProcessing => "external_provider_processing",
            Self::RecordSystemAudio => "record_system_audio",
            Self::RecordMicrophone => "record_microphone",
            Self::RecordScreen => "record_screen",
            Self::MirrorSession => "mirror_session",
            Self::LiveVideo => "live_video",
        }
    }

    /// A sentence for the UI. Written for somebody deciding whether to tick a
    /// box, not for somebody reading a log.
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Transcription => "Transcribe what is said in this session.",
            Self::Rag => "Search the candidate's own notes for evidence.",
            Self::SessionMemory => "Reuse what was said earlier in this session.",
            Self::LiveAnswer => "Generate a spoken answer to a question asked live.",
            Self::CodingAnswer => "Generate a coding solution during the session.",
            Self::ScreenAnalysis => "Look at the screen to understand a question.",
            Self::ExternalProviderProcessing => {
                "Send selected session content to an external inference provider."
            }
            Self::RecordSystemAudio => "Record the other participants' audio.",
            Self::RecordMicrophone => "Record the candidate's own microphone.",
            Self::RecordScreen => "Keep a stored copy of the screen.",
            Self::MirrorSession => "Show this session's transcript and answers on a paired phone.",
            Self::LiveVideo => "Let GPT-Live see what you share: a window, a screen region or the whiteboard.",
        }
    }

    /// Whether this capability produces an answer for the candidate to use.
    ///
    /// The set `RestrictedLive` refuses outright, whatever else is configured.
    pub const fn is_generated_assistance(self) -> bool {
        matches!(self, Self::LiveAnswer | Self::CodingAnswer)
    }

    /// Whether this capability keeps a copy of something rather than looking at
    /// it and forgetting it.
    ///
    /// Recording is never granted by a mode, an entitlement or the compliance
    /// override — only by an explicit per-source declaration. This is what that
    /// rule is keyed on.
    pub const fn is_recording(self) -> bool {
        matches!(
            self,
            Self::RecordSystemAudio | Self::RecordMicrophone | Self::RecordScreen
        )
    }
}

impl std::fmt::Display for Capability {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// The permission bits of one session.
///
/// Every field is `false` by default and that is load-bearing: a record that
/// fails to deserialise a field, or arrives from an older build that did not
/// have it, denies rather than permits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct SessionPermissions {
    pub transcription_authorized: bool,
    pub live_answers_authorized: bool,
    pub coding_assistance_authorized: bool,
    pub rag_authorized: bool,
    pub session_memory_authorized: bool,
    pub screen_analysis_authorized: bool,
    pub external_provider_processing_authorized: bool,
    pub record_system_audio_authorized: bool,
    pub record_microphone_authorized: bool,
    pub record_screen_authorized: bool,
    /// Whether this session's content may be shown on a paired phone.
    ///
    /// Like every other field here it defaults to false, and that is the whole
    /// design: a session authorised before the mirror existed does not silently
    /// acquire it on upgrade.
    pub mirror_session_authorized: bool,
    /// Whether GPT-Live may see a shared video track. False by default like
    /// every other bit: a session authorised before video existed has none.
    pub live_video_authorized: bool,
}

impl SessionPermissions {
    /// Nothing authorised. The starting point for a real interview.
    pub const fn none() -> Self {
        Self {
            transcription_authorized: false,
            live_answers_authorized: false,
            coding_assistance_authorized: false,
            rag_authorized: false,
            session_memory_authorized: false,
            screen_analysis_authorized: false,
            external_provider_processing_authorized: false,
            record_system_audio_authorized: false,
            record_microphone_authorized: false,
            record_screen_authorized: false,
            mirror_session_authorized: false,
            live_video_authorized: false,
        }
    }

    /// Everything except recording.
    ///
    /// What a practice session derives from its mode. Recording is excluded on
    /// purpose and it is the whole point of this constructor being named rather
    /// than written out at each call site: a mode must never grant a copy of
    /// somebody's voice.
    pub const fn assistance_only() -> Self {
        Self {
            transcription_authorized: true,
            live_answers_authorized: true,
            coding_assistance_authorized: true,
            rag_authorized: true,
            session_memory_authorized: true,
            screen_analysis_authorized: true,
            external_provider_processing_authorized: true,
            // The mirror shows what the overlays already show, on a device the
            // same person is holding. A mode that grants live assistance and
            // withholds the second screen for it would be drawing a line
            // nothing rests on.
            mirror_session_authorized: true,
            // Practice: the person shows their own content to their own
            // answerer; nobody else is in the picture.
            live_video_authorized: true,
            ..Self::none()
        }
    }

    /// Training captures the candidate's own answer rather than writing one, so
    /// the generative bits are off while the listening ones are on.
    pub const fn training() -> Self {
        Self {
            transcription_authorized: true,
            rag_authorized: true,
            session_memory_authorized: true,
            external_provider_processing_authorized: true,
            ..Self::none()
        }
    }

    pub const fn allows(&self, capability: Capability) -> bool {
        match capability {
            Capability::Transcription => self.transcription_authorized,
            Capability::Rag => self.rag_authorized,
            Capability::SessionMemory => self.session_memory_authorized,
            Capability::LiveAnswer => self.live_answers_authorized,
            Capability::CodingAnswer => self.coding_assistance_authorized,
            Capability::ScreenAnalysis => self.screen_analysis_authorized,
            Capability::ExternalProviderProcessing => self.external_provider_processing_authorized,
            Capability::RecordSystemAudio => self.record_system_audio_authorized,
            Capability::RecordMicrophone => self.record_microphone_authorized,
            Capability::RecordScreen => self.record_screen_authorized,
            Capability::MirrorSession => self.mirror_session_authorized,
            Capability::LiveVideo => self.live_video_authorized,
        }
    }

    pub fn set(&mut self, capability: Capability, allowed: bool) {
        match capability {
            Capability::Transcription => self.transcription_authorized = allowed,
            Capability::Rag => self.rag_authorized = allowed,
            Capability::SessionMemory => self.session_memory_authorized = allowed,
            Capability::LiveAnswer => self.live_answers_authorized = allowed,
            Capability::CodingAnswer => self.coding_assistance_authorized = allowed,
            Capability::ScreenAnalysis => self.screen_analysis_authorized = allowed,
            Capability::ExternalProviderProcessing => {
                self.external_provider_processing_authorized = allowed;
            }
            Capability::RecordSystemAudio => self.record_system_audio_authorized = allowed,
            Capability::RecordMicrophone => self.record_microphone_authorized = allowed,
            Capability::RecordScreen => self.record_screen_authorized = allowed,
            Capability::MirrorSession => self.mirror_session_authorized = allowed,
            Capability::LiveVideo => self.live_video_authorized = allowed,
        }
    }

    /// Whether any recording source is claimed.
    pub const fn claims_recording(&self) -> bool {
        self.record_system_audio_authorized
            || self.record_microphone_authorized
            || self.record_screen_authorized
    }
}

/// Where a session's permission came from.
///
/// This is the field that must never be forged. `ExternalVerification` means an
/// actual verification process ran; nothing in the application may construct
/// one on a user's or an administrator's say-so.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorizationSource {
    /// Derived from a Practice or Training mode, where there is no third party
    /// whose permission could be needed.
    Practice,
    /// The user said so. Honest, checkable by nobody, and labelled as such.
    UserDeclaration,
    /// An external system confirmed it. Reserved; nothing constructs this yet,
    /// and that is deliberate.
    ExternalVerification,
    /// An administrator acted for the account.
    AdminOnBehalf,
    /// Product-level enforcement is switched off under an accepted contract.
    ComplianceOverride,
}

impl AuthorizationSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Practice => "practice",
            Self::UserDeclaration => "user_declaration",
            Self::ExternalVerification => "external_verification",
            Self::AdminOnBehalf => "admin_on_behalf",
            Self::ComplianceOverride => "compliance_override",
        }
    }

    /// What the UI is allowed to call it.
    ///
    /// A self-declaration is never shown as "Verified". Somebody reading their
    /// own screen mid-interview should not be able to mistake "I ticked a box"
    /// for "the employer confirmed it".
    pub const fn label(self) -> &'static str {
        match self {
            Self::Practice => "Practice",
            Self::UserDeclaration => "Declared by you",
            Self::ExternalVerification => "Externally verified",
            Self::AdminOnBehalf => "Set by an administrator",
            Self::ComplianceOverride => "Compliance enforcement off",
        }
    }

    /// Whether a request from the renderer may ask for this source.
    ///
    /// `ExternalVerification` and `ComplianceOverride` are produced by the
    /// backend from state it verified itself, never from what was asked for.
    pub const fn is_user_requestable(self) -> bool {
        matches!(self, Self::Practice | Self::UserDeclaration)
    }
}

impl std::fmt::Display for AuthorizationSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorType {
    User,
    Admin,
    ExternalApprover,
}

impl ActorType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Admin => "admin",
            Self::ExternalApprover => "external_approver",
        }
    }
}

/// Who did something.
///
/// Kept separate from the subject it was done to. For an administrator acting
/// on behalf of somebody, the two differ, and collapsing them is how an audit
/// trail stops being able to answer "who actually clicked this".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ActorRef {
    pub subject: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    pub actor_type: ActorType,
}

impl ActorRef {
    pub fn user(subject: impl Into<String>, email: Option<String>) -> Self {
        Self {
            subject: subject.into(),
            email,
            actor_type: ActorType::User,
        }
    }

    pub fn admin(subject: impl Into<String>, email: Option<String>) -> Self {
        Self {
            subject: subject.into(),
            email,
            actor_type: ActorType::Admin,
        }
    }
}

/// The longest a free-text note on an authorisation may be.
///
/// Bounded because this field is the one place a caller could put arbitrary
/// text into a compliance record, and a compliance record must not become a
/// second home for interview content.
pub const MAX_NOTE_CHARS: usize = 500;

/// What is permitted in one session, and on whose word.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct InterviewAuthorization {
    pub authorization_id: String,
    pub session_id: String,
    /// The account this session belongs to.
    pub subject: String,
    pub mode: InterviewMode,
    pub permissions: SessionPermissions,

    pub authorization_source: AuthorizationSource,
    pub declared_by: ActorRef,
    pub declared_at: String,

    /// The three declarations the product asks for, kept apart because they are
    /// three different claims about three different parties.
    pub employer_or_interviewer_permission_declared: bool,
    pub assessment_rules_checked: bool,
    pub participant_recording_consent_declared: bool,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub policy_version: String,
    pub policy_hash_sha256: String,
}

impl InterviewAuthorization {
    /// Whether this record still describes the session being asked about.
    ///
    /// An authorisation is bound to one session id. Reusing yesterday's
    /// permission for today's interview is exactly the confusion this whole
    /// layer exists to prevent.
    pub fn covers(&self, session_id: &str, subject: &str) -> bool {
        self.session_id == session_id && self.subject == subject
    }
}

/// Restrictions that stay on when Compliance Mode is off.
///
/// An enum rather than a comment because a denial has to be able to say which
/// one stopped it, and because an exhaustive match is what makes adding one
/// force every reader to consider it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HardGuardrail {
    NoProctoringBypass,
    NoDetectionBypass,
    NoConsentRecordFalsification,
    NoAuditHistoryDeletion,
    NoAutomaticRecordingFromOverride,
    NoMidSessionSilentModeChange,
}

impl HardGuardrail {
    pub const ALL: &'static [Self] = &[
        Self::NoProctoringBypass,
        Self::NoDetectionBypass,
        Self::NoConsentRecordFalsification,
        Self::NoAuditHistoryDeletion,
        Self::NoAutomaticRecordingFromOverride,
        Self::NoMidSessionSilentModeChange,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoProctoringBypass => "no_proctoring_bypass",
            Self::NoDetectionBypass => "no_detection_bypass",
            Self::NoConsentRecordFalsification => "no_consent_record_falsification",
            Self::NoAuditHistoryDeletion => "no_audit_history_deletion",
            Self::NoAutomaticRecordingFromOverride => "no_automatic_recording_from_override",
            Self::NoMidSessionSilentModeChange => "no_mid_session_silent_mode_change",
        }
    }

    /// The sentence a denial shows. Safe to display and safe to log.
    pub const fn message(self) -> &'static str {
        match self {
            Self::NoProctoringBypass => {
                "JBWhisper does not provide features for bypassing proctoring."
            }
            Self::NoDetectionBypass => "JBWhisper does not provide features for evading detection.",
            Self::NoConsentRecordFalsification => {
                "A consent or verification record cannot be created without the verification \
                 actually happening."
            }
            Self::NoAuditHistoryDeletion => "Compliance history cannot be deleted.",
            Self::NoAutomaticRecordingFromOverride => {
                "Recording stays a separate explicit permission. Turning compliance enforcement \
                 off does not authorise it."
            }
            Self::NoMidSessionSilentModeChange => {
                "Stop the current session before changing Compliance Mode."
            }
        }
    }
}

/// Why a capability was allowed or denied.
///
/// Every variant is safe to show to the person it happened to and safe to write
/// to a log: it names policy state, never interview content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "code", content = "detail")]
pub enum GateReason {
    /// The mode grants it and no other authority objects.
    AllowedByMode(InterviewMode),
    /// The session authorisation carries the bit.
    AllowedBySessionAuthorization,
    /// Product-level enforcement is off under a valid accepted contract.
    AllowedByComplianceOverride,
    /// The feature itself is switched off in configuration.
    FeatureDisabled,
    /// The account is not entitled to it.
    EntitlementMissing,
    /// A local privacy setting forbids it, and that setting is authoritative
    /// whatever the session says.
    PrivacySettingDenies,
    /// No authorisation record exists for this session.
    NoSessionAuthorization,
    /// A record exists and does not carry this bit.
    NotInSessionAuthorization,
    /// Restricted Live refuses generated assistance outright.
    RestrictedLive,
    /// Training Mode is capturing the candidate's own answer.
    TrainingModeActive,
    /// A hard guardrail applies.
    HardGuardrail(HardGuardrail),
    /// Nobody is signed in, so there is no account whose permissions to read.
    NotSignedIn,
}

impl GateReason {
    /// One sentence, for the UI and for the log line.
    pub fn message(&self) -> String {
        match self {
            Self::AllowedByMode(mode) => format!("Allowed in {} mode.", mode.label()),
            Self::AllowedBySessionAuthorization => {
                "Allowed by this session's authorisation.".to_owned()
            }
            Self::AllowedByComplianceOverride => {
                "Compliance enforcement is off for this account.".to_owned()
            }
            Self::FeatureDisabled => "This feature is switched off in settings.".to_owned(),
            Self::EntitlementMissing => "Your plan does not include this.".to_owned(),
            Self::PrivacySettingDenies => {
                "A privacy setting on this machine forbids it.".to_owned()
            }
            Self::NoSessionAuthorization => {
                "This session has no interview authorisation, so restricted capabilities stay \
                 off."
                    .to_owned()
            }
            Self::NotInSessionAuthorization => {
                "This session's authorisation does not include it.".to_owned()
            }
            Self::RestrictedLive => {
                "Restricted Live does not generate answers. Choose a mode whose authorisation \
                 covers it, or set one up before starting."
                    .to_owned()
            }
            Self::TrainingModeActive => "Training Mode is capturing your own answer.".to_owned(),
            Self::HardGuardrail(guardrail) => guardrail.message().to_owned(),
            Self::NotSignedIn => "Sign in to use JBWhisper.".to_owned(),
        }
    }

    pub const fn is_allow(&self) -> bool {
        matches!(
            self,
            Self::AllowedByMode(_)
                | Self::AllowedBySessionAuthorization
                | Self::AllowedByComplianceOverride
        )
    }
}

/// The answer to "may this happen".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GateDecision {
    pub capability: Capability,
    pub allowed: bool,
    #[serde(flatten)]
    pub reason: GateReason,
    pub policy_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_acceptance_id: Option<String>,
}

impl GateDecision {
    pub fn message(&self) -> String {
        self.reason.message()
    }

    /// The machine-readable reason, for a log line or a provenance record.
    pub const fn code(&self) -> &'static str {
        match self.reason {
            GateReason::AllowedByMode(_) => "allowed_by_mode",
            GateReason::AllowedBySessionAuthorization => "allowed_by_session_authorization",
            GateReason::AllowedByComplianceOverride => "allowed_by_compliance_override",
            GateReason::FeatureDisabled => "feature_disabled",
            GateReason::EntitlementMissing => "entitlement_missing",
            GateReason::PrivacySettingDenies => "privacy_setting_denies",
            GateReason::NoSessionAuthorization => "no_session_authorization",
            GateReason::NotInSessionAuthorization => "not_in_session_authorization",
            GateReason::RestrictedLive => "restricted_live",
            GateReason::TrainingModeActive => "training_mode_active",
            GateReason::HardGuardrail(_) => "hard_guardrail",
            GateReason::NotSignedIn => "not_signed_in",
        }
    }

    /// Turn this decision into the evidence a request carries.
    ///
    /// Identifiers and policy values only — see
    /// [`crate::privacy::ComplianceProvenance`] for why nothing from the
    /// account record belongs here.
    pub fn provenance(&self, session_id: Option<String>) -> crate::privacy::ComplianceProvenance {
        crate::privacy::ComplianceProvenance {
            session_id,
            capability: self.capability.as_str().to_owned(),
            authorization_id: self.authorization_id.clone(),
            override_acceptance_id: self.override_acceptance_id.clone(),
            policy_version: self.policy_version.clone(),
            decision: self.code().to_owned(),
        }
    }
}

/// The effective compliance state of one account.
///
/// What the renderer draws its badge from, and what the settings screen reads.
/// Carries no contract text — that is fetched separately, from the backend,
/// when it is actually going to be displayed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComplianceStatus {
    /// Whether product-level enforcement is on. `true` on a fresh install and
    /// after every migration.
    pub compliance_mode_enabled: bool,
    /// Set when enforcement is off, so the badge can say which flow turned it
    /// off without the renderer inferring it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub override_source: Option<AuthorizationSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_acceptance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_changed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_changed_by: Option<ActorRef>,
    /// Whether this account could enter the disable flow at all. Computed by
    /// the backend from verified identity and entitlement; the renderer uses it
    /// to decide whether to offer the button, never to decide the outcome.
    pub can_disable: bool,
    /// Why not, when `can_disable` is false. A sentence, already written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cannot_disable_reason: Option<String>,
    pub policy_version: String,
    pub contract_version_available: String,
    /// The session authorisation in force, if a session is running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_session: Option<ActiveSessionSummary>,
}

/// The compliance shape of the running session, for the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveSessionSummary {
    pub session_id: String,
    pub mode: InterviewMode,
    pub mode_label: String,
    pub source: AuthorizationSource,
    pub source_label: String,
    pub authorization_id: String,
    pub permissions: SessionPermissions,
}

impl From<&InterviewAuthorization> for ActiveSessionSummary {
    fn from(authorization: &InterviewAuthorization) -> Self {
        Self {
            session_id: authorization.session_id.clone(),
            mode: authorization.mode,
            mode_label: authorization.mode.label().to_owned(),
            source: authorization.authorization_source,
            source_label: authorization.authorization_source.label().to_owned(),
            authorization_id: authorization.authorization_id.clone(),
            permissions: authorization.permissions,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_absent_permission_field_denies_rather_than_permits() {
        // The case this protects against is an older or truncated record: a
        // record that cannot say "yes" must not be read as one.
        let permissions: SessionPermissions =
            serde_json::from_str("{}").expect("an empty object is a valid permission set");
        for capability in Capability::ALL {
            assert!(
                !permissions.allows(*capability),
                "{capability} must be denied when the record does not mention it"
            );
        }
    }

    #[test]
    fn a_mode_never_grants_recording() {
        // Recording is somebody else's voice or somebody else's screen. No mode
        // may imply consent to keep a copy of either.
        for permissions in [
            SessionPermissions::assistance_only(),
            SessionPermissions::training(),
            SessionPermissions::none(),
        ] {
            assert!(
                !permissions.claims_recording(),
                "a mode-derived permission set must not claim any recording source"
            );
        }
    }

    #[test]
    fn training_does_not_generate_answers() {
        // The whole invariant of Training Mode: the candidate answers, the
        // application listens.
        let training = SessionPermissions::training();
        assert!(!training.allows(Capability::LiveAnswer));
        assert!(!training.allows(Capability::CodingAnswer));
        assert!(training.allows(Capability::Transcription));
    }

    #[test]
    fn every_capability_round_trips_through_set_and_allows() {
        for capability in Capability::ALL {
            let mut permissions = SessionPermissions::none();
            permissions.set(*capability, true);
            assert!(
                permissions.allows(*capability),
                "{capability} set but not read"
            );
            let others = Capability::ALL
                .iter()
                .filter(|other| *other != capability)
                .filter(|other| !permissions.allows(**other))
                .count();
            assert_eq!(
                others,
                Capability::ALL.len() - 1,
                "{capability} must set exactly one bit"
            );
        }
    }

    #[test]
    fn a_renderer_cannot_ask_for_a_source_it_must_not_choose() {
        // External verification means a verification actually happened, and an
        // override means the backend confirmed a contract. Neither is something
        // a caller gets to assert.
        assert!(!AuthorizationSource::ExternalVerification.is_user_requestable());
        assert!(!AuthorizationSource::ComplianceOverride.is_user_requestable());
        assert!(!AuthorizationSource::AdminOnBehalf.is_user_requestable());
        assert!(AuthorizationSource::UserDeclaration.is_user_requestable());
        assert!(AuthorizationSource::Practice.is_user_requestable());
    }

    #[test]
    fn a_self_declaration_is_never_labelled_verified() {
        // Somebody glancing at their own screen mid-interview must not be able
        // to read "I ticked a box" as "the employer confirmed it".
        assert!(!AuthorizationSource::UserDeclaration
            .label()
            .to_lowercase()
            .contains("verif"));
        assert!(!AuthorizationSource::AdminOnBehalf
            .label()
            .to_lowercase()
            .contains("verif"));
        assert!(!AuthorizationSource::ComplianceOverride
            .label()
            .to_lowercase()
            .contains("verif"));
    }

    #[test]
    fn an_authorization_is_bound_to_one_session() {
        let authorization = InterviewAuthorization {
            authorization_id: "a-1".into(),
            session_id: "s-1".into(),
            subject: "user-1".into(),
            mode: InterviewMode::VerifiedAiLive,
            permissions: SessionPermissions::none(),
            authorization_source: AuthorizationSource::UserDeclaration,
            declared_by: ActorRef::user("user-1", None),
            declared_at: "2026-08-19T09:00:00Z".into(),
            employer_or_interviewer_permission_declared: true,
            assessment_rules_checked: true,
            participant_recording_consent_declared: false,
            note: None,
            policy_version: "2026-08-19.v1".into(),
            policy_hash_sha256: "0".repeat(64),
        };

        assert!(authorization.covers("s-1", "user-1"));
        assert!(
            !authorization.covers("s-2", "user-1"),
            "yesterday's permission must not cover today's interview"
        );
        assert!(
            !authorization.covers("s-1", "user-2"),
            "one person's declaration must not authorise another's session"
        );
    }

    #[test]
    fn generated_assistance_and_recording_are_distinct_families() {
        assert!(Capability::LiveAnswer.is_generated_assistance());
        assert!(Capability::CodingAnswer.is_generated_assistance());
        assert!(!Capability::Transcription.is_generated_assistance());

        assert!(Capability::RecordSystemAudio.is_recording());
        assert!(Capability::RecordScreen.is_recording());
        assert!(
            !Capability::ScreenAnalysis.is_recording(),
            "looking at a screen is not keeping a copy of it"
        );
    }

    #[test]
    fn every_gate_reason_has_a_sentence_and_none_of_them_leak() {
        let reasons = [
            GateReason::AllowedByMode(InterviewMode::Practice),
            GateReason::AllowedBySessionAuthorization,
            GateReason::AllowedByComplianceOverride,
            GateReason::FeatureDisabled,
            GateReason::EntitlementMissing,
            GateReason::PrivacySettingDenies,
            GateReason::NoSessionAuthorization,
            GateReason::NotInSessionAuthorization,
            GateReason::RestrictedLive,
            GateReason::TrainingModeActive,
            GateReason::HardGuardrail(HardGuardrail::NoAutomaticRecordingFromOverride),
            GateReason::NotSignedIn,
        ];
        for reason in reasons {
            let message = reason.message();
            assert!(!message.is_empty(), "{reason:?} needs a sentence");
            assert!(
                message.ends_with('.'),
                "{reason:?} should read as a sentence, not a token"
            );
        }
    }

    #[test]
    fn only_the_allow_reasons_report_themselves_as_allowing() {
        assert!(GateReason::AllowedBySessionAuthorization.is_allow());
        assert!(GateReason::AllowedByComplianceOverride.is_allow());
        assert!(GateReason::AllowedByMode(InterviewMode::Training).is_allow());
        assert!(!GateReason::RestrictedLive.is_allow());
        assert!(!GateReason::HardGuardrail(HardGuardrail::NoProctoringBypass).is_allow());
    }

    #[test]
    fn a_decision_serialises_flat_enough_for_the_renderer_to_branch_on() {
        let decision = GateDecision {
            capability: Capability::LiveAnswer,
            allowed: false,
            reason: GateReason::RestrictedLive,
            policy_version: "2026-08-19.v1".into(),
            authorization_id: None,
            override_acceptance_id: None,
        };
        let json = serde_json::to_value(&decision).expect("serialisable");
        assert_eq!(json["capability"], "live_answer");
        assert_eq!(json["allowed"], false);
        // Flattened, so the renderer branches on `code` without unwrapping a
        // nested object first.
        assert_eq!(json["code"], "restricted_live");
    }

    #[test]
    fn only_the_two_live_modes_are_real_interviews() {
        assert!(InterviewMode::VerifiedAiLive.is_real_interview());
        assert!(InterviewMode::RestrictedLive.is_real_interview());
        assert!(!InterviewMode::Practice.is_real_interview());
        assert!(!InterviewMode::Training.is_real_interview());
    }

    #[test]
    fn every_hard_guardrail_says_what_it_stopped() {
        for guardrail in HardGuardrail::ALL {
            assert!(!guardrail.message().is_empty(), "{guardrail:?} needs words");
            assert!(!guardrail.as_str().is_empty());
        }
    }
}
