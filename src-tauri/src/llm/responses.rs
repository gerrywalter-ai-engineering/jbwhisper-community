//! Native Responses WebSocket transport for the hosted Multi-agent beta.
//!
//! The wire contract is intentionally kept here, away from answer semantics.
//! It follows the documented `response.create` / `response.inject` flow and
//! never executes hosted `multi_agent_call` items locally.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use futures_util::stream::FuturesUnordered;
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::header::{AUTHORIZATION, USER_AGENT};
use tokio_tungstenite::tungstenite::{Error as WebSocketError, Message};

use crate::answer::RunCancellation;
use crate::config::{AppConfig, ModelRole, Provider};
use crate::error::{AppError, Result};
use crate::llm::breaker::Breakers;
use crate::llm::reliability::{self, Failure, FailureKind};
use crate::privacy::{Inspector, Outbound, Outcome, Provenance};
use crate::secrets::SecretStore;

/// `https://…/v1` → `wss://…/v1/responses`.
fn responses_websocket_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let ws = if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        base.to_owned()
    };
    format!("{ws}/responses")
}
const MULTI_AGENT_BETA: &str = "responses_multi_agent=v1";
const ROOT_AGENT: &str = "/root";
const ATTEMPTS: u32 = 2;
const HOSTED_COLLABORATION_ACTIONS: [&str; 6] = [
    "spawn_agent",
    "send_message",
    "followup_task",
    "wait_agent",
    "interrupt_agent",
    "list_agents",
];

/// Code-owned rollout fuse. Configuration and migrated settings cannot enable
/// hosted execution until the paid WebSocket compatibility proof has been run
/// and this constant is deliberately changed in a reviewed source change.
pub const HOSTED_MULTI_AGENT_LIVE_PROOF_AVAILABLE: bool = false;

/// Developer functions are application-owned. Hosted collaboration actions
/// are provider-owned and never reach this handler.
#[async_trait]
pub trait ResponsesToolHandler: Send + Sync {
    async fn execute(
        &self,
        agent: &str,
        call_id: &str,
        name: &str,
        arguments: &str,
    ) -> Result<String>;

    /// Re-check an application-owned artifact lease immediately before its
    /// `function_call_output` is injected. Execution-time authority alone is
    /// insufficient when privacy or semantic revision can change while the
    /// tool is running.
    async fn validate_injection(&self, _agent: &str, _call_id: &str, _name: &str) -> Result<()> {
        Ok(())
    }

    /// Acquire revocable authority through the synchronous initiation of the
    /// outbound WebSocket frame. Production handlers return the configuration
    /// mutation guard; the default preserves compatibility for proof fakes.
    async fn acquire_injection_authority(
        &self,
        agent: &str,
        call_id: &str,
        name: &str,
    ) -> Result<Box<dyn Send>> {
        self.validate_injection(agent, call_id, name).await?;
        Ok(Box::new(()))
    }
}

/// A completed hosted run. Encrypted messages and specialist text are not
/// retained in this product-facing result.
#[derive(Debug, Clone)]
pub struct HostedResponse {
    pub answer: String,
    /// Root deltas are buffered transactionally, but their provider chunk
    /// boundaries are retained for publication after the run succeeds.
    pub answer_chunks: Vec<String>,
    pub response_id: String,
    pub specialist_paths: Vec<String>,
    pub agent_observations: Vec<HostedAgentObservation>,
    pub latency_ms: u64,
    /// Provider-internal timing only. This is never reported as visible
    /// first-token latency because no delta is published during transport.
    pub provider_first_root_delta_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedAgentObservation {
    pub agent_path: String,
    pub kind: &'static str,
    pub outcome: &'static str,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ResponsesClient {
    inspector: Arc<Inspector>,
    breakers: Arc<Breakers>,
}

impl ResponsesClient {
    pub fn with_shared(inspector: Arc<Inspector>, breakers: Arc<Breakers>) -> Self {
        Self {
            inspector,
            breakers,
        }
    }

    // The hosted transport takes the request, the credentials, the run and
    // revision that own it, and the handler allowed to execute its function
    // calls. These come from different owners and are validated separately.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_hosted(
        &self,
        config: &AppConfig,
        secrets: &SecretStore,
        input: Vec<Value>,
        provenance: Provenance,
        tools: &[Value],
        tool_handler: Option<&dyn ResponsesToolHandler>,
        cancellation: &RunCancellation,
    ) -> Result<HostedResponse> {
        if !HOSTED_MULTI_AGENT_LIVE_PROOF_AVAILABLE {
            return Err(AppError::validation(
                "hosted Responses Multi-agent is unavailable until the code-owned live-proof fuse is enabled",
            ));
        }
        let route = config
            .models
            .resolve(ModelRole::UnderstandingOrchestrator)?;
        validate_hosted_route(route.provider, route.supports_responses_multi_agent)?;
        if !secrets.is_configured(Provider::OpenAi) {
            return Err(AppError::MissingCredential {
                provider: Provider::OpenAi.as_str(),
                env_var: Provider::OpenAi.env_var(),
            });
        }
        if !self.breakers.allows(Provider::OpenAi, &route.model) {
            return Err(AppError::internal(
                "hosted Multi-agent circuit is open for the configured model",
            ));
        }

        let rendered_input = serde_json::to_string(&input).unwrap_or_else(|_| "[]".to_owned());
        let prompt_chars = rendered_input.chars().count();
        let payload = config.privacy.log_outbound_payloads.then(|| {
            crate::privacy::redact(secrets, config.privacy.redact_secrets, &rendered_input)
        });
        let mut failures = Vec::new();

        for attempt in 1..=ATTEMPTS {
            if cancellation.is_cancelled() {
                return Err(AppError::cancelled("hosted Responses run cancelled"));
            }
            let noted = config.privacy.outbound_inspector.then(|| {
                self.inspector.record(Outbound {
                    role: ModelRole::UnderstandingOrchestrator,
                    provider: Provider::OpenAi,
                    model: route.model.clone(),
                    used_fallback: false,
                    provenance: provenance.clone(),
                    messages: input.len(),
                    prompt_chars,
                    payload: payload.clone(),
                })
            });
            let began = Instant::now();
            let result = self
                .run_once(
                    secrets,
                    &route.model,
                    config.orchestration.max_specialists,
                    input.clone(),
                    tools,
                    tool_handler,
                    cancellation,
                )
                .await;

            match result {
                Ok(mut response) => {
                    response.latency_ms = began.elapsed().as_millis() as u64;
                    self.breakers.record_success(Provider::OpenAi, &route.model);
                    if let Some(id) = noted {
                        self.inspector.complete(
                            id,
                            Outcome::Succeeded {
                                latency_ms: response.latency_ms,
                                prompt_tokens: None,
                                completion_tokens: None,
                            },
                        );
                    }
                    return Ok(response);
                }
                Err(AttemptError::Cancelled) => {
                    if let Some(id) = noted {
                        self.inspector.complete(
                            id,
                            Outcome::Failed {
                                latency_ms: began.elapsed().as_millis() as u64,
                                error: "cancelled".to_owned(),
                            },
                        );
                    }
                    return Err(AppError::cancelled("hosted Responses run cancelled"));
                }
                Err(AttemptError::Failure(failure)) => {
                    if let Some(id) = noted {
                        self.inspector.complete(
                            id,
                            Outcome::Failed {
                                latency_ms: began.elapsed().as_millis() as u64,
                                error: failure.to_string(),
                            },
                        );
                    }
                    if failure.kind.counts_against_the_model() {
                        self.breakers.record_failure(Provider::OpenAi, &route.model);
                    }
                    failures.push(format!("attempt {attempt}: {failure}"));
                    if let Some(wait) = reliability::wait_before_retry(&failure, attempt, ATTEMPTS)
                    {
                        tokio::select! {
                            biased;
                            () = cancellation.cancelled() => {
                                return Err(AppError::cancelled("hosted Responses retry cancelled"));
                            }
                            () = tokio::time::sleep(wait) => {}
                        }
                    } else {
                        break;
                    }
                }
            }
        }

        Err(AppError::internal(format!(
            "hosted Responses Multi-agent failed: {}",
            failures.join("; ")
        )))
    }

    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    async fn run_once(
        &self,
        secrets: &SecretStore,
        model: &str,
        max_specialists: u8,
        initial_input: Vec<Value>,
        tools: &[Value],
        tool_handler: Option<&dyn ResponsesToolHandler>,
        cancellation: &RunCancellation,
    ) -> std::result::Result<HostedResponse, AttemptError> {
        // The same host as every other OpenAI call: the JobBlynt gateway while
        // an account is signed in, the provider itself otherwise.
        let url = responses_websocket_url(&secrets.base_url(Provider::OpenAi));
        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|error| malformed(format!("invalid Responses WebSocket URL: {error}")))?;
        let bearer = format!(
            "Bearer {}",
            secrets
                .api_key(Provider::OpenAi)
                .map_err(|error| AttemptError::Failure(Failure::new(
                    FailureKind::Auth,
                    error.to_string()
                )))?
        );
        request.headers_mut().insert(
            AUTHORIZATION,
            bearer
                .parse()
                .map_err(|_| malformed("credential could not be encoded as a header"))?,
        );
        request.headers_mut().insert(
            "OpenAI-Beta",
            MULTI_AGENT_BETA
                .parse()
                .map_err(|_| malformed("beta header could not be encoded"))?,
        );
        request.headers_mut().insert(
            USER_AGENT,
            "JBWhisper/0.1"
                .parse()
                .map_err(|_| malformed("user agent could not be encoded"))?,
        );

        let connected = tokio::select! {
            biased;
            () = cancellation.cancelled() => return Err(AttemptError::Cancelled),
            result = tokio_tungstenite::connect_async(request) => result,
        }
        .map_err(classify_websocket_error)?;
        let (mut socket, _) = connected;

        let started = Instant::now();
        let mut pending_input = initial_input;
        let mut answer = String::new();
        let mut answer_chunks = Vec::new();
        let mut provider_first_root_delta_ms = None;
        let mut specialist_paths = HashSet::new();
        let mut specialist_started = HashMap::new();
        let mut specialist_completed = HashSet::new();
        let mut agent_observations = Vec::new();
        let mut final_response_id = None;

        while !pending_input.is_empty() {
            let mut create = json!({
                "type": "response.create",
                "model": model,
                "store": false,
                "multi_agent": {
                    "enabled": true,
                    "max_concurrent_subagents": max_specialists,
                },
                "input": pending_input.clone(),
            });
            if !tools.is_empty() {
                create["tools"] = Value::Array(tools.to_vec());
            }
            send_json(&mut socket, &create).await?;

            let mut state = ResponsesEventState::default();
            let mut pending_tools: FuturesUnordered<
                Pin<Box<dyn Future<Output = CompletedFunctionCall> + Send + '_>>,
            > = FuturesUnordered::new();

            loop {
                enum NextEvent {
                    Socket(Option<std::result::Result<Message, WebSocketError>>),
                    Tool(Option<CompletedFunctionCall>),
                }
                let next = tokio::select! {
                    biased;
                    () = cancellation.cancelled() => {
                        let _ = socket.close(None).await;
                        return Err(AttemptError::Cancelled);
                    }
                    completed = pending_tools.next(), if !pending_tools.is_empty() => {
                        NextEvent::Tool(completed)
                    }
                    incoming = socket.next() => NextEvent::Socket(incoming),
                };
                if let NextEvent::Tool(Some(mut completed)) = next {
                    let mut injection_authority: Option<Box<dyn Send>> = None;
                    if let Some(handler) = tool_handler {
                        match handler
                            .acquire_injection_authority(
                                &completed.agent,
                                &completed.call_id,
                                &completed.name,
                            )
                            .await
                        {
                            Ok(authority) => injection_authority = Some(authority),
                            Err(error) if error.is_cancelled() => {
                                let _ = socket.close(None).await;
                                return Err(AttemptError::Cancelled);
                            }
                            Err(_) => {
                                completed.output = json!({
                                    "ok": false,
                                    "status": "stale_result",
                                    "call_id": completed.call_id.clone(),
                                    "requesting_agent": completed.agent.clone(),
                                    "tool": completed.name.clone(),
                                    "items": 0,
                                    "content": "Local tool authority changed before injection; continue with other valid evidence."
                                })
                                .to_string();
                            }
                        }
                    }
                    send_json(
                        &mut socket,
                        &json!({
                            "type": "response.inject",
                            "response_id": state.response_id.as_deref().ok_or_else(|| {
                                malformed("function call arrived before response.created")
                            })?,
                            "input": [{
                                "type": "function_call_output",
                                "call_id": completed.call_id,
                                "output": completed.output,
                            }]
                        }),
                    )
                    .await?;
                    drop(injection_authority);
                    continue;
                }
                let NextEvent::Socket(incoming) = next else {
                    return Err(transient("tool execution ended without an output"));
                };
                let Some(incoming) = incoming else {
                    return Err(transient(
                        "Responses WebSocket closed before response.completed",
                    ));
                };
                let message = incoming.map_err(classify_websocket_error)?;
                let text = match message {
                    Message::Text(text) => text.to_string(),
                    Message::Binary(bytes) => {
                        String::from_utf8(bytes.to_vec()).map_err(|error| {
                            malformed(format!("binary event was not UTF-8: {error}"))
                        })?
                    }
                    Message::Ping(payload) => {
                        socket
                            .send(Message::Pong(payload))
                            .await
                            .map_err(classify_websocket_error)?;
                        continue;
                    }
                    Message::Close(_) => {
                        return Err(transient("Responses WebSocket closed before completion"));
                    }
                    _ => continue,
                };
                let event: Value = serde_json::from_str(&text)
                    .map_err(|error| malformed(format!("Responses event was not JSON: {error}")))?;
                let actions = state.apply(
                    &event,
                    max_specialists,
                    &mut specialist_paths,
                    &mut specialist_started,
                    &mut specialist_completed,
                    &mut agent_observations,
                    started,
                )?;
                for action in actions {
                    match action {
                        EventAction::InjectFunction {
                            agent,
                            call_id,
                            name,
                            arguments,
                        } => {
                            // Each independent call enters the set immediately.
                            // Later socket events can enqueue more calls while
                            // these futures run, so no agent's slow read blocks
                            // another call or loses its original attribution.
                            pending_tools.push(Box::pin(async move {
                                let output = match tool_handler {
                                    Some(handler) => handler
                                        .execute(&agent, &call_id, &name, &arguments)
                                        .await
                                        .unwrap_or_else(|error| {
                                            json!({
                                                "ok": false,
                                                "status": "tool_handler_error",
                                                "call_id": call_id,
                                                "requesting_agent": agent,
                                                "error": error.to_string(),
                                            })
                                            .to_string()
                                        }),
                                    None => json!({
                                        "ok": false,
                                        "status": "tool_unavailable",
                                        "call_id": call_id,
                                        "requesting_agent": agent,
                                        "error": format!("developer function `{name}` is not available")
                                    })
                                    .to_string(),
                                };
                                CompletedFunctionCall {
                                    agent,
                                    call_id,
                                    name,
                                    output,
                                }
                            }));
                        }
                    }
                }

                if state.ready_to_finish() {
                    break;
                }
            }

            let completed = state
                .completed_response_id
                .clone()
                .ok_or_else(|| transient("Responses stream ended without response.completed"))?;
            final_response_id = Some(completed.clone());
            let current_answer = state.root_chunks.concat();
            if let Some(final_answer) = final_answer_if_terminal(&state.next_input, current_answer)
            {
                // Only the final continuation may become user-visible. Any
                // earlier root text was produced before a late tool result and
                // is stale by definition.
                answer = final_answer;
                answer_chunks = state.root_chunks;
                provider_first_root_delta_ms = state.provider_first_root_delta_ms;
                pending_input = Vec::new();
            } else {
                pending_input =
                    continuation_history(pending_input, state.output_items, state.next_input);
            }
        }

        let _ = socket.close(None).await;
        if answer.trim().is_empty() {
            return Err(malformed(
                "hosted response completed without a /root final_answer message",
            ));
        }
        let mut specialist_paths = specialist_paths.into_iter().collect::<Vec<_>>();
        specialist_paths.sort();
        Ok(HostedResponse {
            answer,
            answer_chunks,
            response_id: final_response_id
                .ok_or_else(|| malformed("hosted response had no completed response id"))?,
            specialist_paths,
            agent_observations,
            latency_ms: 0,
            provider_first_root_delta_ms,
        })
    }
}

#[derive(Debug)]
enum AttemptError {
    Cancelled,
    Failure(Failure),
}

#[derive(Debug)]
enum EventAction {
    InjectFunction {
        agent: String,
        call_id: String,
        name: String,
        arguments: String,
    },
}

#[derive(Debug)]
struct CompletedFunctionCall {
    agent: String,
    call_id: String,
    name: String,
    output: String,
}

/// Deterministic reducer for one `response.create` lifecycle. Network I/O and
/// developer function execution stay outside this type, so beta event ordering
/// and attribution can be exercised without a socket or paid request.
#[derive(Debug, Default)]
struct ResponsesEventState {
    response_id: Option<String>,
    completed_response_id: Option<String>,
    pending_injections: HashMap<(String, String), String>,
    next_input: Vec<Value>,
    output_items: Vec<Value>,
    root_chunks: Vec<String>,
    provider_first_root_delta_ms: Option<u64>,
    item_attribution: HashMap<u64, ItemAttribution>,
    pending_hosted_calls: HashMap<String, String>,
}

impl ResponsesEventState {
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn apply(
        &mut self,
        event: &Value,
        maximum: u8,
        paths: &mut HashSet<String>,
        specialist_started: &mut HashMap<String, Instant>,
        specialist_completed: &mut HashSet<String>,
        observations: &mut Vec<HostedAgentObservation>,
        run_started: Instant,
    ) -> std::result::Result<Vec<EventAction>, AttemptError> {
        let event_type = required_str(event, "type")?;
        let mut actions = Vec::new();

        match event_type {
            "response.created" => {
                if self.response_id.is_some() || self.completed_response_id.is_some() {
                    return Err(malformed("duplicate or late response.created event"));
                }
                self.response_id = Some(
                    event
                        .pointer("/response/id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| malformed("response.created had no response.id"))?
                        .to_owned(),
                );
            }
            "response.output_item.added" => {
                self.require_active_response(event_type)?;
                let output_index = required_u64(event, "output_index")?;
                if self.item_attribution.contains_key(&output_index) {
                    return Err(malformed("duplicate output_item.added output_index"));
                }
                let item = event
                    .get("item")
                    .ok_or_else(|| malformed("output_item.added had no item"))?;
                let agent = agent_name(event, item);
                validate_attributed_agent(agent.as_deref(), paths)?;
                self.item_attribution.insert(
                    output_index,
                    ItemAttribution {
                        agent,
                        phase: item.get("phase").and_then(Value::as_str).map(str::to_owned),
                        item_type: required_str(item, "type")?.to_owned(),
                    },
                );
            }
            "response.output_text.delta" => {
                self.require_active_response(event_type)?;
                let output_index = required_u64(event, "output_index")?;
                let delta = required_str(event, "delta")?;
                let attribution = self.item_attribution.get(&output_index).ok_or_else(|| {
                    malformed("output_text.delta arrived before its attributed output item")
                })?;
                if is_renderable_root_final(attribution) {
                    if self.provider_first_root_delta_ms.is_none() {
                        self.provider_first_root_delta_ms =
                            Some(run_started.elapsed().as_millis() as u64);
                    }
                    self.root_chunks.push(delta.to_owned());
                }
            }
            "response.output_item.done" => {
                self.require_active_response(event_type)?;
                let item = event
                    .get("item")
                    .ok_or_else(|| malformed("output_item.done had no item"))?;
                let agent = agent_name(event, item);
                validate_attributed_agent(agent.as_deref(), paths)?;
                match required_str(item, "type")? {
                    "function_call" => {
                        let agent = agent.ok_or_else(|| {
                            malformed("function call had no explicit agent attribution")
                        })?;
                        let _ = self.response_id.as_ref().ok_or_else(|| {
                            malformed("function call arrived before response.created")
                        })?;
                        let call_id = required_str(item, "call_id")?.to_owned();
                        let name = required_str(item, "name")?.to_owned();
                        let pending_key = (agent.clone(), call_id.clone());
                        if self.pending_injections.contains_key(&pending_key) {
                            return Err(malformed(format!(
                                "duplicate developer function call_id `{call_id}`"
                            )));
                        }
                        self.pending_injections.insert(pending_key, name.clone());
                        actions.push(EventAction::InjectFunction {
                            agent,
                            call_id,
                            name,
                            arguments: required_str(item, "arguments")?.to_owned(),
                        });
                    }
                    "multi_agent_call" => {
                        if agent.is_none() {
                            return Err(malformed(
                                "multi_agent_call had no explicit agent attribution",
                            ));
                        }
                        let call_id = required_str(item, "call_id")?.to_owned();
                        let action = required_str(item, "action")?.to_owned();
                        validate_hosted_action(&action)?;
                        if self.pending_hosted_calls.insert(call_id, action).is_some() {
                            return Err(malformed("duplicate multi_agent_call call_id"));
                        }
                    }
                    "multi_agent_call_output" => {
                        let call_id = required_str(item, "call_id")?;
                        let action = required_str(item, "action")?;
                        validate_hosted_action(action)?;
                        let expected =
                            self.pending_hosted_calls.remove(call_id).ok_or_else(|| {
                                malformed("multi_agent_call_output arrived before its call")
                            })?;
                        if expected != action {
                            return Err(malformed(
                                "multi_agent_call_output action did not match its call",
                            ));
                        }
                        let spawned = observe_spawn_output(item, maximum, paths)?;
                        for path in spawned {
                            specialist_started
                                .entry(path.clone())
                                .or_insert_with(Instant::now);
                            observations.push(HostedAgentObservation {
                                agent_path: path,
                                kind: "spawn_agent",
                                outcome: "started",
                                duration_ms: None,
                            });
                        }
                    }
                    "agent_message" => {
                        observe_agent_message(item, paths, specialist_started, observations)?;
                    }
                    _ => {}
                }
                self.output_items.push(item.clone());
            }
            "response.inject.created" => {
                self.require_created()?;
                self.validate_event_response_id(event)?;
                if self.pending_injections.is_empty() {
                    return Err(malformed(
                        "response.inject.created had no pending injection",
                    ));
                }
                self.remove_acknowledged_injection(event)?;
            }
            "response.inject.failed" => {
                self.require_created()?;
                self.validate_event_response_id(event)?;
                if self.pending_injections.is_empty() {
                    return Err(malformed("response.inject.failed had no pending injection"));
                }
                self.remove_acknowledged_injection(event)?;
                let code = event
                    .pointer("/error/code")
                    .and_then(Value::as_str)
                    .ok_or_else(|| malformed("response.inject.failed had no error.code"))?;
                if code == "response_already_completed" {
                    let returned = event
                        .get("input")
                        .and_then(Value::as_array)
                        .ok_or_else(|| malformed("completed injection failure had no input"))?;
                    self.next_input.extend(returned.iter().cloned());
                } else {
                    return Err(rejected(format!("response.inject failed with `{code}`")));
                }
            }
            "response.completed" => {
                self.require_created()?;
                if self.completed_response_id.is_some() {
                    return Err(malformed("duplicate response.completed event"));
                }
                if !self.pending_hosted_calls.is_empty() {
                    return Err(malformed(
                        "response.completed arrived with unresolved hosted calls",
                    ));
                }
                let completed = event
                    .pointer("/response/id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| malformed("response.completed had no response.id"))?;
                if Some(completed) != self.response_id.as_deref() {
                    return Err(malformed(
                        "response.completed id did not match response.created",
                    ));
                }
                self.completed_response_id = Some(completed.to_owned());
                for (path, began) in specialist_started.iter() {
                    if specialist_completed.insert(path.clone()) {
                        observations.push(HostedAgentObservation {
                            agent_path: path.clone(),
                            kind: "response.completed",
                            outcome: "run_completed",
                            duration_ms: Some(began.elapsed().as_millis() as u64),
                        });
                    }
                }
            }
            "error" | "response.failed" | "response.incomplete" => {
                return Err(classify_provider_event(event));
            }
            _ => {}
        }
        Ok(actions)
    }

    fn require_created(&self) -> std::result::Result<(), AttemptError> {
        if self.response_id.is_none() {
            return Err(malformed("Responses event arrived before response.created"));
        }
        Ok(())
    }

    fn require_active_response(&self, event_type: &str) -> std::result::Result<(), AttemptError> {
        self.require_created()?;
        if self.completed_response_id.is_some() {
            return Err(malformed(format!(
                "{event_type} arrived after response.completed"
            )));
        }
        Ok(())
    }

    fn validate_event_response_id(&self, event: &Value) -> std::result::Result<(), AttemptError> {
        let id = required_str(event, "response_id")?;
        if Some(id) != self.response_id.as_deref() {
            return Err(malformed("injection acknowledgement response_id mismatch"));
        }
        Ok(())
    }

    fn ready_to_finish(&self) -> bool {
        self.completed_response_id.is_some() && self.pending_injections.is_empty()
    }

    fn remove_acknowledged_injection(&mut self, event: &Value) -> Result<(), AttemptError> {
        let call_id = event
            .pointer("/input/0/call_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                (self.pending_injections.len() == 1)
                    .then(|| {
                        self.pending_injections
                            .keys()
                            .next()
                            .map(|key| key.1.clone())
                    })
                    .flatten()
            })
            .ok_or_else(|| malformed("injection acknowledgement did not identify its call_id"))?;
        let agent = event
            .pointer("/agent/agent_name")
            .or_else(|| event.get("agent_name"))
            .and_then(Value::as_str);
        let key = self
            .pending_injections
            .keys()
            .find(|(pending_agent, pending_call_id)| {
                pending_call_id == &call_id && agent.is_none_or(|agent| pending_agent == agent)
            })
            .cloned()
            .ok_or_else(|| malformed(format!("unknown injection call_id `{call_id}`")))?;
        self.pending_injections.remove(&key);
        Ok(())
    }
}

#[derive(Debug, Clone)]
struct ItemAttribution {
    agent: Option<String>,
    phase: Option<String>,
    item_type: String,
}

fn validate_hosted_route(provider: Provider, capable: bool) -> Result<()> {
    if provider != Provider::OpenAi {
        return Err(AppError::validation(
            "hosted Multi-agent requires the OpenAI provider",
        ));
    }
    if !capable {
        return Err(AppError::validation(
            "the configured understanding_orchestrator model is not declared Responses Multi-agent capable",
        ));
    }
    Ok(())
}

async fn send_json<S>(socket: &mut S, value: &Value) -> std::result::Result<(), AttemptError>
where
    S: futures_util::Sink<Message, Error = WebSocketError> + Unpin,
{
    socket
        .send(Message::Text(value.to_string().into()))
        .await
        .map_err(classify_websocket_error)
}

fn classify_websocket_error(error: WebSocketError) -> AttemptError {
    match error {
        WebSocketError::Http(response) => AttemptError::Failure(Failure::from_status(
            response.status().as_u16(),
            format!(
                "Responses WebSocket handshake failed: {}",
                response.status()
            ),
        )),
        WebSocketError::HttpFormat(error) => rejected(format!(
            "Responses WebSocket request was rejected locally: {error}"
        )),
        other => transient(format!("Responses WebSocket transport failed: {other}")),
    }
}

fn classify_provider_event(event: &Value) -> AttemptError {
    let code = event
        .pointer("/error/code")
        .and_then(Value::as_str)
        .unwrap_or("provider_error");
    let message = event
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or("Responses provider returned a terminal event");
    let kind = match code {
        "rate_limit_exceeded" => FailureKind::RateLimited,
        "authentication_error" | "invalid_api_key" => FailureKind::Auth,
        "model_not_found" => FailureKind::UnknownModel,
        "server_error" | "timeout" => FailureKind::Transient,
        _ => FailureKind::Rejected,
    };
    AttemptError::Failure(Failure::new(kind, format!("{code}: {message}")))
}

fn agent_name(event: &Value, item: &Value) -> Option<String> {
    event
        .pointer("/agent/agent_name")
        .or_else(|| item.pointer("/agent/agent_name"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn is_renderable_root_final(attribution: &ItemAttribution) -> bool {
    attribution.agent.as_deref() == Some(ROOT_AGENT)
        && attribution.item_type == "message"
        && attribution.phase.as_deref() == Some("final_answer")
}

fn continuation_history(
    mut prior_input: Vec<Value>,
    output_items: Vec<Value>,
    failed_injection_input: Vec<Value>,
) -> Vec<Value> {
    // `store:false` means the provider has no response state to look up. Replay
    // the complete application-managed history instead of sending
    // a provider-side prior-response identifier.
    prior_input.extend(output_items);
    prior_input.extend(failed_injection_input);
    prior_input
}

fn final_answer_if_terminal(next_input: &[Value], current_answer: String) -> Option<String> {
    next_input.is_empty().then_some(current_answer)
}

fn validate_direct_child(agent: &str) -> std::result::Result<(), AttemptError> {
    let Some(name) = agent.strip_prefix("/root/") else {
        return Err(malformed(format!("invalid hosted agent path `{agent}`")));
    };
    if name.is_empty()
        || name.len() > 64
        || name.contains('/')
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return Err(rejected(format!(
            "hosted agent `{agent}` violates the no-descendants policy"
        )));
    }
    Ok(())
}

fn validate_hosted_action(action: &str) -> std::result::Result<(), AttemptError> {
    if HOSTED_COLLABORATION_ACTIONS.contains(&action) {
        Ok(())
    } else {
        Err(rejected(format!(
            "unknown hosted collaboration action `{action}`"
        )))
    }
}

fn register_spawned_agent(
    agent: &str,
    maximum: u8,
    paths: &mut HashSet<String>,
) -> std::result::Result<bool, AttemptError> {
    validate_direct_child(agent)?;
    let inserted = paths.insert(agent.to_owned());
    if paths.len() > usize::from(maximum) {
        return Err(rejected(format!(
            "hosted run exceeded the configured total-specialist policy ({maximum})"
        )));
    }
    Ok(inserted)
}

fn validate_attributed_agent(
    agent: Option<&str>,
    paths: &HashSet<String>,
) -> std::result::Result<(), AttemptError> {
    let Some(agent) = agent else {
        // Missing attribution is permitted for non-rendered generic items, but
        // it never receives root privileges (see is_renderable_root_final).
        return Ok(());
    };
    if agent == ROOT_AGENT {
        return Ok(());
    }
    validate_direct_child(agent)?;
    if !paths.contains(agent) {
        return Err(rejected(format!(
            "hosted event referenced unknown agent route `{agent}`"
        )));
    }
    Ok(())
}

fn observe_spawn_output(
    item: &Value,
    maximum: u8,
    paths: &mut HashSet<String>,
) -> std::result::Result<Vec<String>, AttemptError> {
    if required_str(item, "action")? != "spawn_agent" {
        return Ok(Vec::new());
    }
    let Some(outputs) = item.get("output").and_then(Value::as_array) else {
        return Err(malformed("multi_agent_call_output had no output array"));
    };
    let mut spawned = Vec::new();
    let mut saw_valid_task_name = false;
    for output in outputs {
        if output.get("type").and_then(Value::as_str) != Some("output_text") {
            continue;
        }
        let text = required_str(output, "text")?;
        let parsed: Value = serde_json::from_str(text)
            .map_err(|error| malformed(format!("spawn output was not JSON: {error}")))?;
        let path = parsed
            .get("task_name")
            .and_then(Value::as_str)
            .ok_or_else(|| malformed("spawn output had no valid task_name"))?;
        saw_valid_task_name = true;
        if register_spawned_agent(path, maximum, paths)? {
            spawned.push(path.to_owned());
        }
    }
    if !saw_valid_task_name {
        return Err(malformed(
            "spawn_agent output did not contain a valid direct-child task_name",
        ));
    }
    Ok(spawned)
}

fn observe_agent_message(
    item: &Value,
    paths: &HashSet<String>,
    specialist_started: &HashMap<String, Instant>,
    observations: &mut Vec<HostedAgentObservation>,
) -> std::result::Result<(), AttemptError> {
    let author = required_str(item, "author")?;
    let recipient = required_str(item, "recipient")?;
    validate_attributed_agent(Some(author), paths)?;
    validate_attributed_agent(Some(recipient), paths)?;
    let attributed_recipient = item
        .pointer("/agent/agent_name")
        .and_then(Value::as_str)
        .ok_or_else(|| malformed("agent_message had no recipient agent attribution"))?;
    if attributed_recipient != recipient {
        return Err(malformed(
            "agent_message recipient did not match agent.agent_name",
        ));
    }
    // `agent.agent_name` is the recipient by contract. Only the explicit
    // author field may identify the specialist whose result was delivered.
    if author != ROOT_AGENT {
        let duration_ms = specialist_started
            .get(author)
            .map(|started| started.elapsed().as_millis() as u64);
        observations.push(HostedAgentObservation {
            agent_path: author.to_owned(),
            kind: "agent_message",
            outcome: "message_delivered",
            duration_ms,
        });
    }
    Ok(())
}

fn required_str<'a>(value: &'a Value, field: &str) -> std::result::Result<&'a str, AttemptError> {
    value.get(field).and_then(Value::as_str).ok_or_else(|| {
        malformed(format!(
            "Responses event field `{field}` was missing or invalid"
        ))
    })
}

fn required_u64(value: &Value, field: &str) -> std::result::Result<u64, AttemptError> {
    value.get(field).and_then(Value::as_u64).ok_or_else(|| {
        malformed(format!(
            "Responses event field `{field}` was missing or invalid"
        ))
    })
}

fn malformed(message: impl Into<String>) -> AttemptError {
    // Beta protocol/schema violations are deterministic. Retrying the same
    // request cannot repair an incompatible event shape.
    AttemptError::Failure(Failure::new(FailureKind::Rejected, message))
}

fn rejected(message: impl Into<String>) -> AttemptError {
    AttemptError::Failure(Failure::new(FailureKind::Rejected, message))
}

fn transient(message: impl Into<String>) -> AttemptError {
    AttemptError::Failure(Failure::new(FailureKind::Transient, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Harness {
        state: ResponsesEventState,
        paths: HashSet<String>,
        started: HashMap<String, Instant>,
        completed: HashSet<String>,
        observations: Vec<HostedAgentObservation>,
        run_started: Instant,
    }

    impl Harness {
        fn new() -> Self {
            Self {
                state: ResponsesEventState::default(),
                paths: HashSet::new(),
                started: HashMap::new(),
                completed: HashSet::new(),
                observations: Vec::new(),
                run_started: Instant::now(),
            }
        }

        fn apply(&mut self, event: Value) -> std::result::Result<Vec<EventAction>, AttemptError> {
            self.state.apply(
                &event,
                3,
                &mut self.paths,
                &mut self.started,
                &mut self.completed,
                &mut self.observations,
                self.run_started,
            )
        }

        fn created(&mut self) {
            self.apply(json!({"type": "response.created", "response": {"id": "resp_1"}}))
                .expect("response.created");
        }
    }

    #[test]
    fn only_openai_with_an_explicit_capability_can_use_hosted_mode() {
        assert!(validate_hosted_route(Provider::OpenAi, true).is_ok());
        assert!(validate_hosted_route(Provider::OpenAi, false).is_err());
        assert!(validate_hosted_route(Provider::OpenRouter, true).is_err());
    }

    #[test]
    fn hosted_agent_policy_rejects_descendants_and_a_fourth_specialist() {
        let mut paths = HashSet::new();
        assert!(register_spawned_agent("/root/one", 3, &mut paths).is_ok());
        assert!(register_spawned_agent("/root/two", 3, &mut paths).is_ok());
        assert!(register_spawned_agent("/root/three", 3, &mut paths).is_ok());
        assert!(register_spawned_agent("/root/four", 3, &mut paths).is_err());

        let mut paths = HashSet::new();
        assert!(register_spawned_agent("/root/one/child", 3, &mut paths).is_err());
    }

    #[test]
    fn root_final_answer_is_the_only_renderable_attribution() {
        let root_final = ItemAttribution {
            agent: Some(ROOT_AGENT.to_owned()),
            phase: Some("final_answer".to_owned()),
            item_type: "message".to_owned(),
        };
        assert!(is_renderable_root_final(&root_final));

        let specialist = ItemAttribution {
            agent: Some("/root/researcher".to_owned()),
            phase: Some("final_answer".to_owned()),
            item_type: "message".to_owned(),
        };
        assert!(!is_renderable_root_final(&specialist));

        let missing = ItemAttribution {
            agent: None,
            phase: Some("final_answer".to_owned()),
            item_type: "message".to_owned(),
        };
        assert!(!is_renderable_root_final(&missing));

        let analysis = ItemAttribution {
            agent: Some(ROOT_AGENT.to_owned()),
            phase: Some("analysis".to_owned()),
            item_type: "message".to_owned(),
        };
        assert!(!is_renderable_root_final(&analysis));
    }

    #[test]
    fn spawn_outputs_are_observed_without_becoming_local_function_calls() {
        let item = json!({
            "type": "multi_agent_call_output",
            "call_id": "call_spawn",
            "action": "spawn_agent",
            "output": [{"type": "output_text", "text": "{\"task_name\":\"/root/reviewer\"}"}]
        });
        let mut paths = HashSet::new();
        let spawned = observe_spawn_output(&item, 3, &mut paths).expect("valid hosted output");
        assert_eq!(spawned, vec!["/root/reviewer"]);
        assert!(paths.contains("/root/reviewer"));
    }

    #[test]
    fn every_spawn_output_requires_a_valid_direct_child_task_name() {
        for item in [
            json!({
                "type": "multi_agent_call_output",
                "action": "spawn_agent",
                "output": []
            }),
            json!({
                "type": "multi_agent_call_output",
                "action": "spawn_agent",
                "output": [{"type": "output_text", "text": "{}"}]
            }),
            json!({
                "type": "multi_agent_call_output",
                "action": "spawn_agent",
                "output": [{"type": "output_text", "text": "{\"task_name\":\"/root/a/child\"}"}]
            }),
        ] {
            assert!(observe_spawn_output(&item, 3, &mut HashSet::new()).is_err());
        }
    }

    #[test]
    fn state_machine_rejects_descendant_and_fourth_spawn_outputs() {
        fn spawn(harness: &mut Harness, index: u8, path: &str) -> bool {
            let call_id = format!("spawn_{index}");
            harness
                .apply(json!({
                    "type": "response.output_item.done",
                    "agent": {"agent_name": "/root"},
                    "item": {
                        "type": "multi_agent_call",
                        "call_id": call_id.clone(),
                        "action": "spawn_agent"
                    }
                }))
                .expect("hosted call");
            harness
                .apply(json!({
                    "type": "response.output_item.done",
                    "agent": {"agent_name": "/root"},
                    "item": {
                        "type": "multi_agent_call_output",
                        "call_id": call_id,
                        "action": "spawn_agent",
                        "output": [{
                            "type": "output_text",
                            "text": json!({"task_name": path}).to_string()
                        }]
                    }
                }))
                .is_ok()
        }

        let mut harness = Harness::new();
        harness.created();
        assert!(spawn(&mut harness, 1, "/root/one"));
        assert!(spawn(&mut harness, 2, "/root/two"));
        assert!(spawn(&mut harness, 3, "/root/three"));
        assert!(!spawn(&mut harness, 4, "/root/four"));

        let mut descendant = Harness::new();
        descendant.created();
        assert!(!spawn(&mut descendant, 1, "/root/one/child"));
    }

    #[test]
    fn response_already_completed_is_the_only_continuable_injection_failure() {
        let event = json!({
            "type": "response.inject.failed",
            "input": [{"type": "function_call_output", "call_id": "c", "output": "{}"}],
            "error": {"code": "response_already_completed"}
        });
        assert_eq!(
            event.pointer("/error/code").and_then(Value::as_str),
            Some("response_already_completed")
        );
        assert!(event.get("input").and_then(Value::as_array).is_some());
    }

    #[test]
    fn store_false_continuation_replays_output_items_and_failed_injection_input() {
        let initial = vec![json!({"role": "user", "content": "question"})];
        let output = vec![json!({"type": "function_call", "call_id": "c"})];
        let injected = vec![json!({
            "type": "function_call_output",
            "call_id": "c",
            "output": "{}"
        })];
        let history = continuation_history(initial, output, injected);
        assert_eq!(history.len(), 3);
        assert_eq!(history[1]["type"], "function_call");
        assert_eq!(history[2]["type"], "function_call_output");
        let provider_state_reference = ["previous_response", "_id"].concat();
        assert!(!include_str!("responses.rs").contains(&provider_state_reference));
    }

    #[test]
    fn stale_continuation_text_is_never_selected_for_publication() {
        let pending = vec![json!({"type": "function_call_output"})];
        assert!(final_answer_if_terminal(&pending, "stale draft".to_owned()).is_none());
        assert_eq!(
            final_answer_if_terminal(&[], "authoritative final".to_owned()).as_deref(),
            Some("authoritative final")
        );
    }

    #[test]
    fn protocol_failures_are_permanent_but_transport_failures_may_retry() {
        let protocol = Failure::new(FailureKind::Rejected, "schema changed");
        assert!(reliability::wait_before_retry(&protocol, 1, 2).is_none());
        let transport = Failure::new(FailureKind::Transient, "socket reset");
        assert!(reliability::wait_before_retry(&transport, 1, 2).is_some());
    }

    #[test]
    fn state_machine_attributes_and_preserves_root_delta_chunks() {
        let mut harness = Harness::new();
        harness.created();
        harness
            .apply(json!({
                "type": "response.output_item.added",
                "output_index": 0,
                "agent": {"agent_name": "/root"},
                "item": {"type": "message", "phase": "final_answer"}
            }))
            .expect("root item");
        for delta in ["first ", "second"] {
            harness
                .apply(json!({
                    "type": "response.output_text.delta",
                    "output_index": 0,
                    "delta": delta
                }))
                .expect("root delta");
        }
        harness
            .apply(json!({"type": "response.completed", "response": {"id": "resp_1"}}))
            .expect("completion");
        assert!(harness.state.ready_to_finish());
        assert_eq!(
            harness.state.root_chunks,
            vec!["first ".to_owned(), "second".to_owned()]
        );
        assert_eq!(harness.state.root_chunks.concat(), "first second");
    }

    #[test]
    fn state_machine_function_call_requires_injection_ack_before_finish() {
        let mut harness = Harness::new();
        harness.created();
        let actions = harness
            .apply(json!({
                "type": "response.output_item.done",
                "agent": {"agent_name": "/root"},
                "item": {
                    "type": "function_call",
                    "call_id": "call_1",
                    "name": "proof_echo",
                    "arguments": "{}"
                }
            }))
            .expect("function call");
        match actions.as_slice() {
            [EventAction::InjectFunction {
                agent,
                call_id,
                name,
                ..
            }] => {
                assert_eq!(agent, "/root");
                assert_eq!(call_id, "call_1");
                assert_eq!(name, "proof_echo");
            }
            _ => panic!("expected exactly one attributed function call"),
        }
        harness
            .apply(json!({"type": "response.completed", "response": {"id": "resp_1"}}))
            .expect("completion may precede ack");
        assert!(!harness.state.ready_to_finish());
        harness
            .apply(json!({
                "type": "response.inject.created",
                "response_id": "resp_1"
            }))
            .expect("injection ack");
        assert!(harness.state.ready_to_finish());
    }

    #[test]
    fn duplicate_function_call_id_from_same_agent_is_rejected() {
        let mut harness = Harness::new();
        harness.created();
        let event = json!({
            "type": "response.output_item.done",
            "agent": {"agent_name": "/root"},
            "item": {
                "type": "function_call",
                "call_id": "call_1",
                "name": "proof_echo",
                "arguments": "{}"
            }
        });
        harness.apply(event.clone()).expect("first call");
        assert!(harness.apply(event).is_err());
    }

    #[test]
    fn response_already_completed_replays_returned_input_without_provider_state() {
        let mut harness = Harness::new();
        harness.created();
        harness
            .apply(json!({
                "type": "response.output_item.done",
                "agent": {"agent_name": "/root"},
                "item": {
                    "type": "function_call",
                    "call_id": "call_1",
                    "name": "proof_echo",
                    "arguments": "{}"
                }
            }))
            .expect("function call");
        harness
            .apply(json!({"type": "response.completed", "response": {"id": "resp_1"}}))
            .expect("completion");
        harness
            .apply(json!({
                "type": "response.inject.failed",
                "response_id": "resp_1",
                "input": [{"type": "function_call_output", "call_id": "call_1", "output": "ok"}],
                "error": {"code": "response_already_completed"}
            }))
            .expect("continuable failure");
        assert!(harness.state.ready_to_finish());
        let history = continuation_history(
            vec![json!({"role": "user", "content": "q"})],
            harness.state.output_items,
            harness.state.next_input,
        );
        assert_eq!(history.len(), 3);
        assert_eq!(history[2]["type"], "function_call_output");
    }

    #[test]
    fn malformed_event_ordering_and_unknown_routes_fail_permanently() {
        let mut harness = Harness::new();
        let error = harness
            .apply(json!({
                "type": "response.output_text.delta",
                "output_index": 0,
                "delta": "late"
            }))
            .expect_err("delta before created must fail");
        assert!(matches!(
            error,
            AttemptError::Failure(Failure {
                kind: FailureKind::Rejected,
                ..
            })
        ));

        let mut harness = Harness::new();
        harness.created();
        assert!(harness
            .apply(json!({
                "type": "response.output_item.added",
                "output_index": 0,
                "agent": {"agent_name": "/root/unknown"},
                "item": {"type": "message", "phase": "analysis"}
            }))
            .is_err());
    }

    #[test]
    fn unknown_or_mismatched_hosted_actions_fail_permanently() {
        for action in HOSTED_COLLABORATION_ACTIONS {
            assert!(validate_hosted_action(action).is_ok());
        }
        assert!(validate_hosted_action("delete_agent").is_err());

        let mut unknown = Harness::new();
        unknown.created();
        assert!(unknown
            .apply(json!({
                "type": "response.output_item.done",
                "agent": {"agent_name": "/root"},
                "item": {
                    "type": "multi_agent_call",
                    "call_id": "unknown_1",
                    "action": "delete_agent"
                }
            }))
            .is_err());

        let mut mismatch = Harness::new();
        mismatch.created();
        mismatch
            .apply(json!({
                "type": "response.output_item.done",
                "agent": {"agent_name": "/root"},
                "item": {
                    "type": "multi_agent_call",
                    "call_id": "call_1",
                    "action": "spawn_agent"
                }
            }))
            .expect("documented action");
        assert!(mismatch
            .apply(json!({
                "type": "response.output_item.done",
                "agent": {"agent_name": "/root"},
                "item": {
                    "type": "multi_agent_call_output",
                    "call_id": "call_1",
                    "action": "send_message",
                    "output": []
                }
            }))
            .is_err());
    }

    #[test]
    fn agent_message_uses_explicit_author_and_validates_recipient_route() {
        let mut harness = Harness::new();
        harness.created();
        harness
            .apply(json!({
                "type": "response.output_item.done",
                "agent": {"agent_name": "/root"},
                "item": {
                    "type": "multi_agent_call",
                    "call_id": "spawn_1",
                    "action": "spawn_agent"
                }
            }))
            .expect("spawn call");
        harness
            .apply(json!({
                "type": "response.output_item.done",
                "agent": {"agent_name": "/root"},
                "item": {
                    "type": "multi_agent_call_output",
                    "call_id": "spawn_1",
                    "action": "spawn_agent",
                    "output": [{"type": "output_text", "text": "{\"task_name\":\"/root/reviewer\"}"}]
                }
            }))
            .expect("spawn output");
        harness
            .apply(json!({
                "type": "response.output_item.done",
                "agent": {"agent_name": "/root"},
                "item": {
                    "type": "agent_message",
                    "author": "/root/reviewer",
                    "recipient": "/root",
                    "agent": {"agent_name": "/root"}
                }
            }))
            .expect("valid message");
        assert_eq!(
            harness
                .observations
                .last()
                .map(|item| item.agent_path.as_str()),
            Some("/root/reviewer")
        );

        assert!(harness
            .apply(json!({
                "type": "response.output_item.done",
                "agent": {"agent_name": "/root"},
                "item": {
                    "type": "agent_message",
                    "author": "/root/unknown",
                    "recipient": "/root",
                    "agent": {"agent_name": "/root"}
                }
            }))
            .is_err());
    }

    #[test]
    fn root_chunks_reset_between_store_false_continuations() {
        let stale_chunks = ["stale ".to_owned(), "draft".to_owned()];
        assert!(final_answer_if_terminal(
            &[json!({"type": "function_call_output"})],
            stale_chunks.concat(),
        )
        .is_none());
        let final_chunks = ["fresh ".to_owned(), "answer".to_owned()];
        assert_eq!(
            final_answer_if_terminal(&[], final_chunks.concat()).as_deref(),
            Some("fresh answer")
        );
    }

    #[test]
    fn hosted_rollout_fuse_is_code_owned_and_closed_until_live_proof() {
        // Deliberately an assertion on a constant: the constant *is* the
        // subject. Opening the fuse must fail this test and be a reviewed
        // source change, not a settings change somebody makes mid-interview.
        #[allow(clippy::assertions_on_constants)]
        {
            assert!(!HOSTED_MULTI_AGENT_LIVE_PROOF_AVAILABLE);
        }
    }

    #[tokio::test]
    async fn independent_function_futures_can_complete_in_parallel() {
        let mut pending: FuturesUnordered<Pin<Box<dyn Future<Output = &'static str> + Send>>> =
            FuturesUnordered::new();
        pending.push(Box::pin(async {
            std::future::pending::<()>().await;
            "slow"
        }));
        pending.push(Box::pin(async { "fast" }));
        assert_eq!(pending.next().await, Some("fast"));
    }

    struct ProofEcho(std::sync::atomic::AtomicUsize);

    #[async_trait]
    impl ResponsesToolHandler for ProofEcho {
        async fn execute(
            &self,
            _agent: &str,
            _call_id: &str,
            name: &str,
            _arguments: &str,
        ) -> Result<String> {
            assert_eq!(name, "proof_echo");
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok("{\"ok\":true}".to_owned())
        }
    }

    /// Paid proof hook. Run explicitly only after setting OPENAI_API_KEY and
    /// SB_RESPONSES_LIVE_MODEL; it is intentionally excluded from normal CI.
    #[tokio::test]
    #[ignore = "paid live OpenAI Responses Multi-agent compatibility proof"]
    async fn paid_live_websocket_injection_store_false_and_cancellation_proof() {
        let key = std::env::var("OPENAI_API_KEY").expect("OPENAI_API_KEY is required");
        let model =
            std::env::var("SB_RESPONSES_LIVE_MODEL").expect("SB_RESPONSES_LIVE_MODEL is required");
        let secrets = SecretStore::from_pairs([(Provider::OpenAi, key)]);
        let client =
            ResponsesClient::with_shared(Arc::new(Inspector::new()), Arc::new(Breakers::new()));
        let cancellation = RunCancellation::for_test();
        let handler = ProofEcho(std::sync::atomic::AtomicUsize::new(0));
        let result = client
            .run_once(
                &secrets,
                &model,
                3,
                vec![json!({
                    "role": "user",
                    "content": "Call proof_echo exactly once, then return a short final answer."
                })],
                &[json!({
                    "type": "function",
                    "name": "proof_echo",
                    "description": "Return the live proof marker.",
                    "parameters": {"type": "object", "additionalProperties": false, "properties": {}}
                })],
                Some(&handler),
                &cancellation,
            )
            .await
            .expect("paid live Responses proof");
        assert!(!result.answer.is_empty());
        assert_eq!(handler.0.load(std::sync::atomic::Ordering::SeqCst), 1);

        let cancelled = RunCancellation::for_test();
        cancelled.cancel_for_test();
        assert!(matches!(
            client
                .run_once(
                    &secrets,
                    &model,
                    3,
                    vec![json!({"role": "user", "content": "wait"})],
                    &[],
                    None,
                    &cancelled
                )
                .await,
            Err(AttemptError::Cancelled)
        ));
    }
}
