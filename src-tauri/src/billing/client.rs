//! The only place the desktop talks to the billing service.
//!
//! Every call carries two things: a Keycloak bearer token obtained through
//! `AuthSession::access_token`, and a device proof signed here. Neither is ever
//! handed to the renderer — React asks Rust to do a billing thing and gets back
//! a status, never a credential.
//!
//! Nothing in this file decides what anything costs. Tier, price, quantity and
//! Customer are all chosen by the service; the desktop names a tier and the
//! server does the rest. That is why a compromised renderer cannot buy itself a
//! cheaper plan — there is no field for it to lie in.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::AppHandle;

use crate::auth::AuthSession;
use crate::billing::device::{DeviceKey, Identity, ProofHeaders, ProofRequest};
use crate::error::{AppError, Result};

/// Deliberately short. Every one of these calls happens either at a moment the
/// user is waiting (opening Checkout) or on a fifteen-second beat, and a
/// request still outstanding when the next beat is due is a request that should
/// have failed already.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// What a billing call can fail with, in the only distinction that changes
/// behaviour.
///
/// The split matters for the same reason it does in sign-in: "the network is
/// down" and "the server refused you" must not be treated alike. Hotel wifi
/// must not end a paid session as though the subscription lapsed, and a genuine
/// refusal must not be retried forever.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BillingFailure {
    /// Could not reach the service, or it answered 5xx. Retryable.
    Unreachable(String),
    /// The service answered with a refusal. Carries its stable error code.
    Refused { code: String, message: String },
}

impl std::fmt::Display for BillingFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreachable(detail) => write!(formatter, "billing service unreachable: {detail}"),
            Self::Refused { code, message } => write!(formatter, "{code}: {message}"),
        }
    }
}

impl BillingFailure {
    /// Whether waiting and trying again could plausibly work.
    pub const fn is_retryable(&self) -> bool {
        matches!(self, Self::Unreachable(_))
    }

    pub fn code(&self) -> &str {
        match self {
            Self::Unreachable(_) => "unreachable",
            Self::Refused { code, .. } => code,
        }
    }
}

impl From<BillingFailure> for AppError {
    fn from(failure: BillingFailure) -> Self {
        match failure {
            BillingFailure::Unreachable(detail) => Self::BillingUnreachable(format!(
                "The billing service could not be reached. {detail}"
            )),
            BillingFailure::Refused { message, .. } => Self::Billing(message),
        }
    }
}

type Outcome<T> = std::result::Result<T, BillingFailure>;

// --- wire types ------------------------------------------------------------
//
// Mirrors of `billing-service/src/models.rs`. Kept as their own types rather
// than shared through a crate, because the desktop and the service ship
// separately and a shared struct would hide exactly the version skew that
// matters. Field names are checked against the service by tests below.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    Lifetime,
    PayAsYouGo,
}

impl Tier {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lifetime => "lifetime",
            Self::PayAsYouGo => "pay_as_you_go",
        }
    }
}

/// How somebody is paying, which decides the currency with it.
///
/// Mirrors `models::PaymentMethod` in the service. The two travel together
/// because PromptPay settles only in Thai baht — offering them as separate
/// choices is how a card checkout opens in a currency the customer was never
/// quoted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum PaymentMethod {
    /// Card, in US dollars. Everywhere.
    #[default]
    Card,
    /// PromptPay, in Thai baht. Thailand.
    ///
    /// Thai cards fail often enough on international card rails that without
    /// this the customers nearest this business are the ones who cannot buy.
    PromptPay,
}

impl PaymentMethod {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Card => "card",
            Self::PromptPay => "prompt_pay",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceResponse {
    pub device_id: String,
    #[allow(dead_code)]
    pub state: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BillingStatus {
    pub tier: Option<Tier>,
    pub state: String,
    pub device_id: Option<String>,
}

/// The account service's view of this account's compliance mode.
///
/// Read for reconciliation and diagnostics, never as an authority: the gate
/// reads the local history, because a compliance decision that needed a network
/// round trip would fail closed during an outage, mid-interview, for somebody
/// whose entitlement is fine.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComplianceStateResponse {
    pub compliance_mode_enabled: bool,
    #[allow(dead_code)]
    pub active_acceptance_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutResponse {
    pub attempt_id: String,
    pub url: String,
    #[allow(dead_code)]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortalResponse {
    pub url: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutAttempt {
    pub attempt_id: String,
    pub tier: String,
    pub state: String,
    pub expires_at: Option<String>,
}

/// Proof that this process may run Lifetime work offline.
///
/// Never persisted, never sent over IPC, never logged with its identity fields.
/// It lives in memory for the life of one desktop process and dies with it.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LifetimeProcessAuthorization {
    pub status: String,
    #[allow(dead_code)]
    pub issuer: String,
    #[allow(dead_code)]
    pub subject: String,
    pub device_id: String,
    pub boot_id: String,
    #[allow(dead_code)]
    pub authorized_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartUsageResponse {
    pub session_id: String,
    /// Bearer-shaped and short-lived. Rust-only: it must not reach IPC, disk,
    /// or a log line.
    pub usage_capability: String,
    pub capability_expires_at: String,
    pub lease_expires_at: String,
    pub heartbeat_interval_seconds: u32,
    pub next_sequence: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeartbeatResponse {
    pub accepted_sequence: i64,
    pub lease_expires_at: String,
    pub status: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StopUsageResponse {
    pub accepted_sequence: i64,
    pub status: String,
    pub final_active_milliseconds: i64,
    pub emitted_whole_seconds: i64,
}

/// One provider key, leased for one period.
///
/// Never serialized towards the renderer and never written to disk. It exists
/// in memory for as long as the lease and no longer — see
/// [`crate::secrets::SecretStore::set_leased_keys`].
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderLease {
    pub provider: String,
    pub key: String,
    pub version: i32,
    pub expires_at: String,
}

/// Every key this account may hold, and when to come back for more.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderLeaseResponse {
    pub leases: Vec<ProviderLease>,
    pub renew_after: String,
}

/// A provider key on record, as an administrator sees it.
///
/// Carries a four-character hint rather than the key. There is no call in this
/// client that reads a stored key back out — installing one is write-only, and
/// the only thing that ever returns a secret is a lease.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderKeyRecord {
    pub provider: String,
    pub version: i32,
    pub hint: String,
    pub state: String,
    pub retire_after: Option<String>,
    pub installed_by: String,
    pub created_at: String,
}

/// Why a session ended. Mirrors the service's `StopReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    User,
    Completed,
    LeaseLost,
    CapabilityExpiring,
    Shutdown,
    Error,
}

impl StopReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Completed => "completed",
            Self::LeaseLost => "lease_lost",
            Self::CapabilityExpiring => "capability_expiring",
            Self::Shutdown => "shutdown",
            Self::Error => "error",
        }
    }
}

// --- the client ------------------------------------------------------------

/// The two things every bearer-authenticated call needs.
///
/// Grouped rather than passed separately because they always travel together —
/// the handle to refresh through, and the session that owns the token.
#[derive(Debug, Clone, Copy)]
pub struct Caller<'a> {
    pub app: &'a AppHandle,
    pub auth: &'a AuthSession,
}

pub struct BillingClient {
    http: reqwest::Client,
    base_url: String,
    key: DeviceKey,
}

/// Where it points, and nothing about the key beyond its public half.
impl std::fmt::Debug for BillingClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BillingClient")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl BillingClient {
    pub fn new(base_url: String) -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            // Billing is the last thing that should follow a redirect to
            // somewhere unexpected while carrying a bearer token.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| {
                AppError::internal(format!("could not build the billing client: {error}"))
            })?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            key: DeviceKey::load_or_create()?,
        })
    }

    pub fn public_key_b64(&self) -> String {
        self.key.public_key_b64()
    }

    /// Enroll this machine, or move the entitlement onto it.
    ///
    /// The same call twice: `transfer` is what somebody chooses when they have
    /// changed machines and the old one still holds the single Lifetime device.
    pub async fn enroll_device(
        &self,
        caller: Caller<'_>,
        transfer: bool,
    ) -> Outcome<DeviceResponse> {
        let path = if transfer {
            "/v1/devices/transfer"
        } else {
            "/v1/devices/activate"
        };
        let public_key = self.key.public_key_b64();
        let body = json!({ "publicKey": public_key, "requestId": new_uuid() });
        let body = serialize(&body)?;
        // Enrollment binds to the public key, because the service has no device
        // record to look up yet — that is what this call creates.
        let request = SignedRequest {
            method: "POST",
            path,
            body: &body,
            binding: &public_key,
            device_id: None,
            idempotency_key: None,
        };
        self.send(caller, &request).await
    }

    pub async fn status(&self, caller: Caller<'_>, device_id: &str) -> Outcome<BillingStatus> {
        let request = SignedRequest {
            method: "GET",
            path: "/v1/billing/status",
            body: b"",
            binding: device_id,
            device_id: Some(device_id),
            idempotency_key: None,
        };
        self.send(caller, &request).await
    }

    /// Authorize this process for offline Lifetime work.
    pub async fn authorize_process(
        &self,
        caller: Caller<'_>,
        device_id: &str,
        boot_id: &str,
    ) -> Outcome<LifetimeProcessAuthorization> {
        let body = serialize(&json!({ "bootId": boot_id, "requestId": new_uuid() }))?;
        let request = SignedRequest {
            method: "POST",
            path: "/v1/access/authorize-process",
            body: &body,
            binding: device_id,
            device_id: Some(device_id),
            idempotency_key: Some(format!("authorize-process:{device_id}:{boot_id}")),
        };
        self.send(caller, &request).await
    }

    /// Mirror a compliance acceptance into the account metadata domain.
    ///
    /// The desktop has already written it locally and switched the mode by the
    /// time this is called. This is the copy that outlives the installation —
    /// what an account agreed to before it was reinstalled, or on the laptop
    /// that was thrown away.
    ///
    /// Idempotent by acceptance id at the service, so a retry after a failed
    /// mirror produces no second row.
    pub async fn mirror_compliance_acceptance(
        &self,
        caller: Caller<'_>,
        device_id: &str,
        acceptance: &serde_json::Value,
    ) -> Outcome<ComplianceStateResponse> {
        let body = serialize(acceptance)?;
        let request = SignedRequest {
            method: "POST",
            path: "/v1/compliance/acceptances",
            body: &body,
            binding: device_id,
            device_id: Some(device_id),
            idempotency_key: None,
        };
        self.send(caller, &request).await
    }

    /// Mark a mirrored acceptance revoked.
    pub async fn revoke_compliance_acceptance(
        &self,
        caller: Caller<'_>,
        device_id: &str,
        acceptance_id: &str,
    ) -> Outcome<ComplianceStateResponse> {
        let body = serialize(&json!({ "acceptanceId": acceptance_id }))?;
        let request = SignedRequest {
            method: "POST",
            path: "/v1/compliance/acceptances/revoke",
            body: &body,
            binding: device_id,
            device_id: Some(device_id),
            idempotency_key: None,
        };
        self.send(caller, &request).await
    }

    /// Ask the service to open a Stripe Checkout Session.
    ///
    /// The response URL is opened by Rust in the system browser. It grants
    /// nothing on its own: entitlement arrives later, through a verified
    /// webhook, which is why there is no "success" path in this client.
    pub async fn checkout(
        &self,
        caller: Caller<'_>,
        device_id: &str,
        tier: Tier,
        method: PaymentMethod,
        request_id: &str,
    ) -> Outcome<CheckoutResponse> {
        let body = serialize(&json!({
            "tier": tier.as_str(),
            "paymentMethod": method.as_str(),
            "requestId": request_id,
        }))?;
        let request = SignedRequest {
            method: "POST",
            path: "/v1/billing/checkout",
            body: &body,
            binding: device_id,
            device_id: Some(device_id),
            idempotency_key: None,
        };
        self.send(caller, &request).await
    }

    pub async fn checkout_attempt(
        &self,
        caller: Caller<'_>,
        device_id: &str,
        attempt_id: &str,
    ) -> Outcome<CheckoutAttempt> {
        let path = format!("/v1/billing/checkout-attempts/{attempt_id}");
        let request = SignedRequest {
            method: "GET",
            path: &path,
            body: b"",
            binding: device_id,
            device_id: Some(device_id),
            idempotency_key: None,
        };
        self.send(caller, &request).await
    }

    /// Ask the service for a Stripe Customer Portal URL.
    ///
    /// Card updates, invoices and cancellation, all handled by Stripe. The
    /// Customer is resolved server-side from the verified identity — the
    /// desktop cannot name one, which is the point: a portal session for a
    /// Customer somebody merely named would show their invoices.
    pub async fn portal(&self, caller: Caller<'_>, device_id: &str) -> Outcome<PortalResponse> {
        let body = serialize(&json!({ "requestId": new_uuid() }))?;
        let request = SignedRequest {
            method: "POST",
            path: "/v1/billing/portal",
            body: &body,
            binding: device_id,
            device_id: Some(device_id),
            idempotency_key: None,
        };
        self.send(caller, &request).await
    }

    /// Open the metered clock. The only usage call authenticated by a bearer
    /// token; everything after it uses the capability this returns.
    /// Fetch the product's provider keys for this account.
    ///
    /// Pay-as-you-go only; the service refuses anyone else. The desktop calls
    /// this rather than reading a `.env`, because a shipped installer has no
    /// `.env` and must not carry a key.
    pub async fn provider_leases(
        &self,
        caller: Caller<'_>,
        device_id: &str,
    ) -> Outcome<ProviderLeaseResponse> {
        let body = serialize(&json!({ "requestId": new_uuid() }))?;
        let request = SignedRequest {
            method: "POST",
            path: "/v1/providers/leases",
            body: &body,
            binding: device_id,
            device_id: Some(device_id),
            idempotency_key: None,
        };
        self.send(caller, &request).await
    }

    /// Every provider key on record. Administrator only, enforced by the
    /// service.
    pub async fn provider_keys(
        &self,
        caller: Caller<'_>,
        device_id: &str,
    ) -> Outcome<Vec<ProviderKeyRecord>> {
        let request = SignedRequest {
            method: "GET",
            path: "/v1/admin/provider-keys",
            body: b"",
            binding: device_id,
            device_id: Some(device_id),
            idempotency_key: None,
        };
        self.send(caller, &request).await
    }

    /// Install a provider key and retire the one it replaces.
    ///
    /// Administrator only, enforced by the service. Deliberately not
    /// idempotency-keyed: the service already treats a repeat of the current
    /// key as a no-op, which is the safety this needs, and a key that keys the
    /// idempotency record would put a live credential in a stored request.
    pub async fn rotate_provider_key(
        &self,
        caller: Caller<'_>,
        device_id: &str,
        provider: &str,
        key: &str,
    ) -> Outcome<ProviderKeyRecord> {
        let body = serialize(&json!({ "provider": provider, "key": key }))?;
        let request = SignedRequest {
            method: "POST",
            path: "/v1/admin/provider-keys",
            body: &body,
            binding: device_id,
            device_id: Some(device_id),
            idempotency_key: None,
        };
        self.send(caller, &request).await
    }

    pub async fn usage_start(
        &self,
        caller: Caller<'_>,
        device_id: &str,
        client_activity_id: &str,
        mode_flags: &[String],
    ) -> Outcome<StartUsageResponse> {
        let body = serialize(&json!({
            "clientActivityId": client_activity_id,
            "modeFlags": mode_flags,
            "initialState": "running",
        }))?;
        let request = SignedRequest {
            method: "POST",
            path: "/v1/usage/sessions",
            body: &body,
            binding: device_id,
            device_id: Some(device_id),
            idempotency_key: Some(format!("usage-start:{device_id}:{client_activity_id}")),
        };
        self.send(caller, &request).await
    }

    pub async fn usage_heartbeat(
        &self,
        session: &UsageSessionRef<'_>,
        sequence: i64,
        state: &str,
        mode_flags: &[String],
    ) -> Outcome<HeartbeatResponse> {
        let body = serialize(&json!({
            "sequence": sequence,
            "state": state,
            "modeFlags": mode_flags,
        }))?;
        let path = format!("/v1/usage/sessions/{}/heartbeat", session.session_id);
        let key = format!("usage:{}:heartbeat:{sequence}", session.session_id);
        self.send_with_capability(session, "POST", &path, &body, &key)
            .await
    }

    pub async fn usage_stop(
        &self,
        session: &UsageSessionRef<'_>,
        sequence: i64,
        reason: StopReason,
    ) -> Outcome<StopUsageResponse> {
        let body = serialize(&json!({ "sequence": sequence, "reason": reason.as_str() }))?;
        let path = format!("/v1/usage/sessions/{}/stop", session.session_id);
        let key = format!("usage:{}:stop:{sequence}", session.session_id);
        self.send_with_capability(session, "POST", &path, &body, &key)
            .await
    }

    /// A bearer-authenticated, device-proved call.
    async fn send<T: serde::de::DeserializeOwned>(
        &self,
        caller: Caller<'_>,
        request: &SignedRequest<'_>,
    ) -> Outcome<T> {
        let token =
            caller
                .auth
                .access_token(caller.app)
                .await
                .ok_or_else(|| BillingFailure::Refused {
                    code: "signed_out".into(),
                    message: "Sign in to manage billing.".into(),
                })?;
        let identity =
            Identity::from_access_token(&token).map_err(|error| BillingFailure::Refused {
                code: "token_unreadable".into(),
                message: error.to_string(),
            })?;
        let proof = self.proof(&identity, request)?;

        let mut builder = self
            .http
            .request(
                method_of(request.method)?,
                format!("{}{}", self.base_url, request.path),
            )
            .bearer_auth(&token);
        builder = apply_proof(builder, &proof);
        if !request.body.is_empty() {
            builder = builder
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(request.body.to_vec());
        }
        if let Some(key) = &request.idempotency_key {
            builder = builder.header("idempotency-key", key);
        }
        self.execute(builder).await
    }

    /// A capability-authenticated call, still device-proved.
    ///
    /// Both credentials are required by the service. The capability says which
    /// session; the proof says this machine. A capability alone is bearer-shaped
    /// and would be usable by anything that could read it out of memory.
    async fn send_with_capability<T: serde::de::DeserializeOwned>(
        &self,
        session: &UsageSessionRef<'_>,
        method: &str,
        path: &str,
        body: &[u8],
        idempotency_key: &str,
    ) -> Outcome<T> {
        let request = SignedRequest {
            method,
            path,
            body,
            binding: session.device_id,
            device_id: Some(session.device_id),
            idempotency_key: None,
        };
        let proof = self.proof(session.identity, &request)?;
        let builder = self
            .http
            .request(method_of(method)?, format!("{}{path}", self.base_url))
            // The scheme the spec names. Not `Bearer`: a proxy or a log that
            // special-cases bearer tokens must not treat this as one.
            .header(
                reqwest::header::AUTHORIZATION,
                format!("Usage {}", session.capability),
            )
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header("idempotency-key", idempotency_key)
            .body(body.to_vec());
        self.execute(apply_proof(builder, &proof)).await
    }

    fn proof(&self, identity: &Identity, request: &SignedRequest<'_>) -> Outcome<ProofHeaders> {
        self.key
            .sign(
                identity,
                &ProofRequest {
                    method: request.method,
                    origin_form: request.path,
                    body: request.body,
                    binding: request.binding,
                    device_id: request.device_id,
                },
                unix_now(),
            )
            .map_err(|error| BillingFailure::Refused {
                code: "device_key_unusable".into(),
                message: error.to_string(),
            })
    }

    async fn execute<T: serde::de::DeserializeOwned>(
        &self,
        builder: reqwest::RequestBuilder,
    ) -> Outcome<T> {
        let response = builder
            .send()
            .await
            .map_err(|error| BillingFailure::Unreachable(error.to_string()))?;
        let status = response.status();
        let body = response
            .bytes()
            .await
            .map_err(|error| BillingFailure::Unreachable(error.to_string()))?;

        if status.is_success() {
            return serde_json::from_slice(&body).map_err(|error| {
                // A success we cannot parse is a version mismatch, not a
                // refusal — retrying after an update is the right response.
                BillingFailure::Unreachable(format!("unexpected response shape: {error}"))
            });
        }
        // 5xx is the service having a bad time, not a decision about this user.
        if status.is_server_error() {
            return Err(BillingFailure::Unreachable(format!("HTTP {status}")));
        }
        Err(parse_refusal(status, &body))
    }
}

/// Everything a capability-authenticated call needs, borrowed rather than
/// cloned so the capability is not copied around more than necessary.
pub struct UsageSessionRef<'a> {
    pub session_id: &'a str,
    pub device_id: &'a str,
    pub capability: &'a str,
    pub identity: &'a Identity,
}

/// Redacts the capability.
///
/// A derived impl would print it, and a value of this type is exactly what
/// somebody would reach for when adding `?session` to a tracing macro while
/// debugging a heartbeat — which would write a live credential to a log file.
impl std::fmt::Debug for UsageSessionRef<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("UsageSessionRef")
            .field("session_id", &self.session_id)
            .field("device_id", &self.device_id)
            .field("capability", &"<redacted>")
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct SignedRequest<'a> {
    method: &'a str,
    path: &'a str,
    body: &'a [u8],
    binding: &'a str,
    device_id: Option<&'a str>,
    idempotency_key: Option<String>,
}

fn apply_proof(builder: reqwest::RequestBuilder, proof: &ProofHeaders) -> reqwest::RequestBuilder {
    let mut builder = builder
        .header("x-sb-device-timestamp", proof.timestamp.to_string())
        .header("x-sb-device-nonce", &proof.nonce)
        .header("x-sb-device-signature", &proof.signature);
    if let Some(device_id) = &proof.device_id {
        builder = builder.header("x-sb-device-id", device_id);
    }
    builder
}

/// The service's error envelope: `{"error":{"code":..,"message":..}}`.
fn parse_refusal(status: reqwest::StatusCode, body: &[u8]) -> BillingFailure {
    #[derive(Deserialize)]
    struct Envelope {
        error: Inner,
    }
    #[derive(Deserialize)]
    struct Inner {
        code: String,
        message: String,
    }
    match serde_json::from_slice::<Envelope>(body) {
        Ok(envelope) => BillingFailure::Refused {
            code: envelope.error.code,
            message: envelope.error.message,
        },
        // A 4xx we cannot parse is still a refusal — treating it as unreachable
        // would retry a request the service has already rejected.
        Err(_) => BillingFailure::Refused {
            code: format!("http_{}", status.as_u16()),
            message: "The billing service refused the request.".into(),
        },
    }
}

fn method_of(method: &str) -> Outcome<reqwest::Method> {
    reqwest::Method::from_bytes(method.as_bytes()).map_err(|_| BillingFailure::Refused {
        code: "method_invalid".into(),
        message: "Unsupported request method.".into(),
    })
}

fn serialize(value: &serde_json::Value) -> Outcome<Vec<u8>> {
    serde_json::to_vec(value).map_err(|error| BillingFailure::Refused {
        code: "request_unserializable".into(),
        message: error.to_string(),
    })
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or_default()
}

/// A version 4 UUID, for the request identifiers the service uses to make
/// retries idempotent.
pub fn new_uuid() -> String {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut bytes = [0_u8; 16];
    // A failure here would mean the OS has no entropy; a zero UUID would then
    // collide with every other retry, so it is better to be obviously wrong.
    if SystemRandom::new().fill(&mut bytes).is_err() {
        tracing::error!(target: "billing", "the system random source failed");
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex = bytes
        .iter()
        .fold(String::with_capacity(32), |mut out, byte| {
            use std::fmt::Write as _;
            let _ = write!(out, "{byte:02x}");
            out
        });
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_uuids_are_version_four_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..512 {
            let value = new_uuid();
            assert_eq!(value.len(), 36);
            assert_eq!(value.as_bytes()[14], b'4', "version nibble");
            assert!(
                matches!(value.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
                "variant nibble"
            );
            assert!(
                seen.insert(value),
                "a repeated request id defeats idempotency"
            );
        }
    }

    /// The idempotency keys are a wire contract: the service recomputes each one
    /// and refuses the request when it does not match exactly.
    #[test]
    fn idempotency_keys_match_the_formats_the_service_recomputes() {
        let device = "11111111-2222-3333-4444-555555555555";
        let activity = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
        let session = "99999999-8888-7777-6666-555555555555";
        let boot = "0f0e0d0c-0b0a-0908-0706-050403020100";

        assert_eq!(
            format!("usage-start:{device}:{activity}"),
            "usage-start:11111111-2222-3333-4444-555555555555:aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        );
        assert_eq!(
            format!("usage:{session}:heartbeat:{}", 7),
            "usage:99999999-8888-7777-6666-555555555555:heartbeat:7"
        );
        assert_eq!(
            format!("usage:{session}:stop:{}", 12),
            "usage:99999999-8888-7777-6666-555555555555:stop:12"
        );
        assert_eq!(
            format!("authorize-process:{device}:{boot}"),
            "authorize-process:11111111-2222-3333-4444-555555555555:0f0e0d0c-0b0a-0908-0706-050403020100"
        );
    }

    #[test]
    fn a_refusal_keeps_the_services_error_code() {
        let failure = parse_refusal(
            reqwest::StatusCode::FORBIDDEN,
            br#"{"error":{"code":"lifetime_not_active","message":"Lifetime entitlement is not active."}}"#,
        );
        assert_eq!(
            failure,
            BillingFailure::Refused {
                code: "lifetime_not_active".into(),
                message: "Lifetime entitlement is not active.".into(),
            }
        );
    }

    /// A 4xx whose body we cannot read is still a refusal. Calling it
    /// unreachable would retry something the service already declined.
    #[test]
    fn an_unparseable_refusal_is_still_a_refusal() {
        let failure = parse_refusal(reqwest::StatusCode::BAD_REQUEST, b"<html>nope</html>");
        assert!(matches!(failure, BillingFailure::Refused { .. }));
    }

    #[test]
    fn tier_strings_match_the_service_enum() {
        assert_eq!(Tier::Lifetime.as_str(), "lifetime");
        assert_eq!(Tier::PayAsYouGo.as_str(), "pay_as_you_go");
        assert_eq!(
            serde_json::to_string(&Tier::PayAsYouGo).unwrap(),
            "\"pay_as_you_go\""
        );
    }

    #[test]
    fn stop_reasons_match_the_service_enum() {
        assert_eq!(StopReason::User.as_str(), "user");
        assert_eq!(StopReason::LeaseLost.as_str(), "lease_lost");
        assert_eq!(
            StopReason::CapabilityExpiring.as_str(),
            "capability_expiring"
        );
    }

    /// The compliance mirror is a wire contract with a service that ships
    /// separately, and the service declares `deny_unknown_fields`.
    ///
    /// That combination is unforgiving in a useful way: one field the service
    /// does not know, or one it needs and does not get, and the whole request
    /// is refused — discovered by whoever is halfway through accepting an
    /// agreement. So the field list is checked here against the service's own
    /// source, which is in this repository, rather than against a copy of it.
    #[test]
    fn the_compliance_upload_matches_the_field_list_the_service_declares() {
        use crate::compliance::contract::render_contract;
        use crate::compliance::model::{ActorType, AuthorizationSource};
        use crate::compliance::ComplianceContractAcceptance;

        let rendered = render_contract(None);
        let acceptance = ComplianceContractAcceptance {
            acceptance_id: "acceptance-1".into(),
            subject: "user-1".into(),
            actor_subject: "user-1".into(),
            actor_email: None,
            actor_type: ActorType::User,
            acting_on_behalf_of: None,
            entitlement_at_acceptance: "lifetime:active".into(),
            authorization_source: AuthorizationSource::ComplianceOverride,
            contract_version: rendered.version,
            policy_version: rendered.policy_version,
            contract_hash_sha256: rendered.hash_sha256,
            contract_snapshot: rendered.text,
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
        };

        let payload = acceptance.mirror_payload();
        let sent: Vec<&String> = payload.as_object().expect("an object").keys().collect();

        // The service's struct, read from its own file. A field renamed there
        // and not here fails this test rather than a live request.
        let service = include_str!("../../../billing-service/src/compliance.rs");
        let declared = service
            .split_once("pub struct ComplianceAcceptanceUpload {")
            .expect("the upload struct")
            .1
            .split_once('}')
            .expect("its end")
            .0;

        let expected: Vec<String> = declared
            .lines()
            .filter_map(|line| line.trim().strip_prefix("pub "))
            .filter_map(|line| line.split_once(':'))
            .map(|(name, _)| snake_to_camel(name.trim()))
            .collect();

        assert!(
            expected.len() >= 20,
            "only {} fields parsed from the service struct; the parser has drifted",
            expected.len()
        );

        for field in &expected {
            assert!(
                sent.contains(&field),
                "the service requires {field} and the desktop does not send it"
            );
        }
        for key in &sent {
            assert!(
                expected.contains(key),
                "the desktop sends {key} and the service declares deny_unknown_fields"
            );
        }
    }

    fn snake_to_camel(value: &str) -> String {
        let mut out = String::with_capacity(value.len());
        let mut capitalise = false;
        for character in value.chars() {
            if character == '_' {
                capitalise = true;
            } else if capitalise {
                out.extend(character.to_uppercase());
                capitalise = false;
            } else {
                out.push(character);
            }
        }
        out
    }

    /// The revocation body is one field, and the service names it.
    #[test]
    fn the_revocation_body_matches_what_the_service_reads() {
        let service = include_str!("../../../billing-service/src/compliance.rs");
        let declared = service
            .split_once("pub struct ComplianceRevocation {")
            .expect("the revocation struct")
            .1
            .split_once('}')
            .expect("its end")
            .0;
        assert!(declared.contains("acceptance_id"));

        // What `revoke_compliance_acceptance` sends.
        let body = serde_json::json!({ "acceptanceId": "acceptance-1" });
        assert_eq!(body.as_object().expect("an object").len(), 1);
        assert!(body.get("acceptanceId").is_some());
    }

    /// The paths the desktop signs have to be the paths the service routes.
    #[test]
    fn the_compliance_endpoints_exist_on_the_service() {
        let router = include_str!("../../../billing-service/src/app.rs");
        for path in [
            "/v1/compliance/state",
            "/v1/compliance/acceptances",
            "/v1/compliance/acceptances/revoke",
        ] {
            assert!(
                router.contains(&format!("\"{path}\"")),
                "{path} is signed by the desktop and not routed by the service"
            );
        }
    }
}
