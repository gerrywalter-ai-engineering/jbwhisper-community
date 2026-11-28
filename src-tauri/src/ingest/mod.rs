//! Uploaded documents retain their original bytes, complete extracted content, and local assets.
//! Generated session and answer notes retain their separate composition pipeline.

pub mod answer;
pub mod categorise;
pub mod document;
pub mod extract;
pub mod note;
mod pdf;
pub mod session;
pub mod training;
mod word;

pub use answer::{store as store_answer, AnsweredQuestion};
pub use categorise::{categorise, UNCATEGORISED};
pub use extract::{Extracted, SourceKind};
pub use note::Note;
pub use training::{
    entry_id as training_entry_id, store as store_training_entry, ReviewStatus, TrainingEntry,
    TranscriptLine,
};

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::config::AppConfig;
use crate::error::{AppError, Result};
use crate::llm::LlmClient;
use crate::secrets::SecretStore;
use crate::vault::{VaultIndex, VaultRoot};

/// What an ingest produced.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ingested {
    /// Where the note landed, relative to the vault.
    pub path: String,
    pub title: String,
    pub summary: String,
    pub topics: Vec<String>,
    /// Bytes of markdown written.
    pub bytes: usize,
    /// The vault after reindexing, so the caller can show what changed.
    pub vault_files: u64,
    pub vault_chunks: u64,
    pub embedded_chunks: u64,
    /// Indexed content can be searched lexically while vectors are pending.
    pub processing_status: String,
}

/// Read a file, have a model write it up, and put it in the vault.
pub async fn ingest_file(
    client: &LlmClient,
    vault: &VaultIndex,
    config: &AppConfig,
    secrets: &SecretStore,
    path: &Path,
) -> Result<Ingested> {
    let _ = (client, secrets); // Upload fidelity does not depend on an LLM.
    document::ingest(vault, config, path).await
}

/// Write a note into the vault and reindex.
pub(crate) async fn write_and_index(
    vault: &VaultIndex,
    root: &VaultRoot,
    config: &AppConfig,
    note: &Note,
    markdown: &str,
) -> Result<Ingested> {
    // The folder first. The sandbox resolves against canonical paths, so a note
    // inside a folder that does not exist yet cannot be resolved at all — and
    // creating the folder through the sandbox is what keeps a model-chosen name
    // from becoming a directory somewhere else.
    let folder = ensure_folder(root, &note.folder)?;

    let relative = unique_path(root, &folder, &note.title)?;
    let absolute = root.resolve(&relative)?;
    std::fs::write(&absolute, markdown).map_err(|error| AppError::io(&absolute, error))?;

    tracing::info!(
        target: "ingest",
        path = %relative,
        bytes = markdown.len(),
        "note written to the vault"
    );

    // Indexed immediately: a note that is in the vault but not in the index is
    // invisible to retrieval, which is the same as not having added it.
    vault.rescan(&config.vault).await?;
    let stats = vault.status().stats;

    Ok(Ingested {
        path: relative,
        title: note.title.clone(),
        summary: note.summary.clone(),
        topics: note.topics.clone(),
        bytes: markdown.len(),
        vault_files: stats.files,
        vault_chunks: stats.chunks,
        embedded_chunks: stats.embedded_chunks,
        processing_status: "indexed".to_owned(),
    })
}

/// Create a note's folder inside the vault, returning its sanitised name.
///
/// Resolved through the sandbox before it is created: the name came from a
/// model, and `../../Documents` must become a folder in the vault rather than
/// one beside it.
///
/// Sanitised **per segment**, because a folder can legitimately be nested.
/// Sanitising the whole string at once turned `Interview Questions/GenAI` into
/// the single folder `Interview Questions GenAI` — `/` is not in the allowed set
/// and became a space — which silently defeated
/// [`is_generated_answer`](crate::context::is_generated_answer): it matches a
/// path *segment*, and there was no longer a segment to match. Every
/// categorised answer this application wrote was therefore filed where it read
/// as the candidate's own notes, which is the one thing the folder exists to
/// prevent. A traversal still cannot survive, because each segment is sanitised
/// exactly as before and the result goes through the sandbox anyway.
fn ensure_folder(root: &VaultRoot, folder: &str) -> Result<String> {
    // Traversal markers are dropped rather than sanitised. Sanitising turns
    // `..` into the fallback name, so `../../etc` would become the folder
    // `Untitled/Untitled/etc` — inside the vault, so safe, but not a directory
    // anybody would want. Dropping them keeps the previous behaviour.
    let segments: Vec<String> = folder
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|segment| !segment.is_empty() && *segment != "." && *segment != "..")
        .map(sanitise)
        .collect();

    let mut name = String::new();
    for segment in segments {
        if !name.is_empty() {
            name.push('/');
        }
        name.push_str(&segment);

        // Created one level at a time, because the sandbox resolves against
        // *canonical* paths: a two-level folder whose first level does not
        // exist yet cannot be canonicalised at all, and `resolve` would reject
        // it as being outside the vault. Each level is therefore checked and
        // created before the next is resolved.
        let absolute = root.resolve(&name)?;
        std::fs::create_dir_all(&absolute).map_err(|error| AppError::io(&absolute, error))?;
    }

    if name.is_empty() {
        // Nothing usable was supplied. One fallback folder rather than the
        // vault root, because scattering loose notes through somebody's vault
        // root is not this function's decision to make.
        name = sanitise("");
        let absolute = root.resolve(&name)?;
        std::fs::create_dir_all(&absolute).map_err(|error| AppError::io(&absolute, error))?;
    }
    Ok(name)
}

/// A vault-relative path for a note, not colliding with an existing one.
///
/// The title comes from a model, so it is sanitised rather than trusted, and
/// then checked against the sandbox anyway.
fn unique_path(root: &VaultRoot, folder: &str, title: &str) -> Result<String> {
    let stem = sanitise(title);

    for attempt in 0..100 {
        let candidate = if attempt == 0 {
            format!("{folder}/{stem}.md")
        } else {
            format!("{folder}/{stem} {}.md", attempt + 1)
        };

        // Through the sandbox even to test for existence: a resolve that fails
        // means the name escaped the vault, and that is worth an error rather
        // than a quieter retry.
        if !root.resolve(&candidate)?.exists() {
            return Ok(candidate);
        }
    }

    Err(AppError::validation(format!(
        "there are already a hundred notes called `{stem}`; rename the source"
    )))
}

/// Make a model's words safe to use as a path component.
///
/// Separators are stripped rather than escaped. The sandbox would catch a
/// traversal anyway, but a name that cannot express one is better than a name
/// that is checked for it.
fn sanitise(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || " -_".contains(character) {
                character
            } else {
                ' '
            }
        })
        .collect();

    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(['-', '_', ' ']).to_owned();

    if trimmed.is_empty() {
        "Untitled".to_owned()
    } else {
        trimmed.chars().take(80).collect()
    }
}

/// Where a vault-relative note lives on disk.
pub fn note_path(root: &VaultRoot, relative: &str) -> Result<PathBuf> {
    root.resolve(relative)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> (tempfile::TempDir, VaultRoot) {
        let directory = tempfile::tempdir().expect("temp dir");
        let root = VaultRoot::new(directory.path()).expect("root");
        (directory, root)
    }

    #[test]
    fn a_title_becomes_a_filename_in_its_folder() {
        let (_directory, root) = root();
        let folder = ensure_folder(&root, "Work").expect("folder");
        let path = unique_path(&root, &folder, "Inference runtime tail latency").expect("path");

        assert_eq!(path, "Work/Inference runtime tail latency.md");
    }

    #[test]
    fn a_second_note_with_the_same_title_does_not_overwrite_the_first() {
        // Silently replacing a note somebody had edited is worse than a
        // duplicate they can delete.
        let (directory, root) = root();
        std::fs::create_dir_all(directory.path().join("Work")).expect("folder");
        std::fs::write(directory.path().join("Work/Runtime.md"), "existing").expect("note");

        let folder = ensure_folder(&root, "Work").expect("folder");
        let path = unique_path(&root, &folder, "Runtime").expect("path");
        assert_eq!(path, "Work/Runtime 2.md");
        assert_eq!(
            std::fs::read_to_string(directory.path().join("Work/Runtime.md")).expect("read"),
            "existing",
            "the original was modified"
        );
    }

    #[test]
    fn a_title_that_tries_to_escape_the_vault_cannot() {
        // The model chooses this string. That is exactly the case the sandbox
        // exists for — but the name should not be able to express it either.
        let (_directory, root) = root();
        let folder = ensure_folder(&root, "Work").expect("folder");
        let path = unique_path(&root, &folder, "../../../.ssh/authorized_keys").expect("path");

        assert!(!path.contains(".."), "{path}");
        assert!(path.starts_with("Work/"), "{path}");
        assert!(root.resolve(&path).is_ok());
    }

    #[test]
    fn a_nested_folder_keeps_its_segments() {
        // The bug this guards: sanitising the whole string at once turned
        // `Interview Questions/GenAI` into one folder called `Interview
        // Questions GenAI`, because `/` is not in the allowed set and became a
        // space. `is_generated_answer` matches a path *segment*, so there was
        // no longer a segment to match, and every categorised answer this
        // application wrote was classified as the candidate's own notes — the
        // exact laundering that folder exists to prevent.
        let (directory, root) = root();

        let folder = ensure_folder(&root, "Interview Questions/GenAI").expect("folder");
        assert_eq!(folder, "Interview Questions/GenAI");
        assert!(directory.path().join("Interview Questions/GenAI").is_dir());

        let path = unique_path(&root, &folder, "Answer").expect("path");
        assert_eq!(path, "Interview Questions/GenAI/Answer.md");
        assert!(
            crate::context::is_generated_answer(&path),
            "a categorised answer must still be recognised as machine-written"
        );
    }

    #[test]
    fn a_nested_folder_sanitises_every_segment_it_keeps() {
        let (_directory, root) = root();

        let folder = ensure_folder(&root, "Trained Answers/C++ : Rust").expect("folder");
        assert_eq!(folder, "Trained Answers/C Rust");
        assert!(crate::context::is_trained_answer(&format!("{folder}/x.md")));
    }

    #[test]
    fn a_traversal_hidden_in_a_nested_folder_still_cannot_escape() {
        // Splitting on the separator must not become a way to smuggle `..`
        // through: each segment is sanitised exactly as a single one was.
        let (directory, root) = root();

        let folder = ensure_folder(&root, "Trained Answers/../../etc").expect("folder");
        assert!(!folder.contains(".."), "{folder}");
        assert_eq!(folder, "Trained Answers/etc");
        assert!(root.resolve(&folder).is_ok());
        assert!(directory.path().join(&folder).is_dir());
        assert!(
            !directory
                .path()
                .parent()
                .expect("parent")
                .join("etc")
                .exists(),
            "nothing was created beside the vault"
        );
    }

    #[test]
    fn a_folder_of_nothing_but_separators_still_produces_one_name() {
        let (_directory, root) = root();
        assert_eq!(ensure_folder(&root, "///").expect("folder"), "Untitled");
        assert_eq!(ensure_folder(&root, "").expect("folder"), "Untitled");
    }

    #[test]
    fn a_folder_that_tries_to_escape_cannot_either() {
        let (directory, root) = root();
        let folder = ensure_folder(&root, "../../etc").expect("folder");
        let path = unique_path(&root, &folder, "Notes").expect("path");

        assert!(!path.contains(".."), "{path}");
        assert!(root.resolve(&path).is_ok());
        assert!(
            directory.path().join(&folder).is_dir(),
            "the folder was created inside the vault, not beside it"
        );
    }

    #[test]
    fn a_title_of_only_punctuation_still_produces_a_name() {
        let (_directory, root) = root();
        let folder = ensure_folder(&root, "Work").expect("folder");
        let path = unique_path(&root, &folder, "///***").expect("path");

        assert_eq!(path, "Work/Untitled.md");
    }

    #[test]
    fn a_very_long_title_is_bounded() {
        assert!(sanitise(&"word ".repeat(200)).chars().count() <= 80);
    }

    #[test]
    fn sanitising_keeps_what_reads_naturally_in_a_filename() {
        assert_eq!(
            sanitise("Payments migration - Q3"),
            "Payments migration - Q3"
        );
        assert_eq!(sanitise("  spaced   out  "), "spaced out");
        assert_eq!(sanitise("C++ / Rust: notes"), "C Rust notes");
    }
}
