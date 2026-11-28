//! The retrieval planner.
//!
//! Given a question and what has been said, a model decides whether the answer
//! needs the vault, the session or the screen, and writes the searches to run.
//!
//! Two modes, as the specification requires:
//!
//! * **Structured plan** — the model returns a validated JSON plan and the
//!   orchestrator executes it. Predictable, one round trip, and works with any
//!   provider.
//! * **Native tool calling** — the model calls the tools itself, sees what came
//!   back, and decides whether to look again. Better when the first search
//!   misses, which is exactly when it matters.
//!
//! The second is the one the specification's architecture is built around; the
//! first exists because not every provider or model supports tool calling, and
//! a plan we can execute is far better than a capability we cannot use.

use serde_json::Value;

use crate::config::{AppConfig, ModelRole};
use crate::conversation::InterviewState;
use crate::error::Result;
use crate::llm::client::ChatOutcome;
use crate::llm::{ChatMessage, ChatRequest, LlmClient};
use crate::privacy::Provenance;
use crate::retrieval::plan::{schema, RetrievalPlan};
use crate::secrets::SecretStore;

pub const SYSTEM_PROMPT: &str = "\
You plan how to answer a question in a live interview.

You are given the question, the recent conversation, and what a previous model \
concluded about it. Decide what evidence the answer needs, and write the \
searches that would find it.

The candidate keeps a personal notes vault: their projects, decisions, \
measurements and incidents are recorded there, and it is the only place that \
history can be looked up.

Rules:
- `needs_rag` is true whenever the answer should describe something the \
candidate actually did. General technical knowledge does not need it.
- `queries` are written for a search engine, not copied from the question. If \
the interviewer says 'that performance thing you mentioned', a useful query \
names the thing: 'inference latency regression', 'GPU memory pressure'. Write \
two or three phrasings when you are unsure which will match.
- Leave `queries` empty when no search is needed. Do not invent a search to \
look thorough.
- `needs_session_memory` is true when the answer depends on something said \
earlier in this conversation.
- `needs_screen` is true when the question is about something visible.
- `answer_mode` is how the answer should be built. Choose `deep_reasoning` only \
when the question genuinely needs it; it is slower.

Be decisive. A plan that asks for everything wastes the time the answer needs.";

/// Ask the planner what this question requires.
pub async fn plan(
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    state: &InterviewState,
    conversation: &str,
) -> Result<ChatOutcome<RetrievalPlan>> {
    let request = plan_request(state, conversation);
    client
        .complete::<RetrievalPlan>(config, secrets, &request)
        .await
}

/// The request that produces a plan.
///
/// Public so the acceptance suite exercises the prompt and schema that ship.
pub fn plan_request(state: &InterviewState, conversation: &str) -> ChatRequest {
    let question = state
        .active_question
        .as_deref()
        .unwrap_or("(the interviewer has not asked anything yet)");

    let context = format!(
        "Question:\n{question}\n\n\
         What the conversation model concluded:\n\
         - intent: {}\n\
         - complexity: {}\n\
         - topics: {}\n\n\
         Recent conversation:\n{conversation}",
        state.intent,
        state.complexity,
        if state.topics.is_empty() {
            "(none identified)".to_owned()
        } else {
            state.topics.join(", ")
        }
    );

    ChatRequest::new(
        ModelRole::RetrievalPlanner,
        vec![
            ChatMessage::system(SYSTEM_PROMPT),
            ChatMessage::user(context),
        ],
    )
    .with_schema(schema())
    .with_temperature(0.1)
    .with_max_output_tokens(500)
    // The planner is shown the conversation, never a note: it decides what to
    // search for before anything has been searched.
    .with_provenance(Provenance {
        session_turns: conversation
            .lines()
            .filter(|line| !line.trim().is_empty())
            .count(),
        ..Provenance::default()
    })
}

/// Add the tool definitions to a request, for providers that support them.
///
/// The planner may then call `search_vault` itself and look again when the
/// first attempt misses — the behaviour the specification's retrieval loop is
/// built around.
pub fn with_tools(mut request: ChatRequest) -> ChatRequest {
    request.tools = crate::tools::definitions();
    // A plan and a tool call are different reply shapes; asking for both at
    // once gets neither reliably.
    request.schema = None;
    request
}

/// Tool calls the model asked for, if any.
pub fn tool_calls(reply: &Value) -> Vec<crate::tools::ToolCall> {
    reply
        .get("tool_calls")
        .and_then(Value::as_array)
        .map(|calls| {
            calls
                .iter()
                .filter_map(|call| {
                    let id = call.get("id").and_then(Value::as_str)?;
                    let function = call.get("function")?;
                    let name = function.get("name").and_then(Value::as_str)?;
                    // Arguments arrive as a JSON *string*, not an object.
                    let arguments = function
                        .get("arguments")
                        .and_then(Value::as_str)
                        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
                        .unwrap_or_else(|| serde_json::json!({}));
                    Some(crate::tools::ToolCall::new(id, name, arguments))
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{Complexity, Intent, QuestionStatus};
    use serde_json::json;

    fn state() -> InterviewState {
        InterviewState {
            questions: Vec::new(),
            intent: Intent::Question,
            question_status: QuestionStatus::Complete,
            is_new_question: true,
            active_question: Some("How did you cut the tail latency?".into()),
            answer_goal: Some("Explain how latency was reduced.".into()),
            constraints: Vec::new(),
            topics: vec!["latency".into()],
            needs_rag: true,
            needs_personal_context: true,
            needs_session_memory: false,
            needs_screen: false,
            screen_fidelity: crate::conversation::ScreenFidelity::None,
            complexity: Complexity::Medium,
            confidence: 0.9,
            specialist_hints: Vec::new(),
            interviewer_count: 1,
            current_speaker: None,
        }
    }

    #[test]
    fn the_request_carries_the_question_and_what_was_concluded_about_it() {
        let request = plan_request(&state(), "[interviewer] How did you cut the tail latency?");
        let user = &request.messages[1].content;

        assert!(user.contains("How did you cut the tail latency?"));
        assert!(user.contains("intent: question"));
        assert!(user.contains("complexity: medium"));
        assert!(user.contains("latency"));
    }

    #[test]
    fn a_state_with_no_question_still_produces_a_valid_request() {
        let mut state = state();
        state.active_question = None;
        let request = plan_request(&state, "");
        assert!(request.messages[1]
            .content
            .contains("has not asked anything"));
    }

    #[test]
    fn no_topics_reads_as_none_rather_than_an_empty_line() {
        let mut state = state();
        state.topics.clear();
        let request = plan_request(&state, "");
        assert!(request.messages[1].content.contains("(none identified)"));
    }

    #[test]
    fn the_request_asks_for_a_validated_plan() {
        let request = plan_request(&state(), "");
        assert_eq!(request.role, ModelRole::RetrievalPlanner);
        assert!(request.schema.is_some());
        assert!(request.tools.is_empty(), "structured mode offers no tools");
    }

    #[test]
    fn tool_mode_offers_the_tools_and_drops_the_schema() {
        // Asking for a plan and a tool call at once gets neither reliably.
        let request = with_tools(plan_request(&state(), ""));
        assert!(!request.tools.is_empty());
        assert!(request.schema.is_none());
    }

    #[test]
    fn the_prompt_tells_the_model_where_the_candidates_history_lives() {
        // Without this the planner sets needs_rag false for personal questions,
        // which phase 4's acceptance suite already caught once.
        assert!(SYSTEM_PROMPT.contains("notes vault"));
        assert!(SYSTEM_PROMPT.contains("only place"));
    }

    #[test]
    fn the_prompt_asks_for_searches_written_for_retrieval() {
        assert!(SYSTEM_PROMPT.contains("not copied from the question"));
    }

    #[test]
    fn tool_calls_are_read_out_of_a_reply() {
        let reply = json!({
            "tool_calls": [{
                "id": "call_1",
                "type": "function",
                "function": {
                    "name": "search_vault",
                    "arguments": "{\"query\":\"tail latency\",\"limit\":5}"
                }
            }]
        });

        let calls = tool_calls(&reply);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_1");
        assert_eq!(calls[0].name, "search_vault");
        assert_eq!(calls[0].arguments["query"], "tail latency");
        assert_eq!(calls[0].arguments["limit"], 5);
    }

    #[test]
    fn a_reply_with_no_tool_calls_yields_none() {
        assert!(tool_calls(&json!({ "content": "no tools needed" })).is_empty());
        assert!(tool_calls(&json!({})).is_empty());
    }

    #[test]
    fn malformed_tool_arguments_become_an_empty_object_rather_than_dropping_the_call() {
        // The tool then reports its own missing-argument error, which the model
        // can read and correct. Dropping the call silently would just stall.
        let reply = json!({
            "tool_calls": [{
                "id": "call_1",
                "function": { "name": "search_vault", "arguments": "not json" }
            }]
        });

        let calls = tool_calls(&reply);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].arguments, json!({}));
    }

    #[test]
    fn a_call_missing_its_name_is_skipped() {
        let reply = json!({
            "tool_calls": [{ "id": "call_1", "function": { "arguments": "{}" } }]
        });
        assert!(tool_calls(&reply).is_empty());
    }
}
