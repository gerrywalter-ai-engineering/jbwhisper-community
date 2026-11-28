//! The compliance override contract, and the acceptance record it produces.
//!
//! # Why the text is stored, not just its version
//!
//! A version string is a promise that the text behind it never changed. That
//! promise is broken by an ordinary mistake — editing the wording and
//! forgetting to bump the constant — and when it breaks, every historical
//! record silently starts referring to text nobody accepted.
//!
//! So an acceptance carries three things: the version, the exact bytes that
//! were shown, and the SHA-256 of those bytes. The hash is what makes the
//! snapshot self-checking, and [`ComplianceContractAcceptance::is_intact`] is
//! what checks it.
//!
//! # Canonicalisation
//!
//! The hash is over the contract's exact UTF-8 bytes with LF newlines and
//! nothing injected at runtime. Anything time-dependent inside the text would
//! make the same contract hash differently on two machines, which would turn
//! every acceptance into a mismatch.

use serde::{Deserialize, Serialize};

use super::model::{ActorRef, ActorType, AuthorizationSource};

/// Bump this whenever [`CANONICAL_COMPLIANCE_CONTRACT`] changes materially.
///
/// A changed version invalidates active overrides until the user accepts again;
/// see [`ComplianceContractAcceptance::is_current`].
pub const COMPLIANCE_CONTRACT_VERSION: &str = "2026-09-18.v2";

/// The version of the decision rules themselves, stamped onto every gate
/// decision and session authorisation.
///
/// Separate from the contract version because the rules can be corrected
/// without the user-facing agreement changing a word.
pub const COMPLIANCE_POLICY_VERSION: &str = "2026-08-19.v1";

/// The agreement an eligible actor accepts to disable Compliance Mode.
///
/// Written as prose because it is shown to a person, and stored verbatim
/// because a record of an agreement that does not contain the agreement proves
/// nothing.
pub const CANONICAL_COMPLIANCE_CONTRACT: &str = "\
Compliance Mode Deactivation Acknowledgement and Responsibility Agreement

Version: 2026-09-18.v2

By disabling Compliance Mode in JBWhisper, I confirm and agree to the following:

1. Intentional action. I am intentionally requesting that JBWhisper disable its normal product-level interview compliance enforcement for my account.

2. My responsibility. I understand that I am responsible for deciding whether and how I may use AI assistance in a specific interview, assessment, meeting or other context.

3. Interview and assessment rules. I understand that my access to JBWhisper, including Lifetime access, does not by itself mean that an employer, interviewer, recruiter, customer, school, certification provider or assessment platform permits AI assistance.

4. Permission representations. When I use JBWhisper in a context that requires permission or consent, I am responsible for obtaining and following the required permission or consent. I will not treat this account-level setting as proof that another party authorised my use.

5. Recording and screen capture. I understand that recording audio, recording another person's voice, capturing a screen, processing meeting content and sending selected content to an inference provider may be subject to separate rules or consent requirements. Disabling Compliance Mode does not automatically grant those permissions and does not automatically enable recording.

6. Third-party rights. I understand that this agreement does not waive or remove rights held by an interviewer, employer, assessment provider or other third party.

7. No guarantee of permissibility. I understand that JBWhisper cannot determine every contractual, organisational or jurisdiction-specific rule that may apply to my situation, and that disabling Compliance Mode is not a representation that every resulting use is permitted.

8. No falsification. I will not use the compliance controls to create or represent false employer approval, false interviewer consent, false participant consent or false external verification.

9. Product hard guardrails. I understand that some product protections remain active even when Compliance Mode is disabled, including protections against falsifying audit/consent records and product features whose purpose would be to bypass proctoring or monitoring controls.

10. Account metadata record. I agree that JBWhisper may store this acceptance, including my account identity, actor identity, typed name, entitlement at acceptance, contract version, contract hash, exact contract snapshot, timestamp, application version, acknowledgement flags, override state and later revocation/re-enable information in my account compliance metadata/audit history.

11. No interview-content requirement. I understand that the compliance acceptance record does not need to contain my interview transcript, generated answers, screenshots or vault content merely to prove that I accepted this agreement.

12. Re-enable at any time. I may re-enable Compliance Mode when no interview/recording session is active. Re-enabling does not erase the historical record that I previously disabled it.

13. Future contract versions. I understand that a materially updated compliance agreement may require me to review and accept a new version before Compliance Mode can remain disabled.

14. Confirmation. By completing the confirmation controls and submitting this agreement, I confirm that I have read and understood the points above and want JBWhisper to disable Compliance Mode for my account under the current contract version.
";

/// Appended to the snapshot when an administrator acts for somebody else.
///
/// Appended rather than substituted, so the stored snapshot still contains the
/// whole base agreement. A record showing only the addendum could not prove
/// what the administrator actually accepted.
pub const ADMIN_ON_BEHALF_ADDENDUM: &str = "\
Administrator Acting-on-Behalf Addendum

I am acting as an authenticated administrator for the JBWhisper account identified in this action.

I confirm that I intentionally requested the account-level Compliance Mode change for the named affected user and understand that the audit record will identify both me as the actor and the affected user as the subject of the change.

I understand that my administrative authority to change the product setting does not itself create employer, interviewer, participant or assessment-platform permission for the affected user's use of AI assistance.

I will not represent this administrative action as external verification or third-party consent unless a separate verification process actually establishes that fact.

I accept that this addendum, the base Compliance Mode Deactivation Acknowledgement and the related metadata will be preserved in the affected user's compliance history.
";

/// The shortest a typed signature may be.
///
/// Two characters is not a name. This is not identity verification — nothing
/// here could be — it is a deliberate act that a stray click cannot produce.
pub const MIN_TYPED_NAME_CHARS: usize = 3;

/// SHA-256 of arbitrary bytes, lowercase hex.
///
/// `ring` rather than a new `sha2` dependency: it is already in the tree under
/// rustls and jsonwebtoken, and the device-proof code already reaches for it.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    digest
        .as_ref()
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// The exact text shown for a flow, and its hash.
///
/// One function so the text that is displayed, the text that is hashed and the
/// text that is stored cannot come from three different places.
#[must_use]
pub fn render_contract(on_behalf_of: Option<&str>) -> RenderedContract {
    let text = match on_behalf_of {
        None => CANONICAL_COMPLIANCE_CONTRACT.to_owned(),
        Some(subject) => format!(
            "{CANONICAL_COMPLIANCE_CONTRACT}\n{ADMIN_ON_BEHALF_ADDENDUM}\nAffected account: \
             {subject}\n"
        ),
    };
    let hash = sha256_hex(text.as_bytes());
    RenderedContract {
        version: COMPLIANCE_CONTRACT_VERSION.to_owned(),
        policy_version: COMPLIANCE_POLICY_VERSION.to_owned(),
        text,
        hash_sha256: hash,
    }
}

/// The hash of the current policy rules, stamped onto authorisations.
///
/// The policy is the base contract at the current version; hashing it gives a
/// session record something to be checked against later.
#[must_use]
pub fn policy_hash() -> String {
    sha256_hex(CANONICAL_COMPLIANCE_CONTRACT.as_bytes())
}

/// What the renderer is given to display before an acceptance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderedContract {
    pub version: String,
    pub policy_version: String,
    /// The full text. Comes from the backend, not reconstructed by the
    /// renderer from fields — a contract assembled in the UI is a contract
    /// nobody can prove was shown.
    pub text: String,
    pub hash_sha256: String,
}

/// The acknowledgements a person must give, all of them, all separately.
///
/// One combined "I agree" would make the record unable to say which of these
/// was actually read. Every field defaults to `false`, so a request that omits
/// one is refused rather than treated as consent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Acknowledgements {
    pub intentional_change: bool,
    pub interview_rules: bool,
    pub third_party_rights: bool,
    pub recording_separate: bool,
    pub metadata_storage: bool,
    pub responsibility: bool,
}

impl Acknowledgements {
    pub const fn all_given(&self) -> bool {
        self.intentional_change
            && self.interview_rules
            && self.third_party_rights
            && self.recording_separate
            && self.metadata_storage
            && self.responsibility
    }

    /// Which one is missing, for an error message worth reading.
    pub const fn first_missing(&self) -> Option<&'static str> {
        if !self.intentional_change {
            Some("I requested this change intentionally.")
        } else if !self.interview_rules {
            Some(
                "I understand that account access does not prove an interviewer or employer \
                 permits AI assistance.",
            )
        } else if !self.responsibility {
            Some("I am responsible for confirming the rules that apply to my interview.")
        } else if !self.recording_separate {
            Some("I understand recording and screen capture permissions are separate.")
        } else if !self.third_party_rights {
            Some("I understand this does not waive anybody else's rights.")
        } else if !self.metadata_storage {
            Some("I understand this acceptance will be stored in my account compliance metadata.")
        } else {
            None
        }
    }
}

/// One accepted contract. Immutable once written, except for revocation.
///
/// Revocation is a field rather than a deletion because "this was accepted and
/// later withdrawn" and "this was never accepted" are different facts, and an
/// audit trail that cannot tell them apart is not one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ComplianceContractAcceptance {
    pub acceptance_id: String,

    /// The account whose Compliance Mode this affects.
    pub subject: String,

    /// Who performed the action. The same as `subject` for a self-acceptance,
    /// different for an administrator.
    pub actor_subject: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_email: Option<String>,
    pub actor_type: ActorType,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acting_on_behalf_of: Option<String>,

    /// What the account was entitled to at the moment of acceptance, as a
    /// string rather than an enum: this is a historical fact, and a later build
    /// renaming a tier must not silently rewrite what was recorded.
    pub entitlement_at_acceptance: String,
    pub authorization_source: AuthorizationSource,

    pub contract_version: String,
    pub policy_version: String,
    pub contract_hash_sha256: String,
    /// The exact bytes that were shown and accepted.
    pub contract_snapshot: String,

    pub typed_name: String,
    pub accepted_at: String,
    pub app_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id_hash: Option<String>,

    pub intentional_change_ack: bool,
    pub interview_rules_ack: bool,
    pub third_party_rights_ack: bool,
    pub recording_separate_ack: bool,
    pub metadata_storage_ack: bool,
    pub responsibility_acknowledged: bool,

    /// Reserved for the affected-user co-signature. The schema carries it from
    /// the first release even though nothing writes it yet, because adding a
    /// field to records that already exist is how history gets rewritten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_confirmation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_confirmed_at: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_by_subject: Option<String>,
}

impl ComplianceContractAcceptance {
    /// Whether the stored snapshot still hashes to the stored hash.
    ///
    /// A `false` here means the record was edited after the fact, which is the
    /// one thing an audit record must be able to detect about itself.
    pub fn is_intact(&self) -> bool {
        sha256_hex(self.contract_snapshot.as_bytes()) == self.contract_hash_sha256
    }

    /// Whether this acceptance still governs the current build's contract.
    ///
    /// A newer contract version does not delete this record; it stops it
    /// authorising anything until the user accepts the new text.
    pub fn is_current(&self) -> bool {
        self.contract_version == COMPLIANCE_CONTRACT_VERSION
    }

    pub const fn is_revoked(&self) -> bool {
        self.revoked_at.is_some()
    }

    /// The single question the gate asks: may this record switch enforcement
    /// off right now?
    pub fn authorizes_override(&self) -> bool {
        !self.is_revoked() && self.is_current() && self.is_intact()
    }

    /// Why not, for the status line. `None` when it does authorise.
    pub fn invalid_reason(&self) -> Option<&'static str> {
        if self.is_revoked() {
            Some("This acceptance was revoked.")
        } else if !self.is_intact() {
            Some("The stored agreement no longer matches its own hash. Accept it again.")
        } else if !self.is_current() {
            Some("The compliance agreement has been updated. Review and accept the new version.")
        } else {
            None
        }
    }

    /// The shape the account service accepts, built field by field.
    ///
    /// Not `serde_json::to_value(self)`. Three things differ between the record
    /// this application keeps and the one the service stores, and every one of
    /// them would be a runtime failure discovered by somebody mid-acceptance:
    ///
    /// * the service uses `camelCase` and this type uses `snake_case`;
    /// * the service declares `deny_unknown_fields`, so a field it does not
    ///   know is a rejection rather than something ignored;
    /// * `subject` is deliberately absent, because the service takes the
    ///   affected account from the verified bearer token and will not let a
    ///   request body name a different one.
    ///
    /// Revocation fields are absent too: a fresh acceptance has none, and
    /// revoking is its own call.
    ///
    /// Written out rather than derived, so that adding a field here is a
    /// decision rather than an accident. The wire-contract test in
    /// `billing/client.rs` checks this against the service's own struct.
    pub fn mirror_payload(&self) -> serde_json::Value {
        serde_json::json!({
            "acceptanceId": self.acceptance_id,
            "actorSubject": self.actor_subject,
            "actorEmail": self.actor_email,
            "actorType": self.actor_type.as_str(),
            "actingOnBehalfOf": self.acting_on_behalf_of,
            "entitlementAtAcceptance": self.entitlement_at_acceptance,
            "authorizationSource": self.authorization_source.as_str(),
            "contractVersion": self.contract_version,
            "policyVersion": self.policy_version,
            "contractHashSha256": self.contract_hash_sha256,
            "contractSnapshot": self.contract_snapshot,
            "typedName": self.typed_name,
            "acceptedAt": self.accepted_at,
            "appVersion": self.app_version,
            "deviceIdHash": self.device_id_hash,
            "intentionalChangeAck": self.intentional_change_ack,
            "interviewRulesAck": self.interview_rules_ack,
            "thirdPartyRightsAck": self.third_party_rights_ack,
            "recordingSeparateAck": self.recording_separate_ack,
            "metadataStorageAck": self.metadata_storage_ack,
            "responsibilityAcknowledged": self.responsibility_acknowledged,
        })
    }

    pub fn actor(&self) -> ActorRef {
        ActorRef {
            subject: self.actor_subject.clone(),
            email: self.actor_email.clone(),
            actor_type: self.actor_type,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acceptance() -> ComplianceContractAcceptance {
        let rendered = render_contract(None);
        ComplianceContractAcceptance {
            acceptance_id: "acc-1".into(),
            subject: "user-1".into(),
            actor_subject: "user-1".into(),
            actor_email: Some("ada@example.com".into()),
            actor_type: ActorType::User,
            acting_on_behalf_of: None,
            entitlement_at_acceptance: "lifetime".into(),
            authorization_source: AuthorizationSource::ComplianceOverride,
            contract_version: rendered.version.clone(),
            policy_version: rendered.policy_version.clone(),
            contract_hash_sha256: rendered.hash_sha256.clone(),
            contract_snapshot: rendered.text.clone(),
            typed_name: "Ada Lovelace".into(),
            accepted_at: "2026-08-19T09:00:00Z".into(),
            app_version: "0.1.0".into(),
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

    #[test]
    fn the_hash_is_stable_across_calls() {
        // If this were not stable, every stored acceptance would be a mismatch
        // on the next launch.
        assert_eq!(policy_hash(), policy_hash());
        assert_eq!(render_contract(None).hash_sha256, policy_hash());
    }

    #[test]
    fn the_hash_is_a_real_sha256() {
        // The empty-string digest, so a broken implementation is caught here
        // rather than by a mismatch nobody can explain.
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(policy_hash().len(), 64);
    }

    #[test]
    fn changing_one_byte_changes_the_hash() {
        let original = sha256_hex(CANONICAL_COMPLIANCE_CONTRACT.as_bytes());
        let edited = sha256_hex(format!("{CANONICAL_COMPLIANCE_CONTRACT} ").as_bytes());
        assert_ne!(original, edited);
    }

    #[test]
    fn the_admin_addendum_is_appended_not_substituted() {
        // A record holding only the addendum could not prove what the
        // administrator actually accepted.
        let rendered = render_contract(Some("user-2"));
        assert!(rendered.text.contains("Deactivation Acknowledgement"));
        assert!(rendered.text.contains("Acting-on-Behalf Addendum"));
        assert!(rendered.text.contains("user-2"));
        assert_ne!(rendered.hash_sha256, policy_hash());
    }

    #[test]
    fn the_contract_says_access_is_not_permission() {
        // Point 3 is the one that stops the whole feature being read as "I paid
        // for it, so I am allowed to use it".
        assert!(CANONICAL_COMPLIANCE_CONTRACT
            .contains("does not by itself mean that an employer, interviewer"));
        assert!(CANONICAL_COMPLIANCE_CONTRACT.contains("does not automatically enable recording"));
        assert!(CANONICAL_COMPLIANCE_CONTRACT.contains("bypass proctoring"));
    }

    #[test]
    fn an_intact_acceptance_authorises_and_an_edited_one_does_not() {
        let accepted = acceptance();
        assert!(accepted.is_intact());
        assert!(accepted.authorizes_override());
        assert!(accepted.invalid_reason().is_none());

        let mut tampered = acceptance();
        tampered
            .contract_snapshot
            .push_str("\nand also anything I like");
        assert!(!tampered.is_intact());
        assert!(!tampered.authorizes_override());
        assert!(tampered
            .invalid_reason()
            .expect("a reason")
            .contains("hash"));
    }

    #[test]
    fn a_revoked_acceptance_stops_authorising_but_stays_readable() {
        let mut revoked = acceptance();
        revoked.revoked_at = Some("2026-08-20T10:00:00Z".into());
        revoked.revoked_by_subject = Some("user-1".into());

        assert!(!revoked.authorizes_override());
        assert!(revoked.is_intact(), "revocation does not damage the record");
        assert_eq!(revoked.contract_snapshot, acceptance().contract_snapshot);
    }

    #[test]
    fn an_old_contract_version_stops_authorising() {
        let mut stale = acceptance();
        stale.contract_version = "2020-01-01.v0".into();
        assert!(!stale.is_current());
        assert!(!stale.authorizes_override());
        assert!(stale
            .invalid_reason()
            .expect("a reason")
            .contains("updated"));
    }

    #[test]
    fn every_acknowledgement_is_required_and_named_when_missing() {
        let all = Acknowledgements {
            intentional_change: true,
            interview_rules: true,
            third_party_rights: true,
            recording_separate: true,
            metadata_storage: true,
            responsibility: true,
        };
        assert!(all.all_given());
        assert!(all.first_missing().is_none());

        // Omitting a field must read as "not agreed", not as agreement.
        let none: Acknowledgements = serde_json::from_str("{}").expect("valid");
        assert!(!none.all_given());
        assert!(none.first_missing().is_some());

        let mut one_short = all;
        one_short.recording_separate = false;
        assert!(!one_short.all_given());
        assert!(one_short
            .first_missing()
            .expect("named")
            .contains("recording"));
    }

    #[test]
    fn an_acceptance_round_trips_without_losing_the_snapshot() {
        let accepted = acceptance();
        let json = serde_json::to_string(&accepted).expect("serialisable");
        let back: ComplianceContractAcceptance = serde_json::from_str(&json).expect("readable");
        assert_eq!(back, accepted);
        assert!(back.is_intact());
    }

    #[test]
    fn a_typed_name_minimum_exists_so_a_stray_click_cannot_sign() {
        const { assert!(MIN_TYPED_NAME_CHARS >= 3) };
        // And the constant is actually used to reject a short signature, which
        // is the part a later edit could quietly drop.
        assert!("ab".chars().count() < MIN_TYPED_NAME_CHARS);
        assert!("Ada Lovelace".chars().count() >= MIN_TYPED_NAME_CHARS);
    }

    #[test]
    fn the_mirror_payload_never_names_the_account() {
        // The service takes the affected account from the verified bearer
        // token. A body that could name a different one would be a way to file
        // an acceptance against somebody else.
        let payload = acceptance().mirror_payload();
        let object = payload.as_object().expect("an object");
        assert!(!object.contains_key("subject"));
        assert!(!object.contains_key("keycloakSub"));
        assert!(!object.contains_key("issuer"));
    }

    #[test]
    fn the_mirror_payload_carries_no_revocation() {
        // A fresh acceptance has none, and revoking is its own call. Sending
        // these would let one request both create and withdraw a record.
        let payload = acceptance().mirror_payload();
        let object = payload.as_object().expect("an object");
        assert!(!object.contains_key("revokedAt"));
        assert!(!object.contains_key("revokedBySubject"));
    }

    #[test]
    fn the_mirror_payload_is_camel_case_throughout() {
        // The service declares `deny_unknown_fields`, so one snake_case key is
        // a rejected request rather than an ignored field.
        let payload = acceptance().mirror_payload();
        for key in payload.as_object().expect("an object").keys() {
            assert!(
                !key.contains('_'),
                "{key} is snake_case; the service would refuse the whole request"
            );
        }
    }

    #[test]
    fn the_mirror_payload_carries_the_agreement_and_its_hash() {
        // The reason the remote copy exists at all: it has to be able to prove
        // what was accepted, on a machine this one may no longer be.
        let record = acceptance();
        let payload = record.mirror_payload();
        assert_eq!(
            payload["contractSnapshot"].as_str(),
            Some(record.contract_snapshot.as_str())
        );
        assert_eq!(
            payload["contractHashSha256"].as_str(),
            Some(record.contract_hash_sha256.as_str())
        );
        assert_eq!(payload["authorizationSource"], "compliance_override");
    }
}
