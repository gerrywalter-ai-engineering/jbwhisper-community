//! Where the application keeps its local state.
//!
//! Everything the app produces — configuration, database, vector index, logs,
//! recordings, screenshots, transcripts — lives under a single data directory so
//! that "delete my data" is one operation the user can reason about.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::error::{AppError, Result};

/// Overrides the data directory. Useful for tests and portable installs.
const DATA_DIR_ENV: &str = "SB_DATA_DIR";

const QUALIFIER: &str = "com";
const ORGANISATION: &str = "JBWhisper";
const APPLICATION: &str = "Community";

#[derive(Debug, Clone, Serialize)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub config_file: PathBuf,
    pub logs_dir: PathBuf,
    pub database_file: PathBuf,
    pub index_dir: PathBuf,
    pub sessions_dir: PathBuf,
    pub recordings_dir: PathBuf,
    pub screenshots_dir: PathBuf,
    pub benchmarks_dir: PathBuf,
    /// Per-account compliance history. Its own directory because what it holds
    /// is append-only and must not share a file with anything that is rewritten.
    pub compliance_dir: PathBuf,
    /// The Candidate Voice Profile and the samples it was derived from.
    ///
    /// Its own directory rather than a file beside the config, because
    /// "forget how I sound" has to be a deletion somebody can point at — and
    /// because per-language profiles will live beside it.
    pub voice_dir: PathBuf,
    /// Training sessions: settings, transcripts, analysis and reports.
    ///
    /// Separate from `sessions_dir`, which holds interview logs. A training
    /// session is not an interview — nothing in it was answered, and deleting
    /// every interview must not take somebody's training data with it.
    /// [`crate::training::store`] owns what goes inside; this directory itself
    /// is created at startup so a session never has to invent it, while the
    /// `sessions/` folder beneath it appears only when a session actually
    /// starts.
    pub training_dir: PathBuf,
}

impl AppPaths {
    /// Resolve the data directory from `SB_DATA_DIR`, falling back to the
    /// platform application-data location (`%APPDATA%` on Windows).
    pub fn resolve() -> Result<Self> {
        let data_dir = match std::env::var_os(DATA_DIR_ENV) {
            Some(raw) if !raw.is_empty() => PathBuf::from(raw),
            _ => directories::ProjectDirs::from(QUALIFIER, ORGANISATION, APPLICATION)
                .map(|dirs| dirs.data_dir().to_path_buf())
                .ok_or_else(|| {
                    AppError::Config(
                        "could not determine the platform data directory; set SB_DATA_DIR".into(),
                    )
                })?,
        };

        Ok(Self::rooted_at(data_dir))
    }

    /// Build a path set rooted at an explicit directory.
    pub fn rooted_at(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        Self {
            config_file: data_dir.join("config.toml"),
            logs_dir: data_dir.join("logs"),
            database_file: data_dir.join("secondbrain.sqlite"),
            index_dir: data_dir.join("index"),
            sessions_dir: data_dir.join("sessions"),
            recordings_dir: data_dir.join("recordings"),
            screenshots_dir: data_dir.join("screenshots"),
            benchmarks_dir: data_dir.join("benchmarks"),
            compliance_dir: data_dir.join("compliance"),
            voice_dir: data_dir.join("voice"),
            training_dir: data_dir.join("training"),
            data_dir,
        }
    }

    /// Create every directory the application writes to.
    pub fn ensure(&self) -> Result<()> {
        for dir in [
            &self.data_dir,
            &self.logs_dir,
            &self.index_dir,
            &self.sessions_dir,
            &self.recordings_dir,
            &self.screenshots_dir,
            &self.benchmarks_dir,
            &self.compliance_dir,
            &self.voice_dir,
            &self.training_dir,
        ] {
            create_dir(dir)?;
        }
        Ok(())
    }
}

fn create_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path).map_err(|source| AppError::io(path, source))
}

/// Resolve a renderer-supplied path and refuse anything outside `root`.
///
/// The sibling of [`crate::vault::VaultRoot::resolve`], for the directories the
/// application owns rather than the one the user pointed it at. Several IPC
/// commands take a path — a session log to read back, a recording directory to
/// merge or clean up — and those paths arrive from the renderer, which is not
/// where a boundary should be enforced.
///
/// The check is on *canonical* paths, for the reasons the vault sandbox spells
/// out: comparing the strings a caller supplied catches `..` and nothing else,
/// not a symlink pointing away and not the same directory spelled two ways.
/// `root` is canonicalised too, so a data directory reached through a symlink
/// (`SB_DATA_DIR` pointing at one is ordinary) still matches its own contents.
pub fn resolve_within(root: &Path, requested: &Path) -> Result<PathBuf> {
    let canonical_root = root
        .canonicalize()
        .map_err(|source| AppError::io(root, source))?;
    let resolved = requested
        .canonicalize()
        .map_err(|source| AppError::io(requested, source))?;

    if !resolved.starts_with(&canonical_root) {
        return Err(AppError::validation(format!(
            "`{}` is outside `{}`",
            requested.display(),
            canonical_root.display()
        )));
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ensure_creates_every_directory() {
        let temp = tempfile::tempdir().expect("temp dir");
        let paths = AppPaths::rooted_at(temp.path().join("sb"));

        paths.ensure().expect("directories created");

        assert!(paths.data_dir.is_dir());
        assert!(paths.logs_dir.is_dir());
        assert!(paths.recordings_dir.is_dir());
        assert!(paths.screenshots_dir.is_dir());
        assert!(paths.voice_dir.is_dir());
        assert!(paths.training_dir.is_dir());
        // Only the directory itself. Nothing is written under `sessions/`
        // outside a training session, so it must not exist yet.
        assert!(!paths.training_dir.join("sessions").exists());
        // The config file is written by the config loader, not by `ensure`.
        assert!(!paths.config_file.exists());
    }

    #[test]
    fn config_and_database_sit_directly_under_the_data_dir() {
        let paths = AppPaths::rooted_at("C:/data/sb");
        assert_eq!(paths.config_file, PathBuf::from("C:/data/sb/config.toml"));
        assert_eq!(
            paths.database_file,
            PathBuf::from("C:/data/sb/secondbrain.sqlite")
        );
    }

    #[test]
    fn a_path_inside_the_root_resolves() {
        let temp = tempfile::tempdir().expect("temp dir");
        let inside = temp.path().join("sessions");
        std::fs::create_dir_all(&inside).expect("dir");
        std::fs::write(inside.join("monday.jsonl"), "{}").expect("file");

        let resolved = resolve_within(&inside, &inside.join("monday.jsonl")).expect("resolves");
        assert!(resolved.starts_with(inside.canonicalize().expect("canonical")));
    }

    #[test]
    fn a_traversal_out_of_the_root_is_refused() {
        let temp = tempfile::tempdir().expect("temp dir");
        let inside = temp.path().join("sessions");
        std::fs::create_dir_all(&inside).expect("dir");
        std::fs::write(temp.path().join("secrets.txt"), "do not read me").expect("outside");

        let error =
            resolve_within(&inside, &inside.join("../secrets.txt")).expect_err("must be refused");
        assert_eq!(error.kind(), "validation");
        assert!(error.to_string().contains("outside"));
    }

    #[test]
    fn an_absolute_path_elsewhere_is_refused() {
        let temp = tempfile::tempdir().expect("temp dir");
        let inside = temp.path().join("sessions");
        std::fs::create_dir_all(&inside).expect("dir");
        let elsewhere = temp.path().join("elsewhere.txt");
        std::fs::write(&elsewhere, "x").expect("file");

        assert!(resolve_within(&inside, &elsewhere).is_err());
    }

    #[test]
    fn a_path_that_does_not_exist_is_an_error_rather_than_a_pass() {
        let temp = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir_all(temp.path().join("sessions")).expect("dir");

        assert!(resolve_within(
            &temp.path().join("sessions"),
            &temp.path().join("sessions/missing.jsonl")
        )
        .is_err());
    }
}
