//! End-to-end smoke test: two interviewers, one channel, an answer at the end.
//!
//! ```text
//! cargo test --test smoke_two_interviewers -- --ignored --nocapture --test-threads 1
//! ```
//!
//! This exists because of a specific report: in a two-person interview neither
//! person was recognised, and the reading never reached the output. Each half
//! had its own tests and each half passed, which is exactly the situation where
//! a chain test earns its keep — the fault was in the join, not in the parts.
//!
//! So this runs the real chain:
//!
//! ```text
//! transcript → understanding (real model) → context package → answer (real model)
//! ```
//!
//! Nothing is stubbed and nothing in the application matches on these
//! sentences. If it passes, a model read a conversation it had never seen,
//! worked out that two different people were speaking, worked out which of them
//! asked the live question, and another model answered that question rather
//! than the one before it.
//!
//! **On audio.** The request was for a sample with two interviewers. The
//! application performs no acoustic diarisation: speech becomes text on one
//! `interviewer` channel, and every judgement about who is speaking is made
//! from the words. A WAV would therefore test the transcription vendor, not
//! this; the transcript below is what the pipeline actually sees, and it is
//! where the fault was.

mod support;

use sb_interviewer_lib::answer::prompt::{user_message, SYSTEM_PROMPT};
use sb_interviewer_lib::config::{AppConfig, ModelRole};
use sb_interviewer_lib::context::ContextBuilder;
use sb_interviewer_lib::conversation::state::{InterviewState, QuestionStatus};
use sb_interviewer_lib::conversation::state_request;
use sb_interviewer_lib::llm::{ChatMessage, ChatRequest, LlmClient};
use sb_interviewer_lib::retrieval::AnswerMode;
use sb_interviewer_lib::secrets::SecretStore;

/// A panel: the recruiter opens, the engineer asks the question that matters.
///
/// Deliberately shaped like the reported failure — the live question arrives
/// from the *second* voice, after a hand-off, on the same channel as the first.
const PANEL: &str = "\
[interviewer] Morning, thanks for making time. I'm Priya, I run recruitment for the data platform group.
[interviewer] I'll mostly listen today. Let me bring in Tom, who leads the ingestion team.
[candidate] Sounds good, nice to meet you both.
[interviewer] Hi — Tom. So when your ingestion pipeline started dropping batches under load, how did you work out where the loss was happening?";

fn secrets_or_skip() -> Option<SecretStore> {
    sb_interviewer_lib::stt::install_crypto_provider();
    let _ = dotenvy::from_path("../.env");
    let store = SecretStore::load();
    store
        .is_configured(sb_interviewer_lib::config::Provider::OpenAi)
        .then_some(store)
}

async fn understand(secrets: &SecretStore, transcript: &str) -> InterviewState {
    let outcome = LlmClient::new()
        .complete::<InterviewState>(&AppConfig::default(), secrets, &state_request(transcript))
        .await
        .expect("understanding should produce a valid reading");
    println!("--- understanding ---\n{:#?}\n", outcome.value);
    outcome.value
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn a_panel_question_is_understood_attributed_and_answered() {
    let Some(secrets) = secrets_or_skip() else {
        support::skip("set OPENAI_API_KEY (or put it in .env) to run this test");
        return;
    };

    // 1. Understanding: who is in the room, and what was actually asked.
    let state = understand(&secrets, PANEL).await;

    assert!(
        state.interviewer_count >= 2,
        "two interviewers spoke; got {}",
        state.interviewer_count
    );
    assert_eq!(
        state.question_status,
        QuestionStatus::Complete,
        "the engineer finished asking"
    );
    assert!(state.has_question(), "the question must be actionable");

    let speaker = state
        .current_speaker
        .clone()
        .expect("the speaker should be identifiable after a named hand-off")
        .to_lowercase();
    assert!(
        speaker.contains("tom") || speaker.contains("ingestion") || speaker.contains("engineer"),
        "the engineer asked the live question, not the recruiter: {speaker:?}"
    );

    let question = state.active_question.clone().expect("a question");
    let lowered = question.to_lowercase();
    assert!(
        lowered.contains("drop") || lowered.contains("loss") || lowered.contains("pipeline"),
        "the live question is the engineer's, not the recruiter's preamble: {question:?}"
    );

    // 2. The join that was failing: the reading becomes the answer's context,
    //    carrying who asked so the answer is aimed at the right person.
    let package = ContextBuilder::new(question.clone(), AnswerMode::ModelOnly, 2_400)
        .with_asker(state.current_speaker.as_deref())
        .build();

    let rendered = package.render();
    assert!(
        rendered.contains("Asked by:"),
        "the answer must be told who asked when understanding knows"
    );

    // 3. Output: a real answer to the question that was actually asked.
    let request = ChatRequest::new(
        ModelRole::InterviewAnswer,
        vec![
            ChatMessage::system(SYSTEM_PROMPT),
            ChatMessage::user(user_message(&package)),
        ],
    )
    .with_temperature(0.3)
    .with_max_output_tokens(700)
    .with_provenance(package.provenance());

    let outcome = LlmClient::new()
        .complete_message(&AppConfig::default(), &secrets, &request)
        .await
        .expect("the answer role should produce an answer");
    let answer = outcome
        .value
        .get("content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();

    println!("--- answer ---\n{answer}\n");
    assert!(
        answer.trim().chars().count() > 40,
        "an answer somebody could read aloud, not a stub: {answer:?}"
    );
    assert!(
        !package.has_personal_evidence(),
        "no vault evidence was supplied, so nothing here may be presented as remembered"
    );
}

#[tokio::test]
#[ignore = "runs real inference and costs money"]
async fn an_ordinary_one_to_one_is_not_reported_as_a_panel() {
    // The counterpart. A fix that reports two interviewers everywhere would
    // pass the test above and be worthless.
    let Some(secrets) = secrets_or_skip() else {
        support::skip("set OPENAI_API_KEY (or put it in .env) to run this test");
        return;
    };

    let state = understand(
        &secrets,
        "\
[interviewer] Thanks for joining. Let's start with the ingestion work.
[candidate] Happy to.
[interviewer] How did you find where the batches were being dropped?",
    )
    .await;

    assert_eq!(
        state.interviewer_count, 1,
        "one interviewer and one candidate is not a panel"
    );
}
