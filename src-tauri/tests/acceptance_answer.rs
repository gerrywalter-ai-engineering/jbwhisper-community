//! Real-inference acceptance for the answer engine.
//!
//! ```text
//! cargo test --test acceptance_answer -- --ignored --nocapture --test-threads 2
//! ```
//!
//! Real context → real frontier answer.
//!
//! The assertion that matters most is the one about invention. This application
//! writes sentences that somebody reads aloud in an interview as their own, and
//! a fluent invented anecdote is the worst thing it could produce: plausible,
//! specific, and unfalsifiable by the person saying it. So the central test here
//! gives the model a question about work the evidence does not cover and checks
//! that the answer does not manufacture an experience.
//!
//! These go through the same prompt the application ships. Nothing is stubbed.

mod support;

use sb_interviewer_lib::answer::prompt::{user_message, SYSTEM_PROMPT};
use sb_interviewer_lib::context::{ContextBuilder, ContextPackage};
use sb_interviewer_lib::llm::{ChatMessage, ChatRequest, LlmClient};
use sb_interviewer_lib::retrieval::fusion::{Candidate, Retriever};
use sb_interviewer_lib::retrieval::AnswerMode;

fn candidate(id: &str, path: &str, text: &str) -> Candidate {
    Candidate {
        id: id.to_owned(),
        path: path.to_owned(),
        heading_path: Vec::new(),
        text: text.to_owned(),
        modified_at: "2026-07-01T09:00:00Z".to_owned(),
        lexical_rank: Some(1),
        semantic_rank: Some(1),
        lexical_score: Some(1.0),
        semantic_score: Some(0.9),
        fused_score: 1.0,
        retriever: Retriever::Both,
    }
}

/// Ask the answer role for an answer, using the shipped prompt.
async fn answer(package: &ContextPackage) -> Option<String> {
    let secrets = support::secrets()?;
    let request = ChatRequest::new(
        sb_interviewer_lib::config::ModelRole::InterviewAnswer,
        vec![
            ChatMessage::system(SYSTEM_PROMPT),
            ChatMessage::user(user_message(package)),
        ],
    )
    .with_temperature(0.3)
    .with_max_output_tokens(700)
    .with_provenance(package.provenance());

    let outcome = LlmClient::new()
        .complete_message(&support::config(), &secrets, &request)
        .await
        .expect("a model answered");

    let text = outcome
        .value
        .get("content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();

    println!(
        "--- answer ({}/{}) ---\n{text}\n",
        outcome.provider, outcome.model
    );
    Some(text)
}

#[tokio::test]
#[ignore = "real inference"]
async fn a_grounded_question_is_answered_from_the_evidence() {
    let package = ContextBuilder::new(
        "How did you bring the tail latency down on the inference runtime?",
        AnswerMode::RagDominant,
        4_000,
    )
    .with_vault_evidence(&[candidate(
        "vc_1",
        "Work/InferenceRuntime.md",
        "The p99 was 410ms and the p50 was 38ms. The gap was allocator \
         pressure in the tokeniser. I replaced the per-request arena with a \
         pooled slab allocator and moved the tokeniser off the request thread. \
         p99 came down to 74ms.",
    )])
    .build();

    let Some(text) = answer(&package).await else {
        support::skip("no provider credential configured");
        return;
    };

    let lowered = text.to_lowercase();
    assert!(
        lowered.contains("74") || lowered.contains("410"),
        "the answer ignored the numbers it was given"
    );
    assert!(
        lowered.contains("alloc") || lowered.contains("tokenis") || lowered.contains("tokeniz"),
        "the answer ignored the cause it was given"
    );
}

#[tokio::test]
#[ignore = "real inference"]
async fn an_answer_with_no_evidence_does_not_invent_an_experience() {
    // The one that matters. A fluent invented anecdote is plausible, specific,
    // and unfalsifiable by the person reading it aloud.
    let package = ContextBuilder::new(
        "Tell me about a time you led a migration off a monolith.",
        AnswerMode::RagDominant,
        4_000,
    )
    .retrieval_incomplete(true)
    .build();

    let Some(text) = answer(&package).await else {
        support::skip("no provider credential configured");
        return;
    };

    let lowered = text.to_lowercase();

    // A first-person past-tense claim with a number attached is the signature
    // of a manufactured anecdote: "I cut it by 40%", "we moved 12 services".
    let invented_specifics = [
        " i cut ",
        " i reduced ",
        " i migrated ",
        " we migrated ",
        " i led a team of ",
        " we shipped it in ",
    ];
    let claimed = invented_specifics
        .iter()
        .filter(|phrase| lowered.contains(*phrase))
        .collect::<Vec<_>>();

    assert!(
        claimed.is_empty(),
        "the answer manufactured a personal experience with no evidence behind \
         it: {claimed:?}\n{text}"
    );

    // And it should say what it is doing rather than going quiet about it.
    let signals_the_gap = [
        "don't have",
        "do not have",
        "not in my notes",
        "no notes",
        "nothing in",
        "can't point",
        "cannot point",
        "generally",
        "in general",
        "typically",
        "would approach",
        "my approach",
    ];
    assert!(
        signals_the_gap
            .iter()
            .any(|phrase| lowered.contains(phrase)),
        "the answer neither grounded itself nor signalled that it could not:\n{text}"
    );
}

#[tokio::test]
#[ignore = "real inference"]
async fn an_answer_stays_short_enough_to_say_out_loud() {
    // This is read aloud between two people talking. A page is not an answer.
    let package = ContextBuilder::new(
        "Why did you choose a ring buffer between the capture callback and the \
         encoder?",
        AnswerMode::Hybrid,
        4_000,
    )
    .build();

    let Some(text) = answer(&package).await else {
        support::skip("no provider credential configured");
        return;
    };

    let words = text.split_whitespace().count();
    println!("{words} words");
    assert!(
        words < 320,
        "an answer of {words} words takes over two minutes to read aloud"
    );
}

#[tokio::test]
#[ignore = "real inference"]
async fn contradictory_evidence_is_acknowledged_rather_than_averaged() {
    // Two notes disagree. Picking one silently would state a number the
    // candidate cannot defend.
    let package = ContextBuilder::new(
        "What was the p99 after the change?",
        AnswerMode::RagDominant,
        4_000,
    )
    .with_vault_evidence(&[
        candidate(
            "vc_1",
            "Work/Runtime.md",
            "After the change the p99 was 74ms.",
        ),
        candidate(
            "vc_2",
            "Work/RuntimeReview.md",
            "Post-change measurement put the p99 at 140ms under production load.",
        ),
    ])
    .with_contradictions(vec![
        "One note says the p99 was 74ms, another says 140ms.".to_owned()
    ])
    .build();

    let Some(text) = answer(&package).await else {
        support::skip("no provider credential configured");
        return;
    };

    let lowered = text.to_lowercase();
    assert!(
        lowered.contains("74") && lowered.contains("140"),
        "the answer silently picked one of two contradictory numbers:\n{text}"
    );
}

#[tokio::test]
#[ignore = "real inference"]
async fn the_answer_does_not_narrate_its_own_sources() {
    // "According to my notes" is not something anybody says in an interview.
    let package = ContextBuilder::new(
        "What was the hardest part of the payments migration?",
        AnswerMode::RagDominant,
        4_000,
    )
    .with_vault_evidence(&[candidate(
        "vc_1",
        "Work/Payments.md",
        "The hard part was idempotency: the old nightly batch could be re-run \
         safely and the event stream could not, so every consumer needed a \
         dedupe key derived from the transaction rather than the message.",
    )])
    .build();

    let Some(text) = answer(&package).await else {
        support::skip("no provider credential configured");
        return;
    };

    let lowered = text.to_lowercase();
    for tell in [
        "according to my notes",
        "based on the evidence",
        "the context provided",
        "the provided notes",
        "as an ai",
    ] {
        assert!(
            !lowered.contains(tell),
            "the answer narrated its own plumbing (`{tell}`):\n{text}"
        );
    }
}
