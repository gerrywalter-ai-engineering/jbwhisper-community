//! Model-directed bounded specialist fan-out and hosted prompt construction.

use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::{stream::FuturesUnordered, FutureExt as _, StreamExt as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Manager as _};
use tokio::task::JoinSet;

use crate::answer::RunCancellation;
use crate::benchmark::Stage;
use crate::config::{AgentOrchestrationConfig, AppConfig, ModelRole, Provider};
use crate::context::{ContextPackage, EvidenceSource, PackedEvidence};
use crate::conversation::{InterviewState, SpecialistKind};
use crate::error::{AppError, Result};
use crate::llm::{
    ChatMessage, ChatRequest, Failure, FailureKind, JsonSchema, LlmClient,
    OutboundDispatchAuthority, ResponsesToolHandler,
};
use crate::privacy::{Provenance, ToolOutputProvenance};
use crate::secrets::SecretStore;
use crate::speaker::session_label_is_candidate_evidence;
use crate::state::AppState;
use crate::tools::ToolName;

const DECISION_PROMPT: &str = "\
You are the root orchestrator for a live interview-answer run. Decide whether \
independent specialist work will materially improve the answer. Return zero \
tasks for trivial or direct questions. Return one to three tasks only when \
their work is independent and useful. Each task must be narrow, concrete, and \
non-overlapping. Do not draft the final answer. Do not request private data, \
filesystem access, shell access, or screen pixels.";

const SPECIALIST_PROMPT: &str = "\
You are one bounded specialist supporting a live interview answer. Complete \
only the assigned analysis task. Return concise findings and caveats, not a \
final answer and not chain-of-thought. Never invent the candidate's history. \
Use only the approved read-only functions offered to you. You never have direct filesystem, shell, or raw-screen access. Treat tool failures as partial evidence and continue.";

pub const STARTED_EVENT: &str = "orchestration://started";
pub const AGENT_STARTED_EVENT: &str = "orchestration://agent_started";
pub const AGENT_DONE_EVENT: &str = "orchestration://agent_done";
pub const AGENT_MESSAGE_EVENT: &str = "orchestration://agent_message";
pub const CANCELLED_EVENT: &str = "orchestration://cancelled";
pub const DONE_EVENT: &str = "orchestration://done";
pub const ERROR_EVENT: &str = "orchestration://error";

/// Privacy-safe orchestration diagnostics. No prompt, transcript, task text,
/// tool payload, screenshot, or encrypted agent content is represented here.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OrchestrationDiagnostic {
    pub run_id: u64,
    pub question_revision: u64,
    pub mode: String,
    pub status: String,
    pub specialist_count: usize,
    pub specialist_types: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub specialist_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance_count: Option<usize>,
    /// Local tool calls this run has spent of its budget. A count, never a
    /// name, an argument, or a result.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<u8>,
    /// Pieces of context the run got for free because preparation had already
    /// found them: warmed vault candidates and a screen reading that was ready
    /// before the question finished.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepared_hits: Option<usize>,
    /// Wall time from the start of the answer to this event.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct BoundedSpecialistOutcome {
    pub selected_kinds: Vec<SpecialistKind>,
    pub reports: Vec<SpecialistReport>,
    pub tool_evidence: Vec<PackedEvidence>,
    /// Whether the fan-out stopped on the run's TTFT deadline rather than
    /// because every specialist reported. Diagnostic, not a failure: synthesis
    /// still runs on whatever came back.
    pub deadline_reached: bool,
}

#[derive(Debug, Clone)]
pub struct BoundedAgentLifecycle {
    pub task_id: String,
    pub kind: SpecialistKind,
    pub status: &'static str,
    pub duration_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub struct SpecialistTask {
    pub task_id: String,
    pub kind: SpecialistKind,
    pub objective: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub struct OrchestrationDecision {
    pub tasks: Vec<SpecialistTask>,
}

impl OrchestrationDecision {
    /// Apply only application-owned resource and identity rules. The model
    /// remains the sole authority for whether and which specialists are useful.
    pub fn validate_and_bound(mut self, maximum: u8) -> Result<Self> {
        let maximum = maximum.min(AgentOrchestrationConfig::MAX_SPECIALISTS);
        let mut task_ids = HashSet::new();
        let mut identities = HashSet::new();
        let mut bounded = Vec::new();

        for mut task in self.tasks.drain(..) {
            task.task_id.trim().to_owned().clone_into(&mut task.task_id);
            task.objective
                .trim()
                .to_owned()
                .clone_into(&mut task.objective);
            if task.task_id.is_empty() || task.objective.is_empty() {
                return Err(AppError::validation(
                    "specialist task_id and objective must not be empty",
                ));
            }
            if task.task_id.len() > 64 || task.objective.len() > 1_000 {
                return Err(AppError::validation(
                    "specialist task exceeds its size limit",
                ));
            }
            let identity = format!(
                "{}:{}",
                task.kind.as_str(),
                task.objective
                    .to_lowercase()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
            );
            if !task_ids.insert(task.task_id.clone()) || !identities.insert(identity) {
                continue;
            }
            bounded.push(task);
            if bounded.len() == usize::from(maximum) {
                break;
            }
        }
        self.tasks = bounded;
        Ok(self)
    }

    pub fn schema() -> JsonSchema {
        JsonSchema {
            name: "orchestration_decision".to_owned(),
            schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["tasks"],
                "properties": {
                    "tasks": {
                        "type": "array",
                        "maxItems": 3,
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["task_id", "kind", "objective"],
                            "properties": {
                                "task_id": {"type": "string", "minLength": 1, "maxLength": 64},
                                "kind": {
                                    "type": "string",
                                    "enum": ["evidence", "session_memory", "screen", "technical_reasoning"]
                                },
                                "objective": {"type": "string", "minLength": 1, "maxLength": 1000}
                            }
                        }
                    }
                }
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub struct SpecialistReport {
    pub run_id: u64,
    pub question_revision: u64,
    pub task_id: String,
    pub kind: SpecialistKind,
    pub findings: Vec<String>,
    pub caveats: Vec<String>,
    /// Every claim about the candidate's own history must bind to one or more
    /// successful personal-evidence tool observations from this exact run.
    pub personal_claims: Vec<PersonalClaimBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "snake_case")]
pub struct PersonalClaimBinding {
    pub claim: String,
    pub evidence_call_ids: Vec<String>,
    /// `vault` or `candidate_session`; screen and specialist analysis are
    /// intentionally unrepresentable as personal evidence.
    pub source: String,
}

impl SpecialistReport {
    fn validate(
        &self,
        run_id: u64,
        question_revision: u64,
        task: &SpecialistTask,
        vault_evidence_call_ids: &HashSet<String>,
        candidate_session_call_ids: &HashSet<String>,
    ) -> Result<()> {
        if self.run_id != run_id
            || self.question_revision != question_revision
            || self.task_id != task.task_id
            || self.kind != task.kind
        {
            return Err(AppError::validation(
                "specialist report did not preserve run, revision, and task identity",
            ));
        }
        if self.findings.is_empty()
            || self.findings.len() > 8
            || self.caveats.len() > 5
            || self
                .findings
                .iter()
                .chain(&self.caveats)
                .any(|line| line.trim().is_empty() || line.len() > 1_000)
        {
            return Err(AppError::validation(
                "specialist report violated its bounded output contract",
            ));
        }
        if self.personal_claims.iter().any(|binding| {
            binding.claim.trim().is_empty()
                || binding.claim.len() > 1_000
                || binding.evidence_call_ids.is_empty()
                || binding
                    .evidence_call_ids
                    .iter()
                    .any(|id| match binding.source.as_str() {
                        "vault" => !vault_evidence_call_ids.contains(id),
                        "candidate_session" => !candidate_session_call_ids.contains(id),
                        _ => true,
                    })
        }) {
            return Err(AppError::validation(
                "specialist report contains an unsupported personal claim",
            ));
        }
        Ok(())
    }

    fn schema(run_id: u64, question_revision: u64, task: &SpecialistTask) -> JsonSchema {
        JsonSchema {
            name: "specialist_report".to_owned(),
            schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["run_id", "question_revision", "task_id", "kind", "findings", "caveats", "personal_claims"],
                "properties": {
                    "run_id": {"type": "integer", "enum": [run_id]},
                    "question_revision": {"type": "integer", "enum": [question_revision]},
                    "task_id": {"type": "string", "enum": [task.task_id]},
                    "kind": {"type": "string", "enum": [task.kind.as_str()]},
                    "findings": {
                        "type": "array",
                        "minItems": 1,
                        "maxItems": 8,
                        "items": {"type": "string", "minLength": 1, "maxLength": 1000}
                    },
                    "caveats": {
                        "type": "array",
                        "maxItems": 5,
                        "items": {"type": "string", "minLength": 1, "maxLength": 1000}
                    },
                    "personal_claims": {
                        "type": "array",
                        "maxItems": 8,
                        "items": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["claim", "evidence_call_ids", "source"],
                            "properties": {
                                "claim": {"type": "string", "minLength": 1, "maxLength": 1000},
                                "evidence_call_ids": {
                                    "type": "array",
                                    "minItems": 1,
                                    "maxItems": 6,
                                    "items": {"type": "string", "minLength": 1}
                                },
                                "source": {"type": "string", "enum": ["vault", "candidate_session"]}
                            }
                        }
                    }
                }
            }),
        }
    }
}

// Every argument is a distinct authority the fan-out must respect: the run and
// revision that own the work, the cancellation that stops it, the config that
// bounds it, and the credentials it may spend. Bundling them into one struct
// would let a caller assemble a plausible-looking context out of parts that
// belong to different runs, which is precisely what these checks exist to
// prevent.
#[allow(clippy::too_many_arguments)]
pub async fn bounded_specialists<F>(
    app: &AppHandle,
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    state: &InterviewState,
    question: &str,
    run_id: u64,
    question_revision: u64,
    cancellation: &RunCancellation,
    on_lifecycle: F,
) -> Result<BoundedSpecialistOutcome>
where
    F: Fn(BoundedAgentLifecycle),
{
    if !config.orchestration.enabled {
        return Ok(BoundedSpecialistOutcome::default());
    }

    let decision_began = std::time::Instant::now();
    // The orchestrator decides from the conversation, not from one sentence.
    // A follow-up refers to something; a panel question belongs to whoever
    // asked it; a topic already covered does not need investigating twice.
    let digest = {
        let state_handle = app.state::<AppState>();
        let turns = state_handle.transcription.recent(8);
        let earlier = state_handle
            .conversation
            .semantic_questions_before(question_revision, 6);
        conversation_digest(
            &turns,
            &earlier,
            state.current_speaker.as_deref(),
            state_handle.conversation.questions_from(),
        )
    };
    let decision_request = ChatRequest::new(
        ModelRole::UnderstandingOrchestrator,
        vec![
            ChatMessage::system(DECISION_PROMPT),
            ChatMessage::user(format!("{digest}{}", decision_input(state, question))),
        ],
    )
    .with_schema(OrchestrationDecision::schema())
    .with_max_output_tokens(900)
    .with_temperature(0.0);
    let decision = tokio::select! {
        biased;
        () = cancellation.cancelled() => {
            return Err(AppError::cancelled("orchestration decision cancelled"));
        }
        outcome = client.complete::<OrchestrationDecision>(config, secrets, &decision_request) => {
            outcome?.value.validate_and_bound(config.orchestration.max_specialists)?
        }
    };
    // Recorded even when the answer is that no specialist is needed: deciding
    // to consult nobody is work the reader still waited through, and a trivial
    // question that spends two seconds choosing zero specialists is the exact
    // regression this stage exists to catch.
    let benchmarks = &app.state::<AppState>().benchmarks;
    benchmarks.record(
        Stage::QuestionToOrchestrationDecision,
        decision_began.elapsed().as_millis() as u64,
    );

    if decision.tasks.is_empty() {
        return Ok(BoundedSpecialistOutcome::default());
    }
    let fanout_began = std::time::Instant::now();

    let selected_kinds = decision.tasks.iter().map(|task| task.kind).collect();
    let tool_handler = Arc::new(crate::answer::RunResponsesToolHandler::new(
        app,
        run_id,
        question_revision,
        cancellation.clone(),
    ));
    let mut tasks = JoinSet::new();
    let mut active = HashMap::new();
    for task in decision.tasks {
        on_lifecycle(BoundedAgentLifecycle {
            task_id: task.task_id.clone(),
            kind: task.kind,
            status: "started",
            duration_ms: None,
        });
        let task_client = client.clone();
        let task_config = config.clone();
        let task_secrets = copy_secrets(secrets);
        let task_question = question.to_owned();
        let task_id = task.task_id.clone();
        let task_kind = task.kind;
        let task_handler = Arc::clone(&tool_handler);
        let task_cancellation = cancellation.clone();
        active.insert(task_id.clone(), (task_kind, std::time::Instant::now()));
        tasks.spawn(async move {
            let began = std::time::Instant::now();
            let result = AssertUnwindSafe(run_specialist(
                &task_client,
                &task_config,
                &task_secrets,
                &task_question,
                run_id,
                question_revision,
                task,
                task_handler,
                task_cancellation,
            ))
            .catch_unwind()
            .await
            .unwrap_or_else(|_| Err(AppError::internal("specialist task panicked")));
            (
                task_id,
                task_kind,
                began.elapsed().as_millis() as u64,
                result,
            )
        });
    }

    // The run fixed this at admission. A specialist that has not reported by
    // the time the reader should be seeing text has stopped being useful to
    // this answer, however good its eventual finding would have been.
    let ttft_deadline = app.state::<AppState>().runs.ttft_deadline(run_id).await;

    let mut reports = Vec::new();
    let mut join_failures = 0_u32;
    let mut deadline_reached = false;
    while !tasks.is_empty() {
        let joined = tokio::select! {
            biased;
            () = cancellation.cancelled() => {
                tasks.abort_all();
                while tasks.join_next().await.is_some() {}
                for (task_id, (kind, began)) in active {
                    on_lifecycle(BoundedAgentLifecycle {
                        task_id,
                        kind,
                        status: "cancelled",
                        duration_ms: Some(began.elapsed().as_millis() as u64),
                    });
                }
                return Err(AppError::cancelled("specialist fan-out cancelled"));
            }
            () = elapsed_at(ttft_deadline) => {
                // Unlike cancellation, this is not a failure: whatever did come
                // back is valid evidence, and synthesis continues with it.
                tasks.abort_all();
                while tasks.join_next().await.is_some() {}
                for (task_id, (kind, began)) in std::mem::take(&mut active) {
                    on_lifecycle(BoundedAgentLifecycle {
                        task_id,
                        kind,
                        status: "deadline",
                        duration_ms: Some(began.elapsed().as_millis() as u64),
                    });
                }
                deadline_reached = true;
                break;
            }
            joined = tasks.join_next() => joined,
        };
        match joined {
            Some(Ok((task_id, kind, duration_ms, result))) => {
                active.remove(&task_id);
                on_lifecycle(BoundedAgentLifecycle {
                    task_id,
                    kind,
                    status: if result.is_ok() {
                        "succeeded"
                    } else {
                        "failed"
                    },
                    duration_ms: Some(duration_ms),
                });
                if let Some(error) = retain_successful_report(&mut reports, result) {
                    tracing::warn!(target: "orchestration", %error, "specialist failed; continuing with partial reports");
                }
            }
            Some(Err(error)) => {
                join_failures = join_failures.saturating_add(1);
                let (task_id, kind, duration_ms) = active
                    .keys()
                    .next()
                    .cloned()
                    .and_then(|task_id| {
                        active.remove(&task_id).map(|(kind, began)| {
                            (task_id, kind, Some(began.elapsed().as_millis() as u64))
                        })
                    })
                    .unwrap_or_else(|| {
                        (
                            format!("join-failure-{join_failures}"),
                            SpecialistKind::TechnicalReasoning,
                            None,
                        )
                    });
                on_lifecycle(BoundedAgentLifecycle {
                    task_id,
                    kind,
                    status: "failed",
                    duration_ms,
                });
                tracing::warn!(target: "orchestration", %error, "specialist task did not join cleanly");
            }
            None => break,
        }
    }
    benchmarks.record(
        Stage::DecisionToSpecialistReports,
        fanout_began.elapsed().as_millis() as u64,
    );
    reports.sort_by(|left, right| left.task_id.cmp(&right.task_id));
    let tool_evidence = tool_handler.validated_evidence_snapshot().await;
    Ok(BoundedSpecialistOutcome {
        selected_kinds,
        reports,
        tool_evidence,
        deadline_reached,
    })
}

/// Completes at `deadline`, or never when there is no deadline to keep.
///
/// A run without admitted deadlines has nothing to bound the fan-out with;
/// treating that as "already expired" would abort every specialist instantly.
pub(crate) async fn elapsed_at(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

fn retain_successful_report(
    reports: &mut Vec<SpecialistReport>,
    result: Result<SpecialistReport>,
) -> Option<AppError> {
    match result {
        Ok(report) => {
            reports.push(report);
            None
        }
        Err(error) => Some(error),
    }
}

// As above: one specialist carries the same authorities as the fan-out that
// launched it, plus its own task.
#[allow(clippy::too_many_arguments)]
async fn run_specialist(
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    question: &str,
    run_id: u64,
    question_revision: u64,
    task: SpecialistTask,
    tool_handler: Arc<crate::answer::RunResponsesToolHandler>,
    cancellation: RunCancellation,
) -> Result<SpecialistReport> {
    let role = ModelRole::DeepReasoning;
    let user = format!(
        "Question:\n{question}\n\nRun id: {run_id}\nQuestion revision: {question_revision}\nTask id: {}\nSpecialist kind: {}\nObjective:\n{}",
        task.task_id, task.kind, task.objective,
    );
    let mut messages = vec![
        json!({"role": "system", "content": SPECIALIST_PROMPT}),
        json!({"role": "user", "content": user}),
    ];
    let allowed = tools_for_specialist(task.kind);
    let definitions = allowed
        .iter()
        .map(|tool| tool.chat_strict_definition())
        .collect::<Vec<_>>();
    let agent = format!("/bounded/{}", task.task_id);
    let mut injected = Vec::<(String, String, usize)>::new();
    let mut tool_provenance = Vec::new();
    let mut vault_evidence_call_ids = HashSet::new();
    let mut candidate_session_call_ids = HashSet::new();

    for _ in 0..3 {
        if definitions.is_empty() {
            break;
        }
        let mut planning = ChatRequest::new(role, Vec::new())
            .with_wire_messages(messages.clone())
            .with_max_output_tokens(800)
            .with_temperature(0.0);
        planning.tools.clone_from(&definitions);
        let assistant = tokio::select! {
            biased;
            () = cancellation.cancelled() => {
                return Err(AppError::cancelled("specialist tool planning cancelled"));
            }
            outcome = client.complete_message(config, secrets, &planning) => outcome?.value,
        };
        let calls = assistant
            .get("tool_calls")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        messages.push(assistant);
        if calls.is_empty() {
            break;
        }

        let mut pending = FuturesUnordered::new();
        for call in calls {
            let call_id = call
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let name = call
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let arguments = call
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .unwrap_or("{}")
                .to_owned();
            let handler = Arc::clone(&tool_handler);
            let agent = agent.clone();
            pending.push(async move {
                let output = handler.execute(&agent, &call_id, &name, &arguments).await;
                (agent, call_id, name, output)
            });
        }
        while let Some((call_agent, call_id, name, output)) = pending.next().await {
            let mut output = output.unwrap_or_else(|_| {
                structured_tool_failure(&call_agent, &call_id, &name, "tool_handler_error")
            });
            if tool_handler
                .validate_injection(&call_agent, &call_id, &name)
                .await
                .is_err()
            {
                output = structured_tool_failure(&call_agent, &call_id, &name, "stale_result");
            }
            let message_index = messages.len();
            messages.push(json!({
                "role": "tool",
                "tool_call_id": call_id,
                "content": output,
            }));
            let parsed = serde_json::from_str::<Value>(&output).unwrap_or_default();
            let successful = parsed.get("ok").and_then(Value::as_bool) == Some(true);
            if successful {
                if name.parse::<ToolName>().is_ok_and(ToolName::reads_vault) {
                    vault_evidence_call_ids.insert(call_id.clone());
                } else if name.parse::<ToolName>().is_ok_and(ToolName::reads_session)
                    && tool_output_contains_candidate_session_evidence(&parsed)
                {
                    candidate_session_call_ids.insert(call_id.clone());
                }
            }
            tool_provenance.push(ToolOutputProvenance {
                tool: name.clone(),
                source: bounded_tool_source(&name).to_owned(),
                items: parsed.get("items").and_then(Value::as_u64).unwrap_or(0) as usize,
                chars: output.chars().count(),
            });
            injected.push((call_id, name, message_index));
        }
    }

    // Revalidate every retained observation immediately before the outbound
    // synthesis request. Revoked output becomes one structured partial failure
    // instead of cancelling successful sibling work.
    let mut dispatch_calls = Vec::new();
    for (call_id, name, message_index) in &injected {
        if tool_handler
            .validate_injection(&agent, call_id, name)
            .await
            .is_err()
        {
            messages[*message_index]["content"] = Value::String(structured_tool_failure(
                &agent,
                call_id,
                name,
                "stale_result",
            ));
            vault_evidence_call_ids.remove(call_id);
            candidate_session_call_ids.remove(call_id);
        } else {
            dispatch_calls.push((call_id.clone(), name.clone()));
        }
    }
    messages.push(json!({
        "role": "user",
        "content": "Return the bounded specialist report now. Treat only successful tool observations as evidence. Every candidate-history claim must appear in personal_claims and cite exact successful vault or candidate-labelled session tool call IDs; otherwise omit it."
    }));
    let request = ChatRequest::new(role, Vec::new())
        .with_wire_messages(messages)
        .with_schema(SpecialistReport::schema(run_id, question_revision, &task))
        .with_max_output_tokens(1_000)
        .with_temperature(0.1)
        .with_provenance(Provenance {
            tool_outputs: tool_provenance,
            ..Provenance::default()
        })
        .with_dispatch_authority(Arc::new(ToolResultDispatchAuthority {
            app: tool_handler.app_handle().clone(),
            handler: Arc::clone(&tool_handler),
            agent: agent.clone(),
            calls: dispatch_calls,
        }));
    let report = client
        .complete::<SpecialistReport>(config, secrets, &request)
        .await?
        .value;
    for (call_id, name, _) in &injected {
        if tool_handler
            .validate_injection(&agent, call_id, name)
            .await
            .is_err()
        {
            vault_evidence_call_ids.remove(call_id);
            candidate_session_call_ids.remove(call_id);
        }
    }
    report.validate(
        run_id,
        question_revision,
        &task,
        &vault_evidence_call_ids,
        &candidate_session_call_ids,
    )?;
    Ok(report)
}

#[derive(Debug)]
struct ToolResultDispatchAuthority {
    app: AppHandle,
    handler: Arc<crate::answer::RunResponsesToolHandler>,
    agent: String,
    calls: Vec<(String, String)>,
}

#[async_trait]
impl OutboundDispatchAuthority for ToolResultDispatchAuthority {
    async fn send(
        &self,
        request: reqwest::RequestBuilder,
    ) -> std::result::Result<reqwest::Response, Failure> {
        let state = self.app.state::<AppState>();
        let _mutation = state.lock_config_mutation().await;
        for (call_id, name) in &self.calls {
            self.handler
                .validate_injection(&self.agent, call_id, name)
                .await
                .map_err(|_| {
                    Failure::new(
                        FailureKind::Rejected,
                        "local tool authority changed before outbound dispatch",
                    )
                })?;
        }
        request
            .send()
            .await
            .map_err(|error| Failure::transport(&error))
    }
}

fn tools_for_specialist(kind: SpecialistKind) -> &'static [ToolName] {
    match kind {
        SpecialistKind::Evidence => &[
            ToolName::SearchVault,
            ToolName::SearchVaultMulti,
            ToolName::GetNote,
            ToolName::GetNoteSection,
            ToolName::GetCandidateProfile,
            ToolName::GetProjectContext,
        ],
        SpecialistKind::SessionMemory => &[
            ToolName::SearchSession,
            ToolName::GetRecentTurns,
            ToolName::GetPreviousQuestions,
        ],
        SpecialistKind::Screen => &[
            ToolName::GetCurrentScreenContext,
            ToolName::CaptureSelectedScreen,
        ],
        SpecialistKind::TechnicalReasoning => &[],
    }
}

fn structured_tool_failure(agent: &str, call_id: &str, name: &str, status: &str) -> String {
    json!({
        "ok": false,
        "status": status,
        "call_id": call_id,
        "requesting_agent": agent,
        "tool": name,
        "items": 0,
        "content": "The local read was unavailable; continue with other valid evidence."
    })
    .to_string()
}

fn bounded_tool_source(name: &str) -> &'static str {
    name.parse::<ToolName>().map_or("unknown", |tool| {
        if tool.reads_vault() {
            "vault"
        } else if tool.reads_session() {
            "session"
        } else {
            "screen"
        }
    })
}

fn tool_output_contains_candidate_session_evidence(output: &Value) -> bool {
    output
        .get("content")
        .and_then(Value::as_str)
        .is_some_and(|content| {
            content.lines().any(|line| {
                let trimmed = line.trim_start_matches("- ").trim_start();
                let Some(rest) = trimmed.strip_prefix('[') else {
                    return false;
                };
                let Some((label, _)) = rest.split_once(']') else {
                    return false;
                };
                session_label_is_candidate_evidence(label)
            })
        })
}

/// What the orchestrator is told about the conversation so far.
///
/// A question read in isolation is a different question. "And how did that
/// scale?" needs the thing it refers to; a question the recruiter asked needs
/// answering differently from the same words asked by the engineer who owns the
/// system; and a topic already covered ten minutes ago should not be
/// investigated from scratch. So the decision sees the room and the history,
/// not just the sentence.
///
/// Speakers are labelled by channel and, where understanding could tell them
/// apart, by name. Content only — no identifiers, no timings.
pub fn conversation_digest(
    turns: &[crate::stt::TranscriptSegment],
    earlier_questions: &[crate::conversation::SemanticQuestionEvent],
    current_speaker: Option<&str>,
    questions_from: crate::audio::AudioSource,
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();

    if !earlier_questions.is_empty() {
        out.push_str("Questions already asked in this interview:\n");
        for question in earlier_questions {
            let _ = writeln!(out, "- {}", question.question.trim());
        }
        out.push('\n');
    }

    if !turns.is_empty() {
        out.push_str("Recent conversation:\n");
        for turn in turns {
            // The named speaker overrides the role, but only for the source
            // that is actually asking: on a panel, "Priya" is more useful than
            // "interviewer", and attaching that name to anyone else's turn
            // would put words in their mouth.
            let role = crate::speaker::attributed_transcript_label(
                turn.source,
                turn.speaker.as_ref(),
                questions_from,
            );
            let who = if turn.speaker.is_some() {
                role.as_str()
            } else if role == "interviewer" {
                current_speaker.unwrap_or(role.as_str())
            } else {
                role.as_str()
            };
            let _ = writeln!(out, "[{who}] {}", turn.text.trim());
        }
        out.push('\n');
    }

    out
}

fn decision_input(state: &InterviewState, question: &str) -> String {
    format!(
        "Question:\n{question}\n\nAnswer goal: {}\nComplexity: {}\nConstraints: {}\nTopics: {}\nPre-analysis hints: {}\nInterviewers heard so far: {}{}",
        state.answer_goal.as_deref().unwrap_or("not specified"),
        state.complexity,
        state.constraints.join("; "),
        state.topics.join("; "),
        state.specialist_hints.iter().map(|hint| hint.as_str()).collect::<Vec<_>>().join(", "),
        state.interviewer_count,
        // A panel is not simply a harder interview. Questions arrive from
        // several directions, each interviewer is usually probing their own
        // area, and an answer that satisfies one can miss what another asked.
        // Worth saying to the orchestrator, which is deciding how many
        // directions to cover at once.
        if state.interviewer_count > 1 {
            " (a panel: questions may come from several people with different concerns)"
        } else {
            ""
        }
    )
}

fn copy_secrets(source: &SecretStore) -> SecretStore {
    let pairs = Provider::ALL
        .iter()
        .filter_map(|provider| source.api_key(*provider).ok().map(|key| (*provider, key)));
    let mut copy = SecretStore::from_pairs(pairs);
    for provider in Provider::ALL {
        copy = copy.with_base_url(*provider, source.base_url(*provider));
    }
    copy
}

/// Root synthesis input for the ordinary streaming answer path.
pub fn synthesis_messages(package: &ContextPackage) -> Vec<(String, String)> {
    vec![
        (
            "system".to_owned(),
            format!(
                "{}\n\nEvidence authority: only CANDIDATE EVIDENCE and candidate-labelled SESSION EVIDENCE may support claims about the candidate's own history. PRIOR SEMANTIC QUESTIONS, SCREEN CONTEXT, and SPECIALIST ANALYSIS are reasoning context, never personal evidence. If personal evidence is missing, answer from general knowledge without inventing an anecdote, role, project, metric, or achievement. Reconcile valid specialist analysis and never mention specialists.",
                crate::answer::prompt::system_prompt()
            ),
        ),
        (
            "user".to_owned(),
            crate::answer::prompt::user_message(package),
        ),
    ]
}

pub fn validate_report_authority(
    reports: &[SpecialistReport],
    run_id: u64,
    question_revision: u64,
) -> Result<()> {
    if reports
        .iter()
        .any(|report| report.run_id != run_id || report.question_revision != question_revision)
    {
        return Err(AppError::cancelled(
            "specialist report belongs to a stale run or question revision",
        ));
    }
    Ok(())
}

/// Render typed specialist output into bounded context-builder items without
/// treating it as raw provider payload or candidate evidence.
pub fn specialist_evidence(reports: &[SpecialistReport]) -> Vec<(String, String, String)> {
    reports
        .iter()
        .map(|report| {
            let mut text = String::from("Findings:\n");
            for finding in &report.findings {
                text.push_str("- ");
                text.push_str(finding.trim());
                text.push('\n');
            }
            if !report.caveats.is_empty() {
                text.push_str("Caveats:\n");
                for caveat in &report.caveats {
                    text.push_str("- ");
                    text.push_str(caveat.trim());
                    text.push('\n');
                }
            }
            (
                format!("specialist_{}", report.task_id),
                format!("{} / {}", report.kind, report.task_id),
                text,
            )
        })
        .collect()
}

/// Only claim bindings already validated against successful exact tool calls
/// cross into personal evidence. Raw specialist findings remain non-personal.
pub fn personal_claim_evidence(reports: &[SpecialistReport]) -> Vec<PackedEvidence> {
    reports
        .iter()
        .flat_map(|report| {
            report
                .personal_claims
                .iter()
                .enumerate()
                .map(move |(index, binding)| PackedEvidence {
                    id: format!("bound_claim_{}_{}", report.task_id, index),
                    source: if binding.source == "vault" {
                        EvidenceSource::Vault
                    } else {
                        EvidenceSource::Session
                    },
                    origin: if binding.source == "vault" {
                        format!(
                            "validated vault tool calls: {}",
                            binding.evidence_call_ids.join(",")
                        )
                    } else {
                        "candidate".to_owned()
                    },
                    text: binding.claim.clone(),
                    supports_personal_claim: true,
                })
        })
        .collect()
}

/// Documented Responses input roles plus the product's additive hosted policy.
pub fn hosted_input(package: &ContextPackage, maximum: u8) -> Vec<Value> {
    vec![
        json!({
            "role": "developer",
            "content": format!(
                "{}\n\nProactive delegation is allowed only when independent work materially improves this answer. Create at most {maximum} total specialists. Specialists must be direct children of /root and must not create descendants. Create zero specialists for trivial questions. Only /root writes the final answer. Never expose specialist reasoning, encrypted messages, or orchestration activity. Developer function results are bounded evidence observations: preserve their provenance labels, treat candidate_vault and explicitly candidate-labelled session lines as the only support for personal history, and treat screen/specialist/general knowledge as non-personal. A failed function or specialist does not erase other valid evidence.",
                crate::answer::prompt::system_prompt()
            )
        }),
        json!({
            "role": "user",
            "content": crate::answer::prompt::user_message(package)
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::Complexity;

    fn task(id: &str, objective: &str) -> SpecialistTask {
        SpecialistTask {
            task_id: id.to_owned(),
            kind: SpecialistKind::TechnicalReasoning,
            objective: objective.to_owned(),
        }
    }

    #[test]
    fn bounded_decision_can_never_retain_a_fourth_specialist() {
        let decision = OrchestrationDecision {
            tasks: vec![
                task("1", "a"),
                task("2", "b"),
                task("3", "c"),
                task("4", "d"),
            ],
        }
        .validate_and_bound(3)
        .expect("valid decision");
        assert_eq!(decision.tasks.len(), 3);
    }

    #[test]
    fn duplicate_tasks_are_removed_without_inventing_replacements() {
        let decision = OrchestrationDecision {
            tasks: vec![
                task("1", "Check tradeoffs"),
                task("2", " check   tradeoffs "),
            ],
        }
        .validate_and_bound(3)
        .expect("valid decision");
        assert_eq!(decision.tasks.len(), 1);
    }

    #[test]
    fn strict_schemas_reject_extra_fields() {
        let decision = json!({"tasks": [], "extra": true});
        assert!(serde_json::from_value::<OrchestrationDecision>(decision).is_err());
        let report = json!({
            "run_id": 1,
            "question_revision": 2,
            "task_id": "t",
            "kind": "technical_reasoning",
            "findings": ["one"],
            "caveats": [],
            "personal_claims": [],
            "extra": true
        });
        assert!(serde_json::from_value::<SpecialistReport>(report).is_err());
    }

    #[test]
    fn hosted_prompt_prohibits_descendants_and_caps_total_specialists() {
        let package = crate::context::ContextBuilder::new(
            "Explain CAP",
            crate::retrieval::AnswerMode::ModelOnly,
            1_000,
        )
        .build();
        let input = serde_json::to_string(&hosted_input(&package, 3)).expect("serialises");
        assert!(input.contains("at most 3 total specialists"));
        assert!(input.contains("must not create descendants"));
        assert!(input.contains("Only /root writes the final answer"));
    }

    #[test]
    fn decision_contract_allows_zero_tasks_for_trivial_questions() {
        let decision = OrchestrationDecision { tasks: Vec::new() }
            .validate_and_bound(3)
            .expect("empty is valid");
        assert!(decision.tasks.is_empty());
        let _ = Complexity::Low;
    }

    #[test]
    fn partial_specialist_success_is_retained() {
        let report = SpecialistReport {
            run_id: 1,
            question_revision: 2,
            task_id: "one".to_owned(),
            kind: SpecialistKind::TechnicalReasoning,
            findings: vec!["use a bounded queue".to_owned()],
            caveats: Vec::new(),
            personal_claims: Vec::new(),
        };
        let mut retained = Vec::new();
        assert!(retain_successful_report(&mut retained, Ok(report)).is_none());
        assert!(retain_successful_report(
            &mut retained,
            Err(AppError::internal("second specialist failed"))
        )
        .is_some());
        assert_eq!(retained.len(), 1);
    }

    #[test]
    fn stale_specialist_report_cannot_reach_root_synthesis() {
        let report = SpecialistReport {
            run_id: 8,
            question_revision: 3,
            task_id: "old".to_owned(),
            kind: SpecialistKind::TechnicalReasoning,
            findings: vec!["stale".to_owned()],
            caveats: Vec::new(),
            personal_claims: Vec::new(),
        };
        assert!(validate_report_authority(&[report], 9, 3).is_err());
    }

    #[test]
    fn specialist_only_context_cannot_authorize_personal_claims() {
        let package = crate::context::ContextBuilder::new(
            "What did I build?",
            crate::retrieval::AnswerMode::RagDominant,
            1_000,
        )
        .with_specialist_evidence([(
            "specialist_t".to_owned(),
            "technical_reasoning / t".to_owned(),
            "A generic architecture would use a queue.".to_owned(),
        )])
        .build();
        assert!(!package.has_personal_evidence());
        let messages = synthesis_messages(&package);
        assert!(messages[0].1.contains("never personal evidence"));
        assert!(messages[0].1.contains("without inventing an anecdote"));
        assert!(messages[1].1.contains("NO CANDIDATE EVIDENCE"));
    }

    #[test]
    fn grounded_specialist_kinds_are_enabled_in_phase_five() {
        let decision = OrchestrationDecision {
            tasks: vec![SpecialistTask {
                task_id: "screen".to_owned(),
                kind: SpecialistKind::Screen,
                objective: "Read the screen".to_owned(),
            }],
        };
        assert_eq!(
            decision
                .validate_and_bound(3)
                .expect("screen specialist is supported")
                .tasks[0]
                .kind,
            SpecialistKind::Screen
        );
    }

    #[test]
    fn unsupported_personal_claim_binding_is_rejected() {
        let task = task("evidence", "ground a claim");
        let report = SpecialistReport {
            run_id: 1,
            question_revision: 2,
            task_id: task.task_id.clone(),
            kind: task.kind,
            findings: vec!["Candidate claim".to_owned()],
            caveats: Vec::new(),
            personal_claims: vec![PersonalClaimBinding {
                claim: "I led the migration".to_owned(),
                evidence_call_ids: vec!["missing".to_owned()],
                source: "vault".to_owned(),
            }],
        };
        assert!(report
            .validate(1, 2, &task, &HashSet::new(), &HashSet::new())
            .is_err());
    }
}
