//! Pairing a phone, and the device tokens that outlive the pairing.
//!
//! Two secrets, with different lifetimes and different jobs:
//!
//! * A **pairing token** is shown on screen in a QR code. It is single-use and
//!   expires in two minutes, because it is visible to anyone who can see the
//!   monitor — including the interviewer on a screen share, which is not a
//!   hypothetical for this application.
//! * A **device token** is issued in exchange for a pairing token and is what
//!   the phone presents on every reconnect afterwards. The desktop stores only
//!   a hash of it, so a stolen `config.toml` does not yield a working token.
//!
//! Both are 256 bits from the system CSPRNG. Comparison is constant-time: a
//! token check that returns early on the first wrong byte tells an attacker on
//! the same network how much of a guess was right.

use std::time::{Duration, SystemTime};

use ring::rand::{SecureRandom as _, SystemRandom};
use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

/// How long a displayed pairing code stays valid.
///
/// Long enough to unlock a phone, open the app and aim it at the screen; short
/// enough that a code left on a shared screen stops being a key.
pub const PAIRING_TTL: Duration = Duration::from_secs(120);

const TOKEN_BYTES: usize = 32;

fn b64url(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn random_token() -> Result<String> {
    let mut bytes = [0u8; TOKEN_BYTES];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| AppError::Config("the system random number generator failed".to_owned()))?;
    Ok(b64url(&bytes))
}

/// Hash a token for storage. BLAKE3 is already in the tree for content hashing.
pub fn hash_token(token: &str) -> String {
    b64url(blake3::hash(token.as_bytes()).as_bytes())
}

/// Compare a presented token against a stored hash without leaking where it
/// stopped matching.
fn matches(token: &str, stored_hash: &str) -> bool {
    let presented = hash_token(token);
    // Both sides are fixed-length base64 of a 32-byte hash, so a length
    // difference means the stored value is corrupt rather than that the token
    // is a different length.
    if presented.len() != stored_hash.len() {
        return false;
    }
    constant_time_eq(presented.as_bytes(), stored_hash.as_bytes())
}

/// Equality that does not return early on the first differing byte.
///
/// Written out rather than pulled from a crate: `ring`'s version is deprecated
/// as "not intended for external use", and adding a dependency for six lines
/// would be a worse trade than owning them.
///
/// Note what is actually being compared — two BLAKE3 hashes, not the tokens
/// themselves. A timing leak here would reveal a prefix of a *hash*, and
/// turning that into a token means inverting BLAKE3. The constant time is
/// belt-and-braces on top of that, which is the right order to have them in.
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

/// A pairing code currently on screen.
#[derive(Clone)]
pub struct PendingPairing {
    token: String,
    issued_at: SystemTime,
    /// Ties the code to the identity that was live when it was shown. Rotating
    /// the certificate mid-pairing must not hand out a device token bound to a
    /// key the phone never saw.
    fingerprint: String,
}

impl std::fmt::Debug for PendingPairing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingPairing")
            .field("token", &"<redacted>")
            .field("issued_at", &self.issued_at)
            .field("fingerprint", &self.fingerprint)
            .finish()
    }
}

impl PendingPairing {
    pub fn issue(fingerprint: &str) -> Result<Self> {
        Ok(Self {
            token: random_token()?,
            issued_at: SystemTime::now(),
            fingerprint: fingerprint.to_owned(),
        })
    }

    /// The token, for the QR code and nothing else.
    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn expired_at(&self, now: SystemTime) -> bool {
        now.duration_since(self.issued_at)
            .is_ok_and(|elapsed| elapsed >= PAIRING_TTL)
    }

    /// Seconds left, for the countdown beside the code.
    pub fn remaining_secs(&self, now: SystemTime) -> u64 {
        let elapsed = now.duration_since(self.issued_at).unwrap_or(Duration::ZERO);
        PAIRING_TTL.saturating_sub(elapsed).as_secs()
    }

    fn accepts(&self, presented: &str, now: SystemTime) -> bool {
        !self.expired_at(now) && matches(presented, &hash_token(&self.token))
    }
}

/// A phone that has paired.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PairedDevice {
    pub id: String,
    /// What the user calls this phone. Chosen on the phone, shown on the panel.
    pub label: String,
    /// Unix seconds. Plain integers rather than a date type, because this ends
    /// up in `config.toml`, which a person reads and edits.
    pub paired_at: u64,
    pub last_seen: u64,
    /// BLAKE3 of the device token. The token itself only ever exists on the
    /// phone and in the response that delivered it.
    pub token_hash: String,
    /// The certificate pin this device was paired against. A rotated identity
    /// makes every device holding an older pin unusable, by design.
    pub fingerprint: String,
}

/// What a successful pairing hands back to the phone.
#[derive(Debug, Clone)]
pub struct IssuedDevice {
    pub device: PairedDevice,
    /// The only time this value exists outside the phone.
    pub token: String,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// The paired-device registry.
///
/// Owns no I/O: the caller persists it into `AppConfig`, so pairing and
/// revocation go through the same configuration write path as everything else
/// and inherit its atomicity.
#[derive(Debug, Default)]
pub struct Registry {
    devices: Vec<PairedDevice>,
}

impl Registry {
    pub fn new(devices: Vec<PairedDevice>) -> Self {
        Self { devices }
    }

    pub fn devices(&self) -> &[PairedDevice] {
        &self.devices
    }

    pub fn into_devices(self) -> Vec<PairedDevice> {
        self.devices
    }

    /// Exchange a pairing token for a device token.
    ///
    /// Consumes the pending pairing on success *and on failure*: the caller
    /// drops it either way, so a wrong guess costs the whole code rather than
    /// buying another attempt. That is what makes a 256-bit token overkill and
    /// therefore correct.
    pub fn pair(
        &mut self,
        pending: &PendingPairing,
        presented: &str,
        label: &str,
        now: SystemTime,
    ) -> Result<IssuedDevice> {
        if !pending.accepts(presented, now) {
            return Err(AppError::Config(
                "that pairing code is not valid any more. Show a new one on the desktop."
                    .to_owned(),
            ));
        }

        let token = random_token()?;
        let stamp = now_secs();
        let device = PairedDevice {
            id: b64url(&blake3::hash(token.as_bytes()).as_bytes()[..12]),
            label: sanitise_label(label),
            paired_at: stamp,
            last_seen: stamp,
            token_hash: hash_token(&token),
            fingerprint: pending.fingerprint().to_owned(),
        };
        self.devices.push(device.clone());
        Ok(IssuedDevice { device, token })
    }

    /// Find the device holding this token, if it is still trusted.
    ///
    /// A device paired against a different certificate is refused: the phone is
    /// holding a pin for a key this machine no longer has, so it could not have
    /// completed the handshake honestly.
    pub fn authenticate(&self, token: &str, fingerprint: &str) -> Option<&PairedDevice> {
        self.devices
            .iter()
            .find(|device| device.fingerprint == fingerprint && matches(token, &device.token_hash))
    }

    pub fn note_seen(&mut self, id: &str) {
        let stamp = now_secs();
        for device in &mut self.devices {
            if device.id == id {
                device.last_seen = stamp;
            }
        }
    }

    /// Returns whether anything was removed, so the caller can skip a write.
    pub fn revoke(&mut self, id: &str) -> bool {
        let before = self.devices.len();
        self.devices.retain(|device| device.id != id);
        self.devices.len() != before
    }

    pub fn revoke_all(&mut self) -> usize {
        let count = self.devices.len();
        self.devices.clear();
        count
    }
}

/// Keep a device label to something that fits a panel row and holds no control
/// characters. The label is chosen on the phone and displayed on the desktop,
/// which makes it untrusted input crossing a trust boundary.
fn sanitise_label(label: &str) -> String {
    let cleaned: String = label
        .chars()
        .filter(|character| !character.is_control())
        .take(40)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        "Phone".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIN: &str = "test-fingerprint";

    fn pending() -> PendingPairing {
        PendingPairing::issue(PIN).expect("issue")
    }

    #[test]
    fn a_pairing_code_is_accepted_once() {
        let code = pending();
        let mut registry = Registry::default();
        let issued = registry
            .pair(&code, code.token(), "Pixel 8", SystemTime::now())
            .expect("pair");

        assert_eq!(registry.devices().len(), 1);
        assert_eq!(issued.device.label, "Pixel 8");
        // The stored form is a hash, never the token.
        assert_ne!(issued.device.token_hash, issued.token);
    }

    #[test]
    fn a_wrong_code_is_refused() {
        let code = pending();
        let mut registry = Registry::default();
        assert!(registry
            .pair(&code, "not-the-token", "Pixel 8", SystemTime::now())
            .is_err());
        assert!(registry.devices().is_empty());
    }

    #[test]
    fn a_code_expires() {
        // A code left on a shared screen stops being a key.
        let code = pending();
        let later = SystemTime::now() + PAIRING_TTL + Duration::from_secs(1);
        let mut registry = Registry::default();

        assert!(code.expired_at(later));
        assert!(registry
            .pair(&code, code.token(), "Pixel 8", later)
            .is_err());
    }

    #[test]
    fn the_countdown_reaches_zero_rather_than_wrapping() {
        let code = pending();
        let later = SystemTime::now() + PAIRING_TTL + Duration::from_secs(600);
        assert_eq!(code.remaining_secs(later), 0);
    }

    #[test]
    fn a_device_token_authenticates_against_its_own_pin() {
        let code = pending();
        let mut registry = Registry::default();
        let issued = registry
            .pair(&code, code.token(), "Pixel 8", SystemTime::now())
            .expect("pair");

        assert!(registry.authenticate(&issued.token, PIN).is_some());
        assert!(registry.authenticate("wrong-token", PIN).is_none());
    }

    #[test]
    fn a_device_paired_to_another_identity_is_refused() {
        // The phone holds a pin for a key this machine no longer has, so it
        // could not have completed the handshake honestly.
        let code = pending();
        let mut registry = Registry::default();
        let issued = registry
            .pair(&code, code.token(), "Pixel 8", SystemTime::now())
            .expect("pair");

        assert!(registry
            .authenticate(&issued.token, "a-rotated-pin")
            .is_none());
    }

    #[test]
    fn revoking_a_device_stops_its_token_working() {
        let code = pending();
        let mut registry = Registry::default();
        let issued = registry
            .pair(&code, code.token(), "Pixel 8", SystemTime::now())
            .expect("pair");

        assert!(registry.revoke(&issued.device.id));
        assert!(registry.authenticate(&issued.token, PIN).is_none());
        // Revoking something already gone is not an error, but it is not a
        // change either, and the caller skips a config write on the strength
        // of that.
        assert!(!registry.revoke(&issued.device.id));
    }

    #[test]
    fn revoking_everything_reports_how_many_went() {
        let mut registry = Registry::default();
        for label in ["a", "b", "c"] {
            let code = pending();
            registry
                .pair(&code, code.token(), label, SystemTime::now())
                .expect("pair");
        }
        assert_eq!(registry.revoke_all(), 3);
        assert!(registry.devices().is_empty());
    }

    #[test]
    fn two_devices_never_share_a_token() {
        let mut registry = Registry::default();
        let first_code = pending();
        let first = registry
            .pair(&first_code, first_code.token(), "one", SystemTime::now())
            .expect("pair");
        let second_code = pending();
        let second = registry
            .pair(&second_code, second_code.token(), "two", SystemTime::now())
            .expect("pair");

        assert_ne!(first.token, second.token);
        assert_ne!(first.device.id, second.device.id);
        // And one device's token must not open the other's session.
        assert_eq!(
            registry
                .authenticate(&first.token, PIN)
                .map(|device| device.id.clone()),
            Some(first.device.id)
        );
    }

    #[test]
    fn a_label_from_the_phone_cannot_carry_control_characters_into_the_panel() {
        // Untrusted input crossing a trust boundary: chosen on the phone,
        // rendered on the desktop.
        assert_eq!(sanitise_label("Pixel\u{7} 8\n"), "Pixel 8");
        assert_eq!(sanitise_label("   "), "Phone");
        assert_eq!(sanitise_label(&"x".repeat(200)).len(), 40);
    }

    #[test]
    fn the_debug_output_never_prints_a_pairing_token() {
        let printed = format!("{:?}", pending());
        assert!(printed.contains("<redacted>"));
    }

    #[test]
    fn hashing_is_stable_and_distinguishing() {
        assert_eq!(hash_token("abc"), hash_token("abc"));
        assert_ne!(hash_token("abc"), hash_token("abd"));
    }
}
