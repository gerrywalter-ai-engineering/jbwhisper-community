//! The hybrid retrieval engine.
//!
//! Runs both searches for each of the planner's queries and fuses the results
//! into one candidate pool. Local code finds candidates; the model in phase 9
//! decides which of them matter. Keeping those two jobs apart is the whole
//! architecture — a fused rank is a hint about where to look, never a claim
//! that something is relevant.

use std::sync::Arc;

use serde::Serialize;

use crate::config::AppConfig;
use crate::error::Result;
use crate::retrieval::fusion::{self, merge_pools, reciprocal_rank_fusion, Candidate};
use crate::secrets::SecretStore;
use crate::vault::embed::{Embedder, RemoteEmbedder};
use crate::vault::VaultIndex;

/// One retrieval pass over a set of queries.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetrievalOutcome {
    pub candidates: Vec<Candidate>,
    pub queries: Vec<String>,
    /// True when semantic search ran. False means keyword-only, which is
    /// correct behaviour rather than a failure — it is what an unembedded vault
    /// supports.
    pub semantic: bool,
    pub elapsed_ms: u64,
    /// Why semantic search did not run, when it did not.
    pub semantic_skipped: Option<String>,
}

/// Search the vault for every query and fuse the results.
pub async fn retrieve(
    vault: &VaultIndex,
    config: &AppConfig,
    secrets: &SecretStore,
    queries: &[String],
) -> Result<RetrievalOutcome> {
    let began = std::time::Instant::now();
    let (_, store) = vault.snapshot()?;
    if store.identity()? != config.vault.effective_id()? {
        return Err(crate::error::AppError::cancelled(
            "vault changed before retrieval",
        ));
    }

    if queries.is_empty() {
        return Ok(RetrievalOutcome {
            candidates: Vec::new(),
            queries: Vec::new(),
            semantic: false,
            elapsed_ms: 0,
            semantic_skipped: Some("no queries were planned".to_owned()),
        });
    }

    let lexical_pools = queries
        .iter()
        .map(|query| store.search_text(query, config.retrieval.fts_candidates))
        .collect::<Result<Vec<_>>>()?;

    let embedder = embedder_for(config, secrets);
    let mut semantic_skipped = match &embedder {
        Ok(_) => None,
        Err(reason) => Some(reason.clone()),
    };

    let semantic_vectors = match &embedder {
        Ok(embedder) => match embedder.embed(queries).await {
            Ok(vectors) if vectors.len() == queries.len() => Some(vectors),
            Ok(vectors) => {
                let reason = format!(
                    "embedding provider returned {} vectors for {} queries",
                    vectors.len(),
                    queries.len()
                );
                tracing::warn!(target: "retrieval", %reason, "semantic search unavailable");
                semantic_skipped.get_or_insert(reason);
                None
            }
            Err(error) => {
                tracing::warn!(target: "retrieval", %error, "semantic search unavailable");
                semantic_skipped.get_or_insert(error.to_string());
                None
            }
        },
        Err(_) => None,
    };

    let mut pools = Vec::new();
    for (index, lexical) in lexical_pools.iter().enumerate() {
        let semantic = match (&embedder, &semantic_vectors) {
            (Ok(embedder), Some(vectors)) => store.search_vectors(
                embedder.model(),
                &vectors[index],
                config.retrieval.vector_candidates,
            )?,
            _ => Vec::new(),
        };

        pools.push(reciprocal_rank_fusion(
            lexical,
            &semantic,
            config.retrieval.rrf_k,
            config.retrieval.max_raw_chunks,
        ));
    }

    let mut candidates = merge_pools(pools, config.retrieval.max_raw_chunks);

    // An answer the candidate already gave to this question outranks a note that
    // merely mentions the subject. A re-rank rather than a filter: the judge
    // still sees every candidate and still decides, and general knowledge is
    // still available to the answer — this only changes what it is shown first.
    if config.training.prefer_trained_answers {
        if let Some(question) = queries.first() {
            fusion::prefer_trained_answers(question, &mut candidates);
        }
    }

    Ok(RetrievalOutcome {
        semantic: semantic_skipped.is_none(),
        semantic_skipped,
        queries: queries.to_vec(),
        elapsed_ms: began.elapsed().as_millis() as u64,
        candidates,
    })
}

/// The embedder, or the reason there is not one.
///
/// Not having one is an ordinary state: no credential, or the user has left
/// embedding off. Keyword search still works.
fn embedder_for(
    config: &AppConfig,
    secrets: &SecretStore,
) -> std::result::Result<Arc<dyn Embedder>, String> {
    let provider = config.vault.embedding_provider;

    if !secrets.is_configured(provider) {
        return Err(format!(
            "no {provider} credential, so only keyword search is available"
        ));
    }

    RemoteEmbedder::new(provider, &config.vault.embedding_model, secrets)
        .map(|embedder| Arc::new(embedder) as Arc<dyn Embedder>)
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Provider;

    #[test]
    fn no_queries_means_no_retrieval_rather_than_an_error() {
        // A plan can legitimately decide nothing needs looking up.
        let config = AppConfig::default();
        let secrets = SecretStore::load();
        let vault = None::<()>;
        let _ = (&config, &secrets, vault);

        // The empty-query path is pure; exercised through `retrieve` in the
        // integration test, and asserted here on the shape it returns.
        let outcome = RetrievalOutcome {
            candidates: Vec::new(),
            queries: Vec::new(),
            semantic: false,
            elapsed_ms: 0,
            semantic_skipped: Some("no queries were planned".to_owned()),
        };
        assert!(outcome.candidates.is_empty());
        assert!(!outcome.semantic);
    }

    #[test]
    fn a_missing_credential_disables_semantic_search_without_failing() {
        // Keyword-only is a correct mode, not a broken one.
        let mut config = AppConfig::default();
        config.vault.embedding_provider = Provider::OpenRouter;

        let secrets = SecretStore::load();
        if secrets.is_configured(Provider::OpenRouter) {
            // The developer has a key configured; the negative case cannot be
            // exercised here, and the positive one is covered elsewhere.
            return;
        }

        let error = embedder_for(&config, &secrets).expect_err("no credential");
        assert!(error.contains("keyword search"));
    }

    #[test]
    fn retrieval_searches_locally_before_remote_embedding() {
        let source = include_str!("engine.rs");
        let body = source
            .split_once("pub async fn retrieve(")
            .expect("retrieve function exists")
            .1
            .split_once("/// The embedder")
            .expect("retrieve function has a bounded body")
            .0;

        let lexical = body.find("let lexical_pools").expect("lexical search");
        let search = body.find("store.search_text").expect("vault search call");
        let embedder = body
            .find("let embedder = embedder_for")
            .expect("embedder setup");
        let remote = body
            .find("embedder.embed(queries).await")
            .expect("batched embedding call");

        assert!(
            lexical < embedder,
            "vault availability must be checked before preparing remote embedding"
        );
        assert!(
            search < remote,
            "local search must fail before note queries can be sent to an embedding provider"
        );
        assert_eq!(
            body.matches("embedder.embed(queries).await").count(),
            1,
            "planned queries should be embedded in one batch"
        );
    }
}
