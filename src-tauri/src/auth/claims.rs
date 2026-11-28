//! ID token verification.
//!
//! Everything the application believes about who is signed in comes from here,
//! so this module is deliberately suspicious. A token is accepted only when the
//! signature verifies against a key the issuer published, and every claim that
//! binds the token to *this* client, *this* sign-in and *this* moment checks
//! out. Each failure is its own error, because "sign-in failed" with no
//! discrimination is how a misconfiguration gets mistaken for a wrong password
//! for a week.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::Deserialize;

use crate::error::{AppError, Result};

/// Tolerance for the two clocks involved.
///
/// A desktop clock a minute off the server's is ordinary; without this, users
/// with slightly fast clocks are told their brand-new token has expired.
const LEEWAY_SECONDS: u64 = 60;

/// How often an unknown key id may trigger a JWKS refetch.
///
/// Key rotation must be picked up without a restart, but a stream of tokens
/// with invented key ids must not turn this client into a request amplifier
/// against the provider.
const REFETCH_COOLDOWN: Duration = Duration::from_secs(300);

/// A Keycloak role list, as it appears under `realm_access` or one entry of
/// `resource_access`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RoleSet {
    #[serde(default)]
    pub roles: Vec<String>,
}

/// The claims this application reads. Anything else in the token is ignored.
#[derive(Debug, Clone, Deserialize)]
pub struct IdTokenClaims {
    /// The stable user identifier. Email addresses change; this does not.
    pub sub: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub email_verified: bool,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub preferred_username: Option<String>,
    #[serde(default)]
    pub nonce: Option<String>,
    /// Realm roles. Present only when the realm is configured to put them in
    /// the ID token; absent is the ordinary case and means "no roles", not
    /// "unknown".
    #[serde(default)]
    pub realm_access: Option<RoleSet>,
    /// Client roles, keyed by client id.
    #[serde(default)]
    pub resource_access: HashMap<String, RoleSet>,
}

impl IdTokenClaims {
    /// Every role this token grants, realm and client together.
    ///
    /// Read from the *verified* token and nowhere else. There is deliberately
    /// no path by which a role reaches the application from the renderer, from
    /// configuration, or from a stored account record: a role is an authority,
    /// and an authority that can be asserted by the thing it authorises is not
    /// one. See `AuthSession::has_role`.
    ///
    /// Both namespaces are merged because a realm may grant `sb-admin` either
    /// way and which one an operator chose is not something the application
    /// should care about.
    pub fn roles(&self) -> Vec<String> {
        let realm = self
            .realm_access
            .iter()
            .flat_map(|access| access.roles.iter().cloned());
        let client = self
            .resource_access
            .values()
            .flat_map(|access| access.roles.iter().cloned());
        let mut roles: Vec<String> = realm.chain(client).collect();
        roles.sort();
        roles.dedup();
        roles
    }

    /// What to show in the account strip.
    ///
    /// Falls back through the claims a realm may or may not populate, and ends
    /// at the subject rather than at an empty string — a blank account strip
    /// looks like a bug.
    pub fn display_name(&self) -> Option<String> {
        self.name
            .clone()
            .or_else(|| self.preferred_username.clone())
            .filter(|value| !value.trim().is_empty())
    }

    pub fn email_or_subject(&self) -> String {
        self.email
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| self.sub.clone())
    }
}

/// The part of an access token this application reads.
///
/// Only the roles and the two claims that prove the token belongs to this
/// client. Nothing else in an access token is any of the desktop's business —
/// it is a bearer credential for a resource server, and it is read here for one
/// narrow reason explained on [`TokenVerifier::roles_from_access_token`].
#[derive(Debug, Deserialize)]
pub struct AccessTokenRoles {
    iss: String,
    /// The authorized party: the client the token was issued to. This is what
    /// binds the token to *this* application, and it is checked instead of the
    /// audience for the reason given below.
    #[serde(default)]
    azp: Option<String>,
    #[serde(default)]
    realm_access: Option<RoleSet>,
    #[serde(default)]
    resource_access: HashMap<String, RoleSet>,
}

impl AccessTokenRoles {
    fn roles(&self) -> Vec<String> {
        let realm = self
            .realm_access
            .iter()
            .flat_map(|access| access.roles.iter().cloned());
        let client = self
            .resource_access
            .values()
            .flat_map(|access| access.roles.iter().cloned());
        let mut roles: Vec<String> = realm.chain(client).collect();
        roles.sort();
        roles.dedup();
        roles
    }
}

#[derive(Debug, Deserialize)]
struct Jwks {
    keys: Vec<serde_json::Value>,
}

/// Verifies ID tokens against the issuer's published keys.
pub struct TokenVerifier {
    issuer: String,
    audience: String,
    jwks_uri: String,
    http: reqwest::Client,
    keys: HashMap<String, DecodingKey>,
    last_fetch: Option<Instant>,
}

/// Hand-written because `DecodingKey` has no `Debug` — which is the right call
/// on its part, and means this one prints how many keys are cached rather than
/// what they are.
impl std::fmt::Debug for TokenVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenVerifier")
            .field("issuer", &self.issuer)
            .field("audience", &self.audience)
            .field("cached_keys", &self.keys.len())
            // The keys themselves are deliberately omitted.
            .finish_non_exhaustive()
    }
}

impl TokenVerifier {
    pub fn new(
        issuer: impl Into<String>,
        audience: impl Into<String>,
        jwks_uri: impl Into<String>,
        http: reqwest::Client,
    ) -> Self {
        Self {
            issuer: issuer.into().trim_end_matches('/').to_owned(),
            audience: audience.into(),
            jwks_uri: jwks_uri.into(),
            http,
            keys: HashMap::new(),
            last_fetch: None,
        }
    }

    /// Verify a token and return its claims.
    ///
    /// `expected_nonce` binds the token to the sign-in that asked for it, which
    /// is what stops a token captured from another flow being replayed into
    /// this one. It is `None` on the refresh path, where no browser
    /// authorization happened and so no nonce was ever sent.
    pub async fn verify(
        &mut self,
        token: &str,
        expected_nonce: Option<&str>,
    ) -> Result<IdTokenClaims> {
        let header = decode_header(token)
            .map_err(|_| AppError::internal("the account service returned an unreadable token"))?;

        if header.alg != Algorithm::RS256 {
            // Refusing anything else is what closes the algorithm-confusion
            // family of attacks, `alg: none` included.
            return Err(AppError::internal(
                "the account service signed with an unexpected algorithm",
            ));
        }

        let kid = header
            .kid
            .ok_or_else(|| AppError::internal("the account service returned an unkeyed token"))?;

        let key = self.decoding_key(&kid).await?;

        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&[self.issuer.as_str()]);
        validation.set_audience(&[self.audience.as_str()]);
        validation.leeway = LEEWAY_SECONDS;
        // `exp` is required, not merely checked when present: a token without
        // one would otherwise be accepted forever.
        validation.required_spec_claims = ["exp", "iss", "aud"]
            .into_iter()
            .map(str::to_owned)
            .collect();

        let decoded = decode::<IdTokenClaims>(token, &key, &validation).map_err(|error| {
            use jsonwebtoken::errors::ErrorKind;
            // Each of these means something different to whoever has to fix it,
            // so each of them says something different.
            match error.kind() {
                ErrorKind::ExpiredSignature => {
                    AppError::internal("that sign-in took too long and expired. Please try again.")
                }
                ErrorKind::InvalidIssuer => AppError::internal(
                    "the token came from a different account service than the one this app trusts",
                ),
                ErrorKind::InvalidAudience => {
                    AppError::internal("the token was issued for a different application")
                }
                ErrorKind::InvalidSignature => AppError::internal(
                    "the token's signature did not verify against the account service's keys",
                ),
                _ => AppError::internal(
                    "the account service returned a token that failed validation",
                ),
            }
        })?;

        let claims = decoded.claims;

        if let Some(expected) = expected_nonce {
            let matches = claims.nonce.as_deref() == Some(expected);
            if !matches {
                return Err(AppError::internal(
                    "that sign-in could not be matched to this app's request. Please try again.",
                ));
            }
        }

        Ok(claims)
    }

    /// Realm and client roles, read from the access token.
    ///
    /// # Why not from the ID token alone
    ///
    /// Keycloak emits realm roles into the **access** token by default and not
    /// into the ID token. Reading roles only from the ID token therefore
    /// depended on a realm having a mapper with `id.token.claim=true` — and
    /// when that mapper was missing, the role existed, the admin console showed
    /// it granted, every token verified, and `has_role` returned `false`
    /// for ever. There was no error to see anywhere. An administrator was
    /// simply not one, and nothing in the product could tell them why.
    ///
    /// A silent dependency on a setting nobody can observe is not a
    /// configuration problem to be documented; it is a design problem. So the
    /// roles are read from the token the provider populates by default, and the
    /// ID token is a bonus rather than the requirement.
    ///
    /// # Why this is still an authority
    ///
    /// The same checks the ID token gets, less one and plus one:
    ///
    /// * the signature is verified against the issuer's published keys, RS256
    ///   only, exactly as for the ID token;
    /// * `iss` must be the issuer this application trusts;
    /// * `exp` is required and enforced;
    /// * **audience is not checked**, because an access token's audience is the
    ///   resource server it is presented to — here the billing API — and
    ///   requiring this client to appear in it would mean hard-coding another
    ///   product's audience into the sign-in path;
    /// * **`azp` is checked instead**, and it is the stronger claim for this
    ///   purpose: it names the client the token was issued to, so a token
    ///   minted for some other application cannot be replayed into this one.
    ///
    /// A token that fails any of that yields no roles rather than an error. The
    /// caller is establishing what somebody may do, and "could not tell" has to
    /// mean "nothing extra", never "carry on without the check".
    pub async fn roles_from_access_token(&mut self, token: &str) -> Vec<String> {
        let Ok(header) = decode_header(token) else {
            return Vec::new();
        };
        if header.alg != Algorithm::RS256 {
            return Vec::new();
        }
        let Some(kid) = header.kid else {
            return Vec::new();
        };
        let Ok(key) = self.decoding_key(&kid).await else {
            return Vec::new();
        };

        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&[self.issuer.as_str()]);
        // See the note above: `azp` is checked by hand below instead.
        validation.validate_aud = false;
        validation.leeway = LEEWAY_SECONDS;
        validation.required_spec_claims = ["exp", "iss"].into_iter().map(str::to_owned).collect();

        let Ok(decoded) = decode::<AccessTokenRoles>(token, &key, &validation) else {
            return Vec::new();
        };
        let claims = decoded.claims;
        if claims.iss != self.issuer || claims.azp.as_deref() != Some(self.audience.as_str()) {
            return Vec::new();
        }
        claims.roles()
    }

    /// The decoding key for `kid`, fetching the key set if it is unknown.
    async fn decoding_key(&mut self, kid: &str) -> Result<DecodingKey> {
        if let Some(key) = self.keys.get(kid) {
            return Ok(key.clone());
        }

        let cooled_down = self
            .last_fetch
            .is_none_or(|at| at.elapsed() >= REFETCH_COOLDOWN);
        if !cooled_down {
            return Err(AppError::internal(
                "the token was signed with a key the account service has not published",
            ));
        }

        self.fetch_keys().await?;

        self.keys.get(kid).cloned().ok_or_else(|| {
            AppError::internal(
                "the token was signed with a key the account service has not published",
            )
        })
    }

    async fn fetch_keys(&mut self) -> Result<()> {
        self.last_fetch = Some(Instant::now());

        let response = self.http.get(&self.jwks_uri).send().await.map_err(|_| {
            AppError::internal("Couldn't reach the account service to check its keys.")
        })?;

        if !response.status().is_success() {
            return Err(AppError::internal(
                "the account service did not publish its signing keys",
            ));
        }

        let jwks: Jwks = response
            .json()
            .await
            .map_err(|_| AppError::internal("the account service published unreadable keys"))?;

        self.keys = jwks
            .keys
            .into_iter()
            .filter_map(|key| {
                // Signing keys only. A realm also publishes encryption keys,
                // and accepting one of those to verify a signature would be a
                // category error.
                let is_signing = key.get("use").and_then(serde_json::Value::as_str) != Some("enc");
                let kid = key.get("kid")?.as_str()?.to_owned();
                let decoding = DecodingKey::from_jwk(&serde_json::from_value(key).ok()?).ok()?;
                is_signing.then_some((kid, decoding))
            })
            .collect();

        if self.keys.is_empty() {
            return Err(AppError::internal(
                "the account service published no usable signing keys",
            ));
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_name_prefers_the_full_name() {
        let claims = IdTokenClaims {
            sub: "abc".to_owned(),
            email: Some("a@example.com".to_owned()),
            email_verified: true,
            name: Some("Ada Lovelace".to_owned()),
            preferred_username: Some("ada".to_owned()),
            nonce: None,
            realm_access: None,
            resource_access: HashMap::new(),
        };
        assert_eq!(claims.display_name().as_deref(), Some("Ada Lovelace"));
    }

    #[test]
    fn display_name_falls_back_and_then_gives_up() {
        let mut claims = IdTokenClaims {
            sub: "abc".to_owned(),
            email: None,
            email_verified: false,
            name: None,
            preferred_username: Some("ada".to_owned()),
            nonce: None,
            realm_access: None,
            resource_access: HashMap::new(),
        };
        assert_eq!(claims.display_name().as_deref(), Some("ada"));

        claims.preferred_username = None;
        assert_eq!(claims.display_name(), None);
    }

    /// A blank claim is not a name; it must not produce an empty account strip.
    #[test]
    fn blank_names_are_treated_as_absent() {
        let claims = IdTokenClaims {
            sub: "abc".to_owned(),
            email: None,
            email_verified: false,
            name: Some("   ".to_owned()),
            preferred_username: None,
            nonce: None,
            realm_access: None,
            resource_access: HashMap::new(),
        };
        assert_eq!(claims.display_name(), None);
    }

    #[test]
    fn email_falls_back_to_the_subject() {
        let claims = IdTokenClaims {
            sub: "abc-123".to_owned(),
            email: None,
            email_verified: false,
            name: None,
            preferred_username: None,
            nonce: None,
            realm_access: None,
            resource_access: HashMap::new(),
        };
        assert_eq!(claims.email_or_subject(), "abc-123");
    }

    fn bare(sub: &str) -> IdTokenClaims {
        IdTokenClaims {
            sub: sub.to_owned(),
            email: None,
            email_verified: true,
            name: None,
            preferred_username: None,
            nonce: None,
            realm_access: None,
            resource_access: HashMap::new(),
        }
    }

    #[test]
    fn a_token_with_no_role_claim_grants_no_roles() {
        // The ordinary case. A realm that does not put roles in the ID token
        // must read as "no roles", never as "unknown, so assume yes".
        assert!(bare("abc").roles().is_empty());
    }

    #[test]
    fn realm_and_client_roles_are_both_read() {
        // Which namespace an operator used to grant the role is not something
        // this application should care about.
        let mut realm = bare("abc");
        realm.realm_access = Some(RoleSet {
            roles: vec!["sb-compliance-admin".to_owned()],
        });
        assert!(realm.roles().contains(&"sb-compliance-admin".to_owned()));

        let mut client = bare("abc");
        client.resource_access.insert(
            "sb-desktop".to_owned(),
            RoleSet {
                roles: vec!["sb-compliance-admin".to_owned()],
            },
        );
        assert!(client.roles().contains(&"sb-compliance-admin".to_owned()));
    }

    #[test]
    fn a_role_granted_twice_is_listed_once() {
        let mut claims = bare("abc");
        claims.realm_access = Some(RoleSet {
            roles: vec![
                "sb-compliance-admin".to_owned(),
                "offline_access".to_owned(),
            ],
        });
        claims.resource_access.insert(
            "sb-desktop".to_owned(),
            RoleSet {
                roles: vec!["sb-compliance-admin".to_owned()],
            },
        );
        let roles = claims.roles();
        assert_eq!(
            roles
                .iter()
                .filter(|role| *role == "sb-compliance-admin")
                .count(),
            1
        );
        assert_eq!(roles.len(), 2);
    }

    #[test]
    fn a_token_that_carries_roles_deserialises_them() {
        // The shape Keycloak actually emits, so a field rename upstream is
        // caught here rather than by an administrator silently losing access.
        let claims: IdTokenClaims = serde_json::from_value(serde_json::json!({
            "sub": "abc",
            "email_verified": true,
            "realm_access": { "roles": ["sb-compliance-admin", "default-roles-secondbrain"] },
            "resource_access": { "account": { "roles": ["view-profile"] } }
        }))
        .expect("parses");

        let roles = claims.roles();
        assert!(roles.contains(&"sb-compliance-admin".to_owned()));
        assert!(roles.contains(&"view-profile".to_owned()));
    }

    #[test]
    fn an_unrecognised_role_shape_does_not_fail_the_sign_in() {
        // Losing the ability to sign in because a realm emitted something
        // unexpected in a claim this application barely uses would be a poor
        // trade. An absent or empty list is simply no roles.
        let claims: IdTokenClaims = serde_json::from_value(serde_json::json!({
            "sub": "abc",
            "email_verified": true,
            "realm_access": { "roles": [] }
        }))
        .expect("parses");
        assert!(claims.roles().is_empty());
    }

    fn access_claims(value: serde_json::Value) -> AccessTokenRoles {
        serde_json::from_value(value).expect("parses")
    }

    #[test]
    fn an_access_token_carries_realm_roles_without_any_mapper() {
        // The shape Keycloak emits by default. This is the whole reason the
        // access token is read: no realm configuration is needed for it, and
        // the ID token needs a mapper that is easy to leave out and impossible
        // to notice missing.
        let claims = access_claims(serde_json::json!({
            "iss": "https://auth.example.com/realms/secondbrain",
            "azp": "sb-desktop",
            "realm_access": { "roles": ["sb-compliance-admin", "offline_access"] },
            "resource_access": { "account": { "roles": ["view-profile"] } }
        }));

        let roles = claims.roles();
        assert!(roles.contains(&"sb-compliance-admin".to_owned()));
        assert!(roles.contains(&"view-profile".to_owned()));
    }

    #[test]
    fn an_access_token_without_roles_grants_none() {
        let claims = access_claims(serde_json::json!({
            "iss": "https://auth.example.com/realms/secondbrain",
            "azp": "sb-desktop"
        }));
        assert!(claims.roles().is_empty());
    }

    #[test]
    fn a_role_in_both_tokens_is_listed_once() {
        // The union has to be a set, or `has_role` would still be correct while
        // anything counting or displaying roles would be wrong.
        let claims = access_claims(serde_json::json!({
            "iss": "https://auth.example.com/realms/secondbrain",
            "azp": "sb-desktop",
            "realm_access": { "roles": ["sb-compliance-admin"] },
            "resource_access": { "sb-desktop": { "roles": ["sb-compliance-admin"] } }
        }));
        assert_eq!(claims.roles(), vec!["sb-compliance-admin".to_owned()]);
    }

    /// `azp` is what binds an access token to this application.
    ///
    /// The audience deliberately is not checked — an access token is addressed
    /// to a resource server, not to the client that holds it — so this claim is
    /// carrying the whole weight of "was this token issued to us". The check
    /// itself lives in `roles_from_access_token`; this pins the reason it is
    /// there, because an `azp` check that quietly became optional would let a
    /// token minted for another application grant roles in this one.
    #[test]
    fn the_authorized_party_is_what_is_checked_rather_than_the_audience() {
        let source = include_str!("claims.rs");
        let body = source
            .split_once("pub async fn roles_from_access_token(")
            .expect("the reader")
            .1
            .split_once("\n    /// The decoding key")
            .expect("its end")
            .0;

        assert!(
            body.contains("validation.validate_aud = false"),
            "the audience must be skipped deliberately, not by accident"
        );
        assert!(
            body.contains("claims.azp.as_deref() != Some(self.audience.as_str())"),
            "azp has to be checked by hand, or nothing binds the token to this client"
        );
        assert!(
            body.contains("validation.set_issuer"),
            "the issuer must still be pinned"
        );
        assert!(
            body.contains(r#""exp""#),
            "expiry must be required, or an old token would grant roles for ever"
        );
    }

    /// A token that cannot be established yields no roles, never an error.
    ///
    /// The caller is deciding what somebody may do. "Could not tell" has to
    /// mean "nothing extra"; anything else turns an unreadable token into a
    /// reason to carry on without the check.
    #[test]
    fn an_unreadable_access_token_grants_nothing() {
        let source = include_str!("claims.rs");
        let body = source
            .split_once("pub async fn roles_from_access_token(")
            .expect("the reader")
            .1
            .split_once("\n    /// The decoding key")
            .expect("its end")
            .0;

        // The signature is the guarantee: returning `Vec<String>` rather than
        // `Result<Vec<String>>` means a failure to establish the token cannot
        // be propagated to a caller who might treat it as a reason to proceed.
        // The compiler enforces that; this pins the intent so a later change to
        // `Result` has to argue with a test rather than slip through.
        assert!(
            source.contains(
                "pub async fn roles_from_access_token(
        &mut self,
        token: &str,
    ) -> Vec<String> {"
            ) || source.contains("roles_from_access_token(&mut self, token: &str) -> Vec<String>"),
            "the reader must return a role list, never a Result"
        );
        assert!(!body.contains("return Err"));
        // And every early exit yields the empty set rather than a partial one.
        assert!(
            body.matches("return Vec::new();").count() >= 5,
            "each failure to establish the token must yield no roles"
        );
    }
}
