//! Migrations.
//!
//! Two kinds of state outlive a build: the configuration file and the vault
//! index. Both need to survive an upgrade without anybody thinking about it,
//! and neither may be quietly discarded when it does not.
//!
//! * **Settings** migrate through an explicit chain of named steps on the raw
//!   TOML, before serde has applied defaults over whatever the old field was
//!   called. A version we have no step for is an error naming the version, not
//!   a reset. See [`settings`].
//! * **The index** migrates by `user_version` in SQLite, in `vault::store`.
//!   Its content is derived from the vault, so a schema we cannot migrate can
//!   be rebuilt by rescanning — which is why that one is allowed to start over
//!   and this one is not.
//!
//! The asymmetry is the whole design. A rebuilt index costs a few minutes of
//! scanning; a reset configuration costs somebody their model routing and vault
//! path, and they find out mid-interview.

pub mod settings;

pub use settings::{migrate, Migration, CURRENT_VERSION};

use std::path::Path;

use crate::error::{AppError, Result};

/// Copy a file aside before migrating it.
///
/// Named with the schema it was written for, so several upgrades leave several
/// backups rather than one that keeps being overwritten by the previous
/// attempt.
pub fn back_up(path: &Path, from_version: u32) -> Result<std::path::PathBuf> {
    let backup = path.with_extension(format!("v{from_version}.bak.toml"));
    std::fs::copy(path, &backup).map_err(|error| AppError::io(&backup, error))?;

    tracing::info!(target: "migrate", path = %backup.display(), "configuration backed up");
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_backup_is_named_for_the_schema_it_was_written_for() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("config.toml");
        std::fs::write(&path, "schema_version = 0\n").expect("written");

        let backup = back_up(&path, 0).expect("backed up");

        assert!(backup.to_string_lossy().contains("v0.bak"));
        assert_eq!(
            std::fs::read_to_string(&backup).expect("readable"),
            "schema_version = 0\n"
        );
        assert!(path.exists(), "the original is copied, not moved");
    }

    #[test]
    fn two_upgrades_leave_two_backups() {
        // One backup that keeps being overwritten is one backup that is always
        // the previous failed attempt.
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("config.toml");
        std::fs::write(&path, "schema_version = 0\n").expect("written");

        let first = back_up(&path, 0).expect("backed up");
        std::fs::write(&path, "schema_version = 1\n").expect("written");
        let second = back_up(&path, 1).expect("backed up");

        assert_ne!(first, second);
        assert!(first.exists() && second.exists());
    }

    #[test]
    fn backing_up_a_file_that_is_not_there_says_so() {
        let directory = tempfile::tempdir().expect("temp dir");
        assert!(back_up(&directory.path().join("absent.toml"), 0).is_err());
    }
}
