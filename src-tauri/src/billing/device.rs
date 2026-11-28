//! This machine's billing identity, and the proof it signs on every request.
//!
//! A bearer token says who is signed in. It does not say which machine is
//! asking, and Lifetime is sold as one active device — so a token copied to a
//! second machine would otherwise be indistinguishable from the first. The
//! device key is what makes them different: an Ed25519 key generated here,
//! stored in Credential Manager, and never sent anywhere. Only signatures leave.
//!
//! The canonical string below must match `billing-service/src/proof.rs`
//! byte for byte. A single character of drift makes every request fail
//! verification with `device_proof_invalid`, which reads like a key problem and
//! is not — so the format is pinned by a test with the bytes written out.

use std::fmt::Write as _;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ring::digest::{digest, SHA256};
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};

use crate::error::{AppError, Result};
use crate::secrets::vault;

/// Credential Manager targets. The key and the identifier are separate entries
/// because they have different lifetimes: a transfer issues a new device ID
/// against the same key.
const KEY_TARGET: &str = "billing/device-key";
const ID_TARGET: &str = "billing/device-id";

/// Who the service will decide we are once it has verified the bearer token.
///
/// The proof binds to these values, so they have to be the ones the server
/// derives — not something the desktop chose. They are read out of the access
/// token that accompanies the same request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub issuer: String,
    pub subject: String,
    pub azp: String,
}

impl Identity {
    /// Read the identity out of an access token's payload.
    ///
    /// Deliberately without verifying the signature. This is not a trust
    /// decision: the token is one we were just handed by our own auth session,
    /// and the only authority on whether it is valid is the billing service,
    /// which verifies it against the issuer's JWKS on every request. Verifying
    /// here would prove nothing extra and would need a second JWKS client.
    ///
    /// What it must get right is *agreement* — the same three values the server
    /// will derive, or the proof does not verify.
    pub fn from_access_token(token: &str) -> Result<Self> {
        #[derive(serde::Deserialize)]
        struct Payload {
            iss: String,
            sub: String,
            azp: String,
        }

        let payload = token
            .split('.')
            .nth(1)
            .ok_or_else(|| AppError::internal("the access token is not a JWT"))?;
        let bytes = URL_SAFE_NO_PAD
            .decode(payload)
            .map_err(|_| AppError::internal("the access token payload is not base64url"))?;
        let payload: Payload = serde_json::from_slice(&bytes).map_err(|_| {
            AppError::internal("the access token payload is not the expected shape")
        })?;
        Ok(Self {
            issuer: payload.iss,
            subject: payload.sub,
            azp: payload.azp,
        })
    }
}

/// What is being signed.
///
/// A struct rather than six positional parameters: `binding` and `device_id`
/// are both optional-looking strings, and getting them the wrong way round
/// would produce a signature that verifies against nothing, with no compiler
/// complaint and an error that blames the key.
#[derive(Debug, Clone)]
pub struct ProofRequest<'a> {
    pub method: &'a str,
    /// Path and query exactly as the server will see it.
    pub origin_form: &'a str,
    pub body: &'a [u8],
    /// The public key during enrollment, the device ID afterwards.
    pub binding: &'a str,
    pub device_id: Option<&'a str>,
}

/// The headers a signed request carries.
#[derive(Debug, Clone)]
pub struct ProofHeaders {
    pub device_id: Option<String>,
    pub timestamp: i64,
    pub nonce: String,
    pub signature: String,
}

/// This machine's key pair.
///
/// Holds the seed rather than the `Ed25519KeyPair`, because that type is not
/// `Send + Sync` in a form convenient to keep in shared state, and rebuilding
/// it per signature costs microseconds.
pub struct DeviceKey {
    seed: [u8; 32],
}

impl std::fmt::Debug for DeviceKey {
    /// The seed is the whole secret. It must not reach a log line, a panic
    /// message, or a `dbg!` somebody left in.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DeviceKey")
            .field("public_key", &self.public_key_b64())
            .finish_non_exhaustive()
    }
}

impl DeviceKey {
    /// Load this machine's key, generating one on first use.
    pub fn load_or_create() -> Result<Self> {
        if let Some(existing) = Self::load()? {
            return Ok(existing);
        }
        let key = Self::generate()?;
        vault::store_at(
            &vault::namespaced(KEY_TARGET),
            &URL_SAFE_NO_PAD.encode(key.seed),
        )?;
        tracing::info!(target: "billing", "generated this device's billing key");
        Ok(key)
    }

    fn load() -> Result<Option<Self>> {
        let Some(stored) = vault::read_at(&vault::namespaced(KEY_TARGET))? else {
            return Ok(None);
        };
        let bytes = URL_SAFE_NO_PAD.decode(stored.trim()).map_err(|_| {
            AppError::internal("the stored billing device key is not valid base64url")
        })?;
        let seed: [u8; 32] = bytes
            .try_into()
            .map_err(|_| AppError::internal("the stored billing device key is the wrong length"))?;
        Ok(Some(Self { seed }))
    }

    fn generate() -> Result<Self> {
        let mut seed = [0_u8; 32];
        SystemRandom::new()
            .fill(&mut seed)
            .map_err(|_| AppError::internal("could not generate a billing device key"))?;
        Ok(Self { seed })
    }

    fn pair(&self) -> Result<Ed25519KeyPair> {
        Ed25519KeyPair::from_seed_unchecked(&self.seed)
            .map_err(|_| AppError::internal("the billing device key is unusable"))
    }

    /// The public half, in the encoding the service's `decode_public_key` reads.
    pub fn public_key_b64(&self) -> String {
        self.pair()
            .map(|pair| URL_SAFE_NO_PAD.encode(pair.public_key().as_ref()))
            .unwrap_or_default()
    }

    /// Sign one request.
    ///
    /// `binding` is what ties the signature to a specific thing: the public key
    /// during enrollment, when the service has no device record to look up yet,
    /// and the device ID afterwards.
    pub fn sign(
        &self,
        identity: &Identity,
        request: &ProofRequest<'_>,
        now_unix: i64,
    ) -> Result<ProofHeaders> {
        let nonce = new_nonce()?;
        let canonical = canonical_proof(
            identity,
            request.method,
            request.origin_form,
            &hex_sha256(request.body),
            now_unix,
            &nonce,
            request.binding,
        );
        let signature = self.pair()?.sign(canonical.as_bytes());
        Ok(ProofHeaders {
            device_id: request.device_id.map(str::to_owned),
            timestamp: now_unix,
            nonce,
            signature: URL_SAFE_NO_PAD.encode(signature.as_ref()),
        })
    }
}

/// The device identifier the service issued, if this machine has been activated.
pub fn stored_device_id() -> Result<Option<String>> {
    Ok(vault::read_at(&vault::namespaced(ID_TARGET))?
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty()))
}

pub fn store_device_id(device_id: &str) -> Result<()> {
    vault::store_at(&vault::namespaced(ID_TARGET), device_id)
}

/// Forget this machine's billing identity.
///
/// Used on sign-out. The key goes too, not just the identifier: leaving it
/// behind would let the next person to sign in on this machine inherit the
/// previous account's device, which is exactly the confusion one-active-device
/// exists to prevent.
pub fn clear() {
    for target in [KEY_TARGET, ID_TARGET] {
        if let Err(error) = vault::remove_at(&vault::namespaced(target)) {
            tracing::warn!(target: "billing", %error, "could not clear a billing credential");
        }
    }
}

/// 16 random bytes, base64url with no padding.
///
/// The service rejects a nonce containing `=`, which `URL_SAFE_NO_PAD` never
/// produces, and requires exactly 16 decoded bytes.
fn new_nonce() -> Result<String> {
    let mut bytes = [0_u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| AppError::internal("could not generate a request nonce"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub fn hex_sha256(value: &[u8]) -> String {
    digest(&SHA256, value)
        .as_ref()
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            // Writing into a String cannot fail.
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// The exact string both sides sign.
///
/// Nine newline-separated fields, no trailing newline. Mirrors
/// `canonical_proof` in `billing-service/src/proof.rs`.
fn canonical_proof(
    identity: &Identity,
    method: &str,
    origin_form: &str,
    body_hash: &str,
    timestamp: i64,
    nonce: &str,
    binding: &str,
) -> String {
    format!(
        "SB-DEVICE-PROOF-V1\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
        identity.issuer,
        identity.subject,
        identity.azp,
        method.to_ascii_uppercase(),
        origin_form,
        body_hash,
        timestamp,
        nonce,
        binding
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{UnparsedPublicKey, ED25519};

    fn identity() -> Identity {
        Identity {
            issuer: "https://auth.qendryx.com/realms/secondbrain".into(),
            subject: "0f0e5e6a-1111-2222-3333-444455556666".into(),
            azp: "sb-desktop".into(),
        }
    }

    /// The format is a wire contract with another codebase, so it is pinned
    /// here in full rather than described. If this test has to change, the
    /// service changed too, and both sides must move together.
    #[test]
    fn canonical_string_matches_the_service_byte_for_byte() {
        let canonical = canonical_proof(
            &identity(),
            "post",
            "/v1/usage/sessions",
            "abc123",
            1_760_000_000,
            "AAAAAAAAAAAAAAAAAAAAAA",
            "device-binding",
        );
        assert_eq!(
            canonical,
            "SB-DEVICE-PROOF-V1\n\
             https://auth.qendryx.com/realms/secondbrain\n\
             0f0e5e6a-1111-2222-3333-444455556666\n\
             sb-desktop\n\
             POST\n\
             /v1/usage/sessions\n\
             abc123\n\
             1760000000\n\
             AAAAAAAAAAAAAAAAAAAAAA\n\
             device-binding"
        );
        assert!(!canonical.ends_with('\n'), "no trailing newline");
        // The version tag plus nine values: issuer, subject, azp, method,
        // origin form, body hash, timestamp, nonce, binding.
        assert_eq!(canonical.lines().count(), 10);
    }

    /// Proves the signature verifies against the public key we publish — i.e.
    /// that what the service will do with our headers succeeds.
    #[test]
    fn a_signature_verifies_against_the_published_public_key() {
        let key = DeviceKey::generate().unwrap();
        let body = br#"{"tier":"lifetime"}"#;
        let headers = key
            .sign(
                &identity(),
                &ProofRequest {
                    method: "POST",
                    origin_form: "/v1/billing/checkout",
                    body,
                    binding: "device-1",
                    device_id: Some("device-1"),
                },
                1_760_000_000,
            )
            .unwrap();

        let canonical = canonical_proof(
            &identity(),
            "POST",
            "/v1/billing/checkout",
            &hex_sha256(body),
            headers.timestamp,
            &headers.nonce,
            "device-1",
        );
        let public = URL_SAFE_NO_PAD.decode(key.public_key_b64()).unwrap();
        let signature = URL_SAFE_NO_PAD.decode(&headers.signature).unwrap();
        UnparsedPublicKey::new(&ED25519, &public)
            .verify(canonical.as_bytes(), &signature)
            .expect("the service must be able to verify what we sign");
    }

    /// The signature has to cover the body, or an intercepted request could be
    /// rewritten to buy a different tier with the same proof.
    #[test]
    fn a_changed_body_breaks_the_signature() {
        let key = DeviceKey::generate().unwrap();
        let headers = key
            .sign(
                &identity(),
                &ProofRequest {
                    method: "POST",
                    origin_form: "/v1/billing/checkout",
                    body: br#"{"tier":"pay_as_you_go"}"#,
                    binding: "device-1",
                    device_id: Some("device-1"),
                },
                1_760_000_000,
            )
            .unwrap();

        let tampered = canonical_proof(
            &identity(),
            "POST",
            "/v1/billing/checkout",
            &hex_sha256(br#"{"tier":"lifetime"}"#),
            headers.timestamp,
            &headers.nonce,
            "device-1",
        );
        let public = URL_SAFE_NO_PAD.decode(key.public_key_b64()).unwrap();
        let signature = URL_SAFE_NO_PAD.decode(&headers.signature).unwrap();
        assert!(UnparsedPublicKey::new(&ED25519, &public)
            .verify(tampered.as_bytes(), &signature)
            .is_err());
    }

    #[test]
    fn nonces_are_sixteen_bytes_unpadded_and_never_repeat() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..256 {
            let nonce = new_nonce().unwrap();
            assert!(!nonce.contains('='), "the service rejects padding");
            assert_eq!(URL_SAFE_NO_PAD.decode(&nonce).unwrap().len(), 16);
            assert!(seen.insert(nonce), "a repeated nonce is a replay");
        }
    }

    #[test]
    fn identity_comes_from_the_token_payload() {
        // header.payload.signature — only the middle segment is read.
        let payload = URL_SAFE_NO_PAD.encode(
            br#"{"iss":"https://issuer","sub":"subject-1","azp":"sb-desktop","aud":["sb-billing-api"]}"#,
        );
        let token = format!("ignored.{payload}.ignored");
        let identity = Identity::from_access_token(&token).unwrap();
        assert_eq!(identity.issuer, "https://issuer");
        assert_eq!(identity.subject, "subject-1");
        assert_eq!(identity.azp, "sb-desktop");
    }

    #[test]
    fn a_malformed_token_is_an_error_rather_than_a_default_identity() {
        assert!(Identity::from_access_token("not-a-jwt").is_err());
        assert!(Identity::from_access_token("a.!!!.c").is_err());
        let empty = URL_SAFE_NO_PAD.encode(b"{}");
        assert!(Identity::from_access_token(&format!("a.{empty}.c")).is_err());
    }

    /// The seed is the entire secret, so it must not be printable.
    #[test]
    fn debug_does_not_expose_the_private_key() {
        let key = DeviceKey::generate().unwrap();
        let rendered = format!("{key:?}");
        assert!(!rendered.contains(&URL_SAFE_NO_PAD.encode(key.seed)));
        assert!(rendered.contains(&key.public_key_b64()));
    }
}
