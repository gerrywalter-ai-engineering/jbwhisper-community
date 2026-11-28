//! Local inference, against real local servers.
//!
//! ```text
//! cargo test --test local_inference -- --nocapture
//! ```
//!
//! Costs nothing and needs no credentials — a local runtime is the whole point
//! — so this is not `#[ignore]`d. What it does need is a server, and a machine
//! without one is the ordinary case rather than a failure: those tests announce
//! a skip loudly and pass, the same convention the credential-backed suites
//! use.
//!
//! What is worth testing here is the part that is easy to get wrong from
//! reading documentation: the response shapes. Lizard and Ollama both claim
//! OpenAI compatibility and both mean slightly different things by it, and a
//! parser written against a spec rather than against the servers is how a
//! status light says "no models" to somebody looking at seven of them.

use sb_interviewer_lib::config::Provider;
use sb_interviewer_lib::llm::local::{self, LocalState};

fn announce_skip(provider: Provider, state: LocalState) {
    eprintln!(
        "SKIPPED: {} is {state:?} at {} — start it to exercise this test",
        provider.label(),
        provider.default_base_url()
    );
}

async fn probe(provider: Provider) -> local::LocalProviderStatus {
    let http = reqwest::Client::new();
    local::probe(&http, provider, provider.default_base_url()).await
}

/// Every local provider answers the probe without panicking or hanging.
///
/// The property that matters for a status light: whatever is or is not
/// listening, a verdict comes back, quickly.
#[tokio::test]
async fn every_local_provider_produces_a_verdict() {
    for provider in Provider::ALL.iter().filter(|p| p.is_local()) {
        let status = probe(*provider).await;

        assert_eq!(status.provider, *provider);
        assert_eq!(status.label, provider.label());
        assert!(!status.message.is_empty(), "{provider} gave no message");
        assert!(
            status.latency_ms < 5_000,
            "{provider} took {}ms; a status light cannot cost that",
            status.latency_ms
        );
        // A verdict of Ready is the only one that lists models.
        if status.state != LocalState::Ready {
            assert!(
                status.models.is_empty(),
                "{provider} is {:?} and still listed models",
                status.state
            );
        }
        eprintln!(
            "{}: {:?} in {}ms — {} model(s)",
            provider.label(),
            status.state,
            status.latency_ms,
            status.models.len()
        );
    }
}

/// A running server is reported Ready, with the models it actually holds.
///
/// This is the one that catches a parser written against the wrong shape.
/// Ollama answers `{"object":"list","data":[{"id":"llama3.2:3b",...}]}` on
/// `/v1/models`; reading `name` instead of `id` there produces an empty list
/// and a status light that says "no models" beside a full model directory.
#[tokio::test]
async fn a_running_server_lists_the_models_it_holds() {
    let mut exercised = false;

    for provider in Provider::ALL.iter().filter(|p| p.is_local()) {
        let status = probe(*provider).await;
        if status.state != LocalState::Ready {
            announce_skip(*provider, status.state);
            continue;
        }
        exercised = true;

        assert!(
            !status.models.is_empty(),
            "{provider} reported Ready with no models, which Ready is defined not to mean"
        );
        assert!(status.state.is_usable());
        assert_eq!(status.message, "Connected.");
        for model in &status.models {
            assert!(!model.trim().is_empty(), "{provider} listed a blank model");
        }
        // Sorted and deduplicated, so the selector does not show one model
        // twice or in provider-dependent order.
        let mut sorted = status.models.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted, status.models);

        eprintln!("{} holds: {}", provider.label(), status.models.join(", "));
    }

    if !exercised {
        eprintln!("SKIPPED: no local runtime was reachable, so no model list was checked");
    }
}

/// Nothing listening reads as Unreachable, and says how to start it.
///
/// Probed at a port deliberately chosen to be empty, so this runs the same on
/// every machine.
#[tokio::test]
async fn a_port_with_nothing_on_it_says_how_to_start_the_server() {
    let http = reqwest::Client::new();
    // Port 1 requires privilege to bind and is not a service anybody runs.
    let status = local::probe(&http, Provider::Lizard, "http://127.0.0.1:1/v1").await;

    assert_eq!(status.state, LocalState::Unreachable);
    assert!(!status.state.is_usable());
    assert!(status.models.is_empty());
    assert!(
        status.message.contains("lizard-llm serve"),
        "an unreachable server must say how to start it, got: {}",
        status.message
    );
}

/// The probe never sends a completion.
///
/// It runs behind an indicator that polls. If it ever generated a token it
/// would burn local compute continuously, and on a shared machine that is the
/// difference between a status light and a background job.
///
/// Scoped to the probe rather than to the file. `prewarm` lives beside it and
/// *does* generate — one token, once, when a session starts — which is the
/// opposite of a poll and is the whole reason the two are separate functions.
#[test]
fn the_probe_is_metadata_only() {
    let source = include_str!("../src/llm/local.rs");
    let probe = source
        .split_once("async fn probe_inner(")
        .expect("the probe")
        .1
        .split_once(
            "
/// Ask a local model to answer one token",
        )
        .expect("the end of the probe, where the warm-up begins")
        .0;

    for generative in ["chat/completions", "\"messages\"", "max_tokens"] {
        assert!(
            !probe.contains(generative),
            "the probe mentions {generative}; a status light must not generate"
        );
    }
    // And it only ever issues GETs.
    assert!(!probe.contains(".post("));
}

/// The warm-up is not on the polling path.
///
/// It costs a model load. Called from the status poll it would fire every few
/// seconds; called from session start it fires once, which is the difference
/// between paying that cost deliberately and paying it continuously.
#[test]
fn the_warm_up_is_not_called_by_the_status_poll() {
    let ipc = include_str!("../src/ipc.rs");

    // Started with the session.
    let start = ipc
        .split_once("pub async fn start_conversation(")
        .expect("the live start")
        .1
        .split_once(
            "
async fn rollback_conversation_start(",
        )
        .expect("its end")
        .0;
    assert!(
        start.contains("prewarm_local_answer_model"),
        "the warm-up should be paid at Start, while nobody is waiting"
    );

    // And not by the thing that polls.
    let poll = ipc
        .split_once("pub async fn local_providers(")
        .expect("the status command")
        .1
        .split_once(
            "
#[tauri::command]",
        )
        .expect("its end")
        .0;
    assert!(
        !poll.contains("prewarm"),
        "the status poll must not warm a model every few seconds"
    );
}

/// A local provider always points at loopback.
///
/// The property that makes "local" mean anything. A provider the UI calls
/// local, pointed at a public host, would send interview content off the
/// machine under a label promising the opposite.
#[test]
fn local_means_loopback() {
    for provider in Provider::ALL.iter().filter(|p| p.is_local()) {
        let url = provider.default_base_url();
        assert!(
            url.starts_with("http://127.0.0.1:"),
            "{provider} defaults to {url}"
        );
        assert!(
            !provider.needs_credential(),
            "{provider} should need no key"
        );
    }
    for provider in [Provider::OpenAi, Provider::OpenRouter] {
        assert!(provider.default_base_url().starts_with("https://"));
        assert!(provider.needs_credential());
    }
}

/// Lizard is available on every tier; the other runtimes are not.
#[test]
fn only_the_other_runtimes_need_lifetime() {
    assert!(
        !Provider::Lizard.requires_lifetime(),
        "Lizard is the local engine this product ships against, on every tier"
    );
    assert!(Provider::Ollama.requires_lifetime());
    assert!(Provider::LlamaCpp.requires_lifetime());
    // Frontier providers are unchanged: pay-as-you-go is metered precisely so
    // it can reach them.
    assert!(!Provider::OpenAi.requires_lifetime());
    assert!(!Provider::OpenRouter.requires_lifetime());
}

/// A real answer, generated locally, through the application's own client.
///
/// The claim this feature makes is that every role which reaches a frontier
/// model can reach a local one instead. Probing `/v1/models` does not prove
/// that: it proves a server is listening. This sends a real request through
/// `LlmClient` — the same path, the same routing, the same reliability
/// wrapper the live interview uses — and reads the answer back.
///
/// Skips when nothing local is running, because a machine without a runtime is
/// the ordinary case and not a failure.
#[tokio::test]
async fn a_local_model_answers_through_the_applications_own_client() {
    use sb_interviewer_lib::config::{AppConfig, ModelRole, ModelRoleConfig};
    use sb_interviewer_lib::llm::{ChatMessage, ChatRequest, LlmClient};
    use sb_interviewer_lib::secrets::SecretStore;

    let Some((provider, model)) = first_ready().await else {
        eprintln!("SKIPPED: no local runtime is ready, so no completion was attempted");
        return;
    };

    // Route one role at the local server. This is exactly what the per-role
    // selector writes, so a pass here is evidence the selector produces a
    // working configuration rather than merely a stored one.
    let mut config = AppConfig::default();
    config.models.overrides.insert(
        ModelRole::InterviewAnswer,
        ModelRoleConfig {
            provider,
            model: model.clone(),
            fallback_provider: None,
            fallback_model: None,
            // Small local models on a laptop GPU are not fast. This is a test
            // budget, not the product's.
            timeout_ms: 120_000,
            supports_responses_multi_agent: false,
        },
    );

    let client = LlmClient::new();
    let request = ChatRequest::new(
        ModelRole::InterviewAnswer,
        vec![
            ChatMessage::system("Answer in one short sentence."),
            ChatMessage::user("Name one trade-off of running an LLM locally."),
        ],
    )
    .with_max_output_tokens(64);

    // No credential is configured for a local provider and none is needed —
    // the placeholder goes out instead. A default store proves that: it holds
    // no key for anything.
    let secrets = SecretStore::from_pairs([]);

    let outcome = client
        .complete_message(&config, &secrets, &request)
        .await
        .unwrap_or_else(|error| {
            panic!(
                "{} could not answer through LlmClient: {error}",
                provider.label()
            )
        });

    let text = outcome
        .value
        .get("content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();

    assert!(
        !text.trim().is_empty(),
        "{} returned an empty answer",
        provider.label()
    );
    eprintln!(
        "{} ({model}) answered: {}",
        provider.label(),
        text.trim().replace(char::is_whitespace, " ")
    );
}

/// The first local runtime that is ready, and a model it holds.
async fn first_ready() -> Option<(Provider, String)> {
    for provider in Provider::ALL.iter().filter(|p| p.is_local()) {
        let status = probe(*provider).await;
        if status.state == LocalState::Ready {
            if let Some(model) = status.models.first() {
                return Some((*provider, model.clone()));
            }
        }
    }
    None
}

// --- transcription without an OpenAI key ------------------------------------

/// The OpenRouter transcription path, against the real endpoint.
///
/// Everything this exercises was previously only unit-tested: the WAV framing,
/// the base64 request shape, the model translation and the response parsing.
/// The first live attempt failed on all utterances with "expected string,
/// received null" for the language hint — a fault no unit test could have found,
/// because the bug was in what the endpoint accepts rather than in what this
/// code believes.
///
/// Skips without a key.
#[tokio::test]
async fn openrouter_transcribes_a_real_utterance() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use sb_interviewer_lib::stt::openrouter::resolve_model;

    let Ok(key) = std::env::var("OPENROUTER_API_KEY") else {
        eprintln!("SKIPPED: OPENROUTER_API_KEY is not set");
        return;
    };

    // One second of a 440 Hz tone. Not speech — the point is that the request
    // is accepted and answered, not what the words are. A tone also costs a
    // fraction of a cent and cannot leak anything.
    let rate = 16_000u32;
    let mut pcm = Vec::with_capacity(rate as usize * 2);
    for frame in 0..rate {
        #[allow(clippy::cast_possible_truncation)]
        let sample = (12_000.0
            * (2.0 * std::f64::consts::PI * 440.0 * f64::from(frame) / f64::from(rate)).sin())
            as i16;
        pcm.extend_from_slice(&sample.to_le_bytes());
    }

    // The same framing the provider builds, reached through the same helper.
    let wav = sb_interviewer_lib::stt::openrouter::wav_from_pcm16(&pcm, rate);
    assert_eq!(&wav[0..4], b"RIFF");

    // The model the role ships with, translated the way the provider does it.
    let model = resolve_model("gpt-live-transcribe");
    assert_eq!(model, "openai/gpt-4o-transcribe");

    // Deliberately no `language` key at all. Sending it as null is what broke.
    let body = serde_json::json!({
        "model": model,
        "input_audio": { "data": STANDARD.encode(&wav), "format": "wav" },
    });

    let response = reqwest::Client::new()
        .post("https://openrouter.ai/api/v1/audio/transcriptions")
        .bearer_auth(&key)
        .json(&body)
        .send()
        .await
        .expect("OpenRouter is reachable");

    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    assert!(
        status.is_success(),
        "transcription refused ({status}): {}",
        text.chars().take(300).collect::<String>()
    );

    // The shape the provider parses.
    let parsed: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    assert!(
        parsed.get("text").is_some(),
        "no text field in {}",
        text.chars().take(200).collect::<String>()
    );
    eprintln!("openrouter {model} answered: {}", parsed["text"]);
}

/// Every model this offers is one the endpoint actually serves.
///
/// A name in the selector that fails on use is worse than a shorter list: it
/// fails one utterance at a time, mid-interview, with a message about a model
/// the person never typed.
///
/// Checked by transcribing with each rather than by looking it up. `/v1/models`
/// lists chat models and does not include the audio ones — `openai/gpt-4o-
/// transcribe` transcribes happily and is absent from it — so a catalogue
/// lookup would have failed this for a model that works. Calling the endpoint
/// is both the stronger check and the only accurate one.
///
/// Costs a fraction of a cent per model, on one second of a tone.
#[tokio::test]
async fn every_offered_transcription_model_is_real() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use sb_interviewer_lib::stt::openrouter::TRANSCRIPTION_MODELS;

    let Ok(key) = std::env::var("OPENROUTER_API_KEY") else {
        eprintln!("SKIPPED: OPENROUTER_API_KEY is not set");
        return;
    };

    let rate = 16_000u32;
    let mut pcm = Vec::with_capacity(rate as usize * 2);
    for frame in 0..rate {
        #[allow(clippy::cast_possible_truncation)]
        let sample = (12_000.0
            * (2.0 * std::f64::consts::PI * 440.0 * f64::from(frame) / f64::from(rate)).sin())
            as i16;
        pcm.extend_from_slice(&sample.to_le_bytes());
    }
    let audio = STANDARD.encode(sb_interviewer_lib::stt::openrouter::wav_from_pcm16(
        &pcm, rate,
    ));

    for model in TRANSCRIPTION_MODELS {
        let response = reqwest::Client::new()
            .post("https://openrouter.ai/api/v1/audio/transcriptions")
            .bearer_auth(&key)
            .json(&serde_json::json!({
                "model": model,
                "input_audio": { "data": audio, "format": "wav" },
            }))
            .send()
            .await
            .expect("OpenRouter is reachable");

        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        assert!(
            status.is_success(),
            "{model} is offered in the selector and the endpoint refused it ({status}): {}",
            body.chars().take(200).collect::<String>()
        );
        // The field the provider reads. A 200 carrying something else would
        // still be a silent failure at transcription time.
        let parsed: serde_json::Value = serde_json::from_str(&body).expect("JSON");
        assert!(
            parsed.get("text").is_some(),
            "{model} returned no text field"
        );
        eprintln!("{model}: ok");
    }
}
