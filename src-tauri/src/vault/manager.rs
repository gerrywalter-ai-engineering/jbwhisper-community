//! The running index.
//!
//! Holds the open database and the current vault boundary, and is the only
//! thing the rest of the application talks to about notes. Nothing above this
//! layer knows where the vault is on disk, which is what keeps [`sandbox`]
//! unavoidable rather than merely available.
//!
//! [`sandbox`]: crate::vault::sandbox

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use serde::Serialize;

use crate::config::VaultConfig;
use crate::error::{AppError, Result};
use crate::paths::AppPaths;
use crate::vault::indexer::{self, ScanReport};
use crate::vault::sandbox::VaultRoot;
use crate::vault::store::{IndexStats, ScoredChunk, VaultStore};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultStatus {
    /// Whether a vault path is configured at all.
    pub configured: bool,
    /// The configured path, if any. Shown so the user can see what is indexed.
    pub path: Option<String>,
    pub vault_id: Option<String>,
    pub name: Option<String>,
    pub environment: Option<String>,
    pub scanning: bool,
    pub stats: IndexStats,
    pub last_scan: Option<ScanReport>,
    pub last_error: Option<String>,
}

pub struct VaultIndex {
    store: Arc<RwLock<Arc<VaultStore>>>,
    index_dir: std::path::PathBuf,
    configuration: RwLock<Option<VaultConfig>>,
    root: Arc<RwLock<Option<VaultRoot>>>,
    lifecycle: Arc<Mutex<()>>,
    scanning: AtomicBool,
    last_scan: RwLock<Option<ScanReport>>,
    last_error: RwLock<Option<String>>,
}

impl std::fmt::Debug for VaultIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultIndex").finish_non_exhaustive()
    }
}

impl VaultIndex {
    /// Open the index database. The vault itself is attached separately, once
    /// the user has chosen one.
    pub fn open(paths: &AppPaths) -> Result<Self> {
        std::fs::create_dir_all(&paths.index_dir)
            .map_err(|source| AppError::io(&paths.index_dir, source))?;

        let store = VaultStore::in_memory()?;

        Ok(Self {
            store: Arc::new(RwLock::new(Arc::new(store))),
            index_dir: paths.index_dir.clone(),
            configuration: RwLock::new(None),
            root: Arc::new(RwLock::new(None)),
            lifecycle: Arc::new(Mutex::new(())),
            scanning: AtomicBool::new(false),
            last_scan: RwLock::new(None),
            last_error: RwLock::new(None),
        })
    }

    pub fn store(&self) -> Arc<VaultStore> {
        self.store
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn snapshot(&self) -> Result<(VaultRoot, Arc<VaultStore>)> {
        let _guard = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Ok((self.root()?, self.store()))
    }

    pub fn identity(&self) -> Result<String> {
        let _guard = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.root()?;
        self.store().identity()
    }

    pub fn conversation_path(&self) -> Result<std::path::PathBuf> {
        let _guard = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let root = self.root()?;
        let id = self.store().identity()?;
        let root_hash = crate::vault::markdown::hash_text(&root.path().to_string_lossy());
        let dir = self.index_dir.join(id).join(root_hash);
        std::fs::create_dir_all(&dir).map_err(|source| AppError::io(&dir, source))?;
        Ok(dir.join("conversations.sqlite"))
    }

    /// The vault boundary, or an error naming what the user still has to do.
    pub fn root(&self) -> Result<VaultRoot> {
        self.root
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(|| {
                AppError::validation(
                    "no Obsidian vault is configured; choose one in the vault settings",
                )
            })
    }

    pub fn is_configured(&self) -> bool {
        self.root
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// Point the index at the configured vault.
    ///
    /// Each vault opens its own persistent database. Switching preserves the
    /// previous database and detaching exposes an empty in-memory store.
    pub fn configure(&self, config: &VaultConfig) -> Result<()> {
        let _lifecycle = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self
            .configuration
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            == Some(config)
        {
            return Ok(());
        }
        if self.scanning.load(Ordering::SeqCst) {
            return Err(AppError::validation(
                "wait for the current vault scan before switching vaults",
            ));
        }
        let Some(path) = &config.path else {
            *self.store.write().unwrap_or_else(PoisonError::into_inner) =
                Arc::new(VaultStore::in_memory()?);
            *self.root.write().unwrap_or_else(PoisonError::into_inner) = None;
            *self
                .configuration
                .write()
                .unwrap_or_else(PoisonError::into_inner) = None;
            *self
                .last_scan
                .write()
                .unwrap_or_else(PoisonError::into_inner) = None;
            *self
                .last_error
                .write()
                .unwrap_or_else(PoisonError::into_inner) = None;
            return Ok(());
        };

        let previous_id = self.store().identity()?;
        let next = VaultRoot::new(path)?;
        let id = config.effective_id()?;
        if !["test", "production"].contains(&config.environment.as_str()) {
            return Err(AppError::validation(
                "vault environment must be test or production",
            ));
        }
        if config.attachment_dir.is_absolute()
            || config
                .attachment_dir
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(AppError::validation(
                "attachment_dir must stay relative to the vault root",
            ));
        }
        let same_database = self
            .configuration
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|current| {
                current.index_path == config.index_path && current.path == config.path
            });
        if previous_id == id && same_database {
            self.store().validate_identity(
                &id,
                &next.path().to_string_lossy(),
                &config.environment,
                &format!(
                    "{:?}:{}:{}",
                    config.embedding_provider,
                    config.embedding_model,
                    config.embedding_model_version
                ),
            )?;
            *self
                .configuration
                .write()
                .unwrap_or_else(PoisonError::into_inner) = Some(config.clone());
            return Ok(());
        }
        let db = config
            .index_path
            .clone()
            .unwrap_or_else(|| self.index_dir.join(&id).join("vault.sqlite"));
        if let Some(parent) = db.parent() {
            std::fs::create_dir_all(parent).map_err(|source| AppError::io(parent, source))?;
        }
        if !db.exists() && config.index_path.is_none() && config.environment == "test" {
            let legacy = VaultStore::open(&self.index_dir.join("vault.sqlite"))?;
            let legacy_id = legacy.identity()?;
            if (legacy_id == "unconfigured" || legacy_id == id)
                && legacy.migrate_legacy(next.path(), &db)?
            {
                legacy.validate_identity(
                    &id,
                    &next.path().to_string_lossy(),
                    &config.environment,
                    &format!(
                        "{:?}:{}:{}",
                        config.embedding_provider,
                        config.embedding_model,
                        config.embedding_model_version
                    ),
                )?;
            }
        }
        let store = VaultStore::open(&db)?;
        store.validate_identity(
            &id,
            &next.path().to_string_lossy(),
            &config.environment,
            &format!(
                "{:?}:{}:{}",
                config.embedding_provider, config.embedding_model, config.embedding_model_version
            ),
        )?;
        tracing::info!(target: "vault", vault_id = %id, database = %db.display(), stats = ?store.stats()?, "loaded persistent index");
        *self.store.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(store);
        *self.root.write().unwrap_or_else(PoisonError::into_inner) = Some(next);
        *self
            .configuration
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(config.clone());
        if previous_id != id {
            *self
                .last_scan
                .write()
                .unwrap_or_else(PoisonError::into_inner) = None;
            *self
                .last_error
                .write()
                .unwrap_or_else(PoisonError::into_inner) = None;
        }
        Ok(())
    }

    /// Walk the vault and bring the index up to date.
    ///
    /// Blocking work runs off the async runtime. Concurrent calls are refused
    /// rather than queued: two walkers would fight over the same rows.
    pub async fn rescan(&self, config: &VaultConfig) -> Result<ScanReport> {
        if self.scanning.swap(true, Ordering::SeqCst) {
            return Err(AppError::validation("a vault scan is already running"));
        }

        let store = Arc::clone(&self.store);
        let config = config.clone();
        let root = Arc::clone(&self.root);
        let lifecycle = Arc::clone(&self.lifecycle);
        let outcome = tokio::task::spawn_blocking(move || {
            let _lifecycle = lifecycle.lock().unwrap_or_else(PoisonError::into_inner);
            let store = store.read().unwrap_or_else(PoisonError::into_inner).clone();
            let root = root
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
                .ok_or_else(|| {
                    AppError::validation(
                        "no Obsidian vault is configured; choose one in the vault settings",
                    )
                })?;
            if config.effective_id()? != store.identity()? {
                return Err(AppError::validation(
                    "vault changed before scan; retry with active configuration",
                ));
            }
            indexer::scan(&root, &config, &store)
        })
        .await;

        let report = match outcome {
            Ok(Ok(report)) => report,
            Ok(Err(error)) => {
                self.scanning.store(false, Ordering::SeqCst);
                self.record_error(&error.to_string());
                return Err(error);
            }
            Err(error) => {
                self.scanning.store(false, Ordering::SeqCst);
                let message = format!("the vault scan task failed: {error}");
                self.record_error(&message);
                return Err(AppError::internal(message));
            }
        };

        *self
            .last_scan
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(report);
        *self
            .last_error
            .write()
            .unwrap_or_else(PoisonError::into_inner) = if report.skipped > 0 {
            Some(format!("Scan incomplete: {} files or directories could not be indexed; see local logs for paths and errors", report.skipped))
        } else {
            None
        };
        self.scanning.store(false, Ordering::SeqCst);

        Ok(report)
    }

    pub fn search_text(&self, query: &str, limit: usize) -> Result<Vec<ScoredChunk>> {
        let _guard = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.root()?;
        self.store().search_text(query, limit)
    }

    pub fn status(&self) -> VaultStatus {
        let _guard = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let config = self
            .configuration
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let root = self.root.read().unwrap_or_else(PoisonError::into_inner);

        VaultStatus {
            configured: root.is_some(),
            vault_id: config.as_ref().and_then(|c| c.effective_id().ok()),
            name: config.as_ref().map(|c| c.name.clone()),
            environment: config.as_ref().map(|c| c.environment.clone()),
            path: root.as_ref().map(|root| root.path().display().to_string()),
            scanning: self.scanning.load(Ordering::SeqCst),
            stats: self.store().stats().unwrap_or_default(),
            last_scan: *self
                .last_scan
                .read()
                .unwrap_or_else(PoisonError::into_inner),
            last_error: self
                .last_error
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        }
    }

    pub fn record_store_error(&self, store: &Arc<VaultStore>, message: &str) {
        let _guard = self
            .lifecycle
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if Arc::ptr_eq(store, &self.store()) {
            self.record_error(message);
        }
    }

    pub fn record_error(&self, message: &str) {
        *self
            .last_error
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(message.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths() -> (tempfile::TempDir, AppPaths) {
        let directory = tempfile::tempdir().expect("temp dir");
        let paths = AppPaths::rooted_at(directory.path());
        paths.ensure().expect("dirs");
        (directory, paths)
    }

    #[derive(Debug)]
    struct Counter(std::sync::atomic::AtomicUsize);

    #[async_trait::async_trait]
    impl crate::vault::embed::Embedder for Counter {
        fn model(&self) -> &'static str {
            "text-embedding-3-small"
        }

        async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
            self.0.fetch_add(texts.len(), Ordering::SeqCst);
            Ok(texts.iter().map(|_| vec![0.1, 0.2]).collect())
        }
    }

    #[test]
    fn an_index_with_no_vault_reports_that_rather_than_failing_to_open() {
        let (_directory, paths) = paths();
        let index = VaultIndex::open(&paths).expect("opens");

        assert!(!index.is_configured());
        let status = index.status();
        assert!(!status.configured);
        assert_eq!(status.stats.files, 0);
    }

    #[test]
    fn asking_for_the_root_without_a_vault_says_what_to_do_about_it() {
        let (_directory, paths) = paths();
        let index = VaultIndex::open(&paths).expect("opens");

        let error = index.root().expect_err("no vault");
        assert_eq!(error.kind(), "validation");
        assert!(error.to_string().contains("choose one"));
    }

    #[test]
    fn attaching_a_vault_makes_it_configured() {
        let (_directory, paths) = paths();
        let index = VaultIndex::open(&paths).expect("opens");

        let vault = tempfile::tempdir().expect("vault dir");
        let config = VaultConfig {
            path: Some(vault.path().to_path_buf()),
            ..VaultConfig::default()
        };

        index.configure(&config).expect("configured");

        assert!(index.is_configured());
        assert!(index.root().is_ok());
        assert!(index.status().path.is_some());
    }

    #[test]
    fn clearing_the_vault_path_detaches_it() {
        let (_directory, paths) = paths();
        let index = VaultIndex::open(&paths).expect("opens");
        let vault = tempfile::tempdir().expect("vault dir");

        index
            .configure(&VaultConfig {
                path: Some(vault.path().to_path_buf()),
                ..VaultConfig::default()
            })
            .expect("configured");
        index.configure(&VaultConfig::default()).expect("detached");

        assert!(!index.is_configured());
    }

    #[test]
    fn a_missing_vault_directory_is_rejected_with_a_clear_message() {
        let (_directory, paths) = paths();
        let index = VaultIndex::open(&paths).expect("opens");

        let error = index
            .configure(&VaultConfig {
                path: Some(std::path::PathBuf::from("Z:/no/such/vault")),
                ..VaultConfig::default()
            })
            .expect_err("rejected");

        assert_eq!(error.kind(), "validation");
        assert!(!index.is_configured(), "a bad path leaves nothing attached");
    }

    #[tokio::test]
    async fn switching_vaults_clears_the_previous_index() {
        // Chunks from an old vault would still be retrievable but no longer
        // resolvable, which would let a stale note ground an answer.
        let (_directory, paths) = paths();
        let index = VaultIndex::open(&paths).expect("opens");

        let first = tempfile::tempdir().expect("vault");
        std::fs::write(
            first.path().join("Note.md"),
            "# Note\n\nContent from the first vault mentioning marmalade.\n",
        )
        .expect("write");

        let config = VaultConfig {
            path: Some(first.path().to_path_buf()),
            ..VaultConfig::default()
        };
        index.configure(&config).expect("configured");
        index.rescan(&config).await.expect("scanned");
        assert!(!index
            .search_text("marmalade", 5)
            .expect("searched")
            .is_empty());

        let second = tempfile::tempdir().expect("vault");
        index
            .configure(&VaultConfig {
                path: Some(second.path().to_path_buf()),
                ..VaultConfig::default()
            })
            .expect("configured");

        assert!(
            index
                .search_text("marmalade", 5)
                .expect("searched")
                .is_empty(),
            "the previous vault's chunks are gone"
        );
    }

    #[tokio::test]
    async fn detaching_a_vault_clears_the_index_and_disables_search() {
        let (_directory, paths) = paths();
        let index = VaultIndex::open(&paths).expect("opens");

        let vault = tempfile::tempdir().expect("vault");
        std::fs::write(
            vault.path().join("Note.md"),
            "# Note\n\nDetached content mentioning kumquat.\n",
        )
        .expect("write");

        let config = VaultConfig {
            path: Some(vault.path().to_path_buf()),
            ..VaultConfig::default()
        };
        index.configure(&config).expect("configured");
        index.rescan(&config).await.expect("scanned");
        assert!(!index
            .search_text("kumquat", 5)
            .expect("searched")
            .is_empty());

        index.configure(&VaultConfig::default()).expect("detached");

        assert!(index.search_text("kumquat", 5).is_err());
        assert!(index
            .store()
            .search_text("kumquat", 5)
            .expect("searched")
            .is_empty());
    }

    #[tokio::test]
    async fn rescanning_an_empty_vault_succeeds_and_reports_nothing() {
        let (_directory, paths) = paths();
        let index = VaultIndex::open(&paths).expect("opens");
        let vault = tempfile::tempdir().expect("vault");

        let config = VaultConfig {
            path: Some(vault.path().to_path_buf()),
            ..VaultConfig::default()
        };
        index.configure(&config).expect("configured");

        let report = index.rescan(&config).await.expect("scanned");
        assert_eq!(report, ScanReport::default());
        assert!(index.status().last_scan.is_some());
    }

    #[tokio::test]
    async fn scanning_without_a_vault_is_an_error_not_a_panic() {
        let (_directory, paths) = paths();
        let index = VaultIndex::open(&paths).expect("opens");

        assert!(index.rescan(&VaultConfig::default()).await.is_err());
    }
    #[tokio::test]
    async fn restart_reuses_vectors_and_edit_move_delete_are_incremental() {
        let (_directory, paths) = paths();
        let vault = tempfile::tempdir().unwrap();
        let note = vault.path().join("Source.md");
        std::fs::write(
            &note,
            "# Alpha\n\nFirst section original words.\n\n# Beta\n\nSecond section original words.",
        )
        .unwrap();
        let config = VaultConfig {
            path: Some(vault.path().into()),
            ..VaultConfig::default()
        };
        let index = VaultIndex::open(&paths).unwrap();
        index.configure(&config).unwrap();
        index.rescan(&config).await.unwrap();
        let counter = Arc::new(Counter(std::sync::atomic::AtomicUsize::new(0)));
        let embedder: Arc<dyn crate::vault::embed::Embedder> = counter.clone();
        assert_eq!(
            indexer::embed_pending(&index.store(), &embedder, 100)
                .await
                .unwrap(),
            2
        );
        let embedded = index.status().stats.embedded_chunks;
        assert_eq!(embedded, 2);
        drop(index);
        let index = VaultIndex::open(&paths).unwrap();
        index.configure(&config).unwrap();
        assert_eq!(index.rescan(&config).await.unwrap().unchanged, 1);
        assert!(index
            .store()
            .chunks_missing_embeddings(&config.embedding_model, 100)
            .unwrap()
            .is_empty());
        assert_eq!(
            indexer::embed_pending(&index.store(), &embedder, 100)
                .await
                .unwrap(),
            0
        );
        assert_eq!(counter.0.load(Ordering::SeqCst), 2);
        std::fs::write(
            &note,
            "# Alpha\n\nFirst section revised words.\n\n# Beta\n\nSecond section original words.",
        )
        .unwrap();
        index.rescan(&config).await.unwrap();
        assert_eq!(
            index
                .store()
                .chunks_missing_embeddings(&config.embedding_model, 100)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(index.status().stats.embedded_chunks, 1);
        assert_eq!(
            indexer::embed_pending(&index.store(), &embedder, 100)
                .await
                .unwrap(),
            1
        );
        assert_eq!(counter.0.load(Ordering::SeqCst), 3);
        std::fs::rename(&note, vault.path().join("Moved.md")).unwrap();
        index.rescan(&config).await.unwrap();
        assert_eq!(index.status().stats.embedded_chunks, 2);
        assert_eq!(
            indexer::embed_pending(&index.store(), &embedder, 100)
                .await
                .unwrap(),
            0
        );
        assert!(index
            .store()
            .chunks_for_path("Source.md")
            .unwrap()
            .is_empty());
        std::fs::remove_file(vault.path().join("Moved.md")).unwrap();
        assert_eq!(index.rescan(&config).await.unwrap().removed, 1);
        assert_eq!(index.status().stats.embedded_chunks, 0);
        assert_eq!(index.status().stats.chunks, 0);
    }

    #[tokio::test]
    async fn test_and_production_indexes_survive_switching_without_mixing() {
        let (_directory, paths) = paths();
        let test = tempfile::tempdir().unwrap();
        let production = tempfile::tempdir().unwrap();
        std::fs::write(test.path().join("Note.md"), "# Private\n\nTest marmalade.").unwrap();
        std::fs::write(
            production.path().join("Note.md"),
            "# Official\n\nProduction kumquat.",
        )
        .unwrap();
        let test_config = VaultConfig {
            path: Some(test.path().into()),
            ..VaultConfig::default()
        };
        let production_config = VaultConfig {
            path: Some(production.path().into()),
            environment: "production".into(),
            ..VaultConfig::default()
        };
        let index = VaultIndex::open(&paths).unwrap();
        index.configure(&test_config).unwrap();
        index.rescan(&test_config).await.unwrap();
        let test_identity = index.identity().unwrap();
        let test_conversation = index.conversation_path().unwrap();
        let test_chunks = index.store().chunks_for_path("Note.md").unwrap();
        index.configure(&production_config).unwrap();
        index.rescan(&production_config).await.unwrap();
        assert_ne!(index.identity().unwrap(), test_identity);
        assert_ne!(index.conversation_path().unwrap(), test_conversation);
        assert!(index.search_text("marmalade", 5).unwrap().is_empty());
        assert_ne!(
            index.store().chunks_for_path("Note.md").unwrap()[0].id,
            test_chunks[0].id
        );
        index.configure(&test_config).unwrap();
        assert_eq!(index.rescan(&test_config).await.unwrap().unchanged, 1);
        assert!(!index.search_text("marmalade", 5).unwrap().is_empty());
        assert!(index.search_text("kumquat", 5).unwrap().is_empty());
    }

    #[test]
    fn incompatible_model_and_shared_database_are_rejected_without_clearing() {
        let (_directory, paths) = paths();
        let vault = tempfile::tempdir().unwrap();
        let config = VaultConfig {
            path: Some(vault.path().into()),
            ..VaultConfig::default()
        };
        let index = VaultIndex::open(&paths).unwrap();
        index.configure(&config).unwrap();
        let mut changed = config.clone();
        changed.embedding_model_version = "v2".into();
        assert!(index
            .configure(&changed)
            .unwrap_err()
            .to_string()
            .contains("mismatch"));
        index.configure(&config).unwrap();
        let mut production = config.clone();
        production.environment = "production".into();
        assert!(index.configure(&production).is_err());
    }

    #[tokio::test]
    async fn verified_legacy_index_preserves_embeddings_on_upgrade() {
        let (_directory, paths) = paths();
        let vault = tempfile::tempdir().unwrap();
        std::fs::write(
            vault.path().join("Legacy.md"),
            "# Legacy\n\nPersistent source evidence.",
        )
        .unwrap();
        let config = VaultConfig {
            path: Some(vault.path().into()),
            ..VaultConfig::default()
        };
        let legacy = VaultStore::open(&paths.index_dir.join("vault.sqlite")).unwrap();
        indexer::scan(&VaultRoot::new(vault.path()).unwrap(), &config, &legacy).unwrap();
        for chunk in legacy.chunks_for_path("Legacy.md").unwrap() {
            legacy
                .store_embedding(&chunk.id, &config.embedding_model, &[0.1])
                .unwrap();
        }
        drop(legacy);
        let legacy_db = rusqlite::Connection::open(paths.index_dir.join("vault.sqlite")).unwrap();
        legacy_db
            .execute_batch(
                "DROP TABLE index_metadata; DROP TABLE document_state; PRAGMA user_version=2;",
            )
            .unwrap();
        drop(legacy_db);
        let index = VaultIndex::open(&paths).unwrap();
        index.configure(&config).unwrap();
        assert_eq!(index.rescan(&config).await.unwrap().unchanged, 1);
        assert_eq!(index.status().stats.embedded_chunks, 1);
        assert!(paths.index_dir.join("vault.sqlite").exists());
    }

    #[tokio::test]
    async fn skipped_document_has_visible_scan_status() {
        let (_directory, paths) = paths();
        let vault = tempfile::tempdir().unwrap();
        std::fs::write(
            vault.path().join("Large.md"),
            "# Large\n\nToo large for deliberately tiny test limit",
        )
        .unwrap();
        let config = VaultConfig {
            path: Some(vault.path().into()),
            max_file_bytes: 4,
            ..VaultConfig::default()
        };
        let index = VaultIndex::open(&paths).unwrap();
        index.configure(&config).unwrap();
        assert_eq!(index.rescan(&config).await.unwrap().skipped, 1);
        assert!(index
            .status()
            .last_error
            .unwrap()
            .contains("Scan incomplete"));
    }

    #[test]
    fn old_store_errors_do_not_leak_to_new_vault() {
        let (_directory, paths) = paths();
        let one = tempfile::tempdir().unwrap();
        let two = tempfile::tempdir().unwrap();
        let index = VaultIndex::open(&paths).unwrap();
        index
            .configure(&VaultConfig {
                path: Some(one.path().into()),
                ..VaultConfig::default()
            })
            .unwrap();
        let old = index.store();
        index
            .configure(&VaultConfig {
                path: Some(two.path().into()),
                ..VaultConfig::default()
            })
            .unwrap();
        index.record_store_error(&old, "old provider failed");
        assert!(index.status().last_error.is_none());
    }
}
