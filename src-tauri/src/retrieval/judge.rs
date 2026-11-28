//! The evidence judge.
//!
//! Search finds candidates that *look* related. A model reads them and says
//! which ones actually answer the question — and, importantly, whether they are
//! enough. That second judgement is what makes the loop agentic: an insufficient
//! verdict names what is missing, and the missing part becomes the next search.
//!
//! Fused rank is not relevance. A chunk can top the pool because it repeats the
//! query's words and still say nothing useful; another can rank fifth and be the
//! whole answer. Only reading them settles it.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::config::{AppConfig, ModelRole};
use crate::error::Result;
use crate::llm::client::{ChatOutcome, JsonSchema};
use crate::llm::{ChatMessage, ChatRequest, LlmClient};
use crate::privacy::Provenance;
use crate::retrieval::fusion::Candidate;
use crate::secrets::SecretStore;

/// What the judge concluded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct EvidenceJudgement {
    /// Whether the selected evidence can support an answer.
    pub sufficient: bool,
    /// Identifiers of the chunks worth keeping, best first.
    pub selected_evidence_ids: Vec<String>,
    /// What is still missing. Each entry is a search worth running next.
    pub missing_information: Vec<String>,
    /// Contradictions between chunks, so the answer engine does not average
    /// two incompatible claims into a confident wrong one.
    pub contradictions: Vec<String>,
    /// 0.0–1.0.
    pub confidence: f64,
}

impl EvidenceJudgement {
    /// The candidates the judge chose, in the order it chose them.
    ///
    /// Identifiers the judge invented are dropped: a model naming a chunk that
    /// was never offered has hallucinated a citation, and passing it on would
    /// let the answer cite a note that does not exist.
    pub fn selected<'a>(&self, pool: &'a [Candidate]) -> Vec<&'a Candidate> {
        self.selected_evidence_ids
            .iter()
            .filter_map(|id| pool.iter().find(|candidate| &candidate.id == id))
            .collect()
    }

    /// Whether another retrieval pass is worth the time.
    pub fn wants_more(&self) -> bool {
        !self.sufficient && !self.missing_information.is_empty()
    }
}

pub fn schema() -> JsonSchema {
    JsonSchema {
        name: "evidence_judgement".to_owned(),
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": [
                "sufficient",
                "selected_evidence_ids",
                "missing_information",
                "contradictions",
                "confidence"
            ],
            "properties": {
                "sufficient": {
                    "type": "boolean",
                    "description": "Whether the selected evidence can support a grounded answer."
                },
                "selected_evidence_ids": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Ids of the chunks worth keeping, most useful first. Use only ids that appear above."
                },
                "missing_information": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "What is still needed, phrased as searches to run next. Empty when the evidence is sufficient."
                },
                "contradictions": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Places where two chunks disagree. Empty when they do not."
                },
                "confidence": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 1,
                    "description": "How confident you are that the selection answers the question."
                }
            }
        }),
    }
}

pub const SYSTEM_PROMPT: &str = "\
You decide which retrieved notes actually answer a question in a live interview.

You are given a question and numbered candidate sections from the candidate's \
own notes. The sections were found by search, so some will be related in wording \
but useless in substance. Read them.

Rules:
- Select only sections that genuinely help answer *this* question. Fewer, better \
sections beat more.
- Use only the ids shown. Never invent one.
- `sufficient` is false when the selection cannot support a specific answer — \
for example when the notes confirm a project exists but say nothing about the \
decision being asked about.
- When it is not sufficient, `missing_information` says what to search for next, \
phrased as a search rather than a complaint.
- Note contradictions where two sections disagree. An answer that averages two \
incompatible claims is worse than one that acknowledges the disagreement.
- Selecting nothing is a valid and useful answer. An interview answer grounded \
in nothing is better than one grounded in the wrong note.";

/// Ask the judge to read the pool.
pub async fn judge(
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    question: &str,
    pool: &[Candidate],
) -> Result<ChatOutcome<EvidenceJudgement>> {
    let request = judge_request(question, pool);
    client
        .complete::<EvidenceJudgement>(config, secrets, &request)
        .await
}

/// The request that produces a judgement.
pub fn judge_request(question: &str, pool: &[Candidate]) -> ChatRequest {
    let mut evidence = String::new();
    for candidate in pool {
        let trail = candidate.heading_trail();
        let trail = if trail.is_empty() {
            String::new()
        } else {
            format!(" > {trail}")
        };
        let _ = writeln!(
            evidence,
            "\n[id: {}] `{}`{trail}\n{}",
            candidate.id,
            candidate.path,
            candidate.text.trim()
        );
    }

    let content = if pool.is_empty() {
        format!("Question:\n{question}\n\nNo candidate sections were found.")
    } else {
        format!("Question:\n{question}\n\nCandidate sections:\n{evidence}")
    };

    ChatRequest::new(
        ModelRole::EvidenceJudge,
        vec![
            ChatMessage::system(SYSTEM_PROMPT),
            ChatMessage::user(content),
        ],
    )
    .with_schema(schema())
    .with_temperature(0.0)
    .with_max_output_tokens(700)
    // The judge is shown the chunks in full, so this request carries as much
    // of the vault as the answer does.
    .with_provenance(pool_provenance(pool))
}

/// What of the vault a pool of candidates represents.
fn pool_provenance(pool: &[Candidate]) -> Provenance {
    let mut provenance = Provenance::default();
    for candidate in pool {
        provenance.vault_chunks.push(candidate.id.clone());
        if !provenance.vault_paths.contains(&candidate.path) {
            provenance.vault_paths.push(candidate.path.clone());
        }
    }
    provenance
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::retrieval::fusion::Retriever;
    use serde_json::Value;

    fn candidate(id: &str) -> Candidate {
        Candidate {
            id: id.to_owned(),
            path: format!("Notes/{id}.md"),
            heading_path: vec!["Section".to_owned()],
            text: format!("The content of {id}."),
            modified_at: "t".to_owned(),
            lexical_rank: Some(1),
            semantic_rank: None,
            lexical_score: Some(1.0),
            semantic_score: None,
            fused_score: 0.5,
            retriever: Retriever::Lexical,
        }
    }

    fn judgement() -> EvidenceJudgement {
        EvidenceJudgement {
            sufficient: true,
            selected_evidence_ids: vec!["b".into(), "a".into()],
            missing_information: Vec::new(),
            contradictions: Vec::new(),
            confidence: 0.9,
        }
    }

    #[test]
    fn the_schema_requires_every_field() {
        let schema = schema();
        let required = schema.schema["required"]
            .as_array()
            .expect("required")
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();

        for field in [
            "sufficient",
            "selected_evidence_ids",
            "missing_information",
            "contradictions",
            "confidence",
        ] {
            assert!(required.contains(&field), "{field} must be required");
        }
        assert_eq!(schema.schema["additionalProperties"], false);
    }

    #[test]
    fn selection_preserves_the_judges_ordering_not_the_pools() {
        // The judge ranks by usefulness; the pool ranks by search agreement.
        let pool = vec![candidate("a"), candidate("b"), candidate("c")];
        let selected = judgement().selected(&pool);

        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].id, "b");
        assert_eq!(selected[1].id, "a");
    }

    #[test]
    fn an_invented_identifier_is_dropped_rather_than_passed_on() {
        // A model naming a chunk it was never offered has hallucinated a
        // citation; letting it through would have the answer cite a note that
        // does not exist.
        let pool = vec![candidate("a")];
        let mut judgement = judgement();
        judgement.selected_evidence_ids = vec!["a".into(), "does_not_exist".into()];

        let selected = judgement.selected(&pool);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].id, "a");
    }

    #[test]
    fn selecting_nothing_is_valid() {
        let mut judgement = judgement();
        judgement.selected_evidence_ids.clear();
        assert!(judgement.selected(&[candidate("a")]).is_empty());
    }

    #[test]
    fn an_insufficient_verdict_with_a_gap_asks_for_another_pass() {
        let mut judgement = judgement();
        judgement.sufficient = false;
        judgement.missing_information = vec!["the actual latency numbers".into()];
        assert!(judgement.wants_more());
    }

    #[test]
    fn an_insufficient_verdict_with_no_gap_does_not_loop_forever() {
        // Without this the loop would keep searching for nothing in particular
        // until the budget ran out.
        let mut judgement = judgement();
        judgement.sufficient = false;
        judgement.missing_information.clear();
        assert!(!judgement.wants_more());
    }

    #[test]
    fn a_sufficient_verdict_does_not_ask_for_more() {
        assert!(!judgement().wants_more());
    }

    #[test]
    fn the_request_shows_each_candidates_id_so_the_judge_can_cite_it() {
        let pool = vec![candidate("chunk_one"), candidate("chunk_two")];
        let request = judge_request("Why did you choose that?", &pool);
        let content = &request.messages[1].content;

        assert!(content.contains("[id: chunk_one]"));
        assert!(content.contains("[id: chunk_two]"));
        assert!(content.contains("Why did you choose that?"));
        assert!(content.contains("Notes/chunk_one.md"));
    }

    #[test]
    fn an_empty_pool_still_produces_a_sensible_request() {
        let request = judge_request("Anything?", &[]);
        assert!(request.messages[1]
            .content
            .contains("No candidate sections"));
    }

    #[test]
    fn the_judge_runs_at_zero_temperature() {
        // Two identical pools should not be judged differently.
        let request = judge_request("q", &[candidate("a")]);
        assert_eq!(request.temperature, Some(0.0));
        assert_eq!(request.role, ModelRole::EvidenceJudge);
    }

    #[test]
    fn the_prompt_permits_selecting_nothing() {
        // Otherwise a model pads the selection to look useful, and the answer
        // gets grounded in the wrong note.
        assert!(SYSTEM_PROMPT.contains("Selecting nothing is a valid"));
        assert!(SYSTEM_PROMPT.contains("Never invent one"));
    }

    #[test]
    fn a_reply_missing_a_field_is_rejected_rather_than_defaulted() {
        let partial = r#"{
            "sufficient": true,
            "selected_evidence_ids": [],
            "missing_information": [],
            "confidence": 0.5
        }"#;
        assert!(serde_json::from_str::<EvidenceJudgement>(partial).is_err());
    }
}
