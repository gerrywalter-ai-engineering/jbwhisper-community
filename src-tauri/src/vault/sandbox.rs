//! The vault boundary.
//!
//! Everything that reads a note goes through here, and nothing reads a note any
//! other way. The indexer walks only inside the configured vault; the retrieval
//! tools in phase 6 resolve only inside it; a model that asks for
//! `../../.ssh/id_rsa` gets an error rather than a file.
//!
//! The check is done on *canonical* paths, so it cannot be defeated by `..`
//! segments, by a symlink pointing outside, or by the same directory spelled
//! two different ways. Comparing the strings a caller supplied would catch the
//! first of those and none of the others.

use std::path::{Component, Path, PathBuf};

use crate::error::{AppError, Result};

/// A vault root that has been checked to exist.
#[derive(Debug, Clone)]
pub struct VaultRoot {
    canonical: PathBuf,
}

impl VaultRoot {
    /// Establish the boundary.
    pub fn new(root: &Path) -> Result<Self> {
        if !root.is_dir() {
            return Err(AppError::validation(format!(
                "the vault path `{}` is not a directory",
                root.display()
            )));
        }

        let canonical = root
            .canonicalize()
            .map_err(|source| AppError::io(root, source))?;

        Ok(Self { canonical })
    }

    pub fn path(&self) -> &Path {
        &self.canonical
    }

    /// Resolve a vault-relative path to a real one, refusing to escape.
    ///
    /// This is the only way a note is opened. A path that resolves outside the
    /// vault — however it was spelled — is rejected.
    pub fn resolve(&self, relative: &str) -> Result<PathBuf> {
        let requested = Path::new(relative);

        // An absolute path is never vault-relative, whatever it points at.
        if requested.is_absolute() {
            return Err(escaped(relative));
        }
        // Windows path prefixes (`C:`, `\\?\`, `\\server\share`) are not
        // relative either, and `is_absolute` alone does not catch `C:foo`.
        if requested
            .components()
            .any(|component| matches!(component, Component::Prefix(_) | Component::RootDir))
        {
            return Err(escaped(relative));
        }

        let joined = self.canonical.join(requested);

        // Canonicalising resolves `..` and follows symlinks, which is exactly
        // what has to be checked. A path that does not exist yet cannot be
        // canonicalised, so its parent is checked instead.
        let resolved = if let Ok(resolved) = joined.canonicalize() {
            resolved
        } else {
            // The note does not exist yet. Bound-check where it *would* go, so
            // the caller is told it is missing rather than that it escaped.
            let parent = joined
                .parent()
                .ok_or_else(|| escaped(relative))?
                .canonicalize()
                .map_err(|_| AppError::validation(format!("`{relative}` is not in the vault")))?;
            if !parent.starts_with(&self.canonical) {
                return Err(escaped(relative));
            }
            parent.join(joined.file_name().ok_or_else(|| escaped(relative))?)
        };

        if !resolved.starts_with(&self.canonical) {
            return Err(escaped(relative));
        }

        Ok(resolved)
    }

    /// The vault-relative form of an absolute path inside the vault.
    ///
    /// Always forward slashes, so an identifier stored on one machine reads the
    /// same on another.
    pub fn relativise(&self, path: &Path) -> Result<String> {
        let canonical = path
            .canonicalize()
            .map_err(|source| AppError::io(path, source))?;

        let relative = canonical.strip_prefix(&self.canonical).map_err(|_| {
            AppError::validation(format!("`{}` is not in the vault", path.display()))
        })?;

        Ok(relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"))
    }

    /// Whether a path lies inside the vault.
    pub fn contains(&self, path: &Path) -> bool {
        path.canonicalize()
            .is_ok_and(|canonical| canonical.starts_with(&self.canonical))
    }
}

fn escaped(relative: &str) -> AppError {
    AppError::validation(format!(
        "`{relative}` is outside the vault; only notes inside the configured vault can be read"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _directory: tempfile::TempDir,
        root: VaultRoot,
    }

    fn fixture() -> Fixture {
        let directory = tempfile::tempdir().expect("temp dir");
        let vault = directory.path().join("SecondBrain");
        std::fs::create_dir_all(vault.join("Projects")).expect("dirs");
        std::fs::write(vault.join("Projects/Alpha.md"), "# Alpha\n\nBody.\n").expect("note");

        // A file outside the vault, of the kind a traversal would aim for.
        std::fs::write(directory.path().join("secrets.txt"), "do not read me").expect("outside");

        let root = VaultRoot::new(&vault).expect("root");
        Fixture {
            _directory: directory,
            root,
        }
    }

    #[test]
    fn a_note_inside_the_vault_resolves() {
        let fixture = fixture();
        let resolved = fixture.root.resolve("Projects/Alpha.md").expect("resolves");
        assert!(resolved.is_file());
        assert!(resolved.starts_with(fixture.root.path()));
    }

    #[test]
    fn a_traversal_out_of_the_vault_is_refused() {
        let fixture = fixture();
        let error = fixture
            .root
            .resolve("../secrets.txt")
            .expect_err("must be refused");

        assert_eq!(error.kind(), "validation");
        assert!(error.to_string().contains("outside the vault"));
    }

    #[test]
    fn a_deep_traversal_is_refused_too() {
        let fixture = fixture();
        assert!(fixture.root.resolve("Projects/../../secrets.txt").is_err());
        assert!(fixture
            .root
            .resolve("../../../../../../etc/passwd")
            .is_err());
    }

    #[test]
    fn an_absolute_path_is_never_accepted() {
        let fixture = fixture();
        assert!(fixture
            .root
            .resolve("C:\\Windows\\System32\\config")
            .is_err());
        assert!(fixture.root.resolve("/etc/passwd").is_err());
        assert!(fixture.root.resolve("\\\\server\\share\\file.md").is_err());
    }

    #[test]
    fn a_drive_relative_path_is_refused() {
        // `C:notes.md` is neither absolute nor vault-relative; it means
        // "relative to the current directory on drive C".
        let fixture = fixture();
        assert!(fixture.root.resolve("C:notes.md").is_err());
    }

    #[test]
    fn a_path_that_does_not_exist_yet_is_still_bounds_checked() {
        let fixture = fixture();
        // Inside: allowed, so callers can be told the note is missing rather
        // than that they were naughty.
        assert!(fixture.root.resolve("Projects/NotWritten.md").is_ok());
        // Outside: refused, even though neither file exists.
        assert!(fixture.root.resolve("../NotWritten.md").is_err());
    }

    #[test]
    fn relativising_uses_forward_slashes_on_every_platform() {
        let fixture = fixture();
        let absolute = fixture.root.resolve("Projects/Alpha.md").expect("resolves");
        assert_eq!(
            fixture.root.relativise(&absolute).expect("relativised"),
            "Projects/Alpha.md"
        );
    }

    #[test]
    fn a_file_outside_the_vault_cannot_be_relativised() {
        let fixture = fixture();
        let outside = fixture
            .root
            .path()
            .parent()
            .expect("parent")
            .join("secrets.txt");
        assert!(fixture.root.relativise(&outside).is_err());
    }

    #[test]
    fn containment_follows_the_real_location_not_the_spelling() {
        let fixture = fixture();
        let inside = fixture.root.resolve("Projects/Alpha.md").expect("resolves");
        let outside = fixture
            .root
            .path()
            .parent()
            .expect("parent")
            .join("secrets.txt");

        assert!(fixture.root.contains(&inside));
        assert!(!fixture.root.contains(&outside));
    }

    #[test]
    fn a_vault_path_that_is_not_a_directory_is_rejected_up_front() {
        let directory = tempfile::tempdir().expect("temp dir");
        let file = directory.path().join("not-a-vault.txt");
        std::fs::write(&file, "x").expect("write");

        assert!(VaultRoot::new(&file).is_err());
        assert!(VaultRoot::new(&directory.path().join("missing")).is_err());
    }
}
