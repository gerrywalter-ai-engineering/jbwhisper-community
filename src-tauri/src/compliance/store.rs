//! Where compliance history lives on this machine.
//!
//! # Why not `config.toml`
//!
//! `config.toml` is rewritten whole every time anybody changes a setting. An
//! append-only record that lives in a file which is routinely rewritten is not
//! append-only; it is one bad serialisation away from being gone. So the
//! compact effective state — mode, active acceptance id, hash — is cached in
//! configuration, where it belongs beside the other per-person settings, and
//! the immutable records live in their own file that nothing else writes.
//!
//! # One file per person
//!
//! Named by a hash of the Keycloak subject, so a directory listing does not
//! disclose which accounts have used this machine. The subject itself is inside
//! the file, where it is needed.
//!
//! # Append-only in practice
//!
//! [`ComplianceStore::append_acceptance`] and [`ComplianceStore::append_event`]
//! only ever add. [`ComplianceStore::revoke`] sets the revocation fields on one
//! record and rewrites the file with everything else byte-identical — it does
//! not remove the record, because "accepted and later withdrawn" and "never
//! accepted" are different facts.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

use super::audit::ComplianceEvent;
use super::contract::{sha256_hex, ComplianceContractAcceptance};

/// How many audit events one account's file keeps.
///
/// Bounded because this file is written on every capability denial, and a
/// restricted session that runs for an hour produces a steady trickle of them.
/// Acceptances are never trimmed — those are the records that matter, there are
/// a handful per account in a lifetime, and losing one would defeat the point.
const MAX_EVENTS: usize = 2_000;

/// The on-disk shape.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ComplianceHistory {
    pub subject: String,
    /// Every acceptance ever made for this account, oldest first. Never
    /// truncated.
    pub acceptances: Vec<ComplianceContractAcceptance>,
    /// Recent decisions, newest last. Trimmed at [`MAX_EVENTS`].
    pub events: Vec<ComplianceEvent>,
}

impl ComplianceHistory {
    /// The acceptance that currently switches enforcement off, if any.
    ///
    /// The newest record that still authorises. Older ones stay in the file and
    /// stay readable; they simply stop being the one in force.
    pub fn active_acceptance(&self) -> Option<&ComplianceContractAcceptance> {
        self.acceptances
            .iter()
            .rev()
            .find(|acceptance| acceptance.authorizes_override())
    }

    /// The newest acceptance whatever its state, for explaining why the
    /// override is not in force.
    pub fn latest_acceptance(&self) -> Option<&ComplianceContractAcceptance> {
        self.acceptances.last()
    }

    pub fn find(&self, acceptance_id: &str) -> Option<&ComplianceContractAcceptance> {
        self.acceptances
            .iter()
            .find(|acceptance| acceptance.acceptance_id == acceptance_id)
    }
}

/// Reads and writes one directory of per-account compliance files.
#[derive(Debug, Clone)]
pub struct ComplianceStore {
    directory: PathBuf,
}

impl ComplianceStore {
    pub fn new(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }

    /// The file one account's history lives in.
    ///
    /// Hashed, and truncated to 32 hex characters — 128 bits, which is far more
    /// than enough to make a collision between the handful of accounts on one
    /// machine impossible in practice, and short enough to be a sane filename.
    fn path_for(&self, subject: &str) -> PathBuf {
        let digest = sha256_hex(subject.as_bytes());
        self.directory.join(format!("{}.json", &digest[..32]))
    }

    /// Everything recorded for this account. An absent file is an empty
    /// history, not an error: a person who has never touched compliance
    /// settings has no file.
    pub fn load(&self, subject: &str) -> Result<ComplianceHistory> {
        let path = self.path_for(subject);
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Ok(ComplianceHistory {
                subject: subject.to_owned(),
                ..ComplianceHistory::default()
            });
        };
        let mut history: ComplianceHistory = serde_json::from_str(&raw).map_err(|error| {
            // Refused rather than repaired. A compliance history that cannot be
            // read is not the same as one that says nothing was ever accepted,
            // and treating the first as the second would silently switch
            // enforcement back on for somebody who had turned it off — or, far
            // worse, lose the record proving they had.
            AppError::Config(format!(
                "the compliance history at {} could not be read ({error}). It has not been \
                 changed; move it aside to start a fresh history.",
                path.display()
            ))
        })?;
        if history.subject.is_empty() {
            subject.clone_into(&mut history.subject);
        }
        Ok(history)
    }

    /// Write the whole file. Private, because every public mutation is additive
    /// and goes through one of the methods below.
    fn save(&self, history: &ComplianceHistory) -> Result<()> {
        std::fs::create_dir_all(&self.directory)
            .map_err(|error| AppError::io(&self.directory, error))?;
        let path = self.path_for(&history.subject);
        let json = serde_json::to_string_pretty(history)
            .map_err(|error| AppError::internal(format!("compliance history: {error}")))?;

        // Written to a sibling and renamed, so an interrupted write leaves the
        // previous history intact rather than a truncated file that the loader
        // above would then refuse.
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, json).map_err(|error| AppError::io(&temporary, error))?;
        std::fs::rename(&temporary, &path).map_err(|error| AppError::io(&path, error))?;
        Ok(())
    }

    /// Add an acceptance and return the stored copy.
    ///
    /// Refuses a record whose snapshot does not match its own hash. Persisting
    /// one would create an acceptance that can never authorise anything and
    /// whose failure looks like tampering.
    pub fn append_acceptance(
        &self,
        acceptance: ComplianceContractAcceptance,
    ) -> Result<ComplianceContractAcceptance> {
        if !acceptance.is_intact() {
            return Err(AppError::internal(
                "the compliance agreement did not match its own hash; nothing was stored",
            ));
        }
        let mut history = self.load(&acceptance.subject)?;
        history.subject.clone_from(&acceptance.subject);
        history.acceptances.push(acceptance.clone());
        self.save(&history)?;
        Ok(acceptance)
    }

    /// Mark one acceptance revoked, leaving everything else untouched.
    pub fn revoke(
        &self,
        subject: &str,
        acceptance_id: &str,
        revoked_by: &str,
        at: &str,
    ) -> Result<()> {
        let mut history = self.load(subject)?;
        let Some(acceptance) = history
            .acceptances
            .iter_mut()
            .find(|acceptance| acceptance.acceptance_id == acceptance_id)
        else {
            return Err(AppError::validation(
                "no such compliance acceptance for this account",
            ));
        };
        if acceptance.revoked_at.is_none() {
            acceptance.revoked_at = Some(at.to_owned());
            acceptance.revoked_by_subject = Some(revoked_by.to_owned());
        }
        self.save(&history)
    }

    /// Add one audit event.
    ///
    /// Failure is logged, not returned: an audit write that could refuse a
    /// capability decision would make the audit trail a way to change outcomes.
    /// The decision has already been made by the time this is called.
    pub fn append_event(&self, event: &ComplianceEvent) {
        if let Err(error) = self.try_append_event(event) {
            tracing::warn!(target: "compliance", %error, "could not record a compliance event");
        }
    }

    fn try_append_event(&self, event: &ComplianceEvent) -> Result<()> {
        let mut history = self.load(&event.subject)?;
        history.subject.clone_from(&event.subject);
        history.events.push(event.clone());
        if history.events.len() > MAX_EVENTS {
            let excess = history.events.len() - MAX_EVENTS;
            history.events.drain(..excess);
        }
        self.save(&history)
    }

    /// Whether this store can be written to at all.
    ///
    /// Used before a mode change, because the specification's ordering is
    /// "persist first, switch second" and a switch that cannot be recorded must
    /// not happen.
    pub fn is_writable(&self) -> bool {
        std::fs::create_dir_all(&self.directory).is_ok() && is_directory_writable(&self.directory)
    }
}

fn is_directory_writable(directory: &Path) -> bool {
    let probe = directory.join(".write-probe");
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compliance::contract::render_contract;
    use crate::compliance::model::{ActorType, AuthorizationSource};

    fn store() -> (tempfile::TempDir, ComplianceStore) {
        let directory = tempfile::tempdir().expect("temp dir");
        let store = ComplianceStore::new(directory.path().join("compliance"));
        (directory, store)
    }

    fn acceptance(subject: &str, id: &str) -> ComplianceContractAcceptance {
        let rendered = render_contract(None);
        ComplianceContractAcceptance {
            acceptance_id: id.into(),
            subject: subject.into(),
            actor_subject: subject.into(),
            actor_email: None,
            actor_type: ActorType::User,
            acting_on_behalf_of: None,
            entitlement_at_acceptance: "lifetime".into(),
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
        }
    }

    #[test]
    fn an_account_that_has_never_touched_compliance_has_an_empty_history() {
        let (_directory, store) = store();
        let history = store.load("user-1").expect("loadable");
        assert_eq!(history.subject, "user-1");
        assert!(history.acceptances.is_empty());
        assert!(history.active_acceptance().is_none());
    }

    #[test]
    fn an_acceptance_survives_a_round_trip_with_its_snapshot_intact() {
        let (_directory, store) = store();
        store
            .append_acceptance(acceptance("user-1", "acc-1"))
            .expect("stored");

        let history = store.load("user-1").expect("loadable");
        assert_eq!(history.acceptances.len(), 1);
        let stored = history.active_acceptance().expect("active");
        assert_eq!(stored.acceptance_id, "acc-1");
        assert!(
            stored.is_intact(),
            "the snapshot must survive byte-for-byte"
        );
    }

    #[test]
    fn two_people_on_one_machine_do_not_share_a_history() {
        let (_directory, store) = store();
        store
            .append_acceptance(acceptance("user-1", "acc-1"))
            .expect("stored");
        store
            .append_acceptance(acceptance("user-2", "acc-2"))
            .expect("stored");

        assert_eq!(store.load("user-1").expect("loadable").acceptances.len(), 1);
        assert_eq!(
            store
                .load("user-2")
                .expect("loadable")
                .acceptances
                .first()
                .expect("one")
                .acceptance_id,
            "acc-2"
        );
    }

    #[test]
    fn the_filename_does_not_disclose_the_account() {
        let (_directory, store) = store();
        store
            .append_acceptance(acceptance("ada@example.com", "acc-1"))
            .expect("stored");
        let name = store.path_for("ada@example.com");
        let name = name.file_name().expect("a name").to_string_lossy();
        assert!(!name.contains("ada"));
        assert!(!name.contains('@'));
    }

    #[test]
    fn revoking_marks_the_record_and_keeps_it() {
        // "Accepted and later withdrawn" and "never accepted" are different
        // facts. Deleting the row would make them the same one.
        let (_directory, store) = store();
        store
            .append_acceptance(acceptance("user-1", "acc-1"))
            .expect("stored");

        store
            .revoke("user-1", "acc-1", "user-1", "2026-08-20T10:00:00Z")
            .expect("revoked");

        let history = store.load("user-1").expect("loadable");
        assert_eq!(history.acceptances.len(), 1, "the record is not deleted");
        assert!(history.active_acceptance().is_none());
        let record = history.find("acc-1").expect("still there");
        assert_eq!(record.revoked_at.as_deref(), Some("2026-08-20T10:00:00Z"));
        assert!(
            record.is_intact(),
            "revocation does not damage the snapshot"
        );
    }

    #[test]
    fn a_second_acceptance_supersedes_the_first_without_erasing_it() {
        let (_directory, store) = store();
        store
            .append_acceptance(acceptance("user-1", "acc-1"))
            .expect("stored");
        store
            .revoke("user-1", "acc-1", "user-1", "2026-08-20T10:00:00Z")
            .expect("revoked");
        store
            .append_acceptance(acceptance("user-1", "acc-2"))
            .expect("stored");

        let history = store.load("user-1").expect("loadable");
        assert_eq!(history.acceptances.len(), 2);
        assert_eq!(
            history.active_acceptance().expect("active").acceptance_id,
            "acc-2"
        );
        assert!(history.find("acc-1").expect("kept").is_revoked());
    }

    #[test]
    fn a_tampered_acceptance_is_refused_rather_than_stored() {
        let (_directory, store) = store();
        let mut tampered = acceptance("user-1", "acc-1");
        tampered.contract_snapshot = "I agree to nothing".into();

        assert!(store.append_acceptance(tampered).is_err());
        assert!(store
            .load("user-1")
            .expect("loadable")
            .acceptances
            .is_empty());
    }

    #[test]
    fn an_unreadable_history_is_refused_rather_than_treated_as_empty() {
        // Reading "corrupt" as "nothing was ever accepted" would silently
        // switch enforcement back on — or lose the record proving somebody had
        // turned it off.
        let (_directory, store) = store();
        store
            .append_acceptance(acceptance("user-1", "acc-1"))
            .expect("stored");
        let path = store.path_for("user-1");
        std::fs::write(&path, "{ not json").expect("written");

        let error = store.load("user-1").expect_err("must refuse");
        assert!(error.to_string().contains("could not be read"));
        assert!(path.exists(), "the file is not deleted");
    }

    #[test]
    fn events_are_trimmed_but_acceptances_never_are() {
        use crate::compliance::audit::{ComplianceEvent, ComplianceEventKind};

        let (_directory, store) = store();
        store
            .append_acceptance(acceptance("user-1", "acc-1"))
            .expect("stored");

        // Two past the cap, so the trim is exercised without the test taking a
        // visible amount of time.
        let mut history = store.load("user-1").expect("loadable");
        for _ in 0..MAX_EVENTS + 2 {
            history.events.push(ComplianceEvent::new(
                ComplianceEventKind::CapabilityDenied,
                "user-1",
            ));
        }
        store.save(&history).expect("saved");
        store.append_event(&ComplianceEvent::new(
            ComplianceEventKind::ModeChanged,
            "user-1",
        ));

        let history = store.load("user-1").expect("loadable");
        assert_eq!(history.events.len(), MAX_EVENTS);
        assert_eq!(
            history.events.last().expect("newest").kind,
            ComplianceEventKind::ModeChanged,
            "the trim drops the oldest, not the newest"
        );
        assert_eq!(
            history.acceptances.len(),
            1,
            "acceptances are never trimmed"
        );
    }

    #[test]
    fn an_interrupted_write_leaves_the_previous_history_readable() {
        // The rename is what makes this true; the test proves no `.tmp` file is
        // left behind to be mistaken for the history.
        let (_directory, store) = store();
        store
            .append_acceptance(acceptance("user-1", "acc-1"))
            .expect("stored");
        let temporary = store.path_for("user-1").with_extension("json.tmp");
        assert!(!temporary.exists());
        assert!(store
            .load("user-1")
            .expect("loadable")
            .active_acceptance()
            .is_some());
    }

    #[test]
    fn a_writable_store_says_so() {
        let (_directory, store) = store();
        assert!(store.is_writable());
        // And the probe does not leave litter behind.
        assert!(!store.directory.join(".write-probe").exists());
    }
}
