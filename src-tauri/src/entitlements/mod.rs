//! What the signed-in JobBlynt account may do, as the server decides it.
//!
//! Signing in proves who somebody is; it grants nothing. Everything this
//! module answers comes from the accounts service (`/jb-auth/jbw/*`), which
//! resolves the plan, promotions, overrides and quotas on its own clock. The
//! desktop keeps a short-lived copy for the UI and for quick refusals, and
//! never treats that copy as the authority for anything that costs money:
//!
//! * a Live Interview or a Training session is a **server lease** — started
//!   here, charged by the server between heartbeats, never past the lease;
//! * every model call goes through the JobBlynt gateway with the account's
//!   access token, where the server picks the base keys or the account's own
//!   key and meters it (see `SecretStore::set_hosted`);
//! * the account's own keys are sent once to the server, validated there and
//!   stored encrypted; this machine keeps no copy.
//!
//! Nothing token-shaped is logged, and the renderer only ever receives the
//! snapshot, which the server already stripped of anything internal.
//!
//! # Metering policy (Permissions_app.md §8)
//!
//! What is metered is the *running feature*, never the window:
//!
//! * **Minimised or in the background** — metered. An interview normally runs
//!   with the main window out of the way (the ticker and the answer window are
//!   the interface), so a hidden window is still an interview in progress.
//! * **Paused** (Pause in the strip, or training paused) — not metered. The
//!   lease ends at the pause and a new one starts at Resume.
//! * **Idle, asleep, crashed, killed or offline** — the heartbeats stop, the
//!   server charges up to the last lease (45 s by default) and no further, and
//!   the session ends. After three missed beats the app stops the feature
//!   itself rather than run unmetered.
//! * **Restart or sign-in again** — never resets anything: usage lives in the
//!   server's buckets, not on this machine.
//!
//! A per-session ceiling (`max_session_seconds`, per plan or promotion) ends a
//! session left running by mistake.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Emitter as _, Manager as _};
use tokio::sync::Mutex;

use crate::error::{AppError, Result};

pub mod ledger;

/// Emitted whenever a fresh snapshot arrives.
pub const CHANGED_EVENT: &str = "entitlements://changed";
/// Emitted on every accepted heartbeat of a metered session.
pub const SESSION_EVENT: &str = "entitlements://session";
/// Emitted when the server ends a metered session (allowance used, promotion
/// over, access revoked, lease lost).
pub const STOPPED_EVENT: &str = "entitlements://stopped";

/// A snapshot older than this is fetched again before a decision relies on it.
const FALLBACK_TTL: Duration = Duration::from_secs(30);
/// How many heartbeats may fail in a row before a session is stopped because
/// it can no longer be metered.
const MAX_MISSED_BEATS: u32 = 3;
/// The Community Edition's local snapshot never goes stale.
const COMMUNITY_TTL: Duration = Duration::from_secs(315_360_000);

/// The two features that are metered by session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Feature {
    Live,
    Training,
}

impl Feature {
    pub const fn permission(self) -> &'static str {
        match self {
            Self::Live => "interview.live",
            Self::Training => "training.use",
        }
    }
}

/// What the renderer is shown about a running metered session.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionView {
    pub feature: Feature,
    pub permission: &'static str,
    pub provider_mode: String,
    pub unlimited: bool,
    pub remaining_seconds: Option<i64>,
    pub active_seconds: i64,
    pub warn: Option<i64>,
}

/// What the renderer is shown when the server ended a session.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoppedView {
    pub feature: Feature,
    pub permission: &'static str,
    pub code: String,
    pub message: String,
    pub continue_with_own_key: bool,
}

struct Running {
    id: String,
    task: JoinHandle<()>,
    view: SessionView,
}

struct Cached {
    snapshot: Value,
    at: Instant,
    ttl: Duration,
}

pub struct Entitlements {
    http: reqwest::Client,
    base: String,
    cached: std::sync::RwLock<Option<Cached>>,
    running: Mutex<HashMap<Feature, Running>>,
    /// One lease is opened or closed at a time. Opening is a request to the
    /// server between "is one running" and "this one is": without the gate two
    /// starts both opened a lease and the first was never closed or heard from
    /// again, and a stop that arrived in between found nothing to stop.
    gate: Mutex<()>,
    /// JobBlynt Interview Training: the per-job time ledger shared with Monica (see `ledger.rs`).
    pub ledger: ledger::Ledger,
}

impl std::fmt::Debug for Entitlements {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entitlements")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

/// The words for a refusal, by the server's code. The server never sends
/// internal detail; this turns its machine-readable code into a sentence.
pub fn message_for(code: &str) -> &'static str {
    match code {
        "DENY_PLAN" => "JBWhisper is locked on the free plan. Choose Essentials or Premium to use it.",
        "DENY_PROMOTION_EXPIRED" => "Your promotion has ended. Choose Essentials or Premium to keep using JBWhisper.",
        "DENY_TIME_QUOTA" => "Your plan's included minutes are used. Add your own API key under Models, or choose a new plan.",
        "DENY_TOKEN_QUOTA" => "Your plan's included AI allowance is used. Add your own API key under Models, or choose a new plan.",
        "DENY_PRODUCT_INVARIANT" => "Full Live Interview comes with Essentials and Premium.",
        "DENY_PROVIDER" => "No AI provider is available for this account right now. Add your own API key under Models.",
        "DENY_ACCOUNT" => "This JobBlynt account is not active.",
        "DENY_ADMIN_ONLY" => "That is for administrators only.",
        "LEASE_LOST" => "The connection to JobBlynt was lost, so the session was stopped.",
        "signin_required" => "Sign in to JBWhisper again.",
        crate::edition::DENY_CODE => crate::edition::DENY_MESSAGE,
        "NEED_KAGGLE_TOKEN" => "Add your own Kaggle API token in Settings to use the live avatar.",
        _ => "Not available on this plan right now.",
    }
}

fn denied(code: &str) -> AppError {
    AppError::Entitlement {
        code: code.to_owned(),
        message: message_for(code).to_owned(),
    }
}

fn unreachable() -> AppError {
    AppError::BillingUnreachable(
        "JobBlynt cannot be reached, so this cannot start right now. Check the connection and try again.".to_owned(),
    )
}

impl Entitlements {
    /// `issuer` is the accounts service the app signs in with, e.g.
    /// `https://jb.qendryx.com/jb-auth`; the entitlement endpoints and the AI
    /// gateway live under it.
    pub fn new(issuer: &str) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()
                .unwrap_or_default(),
            base: issuer.trim_end_matches('/').to_owned(),
            // Community Edition: the local snapshot, from the first moment.
            cached: std::sync::RwLock::new(crate::edition::COMMUNITY.then(|| Cached {
                snapshot: crate::edition::snapshot(),
                at: Instant::now(),
                ttl: COMMUNITY_TTL,
            })),
            running: Mutex::new(HashMap::new()),
            gate: Mutex::new(()),
            ledger: ledger::Ledger::default(),
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// The gateway base URL for a cloud provider, in the shape its client
    /// already expects (`…/v1`).
    pub fn gateway_url(&self, provider: &str) -> String {
        format!("{}/jbw/ai/{provider}/v1", self.base)
    }

    /// The last snapshot, whatever its age. For display only.
    pub fn snapshot(&self) -> Option<Value> {
        self.cached
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|c| c.snapshot.clone())
    }

    fn fresh(&self) -> Option<Value> {
        let held = self
            .cached
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        held.as_ref()
            .filter(|c| c.at.elapsed() < c.ttl)
            .map(|c| c.snapshot.clone())
    }

    pub fn is_stale(&self) -> bool {
        self.fresh().is_none()
    }

    pub fn clear(&self) {
        *self
            .cached
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    /// Community Edition: rebuild the local snapshot (after the Kaggle token changed) and tell the window.
    pub fn refresh_local(&self, app: Option<&AppHandle>) -> Value {
        let snapshot = crate::edition::snapshot();
        *self
            .cached
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Cached {
            snapshot: snapshot.clone(),
            at: Instant::now(),
            ttl: COMMUNITY_TTL,
        });
        if let Some(app) = app {
            let _ = app.emit(CHANGED_EVENT, &snapshot);
        }
        snapshot
    }

    /// Ask the server again.
    pub async fn refresh(&self, app: Option<&AppHandle>, token: &str) -> Result<Value> {
        if crate::edition::COMMUNITY {
            let _ = token;
            return Ok(self.refresh_local(app));
        }
        let response = self
            .http
            .get(format!("{}/jbw/entitlements", self.base))
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| unreachable())?;
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            return Err(AppError::NotSignedIn);
        }
        if !response.status().is_success() {
            return Err(unreachable());
        }
        let snapshot: Value = response.json().await.map_err(|_| unreachable())?;
        let ttl = snapshot
            .get("ttlSeconds")
            .and_then(Value::as_u64)
            .map_or(FALLBACK_TTL, Duration::from_secs);
        *self
            .cached
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Cached {
            snapshot: snapshot.clone(),
            at: Instant::now(),
            ttl,
        });
        if let Some(app) = app {
            let _ = app.emit(CHANGED_EVENT, &snapshot);
        }
        Ok(snapshot)
    }

    /// Whether `permission` is allowed, from a snapshot no older than its TTL.
    ///
    /// Deny by default: no snapshot and no way to get one is a refusal.
    pub async fn require(&self, app: &AppHandle, permission: &str) -> Result<()> {
        let snapshot = match self.fresh() {
            Some(snapshot) => snapshot,
            None => {
                let token = access_token(app).await.ok_or(AppError::NotSignedIn)?;
                self.refresh(Some(app), &token).await?
            }
        };
        let entry = snapshot.get("permissions").and_then(|p| p.get(permission));
        let allowed = entry
            .and_then(|e| e.get("allowed"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if allowed {
            return Ok(());
        }
        let code = entry
            .and_then(|e| e.get("reason"))
            .and_then(Value::as_str)
            .unwrap_or("DENY_PERMISSION");
        Err(denied(code))
    }

    /// The account's own-key state for a provider, from the snapshot.
    pub fn own_key(&self, provider: &str) -> Option<(String, bool)> {
        let s = self.snapshot()?;
        let b = s.get("byok")?.get(provider)?;
        let status = b.get("status")?.as_str()?.to_owned();
        let preferred = b.get("preferred").and_then(Value::as_bool).unwrap_or(false);
        Some((status, preferred))
    }

    pub fn allowed(&self, permission: &str) -> bool {
        self.snapshot()
            .and_then(|s| {
                s.get("permissions")?
                    .get(permission)?
                    .get("allowed")?
                    .as_bool()
            })
            .unwrap_or(false)
    }

    // --------------------------------------------------------------------------------------------- metering

    /// Open a server lease for a metered feature and keep it alive.
    ///
    /// Refused here when the server refuses; the refusal carries the server's
    /// code. A second start of a feature already running is a no-op.
    pub async fn start(
        self: &Arc<Self>,
        app: &AppHandle,
        feature: Feature,
        local: bool,
    ) -> Result<()> {
        // Community Edition: nothing is metered; Training is a Pro feature.
        if crate::edition::COMMUNITY {
            return match feature {
                Feature::Training => Err(crate::edition::denied()),
                Feature::Live => Ok(()),
            };
        }
        let _gate = self.gate.lock().await;
        if self.running.lock().await.contains_key(&feature) {
            return Ok(());
        }
        let token = access_token(app).await.ok_or(AppError::NotSignedIn)?;
        let mut body = serde_json::json!({ "permission": feature.permission() });
        if local {
            body["providerMode"] = Value::from("local");
        }
        let response = self
            .http
            .post(format!("{}/jbw/sessions", self.base))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|_| unreachable())?;
        let status = response.status();
        let data: Value = response.json().await.unwrap_or(Value::Null);
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err(AppError::NotSignedIn);
        }
        if !status.is_success() {
            let code = data
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("DENY_PERMISSION");
            // The snapshot is out of date if the server just refused something it allowed.
            let _ = self.refresh(Some(app), &token).await;
            return Err(denied(code));
        }
        let id = data
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if id.is_empty() {
            return Err(unreachable());
        }
        let every = Duration::from_secs(
            data.get("heartbeatSeconds")
                .and_then(Value::as_u64)
                .unwrap_or(15)
                .clamp(5, 60),
        );
        let view = SessionView {
            feature,
            permission: feature.permission(),
            provider_mode: data
                .get("providerMode")
                .and_then(Value::as_str)
                .unwrap_or("hosted")
                .to_owned(),
            unlimited: data
                .get("unlimited")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            remaining_seconds: data.get("remainingSeconds").and_then(Value::as_i64),
            active_seconds: 0,
            warn: None,
        };
        let _ = app.emit(SESSION_EVENT, &view);
        tracing::info!(target: "entitlements", ?feature, provider = %view.provider_mode, "metered session started");

        let me = Arc::clone(self);
        let handle = app.clone();
        let session = id.clone();
        let task = tauri::async_runtime::spawn(async move {
            me.beat_loop(handle, feature, session, every).await
        });
        self.running
            .lock()
            .await
            .insert(feature, Running { id, task, view });
        let _ = self.refresh(Some(app), &token).await;
        Ok(())
    }

    async fn beat_loop(
        self: Arc<Self>,
        app: AppHandle,
        feature: Feature,
        id: String,
        every: Duration,
    ) {
        let mut missed = 0u32;
        loop {
            tokio::time::sleep(every).await;
            let Some(token) = access_token(&app).await else {
                missed += 1;
                if missed >= MAX_MISSED_BEATS {
                    break self
                        .end_from_server(&app, feature, "LEASE_LOST", false)
                        .await;
                }
                continue;
            };
            let reply = self
                .http
                .post(format!("{}/jbw/sessions/{id}/beat", self.base))
                .bearer_auth(&token)
                .send()
                .await;
            let data: Value = match reply {
                Ok(r) if r.status().is_success() => r.json().await.unwrap_or(Value::Null),
                _ => {
                    missed += 1;
                    if missed >= MAX_MISSED_BEATS {
                        break self
                            .end_from_server(&app, feature, "LEASE_LOST", false)
                            .await;
                    }
                    continue;
                }
            };
            missed = 0;
            let status = data
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("stopped");
            if status != "active" {
                let code = data
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("STOPPED")
                    .to_owned();
                let own = data
                    .get("continueWithOwnKey")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                break self.end_from_server(&app, feature, &code, own).await;
            }
            let mut running = self.running.lock().await;
            if let Some(r) = running.get_mut(&feature) {
                r.view.remaining_seconds = data.get("remainingSeconds").and_then(Value::as_i64);
                r.view.active_seconds = data
                    .get("activeSeconds")
                    .and_then(Value::as_i64)
                    .unwrap_or(r.view.active_seconds);
                r.view.warn = data.get("warn").and_then(Value::as_i64);
                let _ = app.emit(SESSION_EVENT, &r.view);
            }
        }
    }

    /// The server ended the session: tell the renderer why, and stop the
    /// feature gracefully — the same path as the Stop button, so nothing that
    /// was written is lost.
    async fn end_from_server(
        &self,
        app: &AppHandle,
        feature: Feature,
        code: &str,
        continue_with_own_key: bool,
    ) {
        self.running.lock().await.remove(&feature);
        tracing::info!(target: "entitlements", ?feature, code, "the server ended a metered session");
        let _ = app.emit(
            STOPPED_EVENT,
            StoppedView {
                feature,
                permission: feature.permission(),
                code: code.to_owned(),
                message: if code == "STOPPED" {
                    "The session ended.".to_owned()
                } else {
                    message_for(code).to_owned()
                },
                continue_with_own_key,
            },
        );
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let state = app.state::<crate::state::AppState>();
            let result = match feature {
                Feature::Live => crate::ipc::stop_conversation(app.clone(), state).await,
                Feature::Training => {
                    // The Live interviewer runs on this lease too, with or
                    // without a training session beside it. It used to keep
                    // talking after the lease was gone: two paid voice
                    // sessions nothing was metering any more.
                    crate::ipc::end_live_duplex(&app).await;
                    crate::ipc::stop_training(app.clone(), state)
                        .await
                        .map(|_| ())
                }
            };
            if let Err(error) = result {
                tracing::warn!(target: "entitlements", %error, "could not stop the feature the server ended");
            }
            if let Some(token) = access_token(&app).await {
                let state = app.state::<crate::state::AppState>();
                let _ = state.entitlements.refresh(Some(&app), &token).await;
            }
        });
    }

    /// End a metered session from this side (Stop, pause, a failed start).
    pub async fn stop(&self, app: &AppHandle, feature: Feature) {
        if crate::edition::COMMUNITY {
            return;
        }
        let _gate = self.gate.lock().await;
        let Some(running) = self.running.lock().await.remove(&feature) else {
            return;
        };
        running.task.abort();
        if let Some(token) = access_token(app).await {
            let _ = self
                .http
                .post(format!("{}/jbw/sessions/{}/stop", self.base, running.id))
                .bearer_auth(&token)
                .send()
                .await;
            let _ = self.refresh(Some(app), &token).await;
        }
        tracing::info!(target: "entitlements", ?feature, "metered session stopped");
    }

    pub async fn is_running(&self, feature: Feature) -> bool {
        self.running.lock().await.contains_key(&feature)
    }

    pub async fn sessions(&self) -> Vec<SessionView> {
        self.running
            .lock()
            .await
            .values()
            .map(|r| r.view.clone())
            .collect()
    }

    /// Stop everything, e.g. on sign-out.
    pub async fn stop_all(&self, app: &AppHandle) {
        for feature in [Feature::Live, Feature::Training] {
            self.stop(app, feature).await;
        }
        let _ = self.ledger_finish(app, "end").await;
        if !crate::edition::COMMUNITY {
            self.clear();
        }
    }

    // --------------------------------------------------------------------------------------------- own keys

    /// Send an own key to the server once: validated there, stored encrypted,
    /// never kept on this machine. Returns the masked fingerprint.
    pub async fn store_own_key(
        &self,
        app: &AppHandle,
        provider: &str,
        key: &str,
    ) -> Result<String> {
        let token = access_token(app).await.ok_or(AppError::NotSignedIn)?;
        let response = self
            .http
            .post(format!("{}/jbw/byok/validate", self.base))
            .bearer_auth(&token)
            .json(&serde_json::json!({ "provider": provider, "key": key }))
            .send()
            .await
            .map_err(|_| unreachable())?;
        let ok = response.status().is_success();
        let data: Value = response.json().await.unwrap_or(Value::Null);
        let _ = self.refresh(Some(app), &token).await;
        if !ok {
            let code = data
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("DENY_PERMISSION");
            return Err(if code == "invalid_key" {
                AppError::validation("that does not look like an API key")
            } else {
                denied(code)
            });
        }
        if data.get("status").and_then(Value::as_str) != Some("valid") {
            return Err(AppError::validation(
                "the provider did not accept that key, so it was not saved",
            ));
        }
        Ok(data
            .get("fingerprint")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned())
    }

    pub async fn remove_own_key(&self, app: &AppHandle, provider: &str) -> Result<()> {
        let token = access_token(app).await.ok_or(AppError::NotSignedIn)?;
        self.http
            .delete(format!("{}/jbw/byok?provider={provider}", self.base))
            .bearer_auth(&token)
            .send()
            .await
            .map_err(|_| unreachable())?;
        let _ = self.refresh(Some(app), &token).await;
        Ok(())
    }

    pub async fn prefer_own_keys(&self, app: &AppHandle, preferred: bool) -> Result<()> {
        let token = access_token(app).await.ok_or(AppError::NotSignedIn)?;
        let response = self
            .http
            .post(format!("{}/jbw/byok/prefer", self.base))
            .bearer_auth(&token)
            .json(&serde_json::json!({ "preferred": preferred }))
            .send()
            .await
            .map_err(|_| unreachable())?;
        let ok = response.status().is_success();
        let data: Value = response.json().await.unwrap_or(Value::Null);
        let _ = self.refresh(Some(app), &token).await;
        if !ok {
            return Err(denied(
                data.get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("DENY_PERMISSION"),
            ));
        }
        Ok(())
    }
}

/// Which permission a renderer command needs, by the same ids the server and
/// the JobBlynt admin use (`jbw_permissions`). Checked in front of the command
/// dispatcher (see `lib.rs`), so no command in these groups can be reached
/// without it — hiding a tab is never the boundary.
///
/// Commands that start a metered feature (`start_conversation`,
/// `start_training`, `start_live_duplex`) and the phone and key commands check
/// in their own bodies too, against a server lease or a server call. Status
/// readers (`*_status`) stay open: they say what exists, not what is used.
pub fn permission_for_command(command: &str) -> Option<&'static str> {
    Some(match command {
        // Interview history: past sessions, transcripts, recordings.
        "current_session"
        | "session_summary"
        | "archive_interview"
        | "recoverable_sessions"
        | "session_transcript"
        | "ingest_session"
        | "previous_run"
        | "reset_previous_run"
        | "session_cost"
        | "recording_status"
        | "unfinished_recordings"
        | "recover_recording"
        | "cleanup_recording"
        | "start_recording"
        | "stop_recording" => "interview.history",
        // Generated help during a permitted interview.
        "run_tool"
        | "record_visible_answer"
        | "set_answer_engine"
        | "set_answer_voice"
        | "set_answer_length" => "interview.ai_assistant",
        // Interview modes, Restricted Live and the authorisations behind them.
        "set_compliance_mode"
        | "accept_compliance_override"
        | "admin_accept_compliance_override"
        | "revoke_compliance_override"
        | "create_interview_authorization"
        | "recording_authorization" => "interview.compliance",
        // Training itself (the session is also a server lease).
        "start_drill"
        | "drill_step"
        | "start_calibration"
        | "calibration_advance"
        | "next_training_question"
        | "skip_training_question"
        | "import_voice_sample"
        | "train_voice_from_session"
        | "rebuild_voice_profile"
        | "answer_improvement" => "training.use",
        // What training left behind.
        "training_sessions"
        | "training_report"
        | "training_metrics"
        | "training_pairs"
        | "save_training_pair"
        | "update_training_pair"
        | "pair_analysis"
        | "set_pair_speaker"
        | "set_pair_category"
        | "set_pair_voice_approved"
        | "reject_training_pair"
        | "merge_training_pairs"
        | "reassign_training_pair"
        | "export_training_data"
        | "import_training_data"
        | "delete_training_session"
        | "reset_training_data"
        | "delete_training_entry"
        | "reindex_training_entries"
        | "category_readiness"
        | "training_plan"
        | "drill_summary"
        | "calibration_summary"
        | "voice_examples"
        | "export_voice_profile"
        | "import_voice_profile"
        | "voice_drift" => "training.history",
        // Second Brain.
        "search_vault" | "vault_notes" | "list_document_imports" => "second_brain.use",
        "set_vault_path" | "rescan_vault" | "embed_notes" | "delete_vault_notes"
        | "ingest_document" => "second_brain.manage",
        // The phone controls on the Diagnostics page.
        "bridge_devices" => "phone.diagnostics",
        // Capture outside a metered session still needs the app.
        "start_audio" | "start_transcription" | "capture_screen_now" | "manual_screen_active" => {
            "app.access"
        }
        _ => return None,
    })
}

/// The decision from the snapshot already held, without waiting.
///
/// `None` when there is no snapshot yet: the caller then asks the server
/// before deciding, rather than guessing either way.
pub fn quick_decision(
    entitlements: &Entitlements,
    permission: &str,
) -> Option<std::result::Result<(), AppError>> {
    let snapshot = entitlements.snapshot()?;
    let entry = snapshot.get("permissions").and_then(|p| p.get(permission));
    if entry
        .and_then(|e| e.get("allowed"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        return Some(Ok(()));
    }
    let code = entry
        .and_then(|e| e.get("reason"))
        .and_then(Value::as_str)
        .unwrap_or("DENY_PERMISSION");
    Some(Err(denied(code)))
}

/// The account's current access token, refreshed when it is about to expire.
pub async fn access_token(app: &AppHandle) -> Option<String> {
    let state = app.state::<crate::state::AppState>();
    state.auth.access_token(app).await
}

/// Keep the gateway credential and the snapshot current while somebody is
/// signed in; clear both on sign-out. Runs for the life of the process.
pub fn spawn_keeper(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut last_token: Option<String> = None;
        loop {
            let state = app.state::<crate::state::AppState>();
            if state.auth.is_signed_in().await {
                if let Some(token) = state.auth.access_token(&app).await {
                    if last_token.as_deref() != Some(token.as_str()) {
                        state.secrets.set_hosted(Some(crate::secrets::HostedRoute {
                            token: token.clone(),
                            base: state.entitlements.base().to_owned(),
                        }));
                        last_token = Some(token.clone());
                    }
                    if state.entitlements.is_stale() {
                        match state.entitlements.refresh(Some(&app), &token).await {
                            Ok(_) => {
                                // A mirror left on from an earlier plan closes when the plan no
                                // longer includes it.
                                if state.bridge.is_running()
                                    && !state.entitlements.allowed("phone.connect")
                                {
                                    tracing::info!(target: "entitlements", "closing the phone mirror: not on this plan");
                                    crate::bridge::host::disable(&app);
                                }
                            }
                            Err(error) => {
                                tracing::debug!(target: "entitlements", %error, "could not refresh entitlements")
                            }
                        }
                    }
                }
            } else if last_token.take().is_some() {
                state.secrets.set_hosted(None);
                state.entitlements.stop_all(&app).await;
                let _ = app.emit(CHANGED_EVENT, Value::Null);
            }
            // Quick until the first route is set, so nothing started right after
            // sign-in runs without a provider; then every five seconds.
            let wait = if last_token.is_none() {
                Duration::from_millis(500)
            } else {
                Duration::from_secs(5)
            };
            tokio::time::sleep(wait).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_refusal_has_words_and_none_leak_detail() {
        for code in [
            "DENY_PLAN",
            "DENY_PERMISSION",
            "DENY_PROMOTION_EXPIRED",
            "DENY_TIME_QUOTA",
            "DENY_TOKEN_QUOTA",
            "DENY_ACCOUNT",
            "DENY_PRODUCT_INVARIANT",
            "DENY_PROVIDER",
            "DENY_ADMIN_ONLY",
            "LEASE_LOST",
        ] {
            let message = message_for(code);
            assert!(!message.is_empty());
            assert!(!message.contains("DENY_"), "{code} leaks its code");
        }
        // Unknown codes are refused in general terms, never echoed.
        assert!(!message_for("SOMETHING_INTERNAL").contains("INTERNAL"));
    }

    #[test]
    fn the_gateway_sits_under_the_issuer_in_the_shape_clients_expect() {
        let e = Entitlements::new("https://jb.qendryx.com/jb-auth/");
        assert_eq!(
            e.gateway_url("openai"),
            "https://jb.qendryx.com/jb-auth/jbw/ai/openai/v1"
        );
        assert_eq!(
            e.gateway_url("openrouter"),
            "https://jb.qendryx.com/jb-auth/jbw/ai/openrouter/v1"
        );
    }

    /// The command gate uses the server's permission ids and nothing else, and
    /// the groups the product sells are all behind it.
    #[test]
    fn every_gated_command_names_a_real_permission() {
        const CATALOG: &[&str] = &[
            "app.access",
            "account.manage",
            "billing.view",
            "billing.purchase",
            "interview.live",
            "interview.ai_assistant",
            "interview.compliance",
            "interview.history",
            "training.use",
            "training.history",
            "second_brain.use",
            "second_brain.manage",
            "resume.view",
            "resume.generate",
            "resume.manage",
            "phone.connect",
            "phone.diagnostics",
            "ai.hosted",
            "ai.byok",
            "api_key.manage",
        ];
        for command in [
            "session_transcript",
            "run_tool",
            "set_compliance_mode",
            "start_drill",
            "training_report",
            "search_vault",
            "ingest_document",
            "bridge_devices",
            "start_transcription",
        ] {
            let permission =
                permission_for_command(command).unwrap_or_else(|| panic!("{command} is not gated"));
            assert!(
                CATALOG.contains(&permission),
                "{command} -> {permission} is not a catalog id"
            );
        }
        // Status readers and sign-in stay reachable, so a locked account can see why.
        for open in [
            "auth_status",
            "auth_sign_in",
            "entitlements_status",
            "credential_status",
            "app_info",
            "training_status",
        ] {
            assert!(
                permission_for_command(open).is_none(),
                "{open} must stay open"
            );
        }
    }

    #[test]
    #[ignore = "Community Edition: no JobBlynt sign-in gate or server snapshot"]
    fn nothing_is_allowed_without_a_snapshot() {
        let e = Entitlements::new("https://example.test/jb-auth");
        assert!(!e.allowed("app.access"));
        assert!(!e.allowed("interview.live"));
        assert!(e.is_stale());
    }

    #[test]
    fn a_snapshot_decides_per_permission_and_unknown_ones_are_denied() {
        let e = Entitlements::new("https://example.test/jb-auth");
        *e.cached.write().unwrap() = Some(Cached {
            snapshot: serde_json::json!({
                "permissions": {
                    "app.access": { "allowed": true },
                    "phone.connect": { "allowed": false, "reason": "DENY_PRODUCT_INVARIANT" }
                },
                "byok": { "openai": { "status": "valid", "preferred": true }, "openrouter": null }
            }),
            at: Instant::now(),
            ttl: Duration::from_secs(30),
        });
        assert!(e.allowed("app.access"));
        assert!(!e.allowed("phone.connect"));
        assert!(!e.allowed("admin.plans"));
        assert_eq!(e.own_key("openai"), Some(("valid".to_owned(), true)));
        assert_eq!(e.own_key("openrouter"), None);
    }
}
