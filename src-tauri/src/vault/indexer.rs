//! Scanning and incremental indexing.
//!
//! The scanner walks the configured vault and nothing else. Every candidate is
//! checked against the vault boundary before it is opened, so a symlink
//! pointing somewhere else is skipped rather than followed — the index can only
//! ever contain notes from the vault you chose.
//!
//! Work is proportional to what changed. A file whose size, modification time
//! and content hash all match what was recorded is skipped without being
//! chunked; a file that changed replaces only its own chunks; a file that
//! disappeared is removed. Editing one note in a large vault costs one note's
//! work.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::Serialize;
use walkdir::WalkDir;

use crate::config::VaultConfig;
use crate::error::{AppError, Result};
use crate::vault::embed::Embedder;
use crate::vault::markdown::{chunk_markdown, hash_text, ChunkLimits};
use crate::vault::sandbox::VaultRoot;
use crate::vault::store::{FileRecord, VaultStore};

/// Chunks embedded per request.
const EMBED_BATCH: usize = 64;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanReport {
    pub scanned: u64,
    /// Files skipped because nothing about them changed.
    pub unchanged: u64,
    pub indexed: u64,
    pub removed: u64,
    /// Files that could not be read or were outside the vault.
    pub skipped: u64,
    pub chunks: u64,
}

/// Include and exclude rules, compiled once.
#[derive(Debug)]
pub struct VaultFilter {
    include: GlobSet,
    exclude: GlobSet,
}

impl VaultFilter {
    pub fn new(config: &VaultConfig) -> Result<Self> {
        let mut excludes = config.exclude_globs.clone();
        excludes.push(format!(
            "{}/**",
            config
                .attachment_dir
                .to_string_lossy()
                .replace('\\', "/")
                .trim_end_matches('/')
        ));
        excludes.push("summaries/**".into());
        Ok(Self {
            include: build_globs(&config.include_globs)?,
            exclude: build_globs(&excludes)?,
        })
    }

    /// Whether a vault-relative path should be indexed.
    pub fn accepts(&self, relative: &str) -> bool {
        if self.exclude.is_match(relative) {
            return false;
        }
        self.include.is_match(relative)
    }
}

fn build_globs(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        let glob = Glob::new(pattern)
            .map_err(|error| AppError::validation(format!("invalid glob `{pattern}`: {error}")))?;
        builder.add(glob);
    }
    builder.build().map_err(|error| {
        AppError::validation(format!("could not compile the vault globs: {error}"))
    })
}

/// Walk the vault and bring the index up to date.
///
/// Blocking: it reads files. Callers run it off the async runtime.
pub fn scan(root: &VaultRoot, config: &VaultConfig, store: &VaultStore) -> Result<ScanReport> {
    let filter = VaultFilter::new(config)?;
    let limits = ChunkLimits::default();
    let mut report = ScanReport::default();
    let mut seen: HashSet<String> = HashSet::new();

    let mut walk_complete = true;
    for entry in WalkDir::new(root.path())
        // Not following links is the first half of staying inside the vault;
        // the boundary check below is the half that cannot be fooled.
        .follow_links(false)
    {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                walk_complete = false;
                report.skipped += 1;
                tracing::warn!(target: "vault", %error, "incomplete walk; deletion cleanup disabled");
                continue;
            }
        };
        if !entry.file_type().is_file() {
            continue;
        }

        let Ok(relative) = root.relativise(entry.path()) else {
            // Outside the vault, or vanished mid-walk.
            walk_complete = false;
            report.skipped += 1;
            continue;
        };

        if !filter.accepts(&relative) {
            continue;
        }
        report.scanned += 1;
        seen.insert(relative.clone());

        match index_file(root, &relative, entry.path(), config, store, limits) {
            Ok(Outcome::Unchanged) => report.unchanged += 1,
            Ok(Outcome::Indexed(chunks)) => {
                report.indexed += 1;
                report.chunks += chunks;
            }
            Ok(Outcome::Skipped) => report.skipped += 1,
            Err(error) => {
                // One unreadable note must not abandon the whole vault.
                tracing::warn!(target: "vault", path = %relative, %error, "could not index note");
                report.skipped += 1;
            }
        }
    }

    // Anything indexed before but no longer present has been deleted.
    for path in store.indexed_paths()? {
        if walk_complete && !seen.contains(&path) {
            store.remove_file(&path)?;
            report.removed += 1;
        }
    }

    tracing::info!(target: "vault", ?report, "vault scan complete");
    Ok(report)
}

enum Outcome {
    Unchanged,
    Indexed(u64),
    Skipped,
}

/// Whether a note's frontmatter says it is waiting for review: `status:
/// review` (or `pending`, `quarantined`), or a `review-required` tag.
pub fn awaits_review(content: &str) -> bool {
    let Some(rest) = content.trim_start_matches('\u{feff}').strip_prefix("---") else {
        return false;
    };
    let Some(end) = rest.find("\n---") else {
        return false;
    };
    rest[..end].lines().any(|line| {
        let line = line.trim().to_lowercase();
        let status = line
            .strip_prefix("status:")
            .map(|value| value.trim().trim_matches(['"', '\'']).to_owned());
        matches!(
            status.as_deref(),
            Some("review" | "pending" | "pending-review" | "quarantined")
        ) || (line.starts_with("tags:") && line.contains("review-required"))
    })
}

fn index_file(
    root: &VaultRoot,
    relative: &str,
    absolute: &Path,
    config: &VaultConfig,
    store: &VaultStore,
    limits: ChunkLimits,
) -> Result<Outcome> {
    // Belt and braces: the walk already stayed inside, and this proves it.
    if !root.contains(absolute) {
        return Ok(Outcome::Skipped);
    }

    let metadata = std::fs::metadata(absolute).map_err(|source| AppError::io(absolute, source))?;
    if metadata.len() > config.max_file_bytes {
        tracing::debug!(target: "vault", path = %relative, "note is larger than the limit; skipped");
        return Ok(Outcome::Skipped);
    }

    let modified_at = modified_at(&metadata);
    let previous = store.file_record(relative)?;

    let content = match std::fs::read_to_string(absolute) {
        Ok(content) => content,
        // A binary file that matched the globs is not a note.
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            return Ok(Outcome::Skipped)
        }
        Err(source) => return Err(AppError::io(absolute, source)),
    };

    // A note waiting for review (the voice agent's inbox: "quarantined from
    // retrieval until reviewed") is never evidence. Taken out of the index if
    // it was in; it comes back by itself once its status is changed.
    if awaits_review(&content) {
        if previous.is_some() {
            store.remove_file(relative)?;
        }
        tracing::debug!(target: "vault", path = %relative, "note awaits review; not indexed");
        return Ok(Outcome::Skipped);
    }

    let content_hash = hash_text(&content);

    // A touched-but-unmodified file keeps its chunks and their embeddings.
    if let Some(record) = &previous {
        if record.content_hash == content_hash {
            if record.modified_at != modified_at || record.size != metadata.len() {
                store.refresh_file_metadata(relative, &modified_at, metadata.len())?;
            }
            return Ok(Outcome::Unchanged);
        }
    }

    let mut chunks = chunk_markdown(relative, &content, &modified_at, limits);
    let vault_id = store.identity()?;
    for chunk in &mut chunks {
        chunk.id = format!(
            "vc_{}",
            hash_text(&format!("{vault_id}:{}:{}", chunk.id, chunk.hash))
        );
    }
    tracing::info!(target: "vault", path = relative, classification = if previous.is_some() { "changed" } else { "new" }, "indexing document");
    store.replace_file(
        &FileRecord {
            path: relative.to_owned(),
            modified_at,
            size: metadata.len(),
            content_hash,
        },
        &chunks,
    )?;

    Ok(Outcome::Indexed(chunks.len() as u64))
}

/// Modification time as a stable string.
fn modified_at(metadata: &std::fs::Metadata) -> String {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or_else(|| "0".to_owned(), |since| since.as_nanos().to_string())
}

/// Embed whatever is still missing a vector.
///
/// Returns how many chunks were embedded. Only chunks the store reports as
/// pending are sent, so an unchanged note is never uploaded twice.
pub async fn embed_pending(
    store: &VaultStore,
    embedder: &Arc<dyn Embedder>,
    budget: usize,
) -> Result<u64> {
    embed_batches(store, embedder, budget, |store, model, want| {
        store.chunks_missing_embeddings(model, want)
    })
    .await
}

/// Embed the pending chunks of specific notes.
///
/// The catch-up pass takes whatever is oldest, which is right when nobody is
/// watching. This is the other case: somebody looked at what is pending, ticked
/// some of it, and asked for those. Sending anything else would be sending
/// vault text they did not agree to send.
pub async fn embed_pending_for(
    store: &VaultStore,
    embedder: &Arc<dyn Embedder>,
    paths: &[String],
    budget: usize,
) -> Result<u64> {
    embed_batches(store, embedder, budget, |store, model, want| {
        store.chunks_missing_embeddings_for(model, paths, want)
    })
    .await
}

/// The batching loop both entry points share.
///
/// `fetch` decides which chunks are in scope; everything else — the budget, the
/// batch size, and the refusal to store a reply whose length does not match the
/// request — is the same either way. A vector stored against the wrong chunk
/// would corrupt search in a way no test would notice, so the check is here
/// rather than in each caller.
async fn embed_batches<F>(
    store: &VaultStore,
    embedder: &Arc<dyn Embedder>,
    budget: usize,
    fetch: F,
) -> Result<u64>
where
    F: Fn(&VaultStore, &str, usize) -> Result<Vec<(String, String)>>,
{
    let _lease = store.embedding_lease.lock().await;
    let mut embedded = 0;
    let mut attempted = 0;

    while attempted < budget as u64 {
        let batch = fetch(
            store,
            embedder.model(),
            EMBED_BATCH.min(budget - attempted as usize),
        )?;
        if batch.is_empty() {
            break;
        }

        let texts: Vec<String> = batch.iter().map(|(_, text)| text.clone()).collect();
        let vectors = embedder.embed(&texts).await?;

        if vectors.len() != batch.len() {
            return Err(AppError::internal(format!(
                "asked for {} embeddings and received {}",
                batch.len(),
                vectors.len()
            )));
        }

        attempted += batch.len() as u64;
        embedded += store.store_embedding_batch(embedder.model(), &batch, &vectors)?;
    }

    tracing::info!(target: "vault", newly_generated_embeddings = attempted, stored_embeddings = embedded, "embedding pass complete");
    Ok(embedded)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _directory: tempfile::TempDir,
        root: VaultRoot,
        store: VaultStore,
        config: VaultConfig,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = tempfile::tempdir().expect("temp dir");
            let vault = directory.path().join("SecondBrain");
            std::fs::create_dir_all(vault.join("Projects")).expect("dirs");

            Self {
                root: VaultRoot::new(&vault).expect("root"),
                store: VaultStore::in_memory().expect("store"),
                config: VaultConfig::default(),
                _directory: directory,
            }
        }

        fn write(&self, relative: &str, content: &str) {
            let path = self.root.path().join(relative);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("dirs");
            }
            std::fs::write(path, content).expect("write");
        }

        fn scan(&self) -> ScanReport {
            scan(&self.root, &self.config, &self.store).expect("scanned")
        }
    }

    #[test]
    fn an_empty_vault_indexes_to_an_empty_index_without_complaining() {
        // The expected state before any notes have been written.
        let fixture = Fixture::new();
        let report = fixture.scan();

        assert_eq!(report, ScanReport::default());
        assert_eq!(fixture.store.stats().expect("stats").files, 0);
    }

    #[test]
    fn notes_in_the_vault_are_indexed_and_searchable() {
        let fixture = Fixture::new();
        fixture.write(
            "Projects/Alpha.md",
            "# Alpha\n\nWe replaced the allocator to cut tail latency under load.\n",
        );

        let report = fixture.scan();

        assert_eq!(report.indexed, 1);
        assert!(report.chunks >= 1);
        assert!(!fixture
            .store
            .search_text("allocator", 10)
            .expect("searched")
            .is_empty());
    }

    #[test]
    fn a_second_scan_does_no_work_when_nothing_changed() {
        let fixture = Fixture::new();
        fixture.write(
            "Note.md",
            "# Note\n\nSome content that will not change at all.\n",
        );

        assert_eq!(fixture.scan().indexed, 1);

        let second = fixture.scan();
        assert_eq!(second.indexed, 0, "nothing to re-index");
        assert_eq!(second.unchanged, 1);
    }

    #[test]
    fn an_edited_note_is_reindexed_and_the_old_text_disappears() {
        let fixture = Fixture::new();
        fixture.write(
            "Note.md",
            "# Note\n\nThe original wording of this note here.\n",
        );
        fixture.scan();

        // A new size guarantees the cheap check notices, without depending on
        // filesystem timestamp resolution.
        fixture.write(
            "Note.md",
            "# Note\n\nCompletely different wording now, and rather longer than before.\n",
        );
        let report = fixture.scan();

        assert_eq!(report.indexed, 1);
        assert!(fixture
            .store
            .search_text("original", 10)
            .expect("searched")
            .is_empty());
        assert!(!fixture
            .store
            .search_text("Completely", 10)
            .expect("searched")
            .is_empty());
    }

    #[test]
    fn a_deleted_note_is_removed_from_the_index() {
        let fixture = Fixture::new();
        fixture.write(
            "Gone.md",
            "# Gone\n\nContent mentioning parquet files here.\n",
        );
        fixture.scan();

        std::fs::remove_file(fixture.root.path().join("Gone.md")).expect("removed");
        let report = fixture.scan();

        assert_eq!(report.removed, 1);
        assert!(fixture
            .store
            .search_text("parquet", 10)
            .expect("searched")
            .is_empty());
    }

    #[test]
    fn only_markdown_is_indexed() {
        let fixture = Fixture::new();
        fixture.write(
            "Note.md",
            "# Note\n\nMarkdown content that should be indexed.\n",
        );
        fixture.write("image.png", "not really a png");
        fixture.write("data.json", "{\"key\": \"value\"}");

        let report = fixture.scan();
        assert_eq!(report.scanned, 1, "only the note matched the include globs");
    }

    #[test]
    fn obsidian_internals_are_excluded() {
        let fixture = Fixture::new();
        fixture.write(
            ".obsidian/workspace.md",
            "# Workspace\n\nEditor state, not a note.\n",
        );
        fixture.write(
            "Real.md",
            "# Real\n\nAn actual note with actual content in it.\n",
        );

        let report = fixture.scan();
        assert_eq!(report.scanned, 1);
        assert!(fixture
            .store
            .search_text("Editor", 10)
            .expect("searched")
            .is_empty());
    }

    #[test]
    fn a_note_waiting_for_review_is_not_evidence() {
        let inbox = "---\ntitle: \"Review note\"\nstatus: review\ntags: [\"lizard-llm\", \"review-required\"]\n---\n\n# Review note\n";
        assert!(awaits_review(inbox));
        assert!(awaits_review("---\nstatus: \"pending\"\n---\nbody"));
        assert!(!awaits_review(
            "---\nstatus: approved\ntags: [\"lizard-llm\"]\n---\n\n# Note\n"
        ));
        assert!(!awaits_review(
            "# A note without frontmatter\nstatus: review in the body is not frontmatter"
        ));
    }

    #[test]
    fn a_note_larger_than_the_limit_is_skipped_rather_than_indexed() {
        let fixture = Fixture::new();
        let huge = "x".repeat((fixture.config.max_file_bytes + 1) as usize);
        fixture.write("Huge.md", &huge);

        let report = fixture.scan();
        assert_eq!(report.indexed, 0);
        assert_eq!(report.skipped, 1);
    }

    #[test]
    fn nothing_outside_the_vault_can_reach_the_index() {
        // The property the whole module exists for.
        let fixture = Fixture::new();
        let outside = fixture
            .root
            .path()
            .parent()
            .expect("parent")
            .join("Outside.md");
        std::fs::write(
            &outside,
            "# Outside\n\nThis note is not in the vault at all.\n",
        )
        .expect("write");

        fixture.write(
            "Inside.md",
            "# Inside\n\nThis note is in the vault where it belongs.\n",
        );
        fixture.scan();

        assert!(fixture
            .store
            .search_text("Outside", 10)
            .expect("searched")
            .is_empty());
        assert!(!fixture
            .store
            .search_text("Inside", 10)
            .expect("searched")
            .is_empty());

        for path in fixture.store.indexed_paths().expect("paths") {
            assert!(
                fixture.root.resolve(&path).is_ok(),
                "every indexed path must resolve inside the vault: {path}"
            );
        }
    }

    #[test]
    fn the_filter_accepts_notes_and_rejects_everything_else() {
        let filter = VaultFilter::new(&VaultConfig::default()).expect("filter");

        assert!(filter.accepts("Note.md"));
        assert!(filter.accepts("Projects/Deeply/Nested.md"));
        assert!(!filter.accepts("image.png"));
        assert!(!filter.accepts(".obsidian/app.md"));
        assert!(!filter.accepts(".trash/Deleted.md"));
    }

    #[test]
    fn an_invalid_glob_is_reported_rather_than_ignored() {
        let config = VaultConfig {
            include_globs: vec!["[unclosed".to_owned()],
            ..VaultConfig::default()
        };
        assert!(VaultFilter::new(&config).is_err());
    }
}
