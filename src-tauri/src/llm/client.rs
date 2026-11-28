//! The chat-completions client.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::{AppConfig, ModelRole, ModelRoleConfig, Provider};
use crate::error::{AppError, Result};
use crate::llm::breaker::Breakers;
use crate::llm::reliability::{self, Failure, FailureKind};
use crate::privacy::{Inspector, Outbound, Outcome, Provenance};
use crate::secrets::SecretStore;

/// Attempts per candidate model before moving to the next one.
///
/// One retry, because the failure this covers is a model returning malformed
/// JSON, which a second sample usually fixes. More than that and we are just
/// spending interview seconds.
const ATTEMPTS_PER_MODEL: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::System,
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            content: content.into(),
        }
    }
}

/// One request, expressed in terms of a capability rather than a model.
#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub role: ModelRole,
    pub messages: Vec<ChatMessage>,
    /// Exact Chat Completions messages for provider-neutral tool continuations
    /// (assistant `tool_calls` and matching `tool` results). When present these
    /// replace `messages` on the wire.
    pub wire_messages: Option<Vec<Value>>,
    /// A JSON schema the reply must satisfy. Enforced by the provider where it
    /// can be, and validated locally either way.
    pub schema: Option<JsonSchema>,
    /// Tool definitions offered to the model. Empty means "answer directly".
    pub tools: Vec<Value>,
    /// A multimodal user message, as an array of content parts.
    ///
    /// Vision requests carry an image alongside their text, which the plain
    /// string `content` field cannot express.
    pub multimodal_user_content: Option<Value>,
    pub max_output_tokens: Option<u32>,
    pub temperature: Option<f32>,
    /// What of this machine the request carries, for the outbound inspector.
    ///
    /// Set by whoever assembled the context, because they are the only ones who
    /// know. A request that leaves this empty is asserting it took nothing
    /// local, and the inspector reports exactly that.
    pub provenance: Provenance,
    /// Optional authority that owns the final validation and HTTP dispatch
    /// initiation for requests carrying revocable local tool artifacts.
    pub dispatch_authority: Option<Arc<dyn OutboundDispatchAuthority>>,
}

#[async_trait]
pub trait OutboundDispatchAuthority: std::fmt::Debug + Send + Sync {
    async fn send(
        &self,
        request: reqwest::RequestBuilder,
    ) -> std::result::Result<reqwest::Response, Failure>;
}

impl ChatRequest {
    pub fn new(role: ModelRole, messages: Vec<ChatMessage>) -> Self {
        Self {
            role,
            messages,
            wire_messages: None,
            schema: None,
            tools: Vec::new(),
            multimodal_user_content: None,
            max_output_tokens: None,
            temperature: None,
            provenance: Provenance::default(),
            dispatch_authority: None,
        }
    }

    /// Declare what local context this request carries.
    #[must_use]
    pub fn with_provenance(mut self, provenance: Provenance) -> Self {
        self.provenance = provenance;
        self
    }

    /// Characters of prompt, so the inspector can show a request's size without
    /// storing the request.
    pub fn prompt_chars(&self) -> usize {
        if let Some(messages) = self.wire_messages.as_ref() {
            return serde_json::to_string(messages)
                .unwrap_or_default()
                .chars()
                .count();
        }
        self.messages
            .iter()
            .map(|message| message.content.chars().count())
            .sum::<usize>()
            + self
                .multimodal_user_content
                .as_ref()
                .map_or(0, |content| content.to_string().chars().count())
    }

    #[must_use]
    pub fn with_wire_messages(mut self, messages: Vec<Value>) -> Self {
        self.wire_messages = Some(messages);
        self
    }

    #[must_use]
    pub fn with_dispatch_authority(
        mut self,
        authority: Arc<dyn OutboundDispatchAuthority>,
    ) -> Self {
        self.dispatch_authority = Some(authority);
        self
    }

    #[must_use]
    pub fn with_schema(mut self, schema: JsonSchema) -> Self {
        self.schema = Some(schema);
        self
    }

    #[must_use]
    pub fn with_max_output_tokens(mut self, tokens: u32) -> Self {
        self.max_output_tokens = Some(tokens);
        self
    }

    #[must_use]
    pub fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }
}

#[derive(Debug, Clone)]
pub struct JsonSchema {
    pub name: String,
    pub schema: Value,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LlmUsage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
}

/// What came back, plus which model actually produced it.
#[derive(Debug, Clone)]
pub struct ChatOutcome<T> {
    pub value: T,
    pub provider: Provider,
    pub model: String,
    pub latency_ms: u64,
    pub usage: LlmUsage,
    /// True when the primary model failed and a fallback answered.
    pub used_fallback: bool,
}

#[derive(Debug, Clone)]
pub struct LlmClient {
    http: reqwest::Client,
    /// Every request through this client gets a line here.
    inspector: Arc<Inspector>,
    /// Per-model breakers, so a model that is plainly down stops costing a
    /// timeout on every request.
    breakers: Arc<Breakers>,
}

impl Default for LlmClient {
    fn default() -> Self {
        Self::new()
    }
}

impl LlmClient {
    pub fn new() -> Self {
        Self::with_inspector(Arc::new(Inspector::new()))
    }

    /// Share an inspector with the streaming answer engine, so the diagnostics
    /// are one list rather than two halves of one.
    pub fn with_inspector(inspector: Arc<Inspector>) -> Self {
        Self {
            http: reqwest::Client::builder()
                // Connections are reused across a session; an interview makes a
                // lot of small requests to the same host.
                .pool_idle_timeout(Duration::from_secs(90))
                .build()
                .unwrap_or_default(),
            inspector,
            breakers: Arc::new(Breakers::new()),
        }
    }

    pub fn inspector(&self) -> &Arc<Inspector> {
        &self.inspector
    }

    pub fn breakers(&self) -> &Arc<Breakers> {
        &self.breakers
    }

    /// The shared HTTP client, for probes that are not model requests.
    ///
    /// Lent rather than rebuilt so a local-server status poll reuses the same
    /// connection pool and timeouts as everything else. It is deliberately not
    /// a route to sending a completion: callers that want one go through
    /// `complete`, which is where provenance and the inspector live.
    pub const fn http(&self) -> &reqwest::Client {
        &self.http
    }

    /// Note a request going out, if the inspector is switched on.
    ///
    /// Returns the record id, or `None` when inspection is off — in which case
    /// nothing about the request is retained at all.
    fn note(
        &self,
        config: &AppConfig,
        secrets: &SecretStore,
        request: &ChatRequest,
        provider: Provider,
        model: &str,
        used_fallback: bool,
    ) -> Option<u64> {
        if !config.privacy.outbound_inspector {
            return None;
        }

        // The payload is interview content and private notes. It is kept only
        // when someone deliberately asked for it, and redacted either way.
        let payload = config.privacy.log_outbound_payloads.then(|| {
            let joined = request.wire_messages.as_ref().map_or_else(
                || {
                    request
                        .messages
                        .iter()
                        .map(|message| message.content.as_str())
                        .collect::<Vec<_>>()
                        .join("\n---\n")
                },
                |messages| serde_json::to_string(messages).unwrap_or_default(),
            );
            crate::privacy::redact(secrets, config.privacy.redact_secrets, &joined)
        });

        Some(
            self.inspector.record(Outbound {
                role: request.role,
                provider,
                model: model.to_owned(),
                used_fallback,
                provenance: request.provenance.clone(),
                messages: request
                    .wire_messages
                    .as_ref()
                    .map_or(request.messages.len(), Vec::len),
                prompt_chars: request.prompt_chars(),
                payload,
            }),
        )
    }

    /// Close out an inspector record, if one was opened.
    fn note_outcome(&self, id: Option<u64>, outcome: Outcome) {
        if let Some(id) = id {
            self.inspector.complete(id, outcome);
        }
    }

    /// Run a request and parse the reply into `T`.
    ///
    /// Tries the role's model, then its fallback, then the global `fallback`
    /// role. Each is given [`ATTEMPTS_PER_MODEL`] tries. If all of them fail the
    /// error explains what was tried — the caller must not substitute anything.
    pub async fn complete<T: DeserializeOwned>(
        &self,
        config: &AppConfig,
        secrets: &SecretStore,
        request: &ChatRequest,
    ) -> Result<ChatOutcome<T>> {
        self.run(config, secrets, request, parse_structured::<T>)
            .await
    }

    /// Try each candidate model in turn, retrying where retrying can help.
    ///
    /// `parse` runs on the raw body. Its failures are [`FailureKind::Malformed`]
    /// — the model's fault rather than the provider's — which is why parsing
    /// happens inside the retry loop rather than after it.
    async fn run<T>(
        &self,
        config: &AppConfig,
        secrets: &SecretStore,
        request: &ChatRequest,
        parse: impl Fn(&str) -> std::result::Result<(T, LlmUsage), Failure>,
    ) -> Result<ChatOutcome<T>> {
        let candidates = candidates(config, request.role)?;
        let mut failures = Vec::new();

        for (index, (provider, model, timeout_ms)) in candidates.iter().enumerate() {
            if !secrets.is_configured(*provider) {
                failures.push(format!("{provider}/{model}: no credential configured"));
                continue;
            }
            if !self.breakers.allows(*provider, model) {
                // Recently and repeatedly failing. Spending this request's
                // timeout rediscovering that would delay a fallback that works.
                tracing::info!(target: "llm", %provider, %model, "skipping: circuit open");
                failures.push(format!("{provider}/{model}: circuit open"));
                continue;
            }

            for attempt in 1..=ATTEMPTS_PER_MODEL {
                let began = Instant::now();
                let noted = self.note(config, secrets, request, *provider, model, index > 0);

                let outcome = match self
                    .send(secrets, request, *provider, model, *timeout_ms)
                    .await
                {
                    Ok(body) => parse(&body),
                    Err(failure) => Err(failure),
                };

                match outcome {
                    Ok((value, usage)) => {
                        let latency_ms = began.elapsed().as_millis() as u64;
                        self.breakers.record_success(*provider, model);
                        self.note_outcome(
                            noted,
                            Outcome::Succeeded {
                                latency_ms,
                                prompt_tokens: Some(usage.prompt_tokens),
                                completion_tokens: Some(usage.completion_tokens),
                            },
                        );

                        // Every completed call, not only the failures. Without
                        // this the only model traffic in the log was what went
                        // wrong, so "how many requests is this making and how
                        // long is each one taking" had no answer at all.
                        // Counts and timings; never the prompt or the reply.
                        tracing::info!(
                            target: "llm",
                            role = request.role.as_str(),
                            %provider,
                            model = %model,
                            latency_ms,
                            prompt_tokens = usage.prompt_tokens,
                            completion_tokens = usage.completion_tokens,
                            fallback = index > 0,
                            "chat completion"
                        );

                        return Ok(ChatOutcome {
                            value,
                            provider: *provider,
                            model: model.clone(),
                            latency_ms,
                            usage,
                            used_fallback: index > 0,
                        });
                    }
                    Err(failure) => {
                        self.note_outcome(
                            noted,
                            Outcome::Failed {
                                latency_ms: began.elapsed().as_millis() as u64,
                                error: failure.to_string(),
                            },
                        );

                        // Only failures that say something about the model
                        // count; a rejected request would fail everywhere, and
                        // holding it against this model would take a working
                        // one off the table.
                        if failure.kind.counts_against_the_model() {
                            self.breakers.record_failure(*provider, model);
                        }

                        tracing::warn!(
                            target: "llm",
                            role = request.role.as_str(),
                            %provider,
                            %model,
                            attempt,
                            kind = failure.kind.as_str(),
                            error = %failure.message,
                            "chat completion failed"
                        );
                        failures.push(format!("{provider}/{model} attempt {attempt}: {failure}"));

                        match reliability::wait_before_retry(&failure, attempt, ATTEMPTS_PER_MODEL)
                        {
                            Some(wait) => tokio::time::sleep(wait).await,
                            // Nothing more to gain here; the next candidate is
                            // a better use of the time.
                            None => break,
                        }
                    }
                }
            }
        }

        // Every real model failed. The caller gets an error; nothing invents a
        // reply on their behalf.
        Err(AppError::internal(format!(
            "every model configured for `{}` failed: {}",
            request.role,
            failures.join("; ")
        )))
    }

    /// Run a request and return the assistant message itself.
    ///
    /// Tool-calling replies carry `tool_calls` and a null `content`, so there
    /// is nothing to parse into a `T`. The caller inspects the message.
    pub async fn complete_message(
        &self,
        config: &AppConfig,
        secrets: &SecretStore,
        request: &ChatRequest,
    ) -> Result<ChatOutcome<Value>> {
        self.run(config, secrets, request, parse_message).await
    }

    /// One HTTP round trip, returning the raw body.
    async fn send(
        &self,
        secrets: &SecretStore,
        request: &ChatRequest,
        provider: Provider,
        model: &str,
        timeout_ms: u64,
    ) -> std::result::Result<String, Failure> {
        let url = format!(
            "{}/chat/completions",
            secrets.base_url(provider).trim_end_matches('/')
        );
        let body = build_body(request, model);

        let key = secrets
            .api_key(provider)
            .map_err(|error| Failure::new(FailureKind::Auth, error.to_string()))?;

        let mut builder = self.http.post(&url).bearer_auth(key).json(&body);

        if timeout_ms > 0 {
            builder = builder.timeout(Duration::from_millis(timeout_ms));
        }
        if provider == Provider::OpenRouter {
            // Attribution headers; OpenRouter grants better rate limits with them.
            builder = builder
                .header(
                    "HTTP-Referer",
                    "https://localhost/secondbrain-ai-interviewer",
                )
                .header("X-Title", "JBWhisper");
        }

        let response = if let Some(authority) = request.dispatch_authority.as_ref() {
            authority.send(builder).await?
        } else {
            builder
                .send()
                .await
                .map_err(|error| Failure::transport(&error))?
        };

        let status = response.status();
        // Read the header before the body consumes the response.
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(reliability::parse_retry_after);

        let text = response
            .text()
            .await
            .map_err(|error| Failure::transport(&error))?;

        if !status.is_success() {
            // The provider's own message is far more useful than a status code.
            let message = format!(
                "{status}: {}",
                extract_error(&text).unwrap_or_else(|| truncate(&text, 300))
            );
            return Err(
                Failure::from_status(status.as_u16(), message).with_retry_after(retry_after)
            );
        }

        Ok(text)
    }
}

/// Pull a schema-shaped value out of a reply.
///
/// Every failure here is [`FailureKind::Malformed`]: the provider did its job
/// and the model did not, so another sample is worth a try and the model's
/// breaker should not move.
fn parse_structured<T: DeserializeOwned>(
    body: &str,
) -> std::result::Result<(T, LlmUsage), Failure> {
    let (content, usage) = extract_content(body)
        .map_err(|error| Failure::new(FailureKind::Malformed, error.to_string()))?;
    let value = parse_content::<T>(&content)
        .map_err(|error| Failure::new(FailureKind::Malformed, error.to_string()))?;

    Ok((value, usage))
}

/// Pull the assistant message itself out of a reply.
///
/// Tool-calling replies carry `tool_calls` and a null `content`, so there is
/// nothing to parse into a `T`.
fn parse_message(body: &str) -> std::result::Result<(Value, LlmUsage), Failure> {
    let value: Value = serde_json::from_str(body).map_err(|error| {
        Failure::new(
            FailureKind::Malformed,
            format!("reply was not JSON: {error}"),
        )
    })?;

    let message = value
        .get("choices")
        .and_then(|choices| choices.get(0))
        .and_then(|choice| choice.get("message"))
        .cloned()
        .ok_or_else(|| Failure::new(FailureKind::Malformed, "reply had no assistant message"))?;

    Ok((message, usage_of(&value)))
}

/// Candidate models for a role: its own, its fallback, then the global fallback.
fn candidates(config: &AppConfig, role: ModelRole) -> Result<Vec<(Provider, String, u64)>> {
    let resolved = config.models.resolve(role)?;
    let mut candidates = vec![(
        resolved.provider,
        resolved.model.clone(),
        resolved.timeout_ms,
    )];

    if let Some((provider, model)) = resolved.fallback() {
        candidates.push((provider, model.to_owned(), resolved.timeout_ms));
    }

    // The global fallback is a different role, so it may point somewhere else
    // entirely — that is the point of having it.
    if role != ModelRole::Fallback {
        if let Ok(global) = config.models.resolve(ModelRole::Fallback) {
            push_unique(&mut candidates, global);
        }
    }

    Ok(candidates)
}

fn push_unique(candidates: &mut Vec<(Provider, String, u64)>, config: &ModelRoleConfig) {
    let already = candidates
        .iter()
        .any(|(provider, model, _)| *provider == config.provider && model == &config.model);
    if !already {
        candidates.push((config.provider, config.model.clone(), config.timeout_ms));
    }
}

fn build_body(request: &ChatRequest, model: &str) -> Value {
    // A multimodal request appends the image message; the typed `messages`
    // carry only the system instruction in that case.
    let messages = request.wire_messages.clone().map_or_else(
        || {
            request.multimodal_user_content.as_ref().map_or_else(
                || json!(request.messages),
                |content| {
                    let mut messages =
                        serde_json::to_value(&request.messages).unwrap_or_else(|_| json!([]));
                    if let Some(array) = messages.as_array_mut() {
                        array.push(json!({ "role": "user", "content": content }));
                    }
                    messages
                },
            )
        },
        Value::Array,
    );

    let mut body = json!({
        "model": model,
        "messages": messages,
    });

    if let Some(schema) = &request.schema {
        body["response_format"] = json!({
            "type": "json_schema",
            "json_schema": {
                "name": schema.name,
                // Strict mode makes the provider enforce the shape rather than
                // merely suggesting it.
                "strict": true,
                "schema": schema.schema,
            }
        });
    }
    if !request.tools.is_empty() {
        body["tools"] = json!(request.tools);
        body["tool_choice"] = json!("auto");
    }
    if let Some(tokens) = request.max_output_tokens {
        body["max_completion_tokens"] = json!(tokens);
    }
    // Dropped rather than sent, for models that accept only their default.
    // Every structured role here asks for `temperature: 0` because it wants
    // the same reading of the same transcript twice; a model that refuses the
    // parameter would otherwise reject every one of those requests outright.
    if let Some(temperature) = request.temperature.filter(|_| supports_temperature(model)) {
        body["temperature"] = json!(temperature);
    }
    if let Some(effort) = fastest_reasoning(model) {
        body["reasoning_effort"] = json!(effort);
    }

    body
}

/// Whether this model accepts a caller-chosen sampling temperature.
///
/// A transport-level quirk, which is why it lives here rather than in the
/// roles: the GPT-5 family supports only the default, and answers
/// `Unsupported value: 'temperature' does not support 0 with this model`.
/// Matching on the family covers the provider-prefixed names too
/// (`openai/gpt-5-mini`), which is how the fallback route spells them.
fn supports_temperature(model: &str) -> bool {
    !is_reasoning_model(model)
}

/// Whether this model thinks before it answers.
fn is_reasoning_model(model: &str) -> bool {
    model.contains("gpt-5")
}

/// The least thinking this model will agree to do, or `None` if it does not
/// think before answering.
///
/// Least, everywhere, because the measurement is the argument. On the
/// structured reading this application makes many times a minute:
///
/// ```text
/// gpt-4.1-mini                    1219ms   2001ms
/// gpt-5-mini  reasoning=minimal   1415ms   1521ms
/// gpt-5-mini  no reasoning field  9363ms
/// ```
///
/// Left to its default a reasoning model spends four to six seconds thinking
/// about a sentence somebody is waiting to have answered — slower than the
/// model it replaces, which defeats the point of moving.
///
/// The name of the floor changed between families and the two do not overlap,
/// so sending the wrong one is a 400 rather than a slower answer:
///
/// ```text
/// gpt-5-mini    'none' unsupported; supported: minimal, low, medium, high
/// gpt-5.4-mini  'minimal' unsupported; supported: none, low, medium, high, xhigh
/// ```
///
/// Verified against the live model list: every dotted `gpt-5.N` takes `none`,
/// and the undotted `gpt-5` family takes `minimal`.
fn fastest_reasoning(model: &str) -> Option<&'static str> {
    if !is_reasoning_model(model) {
        return None;
    }
    Some(if dotted_gpt5_family(model) {
        "none"
    } else {
        "minimal"
    })
}

/// Whether the model is a `gpt-5.N` rather than a plain `gpt-5`.
///
/// Provider-prefixed names (`openai/gpt-5.4-mini`) are spelled that way on the
/// fallback route, so this looks for the family anywhere in the name.
fn dotted_gpt5_family(model: &str) -> bool {
    model
        .split_once("gpt-5")
        .is_some_and(|(_, rest)| rest.starts_with('.'))
}

/// Pull the assistant message and token usage out of a chat completion.
fn extract_content(body: &str) -> Result<(String, LlmUsage)> {
    let value: Value = serde_json::from_str(body)
        .map_err(|error| AppError::internal(format!("reply was not JSON: {error}")))?;

    let content = value
        .get("choices")
        .and_then(|choices| choices.get(0))
        .and_then(|choice| choice.get("message"))
        .and_then(|message| message.get("content"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            AppError::internal(format!(
                "reply had no assistant content: {}",
                truncate(body, 300)
            ))
        })?
        .to_owned();

    Ok((content, usage_of(&value)))
}

/// Token usage, when the provider reported any.
fn usage_of(value: &Value) -> LlmUsage {
    value
        .get("usage")
        .map_or_else(LlmUsage::default, |usage| LlmUsage {
            prompt_tokens: usage
                .get("prompt_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32,
            completion_tokens: usage
                .get("completion_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32,
        })
}

/// Parse the model's text into `T`.
///
/// Tolerates a fenced code block, because models wrap JSON in one often enough
/// to be worth handling and stripping a fence invents nothing.
fn parse_content<T: DeserializeOwned>(content: &str) -> Result<T> {
    let cleaned = strip_code_fence(content.trim());

    serde_json::from_str::<T>(cleaned).map_err(|error| {
        AppError::internal(format!(
            "reply did not match the schema: {error}; content was {}",
            truncate(cleaned, 300)
        ))
    })
}

fn strip_code_fence(content: &str) -> &str {
    let Some(rest) = content.strip_prefix("```") else {
        return content;
    };
    // Drop an optional language tag on the opening fence.
    let rest = rest.split_once('\n').map_or(rest, |(_, body)| body);
    rest.strip_suffix("```").unwrap_or(rest).trim()
}

/// The human-readable message from a provider error body, if there is one.
fn extract_error(body: &str) -> Option<String> {
    let value: Value = serde_json::from_str(body).ok()?;
    value
        .get("error")
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[derive(Debug, Deserialize, PartialEq)]
    struct Shape {
        answer: String,
        confident: bool,
    }

    #[test]
    fn a_role_tries_its_model_then_its_fallback_then_the_global_fallback() {
        let config = AppConfig::default();
        let candidates = candidates(&config, ModelRole::InterviewAnswer).expect("resolves");

        assert!(candidates.len() >= 2, "at least a primary and a fallback");
        let primary = config
            .models
            .resolve(ModelRole::InterviewAnswer)
            .expect("resolves");
        assert_eq!(candidates[0].0, primary.provider);
        assert_eq!(candidates[0].1, primary.model);
    }

    #[test]
    fn the_global_fallback_is_not_listed_twice() {
        let config = AppConfig::default();
        let candidates = candidates(&config, ModelRole::Fallback).expect("resolves");

        let mut seen = candidates
            .iter()
            .map(|(provider, model, _)| format!("{provider}/{model}"))
            .collect::<Vec<_>>();
        seen.sort();
        let count = seen.len();
        seen.dedup();
        assert_eq!(seen.len(), count, "no duplicate candidates");
    }

    #[test]
    fn a_schema_request_asks_the_provider_to_enforce_it() {
        let request = ChatRequest::new(
            ModelRole::ConversationIntelligence,
            vec![ChatMessage::user("hello")],
        )
        .with_schema(JsonSchema {
            name: "interview_state".into(),
            schema: json!({ "type": "object" }),
        });

        let body = build_body(&request, "some-model");
        assert_eq!(body["response_format"]["type"], "json_schema");
        assert_eq!(body["response_format"]["json_schema"]["strict"], true);
        assert_eq!(
            body["response_format"]["json_schema"]["name"],
            "interview_state"
        );
    }

    #[test]
    fn a_request_without_a_schema_does_not_constrain_the_reply() {
        let request = ChatRequest::new(ModelRole::InterviewAnswer, vec![ChatMessage::user("hi")]);
        let body = build_body(&request, "some-model");
        assert!(body.get("response_format").is_none());
    }

    #[test]
    fn content_and_usage_come_out_of_a_normal_completion() {
        let body = r#"{
            "choices": [{ "message": { "content": "{\"answer\":\"yes\",\"confident\":true}" } }],
            "usage": { "prompt_tokens": 120, "completion_tokens": 8 }
        }"#;

        let (content, usage) = extract_content(body).expect("extracted");
        assert_eq!(usage.prompt_tokens, 120);
        assert_eq!(usage.completion_tokens, 8);

        let shape: Shape = parse_content(&content).expect("parsed");
        assert_eq!(
            shape,
            Shape {
                answer: "yes".into(),
                confident: true
            }
        );
    }

    #[test]
    fn a_fenced_reply_is_still_parsed() {
        let fenced = "```json\n{\"answer\":\"yes\",\"confident\":false}\n```";
        let shape: Shape = parse_content(fenced).expect("parsed");
        assert_eq!(shape.answer, "yes");
        assert!(!shape.confident);
    }

    #[test]
    fn a_reply_that_does_not_match_the_schema_is_an_error_not_a_default() {
        // The important property: no `Shape` is invented from a bad reply.
        let error = parse_content::<Shape>("{\"answer\": \"yes\"}").expect_err("rejected");
        assert!(error.to_string().contains("did not match the schema"));
    }

    #[test]
    fn prose_instead_of_json_is_rejected() {
        assert!(parse_content::<Shape>("I think the answer is yes.").is_err());
    }

    #[test]
    fn a_provider_error_message_is_surfaced_rather_than_the_status_code() {
        let body = r#"{"error":{"message":"model_not_found","type":"invalid_request_error"}}"#;
        assert_eq!(extract_error(body).as_deref(), Some("model_not_found"));
    }

    #[test]
    fn a_completion_with_no_choices_is_an_error() {
        assert!(extract_content(r#"{"choices":[]}"#).is_err());
        assert!(extract_content("not json").is_err());
    }

    #[test]
    fn truncation_keeps_the_start_and_marks_the_cut() {
        assert_eq!(truncate("hello", 10), "hello");
        assert_eq!(truncate("hello", 3), "hel…");
    }

    /// The two reasoning families name their floor differently and neither
    /// accepts the other's word, so this is a 400 rather than a slow answer.
    /// Verified against the live model list:
    ///
    /// ```text
    /// gpt-5-mini    'none' unsupported;    supported: minimal, low, medium, high
    /// gpt-5.4-mini  'minimal' unsupported; supported: none, low, medium, high, xhigh
    /// ```
    #[test]
    fn each_reasoning_family_is_asked_for_the_floor_it_actually_has() {
        assert_eq!(fastest_reasoning("gpt-5-mini"), Some("minimal"));
        assert_eq!(fastest_reasoning("gpt-5-nano"), Some("minimal"));
        assert_eq!(fastest_reasoning("gpt-5"), Some("minimal"));

        assert_eq!(fastest_reasoning("gpt-5.4-mini"), Some("none"));
        assert_eq!(fastest_reasoning("gpt-5.4"), Some("none"));
        assert_eq!(fastest_reasoning("gpt-5.5"), Some("none"));
        // The fallback route spells models with a provider prefix.
        assert_eq!(fastest_reasoning("openai/gpt-5.4-mini"), Some("none"));

        // A model that does not think before answering is sent no such field
        // at all, and keeps the temperature it was configured with.
        assert_eq!(fastest_reasoning("gpt-4.1"), None);
        assert_eq!(fastest_reasoning("gpt-4.1-mini"), None);
        assert!(supports_temperature("gpt-4.1"));
        assert!(!supports_temperature("gpt-5.4-mini"));
    }

    #[test]
    fn a_reasoning_model_is_never_sent_a_temperature() {
        let request = ChatRequest::new(
            ModelRole::InterviewAnswer,
            vec![ChatMessage::system("s"), ChatMessage::user("u")],
        )
        .with_temperature(0.0)
        .with_max_output_tokens(400);
        let body = build_body(&request, "gpt-5.4-mini");

        assert!(
            body.get("temperature").is_none(),
            "gpt-5 rejects the field outright: {body}"
        );
        assert_eq!(
            body.get("reasoning_effort").and_then(|v| v.as_str()),
            Some("none")
        );
        assert!(
            body.get("max_completion_tokens").is_some(),
            "reasoning models take max_completion_tokens, not max_tokens: {body}"
        );
    }
}
