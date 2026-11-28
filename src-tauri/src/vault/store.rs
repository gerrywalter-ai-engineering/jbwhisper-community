//! The local index.
//!
//! SQLite holds three things: what each file looked like when it was last
//! indexed, the chunks it produced, and an FTS5 mirror of those chunks for
//! keyword search. Vectors live alongside in a fourth table.
//!
//! The file table is what makes indexing incremental. A note whose size,
//! modification time and content hash are unchanged is skipped without being
//! read; a note that changed replaces only its own chunks. Editing one note in
//! a large vault costs one file's work.

use std::path::Path;
use std::sync::Mutex;

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::error::{AppError, Result};
use crate::vault::markdown::VaultChunk;

/// Bumped whenever the schema changes; `migrate` brings a database forward.
const SCHEMA_VERSION: i32 = 3;

/// Where a note with no folder is filed in the browser.
///
/// A note in the vault root has no category, and an empty heading in a grouped
/// list reads as a bug. Naming the absence is honest and sorts predictably.
const UNFILED: &str = "Unfiled";

/// How many note paths go into one `IN (...)` clause.
///
/// SQLite binds a bounded number of parameters per statement and a selection is
/// user-sized, so a tick-all on a large vault is split rather than refused.
const PATHS_PER_QUERY: usize = 400;

/// How much of a chunk the pending dialog shows.
const SAMPLE_CHARS: usize = 240;

/// What a file looked like when it was last indexed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRecord {
    pub path: String,
    pub modified_at: String,
    pub size: u64,
    pub content_hash: String,
}

/// A chunk with the score that retrieved it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScoredChunk {
    pub id: String,
    pub path: String,
    pub heading_path: Vec<String>,
    pub text: String,
    pub modified_at: String,
    pub score: f64,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexStats {
    pub files: u64,
    pub chunks: u64,
    pub embedded_chunks: u64,
}

/// One indexed note, rolled up from the chunks it produced.
///
/// The index thinks in chunks; a person thinks in files, and cannot act on a
/// list of chunk ids. `category` is the note's top folder because that is where
/// the ingest side files things (see [`crate::ingest::categorise`]), so
/// filtering by it filters by subject without a second store to keep in step.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteRecord {
    pub path: String,
    pub category: String,
    pub title: String,
    pub modified_at: String,
    pub size: u64,
    pub chunks: u64,
    pub embedded_chunks: u64,
}

/// A note holding chunks the embedding model has not seen.
///
/// These are the notes keyword search can find and semantic search cannot. The
/// sample is here so the dialog can show what is about to be sent to the
/// provider rather than only a filename — this is the one place vault content
/// leaves the machine, and consenting to it needs something to look at.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingNote {
    pub path: String,
    pub category: String,
    pub title: String,
    pub modified_at: String,
    pub chunks: u64,
    pub pending_chunks: u64,
    pub sample: String,
}

pub struct VaultStore {
    pub embedding_lease: tokio::sync::Mutex<()>,
    connection: Mutex<Connection>,
}

impl std::fmt::Debug for VaultStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultStore").finish_non_exhaustive()
    }
}

impl VaultStore {
    pub fn open(path: &Path) -> Result<Self> {
        let connection = Connection::open(path).map_err(|error| {
            AppError::internal(format!("could not open {}: {error}", path.display()))
        })?;
        Self::from_connection(connection)
    }

    pub fn in_memory() -> Result<Self> {
        let connection = Connection::open_in_memory().map_err(|error| {
            AppError::internal(format!("could not open memory database: {error}"))
        })?;
        Self::from_connection(connection)
    }

    fn from_connection(connection: Connection) -> Result<Self> {
        // WAL keeps the watcher's writes from blocking a search mid-interview.
        connection
            .pragma_update(None, "journal_mode", "WAL")
            .map_err(sqlite_error)?;
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(sqlite_error)?;

        let store = Self {
            embedding_lease: tokio::sync::Mutex::new(()),
            connection: Mutex::new(connection),
        };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> Result<()> {
        let connection = self.lock();

        let version: i32 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(sqlite_error)?;

        if version > SCHEMA_VERSION {
            return Err(AppError::validation("index schema is newer than this application; upgrade the application, do not rebuild"));
        }
        if version == SCHEMA_VERSION {
            return Ok(());
        }

        connection
            .execute_batch(
                r"
                CREATE TABLE IF NOT EXISTS index_metadata (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                CREATE TABLE IF NOT EXISTS document_state (path TEXT PRIMARY KEY, document_id TEXT NOT NULL, status TEXT NOT NULL);
                CREATE TABLE IF NOT EXISTS files (
                    path          TEXT PRIMARY KEY,
                    modified_at   TEXT NOT NULL,
                    size          INTEGER NOT NULL,
                    content_hash  TEXT NOT NULL,
                    indexed_at    TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS chunks (
                    id            TEXT PRIMARY KEY,
                    path          TEXT NOT NULL REFERENCES files(path) ON DELETE CASCADE,
                    heading_path  TEXT NOT NULL,
                    text          TEXT NOT NULL,
                    hash          TEXT NOT NULL,
                    modified_at   TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS chunks_by_path ON chunks(path);
                CREATE INDEX IF NOT EXISTS chunks_by_hash ON chunks(hash);

                -- The heading trail is indexed too: a query naming a project
                -- should find that project's sections even when the body does
                -- not repeat the name.
                CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
                    chunk_id UNINDEXED,
                    heading,
                    text,
                    tokenize = 'porter unicode61'
                );

                CREATE TABLE IF NOT EXISTS embeddings (
                    chunk_id    TEXT PRIMARY KEY REFERENCES chunks(id) ON DELETE CASCADE,
                    model       TEXT NOT NULL,
                    dimensions  INTEGER NOT NULL,
                    vector      BLOB NOT NULL
                );
                CREATE INDEX IF NOT EXISTS embeddings_by_model ON embeddings(model);
                ",
            )
            .map_err(sqlite_error)?;

        connection
            .pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(sqlite_error)?;

        Ok(())
    }

    /// Adopt the old single-vault database only when every source proves ownership.
    pub fn migrate_legacy(&self, root: &Path, destination: &Path) -> Result<bool> {
        let paths = self.indexed_paths()?;
        if paths.is_empty() {
            return Ok(false);
        }
        for relative in paths {
            let absolute = root.join(&relative);
            let content = std::fs::read_to_string(&absolute).map_err(|_| AppError::validation("legacy index ownership cannot be verified; preserve index/vault.sqlite and explicitly configure a new index_path"))?;
            let record = self
                .file_record(&relative)?
                .ok_or_else(|| AppError::internal("legacy file disappeared"))?;
            if crate::vault::markdown::hash_text(&content) != record.content_hash {
                return Err(AppError::validation("legacy index has changed or foreign sources; explicit index_path required; existing embeddings preserved"));
            }
        }
        self.lock()
            .execute("VACUUM INTO ?1", [destination.to_string_lossy().as_ref()])
            .map_err(sqlite_error)?;
        tracing::info!(target: "vault", path = %destination.display(), "migrated verified legacy index without regenerating embeddings");
        Ok(true)
    }

    pub fn validate_identity(
        &self,
        id: &str,
        root: &str,
        environment: &str,
        model: &str,
    ) -> Result<()> {
        let mut connection = self.lock();
        let transaction = connection.transaction().map_err(sqlite_error)?;
        let configured_model = model.split(':').nth(1).unwrap_or(model);
        let foreign_models: i64 = transaction
            .query_row(
                "SELECT count(*) FROM embeddings WHERE model != ?1",
                [configured_model],
                |r| r.get(0),
            )
            .map_err(sqlite_error)?;
        if foreign_models > 0 {
            return Err(AppError::validation("existing embedding model mismatch; select an explicit new index_path; vectors preserved"));
        }
        for (key, value) in [
            ("vault_id", id),
            ("vault_root", root),
            ("environment", environment),
            ("embedding_model_version", model),
            ("chunking_strategy", "semantic-headings-v1"),
        ] {
            let previous: Option<String> = transaction
                .query_row(
                    "SELECT value FROM index_metadata WHERE key=?1",
                    [key],
                    |r| r.get(0),
                )
                .optional()
                .map_err(sqlite_error)?;
            if previous
                .as_deref()
                .is_some_and(|existing| existing != value)
            {
                tracing::error!(target: "vault", key, previous = ?previous, requested = value, "index incompatible; explicit new index location required, no automatic rebuild");
                return Err(AppError::validation(format!("persistent index {key} mismatch; select a separate index_path or restore its original configuration; existing index preserved")));
            }
            transaction
                .execute(
                    "INSERT OR IGNORE INTO index_metadata(key,value) VALUES (?1,?2)",
                    params![key, value],
                )
                .map_err(sqlite_error)?;
        }
        transaction.commit().map_err(sqlite_error)
    }

    pub fn identity(&self) -> Result<String> {
        Ok(self
            .lock()
            .query_row(
                "SELECT value FROM index_metadata WHERE key='vault_id'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(sqlite_error)?
            .unwrap_or_else(|| "unconfigured".into()))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What we recorded for a file last time, if anything.
    pub fn file_record(&self, path: &str) -> Result<Option<FileRecord>> {
        let connection = self.lock();
        let mut statement = connection
            .prepare("SELECT path, modified_at, size, content_hash FROM files WHERE path = ?1")
            .map_err(sqlite_error)?;

        statement
            .query_row(params![path], |row| {
                Ok(FileRecord {
                    path: row.get(0)?,
                    modified_at: row.get(1)?,
                    size: row.get::<_, i64>(2)? as u64,
                    content_hash: row.get(3)?,
                })
            })
            .optional()
            .map_err(sqlite_error)
    }

    pub fn refresh_file_metadata(&self, path: &str, modified_at: &str, size: u64) -> Result<()> {
        let mut connection = self.lock();
        let transaction = connection.transaction().map_err(sqlite_error)?;
        transaction
            .execute(
                "UPDATE files SET modified_at=?2,size=?3 WHERE path=?1",
                params![path, modified_at, size as i64],
            )
            .map_err(sqlite_error)?;
        transaction
            .execute(
                "UPDATE chunks SET modified_at=?2 WHERE path=?1",
                params![path, modified_at],
            )
            .map_err(sqlite_error)?;
        transaction.commit().map_err(sqlite_error)
    }

    /// Replace everything indexed for one file.
    ///
    /// A single transaction: a crash part-way leaves the previous index intact
    /// rather than a note half-replaced.
    pub fn replace_file(&self, record: &FileRecord, chunks: &[VaultChunk]) -> Result<()> {
        let mut connection = self.lock();
        let transaction = connection.transaction().map_err(sqlite_error)?;

        // Capture vectors before deleting stale chunks. Matching the cryptographic
        // hash lets unchanged sections (including moved files) reuse existing vectors.
        let reusable: Vec<(String, String, i64, Vec<u8>)> = {
            let mut statement = transaction.prepare("SELECT DISTINCT c.hash, e.model, e.dimensions, e.vector FROM embeddings e JOIN chunks c ON c.id=e.chunk_id WHERE c.hash IN (SELECT value FROM json_each(?1))").map_err(sqlite_error)?;
            let rows = statement
                .query_map(
                    [
                        serde_json::to_string(&chunks.iter().map(|c| &c.hash).collect::<Vec<_>>())
                            .map_err(|e| AppError::internal(e.to_string()))?,
                    ],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .map_err(sqlite_error)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
                .map_err(sqlite_error)?
        };
        let vault_id: String = transaction
            .query_row(
                "SELECT value FROM index_metadata WHERE key='vault_id'",
                [],
                |r| r.get(0),
            )
            .optional()
            .map_err(sqlite_error)?
            .unwrap_or_else(|| "legacy".into());
        let document_id = crate::vault::markdown::hash_text(&format!("{vault_id}:{}", record.path));
        transaction.execute("INSERT INTO document_state(path,document_id,status) VALUES (?1,?2,'indexed') ON CONFLICT(path) DO UPDATE SET status='indexed'", params![record.path, document_id]).map_err(sqlite_error)?;
        transaction
            .execute(
                "DELETE FROM chunks_fts WHERE chunk_id IN (SELECT id FROM chunks WHERE path = ?1)",
                params![record.path],
            )
            .map_err(sqlite_error)?;
        transaction
            .execute("DELETE FROM chunks WHERE path = ?1", params![record.path])
            .map_err(sqlite_error)?;

        transaction
            .execute(
                "INSERT INTO files (path, modified_at, size, content_hash, indexed_at)
                 VALUES (?1, ?2, ?3, ?4, datetime('now'))
                 ON CONFLICT(path) DO UPDATE SET
                     modified_at = excluded.modified_at,
                     size = excluded.size,
                     content_hash = excluded.content_hash,
                     indexed_at = excluded.indexed_at",
                params![
                    record.path,
                    record.modified_at,
                    record.size as i64,
                    record.content_hash
                ],
            )
            .map_err(sqlite_error)?;

        for chunk in chunks {
            let heading = chunk.heading_path.join(" > ");
            transaction
                .execute(
                    "INSERT INTO chunks (id, path, heading_path, text, hash, modified_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        chunk.id,
                        chunk.path,
                        serde_json::to_string(&chunk.heading_path).unwrap_or_default(),
                        chunk.text,
                        chunk.hash,
                        chunk.modified_at
                    ],
                )
                .map_err(sqlite_error)?;

            transaction
                .execute(
                    "INSERT INTO chunks_fts (chunk_id, heading, text) VALUES (?1, ?2, ?3)",
                    params![chunk.id, heading, chunk.text],
                )
                .map_err(sqlite_error)?;
        }

        let mut reused = 0;
        for chunk in chunks {
            if let Some((_, model, dimensions, vector)) =
                reusable.iter().find(|(hash, _, _, _)| hash == &chunk.hash)
            {
                transaction.execute("INSERT INTO embeddings(chunk_id,model,dimensions,vector) VALUES (?1,?2,?3,?4)", params![chunk.id,model,dimensions,vector]).map_err(sqlite_error)?;
                reused += 1;
            }
        }
        tracing::info!(target: "vault", path = %record.path, reused_embeddings = reused, pending_chunks = chunks.len() - reused, "document index updated");
        transaction.commit().map_err(sqlite_error)
    }

    /// Forget a file that is no longer in the vault.
    pub fn remove_file(&self, path: &str) -> Result<()> {
        let mut connection = self.lock();
        let transaction = connection.transaction().map_err(sqlite_error)?;

        transaction
            .execute(
                "DELETE FROM chunks_fts WHERE chunk_id IN (SELECT id FROM chunks WHERE path = ?1)",
                params![path],
            )
            .map_err(sqlite_error)?;
        transaction
            .execute("DELETE FROM document_state WHERE path = ?1", params![path])
            .map_err(sqlite_error)?;
        transaction
            .execute("DELETE FROM files WHERE path = ?1", params![path])
            .map_err(sqlite_error)?;

        transaction.commit().map_err(sqlite_error)
    }

    /// Every path currently indexed, so the scanner can spot deletions.
    pub fn indexed_paths(&self) -> Result<Vec<String>> {
        let connection = self.lock();
        let mut statement = connection
            .prepare("SELECT path FROM files")
            .map_err(sqlite_error)?;
        let paths = statement
            .query_map([], |row| row.get(0))
            .map_err(sqlite_error)?
            .collect::<rusqlite::Result<Vec<String>>>()
            .map_err(sqlite_error)?;
        Ok(paths)
    }

    pub fn chunk_by_id(&self, id: &str) -> Result<Option<ScoredChunk>> {
        Ok(self
            .evidence_chunks("WHERE id = ?1", id)?
            .into_iter()
            .next())
    }

    pub fn chunks_for_path(&self, path: &str) -> Result<Vec<ScoredChunk>> {
        self.evidence_chunks("WHERE path = ?1 ORDER BY rowid", path)
    }

    fn evidence_chunks(&self, predicate: &str, value: &str) -> Result<Vec<ScoredChunk>> {
        let connection = self.lock();
        let mut statement = connection
            .prepare(&format!(
                "SELECT id,path,heading_path,text,modified_at FROM chunks {predicate}"
            ))
            .map_err(sqlite_error)?;
        let rows = statement
            .query_map([value], |r| {
                let headings: String = r.get(2)?;
                Ok(ScoredChunk {
                    id: r.get(0)?,
                    path: r.get(1)?,
                    heading_path: serde_json::from_str(&headings).unwrap_or_default(),
                    text: r.get(3)?,
                    modified_at: r.get(4)?,
                    score: 1.0,
                })
            })
            .map_err(sqlite_error)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(sqlite_error)
    }

    /// Keyword search, ranked by BM25.
    pub fn search_text(&self, query: &str, limit: usize) -> Result<Vec<ScoredChunk>> {
        let Some(expression) = fts_query(query) else {
            return Ok(Vec::new());
        };

        let connection = self.lock();
        let mut statement = connection
            .prepare(
                "SELECT c.id, c.path, c.heading_path, c.text, c.modified_at, bm25(chunks_fts)
                 FROM chunks_fts
                 JOIN chunks c ON c.id = chunks_fts.chunk_id
                 WHERE chunks_fts MATCH ?1
                 ORDER BY bm25(chunks_fts)
                 LIMIT ?2",
            )
            .map_err(sqlite_error)?;

        let rows = statement
            .query_map(params![expression, limit as i64], |row| {
                let heading_path: String = row.get(2)?;
                // BM25 is negative-is-better in SQLite; flip it so every score
                // in this codebase means "higher is better".
                let raw: f64 = row.get(5)?;
                Ok(ScoredChunk {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    heading_path: serde_json::from_str(&heading_path).unwrap_or_default(),
                    text: row.get(3)?,
                    modified_at: row.get(4)?,
                    score: -raw,
                })
            })
            .map_err(sqlite_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(sqlite_error)?;

        Ok(rows)
    }

    /// Chunks that still need an embedding for this model.
    pub fn chunks_missing_embeddings(
        &self,
        model: &str,
        limit: usize,
    ) -> Result<Vec<(String, String)>> {
        let connection = self.lock();
        let mut statement = connection
            .prepare(
                "SELECT c.id, c.text FROM chunks c
                 LEFT JOIN embeddings e ON e.chunk_id = c.id AND e.model = ?1
                 WHERE e.chunk_id IS NULL
                 LIMIT ?2",
            )
            .map_err(sqlite_error)?;

        let rows = statement
            .query_map(params![model, limit as i64], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .map_err(sqlite_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(sqlite_error)?;

        Ok(rows)
    }

    /// Chunks awaiting a vector, restricted to the notes given.
    ///
    /// The same question [`Self::chunks_missing_embeddings`] asks, narrowed to
    /// a chosen set: somebody who ticked four notes in the pending dialog
    /// expects those four embedded, not whichever four the index reached first.
    pub fn chunks_missing_embeddings_for(
        &self,
        model: &str,
        paths: &[String],
        limit: usize,
    ) -> Result<Vec<(String, String)>> {
        if paths.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }

        let connection = self.lock();
        let mut found: Vec<(String, String)> = Vec::new();

        // SQLite binds a bounded number of parameters per statement, and a
        // selection is user-sized. Splitting the paths keeps a large tick-all
        // from failing on the statement rather than on the work.
        for group in paths.chunks(PATHS_PER_QUERY) {
            if found.len() >= limit {
                break;
            }

            let placeholders = (0..group.len())
                .map(|offset| format!("?{}", offset + 2))
                .collect::<Vec<_>>()
                .join(",");
            let limit_index = group.len() + 2;
            let sql = format!(
                "SELECT c.id, c.text FROM chunks c
                 LEFT JOIN embeddings e ON e.chunk_id = c.id AND e.model = ?1
                 WHERE e.chunk_id IS NULL AND c.path IN ({placeholders})
                 LIMIT ?{limit_index}"
            );

            let remaining = (limit - found.len()) as i64;
            let mut bound: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(group.len() + 2);
            bound.push(&model);
            for path in group {
                bound.push(path);
            }
            bound.push(&remaining);

            let mut statement = connection.prepare(&sql).map_err(sqlite_error)?;
            let rows = statement
                .query_map(bound.as_slice(), |row| Ok((row.get(0)?, row.get(1)?)))
                .map_err(sqlite_error)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(sqlite_error)?;
            found.extend(rows);
        }

        Ok(found)
    }

    /// Every indexed note, newest first, with how much of it semantic search
    /// covers.
    ///
    /// Embeddings are counted for `model` alone. Vectors from another model are
    /// not comparable, so counting them would show a note as covered by a
    /// search that cannot find it — the one lie this list must not tell.
    pub fn notes(&self, model: &str) -> Result<Vec<NoteRecord>> {
        let connection = self.lock();
        let mut statement = connection
            .prepare(
                "SELECT f.path, f.modified_at, f.size,
                        (SELECT COUNT(*) FROM chunks c WHERE c.path = f.path),
                        (SELECT COUNT(*) FROM chunks c
                           JOIN embeddings e ON e.chunk_id = c.id AND e.model = ?1
                          WHERE c.path = f.path)
                 FROM files f
                 ORDER BY f.modified_at DESC",
            )
            .map_err(sqlite_error)?;

        let notes = statement
            .query_map(params![model], |row| {
                let path: String = row.get(0)?;
                Ok(NoteRecord {
                    category: category_of(&path),
                    title: title_of(&path),
                    modified_at: row.get(1)?,
                    size: row.get::<_, i64>(2)?.max(0) as u64,
                    chunks: row.get::<_, i64>(3)?.max(0) as u64,
                    embedded_chunks: row.get::<_, i64>(4)?.max(0) as u64,
                    path,
                })
            })
            .map_err(sqlite_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(sqlite_error)?;

        Ok(notes)
    }

    /// Notes with chunks `model` has not embedded, the most pending first.
    pub fn pending_notes(&self, model: &str) -> Result<Vec<PendingNote>> {
        let connection = self.lock();
        let mut statement = connection
            .prepare(
                "SELECT c.path,
                        f.modified_at,
                        COUNT(*),
                        (SELECT COUNT(*) FROM chunks total WHERE total.path = c.path),
                        (SELECT first.text FROM chunks first
                           LEFT JOIN embeddings seen
                             ON seen.chunk_id = first.id AND seen.model = ?1
                          WHERE first.path = c.path AND seen.chunk_id IS NULL
                          ORDER BY first.rowid
                          LIMIT 1)
                 FROM chunks c
                 JOIN files f ON f.path = c.path
                 LEFT JOIN embeddings e ON e.chunk_id = c.id AND e.model = ?1
                 WHERE e.chunk_id IS NULL
                 GROUP BY c.path
                 ORDER BY COUNT(*) DESC, c.path",
            )
            .map_err(sqlite_error)?;

        let notes = statement
            .query_map(params![model], |row| {
                let path: String = row.get(0)?;
                let sample: Option<String> = row.get(4)?;
                Ok(PendingNote {
                    category: category_of(&path),
                    title: title_of(&path),
                    modified_at: row.get(1)?,
                    pending_chunks: row.get::<_, i64>(2)?.max(0) as u64,
                    chunks: row.get::<_, i64>(3)?.max(0) as u64,
                    sample: sample.as_deref().map(opening).unwrap_or_default(),
                    path,
                })
            })
            .map_err(sqlite_error)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(sqlite_error)?;

        Ok(notes)
    }

    pub fn store_embedding_batch(
        &self,
        model: &str,
        batch: &[(String, String)],
        vectors: &[Vec<f32>],
    ) -> Result<u64> {
        if batch.len() != vectors.len() {
            return Err(AppError::validation("embedding batch count mismatch"));
        }
        let mut connection = self.lock();
        let transaction = connection.transaction().map_err(sqlite_error)?;
        let previous_dimensions: Option<i64> = transaction
            .query_row(
                "SELECT dimensions FROM embeddings WHERE model=?1 LIMIT 1",
                [model],
                |r| r.get(0),
            )
            .optional()
            .map_err(sqlite_error)?;
        let dimensions = previous_dimensions
            .map(|d| d as usize)
            .or_else(|| vectors.first().map(Vec::len));
        if vectors.iter().any(|v| Some(v.len()) != dimensions) {
            return Err(AppError::validation(
                "embedding model dimensions changed; explicit compatible index required",
            ));
        }
        let mut stored = 0;
        for ((id, text), vector) in batch.iter().zip(vectors) {
            if vector.is_empty() || vector.iter().any(|value| !value.is_finite()) {
                return Err(AppError::validation(
                    "embedding provider returned invalid vector",
                ));
            }
            stored += transaction.execute("INSERT INTO embeddings(chunk_id,model,dimensions,vector) SELECT id,?2,?3,?4 FROM chunks WHERE id=?1 AND text=?5 ON CONFLICT(chunk_id) DO UPDATE SET model=excluded.model, dimensions=excluded.dimensions, vector=excluded.vector", params![id, model, vector.len() as i64, encode_vector(vector), text]).map_err(sqlite_error)? as u64;
        }
        transaction.commit().map_err(sqlite_error)?;
        Ok(stored)
    }

    pub fn store_embedding(&self, chunk_id: &str, model: &str, vector: &[f32]) -> Result<()> {
        let connection = self.lock();
        connection
            .execute(
                "INSERT INTO embeddings (chunk_id, model, dimensions, vector)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(chunk_id) DO UPDATE SET
                     model = excluded.model,
                     dimensions = excluded.dimensions,
                     vector = excluded.vector",
                params![chunk_id, model, vector.len() as i64, encode_vector(vector)],
            )
            .map_err(sqlite_error)?;
        Ok(())
    }

    /// Nearest chunks by cosine similarity.
    ///
    /// Brute force over every stored vector. A personal vault is thousands of
    /// chunks, not millions, and at that size a linear scan of packed floats is
    /// faster than maintaining an approximate index — and it never returns the
    /// wrong neighbour.
    pub fn search_vectors(
        &self,
        model: &str,
        query: &[f32],
        limit: usize,
    ) -> Result<Vec<ScoredChunk>> {
        let query_norm = norm(query);
        if query_norm == 0.0 {
            return Ok(Vec::new());
        }

        let connection = self.lock();
        let dimensions: Option<i64> = connection
            .query_row(
                "SELECT dimensions FROM embeddings WHERE model=?1 LIMIT 1",
                [model],
                |r| r.get(0),
            )
            .optional()
            .map_err(sqlite_error)?;
        if query.iter().any(|v| !v.is_finite())
            || dimensions.is_some_and(|d| d as usize != query.len())
        {
            return Err(AppError::validation(
                "query embedding dimensions or values incompatible with stored model",
            ));
        }
        let mut statement = connection
            .prepare(
                "SELECT c.id, c.path, c.heading_path, c.text, c.modified_at, e.vector
                 FROM embeddings e
                 JOIN chunks c ON c.id = e.chunk_id
                 WHERE e.model = ?1",
            )
            .map_err(sqlite_error)?;

        let mut scored: Vec<ScoredChunk> = Vec::with_capacity(limit);
        let rows = statement
            .query_map(params![model], |row| {
                let heading_path: String = row.get(2)?;
                let blob: Vec<u8> = row.get(5)?;
                let vector = decode_vector(&blob);
                let score = cosine(query, &vector, query_norm);
                Ok(ScoredChunk {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    heading_path: serde_json::from_str(&heading_path).unwrap_or_default(),
                    text: row.get(3)?,
                    modified_at: row.get(4)?,
                    score,
                })
            })
            .map_err(sqlite_error)?;

        for hit in rows {
            let hit = hit.map_err(sqlite_error)?;
            if scored.len() < limit {
                scored.push(hit);
                continue;
            }
            if let Some((weakest, _)) = scored
                .iter()
                .enumerate()
                .min_by(|(_, left), (_, right)| left.score.total_cmp(&right.score))
            {
                if hit.score > scored[weakest].score {
                    scored[weakest] = hit;
                }
            }
        }

        scored.sort_by(|a, b| b.score.total_cmp(&a.score));
        Ok(scored)
    }

    pub fn stats(&self) -> Result<IndexStats> {
        let connection = self.lock();
        let count = |sql: &str| -> Result<u64> {
            connection
                .query_row(sql, [], |row| row.get::<_, i64>(0))
                .map(|value| value as u64)
                .map_err(sqlite_error)
        };

        Ok(IndexStats {
            files: count("SELECT COUNT(*) FROM files")?,
            chunks: count("SELECT COUNT(*) FROM chunks")?,
            embedded_chunks: count("SELECT COUNT(*) FROM embeddings")?,
        })
    }

    /// Drop everything, for a vault path change or a forced rebuild.
    pub fn clear(&self) -> Result<()> {
        let connection = self.lock();
        connection
            .execute_batch(
                "DELETE FROM chunks_fts; DELETE FROM embeddings; DELETE FROM chunks; DELETE FROM files;",
            )
            .map_err(sqlite_error)
    }
}

/// The folder a note sits in, which is the subject the ingest side filed it
/// under.
///
/// Only the top folder: `Reference/GenAI/Guardrails.md` is `Reference`, because
/// a filter with one entry per leaf folder filters nothing.
fn category_of(path: &str) -> String {
    match path.split_once('/') {
        Some((folder, _)) if !folder.trim().is_empty() => folder.to_owned(),
        _ => UNFILED.to_owned(),
    }
}

/// A note's name, as a person would say it.
fn title_of(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".md")
        .or_else(|| name.strip_suffix(".markdown"))
        .unwrap_or(name)
        .trim()
        .to_owned()
}

/// The opening of a chunk, cut on a character boundary.
///
/// Cutting by bytes would panic on the first note containing an em dash, which
/// is most of them.
fn opening(text: &str) -> String {
    let trimmed = text.trim();
    let mut out: String = trimmed.chars().take(SAMPLE_CHARS).collect();
    if trimmed.chars().count() > SAMPLE_CHARS {
        out.push('…');
    }
    out
}

/// Turn free text into an FTS5 expression.
///
/// Model-written queries contain quotes, hyphens and the words `AND`, `OR` and
/// `NEAR`, all of which are FTS5 syntax. Quoting each term makes them literal,
/// so a query can never become a syntax error mid-interview.
fn fts_query(query: &str) -> Option<String> {
    let terms: Vec<String> = query
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .filter(|term| !term.is_empty())
        .map(|term| format!("\"{term}\""))
        .collect();

    if terms.is_empty() {
        return None;
    }
    // OR rather than AND: BM25 ranks the documents matching more terms higher
    // anyway, and requiring every term returns nothing far too often.
    Some(terms.join(" OR "))
}

fn encode_vector(vector: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(vector.len() * 4);
    for value in vector {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn decode_vector(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect()
}

fn norm(vector: &[f32]) -> f64 {
    vector
        .iter()
        .map(|value| f64::from(*value) * f64::from(*value))
        .sum::<f64>()
        .sqrt()
}

fn cosine(query: &[f32], candidate: &[f32], query_norm: f64) -> f64 {
    let candidate_norm = norm(candidate);
    if candidate_norm == 0.0 || query.len() != candidate.len() {
        return 0.0;
    }
    let dot: f64 = query
        .iter()
        .zip(candidate)
        .map(|(a, b)| f64::from(*a) * f64::from(*b))
        .sum();
    dot / (query_norm * candidate_norm)
}

fn sqlite_error(error: rusqlite::Error) -> AppError {
    AppError::internal(format!("index error: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::markdown::{chunk_markdown, ChunkLimits};

    fn store() -> VaultStore {
        VaultStore::in_memory().expect("opens")
    }

    fn record(path: &str) -> FileRecord {
        FileRecord {
            path: path.to_owned(),
            modified_at: "2026-01-01T00:00:00Z".to_owned(),
            size: 128,
            content_hash: "abc123".to_owned(),
        }
    }

    fn chunks_for(path: &str, content: &str) -> Vec<VaultChunk> {
        chunk_markdown(
            path,
            content,
            "2026-01-01T00:00:00Z",
            ChunkLimits::default(),
        )
    }

    #[test]
    fn a_file_and_its_chunks_survive_a_round_trip() {
        let store = store();
        let chunks = chunks_for(
            "Projects/Alpha.md",
            "# Alpha\n\nAn inference runtime written in Rust for low latency work.\n",
        );

        store
            .replace_file(&record("Projects/Alpha.md"), &chunks)
            .expect("stored");

        let stats = store.stats().expect("stats");
        assert_eq!(stats.files, 1);
        assert_eq!(stats.chunks, chunks.len() as u64);
        assert_eq!(
            store.file_record("Projects/Alpha.md").expect("read"),
            Some(record("Projects/Alpha.md"))
        );
    }

    #[test]
    fn an_unindexed_file_has_no_record() {
        assert!(store()
            .file_record("never/seen.md")
            .expect("read")
            .is_none());
    }

    #[test]
    fn keyword_search_finds_a_chunk_by_an_exact_term() {
        let store = store();
        store
            .replace_file(
                &record("Projects/Alpha.md"),
                &chunks_for(
                    "Projects/Alpha.md",
                    "# Alpha\n\nWe replaced the allocator to cut tail latency under load.\n",
                ),
            )
            .expect("stored");

        let hits = store.search_text("allocator", 10).expect("searched");
        assert_eq!(hits.len(), 1);
        assert!(hits[0].text.contains("allocator"));
        assert_eq!(hits[0].path, "Projects/Alpha.md");
    }

    #[test]
    fn the_heading_trail_is_searchable_even_when_the_body_omits_it() {
        // "Tell me about Beta" should find its sections even though the
        // prose inside them never repeats the project name.
        let store = store();
        store
            .replace_file(
                &record("Projects/Beta.md"),
                &chunks_for(
                    "Projects/Beta.md",
                    "# Beta\n\n## Rollout\n\nWe shipped it to ten percent of traffic first, then widened.\n",
                ),
            )
            .expect("stored");

        let hits = store.search_text("Beta", 10).expect("searched");
        assert!(!hits.is_empty(), "the heading should match");
    }

    #[test]
    fn search_scores_are_higher_is_better() {
        let store = store();
        store
            .replace_file(
                &record("a.md"),
                &chunks_for(
                    "a.md",
                    "# A\n\nlatency latency latency latency and more about latency here.\n",
                ),
            )
            .expect("stored");
        store
            .replace_file(
                &record("b.md"),
                &chunks_for(
                    "b.md",
                    "# B\n\nA passing mention of latency in one place only.\n",
                ),
            )
            .expect("stored");

        let hits = store.search_text("latency", 10).expect("searched");
        assert_eq!(hits.len(), 2);
        assert!(
            hits[0].score >= hits[1].score,
            "results must come back best first"
        );
    }

    #[test]
    fn a_query_full_of_operators_does_not_become_a_syntax_error() {
        // A model writing "AND OR NEAR" or a stray quote must not break search
        // in the middle of an interview.
        let store = store();
        store
            .replace_file(
                &record("a.md"),
                &chunks_for(
                    "a.md",
                    "# A\n\nSomething about retry semantics and backoff.\n",
                ),
            )
            .expect("stored");

        for query in [
            "retry AND backoff",
            "\"unbalanced quote",
            "NEAR(retry backoff)",
            "retry-semantics",
            "*",
            "()",
        ] {
            let result = store.search_text(query, 5);
            assert!(result.is_ok(), "query `{query}` should not error");
        }
    }

    #[test]
    fn an_empty_query_returns_nothing_rather_than_everything() {
        let store = store();
        store
            .replace_file(
                &record("a.md"),
                &chunks_for("a.md", "# A\n\nSome content.\n"),
            )
            .expect("stored");

        assert!(store.search_text("", 10).expect("searched").is_empty());
        assert!(store.search_text("   ", 10).expect("searched").is_empty());
    }

    #[test]
    fn reindexing_a_file_replaces_its_chunks_rather_than_duplicating_them() {
        let store = store();
        let path = "Projects/Alpha.md";

        store
            .replace_file(
                &record(path),
                &chunks_for(
                    path,
                    "# Alpha\n\nThe original description of this project.\n",
                ),
            )
            .expect("stored");
        store
            .replace_file(
                &record(path),
                &chunks_for(path, "# Alpha\n\nA completely rewritten description now.\n"),
            )
            .expect("stored");

        let stats = store.stats().expect("stats");
        assert_eq!(stats.files, 1);
        assert_eq!(stats.chunks, 1, "the old chunk is gone, not kept alongside");
        assert!(store
            .search_text("original", 10)
            .expect("searched")
            .is_empty());
        assert!(!store
            .search_text("rewritten", 10)
            .expect("searched")
            .is_empty());
    }

    #[test]
    fn removing_a_file_removes_it_from_search_too() {
        let store = store();
        store
            .replace_file(
                &record("gone.md"),
                &chunks_for(
                    "gone.md",
                    "# Gone\n\nContent that mentions parquet files.\n",
                ),
            )
            .expect("stored");

        store.remove_file("gone.md").expect("removed");

        assert!(store
            .search_text("parquet", 10)
            .expect("searched")
            .is_empty());
        assert_eq!(store.stats().expect("stats").files, 0);
        assert!(store.indexed_paths().expect("paths").is_empty());
    }

    #[test]
    fn indexed_paths_lets_the_scanner_notice_deletions() {
        let store = store();
        for path in ["one.md", "two.md"] {
            store
                .replace_file(&record(path), &chunks_for(path, "# T\n\nSome body text.\n"))
                .expect("stored");
        }

        let mut paths = store.indexed_paths().expect("paths");
        paths.sort();
        assert_eq!(paths, vec!["one.md", "two.md"]);
    }

    #[test]
    fn chunks_start_out_needing_embeddings_and_stop_once_they_have_one() {
        let store = store();
        let chunks = chunks_for(
            "a.md",
            "# A\n\nSome content long enough to be a chunk here.\n",
        );
        store
            .replace_file(&record("a.md"), &chunks)
            .expect("stored");

        let pending = store
            .chunks_missing_embeddings("text-embedding-3-small", 10)
            .expect("queried");
        assert_eq!(pending.len(), chunks.len());

        store
            .store_embedding(&chunks[0].id, "text-embedding-3-small", &[0.1, 0.2, 0.3])
            .expect("stored");

        let pending = store
            .chunks_missing_embeddings("text-embedding-3-small", 10)
            .expect("queried");
        assert!(pending.is_empty());
        assert_eq!(store.stats().expect("stats").embedded_chunks, 1);
    }

    #[test]
    fn changing_the_embedding_model_makes_every_chunk_pending_again() {
        // Vectors from different models are not comparable, so a model change
        // must not leave a mixed index behind.
        let store = store();
        let chunks = chunks_for(
            "a.md",
            "# A\n\nSome content long enough to be a chunk here.\n",
        );
        store
            .replace_file(&record("a.md"), &chunks)
            .expect("stored");
        store
            .store_embedding(&chunks[0].id, "old-model", &[0.1, 0.2])
            .expect("stored");

        let pending = store
            .chunks_missing_embeddings("new-model", 10)
            .expect("queried");
        assert_eq!(pending.len(), chunks.len());
    }

    #[test]
    fn vector_search_returns_the_nearest_neighbour_first() {
        let store = store();
        let chunks = chunks_for(
            "a.md",
            "# A\n\nThe first section talks at length about one subject.\n\n## B\n\nThe second section covers a different subject entirely.\n",
        );
        store
            .replace_file(&record("a.md"), &chunks)
            .expect("stored");
        assert!(chunks.len() >= 2, "the fixture needs two chunks");

        store
            .store_embedding(&chunks[0].id, "m", &[1.0, 0.0, 0.0])
            .expect("stored");
        store
            .store_embedding(&chunks[1].id, "m", &[0.0, 1.0, 0.0])
            .expect("stored");

        let hits = store
            .search_vectors("m", &[0.9, 0.1, 0.0], 10)
            .expect("searched");

        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].id, chunks[0].id, "nearest first");
        assert!(hits[0].score > hits[1].score);
        assert!(hits[0].score > 0.9, "cosine of near-parallel vectors");
    }

    #[test]
    fn a_zero_query_vector_returns_nothing_rather_than_dividing_by_zero() {
        assert!(store()
            .search_vectors("m", &[0.0, 0.0], 10)
            .expect("searched")
            .is_empty());
    }

    #[test]
    fn vectors_survive_the_blob_round_trip_exactly() {
        let original = vec![0.5_f32, -0.25, 1.0, 0.0, -1.5];
        assert_eq!(decode_vector(&encode_vector(&original)), original);
    }

    #[test]
    fn clearing_the_index_leaves_it_empty_but_usable() {
        let store = store();
        store
            .replace_file(
                &record("a.md"),
                &chunks_for("a.md", "# A\n\nSome body content.\n"),
            )
            .expect("stored");

        store.clear().expect("cleared");

        let stats = store.stats().expect("stats");
        assert_eq!(stats.files, 0);
        assert_eq!(stats.chunks, 0);
        assert!(store.search_text("body", 10).expect("searched").is_empty());
    }

    #[test]
    fn opening_an_existing_database_again_does_not_rebuild_it() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join("index.sqlite");

        {
            let store = VaultStore::open(&path).expect("opens");
            store
                .replace_file(
                    &record("a.md"),
                    &chunks_for("a.md", "# A\n\nPersisted content.\n"),
                )
                .expect("stored");
        }

        let reopened = VaultStore::open(&path).expect("reopens");
        assert_eq!(reopened.stats().expect("stats").files, 1);
        assert!(!reopened
            .search_text("Persisted", 10)
            .expect("searched")
            .is_empty());
    }

    // --- the note views the vault browser and the pending dialog read --------

    #[test]
    fn a_note_is_filed_under_its_top_folder_and_named_without_its_extension() {
        assert_eq!(category_of("Reference/Guardrails.md"), "Reference");
        assert_eq!(category_of("Reference/GenAI/Guardrails.md"), "Reference");
        assert_eq!(category_of("Loose.md"), UNFILED);
        assert_eq!(category_of("/Leading.md"), UNFILED);

        assert_eq!(title_of("Reference/Guardrails.md"), "Guardrails");
        assert_eq!(title_of("Notes.markdown"), "Notes");
        assert_eq!(title_of("No extension"), "No extension");
    }

    #[test]
    fn a_sample_is_cut_on_a_character_boundary() {
        // Cutting by bytes panics on the first note holding an accent, and most
        // notes hold one.
        let text = "é".repeat(SAMPLE_CHARS + 10);
        let sample = opening(&text);
        assert!(sample.chars().count() <= SAMPLE_CHARS + 1);
        assert!(sample.ends_with('…'));
        assert_eq!(opening("  short  "), "short");
    }

    #[test]
    fn the_note_list_counts_only_vectors_from_the_model_that_would_search_them() {
        // A vector from another model is not comparable, so counting it would
        // show a note as covered by a search that cannot find it.
        let store = store();
        let chunks = chunks_for("Reference/Alpha.md", "# Alpha\n\nA body worth indexing.\n");
        store
            .replace_file(&record("Reference/Alpha.md"), &chunks)
            .expect("stored");
        store
            .store_embedding(&chunks[0].id, "old-model", &[0.1, 0.2])
            .expect("embedded");

        let notes = store.notes("current-model").expect("listed");
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].category, "Reference");
        assert_eq!(notes[0].title, "Alpha");
        assert_eq!(notes[0].chunks, chunks.len() as u64);
        assert_eq!(notes[0].embedded_chunks, 0, "another model does not count");

        let notes = store.notes("old-model").expect("listed");
        assert_eq!(notes[0].embedded_chunks, 1);
    }

    #[test]
    fn a_fully_embedded_note_is_not_pending() {
        let store = store();
        let chunks = chunks_for("Reference/Alpha.md", "# Alpha\n\nA body worth indexing.\n");
        store
            .replace_file(&record("Reference/Alpha.md"), &chunks)
            .expect("stored");

        let pending = store.pending_notes("m").expect("pending");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].pending_chunks, chunks.len() as u64);
        assert!(
            !pending[0].sample.is_empty(),
            "the dialog shows what would be sent, not only a filename"
        );

        for chunk in &chunks {
            store
                .store_embedding(&chunk.id, "m", &[0.1])
                .expect("embedded");
        }
        assert!(store.pending_notes("m").expect("pending").is_empty());
    }

    #[test]
    fn embedding_a_selection_leaves_every_other_note_alone() {
        // The whole point of the pending dialog: two notes ticked means those
        // two embedded, not whichever the index reached first.
        let store = store();
        for path in ["Reference/Alpha.md", "Reference/Beta.md"] {
            store
                .replace_file(&record(path), &chunks_for(path, "# H\n\nSome body text.\n"))
                .expect("stored");
        }

        let chosen = vec!["Reference/Alpha.md".to_owned()];
        let batch = store
            .chunks_missing_embeddings_for("m", &chosen, 100)
            .expect("selected");
        assert!(!batch.is_empty());

        for (id, _) in &batch {
            store.store_embedding(id, "m", &[0.1]).expect("embedded");
        }

        let still_pending = store.pending_notes("m").expect("pending");
        assert_eq!(still_pending.len(), 1);
        assert_eq!(still_pending[0].path, "Reference/Beta.md");
    }

    #[test]
    fn a_selection_larger_than_one_query_is_split_rather_than_refused() {
        // SQLite binds a bounded number of parameters, and "select all" on a
        // large vault is an ordinary click.
        let store = store();
        let mut paths = Vec::new();
        for index in 0..(PATHS_PER_QUERY + 25) {
            let path = format!("Reference/Note{index}.md");
            store
                .replace_file(&record(&path), &chunks_for(&path, "# H\n\nBody.\n"))
                .expect("stored");
            paths.push(path);
        }

        let batch = store
            .chunks_missing_embeddings_for("m", &paths, 10_000)
            .expect("selected");
        assert_eq!(batch.len(), store.stats().expect("stats").chunks as usize);
    }

    #[test]
    fn asking_for_nothing_sends_nothing_to_the_provider() {
        let store = store();
        assert!(store
            .chunks_missing_embeddings_for("m", &[], 100)
            .expect("none")
            .is_empty());
    }
    #[test]
    fn embedding_batch_is_atomic_validates_dimensions_and_skips_stale_chunks() {
        let store = store();
        let chunks = chunks_for(
            "Note.md",
            "# One\n\nEvidence one.\n\n# Two\n\nEvidence two.",
        );
        store.replace_file(&record("Note.md"), &chunks).unwrap();
        let batch: Vec<_> = chunks
            .iter()
            .map(|c| (c.id.clone(), c.text.clone()))
            .collect();
        assert!(store
            .store_embedding_batch("model", &batch, &[vec![0.1], vec![f32::NAN]])
            .is_err());
        assert_eq!(store.stats().unwrap().embedded_chunks, 0);
        assert!(store
            .store_embedding_batch("model", &batch, &[vec![0.1]])
            .is_err());
        assert!(store
            .store_embedding_batch("model", &batch, &[vec![0.1], vec![0.1, 0.2]])
            .is_err());
        assert_eq!(
            store
                .store_embedding_batch("model", &batch, &[vec![0.1], vec![0.2]])
                .unwrap(),
            2
        );
        store.remove_file("Note.md").unwrap();
        assert_eq!(
            store
                .store_embedding_batch("model", &batch, &[vec![0.1], vec![0.2]])
                .unwrap(),
            0
        );
    }
}
