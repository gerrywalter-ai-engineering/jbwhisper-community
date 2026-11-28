//! The OpenID Connect protocol: discovery, PKCE, and the two grants.
//!
//! Authorization Code with PKCE, in the system browser, with a loopback
//! redirect — RFC 8252. The alternative, an embedded webview, would let this
//! process read the password as it is typed, which is precisely the thing a
//! user must be able to rule out. The system browser also already holds their
//! password manager, their passkeys and any corporate SSO session.
//!
//! Nothing in this module logs a code, a token, a verifier, a state or a nonce.
//! Errors name the stage that failed and stop there.

use std::time::Duration;

use ring::digest;
use ring::rand::{SecureRandom as _, SystemRandom};
use serde::Deserialize;
use url::Url;

use crate::error::{AppError, Result};

/// How long a browser sign-in may stay open before it is abandoned.
///
/// Sizing this by how long a *sign-in* takes is the mistake: sign-up is the
/// binding case, and it goes out through the user's inbox. Register, switch to
/// your mail, wait for it to arrive, find it, click the link — and only then
/// does the provider redirect to the loopback port. Five minutes covered
/// signing in comfortably and ran out in the middle of creating an account,
/// which lands the browser on a bare connection-refused page holding a
/// perfectly valid authorization code that nothing is listening for.
///
/// Twenty minutes covers the email round trip. It is still bounded, and the
/// listener is on 127.0.0.1 and single-use, so the cost of the longer window is
/// one idle socket that the user can end at any time with Cancel.
pub const TRANSACTION_TTL: Duration = Duration::from_secs(1200);

/// Ceiling on every request to the provider.
///
/// A hung socket is a failure, not a wait: without this the sign-in button
/// would spin forever against a black-holed connection.
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);

/// The scopes requested on every sign-in.
///
/// `offline_access` is what makes the refresh token survive the browser's SSO
/// session ending, which is what lets the app start tomorrow without a browser.
const SCOPES: &str = "openid profile email offline_access";

/// The subset of the discovery document this client uses.
///
/// Read from the provider rather than assembled from string concatenation, so a
/// realm that moves an endpoint does not silently break the client.
#[derive(Debug, Clone, Deserialize)]
pub struct Discovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    pub end_session_endpoint: Option<String>,
}

impl Discovery {
    /// The registration form: the same authorization request, one path along.
    ///
    /// Sign-up is not a second protocol flow. It is this flow entered at
    /// Keycloak's registration page, which returns through the same callback and
    /// the same code exchange — so the two buttons cannot drift apart, and there
    /// is only one path to get right.
    pub fn registration_endpoint(&self) -> String {
        match self.authorization_endpoint.strip_suffix("/auth") {
            Some(prefix) => format!("{prefix}/registrations"),
            // A provider that does not end in `/auth` is not Keycloak; sending
            // the user to the ordinary login page, which carries a "create
            // account" link, is better than inventing a URL.
            None => self.authorization_endpoint.clone(),
        }
    }
}

/// Where the user is being sent, and everything needed to finish when they
/// come back.
///
/// The verifier never leaves this struct, and this struct never leaves the
/// backend.
pub struct Transaction {
    pub authorize_url: String,
    pub state: String,
    pub nonce: String,
    pub verifier: String,
    pub redirect_uri: String,
}

/// Hand-written for the same reason as [`TokenResponse`]'s.
///
/// Nothing formats a `Transaction` today, so the derived version leaked
/// nothing — but it held the verifier, the state and the nonce in a type that
/// would spill all three into the first `{:?}` anyone ever added. The module's
/// rule is that none of those reach a log line; a derive that quietly waits to
/// break it is not the way to keep the rule.
impl std::fmt::Debug for Transaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transaction")
            .field("redirect_uri", &self.redirect_uri)
            .field("state", &"<redacted>")
            .field("nonce", &"<redacted>")
            .field("verifier", &"<redacted>")
            .field("authorize_url", &"<redacted>")
            .finish()
    }
}

/// What the token endpoint returned. Every field is secret.
///
/// `Debug` is implemented by hand below; deriving it would put tokens into any
/// log line that ever formatted one.
pub struct TokenResponse {
    pub access_token: String,
    pub id_token: Option<String>,
    pub refresh_token: Option<String>,
    pub expires_in: u64,
}

impl std::fmt::Debug for TokenResponse {
    /// Presence and lifetime, never value.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenResponse")
            .field("access_token", &"<redacted>")
            .field("id_token", &self.id_token.as_ref().map(|_| "<redacted>"))
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("expires_in", &self.expires_in)
            .finish()
    }
}

#[derive(Deserialize)]
struct TokenResponseWire {
    access_token: String,
    id_token: Option<String>,
    refresh_token: Option<String>,
    #[serde(default = "default_expires_in")]
    expires_in: u64,
}

const fn default_expires_in() -> u64 {
    300
}

/// Why a token request failed, which decides what happens to the stored
/// refresh token.
///
/// This distinction is the most consequential branch in the whole module.
/// Treating a captive portal's HTML error page as a rejection would delete a
/// perfectly good refresh token and force a browser sign-in on a user whose
/// only problem was hotel wifi. So: **delete only on an explicit rejection.**
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantFailure {
    /// The provider could not be reached, or answered a server error. The
    /// stored credential is kept and the operation is retryable.
    Unreachable,
    /// The provider answered, and said no. The credential is spent.
    Rejected,
}

#[derive(Debug)]
pub struct GrantError {
    pub failure: GrantFailure,
    /// A sentence for the user. Never contains a provider error body, which
    /// can echo request parameters back.
    pub message: String,
}

impl From<GrantError> for AppError {
    fn from(error: GrantError) -> Self {
        Self::internal(error.message)
    }
}

/// The protocol client. Holds no session state — that lives in [`super::mod`].
#[derive(Debug)]
pub struct OidcClient {
    issuer: String,
    client_id: String,
    http: reqwest::Client,
    random: SystemRandom,
}

impl OidcClient {
    pub fn new(issuer: impl Into<String>, client_id: impl Into<String>) -> Self {
        // `unwrap_or_default` matches how the provider client is built. The only
        // way the builder fails is a broken TLS backend, which would take every
        // outbound request in the app with it — so a request that then fails
        // with "couldn't reach the account service" is both accurate and far
        // more useful than refusing to start.
        let http = reqwest::Client::builder()
            .timeout(HTTP_TIMEOUT)
            .user_agent(concat!(
                "SecondBrainAIInterviewer/",
                env!("CARGO_PKG_VERSION")
            ))
            .build()
            .unwrap_or_default();

        Self {
            issuer: issuer.into().trim_end_matches('/').to_owned(),
            client_id: client_id.into(),
            http,
            random: SystemRandom::new(),
        }
    }

    /// The HTTP client, shared with the token verifier so both use the same
    /// timeout and connection pool.
    pub fn http(&self) -> reqwest::Client {
        self.http.clone()
    }

    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    pub fn client_id(&self) -> &str {
        &self.client_id
    }

    /// Fetch the discovery document.
    ///
    /// Not cached here: it is read once per sign-in and once per start-up, and
    /// a stale copy surviving a realm change would be a very confusing bug for
    /// a saving of one request.
    pub async fn discover(&self) -> std::result::Result<Discovery, GrantError> {
        let url = format!("{}/.well-known/openid-configuration", self.issuer);
        let response = self.http.get(&url).send().await.map_err(|_| GrantError {
            failure: GrantFailure::Unreachable,
            message: UNREACHABLE.to_owned(),
        })?;

        if !response.status().is_success() {
            return Err(GrantError {
                failure: GrantFailure::Unreachable,
                message: UNREACHABLE.to_owned(),
            });
        }

        let discovery: Discovery = response.json().await.map_err(|_| GrantError {
            failure: GrantFailure::Unreachable,
            message: "The account service answered something unexpected. Try again in a moment."
                .to_owned(),
        })?;

        // The issuer in the document is what every token will claim. If it does
        // not match what this build was told to trust, no token from it could
        // be accepted anyway, and continuing would only produce a stranger
        // failure later.
        if discovery.issuer.trim_end_matches('/') != self.issuer {
            return Err(GrantError {
                failure: GrantFailure::Rejected,
                message: "The account service is misconfigured and its identity could not be confirmed. Sign-in is not safe to complete.".to_owned(),
            });
        }

        Ok(discovery)
    }

    /// Build the authorization request the browser will be sent to.
    ///
    /// `sign_up` picks the registration form as the entry point; everything
    /// else about the request is identical, deliberately.
    ///
    /// `force_prompt` sends `prompt=login`. It is set after any sign-out:
    /// without it the provider's SSO cookie silently signs the previous account
    /// back in, and a second person on the same laptop can never reach the
    /// login form.
    pub fn authorize(
        &self,
        discovery: &Discovery,
        redirect_uri: &str,
        sign_up: bool,
        force_prompt: bool,
    ) -> Result<Transaction> {
        let verifier = self.random_token(64)?;
        let state = self.random_token(32)?;
        let nonce = self.random_token(32)?;
        let challenge = code_challenge(&verifier);

        let base = if sign_up {
            discovery.registration_endpoint()
        } else {
            discovery.authorization_endpoint.clone()
        };

        let mut url = Url::parse(&base).map_err(|_| {
            AppError::internal("the account service gave an unusable sign-in address")
        })?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("scope", SCOPES)
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256");
        if force_prompt {
            url.query_pairs_mut().append_pair("prompt", "login");
        }

        Ok(Transaction {
            authorize_url: url.to_string(),
            state,
            nonce,
            verifier,
            redirect_uri: redirect_uri.to_owned(),
        })
    }

    /// Exchange an authorization code, proving possession of the verifier.
    pub async fn exchange_code(
        &self,
        discovery: &Discovery,
        code: &str,
        transaction: &Transaction,
    ) -> std::result::Result<TokenResponse, GrantError> {
        let form = [
            ("grant_type", "authorization_code"),
            ("client_id", self.client_id.as_str()),
            ("code", code),
            ("redirect_uri", transaction.redirect_uri.as_str()),
            ("code_verifier", transaction.verifier.as_str()),
        ];
        self.token_request(&discovery.token_endpoint, &form, SIGN_IN_FAILED)
            .await
    }

    /// Trade a refresh token for a fresh set.
    ///
    /// The provider rotates refresh tokens, so a success returns a new one that
    /// must replace the stored copy.
    pub async fn refresh(
        &self,
        discovery: &Discovery,
        refresh_token: &str,
    ) -> std::result::Result<TokenResponse, GrantError> {
        let form = [
            ("grant_type", "refresh_token"),
            ("client_id", self.client_id.as_str()),
            ("refresh_token", refresh_token),
        ];
        self.token_request(&discovery.token_endpoint, &form, SESSION_ENDED)
            .await
    }

    async fn token_request(
        &self,
        endpoint: &str,
        form: &[(&str, &str)],
        rejection_message: &str,
    ) -> std::result::Result<TokenResponse, GrantError> {
        let response = self
            .http
            .post(endpoint)
            .form(form)
            .send()
            .await
            .map_err(|_| GrantError {
                failure: GrantFailure::Unreachable,
                message: UNREACHABLE.to_owned(),
            })?;

        let status = response.status();

        // A 5xx is the server having a bad day, not a verdict on this
        // credential — so it is `Unreachable`, and the refresh token survives.
        if status.is_server_error() {
            return Err(GrantError {
                failure: GrantFailure::Unreachable,
                message: UNREACHABLE.to_owned(),
            });
        }

        if !status.is_success() {
            return Err(GrantError {
                failure: GrantFailure::Rejected,
                message: rejection_message.to_owned(),
            });
        }

        // A success that will not parse is a broken deployment, not a rejected
        // credential; keeping the token and letting the user retry is the
        // recoverable reading.
        let wire: TokenResponseWire = response.json().await.map_err(|_| GrantError {
            failure: GrantFailure::Unreachable,
            message: "The account service answered something unexpected. Try again in a moment."
                .to_owned(),
        })?;

        Ok(TokenResponse {
            access_token: wire.access_token,
            id_token: wire.id_token,
            refresh_token: wire.refresh_token,
            expires_in: wire.expires_in,
        })
    }

    /// The URL that ends the provider's browser session.
    ///
    /// No `post_logout_redirect_uri` is sent: by the time this runs the loopback
    /// listener is gone, so redirecting there would land the user on a
    /// connection error instead of a page saying they are signed out.
    pub fn end_session_url(&self, discovery: &Discovery, id_token: &str) -> Option<String> {
        let endpoint = discovery.end_session_endpoint.as_ref()?;
        let mut url = Url::parse(endpoint).ok()?;
        url.query_pairs_mut()
            .append_pair("id_token_hint", id_token)
            .append_pair("client_id", &self.client_id);
        Some(url.to_string())
    }

    /// `len` bytes from the system CSPRNG, base64url without padding.
    fn random_token(&self, len: usize) -> Result<String> {
        let mut bytes = vec![0_u8; len];
        self.random
            .fill(&mut bytes)
            .map_err(|_| AppError::internal("the system random number generator is unavailable"))?;
        Ok(base64url(&bytes))
    }
}

/// The S256 code challenge: base64url(SHA-256(verifier)), unpadded.
pub fn code_challenge(verifier: &str) -> String {
    base64url(digest::digest(&digest::SHA256, verifier.as_bytes()).as_ref())
}

fn base64url(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

// The user-facing sentences. They live here, next to the code that decides
// which one applies, so a new failure path cannot quietly reuse the wrong one.
const UNREACHABLE: &str =
    "Couldn't reach the account service. Check your internet connection and try again.";
const SIGN_IN_FAILED: &str = "Sign-in wasn't completed. Click Sign in to try again.";
const SESSION_ENDED: &str = "You've been signed out. Sign in again to continue.";

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> OidcClient {
        OidcClient::new("https://auth.example.com/realms/secondbrain", "sb-desktop")
    }

    fn discovery() -> Discovery {
        Discovery {
            issuer: "https://auth.example.com/realms/secondbrain".to_owned(),
            authorization_endpoint:
                "https://auth.example.com/realms/secondbrain/protocol/openid-connect/auth"
                    .to_owned(),
            token_endpoint:
                "https://auth.example.com/realms/secondbrain/protocol/openid-connect/token"
                    .to_owned(),
            jwks_uri: "https://auth.example.com/realms/secondbrain/protocol/openid-connect/certs"
                .to_owned(),
            end_session_endpoint: Some(
                "https://auth.example.com/realms/secondbrain/protocol/openid-connect/logout"
                    .to_owned(),
            ),
        }
    }

    /// The published RFC 7636 test vector. If this drifts, every sign-in fails
    /// at the token endpoint with an opaque error, so it is worth pinning.
    #[test]
    fn code_challenge_matches_the_rfc_test_vector() {
        assert_eq!(
            code_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn challenge_is_unpadded_base64url() {
        let challenge = code_challenge("any-verifier-at-all");
        assert!(!challenge.contains('='), "padding would be rejected");
        assert!(
            !challenge.contains('+') && !challenge.contains('/'),
            "must be url-safe"
        );
    }

    #[test]
    fn authorize_url_carries_every_required_parameter() {
        let client = client();
        let transaction = client
            .authorize(
                &discovery(),
                "http://127.0.0.1:7845/oauth/callback",
                false,
                false,
            )
            .expect("builds");
        let url = Url::parse(&transaction.authorize_url).expect("valid url");
        let pairs: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();

        assert_eq!(pairs["response_type"], "code");
        assert_eq!(pairs["client_id"], "sb-desktop");
        assert_eq!(
            pairs["redirect_uri"],
            "http://127.0.0.1:7845/oauth/callback"
        );
        assert_eq!(pairs["scope"], "openid profile email offline_access");
        assert_eq!(pairs["code_challenge_method"], "S256");
        assert_eq!(
            pairs["code_challenge"],
            code_challenge(&transaction.verifier)
        );
        assert!(!pairs.contains_key("prompt"));
    }

    /// Sign-up must differ from sign-in in the path and nothing else, or the
    /// two entry points can drift and only one of them stays tested.
    #[test]
    fn sign_up_differs_from_sign_in_only_in_the_path() {
        let client = client();
        let discovery = discovery();
        let sign_in = client
            .authorize(
                &discovery,
                "http://127.0.0.1:7845/oauth/callback",
                false,
                false,
            )
            .expect("builds");
        let sign_up = client
            .authorize(
                &discovery,
                "http://127.0.0.1:7845/oauth/callback",
                true,
                false,
            )
            .expect("builds");

        let in_url = Url::parse(&sign_in.authorize_url).expect("valid");
        let up_url = Url::parse(&sign_up.authorize_url).expect("valid");

        assert_eq!(
            in_url.path(),
            "/realms/secondbrain/protocol/openid-connect/auth"
        );
        assert_eq!(
            up_url.path(),
            "/realms/secondbrain/protocol/openid-connect/registrations"
        );

        let names = |url: &Url| {
            let mut names: Vec<String> =
                url.query_pairs().map(|(key, _)| key.into_owned()).collect();
            names.sort();
            names
        };
        assert_eq!(names(&in_url), names(&up_url));
    }

    #[test]
    fn force_prompt_asks_for_the_login_form() {
        let client = client();
        let transaction = client
            .authorize(
                &discovery(),
                "http://127.0.0.1:7845/oauth/callback",
                false,
                true,
            )
            .expect("builds");
        assert!(transaction.authorize_url.contains("prompt=login"));
    }

    /// Two sign-ins must never share a state, a nonce or a verifier.
    #[test]
    fn every_transaction_gets_fresh_secrets() {
        let client = client();
        let discovery = discovery();
        let first = client
            .authorize(
                &discovery,
                "http://127.0.0.1:7845/oauth/callback",
                false,
                false,
            )
            .expect("builds");
        let second = client
            .authorize(
                &discovery,
                "http://127.0.0.1:7845/oauth/callback",
                false,
                false,
            )
            .expect("builds");

        assert_ne!(first.state, second.state);
        assert_ne!(first.nonce, second.nonce);
        assert_ne!(first.verifier, second.verifier);
        // 64 CSPRNG bytes, base64url: comfortably above the RFC 7636 minimum.
        assert!(first.verifier.len() >= 43 && first.verifier.len() <= 128);
    }

    #[test]
    fn registration_endpoint_falls_back_when_the_provider_is_not_keycloak() {
        let mut discovery = discovery();
        discovery.authorization_endpoint = "https://idp.example.com/authorize".to_owned();
        assert_eq!(
            discovery.registration_endpoint(),
            "https://idp.example.com/authorize"
        );
    }

    #[test]
    fn end_session_url_carries_the_hint_and_no_redirect() {
        let client = client();
        let url = client
            .end_session_url(&discovery(), "the.id.token")
            .expect("endpoint present");
        assert!(url.contains("id_token_hint=the.id.token"));
        assert!(!url.contains("post_logout_redirect_uri"));
    }

    /// Nothing token-shaped may reach a log line.
    #[test]
    fn token_response_debug_hides_every_secret() {
        let response = TokenResponse {
            access_token: "at-secret-value".to_owned(),
            id_token: Some("id-secret-value".to_owned()),
            refresh_token: Some("rt-secret-value".to_owned()),
            expires_in: 900,
        };
        let rendered = format!("{response:?}");
        assert!(!rendered.contains("secret-value"));
        assert!(rendered.contains("<redacted>"));
        assert!(rendered.contains("900"));
    }
}
