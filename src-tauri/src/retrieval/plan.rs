//! The retrieval plan.
//!
//! A model decides what evidence an answer needs and how to go and get it.
//! Nothing here infers a plan from the question's shape: there is no rule
//! saying "questions starting with *tell me about* need the vault", because
//! that rule is wrong often enough to matter and its failures are invisible.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::llm::client::JsonSchema;
use crate::macros::string_enum;

string_enum! {
    /// How the answer should be built.
    ///
    /// The model picks this; question categories are never hard-coded to modes.
    AnswerMode {
        /// The model's own knowledge is enough.
        ModelOnly => "model_only",
        /// The candidate's notes carry the answer.
        RagDominant => "rag_dominant",
        /// Notes plus general knowledge, woven together.
        Hybrid => "hybrid",
        /// What is on screen is the subject.
        ScreenDominant => "screen_dominant",
        /// Write code.
        Coding => "coding",
        /// Hard enough to justify the stronger model and a bigger budget.
        DeepReasoning => "deep_reasoning",
    }
}

/// What the planner decided.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct RetrievalPlan {
    pub needs_rag: bool,
    pub needs_session_memory: bool,
    pub needs_screen: bool,
    /// Searches to run, in the model's own words rather than the question's.
    ///
    /// This is most of the value: an interviewer says "that performance thing
    /// you mentioned", and the useful search is "inference latency regression",
    /// which only a model can write.
    pub queries: Vec<String>,
    pub answer_mode: AnswerMode,
    /// Why, in one sentence. Shown in diagnostics so a bad plan is debuggable.
    pub rationale: String,
}

impl RetrievalPlan {
    /// Whether this plan asks for any retrieval at all.
    pub fn needs_anything(&self) -> bool {
        self.needs_rag || self.needs_session_memory || self.needs_screen
    }

    /// Queries worth running, trimmed and capped.
    ///
    /// A plan claiming to need the vault but naming no query would otherwise
    /// stall the loop; the caller sees an empty list and moves on.
    pub fn usable_queries(&self, max: usize) -> Vec<String> {
        self.queries
            .iter()
            .map(|query| query.trim())
            .filter(|query| !query.is_empty())
            .take(max)
            .map(ToOwned::to_owned)
            .collect()
    }
}

/// The schema the planner must satisfy.
pub fn schema() -> JsonSchema {
    JsonSchema {
        name: "retrieval_plan".to_owned(),
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": [
                "needs_rag",
                "needs_session_memory",
                "needs_screen",
                "queries",
                "answer_mode",
                "rationale"
            ],
            "properties": {
                "needs_rag": {
                    "type": "boolean",
                    "description": "Whether the candidate's own notes must be searched."
                },
                "needs_session_memory": {
                    "type": "boolean",
                    "description": "Whether something said earlier in this interview is needed."
                },
                "needs_screen": {
                    "type": "boolean",
                    "description": "Whether what is on screen is part of the question."
                },
                "queries": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Searches to run against the notes, written for retrieval rather than copied from the question. Empty when no search is needed."
                },
                "answer_mode": {
                    "type": "string",
                    "enum": string_values(AnswerMode::ALL.iter().map(|mode| mode.as_str())),
                    "description": "How the answer should be built."
                },
                "rationale": {
                    "type": "string",
                    "description": "One sentence explaining the plan."
                }
            }
        }),
    }
}

fn string_values<'a>(values: impl Iterator<Item = &'a str>) -> Value {
    Value::Array(values.map(|value| json!(value)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> RetrievalPlan {
        RetrievalPlan {
            needs_rag: true,
            needs_session_memory: false,
            needs_screen: false,
            queries: vec!["inference latency regression".into()],
            answer_mode: AnswerMode::RagDominant,
            rationale: "The question asks about the candidate's own work.".into(),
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
            "needs_rag",
            "needs_session_memory",
            "needs_screen",
            "queries",
            "answer_mode",
            "rationale",
        ] {
            assert!(required.contains(&field), "{field} must be required");
        }
        assert_eq!(schema.schema["additionalProperties"], false);
    }

    #[test]
    fn the_schema_offers_exactly_the_modes_the_code_accepts() {
        let schema = schema();
        let modes = schema.schema["properties"]["answer_mode"]["enum"]
            .as_array()
            .expect("enum")
            .clone();
        assert_eq!(modes.len(), AnswerMode::ALL.len());
        for mode in AnswerMode::ALL {
            assert!(modes.iter().any(|value| value == mode.as_str()));
        }
    }

    #[test]
    fn a_plan_round_trips_through_json() {
        let json = serde_json::to_string(&plan()).expect("serialises");
        assert_eq!(
            serde_json::from_str::<RetrievalPlan>(&json).expect("parses"),
            plan()
        );
    }

    #[test]
    fn a_reply_missing_a_field_is_rejected_rather_than_defaulted() {
        let partial = r#"{
            "needs_rag": true,
            "needs_screen": false,
            "queries": [],
            "answer_mode": "hybrid",
            "rationale": "because"
        }"#;
        assert!(serde_json::from_str::<RetrievalPlan>(partial).is_err());
    }

    #[test]
    fn an_unknown_answer_mode_is_rejected() {
        let bad = r#"{
            "needs_rag": false,
            "needs_session_memory": false,
            "needs_screen": false,
            "queries": [],
            "answer_mode": "wing_it",
            "rationale": "because"
        }"#;
        assert!(serde_json::from_str::<RetrievalPlan>(bad).is_err());
    }

    #[test]
    fn a_plan_needing_nothing_says_so() {
        let mut plan = plan();
        plan.needs_rag = false;
        assert!(!plan.needs_anything());
    }

    #[test]
    fn blank_queries_are_dropped_so_the_loop_does_not_stall() {
        let mut plan = plan();
        plan.queries = vec!["  ".into(), "real query".into(), String::new()];
        assert_eq!(plan.usable_queries(5), vec!["real query"]);
    }

    #[test]
    fn queries_are_capped_at_the_budget() {
        let mut plan = plan();
        plan.queries = (0..10).map(|index| format!("query {index}")).collect();
        assert_eq!(plan.usable_queries(3).len(), 3);
    }

    #[test]
    fn a_plan_claiming_to_need_the_vault_but_naming_nothing_yields_no_queries() {
        // The orchestrator sees an empty list and moves on rather than waiting.
        let mut plan = plan();
        plan.queries = Vec::new();
        assert!(plan.needs_anything());
        assert!(plan.usable_queries(5).is_empty());
    }
}
