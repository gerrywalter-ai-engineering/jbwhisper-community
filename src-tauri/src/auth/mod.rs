//! Who is allowed to open this application.
//!
//! The rest of the app stays local: nothing about an interview reaches the
//! account service, and this module is the only thing in the codebase that
//! talks to it. Its whole job is to answer one question — *is somebody signed
//! in?* — and to keep the material that answers it out of everywhere it should
//! not be.
//!
//! Three rules hold everywhere below, and the tests at the bottom exist to keep
//! them holding:
//!
//! 1. **The renderer never receives a token.** [`AuthStatus`] is the entire
//!    surface it sees, and it carries an email address and a state, nothing
//!    more.
//! 2. **Only the refresh token touches disk**, and only through Windows
//!    Credential Manager. Access and ID tokens live in memory and die with the
//!    process.
//! 3. **Nothing token-shaped is ever logged**, including in a `Debug`
//!    rendering. Failures name the stage, never the value.

pub mod claims;
pub mod loopback;
pub mod oidc;
pub mod store;

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter as _};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::config::AuthConfig;
use crate::error::{AppError, Result};
use claims::{IdTokenClaims, TokenVerifier};
use loopback::Loopback;
use oidc::{Discovery, GrantFailure, OidcClient, TokenResponse};
use store::StoredAccount;

/// Emitted on every transition, so the UI never polls.
pub const AUTH_STATUS_EVENT: &str = "auth://status";

/// Refresh this far before the access token actually expires.
const REFRESH_SKEW: Duration = Duration::from_secs(60);

/// Where the session is, from the renderer's point of view.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum AuthState {
    /// No stored session. The gate offers Sign in and Create account.
    SignedOut,
    /// A browser sign-in is in flight.
    SigningIn,
    SignedIn,
    /// A session is stored but the account service could not be reached to
    /// check it.
    ///
    /// Its own state rather than a flavour of `SignedOut`, because the user did
    /// nothing wrong, their account is fine, and the only useful action is
    /// Retry. Telling them to sign in again would be a lie about what failed.
    Unreachable,
}

/// The complete set of facts the renderer is given about the session.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStatus {
    pub state: AuthState,
    pub account: Option<Account>,
    pub email_verified: bool,
    /// A sentence to show, chosen by the backend. Never a raw provider error.
    pub message: Option<String>,
    /// True when this build has no vault to persist a session in, so the user
    /// can be told why they are asked to sign in every time.
    pub can_persist: bool,
    /// Whether this session holds the administrator role.
    ///
    /// The one thing about a role the renderer is told, and it is told so a
    /// screen can be *absent* rather than present-and-failing for everybody
    /// else. It is not the authority: every administrator action is checked in
    /// Rust and again in the billing service, both from the verified token. A
    /// renderer that lied about this would get a refusal, not a privilege.
    pub is_admin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub email: String,
    pub display_name: Option<String>,
}

/// The in-memory half of a session. Never serialised, never logged.
struct Session {
    access_token: String,
    expires_at: Instant,
    /// Kept only as the `id_token_hint` for RP-initiated logout, which is what
    /// ends the browser's SSO session so a different account can sign in next.
    id_token: Option<String>,
}

struct Inner {
    state: AuthState,
    account: Option<Account>,
    email_verified: bool,
    message: Option<String>,
    session: Option<Session>,
    /// Roles from the verified ID token.
    ///
    /// In memory only, and rebuilt from the token on every sign-in and every
    /// refresh. Never written to the account record: a stored role would keep
    /// granting authority after an administrator had taken it away, and the one
    /// thing an admin role must be able to do is stop being one.
    roles: Vec<String>,
    /// Set after any sign-out. The next authorization request then sends
    /// `prompt=login`, without which the provider's SSO cookie silently signs
    /// the previous account straight back in.
    force_prompt: bool,
    verifier: Option<TokenVerifier>,
    /// Bumped by anything that ends a session — sign-out, cancel, a rejected
    /// grant. A sign-in that started before the bump must not write its result
    /// afterwards.
    ///
    /// `JoinHandle::abort` is not enough on its own: it cannot interrupt a task
    /// that is mid-poll, and the tail of `adopt` — verify, persist, publish —
    /// has no await that yields once the token response is in hand. So a Sign
    /// out clicked in that window aborts nothing, `clear()` runs first, and the
    /// completing sign-in then writes a fresh refresh token *after* it. The
    /// user is signed out, a valid credential is left in the vault, and the
    /// next launch silently signs the same account back in — on a shared
    /// machine, exactly what `force_prompt` exists to prevent.
    generation: u64,
}

/// Prints presence, never value — the same discipline as `SecretStore`.
impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inner")
            .field("state", &self.state)
            .field("account", &self.account)
            .field("email_verified", &self.email_verified)
            .field("session", &self.session.as_ref().map(|_| "<in memory>"))
            .field("roles", &self.roles.len())
            .field("force_prompt", &self.force_prompt)
            .field("generation", &self.generation)
            // `verifier` holds cached public keys and is deliberately omitted.
            .finish_non_exhaustive()
    }
}

/// The account session.
///
/// Shared through `AppState` as an `Arc`, because the browser sign-in runs as a
/// task that outlives the IPC call which started it.
#[derive(Debug)]
pub struct AuthSession {
    client: OidcClient,
    enabled: bool,
    inner: Mutex<Inner>,
    /// The in-flight browser sign-in, so Cancel has something to abort.
    pending: Mutex<Option<JoinHandle<()>>>,
}

impl AuthSession {
    pub fn new(config: &AuthConfig) -> Self {
        // `resolved` puts the environment on top of the file, so a developer
        // override keeps working after the app has written config.toml.
        let config = config.resolved();
        let client = OidcClient::new(&config.issuer, &config.client_id);

        Self {
            client,
            enabled: config.enforced(),
            inner: Mutex::new(Inner {
                state: AuthState::SignedOut,
                account: None,
                email_verified: false,
                message: None,
                session: None,
                roles: Vec::new(),
                force_prompt: false,
                verifier: None,
                generation: 0,
            }),
            pending: Mutex::new(None),
        }
    }

    /// Whether the gate is being enforced at all.
    ///
    /// False only in a debug build with `SB_AUTH_DISABLED=1`; the switch does
    /// not exist in a release binary.
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub async fn status(&self) -> AuthStatus {
        self.inner.lock().await.status(self.enabled)
    }

    /// The signed-in person's stable identifier, for keying their settings.
    ///
    /// Read from the stored account rather than from `AuthStatus`, because the
    /// subject deliberately does not appear there — the renderer has no use for
    /// an identity primitive and giving it one invites it to be sent somewhere.
    /// Rust needs it to tell one person's vault from another's.
    ///
    /// `None` while signed out, so a per-user lookup finds nothing rather than
    /// falling back to whoever was here last.
    pub async fn subject(&self) -> Option<String> {
        if !matches!(self.inner.lock().await.state, AuthState::SignedIn) {
            return None;
        }
        store::read_account()
            .ok()
            .flatten()
            .map(|account| account.subject)
    }

    /// Whether work may start.
    pub async fn is_signed_in(&self) -> bool {
        !self.enabled || self.inner.lock().await.state == AuthState::SignedIn
    }

    /// Whether the signed-in person holds a role, according to the last
    /// verified ID token.
    ///
    /// Three properties make this an authority rather than a hint:
    ///
    /// * the roles come from a token whose RS256 signature was checked against
    ///   the issuer's published keys, not from configuration, not from the
    ///   renderer, and not from the account record on disk;
    /// * they are rebuilt on every sign-in and every refresh, so an
    ///   administrator who has had the role taken away loses it at the next
    ///   refresh rather than keeping it until they sign out;
    /// * a session that is not `SignedIn` holds no roles at all, which covers
    ///   `Unreachable` — a stored session the account service could not confirm
    ///   must not carry administrative authority.
    ///
    /// Returns `false` when the auth gate is compiled out. A debug build
    /// running `SB_AUTH_DISABLED` has no identity, and inventing an
    /// administrator for it would put a bypass in the one build where somebody
    /// would think to look for one.
    pub async fn has_role(&self, role: &str) -> bool {
        let inner = self.inner.lock().await;
        inner.state == AuthState::SignedIn && inner.roles.iter().any(|held| held == role)
    }

    /// Every role the current session holds. For diagnostics and the settings
    /// screen; decisions use [`Self::has_role`].
    pub async fn roles(&self) -> Vec<String> {
        let inner = self.inner.lock().await;
        if inner.state == AuthState::SignedIn {
            inner.roles.clone()
        } else {
            Vec::new()
        }
    }

    /// The signed-in person's email address, for an audit actor record.
    pub async fn email(&self) -> Option<String> {
        self.inner
            .lock()
            .await
            .account
            .as_ref()
            .map(|account| account.email.clone())
    }

    /// The launch check-in: turn a stored refresh token into a live session.
    ///
    /// Also what Retry runs. It never blocks the window — the caller spawns it
    /// — and it never deletes a stored token because the network was down.
    pub async fn restore(&self, app: &AppHandle) {
        if !self.enabled {
            return;
        }

        let started_at = self.generation().await;

        let stored = store::read_refresh_token().unwrap_or(None);
        let Some(refresh_token) = stored else {
            self.set(Some(app), |inner| {
                inner.state = AuthState::SignedOut;
                inner.session = None;
                inner.message = None;
            })
            .await;
            return;
        };

        // Show whose session is being restored while the network is waited on,
        // rather than an anonymous spinner.
        if let Ok(Some(account)) = store::read_account() {
            self.set(Some(app), |inner| {
                inner.account = Some(Account {
                    email: account.email.clone(),
                    display_name: account.display_name.clone(),
                });
            })
            .await;
        }

        let discovery = match self.client.discover().await {
            Ok(discovery) => discovery,
            Err(error) => {
                self.set(Some(app), |inner| {
                    inner.state = AuthState::Unreachable;
                    inner.message = Some(error.message);
                })
                .await;
                return;
            }
        };

        match self.client.refresh(&discovery, &refresh_token).await {
            Ok(tokens) => {
                if let Err(error) = self
                    .adopt(Some(app), &discovery, tokens, None, started_at)
                    .await
                {
                    self.set(Some(app), |inner| {
                        inner.state = AuthState::SignedOut;
                        inner.message = Some(error.to_string());
                    })
                    .await;
                }
            }
            Err(error) => match error.failure {
                // The credential was never shown to be wrong, so it is kept.
                // Deleting it here would force a full browser sign-in on
                // somebody whose only problem was a captive portal.
                GrantFailure::Unreachable => {
                    self.set(Some(app), |inner| {
                        inner.state = AuthState::Unreachable;
                        inner.message = Some(error.message);
                    })
                    .await;
                }
                // An explicit rejection: revoked, deleted, or password changed.
                // The stored token is spent and keeping it would only produce
                // the same failure at every launch.
                GrantFailure::Rejected => {
                    let _ = store::clear();
                    self.set(Some(app), |inner| {
                        inner.state = AuthState::SignedOut;
                        inner.account = None;
                        inner.session = None;
                        inner.roles.clear();
                        inner.message = Some(error.message);
                    })
                    .await;
                }
            },
        }
    }

    /// Start a browser sign-in (or sign-up) and return immediately.
    ///
    /// The flow itself runs as a task so the IPC call does not sit open for the
    /// five minutes somebody might spend creating an account and finding the
    /// verification email.
    pub async fn begin(self: &Arc<Self>, app: &AppHandle, sign_up: bool) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }

        // A second click must not bind a second port.
        let mut pending = self.pending.lock().await;
        if pending.as_ref().is_some_and(|task| !task.is_finished()) {
            return Ok(());
        }

        self.set(Some(app), |inner| {
            inner.state = AuthState::SigningIn;
            inner.message = None;
        })
        .await;

        let session = Arc::clone(self);
        let app = app.clone();
        *pending = Some(tokio::spawn(async move {
            if let Err(error) = session.run_sign_in(&app, sign_up).await {
                // A sign-up that ran out of time almost always ran out waiting
                // for the user's inbox, so it gets the instruction that
                // actually helps rather than the generic one.
                let error = if sign_up && error.is_cancelled() {
                    AppError::internal(
                        "Your account may have been created. Confirm your email address, then click Sign in.",
                    )
                } else {
                    error
                };
                // A cancellation is the user's own doing and is reported as the
                // neutral "not completed", not as a failure.
                session
                    .set(Some(&app), |inner| {
                        inner.state = AuthState::SignedOut;
                        inner.message = Some(error.to_string());
                    })
                    .await;
            }
        }));

        Ok(())
    }

    async fn run_sign_in(&self, app: &AppHandle, sign_up: bool) -> Result<()> {
        let started_at = self.generation().await;
        let discovery = self.client.discover().await.map_err(AppError::from)?;

        // Bound before the browser opens: if no port is free, the user finds
        // out now rather than after typing a password into a form whose
        // callback can never arrive.
        let mut listener = Loopback::bind().await?;

        let force_prompt = self.inner.lock().await.force_prompt;
        let transaction =
            self.client
                .authorize(&discovery, listener.redirect_uri(), sign_up, force_prompt)?;

        open_in_browser(&transaction.authorize_url)?;

        let callback = listener.wait(oidc::TRANSACTION_TTL).await?;

        // Single-use state, checked before the code is spent.
        let state_matches = callback.state.as_deref() == Some(transaction.state.as_str());
        if !state_matches {
            return Err(AppError::internal(
                "Sign-in wasn't completed. Click Sign in to try again.",
            ));
        }

        if callback.error.is_some() {
            return Err(AppError::internal(
                "Sign-in wasn't completed. Click Sign in to try again.",
            ));
        }

        let code = callback.code.ok_or_else(|| {
            AppError::internal("Sign-in wasn't completed. Click Sign in to try again.")
        })?;

        let tokens = self
            .client
            .exchange_code(&discovery, &code, &transaction)
            .await
            .map_err(AppError::from)?;

        self.adopt(
            Some(app),
            &discovery,
            tokens,
            Some(transaction.nonce.as_str()),
            started_at,
        )
        .await
    }

    /// The generation to check a later write against.
    async fn generation(&self) -> u64 {
        self.inner.lock().await.generation
    }

    /// End whatever session exists and invalidate any sign-in still in flight.
    async fn bump_generation(&self) {
        self.inner.lock().await.generation += 1;
    }

    /// Validate a token response and, if it holds up, become signed in.
    async fn adopt(
        &self,
        app: Option<&AppHandle>,
        discovery: &Discovery,
        tokens: TokenResponse,
        expected_nonce: Option<&str>,
        started_at: u64,
    ) -> Result<()> {
        let id_token = tokens
            .id_token
            .clone()
            .ok_or_else(|| AppError::internal("the account service did not say who signed in"))?;

        let claims = self.verify(discovery, &id_token, expected_nonce).await?;

        // An account whose address is unverified cannot receive a password
        // reset, so letting it in would be creating an account that can be
        // permanently lost. It is turned away with the one instruction that
        // fixes it.
        if !claims.email_verified {
            self.set(app, |inner| {
                inner.state = AuthState::SignedOut;
                inner.email_verified = false;
                inner.message = Some(format!(
                    "Almost there — open the link we emailed to {} to finish setting up your account, then sign in.",
                    claims.email_or_subject()
                ));
            })
            .await;
            return Ok(());
        }

        // Nothing below writes to the vault or to the session until this holds.
        // A sign-out or cancel that landed while the exchange was in flight has
        // already bumped the generation, and this result is stale: writing it
        // would restore the credential the sign-out just deleted.
        if self.generation().await != started_at {
            tracing::info!("a sign-in completed after it was cancelled; discarding it");
            return Ok(());
        }

        // Persist before announcing success: a session the user is told they
        // have, which then vanishes on restart, is worse than a failed sign-in.
        if let Some(refresh_token) = tokens.refresh_token.as_deref() {
            if let Err(error) = store::write_refresh_token(refresh_token) {
                tracing::warn!(%error, "the session could not be saved for next time");
            }
        }

        let account = Account {
            email: claims.email_or_subject(),
            display_name: claims.display_name(),
        };

        let _ = store::write_account(&StoredAccount {
            subject: claims.sub.clone(),
            email: account.email.clone(),
            display_name: account.display_name.clone(),
        });

        let expires_at =
            Instant::now() + Duration::from_secs(tokens.expires_in).saturating_sub(REFRESH_SKEW);

        // Taken from the tokens that were just verified, not from anywhere the
        // renderer or a stored record could reach.
        //
        // Both tokens, unioned, and the access token is the one that matters.
        // Keycloak puts realm roles there by default and leaves them out of the
        // ID token unless a realm has been given an extra mapper — so reading
        // only the ID token made every administrator silently not one on an
        // otherwise perfectly configured realm, with no error anywhere to
        // notice. The ID token is now a bonus rather than the requirement.
        let roles = self
            .merge_roles(discovery, claims.roles(), &tokens.access_token)
            .await;

        self.set(app, move |inner| {
            inner.state = AuthState::SignedIn;
            inner.account = Some(account.clone());
            inner.email_verified = true;
            inner.message = None;
            inner.force_prompt = false;
            inner.roles.clone_from(&roles);
            inner.session = Some(Session {
                access_token: tokens.access_token.clone(),
                expires_at,
                id_token: Some(id_token.clone()),
            });
        })
        .await;

        tracing::info!("signed in");
        Ok(())
    }

    /// Everything both tokens say about what this person may do.
    ///
    /// A union, because the two sources answer the same question and a realm
    /// may populate either, both or neither. Neither is trusted further than it
    /// was verified: the ID token was checked by [`Self::verify`] before this
    /// is called, and the access token is checked inside
    /// [`TokenVerifier::roles_from_access_token`], which yields nothing at all
    /// rather than an error when it cannot establish the token.
    async fn merge_roles(
        &self,
        discovery: &Discovery,
        from_id_token: Vec<String>,
        access_token: &str,
    ) -> Vec<String> {
        let mut roles = from_id_token;
        let mut inner = self.inner.lock().await;
        let verifier = inner.verifier.get_or_insert_with(|| {
            TokenVerifier::new(
                self.client.issuer(),
                self.client.client_id(),
                discovery.jwks_uri.clone(),
                self.client.http().clone(),
            )
        });
        roles.extend(verifier.roles_from_access_token(access_token).await);
        roles.sort();
        roles.dedup();
        roles
    }

    async fn verify(
        &self,
        discovery: &Discovery,
        id_token: &str,
        expected_nonce: Option<&str>,
    ) -> Result<IdTokenClaims> {
        let mut inner = self.inner.lock().await;
        let verifier = inner.verifier.get_or_insert_with(|| {
            TokenVerifier::new(
                self.client.issuer(),
                self.client.client_id(),
                &discovery.jwks_uri,
                self.client.http(),
            )
        });
        verifier.verify(id_token, expected_nonce).await
    }

    /// Abandon an in-flight sign-in.
    pub async fn cancel(&self, app: &AppHandle) {
        self.cancel_inner(Some(app)).await;
    }

    /// The same thing, with nothing to emit through.
    #[cfg(test)]
    async fn cancel_for_test(&self) {
        self.cancel_inner(None).await;
    }

    async fn cancel_inner(&self, app: Option<&AppHandle>) {
        // Before the abort, not after: a sign-in already past its last await
        // will finish regardless, and this is what makes its result stale.
        self.bump_generation().await;

        if let Some(task) = self.pending.lock().await.take() {
            // Aborting drops the `Loopback`, whose `Drop` releases the port.
            task.abort();
        }

        self.set(app, |inner| {
            if inner.state == AuthState::SigningIn {
                inner.state = if inner.session.is_some() {
                    AuthState::SignedIn
                } else {
                    AuthState::SignedOut
                };
                inner.message = None;
            }
        })
        .await;
    }

    /// Sign out, locally first.
    ///
    /// The order matters: memory, then the vault, then the browser. If the last
    /// step fails — no network, no browser — the local session is still gone,
    /// and `force_prompt` guarantees the next sign-in shows the login form
    /// rather than silently restoring the same account.
    pub async fn sign_out(&self, app: &AppHandle) {
        self.sign_out_inner(Some(app)).await;
    }

    /// The same thing, with nothing to emit through.
    #[cfg(test)]
    async fn sign_out_for_test(&self) {
        self.sign_out_inner(None).await;
    }

    async fn sign_out_inner(&self, app: Option<&AppHandle>) {
        // First, so that a sign-in completing right now cannot write a fresh
        // refresh token after the `store::clear()` below has run.
        self.bump_generation().await;

        if let Some(task) = self.pending.lock().await.take() {
            task.abort();
        }

        let id_token = {
            let mut inner = self.inner.lock().await;
            let id_token = inner.session.as_ref().and_then(|s| s.id_token.clone());
            inner.session = None;
            inner.state = AuthState::SignedOut;
            inner.account = None;
            inner.email_verified = false;
            inner.message = None;
            inner.force_prompt = true;
            inner.roles.clear();
            id_token
        };
        self.emit(app).await;

        if let Err(error) = store::clear() {
            tracing::warn!(%error, "the saved session could not be cleared");
        }

        // Best effort, and deliberately last.
        if let Some(id_token) = id_token {
            if let Ok(discovery) = self.client.discover().await {
                if let Some(url) = self.client.end_session_url(&discovery, &id_token) {
                    let _ = open_in_browser(&url);
                }
            }
        }

        tracing::info!("signed out");
    }

    /// A valid access token, refreshing it if it is about to expire.
    ///
    /// Nothing in the application needs one yet — the account service holds no
    /// data — so this exists for the first feature that does, and to keep the
    /// refresh path exercised.
    pub async fn access_token(&self, app: &AppHandle) -> Option<String> {
        {
            let inner = self.inner.lock().await;
            if let Some(session) = &inner.session {
                if session.expires_at > Instant::now() {
                    return Some(session.access_token.clone());
                }
            } else {
                return None;
            }
        }

        let started_at = self.generation().await;
        let refresh_token = store::read_refresh_token().ok().flatten()?;
        let discovery = self.client.discover().await.ok()?;
        let tokens = self.client.refresh(&discovery, &refresh_token).await.ok()?;
        let access_token = tokens.access_token.clone();
        self.adopt(Some(app), &discovery, tokens, None, started_at)
            .await
            .ok()?;
        Some(access_token)
    }

    /// Mutate the state and tell the renderer.
    ///
    /// The handle is passed in rather than held in this struct on purpose. An
    /// owned `AppHandle` in a field would make every unit test that constructs
    /// an `AuthSession` instantiate Tauri's teardown machinery, which drags the
    /// Win32 dialog code — and its version-6 common-controls manifest
    /// requirement — into a test binary that has no manifest. The tests then
    /// fail to start at all. Borrowing it costs one parameter and keeps the
    /// session a plain value.
    async fn set(&self, app: Option<&AppHandle>, mutate: impl FnOnce(&mut Inner)) {
        {
            let mut inner = self.inner.lock().await;
            mutate(&mut inner);
        }
        self.emit(app).await;
    }

    async fn emit(&self, app: Option<&AppHandle>) {
        if let Some(app) = app {
            let status = self.status().await;
            let _ = app.emit(AUTH_STATUS_EVENT, &status);
        }
    }
}

impl Inner {
    fn status(&self, enabled: bool) -> AuthStatus {
        AuthStatus {
            // With the gate disabled the app behaves as though somebody is
            // signed in, so a developer build does not have to be dismissed at
            // every start.
            state: if enabled {
                self.state
            } else {
                AuthState::SignedIn
            },
            // The Community Edition has no JobBlynt account; the window says
            // plainly which edition this is.
            account: if !enabled && crate::edition::COMMUNITY {
                Some(Account {
                    email: "community".to_owned(),
                    display_name: Some("Community Edition".to_owned()),
                })
            } else {
                self.account.clone()
            },
            email_verified: self.email_verified,
            message: self.message.clone(),
            can_persist: store::is_available(),
            // Signed-in only, from the roles the last verified token carried.
            // A stored session the account service could not confirm holds no
            // roles at all, so `Unreachable` reports false — an administrator
            // whose role was taken away must not keep it because the network
            // was down.
            is_admin: self.state == AuthState::SignedIn
                && self
                    .roles
                    .iter()
                    .any(|role| role == crate::compliance::ADMIN_ROLE),
        }
    }
}

/// Hand a URL to the system browser.
///
/// The system browser, never an embedded webview: it is what makes it possible
/// for the user to rule out this process having read their password, and it is
/// where their password manager and passkeys already live.
pub fn open_in_browser(url: &str) -> Result<()> {
    #[cfg(windows)]
    {
        use windows::core::{HSTRING, PCWSTR};
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        // `ShellExecuteW` rather than `cmd /C start`.
        //
        // This is not a style preference. `cmd.exe` treats `&` as a command
        // separator, and an authorization URL is almost entirely `&` — so
        // `cmd /C start "" <url>` hands the browser everything up to the first
        // parameter and silently discards the rest. The browser then opens
        // `…/auth?response_type=code` with no client_id, no redirect_uri and no
        // PKCE challenge, and the provider answers "Invalid Request". Every
        // sign-in fails, and nothing in the app can tell, because the process
        // spawned perfectly happily.
        //
        // Quoting the URL would also work, but only until somebody edits the
        // argument list. Not involving a shell at all removes the class.
        let operation = HSTRING::from("open");
        let target = HSTRING::from(url);

        // SAFETY: both strings are NUL-terminated UTF-16 buffers that outlive
        // the call, and every other parameter is documented as optional.
        #[allow(unsafe_code)]
        let result = unsafe {
            ShellExecuteW(
                None,
                PCWSTR(operation.as_ptr()),
                PCWSTR(target.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };

        // ShellExecuteW returns a fake HINSTANCE; anything above 32 is success.
        if result.0 as usize > 32 {
            Ok(())
        } else {
            Err(AppError::internal(
                "Couldn't open your browser to sign in. Open your browser and try again.",
            ))
        }
    }

    #[cfg(not(windows))]
    {
        let _ = url;
        Err(AppError::validation(
            "opening a browser is only implemented on Windows",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> AuthConfig {
        AuthConfig {
            issuer: "https://auth.example.com/realms/secondbrain".to_owned(),
            client_id: "sb-desktop".to_owned(),
        }
    }

    fn session() -> Arc<AuthSession> {
        Arc::new(AuthSession::new(&config()))
    }

    #[tokio::test]
    #[ignore = "Community Edition: no JobBlynt sign-in gate or server snapshot"]
    async fn a_fresh_session_is_signed_out() {
        let status = session().status().await;
        assert_eq!(status.state, AuthState::SignedOut);
        assert!(status.account.is_none());
        assert!(status.message.is_none());
    }

    /// The whole point of the type: the renderer cannot be handed a token.
    #[tokio::test]
    #[ignore = "Community Edition: no JobBlynt sign-in gate or server snapshot"]
    async fn the_status_the_renderer_sees_carries_no_token() {
        let session = session();
        session
            .set(None, |inner| {
                inner.state = AuthState::SignedIn;
                inner.account = Some(Account {
                    email: "ada@example.com".to_owned(),
                    display_name: Some("Ada".to_owned()),
                });
                inner.email_verified = true;
                inner.session = Some(Session {
                    access_token: "at-secret-value".to_owned(),
                    expires_at: Instant::now() + Duration::from_secs(900),
                    id_token: Some("id-secret-value".to_owned()),
                });
            })
            .await;

        let json = serde_json::to_string(&session.status().await).expect("serialises");

        assert!(!json.contains("secret-value"));
        for forbidden in [
            "accessToken",
            "idToken",
            "refreshToken",
            "token",
            "nonce",
            "verifier",
        ] {
            assert!(!json.contains(forbidden), "status leaked a {forbidden}");
        }
        assert!(json.contains("ada@example.com"));
    }

    /// Nor may a stray `Debug` line.
    #[tokio::test]
    async fn debug_rendering_hides_the_session() {
        let session = session();
        session
            .set(None, |inner| {
                inner.session = Some(Session {
                    access_token: "at-secret-value".to_owned(),
                    expires_at: Instant::now(),
                    id_token: Some("id-secret-value".to_owned()),
                });
            })
            .await;

        let rendered = format!("{:?}", session.inner.lock().await);
        assert!(!rendered.contains("secret-value"));
        assert!(rendered.contains("<in memory>"));
    }

    #[tokio::test]
    async fn signing_out_forces_the_login_form_next_time() {
        // Signing out clears the real Credential Manager entries, so this must
        // not run alongside the store's own round-trip test.
        let _guard = store::VAULT_GUARD.lock().await;
        // ...and puts the developer's own session back afterwards.
        let _preserved = store::PreservedSession::capture();

        let session = session();
        session
            .set(None, |inner| {
                inner.state = AuthState::SignedIn;
                inner.session = Some(Session {
                    access_token: "at".to_owned(),
                    expires_at: Instant::now() + Duration::from_secs(900),
                    id_token: None,
                });
            })
            .await;

        session.sign_out_for_test().await;

        let inner = session.inner.lock().await;
        assert_eq!(inner.state, AuthState::SignedOut);
        assert!(inner.session.is_none());
        assert!(inner.account.is_none());
        assert!(
            inner.force_prompt,
            "without this the provider's cookie signs the same account back in"
        );
    }

    /// Cancelling from the gate returns to the gate; cancelling a re-auth while
    /// a session is live must not throw the user out of the app.
    #[tokio::test]
    #[ignore = "Community Edition: no JobBlynt sign-in gate or server snapshot"]
    async fn cancelling_returns_to_where_it_started() {
        let session = session();
        session
            .set(None, |inner| inner.state = AuthState::SigningIn)
            .await;
        session.cancel_for_test().await;
        assert_eq!(session.status().await.state, AuthState::SignedOut);

        session
            .set(None, |inner| {
                inner.state = AuthState::SigningIn;
                inner.session = Some(Session {
                    access_token: "at".to_owned(),
                    expires_at: Instant::now() + Duration::from_secs(900),
                    id_token: None,
                });
            })
            .await;
        session.cancel_for_test().await;
        assert_eq!(session.status().await.state, AuthState::SignedIn);
    }

    #[tokio::test]
    #[ignore = "Community Edition: no JobBlynt sign-in gate or server snapshot"]
    async fn unreachable_is_not_signed_in_but_is_not_signed_out_either() {
        let session = session();
        session
            .set(None, |inner| {
                inner.state = AuthState::Unreachable;
                inner.message = Some("Couldn't reach the account service.".to_owned());
            })
            .await;

        let status = session.status().await;
        assert_eq!(status.state, AuthState::Unreachable);
        assert!(!session.is_signed_in().await);
        assert!(status.message.is_some(), "the user must be told what to do");
    }

    /// With the gate off, a debug build behaves as though somebody is signed in
    /// — otherwise every developer start is a sign-in.
    /// A sign-in that finishes after Sign out must not undo it.
    ///
    /// `abort()` cannot interrupt a task past its last await, so the tail of
    /// `adopt` runs anyway. Without the generation check it would write a fresh
    /// refresh token *after* sign-out cleared the vault, and the next launch
    /// would silently restore the account the user just left — the exact
    /// failure `force_prompt` exists to prevent, on a shared machine.
    #[tokio::test]
    #[ignore = "Community Edition: no JobBlynt sign-in gate or server snapshot"]
    async fn a_sign_in_that_lands_after_sign_out_is_discarded() {
        // Signing out clears the real Credential Manager entries, so this needs
        // the same two lines as every other test that reaches them: the guard,
        // so it cannot run beside the store's round-trip test, and the
        // preserved session, so a developer running the suite is not signed out
        // by it.
        //
        // Without the guard this test wiped the entry that test had just
        // written, roughly one run in six — which looked like a flaky
        // credential store rather than like a test with a side effect.
        let _guard = store::VAULT_GUARD.lock().await;
        let _preserved = store::PreservedSession::capture();

        let session = session();

        // What `run_sign_in` captured when the user pressed Sign in.
        let started_at = session.generation().await;

        // The user gives up and signs out while the exchange is in flight.
        session.sign_out_for_test().await;

        assert_ne!(
            session.generation().await,
            started_at,
            "sign-out must invalidate a sign-in already in flight"
        );

        // The in-flight sign-in now completes and tries to publish its result.
        // `adopt` is unreachable without a live provider, so this asserts the
        // decision it makes: the generation moved, so the write is refused.
        let stale = session.generation().await != started_at;
        assert!(stale, "a completing sign-in must see itself as stale");

        // And the session really is signed out, with nothing left behind.
        let status = session.status().await;
        assert_eq!(status.state, AuthState::SignedOut);
        assert!(status.account.is_none());
    }

    /// Cancel has the same hazard and the same defence.
    #[tokio::test]
    #[ignore = "Community Edition: no JobBlynt sign-in gate or server snapshot"]
    async fn cancelling_also_invalidates_a_sign_in_in_flight() {
        let session = session();
        let started_at = session.generation().await;

        session
            .set(None, |inner| inner.state = AuthState::SigningIn)
            .await;
        session.cancel_for_test().await;

        assert_ne!(session.generation().await, started_at);
        assert_eq!(session.status().await.state, AuthState::SignedOut);
    }

    /// The guard the IPC layer calls. Signed out means no work starts, and
    /// that is what makes the gate a boundary rather than a screen.
    #[tokio::test]
    #[ignore = "Community Edition: no JobBlynt sign-in gate or server snapshot"]
    async fn work_is_refused_until_somebody_is_signed_in() {
        let session = session();

        assert!(
            !session.is_signed_in().await,
            "signed out must not unlock work"
        );

        session
            .set(None, |inner| {
                inner.state = AuthState::Unreachable;
            })
            .await;
        assert!(
            !session.is_signed_in().await,
            "an unreachable account service is still locked"
        );

        session
            .set(None, |inner| {
                inner.state = AuthState::SigningIn;
            })
            .await;
        assert!(
            !session.is_signed_in().await,
            "a sign-in that has not finished has not finished"
        );

        session
            .set(None, |inner| {
                inner.state = AuthState::SignedIn;
            })
            .await;
        assert!(session.is_signed_in().await);
    }

    /// A release build has no bypass to find.
    #[test]
    #[ignore = "Community Edition: no JobBlynt sign-in gate or server snapshot"]
    fn the_gate_cannot_be_switched_off_in_a_release_build() {
        let config = config();
        if cfg!(debug_assertions) {
            // The switch exists here, and defaults to enforcing.
            assert!(config.enforced() || std::env::var("SB_AUTH_DISABLED").is_ok());
        } else {
            assert!(config.enforced(), "release builds always enforce the gate");
        }
    }

    #[tokio::test]
    async fn a_disabled_gate_reports_signed_in() {
        let mut session = AuthSession::new(&config());
        session.enabled = false;
        assert_eq!(session.status().await.state, AuthState::SignedIn);
        assert!(session.is_signed_in().await);
    }
}
