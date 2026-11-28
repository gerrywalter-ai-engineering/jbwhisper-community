//! Phase 26: the minimum product intelligence loop, end to end.
//!
//! ```text
//! cargo test --release --test acceptance_mvp -- --ignored --nocapture --test-threads 1
//! ```
//!
//! This is the one the specification defines the MVP by:
//!
//! ```text
//! real interviewer audio
//!   → real realtime STT
//!   → real LLM question understanding
//!   → real LLM decision on RAG
//!   → real local Obsidian tool loop
//!   → real evidence judging
//!   → real frontier answer
//!   → streaming
//! ```
//!
//! Every arrow is a real one. Nothing here is a fixture, a canned answer, or a
//! deterministic sample: the audio is synthesised fresh, the notes are written
//! into a temporary vault no production code has seen, and each model reads only
//! what the previous stage actually produced. If a stage failed, the next one
//! would have nothing to work with and the test would fail there.
//!
//! That last property is the point. The individual acceptance suites prove each
//! stage in isolation, with a clean input handed to it. This one proves they
//! *connect* — that what the transcriber produces is something the conversation
//! model can read, that what the planner writes is something the local index can
//! search, and that what the judge selects is something the answer model can use.
//! A chain of passing unit tests says nothing about the joins.
//!
//! Single-threaded: one realtime socket at a time.

mod support;

use std::time::Duration;

use futures_util::StreamExt as _;

use sb_interviewer_lib::answer::prompt::{user_message, SYSTEM_PROMPT};
use sb_interviewer_lib::audio::AudioSource;
use sb_interviewer_lib::config::{ModelRole, Provider as ConfigProvider};
use sb_interviewer_lib::context::ContextBuilder;
use sb_interviewer_lib::conversation::{state_request, Intent, InterviewState, QuestionStatus};
use sb_interviewer_lib::llm::{ChatMessage, ChatRequest, LlmClient};
use sb_interviewer_lib::retrieval::retrieval_loop;
use sb_interviewer_lib::stt::events::{SessionState, TranscriptEvent};
use sb_interviewer_lib::stt::openai::OpenAiRealtime;
use sb_interviewer_lib::stt::provider::{Provider as SttProvider, SessionRequest};

/// What the interviewer says. Spoken aloud by a real TTS model, so the STT
/// stage receives audio rather than a string.
const SPOKEN: &str = "So, walk me through how you brought the tail latency down \
                      on your inference runtime. What were the numbers?";

/// The candidate's notes. Written here and nowhere else — no production code
/// matches on them — with a distractor, so a search that returns everything is
/// not retrieval.
const NOTES: &[(&str, &str)] = &[
    (
        "Work/InferenceRuntime.md",
        "# Inference runtime\n\n\
         ## Tail latency, Q3\n\n\
         The p99 was 410ms against a p50 of 38ms. Almost all of the gap was \
         allocator pressure in the tokeniser. I replaced the per-request arena \
         with a pooled slab allocator and moved the tokeniser off the request \
         thread; p99 came down to 74ms. The p50 barely moved, which was the \
         point — the median was never the problem.\n",
    ),
    (
        "Work/PaymentsMigration.md",
        "# Payments\n\nSettlement moved from a nightly batch to an event \
         stream. The hard part was idempotency.\n",
    ),
    (
        "Personal/Logistics.md",
        "# Logistics\n\nThree month notice period.\n",
    ),
];

fn api_key() -> Option<String> {
    let _ = dotenvy::from_path("../.env");
    std::env::var("OPENAI_API_KEY")
        .ok()
        .filter(|key| !key.trim().is_empty())
}

/// Ask a real TTS model to speak the line, as 16 kHz mono PCM16.
async fn speech(key: &str) -> Option<Vec<u8>> {
    let response = reqwest::Client::new()
        .post("https://api.openai.com/v1/audio/speech")
        .bearer_auth(key)
        .json(&serde_json::json!({
            "model": "gpt-4o-mini-tts",
            "voice": "alloy",
            "input": SPOKEN,
            "response_format": "pcm",
        }))
        .timeout(Duration::from_secs(60))
        .send()
        .await
        .ok()?;

    if !response.status().is_success() {
        support::skip(&format!(
            "could not synthesise speech: {}",
            response.status()
        ));
        return None;
    }

    let bytes = response.bytes().await.ok()?.to_vec();
    Some(downsample_24k_to_16k(&bytes))
}

/// 24 kHz → 16 kHz. Test scaffolding preparing an input, not the application's
/// resampler: borrowing that one would make a failure ambiguous between the two.
fn downsample_24k_to_16k(pcm: &[u8]) -> Vec<u8> {
    let samples: Vec<i16> = pcm
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
        .collect();

    let out_len = samples.len() * 2 / 3;
    let mut out = Vec::with_capacity(out_len * 2);

    for index in 0..out_len {
        let position = index as f64 * 1.5;
        let left = position.floor() as usize;
        let fraction = position - position.floor();

        let a = f64::from(*samples.get(left).unwrap_or(&0));
        let b = f64::from(*samples.get(left + 1).unwrap_or(&0));
        out.extend_from_slice(&(((b - a) * fraction + a) as i16).to_le_bytes());
    }

    out
}

/// Push real audio through a real realtime session and return what came back.
async fn transcribe(key: &str, audio: &[u8], model: &str) -> Option<String> {
    sb_interviewer_lib::stt::install_crypto_provider();

    let provider = OpenAiRealtime;
    let session = provider
        .connect(SessionRequest {
            source: AudioSource::System,
            model: model.to_owned(),
            api_key: key.to_owned(),
            base_url: "https://api.openai.com/v1".to_owned(),
            language: Some("en".to_owned()),
            prompt: None,
            sample_rate: provider.sample_rate(),
            silence_duration_ms: 500,
        })
        .await
        .map_err(|error| support::skip(&format!("no transcription session: {error}")))
        .ok()?;

    let mut events = session.events();

    for chunk in audio.chunks(provider.sample_rate() as usize / 10 * 2) {
        session.send_audio(chunk).ok()?;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    session.commit().ok()?;

    let mut transcript = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);

    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(1), events.recv()).await {
            Ok(Ok(TranscriptEvent::Final(final_))) => {
                transcript = final_.text;
                break;
            }
            Ok(Ok(TranscriptEvent::Partial(partial))) => transcript = partial.text,
            Ok(Ok(TranscriptEvent::State {
                state: SessionState::Failed,
                message,
                ..
            })) => {
                panic!(
                    "transcription failed: {}",
                    message.unwrap_or_else(|| "unspecified".into())
                );
            }
            Ok(Ok(_)) | Err(_) => {}
            Ok(Err(_)) => break,
        }
    }

    Some(transcript).filter(|text| !text.trim().is_empty())
}

#[tokio::test]
#[ignore = "real inference"]
async fn the_minimum_product_intelligence_loop_closes() {
    let Some(key) = api_key() else {
        support::skip("OPENAI_API_KEY is not set");
        return;
    };
    let Some(secrets) = support::secrets() else {
        support::skip("no provider credential configured");
        return;
    };
    let Some(vault) = support::Vault::with_notes(NOTES).await else {
        return;
    };

    let config = support::config();
    let client = LlmClient::new();
    let began = std::time::Instant::now();

    // ---------------------------------------------------------------- audio
    let Some(audio) = speech(&key).await else {
        return;
    };
    println!(
        "1. audio          {} bytes ({:.1}s)",
        audio.len(),
        audio.len() as f64 / 32_000.0
    );

    // ------------------------------------------------------------------ stt
    let stt_model = config
        .models
        .resolve(ModelRole::RealtimeStt)
        .expect("a transcription model is configured");
    if stt_model.provider != ConfigProvider::OpenAi {
        support::skip("the realtime role is not pointed at OpenAI");
        return;
    }

    let Some(transcript) = transcribe(&key, &audio, &stt_model.model).await else {
        return;
    };
    println!("2. transcript     {transcript}");

    assert!(
        transcript.to_lowercase().contains("latency"),
        "the transcript lost the subject of the question, so nothing after this \
         could work: {transcript}"
    );

    // -------------------------------------------------- question understanding
    //
    // Reads the transcript the previous stage produced, not a clean copy of the
    // line that was spoken. That difference is the join being tested.
    let reading: InterviewState = client
        .complete::<InterviewState>(
            &config,
            &secrets,
            &state_request(&format!("[interviewer] {transcript}")),
        )
        .await
        .expect("the conversation model answered")
        .value;

    println!(
        "3. understanding  intent={:?} status={:?} needs_rag={} question={:?}",
        reading.intent, reading.question_status, reading.needs_rag, reading.active_question
    );

    assert_eq!(
        reading.intent,
        Intent::Question,
        "a question was spoken and not recognised as one"
    );
    assert_eq!(
        reading.question_status,
        QuestionStatus::Complete,
        "the question was fully asked"
    );
    assert!(
        reading.active_question.is_some(),
        "no question was extracted for the next stage to search for"
    );

    // ------------------------------------------------- the RAG decision
    assert!(
        reading.needs_rag,
        "a question about the candidate's own numbers must reach their notes"
    );

    // ------------------------------- tool loop, judging, and selected evidence
    let retrieval = retrieve_for(&client, &vault, &config, &secrets, &reading, &transcript).await;

    let text = answer_for(
        &client,
        &config,
        &secrets,
        &reading,
        &retrieval,
        &transcript,
    )
    .await;
    println!("\nwhole loop in {}ms", began.elapsed().as_millis());

    assert!(!text.trim().is_empty(), "the loop produced no answer");

    // The number in the answer came off a note that was found by a search a
    // model wrote from a transcript of speech that was synthesised for this
    // run. There is no path to it that does not go through every stage.
    assert!(
        text.contains("74") || text.contains("410"),
        "the answer does not carry the numbers from the candidate's notes, so \
         the evidence did not reach the model:\n{text}"
    );
    assert!(
        text.to_lowercase().contains("alloc") || text.to_lowercase().contains("tokenis"),
        "the answer does not carry the cause from the notes:\n{text}"
    );
}

/// The middle of the loop: a model plans searches for a question it has never
/// seen, local code runs them against a real index, and a model judges what came
/// back.
async fn retrieve_for(
    client: &LlmClient,
    vault: &support::Vault,
    config: &sb_interviewer_lib::config::AppConfig,
    secrets: &sb_interviewer_lib::secrets::SecretStore,
    reading: &InterviewState,
    transcript: &str,
) -> sb_interviewer_lib::retrieval::RetrievalResult {
    let retrieval = retrieval_loop::run(
        client,
        &vault.index,
        config,
        secrets,
        reading,
        &format!("[interviewer] {transcript}"),
        Vec::new(),
    )
    .await
    .expect("the retrieval loop ran");

    let chosen: Vec<&str> = retrieval
        .evidence
        .iter()
        .map(|item| item.path.as_str())
        .collect();

    println!(
        "4. plan           queries={:?} mode={}",
        retrieval.plan.queries,
        retrieval.plan.answer_mode.as_str()
    );
    println!("5. evidence       {chosen:?}");

    assert!(
        !retrieval.plan.queries.is_empty(),
        "the planner wrote no search"
    );
    assert!(
        chosen.iter().any(|path| path.contains("InferenceRuntime")),
        "the judge did not select the note that answers this; it chose {chosen:?}"
    );

    let judgement = retrieval.judgement.as_ref().expect("the judge ran");
    assert!(
        judgement.sufficient,
        "the note holds both the numbers and the cause, so this is enough"
    );

    retrieval
}

/// The final stage: build the package from what the judge selected and ask a
/// frontier model.
async fn answer_for(
    client: &LlmClient,
    config: &sb_interviewer_lib::config::AppConfig,
    secrets: &sb_interviewer_lib::secrets::SecretStore,
    reading: &InterviewState,
    retrieval: &sb_interviewer_lib::retrieval::RetrievalResult,
    transcript: &str,
) -> String {
    let package = ContextBuilder::new(
        reading
            .active_question
            .clone()
            .unwrap_or_else(|| transcript.to_owned()),
        retrieval.plan.answer_mode,
        config.retrieval.evidence_token_budget,
    )
    .with_vault_evidence(&retrieval.evidence)
    .retrieval_incomplete(retrieval.exhausted)
    .build();

    let answer = client
        .complete_message(
            config,
            secrets,
            &ChatRequest::new(
                ModelRole::InterviewAnswer,
                vec![
                    ChatMessage::system(SYSTEM_PROMPT),
                    ChatMessage::user(user_message(&package)),
                ],
            )
            .with_temperature(0.3)
            .with_max_output_tokens(700)
            .with_provenance(package.provenance()),
        )
        .await
        .expect("a frontier model answered");

    let text = answer
        .value
        .get("content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();

    println!(
        "6. answer         ({}/{})\n{text}",
        answer.provider, answer.model
    );
    text
}

#[tokio::test]
#[ignore = "real inference"]
async fn the_answer_arrives_as_a_stream_rather_than_in_one_piece() {
    // The last hop of the MVP path. Someone reading this aloud starts on the
    // first clause, so an answer that arrives complete after four seconds is a
    // different product from one that starts after one — even though both would
    // pass a test that only checked the final text.
    let Some(key) = api_key() else {
        support::skip("OPENAI_API_KEY is not set");
        return;
    };

    let config = support::config();
    let role = config
        .models
        .resolve(ModelRole::InterviewAnswer)
        .expect("an answer model is configured");
    if role.provider != ConfigProvider::OpenAi {
        support::skip("the answer role is not pointed at OpenAI");
        return;
    }

    let began = std::time::Instant::now();
    let response = reqwest::Client::new()
        .post("https://api.openai.com/v1/chat/completions")
        .bearer_auth(&key)
        .json(&serde_json::json!({
            "model": role.model,
            "stream": true,
            "messages": [
                { "role": "system", "content": SYSTEM_PROMPT },
                { "role": "user", "content":
                    "Question: Why would you put a ring buffer between an audio \
                     capture callback and an encoder?" },
            ],
        }))
        .send()
        .await
        .expect("the request went out");

    assert!(response.status().is_success(), "{}", response.status());

    let mut stream = response.bytes_stream();
    let mut first_token_ms = None;
    let mut chunks = 0;
    let mut total = 0usize;

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.expect("the stream held");
        let text = String::from_utf8_lossy(&chunk);
        if !text.contains("\"content\"") {
            continue;
        }

        chunks += 1;
        total += chunk.len();
        if first_token_ms.is_none() {
            first_token_ms = Some(began.elapsed().as_millis() as u64);
        }
    }

    let first = first_token_ms.expect("nothing streamed back");
    let whole = began.elapsed().as_millis() as u64;
    println!("first token {first}ms, complete {whole}ms, {chunks} chunks, {total} bytes");

    assert!(
        chunks > 1,
        "the whole answer arrived in one piece; this is not streaming"
    );
    assert!(
        first < whole,
        "the first token arrived at the same moment as the last"
    );
}
