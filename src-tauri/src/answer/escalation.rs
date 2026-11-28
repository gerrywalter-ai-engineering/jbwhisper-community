//! Escalation and deliberation.
//!
//! Most questions want the fast model. A few want the slow one, and telling
//! them apart is worth doing well: routing everything to the strong model makes
//! every answer late, and routing nothing there makes the hard ones shallow.
//!
//! Deliberation — asking two models and having a third pick — is off by default.
//! It roughly triples cost and latency for a gain that only shows on genuinely
//! hard questions, so it is opt-in and applies only where it can pay for
//! itself.

use serde::Serialize;
use serde_json::Value;

use crate::config::{AppConfig, ModelRole};
use crate::context::ContextPackage;
use crate::conversation::{Complexity, InterviewState};
use crate::llm::{ChatMessage, ChatRequest, LlmClient};
use crate::retrieval::{AnswerMode, RetrievalResult};
use crate::secrets::SecretStore;

/// Why a question was escalated, so the diagnostics can show the reason rather
/// than just the outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EscalationReason {
    /// The conversation model called it hard.
    Complexity,
    /// System design, which rewards thinking over recall.
    SystemDesign,
    /// The evidence was thin, so reasoning has to carry more weight.
    ThinEvidence,
    /// The judge found the notes disagreeing with each other.
    Contradictions,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EscalationDecision {
    pub escalate: bool,
    pub reasons: Vec<EscalationReason>,
    /// The role to answer with.
    pub role: ModelRole,
    /// Whether to ask two models and have a third choose.
    pub deliberate: bool,
}

/// Decide how much thinking this question deserves.
///
/// Note what this is *not*: it does not decide what the answer says, only how
/// much is spent producing it. Every input is something a model already
/// concluded — the complexity rating, the intent, the judge's verdict — so this
/// is routing on semantic judgements rather than making them.
impl EscalationDecision {
    /// A repeated question answered from the interview record: nothing was
    /// generated, so nothing was escalated.
    pub const fn served_from_record() -> Self {
        Self {
            escalate: false,
            reasons: Vec::new(),
            role: ModelRole::InterviewAnswer,
            deliberate: false,
        }
    }
}

pub fn decide(
    config: &AppConfig,
    state: &InterviewState,
    retrieval: &RetrievalResult,
) -> EscalationDecision {
    let mut reasons = Vec::new();

    if state.complexity == Complexity::High {
        reasons.push(EscalationReason::Complexity);
    }
    if retrieval.plan.answer_mode == AnswerMode::DeepReasoning {
        reasons.push(EscalationReason::SystemDesign);
    }

    // Thin evidence on a question that wanted evidence: the model has to reason
    // its way to something useful rather than report what it found.
    if retrieval.plan.needs_rag && retrieval.evidence.is_empty() {
        reasons.push(EscalationReason::ThinEvidence);
    }

    if retrieval
        .judgement
        .as_ref()
        .is_some_and(|judgement| !judgement.contradictions.is_empty())
    {
        reasons.push(EscalationReason::Contradictions);
    }

    let escalate = config.features.difficult_question_escalation && !reasons.is_empty();

    EscalationDecision {
        role: if escalate {
            ModelRole::DeepReasoning
        } else {
            crate::answer::engine::role_for(retrieval.plan.answer_mode)
        },
        // Deliberation is expensive enough that it needs both the flag and a
        // question hard enough to justify it.
        deliberate: escalate
            && config.features.multi_model_deliberation
            && state.complexity == Complexity::High,
        escalate,
        reasons,
    }
}

/// The instruction for choosing between two candidate answers.
pub const ADJUDICATOR_PROMPT: &str = "\
You are given a question and two candidate answers written by different models. \
Choose the better one, or merge them if each has something the other lacks.

Judge on:
- Correctness first. A confident wrong answer loses to a hedged right one.
- Groundedness. An answer that claims the candidate's own experience without \
evidence behind it is worse than one that stays general.
- Usefulness aloud. This is read out in an interview, so length that adds \
nothing is a cost.

Return the answer to use, in the same spoken style. Do not mention that there \
were candidates, do not explain your choice, and do not label the result. Return \
only the answer itself.";

/// The two roles asked to draft, so the adjudicator has genuinely different
/// answers to choose between.
///
/// Asking one model twice mostly produces the same answer with different
/// wording, which is the expensive way to learn nothing.
const DRAFTING_ROLES: [ModelRole; 2] = [ModelRole::DeepReasoning, ModelRole::InterviewAnswer];

/// Draft the same answer with two different models.
///
/// Returns the drafts that came back. A model that fails is simply absent: one
/// draft still answers the question, and refusing to answer because the second
/// opinion timed out would be the worst possible trade.
pub async fn draft(
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    package: &ContextPackage,
) -> Vec<String> {
    let request = |role| {
        ChatRequest::new(
            role,
            vec![
                ChatMessage::system(crate::answer::prompt::system_prompt()),
                ChatMessage::user(crate::answer::prompt::user_message(package)),
            ],
        )
        .with_temperature(0.4)
        .with_max_output_tokens(1_200)
        .with_provenance(package.provenance())
    };

    let (deep, fast) = (request(DRAFTING_ROLES[0]), request(DRAFTING_ROLES[1]));
    let (first, second) = tokio::join!(
        client.complete_message(config, secrets, &deep),
        client.complete_message(config, secrets, &fast),
    );

    [first, second]
        .into_iter()
        .filter_map(|outcome| match outcome {
            Ok(outcome) => content(&outcome.value),
            Err(error) => {
                tracing::warn!(target: "answer", %error, "a deliberation draft failed");
                None
            }
        })
        .collect()
}

/// Pull the assistant's text out of a chat message.
fn content(message: &Value) -> Option<String> {
    let text = message.get("content")?.as_str()?.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_owned())
    }
}

/// The messages that ask a third model to choose between the drafts.
///
/// Returns `None` with fewer than two drafts: with one answer there is nothing
/// to choose between, and paying for an adjudication that can only echo its
/// input adds latency for no gain.
pub fn adjudication(question: &str, drafts: &[String]) -> Option<Vec<(String, String)>> {
    let [first, second] = drafts else {
        return None;
    };

    Some(vec![
        ("system".to_owned(), ADJUDICATOR_PROMPT.to_owned()),
        (
            "user".to_owned(),
            format!("Question:\n{question}\n\nAnswer A:\n{first}\n\nAnswer B:\n{second}"),
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{Intent, QuestionStatus};
    use crate::retrieval::fusion::{Candidate, Retriever};
    use crate::retrieval::judge::EvidenceJudgement;
    use crate::retrieval::plan::RetrievalPlan;

    fn state(complexity: Complexity) -> InterviewState {
        InterviewState {
            questions: Vec::new(),
            intent: Intent::Question,
            question_status: QuestionStatus::Complete,
            is_new_question: true,
            active_question: Some("How would you design this?".into()),
            answer_goal: Some("Explain the design.".into()),
            constraints: Vec::new(),
            topics: Vec::new(),
            needs_rag: true,
            needs_personal_context: false,
            needs_session_memory: false,
            needs_screen: false,
            screen_fidelity: crate::conversation::ScreenFidelity::None,
            complexity,
            confidence: 0.9,
            specialist_hints: Vec::new(),
            interviewer_count: 1,
            current_speaker: None,
        }
    }

    fn candidate() -> Candidate {
        Candidate {
            id: "a".into(),
            path: "Notes/A.md".into(),
            heading_path: Vec::new(),
            text: "content".into(),
            modified_at: "t".into(),
            lexical_rank: Some(1),
            semantic_rank: None,
            lexical_score: Some(1.0),
            semantic_score: None,
            fused_score: 0.5,
            retriever: Retriever::Lexical,
        }
    }

    fn retrieval(mode: AnswerMode, evidence: Vec<Candidate>) -> RetrievalResult {
        RetrievalResult {
            plan: RetrievalPlan {
                needs_rag: true,
                needs_session_memory: false,
                needs_screen: false,
                queries: vec!["q".into()],
                answer_mode: mode,
                rationale: "because".into(),
            },
            evidence,
            judgement: None,
            passes: Vec::new(),
            exhausted: false,
            warmed_candidates: 0,
            first_candidates_ms: 4,
            elapsed_ms: 10,
        }
    }

    fn config() -> AppConfig {
        AppConfig::default()
    }

    #[test]
    fn an_ordinary_question_is_not_escalated() {
        let decision = decide(
            &config(),
            &state(Complexity::Low),
            &retrieval(AnswerMode::RagDominant, vec![candidate()]),
        );

        assert!(!decision.escalate);
        assert!(decision.reasons.is_empty());
        assert_eq!(decision.role, ModelRole::InterviewAnswer);
    }

    #[test]
    fn a_high_complexity_question_escalates() {
        let decision = decide(
            &config(),
            &state(Complexity::High),
            &retrieval(AnswerMode::RagDominant, vec![candidate()]),
        );

        assert!(decision.escalate);
        assert!(decision.reasons.contains(&EscalationReason::Complexity));
        assert_eq!(decision.role, ModelRole::DeepReasoning);
    }

    #[test]
    fn a_question_that_wanted_evidence_and_found_none_escalates() {
        // The model has to reason its way somewhere useful rather than report
        // what it found, which is harder.
        let decision = decide(
            &config(),
            &state(Complexity::Medium),
            &retrieval(AnswerMode::RagDominant, Vec::new()),
        );

        assert!(decision.escalate);
        assert!(decision.reasons.contains(&EscalationReason::ThinEvidence));
    }

    #[test]
    fn a_question_that_never_wanted_evidence_does_not_escalate_for_lacking_it() {
        let mut result = retrieval(AnswerMode::ModelOnly, Vec::new());
        result.plan.needs_rag = false;

        let decision = decide(&config(), &state(Complexity::Low), &result);
        assert!(!decision.reasons.contains(&EscalationReason::ThinEvidence));
    }

    #[test]
    fn contradictory_evidence_escalates() {
        // Reconciling two incompatible claims is reasoning work.
        let mut result = retrieval(AnswerMode::RagDominant, vec![candidate()]);
        result.judgement = Some(EvidenceJudgement {
            sufficient: true,
            selected_evidence_ids: vec!["a".into()],
            missing_information: Vec::new(),
            contradictions: vec!["One note says 40ms, another says 400ms".into()],
            confidence: 0.7,
        });

        let decision = decide(&config(), &state(Complexity::Medium), &result);
        assert!(decision.reasons.contains(&EscalationReason::Contradictions));
    }

    #[test]
    fn escalation_can_be_switched_off_entirely() {
        let mut config = config();
        config.features.difficult_question_escalation = false;

        let decision = decide(
            &config,
            &state(Complexity::High),
            &retrieval(AnswerMode::RagDominant, Vec::new()),
        );

        assert!(!decision.escalate);
        assert!(
            !decision.reasons.is_empty(),
            "the reasons are still reported"
        );
        assert_eq!(decision.role, ModelRole::InterviewAnswer);
    }

    #[test]
    fn deliberation_is_off_by_default() {
        // It roughly triples cost and latency.
        let decision = decide(
            &config(),
            &state(Complexity::High),
            &retrieval(AnswerMode::RagDominant, Vec::new()),
        );
        assert!(!decision.deliberate);
    }

    #[test]
    fn deliberation_needs_both_the_flag_and_a_hard_question() {
        let mut config = config();
        config.features.multi_model_deliberation = true;

        let hard = decide(
            &config,
            &state(Complexity::High),
            &retrieval(AnswerMode::RagDominant, Vec::new()),
        );
        assert!(hard.deliberate);

        // Thin evidence alone escalates but does not justify three calls.
        let ordinary = decide(
            &config,
            &state(Complexity::Medium),
            &retrieval(AnswerMode::RagDominant, Vec::new()),
        );
        assert!(ordinary.escalate);
        assert!(!ordinary.deliberate);
    }

    #[test]
    fn a_coding_question_keeps_the_coding_model_when_it_is_not_escalated() {
        let decision = decide(
            &config(),
            &state(Complexity::Low),
            &retrieval(AnswerMode::Coding, vec![candidate()]),
        );
        assert_eq!(decision.role, ModelRole::Coding);
    }

    #[test]
    fn the_adjudicator_is_told_correctness_outranks_confidence() {
        assert!(ADJUDICATOR_PROMPT.contains("A confident wrong answer loses"));
        assert!(
            ADJUDICATOR_PROMPT.contains("without \\\nevidence")
                || ADJUDICATOR_PROMPT.contains("without evidence")
        );
    }

    #[test]
    fn the_adjudicator_returns_an_answer_not_a_review() {
        // The result is read aloud; a critique would be read aloud too.
        assert!(ADJUDICATOR_PROMPT.contains("Return only the answer itself"));
        assert!(ADJUDICATOR_PROMPT.contains("do not explain your choice"));
    }

    #[test]
    fn the_drafts_come_from_two_different_models() {
        // Asking one model twice is the expensive way to learn nothing.
        assert_ne!(DRAFTING_ROLES[0], DRAFTING_ROLES[1]);
    }

    #[test]
    fn adjudication_carries_both_drafts_and_the_question() {
        let messages = adjudication(
            "How did you cut latency?",
            &[
                "We swapped the allocator.".to_owned(),
                "We batched.".to_owned(),
            ],
        )
        .expect("two drafts");

        assert_eq!(messages[0].0, "system");
        assert_eq!(messages[0].1, ADJUDICATOR_PROMPT);
        assert!(messages[1].1.contains("How did you cut latency?"));
        assert!(messages[1].1.contains("We swapped the allocator."));
        assert!(messages[1].1.contains("We batched."));
    }

    #[test]
    fn one_draft_is_not_adjudicated() {
        // There is nothing to choose between, so the call could only echo it.
        assert!(adjudication("q", &["only one".to_owned()]).is_none());
        assert!(adjudication("q", &[]).is_none());
    }

    #[test]
    fn an_empty_reply_is_not_treated_as_a_draft() {
        assert!(content(&serde_json::json!({ "content": "   " })).is_none());
        assert!(content(&serde_json::json!({ "content": null })).is_none());
        assert_eq!(
            content(&serde_json::json!({ "content": " an answer " })),
            Some("an answer".to_owned())
        );
    }
}
