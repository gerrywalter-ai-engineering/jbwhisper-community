//! Embeddings for semantic search.
//!
//! # This is the one place vault content leaves the machine
//!
//! Every other part of the index is local: parsing, chunking, hashing, FTS5,
//! vector storage and search all run here and touch nothing outside. Producing
//! the vectors does not. To embed a chunk, its text is sent to the provider.
//!
//! That is a deliberate, user-made decision, and it is a real departure from
//! the local-first rule in [`crate`]'s documentation. It is recorded here, in
//! `README.md` and in `docs/ENGINEERING.md` rather than buried, and it is
//! **off unless a vault is configured and embedding is enabled**.
//!
//! Three things keep the cost of that decision small and reversible:
//!
//! * Only chunks whose content hash changed are ever sent — an unchanged note
//!   is never re-uploaded.
//! * [`Embedder`] is a trait with exactly one method, so a local model can
//!   replace this without any caller changing.
//! * Keyword search works with embedding switched off entirely.

use async_trait::async_trait;
use serde_json::Value;

use crate::config::Provider;
use crate::error::{AppError, Result};
use crate::secrets::SecretStore;

#[async_trait]
pub trait Embedder: Send + Sync + std::fmt::Debug {
    /// Identifier stored beside each vector.
    ///
    /// Vectors from different models are not comparable, so this is part of the
    /// index key: changing the model makes every chunk pending again rather
    /// than leaving a mixed index that silently returns nonsense.
    fn model(&self) -> &str;

    /// Embed a batch of texts, in order.
    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>>;
}

/// Embeddings from a provider's HTTP API.
#[derive(Debug, Clone)]
pub struct RemoteEmbedder {
    http: reqwest::Client,
    provider: Provider,
    model: String,
    base_url: String,
    api_key: String,
}

impl RemoteEmbedder {
    pub fn new(provider: Provider, model: &str, secrets: &SecretStore) -> Result<Self> {
        Ok(Self {
            http: reqwest::Client::new(),
            provider,
            model: model.to_owned(),
            base_url: secrets.base_url(provider).to_owned(),
            api_key: secrets.api_key(provider)?,
        })
    }
}

#[async_trait]
impl Embedder for RemoteEmbedder {
    fn model(&self) -> &str {
        &self.model
    }

    async fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }

        let url = format!("{}/embeddings", self.base_url.trim_end_matches('/'));
        tracing::debug!(
            target: "vault",
            provider = self.provider.as_str(),
            model = %self.model,
            chunks = texts.len(),
            "sending vault text to be embedded"
        );

        let response = self
            .http
            .post(&url)
            .bearer_auth(&self.api_key)
            .json(&serde_json::json!({ "model": self.model, "input": texts }))
            .send()
            .await
            .map_err(|error| AppError::internal(format!("embedding request failed: {error}")))?;

        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|error| AppError::internal(format!("could not read the reply: {error}")))?;

        if !status.is_success() {
            return Err(AppError::internal(format!(
                "embedding request failed with {status}: {}",
                error_message(&body).unwrap_or_else(|| body.chars().take(200).collect())
            )));
        }

        parse_embeddings(&body, texts.len())
    }
}

/// Pull the vectors out of an embeddings response, in request order.
fn parse_embeddings(body: &str, expected: usize) -> Result<Vec<Vec<f32>>> {
    let value: Value = serde_json::from_str(body)
        .map_err(|error| AppError::internal(format!("reply was not JSON: {error}")))?;

    let data = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| AppError::internal("reply had no embedding data"))?;

    // The API may return them out of order; `index` is authoritative.
    let mut vectors: Vec<Option<Vec<f32>>> = vec![None; expected];
    for entry in data {
        let index = entry
            .get("index")
            .and_then(Value::as_u64)
            .ok_or_else(|| AppError::internal("an embedding had no index"))?
            as usize;

        let vector: Vec<f32> = entry
            .get("embedding")
            .and_then(Value::as_array)
            .ok_or_else(|| AppError::internal("an embedding had no vector"))?
            .iter()
            .filter_map(Value::as_f64)
            .map(|value| value as f32)
            .collect();

        if vector.is_empty() {
            return Err(AppError::internal("an embedding was empty"));
        }
        if index >= expected {
            return Err(AppError::internal(format!(
                "the provider returned index {index} for a batch of {expected}"
            )));
        }
        vectors[index] = Some(vector);
    }

    vectors
        .into_iter()
        .enumerate()
        .map(|(index, vector)| {
            vector.ok_or_else(|| {
                // Storing a vector against the wrong chunk would corrupt search
                // in a way no test would notice, so a gap is an error.
                AppError::internal(format!(
                    "the provider returned no embedding for item {index}"
                ))
            })
        })
        .collect()
}

fn error_message(body: &str) -> Option<String> {
    serde_json::from_str::<Value>(body)
        .ok()?
        .get("error")?
        .get("message")?
        .as_str()
        .map(ToOwned::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors_come_back_in_request_order_even_when_the_reply_is_shuffled() {
        // Storing a vector against the wrong chunk is the worst failure this
        // module has, because search would simply return the wrong notes.
        let body = r#"{
            "data": [
                { "index": 1, "embedding": [0.3, 0.4] },
                { "index": 0, "embedding": [0.1, 0.2] }
            ]
        }"#;

        let vectors = parse_embeddings(body, 2).expect("parsed");
        assert_eq!(vectors[0], vec![0.1, 0.2]);
        assert_eq!(vectors[1], vec![0.3, 0.4]);
    }

    #[test]
    fn a_missing_embedding_is_an_error_rather_than_a_silent_gap() {
        let body = r#"{ "data": [ { "index": 0, "embedding": [0.1] } ] }"#;
        let error = parse_embeddings(body, 2).expect_err("incomplete");
        assert!(error.to_string().contains("no embedding for item 1"));
    }

    #[test]
    fn an_index_outside_the_batch_is_rejected() {
        let body = r#"{ "data": [ { "index": 7, "embedding": [0.1] } ] }"#;
        assert!(parse_embeddings(body, 2).is_err());
    }

    #[test]
    fn an_empty_vector_is_rejected() {
        let body = r#"{ "data": [ { "index": 0, "embedding": [] } ] }"#;
        assert!(parse_embeddings(body, 1).is_err());
    }

    #[test]
    fn a_malformed_reply_is_an_error() {
        assert!(parse_embeddings("not json", 1).is_err());
        assert!(parse_embeddings("{}", 1).is_err());
    }

    #[test]
    fn a_provider_error_message_is_surfaced() {
        let body = r#"{"error":{"message":"model_not_found"}}"#;
        assert_eq!(error_message(body).as_deref(), Some("model_not_found"));
    }
}
