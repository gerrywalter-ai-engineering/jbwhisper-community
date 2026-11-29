//! Billing: what the account is entitled to, and the clock that meters it.
//!
//! # This is inert until it is configured
//!
//! `billing.base_url` is empty by default, and with it empty every function
//! here does nothing and permits everything. That is deliberate and it is not a
//! placeholder: the billing service is not deployed yet, and a gate that fails
//! closed against a server that does not exist would lock somebody out of an
//! application they are already using. Turning billing on is a configuration
//! change, made once the service answers.
//!
//! # The two tiers behave completely differently
//!
//! **Lifetime** is checked once, at launch, over the network. It yields a
//! [`client::LifetimeProcessAuthorization`] that lives in this process's memory
//! and nowhere else — not on disk, not over IPC, not in a log line. Every
//! interview or training session started afterwards is offline, with no
//! heartbeat, because somebody who has paid once should not lose a live
//! interview to a network blip.
//!
//! **Pay-as-you-go** is the opposite: it needs the service to start, holds a
//! short-lived capability, and beats every fifteen seconds. Losing the lease
//! stops paid work, because the alternative is billing for time nobody can
//! account for.
//!
//! # One clock
//!
//! See [`consumers`]. Interview and training attach to a single clock rather
//! than owning one each, because training in Live mode starts an interview
//! internally and two clocks would bill that minute twice.

pub mod client;
pub mod consumers;
pub mod device;

use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use tauri::{AppHandle, Manager as _};
use tokio::sync::Mutex;

use crate::auth::AuthSession;
use crate::config::Provider;
use crate::error::{AppError, Result};
use crate::secrets::SecretStore;

pub use client::{BillingFailure, Caller, PaymentMethod, StopReason, Tier};
pub use consumers::{ClockState, Consumer, Consumers, Transition};

pub use client::ProviderKeyRecord;

use client::{BillingClient, LifetimeProcessAuthorization, UsageSessionRef};
use device::Identity;

/// How long a cached entitlement is trusted before the next call refreshes it.
///
/// Only affects what the UI shows. It is never what decides whether paid work
/// may start — that comes from the process authorization for Lifetime and from
/// the service itself for pay-as-you-go.
const STATUS_CACHE: Duration = Duration::from_secs(60);

/// Stop this far before the capability actually expires.
///
/// An orderly stop that the service accepts is worth a great deal more than a
/// session the watchdog closes: the watchdog closes at the last accepted
/// heartbeat, so anything after it is time the user had and nobody billed.
const CAPABILITY_MARGIN: Duration = Duration::from_secs(60);

/// What the renderer is allowed to know.
///
/// Carries no token, no capability, no Stripe identifier and no amount. A
/// compromised renderer learns which plan is active and nothing it could spend.
#[derive(Debug, Clone, serde::Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BillingSnapshot {
    /// `false` when billing is not configured. The UI hides itself entirely
    /// rather than showing a broken plan panel.
    pub enabled: bool,
    /// `lifetime`, `pay_as_you_go`, or absent.
    pub tier: Option<String>,
    /// `active`, `inactive`, `past_due`, `suspended`.
    pub state: String,
    /// Whether this machine is the enrolled device.
    pub device_active: bool,
    /// Whether a metered clock is currently open.
    pub metering: bool,
    /// Active milliseconds accrued in this session so far.
    ///
    /// An estimate, and the UI says so. The server's receipt time is what is
    /// actually billed and the desktop cannot know it between heartbeats, so
    /// this is what the local clock has measured while at least one consumer
    /// was running. Paused time is not counted, because it is not billed.
    pub active_ms: i64,
    /// Thousandths of a US cent per active second, so the renderer can price
    /// the counter without holding a price or inventing one.
    ///
    /// `None` for anything that is not metered — a Lifetime session has a
    /// duration but no running cost, and showing one would be a lie.
    pub milli_cents_per_second: Option<i64>,
    /// Which consumers are attached, for the "you are being billed" indicator.
    pub mode_flags: Vec<String>,
    /// Set when the last billing call failed, so the UI can say so rather than
    /// showing a stale plan as though it were current.
    pub problem: Option<String>,
    /// Whether that problem is worth a retry button.
    pub retryable: bool,
}

/// The live pay-as-you-go session, if one is open.
struct ActiveSession {
    session_id: String,
    /// Rust-only. Never serialized, never logged, never sent over IPC.
    capability: String,
    identity: Identity,
    device_id: String,
    next_sequence: i64,
    pending_heartbeat: Option<PendingHeartbeat>,
    heartbeat_interval: Duration,
    /// When the capability stops being usable, as a local instant.
    capability_deadline: Instant,
    /// Active time already banked, excluding the stretch currently running.
    accrued: Duration,
    /// When the current running stretch began; `None` while paused.
    running_since: Option<Instant>,
}

#[derive(Clone)]
struct PendingHeartbeat {
    sequence: i64,
    state: ClockState,
    flags: Vec<String>,
}

impl ActiveSession {
    /// Active time so far, including the stretch in progress.
    fn active(&self) -> Duration {
        self.accrued
            + self
                .running_since
                .map_or(Duration::ZERO, |since| since.elapsed())
    }

    /// Bank the running stretch and stop the clock.
    fn pause(&mut self) {
        if let Some(since) = self.running_since.take() {
            self.accrued += since.elapsed();
        }
    }

    fn resume(&mut self) {
        if self.running_since.is_none() {
            self.running_since = Some(Instant::now());
        }
    }
}

/// Thousandths of a cent per active second: USD 0.18 per active minute.
///
/// 0.3 cents/second exactly, carried at a thousandth of a cent so the renderer
/// does integer arithmetic and cannot introduce a rounding difference of its
/// own. The authoritative figure is the pinned Stripe price; this exists only
/// to draw a counter, and `billing-service` fails to start if the two disagree.
///
/// Raised from 133 — USD 0.08 a minute — because that was below what a minute
/// costs to serve. Two transcription streams alone are USD 0.034 a minute,
/// fixed and spent before a single model call, and the reasoning path on top
/// puts a real interview between USD 0.060 and 0.111. See [`crate::llm::cost`],
/// which measures it from what the providers themselves reported.
const MILLI_CENTS_PER_ACTIVE_SECOND: i64 = 300;

/// The soonest a provider-key lease is asked for again.
///
/// The service issues an hour and asks to be called back at forty minutes, but
/// the desktop must not turn a failed call into a request loop: this reconciler
/// runs from a status poll, and a poll that retried every time would hammer the
/// service through an outage. Five minutes is short enough that a rotation
/// still lands well inside the grace window and long enough to be polite.
const LEASE_RETRY_FLOOR: Duration = Duration::from_secs(300);

#[derive(Default)]
struct Cached {
    tier: Option<Tier>,
    state: String,
    device_active: bool,
    fetched_at: Option<Instant>,
    problem: Option<BillingFailure>,
}

struct Inner {
    consumers: Consumers,
    session: Option<ActiveSession>,
    cached: Cached,
    /// Memory-only proof that this process may run Lifetime work offline.
    process_authorization: Option<LifetimeProcessAuthorization>,
    /// Cancels the heartbeat task when the session ends.
    heartbeat: Option<tauri::async_runtime::JoinHandle<()>>,
    /// The Stripe page for the checkout currently in flight.
    ///
    /// Kept so it can be opened again. Somebody who closes the browser tab —
    /// by accident, or to look something up — otherwise has no way back to a
    /// payment they already started, and pressing Choose a plan again would
    /// open a *second* Stripe session rather than returning to the first.
    ///
    /// Rust-only, like every other URL here: the renderer asks for the page to
    /// be opened and never holds the address, so there is nothing to swap for
    /// a lookalike.
    open_checkout_url: Option<String>,
}

pub struct Billing {
    client: Option<BillingClient>,
    device_id: Mutex<Option<String>>,
    /// When the provider-key lease is next worth renewing.
    ///
    /// `None` means "ask now" — no lease held, or the last attempt failed. The
    /// service decides the interval and sends it back, so the desktop does not
    /// carry a second copy of a policy that lives on the server.
    lease_renew_after: Mutex<Option<Instant>>,
    inner: Mutex<Inner>,
    mutation: Mutex<()>,
    /// This process's identifier, for the Lifetime launch authorization.
    boot_id: String,
}

/// Shows whether billing is on and nothing else.
///
/// `AppState` derives `Debug`, and anything reachable from it can end up in a
/// panic message or a diagnostic dump. A derived impl here would print the
/// usage capability and the process authorization's identity fields, both of
/// which the spec says must never be logged.
impl std::fmt::Debug for Billing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Billing")
            .field("enabled", &self.is_enabled())
            .finish_non_exhaustive()
    }
}

impl Billing {
    /// Build from configuration. An empty base URL means billing is off.
    pub fn new(base_url: &str) -> Self {
        let base_url = base_url.trim();
        let client = if base_url.is_empty() {
            None
        } else {
            match BillingClient::new(base_url.to_owned()) {
                Ok(client) => Some(client),
                Err(error) => {
                    // Failing to build the client must not stop the app from
                    // starting. Billing stays off and says so.
                    tracing::error!(target: "billing", %error, "billing is configured but unusable");
                    None
                }
            }
        };
        // Only when billing is on. An install with billing switched off must
        // not touch Credential Manager at all: it has nothing to look up, and
        // an unnecessary read is both a small privacy cost and — because the
        // credential store serialises across the process — a source of
        // contention with the one thing that genuinely needs it, the session.
        let device_id = client
            .as_ref()
            .and_then(|_| device::stored_device_id().ok().flatten());
        Self {
            client,
            device_id: Mutex::new(device_id),
            lease_renew_after: Mutex::new(None),
            inner: Mutex::new(Inner {
                consumers: Consumers::new(),
                session: None,
                cached: Cached::default(),
                process_authorization: None,
                heartbeat: None,
                open_checkout_url: None,
            }),
            mutation: Mutex::new(()),
            boot_id: client::new_uuid(),
        }
    }

    pub const fn is_enabled(&self) -> bool {
        self.client.is_some()
    }

    /// Whether paid work may start at all.
    ///
    /// The backend half of the plan gate. The renderer has its own, which is
    /// what produces a usable experience — a dialog rather than an error — but
    /// a gate that exists only in the renderer is decoration, and this is the
    /// boundary.
    ///
    /// Permits everything when billing is unconfigured. That is the same rule
    /// as the rest of this module and it is load-bearing: an install with no
    /// billing service must behave exactly as it did before billing existed,
    /// or shipping this would lock people out of their own application.
    pub async fn permits_work(&self) -> bool {
        if !self.is_enabled() {
            return true;
        }
        let inner = self.inner.lock().await;
        inner.cached.tier.is_some() && inner.cached.state == "active"
    }

    /// The tier this account is actually known to hold, or `None`.
    ///
    /// Deliberately stricter than [`Self::permits_work`], and the difference
    /// matters. `permits_work` returns `true` when billing is unconfigured,
    /// because an install with no billing service must behave exactly as it did
    /// before billing existed. That rule is right for *work*, and wrong for
    /// *eligibility*: read the same way, switching billing off would silently
    /// make everybody a Lifetime user, and the compliance override is gated on
    /// being one.
    ///
    /// So this answers only from an entitlement the service actually returned.
    /// No service, no fetch, or a fetch that failed, all give `None` — which
    /// the compliance gate treats as "not eligible", leaving enforcement on.
    pub async fn verified_tier(&self) -> Option<Tier> {
        if !self.is_enabled() {
            return None;
        }
        let inner = self.inner.lock().await;
        // `fetched_at` is set only by a successful `status` call. A cached tier
        // without one would be a default, not an answer.
        inner.cached.fetched_at?;
        if inner.cached.state == "active" {
            inner.cached.tier
        } else {
            None
        }
    }

    /// What to record as the entitlement at the moment of a contract
    /// acceptance.
    ///
    /// A string rather than the enum: this is a historical fact in an audit
    /// record, and a later build renaming a tier must not rewrite what somebody
    /// accepted under.
    pub async fn entitlement_label(&self) -> String {
        if !self.is_enabled() {
            return "unconfigured".to_owned();
        }
        let inner = self.inner.lock().await;
        match inner.cached.tier {
            Some(tier) if inner.cached.fetched_at.is_some() => {
                format!("{}:{}", tier.as_str(), inner.cached.state)
            }
            _ => "unverified".to_owned(),
        }
    }

    /// Mirror a compliance acceptance into the account metadata domain.
    ///
    /// Best effort, and deliberately so. The acceptance is already written
    /// locally and the mode is already switched by the time this runs — the
    /// local history is what the gate reads, and it is complete on its own.
    /// This copy answers the questions the local one cannot: what did this
    /// account agree to before it was reinstalled, or on the machine that was
    /// thrown away.
    ///
    /// Returning an error here would fail an override the user has already
    /// completed, because a server they do not control was unreachable. So a
    /// failure is logged and the acceptance stands.
    ///
    /// A no-op when billing is unconfigured or this machine is not enrolled,
    /// which is the same rule as everything else in this module.
    pub async fn mirror_compliance_acceptance(
        &self,
        caller: Caller<'_>,
        acceptance: &serde_json::Value,
    ) {
        let Some(client) = &self.client else {
            return;
        };
        let Some(device_id) = self.device_id.lock().await.clone() else {
            return;
        };
        match client
            .mirror_compliance_acceptance(caller, &device_id, acceptance)
            .await
        {
            Ok(_) => {
                tracing::info!(target: "compliance", "the acceptance was mirrored to the account service");
            }
            Err(failure) => {
                tracing::warn!(
                    target: "compliance",
                    code = failure.code(),
                    "the acceptance could not be mirrored to the account service; the local \
                     record stands"
                );
            }
        }
    }

    /// Mark a mirrored acceptance revoked. Best effort, for the same reason.
    pub async fn mirror_compliance_revocation(&self, caller: Caller<'_>, acceptance_id: &str) {
        let Some(client) = &self.client else {
            return;
        };
        let Some(device_id) = self.device_id.lock().await.clone() else {
            return;
        };
        if let Err(failure) = client
            .revoke_compliance_acceptance(caller, &device_id, acceptance_id)
            .await
        {
            tracing::warn!(
                target: "compliance",
                code = failure.code(),
                "the revocation could not be mirrored to the account service; enforcement is on \
                 locally regardless"
            );
        }
    }

    /// Whether this account may use provider keys of its own.
    ///
    /// Lifetime only. A pay-as-you-go account runs on the product's keys, which
    /// is precisely what its metered minute is buying — inference included.
    /// Lifetime pays once and brings its own, which is what makes one payment
    /// sustainable for the product.
    ///
    /// Permissive when billing is unconfigured, the same rule as everything
    /// else here: an install with no billing service behaves as it did before
    /// billing existed, and there is no product key shipped with it to fall
    /// back to.
    pub async fn permits_own_provider_keys(&self) -> bool {
        if !self.is_enabled() {
            return true;
        }
        self.verified_tier().await == Some(Tier::Lifetime)
    }

    /// Whether this account may route a role at this provider.
    ///
    /// Called where a configuration is validated and where a request is about
    /// to be built, so a routing table edited by hand cannot reach a provider
    /// the account is not entitled to.
    ///
    /// Permits everything when billing is unconfigured, which is the same rule
    /// the rest of this module follows: an install with no billing service
    /// behaves exactly as it did before billing existed.
    pub async fn permits_provider(&self, provider: crate::config::Provider) -> bool {
        // Community Edition: local runtimes come with JBWhisper Pro.
        if crate::edition::COMMUNITY && provider.is_local() {
            return false;
        }
        if !provider.requires_lifetime() || !self.is_enabled() {
            return true;
        }
        self.verified_tier().await == Some(Tier::Lifetime)
    }

    /// What the renderer sees.
    pub async fn snapshot(&self) -> BillingSnapshot {
        let inner = self.inner.lock().await;
        BillingSnapshot {
            enabled: self.is_enabled(),
            tier: inner.cached.tier.map(|tier| tier.as_str().to_owned()),
            state: if inner.cached.state.is_empty() {
                "inactive".to_owned()
            } else {
                inner.cached.state.clone()
            },
            device_active: inner.cached.device_active,
            metering: inner.session.is_some(),
            active_ms: inner.session.as_ref().map_or(0, |session| {
                i64::try_from(session.active().as_millis()).unwrap_or(i64::MAX)
            }),
            milli_cents_per_second: (inner.cached.tier == Some(Tier::PayAsYouGo))
                .then_some(MILLI_CENTS_PER_ACTIVE_SECOND),
            mode_flags: inner.consumers.mode_flags(),
            problem: inner.cached.problem.as_ref().map(|failure| match failure {
                BillingFailure::Unreachable(_) => {
                    "The billing service could not be reached.".to_owned()
                }
                BillingFailure::Refused { message, .. } => message.clone(),
            }),
            retryable: inner
                .cached
                .problem
                .as_ref()
                .is_some_and(BillingFailure::is_retryable),
        }
    }

    /// Refresh the entitlement from the service.
    pub async fn refresh(&self, caller: Caller<'_>) -> Result<BillingSnapshot> {
        let Some(client) = &self.client else {
            return Ok(self.snapshot().await);
        };
        let Some(device_id) = self.device_id.lock().await.clone() else {
            // Not enrolled yet: nothing to ask about, and asking would fail
            // with a device error that reads like a fault.
            return Ok(self.snapshot().await);
        };
        match client.status(caller, &device_id).await {
            Ok(status) => {
                let mut inner = self.inner.lock().await;
                inner.cached = Cached {
                    tier: status.tier,
                    state: status.state,
                    device_active: status.device_id.is_some(),
                    fetched_at: Some(Instant::now()),
                    problem: None,
                };
            }
            Err(failure) => {
                tracing::warn!(target: "billing", code = failure.code(), "could not read billing status");
                let mut inner = self.inner.lock().await;
                inner.cached.problem = Some(failure);
            }
        }
        Ok(self.snapshot().await)
    }

    /// Keep the leased provider keys in step with the entitlement.
    ///
    /// Called from the same places as the own-key sync, because it answers the
    /// other half of the same question: what is this account running on.
    ///
    /// Both tiers are leased the defaults. A shipped installer carries no key,
    /// so without this a paying customer of either kind has nothing to run on.
    /// Whether a Lifetime account then *uses* them is its own choice, made
    /// locally by the selector on the settings screen — the keys are held
    /// either way, so switching back is instant and needs no network call.
    ///
    /// The quiet outcome matters most. An account with no active entitlement
    /// has its leases dropped, which is the case where a key would otherwise
    /// keep working after somebody stopped paying for it.
    pub async fn reconcile_provider_leases(&self, caller: Caller<'_>, secrets: &SecretStore) {
        // An install with no billing service behaves as it did before billing
        // existed: whatever is in the environment, untouched. Clearing here
        // would take a developer's `.env` out of use on every status poll.
        let Some(client) = &self.client else {
            return;
        };

        if self.verified_tier().await.is_none() {
            *self.lease_renew_after.lock().await = None;
            secrets.clear_leased_keys();
            return;
        }

        {
            let renew_after = self.lease_renew_after.lock().await;
            if renew_after.is_some_and(|at| Instant::now() < at) {
                return;
            }
        }

        let Some(device_id) = self.device_id.lock().await.clone() else {
            return;
        };

        match client.provider_leases(caller, &device_id).await {
            Ok(response) => {
                let mut keys = std::collections::BTreeMap::new();
                for lease in &response.leases {
                    // A provider this build does not know about is skipped
                    // rather than treated as an error: the service adding one
                    // before the desktop learns of it is an ordinary ordering,
                    // not a fault.
                    if let Ok(provider) = lease.provider.parse::<Provider>() {
                        keys.insert(provider, lease.key.clone());
                    } else {
                        tracing::debug!(
                            target: "billing",
                            provider = %lease.provider,
                            "leased a provider this build does not use"
                        );
                    }
                }
                tracing::info!(
                    target: "billing",
                    leased = keys.len(),
                    versions = ?response
                        .leases
                        .iter()
                        .map(|lease| (lease.provider.as_str(), lease.version))
                        .collect::<Vec<_>>(),
                    "provider keys leased"
                );
                secrets.set_leased_keys(keys);
                *self.lease_renew_after.lock().await = Some(Instant::now() + LEASE_RETRY_FLOOR);
            }
            Err(failure) => {
                // The keys already held stay in use.
                //
                // A refresh that fails is not evidence the entitlement is gone
                // — far more often it is a flaky network — and dropping the
                // keys would end an interview somebody is paying for. The
                // entitlement check above is what removes them when the account
                // actually stops being metered, and that runs from a cached
                // status this failure does not change.
                tracing::warn!(
                    target: "billing",
                    code = failure.code(),
                    "could not renew the provider key lease; keeping the keys already held"
                );
                *self.lease_renew_after.lock().await = Some(Instant::now() + LEASE_RETRY_FLOOR);
            }
        }
    }

    /// Every provider key the service holds. Administrator only, enforced
    /// there.
    pub async fn provider_keys(&self, caller: Caller<'_>) -> Result<Vec<ProviderKeyRecord>> {
        let client = self.require_client()?;
        let device_id = self.require_device().await?;
        Ok(client.provider_keys(caller, &device_id).await?)
    }

    /// Install a provider key and retire the one it replaces. Administrator
    /// only, enforced by the service.
    pub async fn rotate_provider_key(
        &self,
        caller: Caller<'_>,
        provider: Provider,
        key: &str,
    ) -> Result<ProviderKeyRecord> {
        let client = self.require_client()?;
        let device_id = self.require_device().await?;
        let record = client
            .rotate_provider_key(caller, &device_id, provider.as_str(), key)
            .await?;
        // The lease this machine holds is now the old key. Ask again on the
        // next reconcile rather than at the scheduled renewal, so the operator
        // who just rotated sees it take effect.
        *self.lease_renew_after.lock().await = None;
        Ok(record)
    }

    /// Whether the cached entitlement is fresh enough to show without a call.
    async fn is_fresh(&self) -> bool {
        self.inner
            .lock()
            .await
            .cached
            .fetched_at
            .is_some_and(|at| at.elapsed() < STATUS_CACHE)
    }

    /// Enroll this machine, or move the single Lifetime device onto it.
    pub async fn enroll(&self, caller: Caller<'_>, transfer: bool) -> Result<BillingSnapshot> {
        let client = self.require_client()?;
        let response = client.enroll_device(caller, transfer).await?;
        device::store_device_id(&response.device_id)?;
        *self.device_id.lock().await = Some(response.device_id);
        tracing::info!(target: "billing", transfer, "this device is enrolled for billing");
        self.refresh(caller).await
    }

    /// Open Stripe Checkout in the system browser.
    ///
    /// Returns the attempt identifier so the UI can poll for the entitlement,
    /// which arrives through a verified webhook rather than through the
    /// browser coming back.
    pub async fn open_checkout(
        &self,
        caller: Caller<'_>,
        tier: Tier,
        method: PaymentMethod,
    ) -> Result<String> {
        let client = self.require_client()?;
        let device_id = self.require_device().await?;
        let response = client
            .checkout(caller, &device_id, tier, method, &client::new_uuid())
            .await?;
        // Opened by Rust, in the system browser. The renderer never receives a
        // Stripe URL, so it cannot be swapped for a lookalike.
        crate::auth::open_in_browser(&response.url)?;
        self.inner.lock().await.open_checkout_url = Some(response.url);
        Ok(response.attempt_id)
    }

    /// Open the checkout page that is already in flight, again.
    ///
    /// The same Stripe session, not a new one. Closing the browser must not
    /// cost somebody their place in a payment, and it must not quietly create
    /// a second session that could also be paid.
    pub async fn reopen_checkout(&self) -> Result<()> {
        let url = self.inner.lock().await.open_checkout_url.clone();
        let url =
            url.ok_or_else(|| AppError::Billing("There is no payment page to return to.".into()))?;
        crate::auth::open_in_browser(&url)
    }

    /// Forget the page once the attempt is settled or abandoned.
    pub async fn clear_checkout(&self) {
        self.inner.lock().await.open_checkout_url = None;
    }

    pub async fn checkout_state(&self, caller: Caller<'_>, attempt_id: &str) -> Result<String> {
        let client = self.require_client()?;
        let device_id = self.require_device().await?;
        let attempt = client
            .checkout_attempt(caller, &device_id, attempt_id)
            .await?;
        Ok(attempt.state)
    }

    /// Open the Stripe Customer Portal in the system browser.
    ///
    /// Opened by Rust for the same reason Checkout is: the renderer never holds
    /// a Stripe URL, so there is nothing for it to swap for a lookalike page
    /// that asks for a card.
    pub async fn open_portal(&self, caller: Caller<'_>) -> Result<()> {
        let client = self.require_client()?;
        let device_id = self.require_device().await?;
        let session = client.portal(caller, &device_id).await?;
        crate::auth::open_in_browser(&session.url)?;
        Ok(())
    }

    /// The once-per-launch Lifetime check.
    ///
    /// Called after sign-in settles. A failure is not fatal: Lifetime work is
    /// permitted only if this succeeded, but pay-as-you-go does not need it and
    /// an unconfigured install does not either.
    pub async fn authorize_launch(&self, caller: Caller<'_>) {
        let Some(client) = &self.client else {
            return;
        };
        if !self.is_fresh().await {
            let _ = self.refresh(caller).await;
        }
        let tier = self.inner.lock().await.cached.tier;
        if tier != Some(Tier::Lifetime) {
            return;
        }
        let Some(device_id) = self.device_id.lock().await.clone() else {
            return;
        };
        match client
            .authorize_process(caller, &device_id, &self.boot_id)
            .await
        {
            Ok(authorization) if authorization.status == "active" => {
                let mut inner = self.inner.lock().await;
                inner.process_authorization = Some(authorization);
                // Logged without any identity field, on purpose.
                tracing::info!(target: "billing", "this process is authorized for offline lifetime work");
            }
            Ok(authorization) => {
                tracing::warn!(target: "billing", status = %authorization.status, "lifetime authorization was not active");
            }
            Err(failure) => {
                tracing::warn!(target: "billing", code = failure.code(), "could not authorize this process");
            }
        }
    }

    fn require_client(&self) -> Result<&BillingClient> {
        self.client
            .as_ref()
            .ok_or_else(|| AppError::Billing("Billing is not configured.".into()))
    }

    async fn require_device(&self) -> Result<String> {
        self.device_id
            .lock()
            .await
            .clone()
            .ok_or_else(|| AppError::Billing("This device is not activated for billing.".into()))
    }

    /// Forget everything about this machine's billing identity.
    ///
    /// Called on sign-out. Ends any open clock first, so the service is told
    /// rather than left to time the session out at the last heartbeat.
    pub async fn sign_out(&self) {
        self.detach_all(StopReason::User).await;
        device::clear();
        *self.device_id.lock().await = None;
        let mut inner = self.inner.lock().await;
        inner.cached = Cached::default();
        inner.process_authorization = None;
        inner.open_checkout_url = None;
    }
}

// --- the clock -------------------------------------------------------------

impl Billing {
    /// Report that a consumer started. Idempotent.
    pub async fn attach(&self, caller: Caller<'_>, consumer: Consumer) -> Result<()> {
        let transition = {
            let mut inner = self.inner.lock().await;
            inner.consumers.attach(consumer)
        };
        self.apply(caller, transition, StopReason::Completed).await
    }

    pub async fn detach(&self, caller: Caller<'_>, consumer: Consumer) -> Result<()> {
        let transition = {
            let mut inner = self.inner.lock().await;
            inner.consumers.detach(consumer)
        };
        self.apply(caller, transition, StopReason::Completed).await
    }

    pub async fn pause(&self, caller: Caller<'_>, consumer: Consumer) -> Result<()> {
        let transition = {
            let mut inner = self.inner.lock().await;
            inner.consumers.pause(consumer)
        };
        self.apply(caller, transition, StopReason::User).await
    }

    pub async fn resume(&self, caller: Caller<'_>, consumer: Consumer) -> Result<()> {
        let transition = {
            let mut inner = self.inner.lock().await;
            inner.consumers.resume(consumer)
        };
        self.apply(caller, transition, StopReason::User).await
    }

    /// Everything stops — process shutdown, or sign-out.
    ///
    /// Best effort and deliberately silent: a failure to tell the service is
    /// recovered by its watchdog, and there is nobody left to show an error to.
    pub async fn detach_all(&self, reason: StopReason) {
        let _mutation = self.mutation.lock().await;
        let transition = {
            let mut inner = self.inner.lock().await;
            let transition = inner.consumers.detach_all();
            if let Some(task) = inner.heartbeat.take() {
                task.abort();
            }
            transition
        };
        if !matches!(transition, Transition::Stop) {
            return;
        }

        while self.has_pending_heartbeat().await {
            match self.send_heartbeat_once(None).await {
                HeartbeatOutcome::Accepted { .. } => {}
                HeartbeatOutcome::NoSession => return,
                HeartbeatOutcome::RetryableFailure | HeartbeatOutcome::Refused => {
                    let mut inner = self.inner.lock().await;
                    inner.session = None;
                    return;
                }
            }
        }

        let session = self.inner.lock().await.session.take();
        let Some(session) = session else { return };
        let Some(client) = &self.client else { return };
        let reference = UsageSessionRef {
            session_id: &session.session_id,
            device_id: &session.device_id,
            capability: &session.capability,
            identity: &session.identity,
        };
        if let Err(failure) = client
            .usage_stop(&reference, session.next_sequence, reason)
            .await
        {
            tracing::warn!(target: "billing", code = failure.code(), "could not close the metered session");
        }
    }

    /// Turn a transition into whatever the network needs.
    ///
    /// Lifetime and unconfigured installs take the early return: there is no
    /// metered session for either, so the whole clock is bookkeeping that the
    /// UI reads and nothing else.
    async fn apply(
        &self,
        caller: Caller<'_>,
        transition: Transition,
        stop_reason: StopReason,
    ) -> Result<()> {
        if matches!(transition, Transition::Unchanged) {
            return Ok(());
        }
        let Some(client) = &self.client else {
            return Ok(());
        };
        if !self.is_metered().await {
            return Ok(());
        }

        match transition {
            Transition::Start { mode_flags, .. } => {
                let device_id = self.require_device().await?;
                let token = caller.auth.access_token(caller.app).await.ok_or_else(|| {
                    AppError::Billing("Sign in to start a metered session.".into())
                })?;
                let identity = Identity::from_access_token(&token)?;
                let started = client
                    .usage_start(caller, &device_id, &client::new_uuid(), &mode_flags)
                    .await?;
                let interval =
                    Duration::from_secs(u64::from(started.heartbeat_interval_seconds.clamp(5, 60)));
                let capability_deadline = capability_deadline(&started.usage_capability);
                let mut inner = self.inner.lock().await;
                inner.session = Some(ActiveSession {
                    session_id: started.session_id,
                    capability: started.usage_capability,
                    identity,
                    device_id,
                    next_sequence: started.next_sequence,
                    pending_heartbeat: None,
                    heartbeat_interval: interval,
                    capability_deadline,
                    accrued: Duration::ZERO,
                    // A session always starts running; the service refuses any
                    // other initial state.
                    running_since: Some(Instant::now()),
                });
                drop(inner);
                self.spawn_heartbeat(caller.app).await;
            }
            Transition::Update { state, mode_flags } => {
                // Bank or restart the local accrual before the beat, so a pause
                // that fails to reach the service still stops the counter. The
                // counter must never keep charging for time the user paused.
                {
                    let mut inner = self.inner.lock().await;
                    if let Some(session) = inner.session.as_mut() {
                        match state {
                            ClockState::Running => session.resume(),
                            ClockState::Paused => session.pause(),
                        }
                    }
                }
                self.beat(Some((state, mode_flags))).await;
            }
            Transition::Stop => {
                self.detach_all(stop_reason).await;
            }
            Transition::Unchanged => {}
        }
        Ok(())
    }

    /// Whether the current plan is the one that meters.
    async fn is_metered(&self) -> bool {
        self.inner.lock().await.cached.tier == Some(Tier::PayAsYouGo)
    }

    /// Send one heartbeat, optionally carrying a new state and flag set.
    ///
    /// Returns quietly when there is no open session — a beat that races a stop
    /// is ordinary, not an error.
    async fn beat(&self, change: Option<(ClockState, Vec<String>)>) {
        let _mutation = self.mutation.lock().await;
        let mut queued_change = change;
        loop {
            let used_pending = self.has_pending_heartbeat().await;
            let next_change = if used_pending {
                None
            } else {
                queued_change.take()
            };
            match self.send_heartbeat_once(next_change).await {
                HeartbeatOutcome::Accepted { used_pending }
                    if used_pending && queued_change.is_some() => {}
                _ => break,
            }
        }
    }

    async fn has_pending_heartbeat(&self) -> bool {
        self.inner
            .lock()
            .await
            .session
            .as_ref()
            .is_some_and(|session| session.pending_heartbeat.is_some())
    }

    async fn send_heartbeat_once(
        &self,
        change: Option<(ClockState, Vec<String>)>,
    ) -> HeartbeatOutcome {
        let Some(client) = &self.client else {
            return HeartbeatOutcome::NoSession;
        };
        let (session_id, device_id, capability, identity, pending, used_pending) = {
            let mut inner = self.inner.lock().await;
            let consumers_state = inner.consumers.state();
            let consumers_flags = inner.consumers.mode_flags();
            let Some(session) = inner.session.as_mut() else {
                return HeartbeatOutcome::NoSession;
            };
            let used_pending = session.pending_heartbeat.is_some();
            let pending = session.pending_heartbeat.clone().unwrap_or_else(|| {
                let (state, flags) = change.unwrap_or((consumers_state, consumers_flags));
                PendingHeartbeat {
                    sequence: session.next_sequence,
                    state,
                    flags,
                }
            });
            session.pending_heartbeat = Some(pending.clone());
            (
                session.session_id.clone(),
                session.device_id.clone(),
                session.capability.clone(),
                session.identity.clone(),
                pending,
                used_pending,
            )
        };
        let reference = UsageSessionRef {
            session_id: &session_id,
            device_id: &device_id,
            capability: &capability,
            identity: &identity,
        };
        match client
            .usage_heartbeat(
                &reference,
                pending.sequence,
                pending.state.as_str(),
                &pending.flags,
            )
            .await
        {
            Ok(response) => {
                let mut inner = self.inner.lock().await;
                if let Some(session) = inner.session.as_mut() {
                    if session.session_id == session_id
                        && session
                            .pending_heartbeat
                            .as_ref()
                            .is_some_and(|heartbeat| heartbeat.sequence == pending.sequence)
                    {
                        session.next_sequence = response.accepted_sequence + 1;
                        session.pending_heartbeat = None;
                    }
                }
                HeartbeatOutcome::Accepted { used_pending }
            }
            Err(failure) if failure.is_retryable() => {
                // The next beat retries this exact sequence and body. Reusing
                // the idempotency key with a different body would be refused by
                // the service, correctly, as an idempotency conflict.
                tracing::warn!(target: "billing", "a heartbeat could not be delivered");
                HeartbeatOutcome::RetryableFailure
            }
            Err(failure) => {
                tracing::warn!(target: "billing", code = failure.code(), "the metered session was refused");
                let mut inner = self.inner.lock().await;
                inner.cached.problem = Some(failure);
                HeartbeatOutcome::Refused
            }
        }
    }

    async fn spawn_heartbeat(&self, app: &AppHandle) {
        let interval = {
            let inner = self.inner.lock().await;
            inner
                .session
                .as_ref()
                .map_or(Duration::from_secs(15), |session| {
                    session.heartbeat_interval
                })
        };
        let handle = app.clone();
        let task = tauri::async_runtime::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.tick().await; // the first tick is immediate
            loop {
                ticker.tick().await;
                let state = handle.state::<crate::state::AppState>();
                let billing = &state.billing;
                let expiring = {
                    let inner = billing.inner.lock().await;
                    match inner.session.as_ref() {
                        None => break,
                        Some(session) => Instant::now() >= session.capability_deadline,
                    }
                };
                if expiring {
                    // Stop cleanly before the capability dies, rather than
                    // letting the watchdog close the session at the last
                    // accepted beat and lose everything after it.
                    tracing::info!(target: "billing", "closing the metered session before its capability expires");
                    billing.detach_all(StopReason::CapabilityExpiring).await;
                    break;
                }
                billing.beat(None).await;
            }
        });
        let mut inner = self.inner.lock().await;
        if let Some(previous) = inner.heartbeat.replace(task) {
            previous.abort();
        }
    }
}

enum HeartbeatOutcome {
    NoSession,
    Accepted { used_pending: bool },
    RetryableFailure,
    Refused,
}

fn capability_deadline(capability: &str) -> Instant {
    Instant::now() + capability_lifetime(capability).saturating_sub(CAPABILITY_MARGIN)
}

fn capability_lifetime(capability: &str) -> Duration {
    #[derive(serde::Deserialize)]
    struct Claims {
        iat: Option<i64>,
        exp: Option<i64>,
    }

    let Some(payload) = capability.split('.').nth(1) else {
        return Duration::from_secs(600);
    };
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(payload) else {
        return Duration::from_secs(600);
    };
    let Ok(claims) = serde_json::from_slice::<Claims>(&bytes) else {
        return Duration::from_secs(600);
    };
    match (claims.iat, claims.exp) {
        (Some(iat), Some(exp)) if exp > iat => Duration::from_secs((exp - iat) as u64),
        _ => Duration::from_secs(600),
    }
}

/// Convenience for call sites that have the pieces but not the struct.
pub fn caller<'a>(app: &'a AppHandle, auth: &'a Arc<AuthSession>) -> Caller<'a> {
    Caller { app, auth }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The single most important property while the service is not deployed:
    /// an unconfigured install must behave exactly as it did before billing
    /// existed.
    #[tokio::test]
    async fn billing_is_inert_when_no_base_url_is_configured() {
        let billing = Billing::new("");
        assert!(!billing.is_enabled());
        let snapshot = billing.snapshot().await;
        assert!(!snapshot.enabled);
        assert_eq!(snapshot.state, "inactive");
        assert!(snapshot.tier.is_none());
        assert!(!snapshot.metering);
    }

    #[tokio::test]
    async fn whitespace_only_configuration_is_still_off() {
        assert!(!Billing::new("   ").is_enabled());
    }

    /// The clock bookkeeping runs regardless, so the UI can show what is
    /// attached even with billing off — but it never opens a session.
    #[tokio::test]
    async fn the_consumer_set_is_tracked_even_with_billing_off() {
        let billing = Billing::new("");
        {
            let mut inner = billing.inner.lock().await;
            inner.consumers.attach(Consumer::Interview);
            inner.consumers.attach(Consumer::Training);
        }
        let snapshot = billing.snapshot().await;
        assert_eq!(snapshot.mode_flags, vec!["interview", "training"]);
        assert!(
            !snapshot.metering,
            "no session may be open when billing is off"
        );
    }

    #[tokio::test]
    async fn a_snapshot_never_carries_anything_secret() {
        let billing = Billing::new("");
        let snapshot = billing.snapshot().await;
        let json = serde_json::to_string(&snapshot).unwrap();
        for forbidden in [
            "capability",
            "token",
            "secret",
            "customer",
            "price",
            "sk_",
            "cus_",
        ] {
            assert!(
                !json.to_lowercase().contains(forbidden),
                "a billing snapshot must not carry `{forbidden}`: {json}"
            );
        }
    }

    #[test]
    fn capability_deadline_uses_the_token_lifetime() {
        fn segment(value: serde_json::Value) -> String {
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&value).unwrap())
        }
        let token = format!(
            "{}.{}.signature",
            segment(serde_json::json!({ "alg": "none" })),
            segment(serde_json::json!({ "iat": 1000, "exp": 1000 + 12 * 60 * 60 }))
        );

        assert_eq!(
            capability_lifetime(&token),
            Duration::from_secs(12 * 60 * 60)
        );
    }
}
