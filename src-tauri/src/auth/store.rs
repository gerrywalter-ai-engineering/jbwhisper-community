//! Where the refresh token lives between runs.
//!
//! It is the only piece of the session that survives the process, and it goes
//! into Windows Credential Manager — encrypted under the user's own logon
//! secret, unreadable by another account on the machine, and not sitting in a
//! file that ends up in a backup, a screen share or a commit.
//!
//! Access and ID tokens are deliberately absent from this module. They live in
//! process memory and die with it.
//!
//! Beside the token sits a small, non-secret record of who the session belongs
//! to. It exists so the gate can say *"signing in as ada@example.com"* while
//! the network is still being waited on, instead of showing an anonymous
//! spinner.

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::secrets::vault;

/// Suffixes under the application's Credential Manager namespace.
const REFRESH_TOKEN_TARGET: &str = "auth/refresh-token";
const ACCOUNT_TARGET: &str = "auth/account";

/// The non-secret half: who the stored token belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredAccount {
    /// The stable identifier from the ID token's `sub`.
    pub subject: String,
    pub email: String,
    #[serde(default)]
    pub display_name: Option<String>,
}

/// Read the stored refresh token, if a session was saved.
pub fn read_refresh_token() -> Result<Option<String>> {
    vault::read_at(&vault::namespaced(REFRESH_TOKEN_TARGET))
}

/// Save (or replace) the refresh token.
///
/// The provider rotates these, so this runs after every successful grant and
/// the previous value is overwritten rather than accumulated.
pub fn write_refresh_token(token: &str) -> Result<()> {
    vault::store_at(&vault::namespaced(REFRESH_TOKEN_TARGET), token)
}

pub fn read_account() -> Result<Option<StoredAccount>> {
    let raw = vault::read_at(&vault::namespaced(ACCOUNT_TARGET))?;
    // A record that will not parse is treated as absent rather than as an
    // error: it costs one silent browser sign-in, where failing would leave the
    // user stuck at a screen they cannot act on.
    Ok(raw.and_then(|raw| serde_json::from_str(&raw).ok()))
}

pub fn write_account(account: &StoredAccount) -> Result<()> {
    let encoded = serde_json::to_string(account).map_err(|error| {
        crate::error::AppError::internal(format!("could not encode the account record: {error}"))
    })?;
    vault::store_at(&vault::namespaced(ACCOUNT_TARGET), &encoded)
}

/// Forget everything about the signed-in account.
///
/// Both entries are cleared even if the first delete fails, because a stored
/// token surviving a sign-out is the worse of the two failures: the account
/// record is only a name to display.
pub fn clear() -> Result<()> {
    let token = vault::remove_at(&vault::namespaced(REFRESH_TOKEN_TARGET));
    let account = vault::remove_at(&vault::namespaced(ACCOUNT_TARGET));
    token.and(account)
}

/// Whether this build can persist a session at all.
pub const fn is_available() -> bool {
    vault::is_available()
}

/// Serialises the tests that touch the real Credential Manager entries.
///
/// Two of them do: the round-trip below, and the sign-out test in the parent
/// module — because signing out calls [`clear`] for real. Run concurrently, one
/// deletes the entry the other has just written and asserted on, which showed up
/// as a suite that failed roughly one run in three. The lock is test-only; the
/// production paths are free to race because the last writer genuinely wins.
/// A tokio mutex rather than a `std` one: the sign-out test is async and holds
/// the guard across an await, which a `std` guard must never be.
#[cfg(test)]
pub(super) static VAULT_GUARD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Puts the developer's real session back when a test that touched the vault
/// finishes.
///
/// These tests write to the actual Credential Manager, because that is the only
/// way to prove the wrapper works. Without this, running `cargo test` silently
/// signs the developer out of the installed app — the sign-out test calls the
/// real `clear()`, and nothing put the entries back. That is a genuinely
/// baffling thing to discover an hour later.
///
/// Restoring in `Drop` rather than at the end of the test body means a
/// panicking test does not leave the session destroyed either.
#[cfg(test)]
pub(super) struct PreservedSession {
    token: Option<String>,
    account: Option<StoredAccount>,
}

#[cfg(test)]
impl PreservedSession {
    pub(super) fn capture() -> Self {
        Self {
            token: read_refresh_token().unwrap_or(None),
            account: read_account().unwrap_or(None),
        }
    }
}

#[cfg(test)]
impl Drop for PreservedSession {
    fn drop(&mut self) {
        let _ = clear();
        if let Some(token) = &self.token {
            let _ = write_refresh_token(token);
        }
        if let Some(account) = &self.account {
            let _ = write_account(account);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_entries_do_not_collide_with_each_other_or_with_provider_keys() {
        let token = vault::namespaced(REFRESH_TOKEN_TARGET);
        let account = vault::namespaced(ACCOUNT_TARGET);

        assert_ne!(token, account);
        assert!(token.starts_with("JBWhisperCommunity/"));
        assert!(account.starts_with("JBWhisperCommunity/"));
        // Provider keys are `<prefix>/openai`; auth entries are `<prefix>/auth/…`.
        assert!(token.contains("/auth/"));
    }

    #[test]
    fn an_account_record_round_trips_through_json() {
        let account = StoredAccount {
            subject: "5f1e-…".to_owned(),
            email: "ada@example.com".to_owned(),
            display_name: Some("Ada Lovelace".to_owned()),
        };
        let encoded = serde_json::to_string(&account).expect("encodes");
        let decoded: StoredAccount = serde_json::from_str(&encoded).expect("decodes");
        assert_eq!(decoded, account);
    }

    /// The stored record is shown in the UI, so it must never be a place a
    /// token could be smuggled into.
    #[test]
    fn the_account_record_holds_no_token_shaped_field() {
        let encoded = serde_json::to_string(&StoredAccount {
            subject: "s".to_owned(),
            email: "a@b.c".to_owned(),
            display_name: None,
        })
        .expect("encodes");

        for forbidden in ["token", "secret", "refresh", "access"] {
            assert!(
                !encoded.contains(forbidden),
                "the account record must not carry a {forbidden}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_refresh_token_survives_a_round_trip_and_can_be_cleared() {
        let _guard = VAULT_GUARD.blocking_lock();
        // Anything already stored is put back when this returns, so a developer
        // running the suite is not signed out by it.
        let _preserved = PreservedSession::capture();

        write_refresh_token("rt-round-trip-not-a-real-token").expect("stored");
        assert_eq!(
            read_refresh_token().expect("readable").as_deref(),
            Some("rt-round-trip-not-a-real-token")
        );

        clear().expect("cleared");
        assert!(read_refresh_token().expect("readable").is_none());
        assert!(read_account().expect("readable").is_none());
    }
}
