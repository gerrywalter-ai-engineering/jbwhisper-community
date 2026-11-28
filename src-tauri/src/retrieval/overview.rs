//! Full-document retrieval for broad questions; source order precedes ranking.
use crate::error::Result;
use crate::retrieval::fusion::{Candidate, Retriever};
use crate::vault::{ScoredChunk, VaultIndex};

pub fn is_overview(question: &str) -> bool {
    let q = question.to_lowercase();
    [
        "overview",
        "document about",
        "document contain",
        "project contain",
        "main sections",
        "main subjects",
        "summarize the document",
        "summary of the document",
    ]
    .iter()
    .any(|p| q.contains(p))
}

pub fn from_chunk(c: ScoredChunk) -> Candidate {
    Candidate {
        id: c.id,
        path: c.path,
        heading_path: c.heading_path,
        text: c.text,
        modified_at: c.modified_at,
        lexical_rank: None,
        semantic_rank: None,
        lexical_score: None,
        semantic_score: None,
        fused_score: 0.001,
        retriever: Retriever::Lexical,
    }
}

pub fn source_path(path: &str) -> bool {
    !crate::context::is_generated_answer(path)
        && !path.starts_with("summaries/")
        && !path.ends_with(".summary.md")
}

/// Resolve explicitly named files, then active scope, then a unique source.
/// Ambiguity is returned as an empty scope rather than choosing a random file.
pub fn document_scope(
    vault: &VaultIndex,
    question: &str,
    active: &[String],
) -> Result<Vec<String>> {
    let store = vault.store();
    let paths: Vec<_> = store
        .indexed_paths()?
        .into_iter()
        .filter(|p| source_path(p))
        .collect();
    let q = question.to_lowercase();
    let titles = store.notes("")?;
    let titled: Vec<_> = titles
        .iter()
        .filter(|n| {
            source_path(&n.path) && n.title.len() > 2 && q.contains(&n.title.to_lowercase())
        })
        .map(|n| n.path.clone())
        .collect();
    if !titled.is_empty() {
        return Ok(titled);
    }
    let explicit: Vec<_> = paths
        .iter()
        .filter(|p| {
            let stem = std::path::Path::new(p)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_lowercase();
            stem.len() > 2 && q.contains(&stem)
        })
        .cloned()
        .collect();
    if !explicit.is_empty() {
        return Ok(explicit);
    }
    let scoped: Vec<_> = active
        .iter()
        .filter(|p| paths.contains(p))
        .cloned()
        .collect();
    if !scoped.is_empty() {
        return Ok(scoped);
    }
    if paths.len() == 1 {
        return Ok(paths);
    }
    Ok(Vec::new())
}

pub fn full_documents(vault: &VaultIndex, paths: &[String]) -> Result<Vec<Candidate>> {
    let store = vault.store();
    let mut result = Vec::new();
    for path in paths.iter().filter(|p| source_path(p)) {
        result.extend(store.chunks_for_path(path)?.into_iter().map(from_chunk));
    }
    Ok(result)
}

/// Read every source chunk in bounded batches. The model may select verbatim
/// passages, but cannot create evidence: each selected quote is checked against
/// its identified original chunk before it can reach final synthesis.
pub async fn hierarchical_evidence(
    client: &crate::llm::LlmClient,
    config: &crate::config::AppConfig,
    secrets: &crate::secrets::SecretStore,
    chunks: &[Candidate],
) -> Result<Vec<Candidate>> {
    use crate::llm::client::JsonSchema;
    use crate::llm::{ChatMessage, ChatRequest};
    use serde::Deserialize;
    use serde_json::json;
    #[derive(Debug, Deserialize)]
    struct Quotes {
        passages: Vec<Passage>,
    }
    #[derive(Debug, Deserialize)]
    struct Passage {
        id: String,
        quotes: Vec<String>,
    }
    let total: usize = chunks.iter().map(|c| c.text.chars().count()).sum();
    if total <= 72_000 {
        return Ok(chunks.to_vec());
    }
    let mut evidence = Vec::new();
    let batches = source_batches(chunks, 24_000);
    for batch in &batches {
        let input = batch
            .iter()
            .map(|c| format!("[{}] {} > {}\n{}", c.id, c.path, c.heading_trail(), c.text))
            .collect::<Vec<_>>()
            .join("\n\n");
        let request=ChatRequest::new(crate::config::ModelRole::EvidenceJudge,vec![
            ChatMessage::system("Read ALL source text in EVERY provided section, including its ending. For a comprehensive document overview select verbatim passages covering purpose, subjects, components, decisions, requirements, processes, organizations/people, dates/milestones, metrics, risks, open questions and conclusions wherever present. Preserve meaningful details even at the end of a section. Return every provided source id, with one or more exact nonempty source quotes. Never paraphrase or invent text. Headings remain available separately. This is evidence selection, not a summary."),
            ChatMessage::user(input),
        ]).with_schema(JsonSchema {name:"section_evidence".into(),schema:json!({
            "type":"object","additionalProperties":false,"required":["passages"],"properties":{"passages":{"type":"array","items":{
                "type":"object","additionalProperties":false,"required":["id","quotes"],"properties":{"id":{"type":"string"},"quotes":{"type":"array","items":{"type":"string"}}}
            }}}
        })}).with_temperature(0.0).with_max_output_tokens(6000);
        let selected = client
            .complete::<Quotes>(config, secrets, &request)
            .await?
            .value;
        for source in batch {
            let quotes = selected
                .passages
                .iter()
                .filter(|p| p.id == source.id)
                .flat_map(|p| p.quotes.iter())
                .filter(|q| !q.trim().is_empty() && source.text.contains(q.as_str()))
                .cloned()
                .collect::<Vec<_>>();
            // Missing or paraphrased selections retain the entire source;
            // coverage is more important than a compact but incomplete result.
            let mut source = source.clone();
            if !quotes.is_empty() {
                source.text = quotes.join("\n[intervening source text omitted]\n");
            }
            evidence.push(source);
        }
    }
    let mut merged: Vec<Candidate> = Vec::new();
    for item in evidence {
        if let Some(existing) = merged.iter_mut().find(|c| c.id == item.id) {
            existing.text.push('\n');
            existing.text.push_str(&item.text);
        } else {
            merged.push(item);
        }
    }
    Ok(merged)
}

/// Split even oversized atomic code/table chunks; every character is processed,
/// while every part retains the original source ID for verifiable citations.
pub fn source_batches(chunks: &[Candidate], maximum: usize) -> Vec<Vec<Candidate>> {
    let maximum = maximum.max(1);
    let mut batches = Vec::new();
    let mut batch = Vec::new();
    let mut used = 0;
    for source in chunks {
        let chars: Vec<_> = source.text.chars().collect();
        for part in chars.chunks(maximum) {
            if used + part.len() > maximum && !batch.is_empty() {
                batches.push(std::mem::take(&mut batch));
                used = 0;
            }
            let mut piece = source.clone();
            piece.text = part.iter().collect();
            used += part.len();
            batch.push(piece);
        }
    }
    if !batch.is_empty() {
        batches.push(batch);
    }
    batches
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overview_retains_every_section_beyond_top_k_and_source_ids() {
        let chunks: Vec<_> = (0..35)
            .map(|n| {
                from_chunk(ScoredChunk {
                    id: format!("c{n}"),
                    path: "book.md".into(),
                    heading_path: vec![format!("Section {n}")],
                    text: format!("Section {n} purpose. {}", "Details. ".repeat(200)),
                    modified_at: "now".into(),
                    score: 1.0,
                })
            })
            .collect();
        let batches = source_batches(&chunks, 10000);
        assert!(batches
            .iter()
            .all(|b| b.iter().map(|c| c.text.chars().count()).sum::<usize>() <= 10000));
        for source in &chunks {
            let reconstructed = batches
                .iter()
                .flatten()
                .filter(|c| c.id == source.id)
                .map(|c| c.text.as_str())
                .collect::<String>();
            assert_eq!(reconstructed, source.text);
        }
        assert!(!source_path("summaries/book.summary.md"));
    }
}
