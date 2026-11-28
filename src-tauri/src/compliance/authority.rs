//! Who may switch compliance enforcement off, and what happens when they do.
//!
//! # Eligibility is resolved here, never received
//!
//! Every input to the decision is read from something the backend verified
//! itself: the signed-in subject from the session, the admin role from the
//! last verified ID token, the entitlement from the billing service. The
//! request from the renderer carries acknowledgements and a typed name — things
//! only a person can supply — and nothing else that matters. A request claiming
//! `lifetime: true` would be describing a field this module does not read.
//!
//! # Persist first, switch second
//!
//! The ordering in `COMPLIANCE_GATE.md` §6 is not stylistic. If the mode were
//! switched first and the record written afterwards, a failure between the two
//! would leave enforcement off with nothing saying why or on whose authority —
//! which is precisely the state the audit trail exists to make impossible. So
//! the acceptance is written, the id comes back, and only then does the mode
//! change. A persistence failure leaves enforcement on.

use std::sync::Arc;

use tauri::{AppHandle, Manager as _};

use crate::auth::AuthSession;
use crate::billing::{Billing, Tier};
use crate::error::{AppError, Result};
use crate::state::AppState;

use super::audit::{ComplianceEvent, ComplianceEventKind};
use super::contract::{
    render_contract, Acknowledgements, ComplianceContractAcceptance, RenderedContract,
    COMPLIANCE_CONTRACT_VERSION, COMPLIANCE_POLICY_VERSION, MIN_TYPED_NAME_CHARS,
};
use super::model::{ActorRef, ActorType, AuthorizationSource, ComplianceStatus, HardGuardrail};
use super::store::ComplianceStore;

/// The Keycloak role that may act on other accounts.
///
/// A realm that grants nobody this role has no administrators, and the
/// admin-on-behalf flow reaches nobody. That is the correct state for a realm
/// that has not been configured for it — the alternative, inferring
/// administrative authority from something else, is how an ordinary account
/// ends up able to change somebody else's settings.
pub const ADMIN_ROLE: &str = "sb-compliance-admin";

/// What a caller submits to disable enforcement.
///
/// Note what is absent: no plan, no role, no entitlement, no subject. Those are
/// authorities, and an authority supplied by the party it authorises is not
/// one. The two fields here are the two things the backend genuinely cannot
/// know — whether the person read the agreement, and what they typed.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComplianceAcceptanceRequest {
    #[serde(default)]
    pub acknowledgements: Acknowledgements,
    #[serde(default)]
    pub typed_name: String,
    /// The hash the renderer displayed, so a stale screen cannot accept a
    /// contract that has changed underneath it.
    #[serde(default)]
    pub contract_hash_sha256: String,
}

/// The compliance account authority.
///
/// Holds no state of its own: the store is on disk, the mode cache is in
/// configuration, and identity and entitlement belong to their own modules.
/// That is deliberate — a fourth copy of "is this person Lifetime" is a fourth
/// thing that can be stale.
#[derive(Debug, Clone)]
pub struct ComplianceAuthority {
    store: ComplianceStore,
}

impl ComplianceAuthority {
    pub fn new(store: ComplianceStore) -> Self {
        Self { store }
    }

    pub const fn store(&self) -> &ComplianceStore {
        &self.store
    }

    /// The contract to display, for a self-acceptance or an on-behalf one.
    pub fn contract(on_behalf_of: Option<&str>) -> RenderedContract {
        render_contract(on_behalf_of)
    }

    /// Who is asking, resolved from verified state only.
    async fn actor(auth: &AuthSession) -> Result<ActorRef> {
        let subject = auth.subject().await.ok_or(AppError::NotSignedIn)?;
        let email = auth.email().await;
        let actor_type = if auth.has_role(ADMIN_ROLE).await {
            ActorType::Admin
        } else {
            ActorType::User
        };
        Ok(ActorRef {
            subject,
            email,
            actor_type,
        })
    }

    /// Whether this actor may disable enforcement for this subject.
    ///
    /// Resolves the three inputs from verified state and hands them to
    /// [`Self::decide_eligibility`]. The split is what makes the rule itself
    /// testable without a running application: this half reads, that half
    /// decides, and only the deciding half has anything worth getting wrong.
    pub async fn eligibility(
        auth: &AuthSession,
        billing: &Billing,
        affected_subject: &str,
    ) -> Result<AuthorizationSource> {
        let actor = Self::actor(auth).await?;
        let tier = billing.verified_tier().await;
        Self::decide_eligibility(&actor, affected_subject, tier)
    }

    /// The rule, with nothing to read.
    ///
    /// Returns the source the resulting acceptance would carry, so the caller
    /// cannot choose it. An administrator acting on another account produces
    /// `AdminOnBehalf`; anything else a person may legitimately do produces
    /// `ComplianceOverride`. `ExternalVerification` is not reachable from here
    /// at all, which is the point — an override is somebody accepting
    /// responsibility, never evidence that a third party approved anything.
    pub fn decide_eligibility(
        actor: &ActorRef,
        affected_subject: &str,
        verified_tier: Option<Tier>,
    ) -> Result<AuthorizationSource> {
        let acting_on_self = actor.subject == affected_subject;

        if actor.actor_type == ActorType::Admin {
            return Ok(if acting_on_self {
                AuthorizationSource::ComplianceOverride
            } else {
                AuthorizationSource::AdminOnBehalf
            });
        }

        if !acting_on_self {
            // Not an error about entitlement. Somebody who is not an
            // administrator has no route to another account at all, and saying
            // "you need Lifetime" here would suggest that buying one would
            // help.
            return Err(AppError::validation(
                "Only an authorised administrator can change Compliance Mode for another account.",
            ));
        }

        match verified_tier {
            Some(Tier::Lifetime) => Ok(AuthorizationSource::ComplianceOverride),
            // Everything else lands here, and deliberately gets one sentence:
            // pay-as-you-go, a trial, an expired account, an install whose
            // billing service was never configured, and one whose entitlement
            // could not be fetched. None of them is Lifetime, and spelling out
            // which is which would tell somebody how to look like one.
            _ => Err(AppError::validation(
                "Compliance Mode can only be disabled by an authorised administrator or an \
                 eligible Lifetime account.",
            )),
        }
    }

    /// Everything about a request that can be judged without touching disk or
    /// network.
    ///
    /// Separated for the same reason as the eligibility rule: these are the
    /// refusals that must hold every time, and a test for them should not need
    /// an application to be running.
    pub fn validate_request(
        request: &ComplianceAcceptanceRequest,
        expected_hash: &str,
    ) -> Result<String> {
        if let Some(missing) = request.acknowledgements.first_missing() {
            return Err(AppError::validation(format!(
                "This acknowledgement is required: {missing}"
            )));
        }

        let typed_name = request.typed_name.trim();
        if typed_name.chars().count() < MIN_TYPED_NAME_CHARS {
            return Err(AppError::validation(
                "Type your account or legal name to confirm.",
            ));
        }

        // An empty hash means a caller that never displayed a contract, which
        // the flow does not support: the agreement has to have been shown.
        if request.contract_hash_sha256.is_empty() {
            return Err(AppError::validation(
                "The agreement was not displayed, so it cannot be accepted.",
            ));
        }
        if request.contract_hash_sha256 != expected_hash {
            return Err(AppError::validation(
                "The agreement changed while it was open. Review the current version and accept \
                 it again.",
            ));
        }

        Ok(typed_name.to_owned())
    }

    /// The account's current compliance state, as the UI should show it.
    pub async fn status(
        app: &AppHandle,
        affected_subject: Option<&str>,
    ) -> Result<ComplianceStatus> {
        let state = app.state::<AppState>();
        let auth = &state.auth;
        let subject = match affected_subject {
            Some(subject) => subject.to_owned(),
            None => auth.subject().await.unwrap_or_default(),
        };

        let config = state.config().await;
        let cached = config.compliance_for(Some(&subject));

        // The store is the record; the configuration cache is a convenience.
        // Where they disagree the store wins, because it holds the thing that
        // was actually agreed to.
        let history = state.compliance.store().load(&subject)?;
        let active = history.active_acceptance();
        let enabled = active.is_none() || cached.mode_enabled;

        let (can_disable, cannot_disable_reason) =
            match Self::eligibility(auth, &state.billing, &subject).await {
                Ok(_) => (true, None),
                Err(error) => (false, Some(error.to_string())),
            };

        Ok(ComplianceStatus {
            compliance_mode_enabled: enabled,
            override_source: (!enabled)
                .then(|| active.map(|acceptance| acceptance.authorization_source))
                .flatten(),
            active_acceptance_id: active.map(|acceptance| acceptance.acceptance_id.clone()),
            contract_version: active.map(|acceptance| acceptance.contract_version.clone()),
            last_changed_at: cached.last_changed_at.clone(),
            last_changed_by: cached
                .last_changed_by_subject
                .clone()
                .map(|subject| ActorRef {
                    subject,
                    email: None,
                    actor_type: ActorType::User,
                }),
            can_disable,
            cannot_disable_reason,
            policy_version: COMPLIANCE_POLICY_VERSION.to_owned(),
            contract_version_available: COMPLIANCE_CONTRACT_VERSION.to_owned(),
            active_session: state.compliance_session().await.as_ref().map(Into::into),
        })
    }

    /// Refuse a mode change while anything is running.
    ///
    /// `HardGuardrail::NoMidSessionSilentModeChange`. An interview that starts
    /// under one set of rules and finishes under another has no clean audit
    /// boundary, and nobody watching the screen would see the moment it moved.
    pub async fn require_nothing_running(app: &AppHandle) -> Result<()> {
        let state = app.state::<AppState>();
        let running = state.conversation.is_running().await
            || state.transcription.is_running().await
            || state.training.is_active()
            || state.recorder.is_recording().await;
        if running {
            return Err(AppError::validation(
                HardGuardrail::NoMidSessionSilentModeChange.message(),
            ));
        }
        Ok(())
    }

    /// Accept the contract and switch enforcement off.
    ///
    /// The whole flow, in the order `COMPLIANCE_GATE.md` §6 specifies. Every
    /// step before the persist is a refusal point; nothing is partially
    /// applied.
    pub async fn accept_override(
        app: &AppHandle,
        affected_subject: Option<String>,
        request: &ComplianceAcceptanceRequest,
    ) -> Result<ComplianceStatus> {
        let state = app.state::<AppState>();
        let actor = Self::actor(&state.auth).await?;
        let subject = affected_subject.unwrap_or_else(|| actor.subject.clone());

        state.compliance.store().append_event(
            &ComplianceEvent::new(ComplianceEventKind::OverrideRequested, subject.clone())
                .with_actor(actor.clone()),
        );

        let outcome = Self::accept_override_inner(app, &actor, &subject, request).await;
        if let Err(error) = &outcome {
            state.compliance.store().append_event(
                &ComplianceEvent::new(ComplianceEventKind::OverrideDenied, subject.clone())
                    .with_actor(actor.clone()),
            );
            tracing::info!(target: "compliance", %error, "a compliance override was refused");
        }
        outcome
    }

    async fn accept_override_inner(
        app: &AppHandle,
        actor: &ActorRef,
        subject: &str,
        request: &ComplianceAcceptanceRequest,
    ) -> Result<ComplianceStatus> {
        let state = app.state::<AppState>();

        // 1. Eligibility, from verified state. Also settles the source, so the
        //    caller cannot name one.
        let source = Self::eligibility(&state.auth, &state.billing, subject).await?;
        let on_behalf = (source == AuthorizationSource::AdminOnBehalf).then(|| subject.to_owned());

        // 2. Nothing running.
        Self::require_nothing_running(app).await?;

        // 3-5. The contract is rendered here rather than taken from the
        //      request, and the hash the renderer displayed has to match it —
        //      otherwise the screen was stale and the person agreed to text
        //      this build no longer serves. Acknowledgements and the typed
        //      signature are checked against that same rendering.
        let rendered = render_contract(on_behalf.as_deref());
        let typed_name = Self::validate_request(request, &rendered.hash_sha256)?;

        // 6. Somewhere to write it. An override that cannot be recorded must
        //    not happen at all.
        if !state.compliance.store().is_writable() {
            return Err(AppError::internal(
                "the compliance record could not be written, so nothing was changed",
            ));
        }

        let acknowledgements = request.acknowledgements;
        let acceptance = ComplianceContractAcceptance {
            acceptance_id: crate::billing::client::new_uuid(),
            subject: subject.to_owned(),
            actor_subject: actor.subject.clone(),
            actor_email: actor.email.clone(),
            actor_type: actor.actor_type,
            acting_on_behalf_of: on_behalf.clone(),
            entitlement_at_acceptance: state.billing.entitlement_label().await,
            authorization_source: source,
            contract_version: rendered.version.clone(),
            policy_version: rendered.policy_version.clone(),
            contract_hash_sha256: rendered.hash_sha256.clone(),
            contract_snapshot: rendered.text.clone(),
            typed_name,
            accepted_at: crate::ingest::training::now_rfc3339(),
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            device_id_hash: None,
            intentional_change_ack: acknowledgements.intentional_change,
            interview_rules_ack: acknowledgements.interview_rules,
            third_party_rights_ack: acknowledgements.third_party_rights,
            recording_separate_ack: acknowledgements.recording_separate,
            metadata_storage_ack: acknowledgements.metadata_storage,
            responsibility_acknowledged: acknowledgements.responsibility,
            user_confirmation_id: None,
            user_confirmed_at: None,
            revoked_at: None,
            revoked_by_subject: None,
        };

        // 7. Persist, and only then switch. A failure here leaves enforcement
        //    on, which is the whole reason the order is this way round.
        let stored = state.compliance.store().append_acceptance(acceptance)?;

        state
            .update_config(|config| {
                let mut compliance = config.compliance_for(Some(subject));
                compliance.mode_enabled = false;
                compliance.active_acceptance_id = Some(stored.acceptance_id.clone());
                compliance.contract_version = Some(stored.contract_version.clone());
                compliance.contract_hash_sha256 = Some(stored.contract_hash_sha256.clone());
                compliance.last_verified_at = Some(stored.accepted_at.clone());
                compliance.last_changed_at = Some(stored.accepted_at.clone());
                compliance.last_changed_by_subject = Some(stored.actor_subject.clone());
                config.set_compliance_for(subject, compliance);
            })
            .await?;

        let event = ComplianceEvent::new(ComplianceEventKind::OverrideAccepted, subject)
            .with_actor(actor.clone())
            .on_behalf_of(on_behalf)
            .with_acceptance(
                &stored.acceptance_id,
                &stored.contract_version,
                &stored.contract_hash_sha256,
            )
            .with_mode_change(true, false);
        event.trace();
        state.compliance.store().append_event(&event);

        // Last, and best effort. An acceptance is a statement about an account,
        // and an account outlives any installation — so it is copied to the
        // account metadata domain, where it can still be read after this
        // machine is gone.
        //
        // Copied rather than moved. The local history is what the gate reads,
        // because a compliance decision that needed a network round trip would
        // fail closed during an outage, mid-interview, for somebody whose
        // entitlement is fine.
        //
        // A failure here does not undo the override. The person completed it
        // and the record exists; refusing after the fact because a server they
        // do not control was unreachable would be the wrong half to sacrifice.
        state
            .billing
            .mirror_compliance_acceptance(
                crate::billing::Caller {
                    app,
                    auth: &state.auth,
                },
                &stored.mirror_payload(),
            )
            .await;

        Self::status(app, Some(subject)).await
    }

    /// Turn enforcement back on, revoking the acceptance that switched it off.
    ///
    /// Easier than disabling, on purpose. The history is not touched: the
    /// record stays, marked revoked, because "accepted and later withdrawn" is
    /// a fact somebody may later need.
    pub async fn revoke_override(
        app: &AppHandle,
        affected_subject: Option<String>,
    ) -> Result<ComplianceStatus> {
        let state = app.state::<AppState>();
        let actor = Self::actor(&state.auth).await?;
        let subject = affected_subject.unwrap_or_else(|| actor.subject.clone());

        if subject != actor.subject && actor.actor_type != ActorType::Admin {
            return Err(AppError::validation(
                "Only an authorised administrator can change Compliance Mode for another account.",
            ));
        }

        Self::require_nothing_running(app).await?;

        let history = state.compliance.store().load(&subject)?;
        let at = crate::ingest::training::now_rfc3339();
        let revoked_id = history
            .active_acceptance()
            .map(|active| active.acceptance_id.clone());
        if let Some(acceptance_id) = &revoked_id {
            state
                .compliance
                .store()
                .revoke(&subject, acceptance_id, &actor.subject, &at)?;
        }

        state
            .update_config(|config| {
                let mut compliance = config.compliance_for(Some(&subject));
                compliance.mode_enabled = true;
                compliance.active_acceptance_id = None;
                compliance.last_changed_at = Some(at.clone());
                compliance.last_changed_by_subject = Some(actor.subject.clone());
                config.set_compliance_for(&subject, compliance);
            })
            .await?;

        let event = ComplianceEvent::new(ComplianceEventKind::OverrideRevoked, subject.clone())
            .with_actor(actor.clone())
            .with_mode_change(false, true);
        event.trace();
        state.compliance.store().append_event(&event);

        // The same best-effort mirror, and the asymmetry is deliberate: this
        // direction moves towards the protected state, so failing to record it
        // remotely leaves the account safer than the server believes rather
        // than less safe.
        if let Some(acceptance_id) = &revoked_id {
            state
                .billing
                .mirror_compliance_revocation(
                    crate::billing::Caller {
                        app,
                        auth: &state.auth,
                    },
                    acceptance_id,
                )
                .await;
        }

        Self::status(app, Some(&subject)).await
    }

    /// Set the mode directly.
    ///
    /// Enabling is always allowed for somebody who may act on the account, and
    /// goes through revocation so the history stays consistent. Disabling is
    /// **not** reachable here — it requires the contract, and a setter that
    /// could bypass it would make the whole flow decorative.
    pub async fn set_mode(
        app: &AppHandle,
        affected_subject: Option<String>,
        enabled: bool,
    ) -> Result<ComplianceStatus> {
        if enabled {
            Self::revoke_override(app, affected_subject).await
        } else {
            Err(AppError::validation(
                "Disabling Compliance Mode requires accepting the current responsibility \
                 agreement.",
            ))
        }
    }

    /// Whether enforcement is on for this subject right now.
    ///
    /// The one question the gate asks. Answered from the store, with the
    /// configuration cache used only to confirm the person has not re-enabled:
    /// an acceptance that no longer authorises — revoked, superseded by a new
    /// contract version, or edited — leaves enforcement on regardless of what
    /// the cache says.
    pub fn enforcement_enabled(
        store: &ComplianceStore,
        cached_enabled: bool,
        subject: &str,
    ) -> (bool, Option<ComplianceContractAcceptance>) {
        let Ok(history) = store.load(subject) else {
            // An unreadable history is not permission. Fail closed.
            return (true, None);
        };
        match history.active_acceptance() {
            Some(acceptance) if !cached_enabled => (false, Some(acceptance.clone())),
            _ => (true, None),
        }
    }
}

/// Shared handle, so `AppState` can hold one.
pub type SharedComplianceAuthority = Arc<ComplianceAuthority>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compliance::contract::render_contract;

    fn request() -> ComplianceAcceptanceRequest {
        ComplianceAcceptanceRequest {
            acknowledgements: Acknowledgements {
                intentional_change: true,
                interview_rules: true,
                third_party_rights: true,
                recording_separate: true,
                metadata_storage: true,
                responsibility: true,
            },
            typed_name: "Ada Lovelace".to_owned(),
            contract_hash_sha256: render_contract(None).hash_sha256,
        }
    }

    #[test]
    fn a_request_cannot_carry_an_entitlement_or_a_role() {
        // The structural half of "the renderer cannot forge eligibility": there
        // is nowhere in the request to put a claim about the account, so a
        // caller sending `lifetime: true` is describing a field nothing reads.
        let raw = serde_json::json!({
            "acknowledgements": {
                "intentionalChange": true,
                "interviewRules": true,
                "thirdPartyRights": true,
                "recordingSeparate": true,
                "metadataStorage": true,
                "responsibility": true
            },
            "typedName": "Ada Lovelace",
            "lifetime": true,
            "admin": true,
            "entitlement": "lifetime",
            "subject": "somebody-else"
        });
        let parsed: ComplianceAcceptanceRequest =
            serde_json::from_value(raw).expect("extra fields are ignored, not honoured");
        assert!(parsed.acknowledgements.all_given());
        assert_eq!(parsed.typed_name, "Ada Lovelace");
    }

    #[test]
    fn an_omitted_acknowledgement_is_not_agreement() {
        let raw = serde_json::json!({ "typedName": "Ada Lovelace" });
        let parsed: ComplianceAcceptanceRequest = serde_json::from_value(raw).expect("parses");
        assert!(!parsed.acknowledgements.all_given());
        assert!(parsed.acknowledgements.first_missing().is_some());
    }

    #[test]
    fn a_short_typed_name_is_not_a_signature() {
        let mut short = request();
        short.typed_name = "ab".to_owned();
        assert!(short.typed_name.trim().chars().count() < MIN_TYPED_NAME_CHARS);
        assert!(request().typed_name.trim().chars().count() >= MIN_TYPED_NAME_CHARS);
    }

    #[test]
    fn an_unreadable_history_leaves_enforcement_on() {
        // Fail closed. A history that cannot be read is not a history saying
        // somebody accepted responsibility.
        let directory = tempfile::tempdir().expect("temp dir");
        let store = ComplianceStore::new(directory.path().join("compliance"));
        let path = directory.path().join("compliance");
        std::fs::create_dir_all(&path).expect("created");
        // Write a corrupt file where this subject's history would live.
        let digest = crate::compliance::contract::sha256_hex(b"user-1");
        std::fs::write(path.join(format!("{}.json", &digest[..32])), "{ not json")
            .expect("written");

        let (enabled, acceptance) =
            ComplianceAuthority::enforcement_enabled(&store, false, "user-1");
        assert!(
            enabled,
            "an unreadable history must not switch enforcement off"
        );
        assert!(acceptance.is_none());
    }

    #[test]
    fn an_account_with_no_history_has_enforcement_on() {
        let directory = tempfile::tempdir().expect("temp dir");
        let store = ComplianceStore::new(directory.path().join("compliance"));
        let (enabled, _) = ComplianceAuthority::enforcement_enabled(&store, false, "user-1");
        assert!(
            enabled,
            "a cache that says 'off' with no acceptance behind it is not authority"
        );
    }

    #[test]
    fn the_admin_role_is_not_something_an_ordinary_realm_grants_by_accident() {
        // A generic name like "admin" would be held by people administering
        // something else entirely.
        assert!(ADMIN_ROLE.starts_with("sb-"));
        assert!(ADMIN_ROLE.contains("compliance"));
    }

    #[test]
    fn set_mode_cannot_disable_without_the_contract() {
        // Proved by construction rather than by running the app: the only
        // branch that disables is the one that goes through accept_override.
        let source = include_str!("authority.rs");
        let setter = source
            .split_once("pub async fn set_mode(")
            .expect("the setter")
            .1;
        let body = setter
            .split_once("\n    /// Whether enforcement")
            .expect("its end")
            .0;
        assert!(
            body.contains("requires accepting the current responsibility"),
            "the disable branch of set_mode must refuse rather than switch"
        );
        assert!(
            !body.contains("mode_enabled = false"),
            "set_mode must not write the disabled state itself"
        );
    }

    fn user(subject: &str) -> ActorRef {
        ActorRef::user(subject, Some("ada@example.com".to_owned()))
    }

    fn admin(subject: &str) -> ActorRef {
        ActorRef::admin(subject, Some("root@example.com".to_owned()))
    }

    #[test]
    fn a_lifetime_user_may_disable_their_own_enforcement() {
        let source = ComplianceAuthority::decide_eligibility(
            &user("user-1"),
            "user-1",
            Some(Tier::Lifetime),
        )
        .expect("eligible");
        assert_eq!(source, AuthorizationSource::ComplianceOverride);
    }

    #[test]
    fn a_pay_as_you_go_user_may_not() {
        let error = ComplianceAuthority::decide_eligibility(
            &user("user-1"),
            "user-1",
            Some(Tier::PayAsYouGo),
        )
        .expect_err("not eligible");
        assert!(error.to_string().contains("Lifetime"));
    }

    #[test]
    fn an_account_with_no_verified_entitlement_may_not() {
        // A trial, an expired account, a failed status call, and an install
        // whose billing service was never configured all arrive here as `None`.
        // Each of them must leave enforcement on.
        let error = ComplianceAuthority::decide_eligibility(&user("user-1"), "user-1", None)
            .expect_err("not eligible");
        assert!(error.to_string().contains("Lifetime"));
    }

    #[test]
    fn an_unconfigured_billing_service_does_not_make_everybody_lifetime() {
        // The trap this rule exists to avoid. `permits_work` returns true when
        // billing is switched off, because an install without a billing service
        // must behave as it did before billing existed. Reading that as
        // eligibility would hand the override to every account on such an
        // install.
        assert!(ComplianceAuthority::decide_eligibility(&user("u"), "u", None).is_err());
    }

    #[test]
    fn an_administrator_may_act_on_their_own_account_and_on_another() {
        let own = ComplianceAuthority::decide_eligibility(&admin("admin-9"), "admin-9", None)
            .expect("eligible");
        assert_eq!(
            own,
            AuthorizationSource::ComplianceOverride,
            "an admin changing their own settings is not acting on behalf of anybody"
        );

        let other = ComplianceAuthority::decide_eligibility(&admin("admin-9"), "user-1", None)
            .expect("eligible");
        assert_eq!(other, AuthorizationSource::AdminOnBehalf);
    }

    #[test]
    fn a_lifetime_user_still_cannot_reach_somebody_elses_account() {
        // Entitlement buys authority over your own account, never over another.
        let error = ComplianceAuthority::decide_eligibility(
            &user("user-1"),
            "user-2",
            Some(Tier::Lifetime),
        )
        .expect_err("refused");
        assert!(error.to_string().contains("administrator"));
    }

    #[test]
    fn eligibility_never_yields_external_verification() {
        // The source a compliance override produces is never one that claims a
        // third party approved anything. Exhaustive over the inputs that can
        // reach the rule.
        for actor in [user("a"), admin("a")] {
            for affected in ["a", "b"] {
                for tier in [None, Some(Tier::Lifetime), Some(Tier::PayAsYouGo)] {
                    if let Ok(source) =
                        ComplianceAuthority::decide_eligibility(&actor, affected, tier)
                    {
                        assert_ne!(source, AuthorizationSource::ExternalVerification);
                        assert_ne!(source, AuthorizationSource::UserDeclaration);
                    }
                }
            }
        }
    }

    #[test]
    fn a_forged_role_in_the_request_changes_nothing() {
        // The actor comes from the verified ID token. A request that says
        // `admin: true` is parsed into a struct with no such field, and the
        // rule is handed the real actor regardless.
        let raw = serde_json::json!({
            "acknowledgements": {
                "intentionalChange": true, "interviewRules": true,
                "thirdPartyRights": true, "recordingSeparate": true,
                "metadataStorage": true, "responsibility": true
            },
            "typedName": "Ada Lovelace",
            "contractHashSha256": render_contract(None).hash_sha256,
            "admin": true,
            "lifetime": true
        });
        let parsed: ComplianceAcceptanceRequest = serde_json::from_value(raw).expect("parses");

        // Valid request, ineligible actor: still refused.
        assert!(
            ComplianceAuthority::validate_request(&parsed, &render_contract(None).hash_sha256)
                .is_ok()
        );
        assert!(
            ComplianceAuthority::decide_eligibility(&user("user-1"), "user-1", None).is_err(),
            "the forged fields must not have made this account eligible"
        );
    }

    #[test]
    fn every_acknowledgement_must_be_given() {
        let hash = render_contract(None).hash_sha256;
        assert!(ComplianceAuthority::validate_request(&request(), &hash).is_ok());

        for drop_one in 0..6 {
            let mut partial = request();
            let acknowledgements = &mut partial.acknowledgements;
            match drop_one {
                0 => acknowledgements.intentional_change = false,
                1 => acknowledgements.interview_rules = false,
                2 => acknowledgements.third_party_rights = false,
                3 => acknowledgements.recording_separate = false,
                4 => acknowledgements.metadata_storage = false,
                _ => acknowledgements.responsibility = false,
            }
            let error = ComplianceAuthority::validate_request(&partial, &hash)
                .expect_err("one missing acknowledgement is enough to refuse");
            assert!(
                error.to_string().contains("required"),
                "the refusal should name what is missing"
            );
        }
    }

    #[test]
    fn a_typed_signature_is_required() {
        let hash = render_contract(None).hash_sha256;
        for attempt in ["", "  ", "ab", " a "] {
            let mut short = request();
            short.typed_name = attempt.to_owned();
            assert!(
                ComplianceAuthority::validate_request(&short, &hash).is_err(),
                "{attempt:?} is not a signature"
            );
        }
    }

    #[test]
    fn a_stale_screen_cannot_accept_a_contract_that_has_changed() {
        // The hash the renderer displayed has to be the one the backend serves
        // now. Otherwise somebody accepts text this build no longer offers.
        let mut stale = request();
        stale.contract_hash_sha256 = "0".repeat(64);
        let error =
            ComplianceAuthority::validate_request(&stale, &render_contract(None).hash_sha256)
                .expect_err("refused");
        assert!(error.to_string().contains("changed"));
    }

    #[test]
    fn a_caller_that_displayed_nothing_cannot_accept() {
        let mut blind = request();
        blind.contract_hash_sha256 = String::new();
        let error =
            ComplianceAuthority::validate_request(&blind, &render_contract(None).hash_sha256)
                .expect_err("refused");
        assert!(error.to_string().contains("not displayed"));
    }

    #[test]
    fn the_admin_contract_and_the_self_contract_are_not_interchangeable() {
        // An admin-on-behalf acceptance stores a different snapshot, so a
        // request holding the self-acceptance hash cannot be used for one.
        let on_behalf = render_contract(Some("user-1"));
        let mut request = request();
        assert_ne!(request.contract_hash_sha256, on_behalf.hash_sha256);
        assert!(ComplianceAuthority::validate_request(&request, &on_behalf.hash_sha256).is_err());

        request.contract_hash_sha256 = on_behalf.hash_sha256.clone();
        assert!(ComplianceAuthority::validate_request(&request, &on_behalf.hash_sha256).is_ok());
    }

    /// Every path that changes the mode has to refuse while something is
    /// running.
    ///
    /// `HardGuardrail::NoMidSessionSilentModeChange`. An interview that starts
    /// under one set of rules and finishes under another has no clean audit
    /// boundary, and nobody watching the screen would see the moment it moved.
    ///
    /// Checked against the source because the alternative needs a running
    /// application with an open microphone, which would be testing the
    /// microphone.
    #[test]
    fn no_path_changes_the_mode_while_a_session_is_running() {
        let source = include_str!("authority.rs");

        for (function, terminator) in [
            (
                "async fn accept_override_inner(",
                "\n    /// Turn enforcement back on",
            ),
            (
                "pub async fn revoke_override(",
                "\n    /// Set the mode directly",
            ),
        ] {
            let body = source
                .split_once(function)
                .unwrap_or_else(|| panic!("{function} should exist"))
                .1
                .split_once(terminator)
                .unwrap_or_else(|| panic!("the end of {function}"))
                .0;
            assert!(
                body.contains("require_nothing_running"),
                "{function} can change the mode without checking that nothing is running"
            );
        }
    }

    /// The guard covers all four things that count as running.
    ///
    /// Transcription is on the list separately from conversation: stopping
    /// understanding leaves the sockets up, and a mode change with a live
    /// transcription stream is still a mid-session change.
    #[test]
    fn the_running_check_covers_every_kind_of_session() {
        let source = include_str!("authority.rs");
        let body = source
            .split_once("pub async fn require_nothing_running(")
            .expect("the guard")
            .1
            .split_once("\n    /// Accept the contract")
            .expect("its end")
            .0;

        for subsystem in [
            "conversation.is_running()",
            "transcription.is_running()",
            "training.is_active()",
            "recorder.is_recording()",
        ] {
            assert!(
                body.contains(subsystem),
                "{subsystem} is not treated as an active session"
            );
        }
    }

    /// The acceptance is written before the mode moves.
    ///
    /// Switching first and recording after would leave enforcement off with
    /// nothing saying why or on whose authority, which is the state the audit
    /// trail exists to make impossible.
    #[test]
    fn the_record_is_written_before_the_mode_changes() {
        let source = include_str!("authority.rs");
        let body = source
            .split_once("async fn accept_override_inner(")
            .expect("the acceptance path")
            .1
            .split_once("\n    /// Turn enforcement back on")
            .expect("its end")
            .0;

        let persist = body
            .find("append_acceptance(acceptance)")
            .expect("the acceptance must be persisted");
        let switch = body
            .find("update_config(")
            .expect("the mode must be switched");
        assert!(
            persist < switch,
            "the mode is switched before the acceptance is stored"
        );
    }

    /// The role name exists in three places that ship separately.
    ///
    /// The desktop reads it from an ID token, the billing service reads it from
    /// an access token to grant a free Lifetime entitlement, and
    /// `configure-realm.sh` creates it and grants it to exactly one account.
    /// A typo in any one of them produces no error anywhere: the role exists,
    /// tokens are valid, the console shows it granted — and the holder simply
    /// is not an administrator, with nothing reporting why.
    ///
    /// So the three are pinned to each other here, against their own sources.
    #[test]
    fn the_admin_role_name_is_the_same_in_all_three_places() {
        let service = include_str!("../../../billing-service/src/auth.rs");
        assert!(
            service.contains(&format!("pub const ADMIN_ROLE: &str = \"{ADMIN_ROLE}\"")),
            "the billing service names a different administrator role"
        );

        let realm = include_str!("../../../deploy/auth-stack/configure-realm.sh");
        assert!(
            realm.contains(&format!("ADMIN_ROLE={ADMIN_ROLE}")),
            "configure-realm.sh creates a different role from the one the desktop reads"
        );

        let checks = include_str!("../../../deploy/auth-stack/check-realm.mjs");
        assert!(
            checks.contains(&format!("'{ADMIN_ROLE}'")),
            "the realm invariant checks assert a different role name"
        );
    }

    /// Roles must reach a token the desktop actually reads.
    ///
    /// This used to be the failure with no symptom. Keycloak emits realm roles
    /// into the access token by default and not into the ID token; the desktop
    /// read only the ID token, so a realm without an extra mapper produced an
    /// administrator who was not one, with every other signal looking correct.
    ///
    /// The desktop now reads both tokens and unions them, so the default realm
    /// works untouched. The deploy still sets the ID-token mapper as a second
    /// source, and this pins both halves: the claim path the deserialiser
    /// expects, and the fact that the access token is not being switched off in
    /// the course of adding the ID token.
    #[test]
    fn realm_roles_reach_a_token_the_desktop_reads() {
        let realm = include_str!("../../../deploy/auth-stack/configure-realm.sh");
        assert!(
            realm.contains(r#"config."access.token.claim"=true"#),
            "the access token is the source that needs no realm configuration; it must not be \
             turned off while adding the ID token"
        );
        assert!(
            realm.contains(r#"config."id.token.claim"=true"#),
            "the ID token is the second source"
        );
        assert!(
            realm.contains("realm_access.roles"),
            "the claim has to be named for the path the claims deserialise"
        );
    }

    /// Buying a plan never makes somebody an administrator.
    ///
    /// Every new account is an ordinary user on whatever tier it paid for.
    /// Lifetime buys the right to accept responsibility for *your own*
    /// compliance mode and nothing else; pay-as-you-go buys neither. The only
    /// thing that confers administrative authority is the realm role, which is
    /// granted server-side to one address.
    #[test]
    fn no_tier_confers_administrative_authority() {
        for tier in [None, Some(Tier::PayAsYouGo), Some(Tier::Lifetime)] {
            let ordinary = user("new-user");

            // Never able to act on somebody else, whatever they bought.
            assert!(
                ComplianceAuthority::decide_eligibility(&ordinary, "somebody-else", tier).is_err(),
                "{tier:?} let an ordinary account reach another one"
            );

            // And when they may act on themselves, the record still says it was
            // their own declaration rather than an administrative act.
            if let Ok(source) = ComplianceAuthority::decide_eligibility(&ordinary, "new-user", tier)
            {
                assert_eq!(
                    source,
                    AuthorizationSource::ComplianceOverride,
                    "{tier:?} produced an administrative source for an ordinary account"
                );
                assert_ne!(source, AuthorizationSource::AdminOnBehalf);
            }
        }

        // Only the role does it, and it does it without any entitlement at all.
        assert_eq!(
            ComplianceAuthority::decide_eligibility(&admin("the-admin"), "somebody-else", None)
                .expect("an administrator may act for a user"),
            AuthorizationSource::AdminOnBehalf
        );
    }
}
