//! Compliance audit events.
//!
//! What this records is *why a capability was permitted*, and nothing else. No
//! prompt, no transcript, no screenshot, no vault content, no API key. That
//! restriction is not politeness — an audit file that accumulates interview
//! content becomes the largest privacy liability in the product, and the
//! question it exists to answer ("under what authority did this run?") does not
//! need a single word of what was said.
//!
//! The events are append-only. Nothing in the application deletes one, and
//! `HardGuardrail::NoAuditHistoryDeletion` is the rule that says so.

use serde::{Deserialize, Serialize};

use super::model::{ActorRef, Capability, GateReason, InterviewMode};

/// The event names, matching the `compliance://` topics in the specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComplianceEventKind {
    ModeChanged,
    OverrideRequested,
    OverrideDenied,
    OverrideAccepted,
    OverrideRevoked,
    AuthorizationCreated,
    AuthorizationUsed,
    CapabilityDenied,
    /// A new session discarded what a previous one had recorded.
    ///
    /// Worth its own event because it is the evidence that a session's material
    /// could not have come from a session with different permissions. Without a
    /// record of the reset, "this answer was grounded in the candidate's own
    /// words" and "this answer was grounded in the *previous interview's* words"
    /// look identical afterwards.
    PreviousRunDiscarded,
}

impl ComplianceEventKind {
    pub const fn topic(self) -> &'static str {
        match self {
            Self::ModeChanged => "compliance://mode_changed",
            Self::OverrideRequested => "compliance://override_requested",
            Self::OverrideDenied => "compliance://override_denied",
            Self::OverrideAccepted => "compliance://override_accepted",
            Self::OverrideRevoked => "compliance://override_revoked",
            Self::AuthorizationCreated => "compliance://authorization_created",
            Self::AuthorizationUsed => "compliance://authorization_used",
            Self::CapabilityDenied => "compliance://capability_denied",
            Self::PreviousRunDiscarded => "compliance://previous_run_discarded",
        }
    }
}

/// One entry in the compliance history.
///
/// Every field is either an identifier, a policy value or a timestamp. There is
/// deliberately no free-text field a caller could fill with anything else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ComplianceEvent {
    pub event_id: String,
    pub at: String,
    pub kind: ComplianceEventKind,
    /// The account the event is about.
    pub subject: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<ActorRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acting_on_behalf_of: Option<String>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<InterviewMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability: Option<Capability>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed: Option<bool>,
    /// The structured reason. Serialises to the same tag the gate decision
    /// uses, so a log reader learns one vocabulary rather than two.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<GateReason>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_mode_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_mode_enabled: Option<bool>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract_hash_sha256: Option<String>,
    pub policy_version: String,
}

impl ComplianceEvent {
    /// The skeleton every event shares. Callers fill in what applies.
    pub fn new(kind: ComplianceEventKind, subject: impl Into<String>) -> Self {
        Self {
            event_id: crate::billing::client::new_uuid(),
            at: crate::ingest::training::now_rfc3339(),
            kind,
            subject: subject.into(),
            actor: None,
            acting_on_behalf_of: None,
            session_id: None,
            mode: None,
            capability: None,
            allowed: None,
            reason: None,
            previous_mode_enabled: None,
            new_mode_enabled: None,
            authorization_id: None,
            acceptance_id: None,
            contract_version: None,
            contract_hash_sha256: None,
            policy_version: super::contract::COMPLIANCE_POLICY_VERSION.to_owned(),
        }
    }

    #[must_use]
    pub fn with_actor(mut self, actor: ActorRef) -> Self {
        self.actor = Some(actor);
        self
    }

    #[must_use]
    pub fn on_behalf_of(mut self, subject: Option<String>) -> Self {
        self.acting_on_behalf_of = subject;
        self
    }

    #[must_use]
    pub fn with_session(mut self, session_id: impl Into<String>, mode: InterviewMode) -> Self {
        self.session_id = Some(session_id.into());
        self.mode = Some(mode);
        self
    }

    #[must_use]
    pub fn with_decision(
        mut self,
        capability: Capability,
        allowed: bool,
        reason: GateReason,
    ) -> Self {
        self.capability = Some(capability);
        self.allowed = Some(allowed);
        self.reason = Some(reason);
        self
    }

    #[must_use]
    pub const fn with_mode_change(mut self, previous: bool, next: bool) -> Self {
        self.previous_mode_enabled = Some(previous);
        self.new_mode_enabled = Some(next);
        self
    }

    #[must_use]
    pub fn with_authorization(mut self, authorization_id: impl Into<String>) -> Self {
        self.authorization_id = Some(authorization_id.into());
        self
    }

    #[must_use]
    pub fn with_acceptance(
        mut self,
        acceptance_id: impl Into<String>,
        contract_version: impl Into<String>,
        contract_hash: impl Into<String>,
    ) -> Self {
        self.acceptance_id = Some(acceptance_id.into());
        self.contract_version = Some(contract_version.into());
        self.contract_hash_sha256 = Some(contract_hash.into());
        self
    }

    #[must_use]
    pub fn with_reason(mut self, reason: GateReason) -> Self {
        self.reason = Some(reason);
        self
    }

    /// Write it to the log, in the shape the rest of the application uses.
    ///
    /// Every optional field prints `-` when it is absent, `allowed` included.
    /// It used to print `unwrap_or_default()`, so an event that carries no
    /// verdict at all — `authorization_created`, which records that an
    /// authorization now exists — logged `allowed=false`. Read back during an
    /// incident that is indistinguishable from a refusal, and it sent at least
    /// one investigation looking for a compliance block that never happened.
    pub fn trace(&self) {
        tracing::info!(
            target: "compliance",
            event = self.kind.topic(),
            capability = self.capability.map_or("-", Capability::as_str),
            allowed = allowed_field(self.allowed),
            mode = self.mode.map_or("-", InterviewMode::as_str),
            authorization = self.authorization_id.as_deref().unwrap_or("-"),
            acceptance = self.acceptance_id.as_deref().unwrap_or("-"),
            policy = %self.policy_version,
            "compliance decision"
        );
    }
}

/// How a verdict reads in the log: `true`, `false`, or `-` for "not a verdict".
const fn allowed_field(allowed: Option<bool>) -> &'static str {
    match allowed {
        Some(true) => "true",
        Some(false) => "false",
        None => "-",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compliance::model::{ActorType, HardGuardrail};

    #[test]
    fn an_event_carries_ids_and_policy_but_no_content_field() {
        // The structural guarantee: there is nowhere in this type to put a
        // transcript, because none of its fields is free text.
        let event = ComplianceEvent::new(ComplianceEventKind::CapabilityDenied, "user-1")
            .with_session("session-1", InterviewMode::RestrictedLive)
            .with_decision(Capability::LiveAnswer, false, GateReason::RestrictedLive);

        let json = serde_json::to_value(&event).expect("serialisable");
        let object = json.as_object().expect("an object");
        for key in object.keys() {
            assert!(
                !key.contains("text")
                    && !key.contains("prompt")
                    && !key.contains("transcript")
                    && !key.contains("content"),
                "{key} looks like a place interview content would end up"
            );
        }
        assert_eq!(json["capability"], "live_answer");
        assert_eq!(json["allowed"], false);
        assert_eq!(json["reason"]["code"], "restricted_live");
        assert_eq!(
            json["policy_version"],
            super::super::contract::COMPLIANCE_POLICY_VERSION
        );
    }

    #[test]
    fn every_event_kind_has_its_topic() {
        let kinds = [
            ComplianceEventKind::ModeChanged,
            ComplianceEventKind::OverrideRequested,
            ComplianceEventKind::OverrideDenied,
            ComplianceEventKind::OverrideAccepted,
            ComplianceEventKind::OverrideRevoked,
            ComplianceEventKind::AuthorizationCreated,
            ComplianceEventKind::AuthorizationUsed,
            ComplianceEventKind::CapabilityDenied,
        ];
        for kind in kinds {
            assert!(kind.topic().starts_with("compliance://"));
        }
    }

    #[test]
    fn two_events_do_not_share_an_identifier() {
        let first = ComplianceEvent::new(ComplianceEventKind::ModeChanged, "user-1");
        let second = ComplianceEvent::new(ComplianceEventKind::ModeChanged, "user-1");
        assert_ne!(first.event_id, second.event_id);
    }

    #[test]
    fn an_admin_event_names_both_identities() {
        let event = ComplianceEvent::new(ComplianceEventKind::OverrideAccepted, "user-1")
            .with_actor(ActorRef {
                subject: "admin-9".into(),
                email: None,
                actor_type: ActorType::Admin,
            })
            .on_behalf_of(Some("user-1".into()));

        assert_eq!(event.subject, "user-1");
        assert_eq!(event.actor.as_ref().expect("actor").subject, "admin-9");
        assert_eq!(event.acting_on_behalf_of.as_deref(), Some("user-1"));
    }

    #[test]
    fn a_guardrail_denial_names_the_guardrail() {
        let event = ComplianceEvent::new(ComplianceEventKind::CapabilityDenied, "user-1")
            .with_decision(
                Capability::RecordSystemAudio,
                false,
                GateReason::HardGuardrail(HardGuardrail::NoAutomaticRecordingFromOverride),
            );
        let json = serde_json::to_value(&event).expect("serialisable");
        assert_eq!(json["reason"]["code"], "hard_guardrail");
        assert_eq!(
            json["reason"]["detail"],
            "no_automatic_recording_from_override"
        );
    }

    #[test]
    fn an_event_with_no_verdict_does_not_log_one() {
        // `authorization_created` records that an authorization exists; it
        // decides nothing. Printing the default made it read `allowed=false`,
        // which is indistinguishable in a log from a refusal.
        assert_eq!(allowed_field(None), "-");
        assert_eq!(allowed_field(Some(true)), "true");
        assert_eq!(allowed_field(Some(false)), "false");

        let created = ComplianceEvent::new(ComplianceEventKind::AuthorizationCreated, "user-1");
        assert!(created.allowed.is_none(), "creation is not a verdict");
    }
}
