//! The local Obsidian index.
//!
//! ```text
//!  vault folder ─► walk (bounded) ─► parse ─► chunk ─► hash
//!                                                       │
//!                              SQLite: files, chunks, FTS5
//!                                                       │
//!                                     changed chunks ─► embed ─► vectors
//! ```
//!
//! Two properties shape everything here.
//!
//! **It reads your vault and nothing else.** Every path is checked against the
//! vault boundary on its canonical form, so `..`, an absolute path, or a
//! symlink pointing elsewhere are all refused rather than followed. See
//! [`sandbox`].
//!
//! **Work is proportional to what changed.** Size and modification time rule
//! out most files without a read; a content hash rules out the rest. Only
//! chunks whose text actually changed are re-embedded.

pub mod catchup;
pub mod embed;
pub mod indexer;
pub mod manager;
pub mod markdown;
pub mod sandbox;
pub mod store;

pub use indexer::{scan, ScanReport};
pub use manager::{VaultIndex, VaultStatus};
pub use markdown::{ChunkLimits, VaultChunk};
pub use sandbox::VaultRoot;
pub use store::{IndexStats, NoteRecord, PendingNote, ScoredChunk, VaultStore};
