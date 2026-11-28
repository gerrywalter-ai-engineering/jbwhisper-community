//! Windows Credential Manager.
//!
//! Where a production install keeps its API keys. A `.env` beside the
//! executable is fine for development and wrong for anything else: it is
//! plaintext, it is readable by anything running as the user, and it ends up in
//! backups, screen shares and — as this project found out twice — commits.
//!
//! Credential Manager stores the blob encrypted under the user's own logon
//! secret, so another account on the same machine cannot read it and it does
//! not travel in a file.
//!
//! The unsafe surface is deliberately three small functions. Each one wraps a
//! single Win32 call, converts its arguments at the boundary, and frees exactly
//! what the API allocated.

use crate::config::Provider;
use crate::error::{AppError, Result};

/// The prefix every credential this application owns is stored under.
///
/// Target names share one namespace with everything else on the machine, so a
/// generic name like `openai` would collide with another application's.
const TARGET_PREFIX: &str = "JBWhisperCommunity";

/// The Credential Manager target name for a provider.
pub fn target_name(provider: Provider) -> String {
    format!("{TARGET_PREFIX}/{}", provider.as_str())
}

/// A provider's target for one signed-in person.
///
/// Keys are personal. Two people using the same installation must not share an
/// OpenAI key — the second one would be spending the first one's money, and
/// neither would know. The subject is hashed rather than used raw: it is an
/// identity value and a Credential Manager target name is visible to anything
/// that can enumerate the store.
pub fn user_target_name(subject: &str, provider: Provider) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, subject.as_bytes());
    let short = digest
        .as_ref()
        .iter()
        .take(8)
        .fold(String::with_capacity(16), |mut out, byte| {
            use std::fmt::Write as _;
            let _ = write!(out, "{byte:02x}");
            out
        });
    format!("{TARGET_PREFIX}/u/{short}/{}", provider.as_str())
}

/// A namespaced target name for anything that is not a provider key.
///
/// The sign-in refresh token lives in the same vault for the same reasons a
/// provider key does, but it is not keyed by [`Provider`]. Rather than a second
/// copy of the Win32 calls, the functions below take a target name and the
/// provider ones are written in terms of them.
pub fn namespaced(suffix: &str) -> String {
    format!("{TARGET_PREFIX}/{suffix}")
}

#[cfg(windows)]
mod platform {
    use super::{target_name, AppError, Provider, Result};

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{ERROR_NOT_FOUND, FILETIME};
    use windows::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    };

    /// A NUL-terminated UTF-16 buffer, kept alive while a pointer to it is used.
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Store a provider's key.
    pub fn store(provider: Provider, key: &str) -> Result<()> {
        store_at(&target_name(provider), key).map_err(|error| {
            AppError::internal(format!(
                "could not store the {provider} key in Credential Manager: {error}"
            ))
        })
    }

    /// Store a secret under an arbitrary target name.
    pub fn store_at(target_name: &str, secret: &str) -> Result<()> {
        let target = wide(target_name);
        let mut blob: Vec<u8> = secret.as_bytes().to_vec();

        let credential = CREDENTIALW {
            Flags: windows::Win32::Security::Credentials::CRED_FLAGS(0),
            Type: CRED_TYPE_GENERIC,
            TargetName: windows::core::PWSTR(target.as_ptr().cast_mut()),
            Comment: windows::core::PWSTR::null(),
            LastWritten: FILETIME::default(),
            CredentialBlobSize: u32::try_from(blob.len())
                .map_err(|_| AppError::validation("that credential is too large to store"))?,
            CredentialBlob: blob.as_mut_ptr(),
            // Local machine rather than roaming: an API key should not follow a
            // roaming profile onto another machine.
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            AttributeCount: 0,
            Attributes: std::ptr::null_mut(),
            TargetAlias: windows::core::PWSTR::null(),
            UserName: windows::core::PWSTR::null(),
        };

        // SAFETY: `credential` borrows `target` and `blob`, both of which
        // outlive this call. `CredWriteW` copies what it needs and does not
        // retain either pointer.
        #[allow(unsafe_code)]
        unsafe { CredWriteW(&raw const credential, 0) }.map_err(|error| {
            AppError::internal(format!("Credential Manager refused the write: {error}"))
        })
    }

    /// Read a provider's key back, if one is stored.
    pub fn read(provider: Provider) -> Result<Option<String>> {
        read_at(&target_name(provider)).map_err(|error| {
            AppError::internal(format!(
                "could not read the {provider} key from Credential Manager: {error}"
            ))
        })
    }

    /// Read a secret stored under an arbitrary target name.
    pub fn read_at(target_name: &str) -> Result<Option<String>> {
        let target = wide(target_name);
        let mut credential = std::ptr::null_mut();

        // SAFETY: `target` is a NUL-terminated UTF-16 buffer alive for the call.
        // On success `credential` points at a block this function must free with
        // `CredFree`, which it does on every path below.
        #[allow(unsafe_code)]
        let outcome = unsafe {
            CredReadW(
                PCWSTR(target.as_ptr()),
                CRED_TYPE_GENERIC,
                None,
                &raw mut credential,
            )
        };

        if let Err(error) = outcome {
            // Nothing stored is not a failure — it is the ordinary state before
            // somebody has entered a key.
            if error.code() == ERROR_NOT_FOUND.to_hresult() {
                return Ok(None);
            }
            return Err(AppError::internal(format!(
                "Credential Manager refused the read: {error}"
            )));
        }

        if credential.is_null() {
            return Ok(None);
        }

        // SAFETY: `credential` is non-null and was written by `CredReadW`, so
        // the blob pointer and length it carries describe a valid region.
        #[allow(unsafe_code)]
        let key = unsafe {
            let blob = std::slice::from_raw_parts(
                (*credential).CredentialBlob,
                (*credential).CredentialBlobSize as usize,
            );
            let key = String::from_utf8_lossy(blob).into_owned();
            CredFree(credential.cast());
            key
        };

        Ok(Some(key).filter(|key| !key.trim().is_empty()))
    }

    /// Remove a provider's key.
    ///
    /// Removing one that is not there succeeds: the caller wanted it gone, and
    /// it is.
    pub fn remove(provider: Provider) -> Result<()> {
        remove_at(&target_name(provider)).map_err(|error| {
            AppError::internal(format!(
                "could not remove the {provider} key from Credential Manager: {error}"
            ))
        })
    }

    /// Remove a secret stored under an arbitrary target name.
    pub fn remove_at(target_name: &str) -> Result<()> {
        let target = wide(target_name);

        // SAFETY: `target` is a NUL-terminated UTF-16 buffer alive for the call.
        #[allow(unsafe_code)]
        let outcome = unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) };

        match outcome {
            Ok(()) => Ok(()),
            Err(error) if error.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
            Err(error) => Err(AppError::internal(format!(
                "Credential Manager refused the delete: {error}"
            ))),
        }
    }
}

/// The non-Windows build, so the rest of the crate compiles anywhere.
///
/// This application only ships for Windows; these exist so a developer on
/// another platform can run the test suite rather than to offer a real vault.
#[cfg(not(windows))]
mod platform {
    use super::{AppError, Provider, Result};

    fn unsupported() -> AppError {
        AppError::validation("Credential Manager is only available on Windows")
    }

    pub fn store(_provider: Provider, _key: &str) -> Result<()> {
        Err(unsupported())
    }

    pub fn read(_provider: Provider) -> Result<Option<String>> {
        Ok(None)
    }

    pub fn remove(_provider: Provider) -> Result<()> {
        Ok(())
    }

    pub fn store_at(_target_name: &str, _secret: &str) -> Result<()> {
        Err(unsupported())
    }

    pub fn read_at(_target_name: &str) -> Result<Option<String>> {
        Ok(None)
    }

    pub fn remove_at(_target_name: &str) -> Result<()> {
        Ok(())
    }
}

pub use platform::{read, read_at, remove, remove_at, store, store_at};

/// Whether this build can store credentials in the OS vault at all.
pub const fn is_available() -> bool {
    cfg!(windows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_name_is_namespaced_to_this_application() {
        // Target names share one namespace with everything else on the machine.
        let name = target_name(Provider::OpenAi);

        assert!(name.starts_with(TARGET_PREFIX));
        assert!(name.ends_with("openai"));
        assert_ne!(name, "openai", "a bare name would collide");
    }

    #[test]
    fn every_provider_gets_its_own_target() {
        let names: Vec<String> = Provider::ALL.iter().map(|p| target_name(*p)).collect();
        let mut unique = names.clone();
        unique.sort();
        unique.dedup();

        assert_eq!(names.len(), unique.len(), "two providers share a target");
    }

    #[cfg(windows)]
    #[test]
    fn a_key_survives_a_round_trip_through_the_os_vault() {
        // The real thing: written to Credential Manager and read back. Uses the
        // aux-free OpenRouter slot and removes it afterwards so a developer's
        // real key is never touched.
        let provider = Provider::OpenRouter;
        let existing = read(provider).expect("readable");

        let secret = "sk-test-round-trip-not-a-real-key";
        store(provider, secret).expect("stored");
        assert_eq!(read(provider).expect("readable").as_deref(), Some(secret));

        remove(provider).expect("removed");
        assert!(read(provider).expect("readable").is_none());

        // Put back whatever was there before this test ran.
        if let Some(original) = existing {
            store(provider, &original).expect("restored");
        }
    }

    #[cfg(windows)]
    #[test]
    fn removing_a_key_that_is_not_there_succeeds() {
        // The caller wanted it gone, and it is.
        let provider = Provider::OpenAi;
        let existing = read(provider).expect("readable");
        if existing.is_some() {
            // A real key is configured; removing it would be rude even briefly.
            return;
        }

        remove(provider).expect("removing nothing is fine");
    }

    #[test]
    fn the_build_reports_whether_it_has_a_vault() {
        assert_eq!(is_available(), cfg!(windows));
    }

    /// Two people on one machine must not share a key.
    ///
    /// The failure this prevents is quiet and expensive: the second person to
    /// sign in inherits the first one's OpenAI key and spends their money, and
    /// neither of them can see that it is happening.
    #[test]
    fn each_person_gets_their_own_credential_target() {
        let alice = user_target_name("alice-subject", Provider::OpenAi);
        let bob = user_target_name("bob-subject", Provider::OpenAi);
        assert_ne!(alice, bob);
        assert_ne!(alice, target_name(Provider::OpenAi));
    }

    #[test]
    fn one_person_gets_a_different_target_per_provider() {
        let subject = "alice-subject";
        assert_ne!(
            user_target_name(subject, Provider::OpenAi),
            user_target_name(subject, Provider::OpenRouter)
        );
    }

    #[test]
    fn the_same_person_always_resolves_to_the_same_target() {
        assert_eq!(
            user_target_name("alice-subject", Provider::OpenAi),
            user_target_name("alice-subject", Provider::OpenAi),
            "a key stored under one name must be readable under the same one"
        );
    }

    /// The subject is an identity value and a target name is visible to
    /// anything that can enumerate the credential store.
    #[test]
    fn the_target_name_does_not_contain_the_subject() {
        let target = user_target_name("alice@example.com-0f0e5e6a", Provider::OpenAi);
        assert!(!target.contains("alice"));
        assert!(!target.contains("0f0e5e6a"));
        assert!(target.starts_with(TARGET_PREFIX));
    }
}
