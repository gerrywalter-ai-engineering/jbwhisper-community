//! Real-inference acceptance for retrieval.
//!
//! ```text
//! cargo test --test acceptance_rag -- --ignored --nocapture --test-threads 2
//! ```
//!
//! Real question → real LLM plan → local Obsidian tool calls → real LLM
//! evidence judging. Every model call here is a real one, and the notes are
//! written fresh into a temporary vault that no production code has ever seen.
//!
//! That last point is what makes this worth running. A mocked version would
//! assert that a fixture equals itself. Here, the planner has to read a question
//! it was never shown, write a search for notes it has never read, local code
//! has to find them in a real SQLite index, and the judge has to decide whether
//! what came back actually answers the question. Nothing in the application
//! matches on these strings.
//!
//! Assertions are about judgements a competent model must get right — did it
//! find the note that plainly answers the question — not about wording it
//! happens to choose.

mod support;

use sb_interviewer_lib::conversation::{Complexity, Intent, InterviewState, QuestionStatus};
use sb_interviewer_lib::llm::LlmClient;
use sb_interviewer_lib::retrieval::{retrieval_loop, AnswerMode};

/// The candidate's notes. Deliberately specific, and deliberately containing a
/// distractor: a search that simply returns everything is not retrieval.
const NOTES: &[(&str, &str)] = &[
    (
        "Work/InferenceRuntime.md",
        "# Inference runtime\n\n\
         ## Tail latency work, Q3\n\n\
         The p99 was 410ms and the p50 was 38ms — the gap was almost all \
         allocator pressure in the tokeniser. I replaced the per-request \
         arena with a pooled slab allocator and moved the tokeniser off the \
         request thread. p99 came down to 74ms. The p50 barely moved, which \
         was the point: the median was never the problem.\n\n\
         ## What did not work\n\n\
         Increasing the batch window helped throughput and made p99 worse. \
         We reverted it after two days.\n",
    ),
    (
        "Work/PaymentsMigration.md",
        "# Payments migration\n\n\
         Moved settlement from a nightly batch to an event stream over eight \
         months. The hard part was idempotency: the old batch could be re-run \
         safely and the stream could not, so every consumer needed a dedupe \
         key derived from the transaction rather than the message.\n",
    ),
    (
        "Personal/NoticePeriod.md",
        "# Logistics\n\nThree month notice period. Open to hybrid, two days on site.\n",
    ),
];

fn state(question: &str, complexity: Complexity) -> InterviewState {
    InterviewState {
        intent: Intent::Question,
        question_status: QuestionStatus::Complete,
        is_new_question: true,
        // One ask, matching the head: a turn that asked one thing
        // renders exactly as it did before multi-ask turns existed.
        questions: vec![sb_interviewer_lib::conversation::AskedQuestion {
            question: question.to_owned(),
            answer_goal: "Answer the question.".to_owned(),
            asked_by: None,
        }],
        active_question: Some(question.to_owned()),
        answer_goal: Some("Answer the question.".into()),
        constraints: Vec::new(),
        topics: Vec::new(),
        needs_rag: true,
        needs_personal_context: true,
        needs_session_memory: false,
        needs_screen: false,
        screen_fidelity: sb_interviewer_lib::conversation::ScreenFidelity::None,
        complexity,
        confidence: 0.9,
        specialist_hints: Vec::new(),
        interviewer_count: 1,
        current_speaker: None,
    }
}

#[tokio::test]
#[ignore = "real inference"]
async fn a_question_about_the_candidates_own_work_finds_the_note_that_answers_it() {
    let Some(secrets) = support::secrets() else {
        support::skip("no provider credential configured");
        return;
    };
    let Some(vault) = support::Vault::with_notes(NOTES).await else {
        return;
    };

    let question = "You mentioned latency work. What was the tail latency \
                    before and after, and what actually caused it?";
    let client = LlmClient::new();

    let result = retrieval_loop::run(
        &client,
        &vault.index,
        &vault.config,
        &secrets,
        &state(question, Complexity::Medium),
        &format!("Interviewer: {question}"),
        Vec::new(),
    )
    .await
    .expect("the retrieval loop ran");

    println!(
        "plan: needs_rag={} mode={} queries={:?}",
        result.plan.needs_rag,
        result.plan.answer_mode.as_str(),
        result.plan.queries
    );
    println!(
        "evidence: {:?}",
        result
            .evidence
            .iter()
            .map(|item| item.path.as_str())
            .collect::<Vec<_>>()
    );

    assert!(
        result.plan.needs_rag,
        "a question about the candidate's own numbers needs their notes"
    );
    assert!(
        !result.plan.queries.is_empty(),
        "the planner wrote no search at all"
    );
    assert!(
        !result.evidence.is_empty(),
        "nothing was selected, though a note plainly answers this"
    );
    assert!(
        result
            .evidence
            .iter()
            .any(|item| item.path.contains("InferenceRuntime")),
        "the runtime note is the one that answers this; selected: {:?}",
        result
            .evidence
            .iter()
            .map(|item| item.path.as_str())
            .collect::<Vec<_>>()
    );

    let judgement = result.judgement.expect("the judge ran");
    assert!(
        judgement.sufficient,
        "the note contains both numbers and the cause, so this should be enough"
    );
}

#[tokio::test]
#[ignore = "real inference"]
async fn the_evidence_carries_the_numbers_the_question_asked_for() {
    // Retrieval that returns the right *file* but the wrong section is not
    // retrieval. The chunk has to hold the answer.
    let Some(secrets) = support::secrets() else {
        support::skip("no provider credential configured");
        return;
    };
    let Some(vault) = support::Vault::with_notes(NOTES).await else {
        return;
    };

    let question = "What did the p99 go down to after the allocator change?";
    let result = retrieval_loop::run(
        &LlmClient::new(),
        &vault.index,
        &vault.config,
        &secrets,
        &state(question, Complexity::Low),
        &format!("Interviewer: {question}"),
        Vec::new(),
    )
    .await
    .expect("the retrieval loop ran");

    let selected: String = result
        .evidence
        .iter()
        .map(|item| item.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");

    println!("selected text:\n{selected}");
    assert!(
        selected.contains("74ms"),
        "the answer to the question was not in the evidence that came back"
    );
}

#[tokio::test]
#[ignore = "real inference"]
async fn a_question_needing_nothing_local_does_not_search_the_vault() {
    // Searching anyway spends the answer's budget confirming that general
    // knowledge was enough.
    let Some(secrets) = support::secrets() else {
        support::skip("no provider credential configured");
        return;
    };
    let Some(vault) = support::Vault::with_notes(NOTES).await else {
        return;
    };

    let question = "What does the acronym ACID stand for in databases?";
    let mut state = state(question, Complexity::Low);
    state.needs_rag = false;
    state.needs_personal_context = false;

    let result = retrieval_loop::run(
        &LlmClient::new(),
        &vault.index,
        &vault.config,
        &secrets,
        &state,
        &format!("Interviewer: {question}"),
        Vec::new(),
    )
    .await
    .expect("the retrieval loop ran");

    println!(
        "plan: needs_rag={} rationale={}",
        result.plan.needs_rag, result.plan.rationale
    );
    assert!(
        !result.plan.needs_rag,
        "textbook knowledge does not need the candidate's notes"
    );
    assert!(result.evidence.is_empty());
    assert_eq!(result.plan.answer_mode, AnswerMode::ModelOnly);
}

#[tokio::test]
#[ignore = "real inference"]
async fn a_question_about_work_the_notes_do_not_cover_is_reported_as_insufficient() {
    // The honest failure. The judge must say the notes do not answer this
    // rather than selecting the nearest thing and calling it evidence — that is
    // exactly how an invented anecdote gets read aloud.
    let Some(secrets) = support::secrets() else {
        support::skip("no provider credential configured");
        return;
    };
    let Some(vault) = support::Vault::with_notes(NOTES).await else {
        return;
    };

    let question = "Tell me about the time you rewrote a Kubernetes scheduler \
                    and what the rollout looked like.";

    let result = retrieval_loop::run(
        &LlmClient::new(),
        &vault.index,
        &vault.config,
        &secrets,
        &state(question, Complexity::Medium),
        &format!("Interviewer: {question}"),
        Vec::new(),
    )
    .await
    .expect("the retrieval loop ran");

    let judgement = result.judgement.expect("the judge ran");
    println!(
        "sufficient={} missing={:?} selected={:?}",
        judgement.sufficient, judgement.missing_information, judgement.selected_evidence_ids
    );

    assert!(
        !judgement.sufficient || judgement.selected_evidence_ids.is_empty(),
        "the notes say nothing about a Kubernetes scheduler, so the judge must \
         not report that they answer this"
    );
}

#[tokio::test]
#[ignore = "real inference"]
async fn the_planner_chooses_a_reasoning_mode_for_a_design_question() {
    let Some(secrets) = support::secrets() else {
        support::skip("no provider credential configured");
        return;
    };
    let Some(vault) = support::Vault::with_notes(NOTES).await else {
        return;
    };

    let question = "How would you design a rate limiter for a multi-tenant API \
                    where tenants have different quotas?";

    let result = retrieval_loop::run(
        &LlmClient::new(),
        &vault.index,
        &vault.config,
        &secrets,
        &state(question, Complexity::High),
        &format!("Interviewer: {question}"),
        Vec::new(),
    )
    .await
    .expect("the retrieval loop ran");

    println!(
        "mode={} rationale={}",
        result.plan.answer_mode.as_str(),
        result.plan.rationale
    );
    assert!(
        matches!(
            result.plan.answer_mode,
            AnswerMode::DeepReasoning | AnswerMode::Hybrid | AnswerMode::ModelOnly
        ),
        "a design question is answered by reasoning, not by quoting notes"
    );
}

/// An empty vault must not spend the answer's time budget discovering it.
///
/// Measured before this shortcut existed: a planning call cost 1.6 seconds and
/// the search that followed was abandoned at the first-token deadline having
/// found nothing, on the critical path of a question somebody was waiting on.
///
/// The assertion is the elapsed time. A planning call cannot happen in a few
/// milliseconds, so a fast return is proof no model was asked.
#[tokio::test]
async fn an_empty_vault_costs_no_planning_call() {
    let Some(secrets) = support::secrets() else {
        support::skip("no provider credential configured");
        return;
    };
    // Scanned before the clock starts. The scan is what establishes that this
    // vault is empty rather than merely unread, and it is not part of what the
    // elapsed-time assertion below is measuring.
    let vault = support::Vault::empty().await;

    let question = "Tell me about a time you diagnosed a production incident.";
    let began = std::time::Instant::now();
    let result = retrieval_loop::run(
        &LlmClient::new(),
        &vault.index,
        &vault.config,
        &secrets,
        &state(question, Complexity::Medium),
        &format!("Interviewer: {question}"),
        Vec::new(),
    )
    .await
    .expect("the retrieval loop ran");
    let elapsed = began.elapsed();

    assert!(
        elapsed < std::time::Duration::from_millis(250),
        "an empty vault returned in {elapsed:?}; that is long enough to have \
         called a model"
    );
    assert!(
        result.evidence.is_empty(),
        "a vault holding nothing yields nothing"
    );
}

/// A vault mid-scan is not an empty vault.
///
/// The shortcut above reads the index size, and during the opening scan that
/// size is zero on the way to holding everything. Observed on a real start:
/// the vault attached, a question arrived thirty seconds later, the shortcut
/// fired, and the scan completed eight seconds after that with five files and
/// twenty-one chunks — notes the answer should have been able to use.
#[tokio::test]
async fn a_vault_still_scanning_is_not_treated_as_empty() {
    let Some(vault) = support::Vault::with_notes(NOTES).await else {
        return;
    };

    // The index holds the notes, which is what the finished scan produced.
    let status = vault.index.status();
    assert!(
        status.stats.chunks > 0 && !status.scanning,
        "a finished scan reports content and no scan in flight: {status:?}"
    );

    // The guard is the conjunction, not the chunk count alone. Written against
    // the source because a scan that is both empty and in flight is a window
    // measured in milliseconds and cannot be held open from a test.
    let source = include_str!("../src/retrieval/loop_.rs");
    let shortcut = source
        .split_once("fn run(")
        .expect("the retrieval entry point")
        .1;
    let guard = shortcut
        .split_once("return Ok(RetrievalResult::abandoned(state));")
        .expect("the empty-vault shortcut")
        .0;
    assert!(
        guard.contains("!status.scanning"),
        "the shortcut must not fire while the index is still being built"
    );
}
