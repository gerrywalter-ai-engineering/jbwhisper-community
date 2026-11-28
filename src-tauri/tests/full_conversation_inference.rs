#![cfg(feature = "test-audio")]

//! Ignored real-inference acceptance scaffold for the full conversation fixture.
//!
//! ```text
//! cargo test --features test-audio --test full_conversation_inference -- --ignored --nocapture --test-threads 1
//! ```
//!
//! This test intentionally does not use fixture ground-truth text as a stand-in
//! for STT. To run it, first produce a transcript artifact with the configured
//! real STT path, then pass that path through `SB_FULL_CONVERSATION_STT_TRANSCRIPT`.
//! Without that artifact the test skips loudly instead of fabricating acoustic
//! proof from checked-in labels.

mod support;

use std::path::PathBuf;

use sb_interviewer_lib::answer::prompt::{user_message, SYSTEM_PROMPT};
use sb_interviewer_lib::config::ModelRole;
use sb_interviewer_lib::context::ContextBuilder;
use sb_interviewer_lib::conversation::state::{InterviewState, QuestionStatus};
use sb_interviewer_lib::conversation::state_request;
use sb_interviewer_lib::llm::{ChatMessage, ChatRequest, LlmClient};
use sb_interviewer_lib::retrieval::AnswerMode;
use sb_interviewer_lib::test_audio::TimelineMixer;

const FIXTURE: &str = "tests/fixtures/conversations/panel_interruption";

fn fixture_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(FIXTURE)
}

#[tokio::test]
#[ignore = "requires real STT transcript artifact plus real conversation and answer models"]
async fn fixture_transcript_from_real_stt_is_understood_and_answered() {
    if std::env::var_os("SB_FULL_CONVERSATION_INFERENCE").is_none() {
        support::skip("set SB_FULL_CONVERSATION_INFERENCE=1 to run the paid/manual inference gate");
        return;
    }

    let mixer = TimelineMixer::load(&fixture_root()).expect("fixture audio loads");
    let mixed = mixer.mix_sources().expect("fixture audio mixes");
    assert!(
        mixed
            .iter()
            .any(|source| source.samples.iter().any(|sample| sample.abs() > 0.001)),
        "fixture audio must contain non-silent samples"
    );

    let Some(transcript) = real_stt_transcript() else {
        support::skip(
            "set SB_FULL_CONVERSATION_STT_TRANSCRIPT to a transcript produced by the configured real STT path",
        );
        return;
    };
    let Some(secrets) = support::secrets() else {
        support::skip("configure provider secrets before running the real inference gate");
        return;
    };

    let config = support::config();
    let state = LlmClient::new()
        .complete::<InterviewState>(&config, &secrets, &state_request(&transcript))
        .await
        .expect("conversation model should parse the STT transcript")
        .value;

    assert!(
        state.interviewer_count >= 2,
        "panel fixture should preserve at least two interviewers"
    );
    assert_eq!(state.question_status, QuestionStatus::Complete);
    let question = state
        .active_question
        .clone()
        .expect("the final interviewer question should be active");
    let question_lower = question.to_lowercase();
    assert!(
        question_lower.contains("trade-off")
            || question_lower.contains("tradeoff")
            || question_lower.contains("retrieval")
            || question_lower.contains("regression"),
        "the active question should be the final technical question: {question:?}"
    );

    let package = ContextBuilder::new(question, AnswerMode::ModelOnly, 2_400)
        .with_asker(state.current_speaker.as_deref())
        .build();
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

    let answer = LlmClient::new()
        .complete_message(&config, &secrets, &request)
        .await
        .expect("answer model should answer the final panel question")
        .value
        .get("content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();

    assert!(
        answer.chars().count() > 40,
        "answer must be substantive, not a stub: {answer:?}"
    );
}

fn real_stt_transcript() -> Option<String> {
    let path = std::env::var_os("SB_FULL_CONVERSATION_STT_TRANSCRIPT")?;
    let path = PathBuf::from(path);
    let transcript = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "could not read SB_FULL_CONVERSATION_STT_TRANSCRIPT at {}: {error}",
            path.display()
        )
    });
    (!transcript.trim().is_empty()).then_some(transcript)
}
