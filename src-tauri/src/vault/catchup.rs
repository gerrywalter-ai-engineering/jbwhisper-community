//! Embedding the chunks a scan left pending.
//!
//! Indexing writes chunks and their lexical index synchronously; the vectors
//! that make semantic search work are filled in afterwards, in batches, because
//! they cost a network round trip per batch and a scan should not block on one.
//!
//! Nothing called it. [`crate::vault::indexer::embed_pending`] existed, was
//! tested, and had no caller anywhere in the application — so every vault sat
//! at "0 embedded, N pending" for its whole life and every search was lexical
//! only. A question phrased differently from the note that answers it found
//! nothing, which is precisely what embeddings are for.
//!
//! This is the caller. It runs detached after a scan, and it is deliberately
//! quiet about failure: an unembedded vault still answers, just less well.

use std::sync::Arc;

use crate::config::AppConfig;
use crate::secrets::SecretStore;
use crate::vault::embed::{Embedder, RemoteEmbedder};
use crate::vault::indexer;
use crate::vault::VaultIndex;

/// How many chunks one catch-up pass will embed.
///
/// A ceiling rather than a target: it bounds the spend and the time for a vault
/// that has just been pointed at a decade of notes. What is left stays pending
/// and the next pass takes it.
const CATCH_UP_BUDGET: usize = 2_000;

/// Embed whatever the last scan left without a vector.
///
/// Returns quietly when there is nothing to do, no credential for the embedding
/// provider, or no vault. Callers spawn this; none of them wait for it.
pub async fn embed_outstanding(vault: &VaultIndex, config: &AppConfig, secrets: &SecretStore) {
    if config.vault.path.is_none() {
        return;
    }
    let Ok((root, store)) = vault.snapshot() else {
        return;
    };
    if config.vault.effective_id().ok() != store.identity().ok()
        || config
            .vault
            .path
            .as_ref()
            .and_then(|p| std::fs::canonicalize(p).ok())
            .as_deref()
            != Some(root.path())
    {
        return;
    }
    if let Err(error) = store.validate_identity(
        &config.vault.effective_id().unwrap_or_default(),
        &root.path().to_string_lossy(),
        &config.vault.environment,
        &format!(
            "{:?}:{}:{}",
            config.vault.embedding_provider,
            config.vault.embedding_model,
            config.vault.embedding_model_version
        ),
    ) {
        vault.record_store_error(&store, &error.to_string());
        return;
    }
    let embedder = match RemoteEmbedder::new(
        config.vault.embedding_provider,
        &config.vault.embedding_model,
        secrets,
    ) {
        Ok(embedder) => Arc::new(embedder) as Arc<dyn Embedder>,
        Err(error) => {
            // No key for the embedding provider is a configuration state, not a
            // fault: lexical search still works, and saying so once is enough.
            vault.record_store_error(&store, &format!("Embedding pending: {error}"));
            tracing::info!(target: "vault", %error, "semantic search is off; no embedding credential");
            return;
        }
    };

    match indexer::embed_pending(&store, &embedder, CATCH_UP_BUDGET).await {
        Ok(0) => {}
        Ok(embedded) => tracing::info!(
            target: "vault",
            embedded,
            model = embedder.model(),
            "embedded the chunks the scan left pending"
        ),
        Err(error) => {
            vault.record_store_error(&store, &format!("Embedding failed: {error}"));
            tracing::warn!(target: "vault", %error, "could not embed pending chunks; search stays lexical");
        }
    }
}
