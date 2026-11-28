//! The machine identity a paired phone pins.
//!
//! There is no certificate authority here and there is not going to be one. A
//! LAN address has no name to validate, nobody is going to issue a certificate
//! for `192.168.1.42`, and asking the user to install a root on their phone
//! would be worse than what this replaces.
//!
//! So the desktop mints its own certificate and the phone pins the public key
//! it saw at pairing time. That is a stronger guarantee than name validation
//! against a public CA gives you: the phone will talk to *this machine* and
//! refuse anything else, including a correctly-issued certificate for the same
//! address.
//!
//! Two consequences are deliberate and load-bearing:
//!
//! * **The pin is over the SPKI, not the whole certificate.** Renewing an
//!   expired certificate with the same key keeps every pairing working. Pinning
//!   the certificate bytes would break them all on renewal, which is how a
//!   pinning scheme trains people to click through warnings.
//! * **Rotation invalidates every pairing, loudly.** If the key changes, every
//!   phone must pair again. That is the correct behaviour — a new key is a new
//!   identity — and the panel says so before it happens rather than after.

use std::path::{Path, PathBuf};

use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, SanType};
use ring::digest;

use crate::error::{AppError, Result};

/// How long a minted certificate is valid.
///
/// 825 days is the longest a publicly-trusted certificate may live, and while
/// nothing here is publicly trusted, staying inside that window keeps the
/// certificate acceptable to platform validators that enforce it regardless of
/// trust anchor.
const VALID_DAYS: i64 = 825;

const CERT_FILE: &str = "bridge-cert.pem";
const KEY_FILE: &str = "bridge-key.pem";

/// A minted identity: the certificate chain, its key, and the pin phones use.
#[derive(Clone)]
pub struct Identity {
    cert_pem: String,
    key_pem: String,
    /// Base64url, unpadded. What the QR carries and the phone compares.
    fingerprint: String,
}

/// The private key is the one thing here worth stealing, and a derived `Debug`
/// would print it into any log line that formatted the surrounding struct.
impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("fingerprint", &self.fingerprint)
            // The certificate is public by construction, but printing a
            // multi-line PEM into a log line helps nobody.
            .field("cert_pem", &format_args!("<{} bytes>", self.cert_pem.len()))
            .field("key_pem", &"<redacted>")
            .finish()
    }
}

impl Identity {
    pub fn cert_pem(&self) -> &str {
        &self.cert_pem
    }

    /// The PEM-encoded private key.
    ///
    /// Deliberately not `Deref` or `Display`: every call site that wants the
    /// key has to name it, so a reviewer can find all of them.
    pub fn key_pem(&self) -> &str {
        &self.key_pem
    }

    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
}

/// Base64url without padding, which is what fits in a QR without escaping.
fn b64url(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The SHA-256 of the certificate's `SubjectPublicKeyInfo`.
///
/// This is the same value a phone computes from the certificate the server
/// presents, so the two can be compared without either side parsing more of
/// X.509 than it has to.
pub fn spki_fingerprint(cert_der: &[u8]) -> Result<String> {
    let spki = extract_spki(cert_der)?;
    Ok(b64url(digest::digest(&digest::SHA256, spki).as_ref()))
}

/// Locate the SubjectPublicKeyInfo inside a DER certificate.
///
/// A certificate is `SEQUENCE { tbsCertificate, signatureAlgorithm, signature }`
/// and the SPKI is the seventh field of the tbsCertificate, after an optional
/// explicit version tag. Walking it by hand rather than adding an X.509 parser:
/// the structure being walked is fixed by the certificate *we* just minted, and
/// a parser would be a dependency whose CVEs we would then have to track for a
/// job this small.
fn extract_spki(cert_der: &[u8]) -> Result<&[u8]> {
    // Certificate ::= SEQUENCE { tbsCertificate, signatureAlgorithm, signature }
    let certificate = der_first_child(cert_der).ok_or_else(|| malformed("certificate"))?;
    // The first of those three, unwrapped to its own fields.
    let tbs = der_first_child(certificate).ok_or_else(|| malformed("tbsCertificate"))?;

    let mut fields = Vec::new();
    let mut cursor = tbs;
    while !cursor.is_empty() && fields.len() < 8 {
        let (element, tail) = der_split_element(cursor).ok_or_else(|| malformed("field"))?;
        fields.push(element);
        cursor = tail;
    }

    // TBSCertificate ::= SEQUENCE {
    //   [0] EXPLICIT version OPTIONAL, serialNumber, signature, issuer,
    //   validity, subject, subjectPublicKeyInfo, ... }
    //
    // The version tag is optional, and everything after it shifts by one when
    // it is absent. Context tag 0xA0 is how it announces itself.
    let index = if fields
        .first()
        .is_some_and(|field| field.first() == Some(&0xA0))
    {
        6
    } else {
        5
    };

    fields
        .get(index)
        .copied()
        .ok_or_else(|| malformed("subjectPublicKeyInfo"))
}

fn malformed(what: &str) -> AppError {
    AppError::Config(format!("the bridge certificate is malformed: bad {what}"))
}

/// The contents of the first element in a DER sequence.
fn der_first_child(der: &[u8]) -> Option<&[u8]> {
    let (element, _) = der_split_element(der)?;
    // Skip this element's own tag and length to reach its contents.
    let (_, body) = der_tag_and_body(element)?;
    Some(body)
}

/// Split `der` into its first complete element and whatever follows it.
fn der_split_element(der: &[u8]) -> Option<(&[u8], &[u8])> {
    let (header_len, content_len) = der_header(der)?;
    let total = header_len.checked_add(content_len)?;
    if der.len() < total {
        return None;
    }
    Some((&der[..total], &der[total..]))
}

fn der_tag_and_body(element: &[u8]) -> Option<(u8, &[u8])> {
    let (header_len, content_len) = der_header(element)?;
    let tag = *element.first()?;
    Some((tag, element.get(header_len..header_len + content_len)?))
}

/// Header length and content length of a DER element.
fn der_header(der: &[u8]) -> Option<(usize, usize)> {
    if der.len() < 2 {
        return None;
    }
    let first_length_byte = *der.get(1)?;
    if first_length_byte < 0x80 {
        return Some((2, usize::from(first_length_byte)));
    }
    let byte_count = usize::from(first_length_byte & 0x7F);
    // A length needing more than four bytes is larger than any certificate we
    // mint, and accepting one would be accepting an integer overflow.
    if byte_count == 0 || byte_count > 4 || der.len() < 2 + byte_count {
        return None;
    }
    let mut length = 0usize;
    for index in 0..byte_count {
        length = (length << 8) | usize::from(*der.get(2 + index)?);
    }
    Some((2 + byte_count, length))
}

/// Mint a fresh identity for this machine.
///
/// The certificate names the advertised address in its SAN so that a client
/// which *does* validate names is not fighting the pin. `localhost` is included
/// for the Android emulator, which reaches the host through a loopback alias.
pub fn mint(machine_name: &str, addresses: &[String]) -> Result<Identity> {
    let key = KeyPair::generate()
        .map_err(|error| AppError::Config(format!("could not generate a bridge key: {error}")))?;

    let mut params = CertificateParams::default();

    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, machine_name);
    params.distinguished_name = name;

    // Dated from now rather than from a constant: a certificate minted in
    // 2029 with a window hardcoded in 2026 would be born expired, and the
    // failure would surface on the phone as an unexplained refusal.
    let now = time::OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::hours(1);
    params.not_after = now + time::Duration::days(VALID_DAYS);

    params.subject_alt_names = addresses
        .iter()
        .filter_map(|address| address.parse::<std::net::IpAddr>().ok())
        .map(SanType::IpAddress)
        .chain(std::iter::once(SanType::DnsName(
            "localhost".try_into().map_err(|_| malformed("localhost"))?,
        )))
        .collect();

    let cert = params.self_signed(&key).map_err(|error| {
        AppError::Config(format!("could not mint a bridge certificate: {error}"))
    })?;

    let fingerprint = spki_fingerprint(cert.der())?;

    Ok(Identity {
        cert_pem: cert.pem(),
        key_pem: key.serialize_pem(),
        fingerprint,
    })
}

/// Where the identity lives on disk.
///
/// The certificate is public by construction. The key is not, and on Windows it
/// is protected by the same per-user ACL as the rest of the application data
/// directory; a future step can move it into the credential vault, which stores
/// blobs of this size.
pub fn paths(data_dir: &Path) -> (PathBuf, PathBuf) {
    (data_dir.join(CERT_FILE), data_dir.join(KEY_FILE))
}

/// Read the stored identity, or mint and store one.
pub fn load_or_mint(data_dir: &Path, machine_name: &str, addresses: &[String]) -> Result<Identity> {
    let (cert_path, key_path) = paths(data_dir);

    if cert_path.exists() && key_path.exists() {
        let cert_pem =
            std::fs::read_to_string(&cert_path).map_err(|error| AppError::io(&cert_path, error))?;
        let key_pem =
            std::fs::read_to_string(&key_path).map_err(|error| AppError::io(&key_path, error))?;
        // Recomputed rather than cached: a fingerprint file that disagreed with
        // the certificate beside it would silently hand phones a pin they can
        // never match.
        let der = pem_to_der(&cert_pem)?;
        let fingerprint = spki_fingerprint(&der)?;
        return Ok(Identity {
            cert_pem,
            key_pem,
            fingerprint,
        });
    }

    let identity = mint(machine_name, addresses)?;
    std::fs::write(&cert_path, identity.cert_pem())
        .map_err(|error| AppError::io(&cert_path, error))?;
    std::fs::write(&key_path, identity.key_pem())
        .map_err(|error| AppError::io(&key_path, error))?;
    Ok(identity)
}

/// Delete the stored identity. Every pairing that trusted it is now worthless.
pub fn forget(data_dir: &Path) -> Result<()> {
    let (cert_path, key_path) = paths(data_dir);
    for path in [cert_path, key_path] {
        if path.exists() {
            std::fs::remove_file(&path).map_err(|error| AppError::io(&path, error))?;
        }
    }
    Ok(())
}

/// Strip PEM armour and decode the body.
pub fn pem_to_der(pem: &str) -> Result<Vec<u8>> {
    use base64::Engine as _;
    let body: String = pem
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(body.trim())
        .map_err(|_| malformed("PEM body"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> Identity {
        mint("TEST-MACHINE", &["192.168.1.42".to_owned()]).expect("mint")
    }

    #[test]
    fn a_minted_identity_carries_a_key_a_certificate_and_a_pin() {
        let minted = identity();
        assert!(minted.cert_pem().contains("BEGIN CERTIFICATE"));
        assert!(minted.key_pem().contains("PRIVATE KEY"));
        // 32 bytes of SHA-256 as unpadded base64url.
        assert_eq!(minted.fingerprint().len(), 43);
    }

    #[test]
    fn the_debug_output_never_prints_the_private_key() {
        // The one field here worth stealing. A derived Debug would print it
        // into any log line that formatted the surrounding struct.
        let printed = format!("{:?}", identity());
        assert!(printed.contains("<redacted>"));
        assert!(!printed.contains("PRIVATE KEY"));
    }

    #[test]
    fn the_fingerprint_is_stable_for_one_certificate() {
        let minted = identity();
        let der = pem_to_der(minted.cert_pem()).expect("der");
        assert_eq!(spki_fingerprint(&der).expect("pin"), minted.fingerprint());
    }

    #[test]
    fn two_identities_never_share_a_pin() {
        // If they did, a phone paired to one machine would trust another.
        assert_ne!(identity().fingerprint(), identity().fingerprint());
    }

    #[test]
    fn a_stored_identity_survives_a_restart_with_the_same_pin() {
        // The pin is what every paired phone compares against. A restart that
        // changed it would silently unpair every device.
        let dir = tempfile::tempdir().expect("tempdir");
        let first = load_or_mint(dir.path(), "TEST", &["10.0.0.1".to_owned()]).expect("first");
        let second = load_or_mint(dir.path(), "TEST", &["10.0.0.1".to_owned()]).expect("second");
        assert_eq!(first.fingerprint(), second.fingerprint());
    }

    #[test]
    fn forgetting_the_identity_mints_a_new_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = load_or_mint(dir.path(), "TEST", &["10.0.0.1".to_owned()]).expect("first");
        forget(dir.path()).expect("forget");
        let second = load_or_mint(dir.path(), "TEST", &["10.0.0.1".to_owned()]).expect("second");
        // Rotation is supposed to invalidate every pairing, and this is how.
        assert_ne!(first.fingerprint(), second.fingerprint());
    }

    #[test]
    fn a_truncated_certificate_is_refused_rather_than_guessed_at() {
        assert!(spki_fingerprint(&[0x30, 0x82]).is_err());
        assert!(spki_fingerprint(&[]).is_err());
    }
}
