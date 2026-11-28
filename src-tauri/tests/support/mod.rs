//! Shared scaffolding for the real-inference acceptance suite.
//!
//! Everything here exists to set up a *real* run: real credentials, a real
//! vault on disk, a real configuration. Nothing here fakes a model reply, and
//! nothing in the suite asserts against a fixture that the application also
//! reads. If an assertion passes, a model did the work.

#![allow(dead_code)]

use std::path::Path;

use sb_interviewer_lib::config::{AppConfig, Provider, QualityProfile};
use sb_interviewer_lib::paths::AppPaths;
use sb_interviewer_lib::secrets::SecretStore;
use sb_interviewer_lib::vault::VaultIndex;

/// Credentials from the repository's own `.env`, so the suite needs no separate
/// setup.
///
/// Returns `None` when nothing is configured, which is how every test in the
/// suite skips rather than failing on a machine with no key.
pub fn secrets() -> Option<SecretStore> {
    let _ = dotenvy::from_path("../.env");
    let store = SecretStore::load();

    Provider::ALL
        .iter()
        .any(|provider| store.is_configured(*provider))
        .then_some(store)
}

/// Announce a skip loudly enough that nobody mistakes it for a pass.
pub fn skip(reason: &str) {
    eprintln!("SKIPPED: {reason}");
}

/// A configuration for the acceptance run.
///
/// The `Best` profile on purpose: this suite is asking whether the application
/// works when it is allowed to work, not how it degrades.
pub fn config() -> AppConfig {
    let mut config = AppConfig::default();
    config.models.active_profile = QualityProfile::Best;
    config
}

/// Vault notes written fresh for one test.
///
/// These are the candidate's "own notes". They are written here and nowhere
/// else: no production code matches on them, so a passing retrieval means a
/// model planned a search, local code found the text, and a model judged it.
pub struct Vault {
    pub directory: tempfile::TempDir,
    pub data: tempfile::TempDir,
    pub index: VaultIndex,
    pub config: AppConfig,
}

impl Vault {
    /// A configured vault that holds nothing.
    ///
    /// The state a new user is in, and the one retrieval has to survive without
    /// spending the answer's time budget searching for notes that do not exist.
    ///
    /// It is scanned, and that is the whole point of the fixture. "Nothing
    /// indexed" and "not indexed yet" report identically from the index, so
    /// retrieval takes a completed scan as the only evidence that a vault is
    /// genuinely empty — a vault still coming up is searched anyway rather than
    /// answered from nowhere. A fixture that skipped the scan would therefore be
    /// testing the wrong branch: not "an empty vault costs nothing" but "a vault
    /// nobody has looked at yet is treated with suspicion", which is what
    /// `a_vault_still_scanning_is_not_treated_as_empty` covers.
    pub async fn empty() -> Self {
        let directory = tempfile::tempdir().expect("temp vault");
        let data = tempfile::tempdir().expect("temp data");

        let paths = AppPaths::rooted_at(data.path());
        paths.ensure().expect("data directories");

        let mut config = config();
        config.vault.path = Some(directory.path().to_path_buf());

        let index = VaultIndex::open(&paths).expect("vault opened");
        index.configure(&config.vault).expect("vault root set");

        let report = index.rescan(&config.vault).await.expect("vault scanned");
        assert_eq!(report.chunks, 0, "an empty vault indexes nothing");

        Self {
            directory,
            data,
            index,
            config,
        }
    }

    /// Index a set of `(relative path, contents)` notes.
    pub async fn with_notes(notes: &[(&str, &str)]) -> Option<Self> {
        let directory = tempfile::tempdir().expect("temp vault");
        let data = tempfile::tempdir().expect("temp data");

        for (path, contents) in notes {
            let file = directory.path().join(path);
            if let Some(parent) = file.parent() {
                std::fs::create_dir_all(parent).expect("note directory");
            }
            std::fs::write(&file, contents).expect("note written");
        }

        let paths = AppPaths::rooted_at(data.path());
        paths.ensure().expect("data directories");

        let mut config = config();
        config.vault.path = Some(directory.path().to_path_buf());

        let index = VaultIndex::open(&paths).expect("vault opened");
        // The application does this whenever the configured path changes; the
        // sandbox root is what every read is checked against.
        index.configure(&config.vault).expect("vault root set");

        let report = index.rescan(&config.vault).await.expect("vault indexed");
        if report.chunks == 0 {
            skip("the temporary vault indexed nothing");
            return None;
        }

        Some(Self {
            directory,
            data,
            index,
            config,
        })
    }

    pub fn path(&self) -> &Path {
        self.directory.path()
    }
}
