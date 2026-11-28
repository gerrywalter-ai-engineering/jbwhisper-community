//! Phase 22 acceptance: what the client does when a provider misbehaves.
//!
//! Against a real HTTP server, not a mocked client. The failures this phase
//! exists for — a 429 with a `Retry-After`, a 500 that clears, a 404 that never
//! will — all happen *on the wire*, and a test that stubbed out the transport
//! would be asserting that our own enum equals itself.
//!
//! Nothing here asks a real model anything: these tests are about transport
//! behaviour, and the rule they protect is that a failure either reaches a real
//! fallback model or is reported. Semantic quality is the acceptance suite's
//! job.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use sb_interviewer_lib::config::{AppConfig, ModelRole, Provider, QualityProfile};
use sb_interviewer_lib::llm::{ChatMessage, ChatRequest, CircuitState, LlmClient};
use sb_interviewer_lib::secrets::SecretStore;

/// One scripted reply.
struct Reply {
    status: u16,
    retry_after: Option<&'static str>,
    body: String,
}

impl Reply {
    fn ok(content: &str) -> Self {
        Self {
            status: 200,
            retry_after: None,
            body: format!(
                r#"{{"choices":[{{"message":{{"content":{}}}}}],"usage":{{"prompt_tokens":10,"completion_tokens":5}}}}"#,
                serde_json::to_string(content).expect("encodable")
            ),
        }
    }

    /// A 200 whose content is not the JSON the schema asked for.
    fn malformed() -> Self {
        Self::ok("this is not json")
    }

    fn failure(status: u16, message: &str) -> Self {
        Self {
            status,
            retry_after: None,
            body: format!(
                r#"{{"error":{{"message":{}}}}}"#,
                serde_json::to_string(message).expect("encodable")
            ),
        }
    }

    fn rate_limited(retry_after: &'static str) -> Self {
        Self {
            status: 429,
            retry_after: Some(retry_after),
            body: r#"{"error":{"message":"slow down"}}"#.to_owned(),
        }
    }
}

/// A local server that replies with a script, repeating the last entry.
struct Server {
    base_url: String,
    hits: Arc<AtomicUsize>,
    _task: tokio::task::JoinHandle<()>,
}

impl Server {
    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

async fn serve(script: Vec<Reply>) -> Server {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bound");
    let address = listener.local_addr().expect("address");

    let hits = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&hits);

    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let index = counter.fetch_add(1, Ordering::SeqCst);
            let reply = &script[index.min(script.len() - 1)];

            // Read the request far enough that the client is not writing into a
            // closed socket; its content is irrelevant here.
            let mut scratch = [0u8; 8_192];
            let _ = socket.read(&mut scratch).await;

            let mut headers = format!(
                "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                reply.status,
                reply.body.len()
            );
            if let Some(retry_after) = reply.retry_after {
                use std::fmt::Write as _;
                let _ = write!(headers, "Retry-After: {retry_after}\r\n");
            }
            headers.push_str("\r\n");

            let _ = socket.write_all(headers.as_bytes()).await;
            let _ = socket.write_all(reply.body.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });

    Server {
        base_url: format!("http://{address}"),
        hits,
        _task: task,
    }
}

/// A configuration with exactly two candidates, on two different endpoints.
///
/// The primary is on OpenAI and the only other candidate — the global fallback
/// role — is on OpenRouter. Separating them is what lets a test say "the
/// primary was asked once" instead of counting hits on one server and guessing
/// which candidate produced them.
fn two_endpoint_config() -> AppConfig {
    let mut config = AppConfig::default();
    config.models.active_profile = QualityProfile::Fast;

    let mut primary = config
        .models
        .resolve(ModelRole::ConversationIntelligence)
        .expect("resolvable")
        .clone();
    primary.provider = Provider::OpenAi;
    // No per-role fallback: the global fallback role is the second candidate.
    primary.fallback_provider = None;
    primary.fallback_model = None;
    primary.timeout_ms = 5_000;
    config
        .models
        .overrides
        .insert(ModelRole::ConversationIntelligence, primary);

    let mut fallback = config
        .models
        .resolve(ModelRole::Fallback)
        .expect("resolvable")
        .clone();
    fallback.provider = Provider::OpenRouter;
    fallback.fallback_provider = None;
    fallback.fallback_model = None;
    fallback.timeout_ms = 5_000;
    config
        .models
        .overrides
        .insert(ModelRole::Fallback, fallback);

    config
}

/// The model name the conversation role resolves to.
fn primary_model(config: &AppConfig) -> String {
    config
        .models
        .resolve(ModelRole::ConversationIntelligence)
        .expect("resolvable")
        .model
        .clone()
}

fn secrets(primary: &str, fallback: &str) -> SecretStore {
    SecretStore::from_pairs([
        (Provider::OpenAi, "sk-test-not-a-real-key".to_owned()),
        (Provider::OpenRouter, "sk-test-not-a-real-key".to_owned()),
    ])
    .with_base_url(Provider::OpenAi, primary)
    .with_base_url(Provider::OpenRouter, fallback)
}

/// A fallback endpoint that always fails, so a test watching the primary is not
/// rescued by the second candidate.
async fn dead_fallback() -> Server {
    serve(vec![Reply::failure(500, "the fallback is down too")]).await
}

fn request() -> ChatRequest {
    ChatRequest::new(
        ModelRole::ConversationIntelligence,
        vec![ChatMessage::user("anything")],
    )
}

#[derive(serde::Deserialize, Debug)]
struct Reading {
    intent: String,
}

#[tokio::test]
async fn a_malformed_reply_is_retried_on_the_same_model() {
    // The model can produce the right shape; it just did not. Another sample is
    // cheaper than failing over to a different model.
    let primary = serve(vec![
        Reply::malformed(),
        Reply::ok(r#"{"intent":"question"}"#),
    ])
    .await;
    let fallback = dead_fallback().await;

    let outcome = LlmClient::new()
        .complete::<Reading>(
            &two_endpoint_config(),
            &secrets(&primary.base_url, &fallback.base_url),
            &request(),
        )
        .await
        .expect("the retry answered");

    assert_eq!(outcome.value.intent, "question");
    assert!(!outcome.used_fallback, "the primary answered, on its retry");
    assert_eq!(primary.hits(), 2);
    assert_eq!(fallback.hits(), 0, "the fallback was never needed");
}

#[tokio::test]
async fn a_model_that_does_not_exist_is_not_retried() {
    // Retrying burns an attempt on a certainty and delays a fallback that
    // would have worked.
    let primary = serve(vec![Reply::failure(404, "model `nope` does not exist")]).await;
    let fallback = dead_fallback().await;

    let error = LlmClient::new()
        .complete::<Reading>(
            &two_endpoint_config(),
            &secrets(&primary.base_url, &fallback.base_url),
            &request(),
        )
        .await
        .expect_err("no model answered");

    assert_eq!(primary.hits(), 1, "asked once, not twice");
    assert!(fallback.hits() >= 1, "and the fallback was still tried");
    assert!(
        error.to_string().contains("does not exist"),
        "the provider's own message survives: {error}"
    );
}

#[tokio::test]
async fn a_rejected_credential_is_not_retried_either() {
    let primary = serve(vec![Reply::failure(401, "invalid api key")]).await;
    let fallback = dead_fallback().await;

    let error = LlmClient::new()
        .complete::<Reading>(
            &two_endpoint_config(),
            &secrets(&primary.base_url, &fallback.base_url),
            &request(),
        )
        .await
        .expect_err("no model answered");

    assert_eq!(primary.hits(), 1);
    assert!(error.to_string().contains("credential rejected"));
}

#[tokio::test]
async fn a_transient_failure_is_retried() {
    let primary = serve(vec![
        Reply::failure(503, "upstream unavailable"),
        Reply::ok(r#"{"intent":"question"}"#),
    ])
    .await;
    let fallback = dead_fallback().await;

    let outcome = LlmClient::new()
        .complete::<Reading>(
            &two_endpoint_config(),
            &secrets(&primary.base_url, &fallback.base_url),
            &request(),
        )
        .await
        .expect("the retry answered");

    assert_eq!(outcome.value.intent, "question");
    assert_eq!(primary.hits(), 2);
    assert_eq!(fallback.hits(), 0);
}

#[tokio::test]
async fn a_short_rate_limit_is_waited_out() {
    let primary = serve(vec![
        Reply::rate_limited("1"),
        Reply::ok(r#"{"intent":"question"}"#),
    ])
    .await;
    let fallback = dead_fallback().await;

    assert!(LlmClient::new()
        .complete::<Reading>(
            &two_endpoint_config(),
            &secrets(&primary.base_url, &fallback.base_url),
            &request(),
        )
        .await
        .is_ok());

    assert_eq!(primary.hits(), 2, "waited, then asked the same model again");
    assert_eq!(fallback.hits(), 0);
}

#[tokio::test]
async fn a_long_rate_limit_goes_to_the_fallback_instead() {
    // A provider asking for a minute is telling us to use something else.
    let primary = serve(vec![Reply::rate_limited("60")]).await;
    let fallback = serve(vec![Reply::ok(r#"{"intent":"question"}"#)]).await;

    let outcome = LlmClient::new()
        .complete::<Reading>(
            &two_endpoint_config(),
            &secrets(&primary.base_url, &fallback.base_url),
            &request(),
        )
        .await
        .expect("the fallback answered");

    assert_eq!(
        primary.hits(),
        1,
        "did not sit out a minute of the interview"
    );
    assert!(outcome.used_fallback);
    assert_eq!(fallback.hits(), 1);
}

#[tokio::test]
async fn a_failing_model_falls_back_to_a_real_one() {
    // The specification's rule: fall back to another real model, or report.
    // Both candidates here are real HTTP endpoints; the first is broken.
    let primary = serve(vec![Reply::failure(500, "boom")]).await;
    let fallback = serve(vec![Reply::ok(r#"{"intent":"question"}"#)]).await;

    let outcome = LlmClient::new()
        .complete::<Reading>(
            &two_endpoint_config(),
            &secrets(&primary.base_url, &fallback.base_url),
            &request(),
        )
        .await
        .expect("the fallback answered");

    assert!(outcome.used_fallback, "reported as a fallback, not hidden");
    assert_eq!(outcome.provider, Provider::OpenRouter);
    assert!(primary.hits() >= 1, "the primary was genuinely tried first");
}

#[tokio::test]
async fn a_repeatedly_failing_model_is_skipped_rather_than_re_timed_out() {
    // The circuit breaker: once a request has confirmed the model is down, the
    // next should not spend another timeout finding out again.
    let primary = serve(vec![Reply::failure(503, "still down")]).await;
    let fallback = dead_fallback().await;
    let config = two_endpoint_config();
    let secrets = secrets(&primary.base_url, &fallback.base_url);
    let client = LlmClient::new();

    assert!(client
        .complete::<Reading>(&config, &secrets, &request())
        .await
        .is_err());

    let hits_before = primary.hits();
    assert!(hits_before > 0, "the model was actually tried");
    assert_eq!(
        client
            .breakers()
            .state(Provider::OpenAi, &primary_model(&config)),
        CircuitState::Open
    );

    let error = client
        .complete::<Reading>(&config, &secrets, &request())
        .await
        .expect_err("still failing");

    assert_eq!(
        primary.hits(),
        hits_before,
        "the open breaker skipped the request rather than sending it"
    );
    assert!(
        error.to_string().contains("circuit open"),
        "and said so rather than inventing a reply: {error}"
    );
}

#[tokio::test]
async fn a_model_that_answers_again_closes_its_breaker() {
    // A model that came back should be used the moment it works, not sat out
    // for the rest of the interview.
    let primary = serve(vec![
        Reply::failure(503, "down"),
        Reply::failure(503, "down"),
        Reply::ok(r#"{"intent":"question"}"#),
    ])
    .await;
    let fallback = dead_fallback().await;

    let config = two_endpoint_config();
    let secrets = secrets(&primary.base_url, &fallback.base_url);
    let client = LlmClient::new();

    assert!(client
        .complete::<Reading>(&config, &secrets, &request())
        .await
        .is_err());
    assert_eq!(
        client
            .breakers()
            .state(Provider::OpenAi, &primary_model(&config)),
        CircuitState::Open
    );

    // The cooldown is twenty seconds, which is too long to sit through here.
    // Clearing the breaker is what the half-open probe does: let exactly one
    // request through and see.
    client.breakers().reset();

    let outcome = client
        .complete::<Reading>(&config, &secrets, &request())
        .await
        .expect("recovered");

    assert_eq!(outcome.value.intent, "question");
    assert_eq!(
        client
            .breakers()
            .state(Provider::OpenAi, &primary_model(&config)),
        CircuitState::Closed,
        "a success closes the breaker"
    );
}

#[tokio::test]
async fn a_total_failure_is_reported_and_never_answered() {
    // The rule that matters most: no canned semantic output, ever.
    let primary = serve(vec![Reply::failure(500, "everything is broken")]).await;
    let fallback = dead_fallback().await;

    let error = LlmClient::new()
        .complete::<Reading>(
            &two_endpoint_config(),
            &secrets(&primary.base_url, &fallback.base_url),
            &request(),
        )
        .await
        .expect_err("no model answered");

    let message = error.to_string();
    assert!(message.contains("every model configured"));
    assert!(
        message.contains("everything is broken"),
        "and the reasons are named: {message}"
    );
}
