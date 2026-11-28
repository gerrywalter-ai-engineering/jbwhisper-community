//! Run-owned adapter from Responses developer function calls to the local tool
//! executor.
//!
//! The provider owns hosted collaboration actions. This adapter resolves only
//! the explicit application allow-list, validates its strict arguments, spends
//! the shared run budget, and delegates every accepted call to
//! [`crate::tools::execute`].

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager as _};
use tokio::sync::Mutex;

use crate::answer::supervisor::{RunCancellation, ToolCallClaim};
use crate::config::ModelRole;
use crate::context::{EvidenceSource, PackedEvidence};
use crate::error::{AppError, Result};
use crate::llm::ResponsesToolHandler;
use crate::privacy::{Outbound, Outcome, Provenance, ToolOutputProvenance};
use crate::speaker::session_label_is_candidate_evidence;
use crate::state::AppState;
use crate::tools::{self, ToolCall, ToolName};

const TOOL_TIMEOUT: Duration = Duration::from_millis(1_500);
const MAX_RESULT_CHARACTERS: usize = 12_000;

#[derive(Debug, Clone)]
struct ToolArtifactLease {
    run_id: u64,
    question_revision: u64,
    selected_display: Option<String>,
    screen_tool: bool,
    vault_tool: bool,
    screen_frame: Option<(String, String)>,
    screen_analysis_key: Option<crate::vision::AnalysisKey>,
    tool_name: String,
    result_items: usize,
    result_chars: usize,
}

/// The only production adapter for developer-defined Responses functions.
pub struct RunResponsesToolHandler {
    app: AppHandle,
    run_id: u64,
    question_revision: u64,
    cancellation: RunCancellation,
    injection_leases: Mutex<HashMap<(String, String, String), ToolArtifactLease>>,
    seen_call_ids: Mutex<HashSet<(String, String)>>,
    audited_injections: Mutex<HashSet<(String, String, String)>>,
    tool_evidence: Mutex<Vec<PackedEvidence>>,
}

impl std::fmt::Debug for RunResponsesToolHandler {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RunResponsesToolHandler")
            .field("run_id", &self.run_id)
            .field("question_revision", &self.question_revision)
            .finish_non_exhaustive()
    }
}

impl RunResponsesToolHandler {
    pub(crate) fn app_handle(&self) -> &AppHandle {
        &self.app
    }

    pub(crate) async fn validated_evidence_snapshot(&self) -> Vec<PackedEvidence> {
        let leases = self
            .injection_leases
            .lock()
            .await
            .iter()
            .map(|((agent, call_id, _), lease)| (agent.clone(), call_id.clone(), lease.clone()))
            .collect::<Vec<_>>();
        let mut invalid_prefixes = Vec::new();
        for (agent, call_id, lease) in leases {
            if self.validate_lease(&lease).await.is_err() {
                invalid_prefixes.push(format!("tool_{agent}_{call_id}"));
            }
        }
        self.tool_evidence
            .lock()
            .await
            .iter()
            .filter(|item| {
                !invalid_prefixes
                    .iter()
                    .any(|prefix| item.id.starts_with(prefix))
            })
            .cloned()
            .collect()
    }

    async fn retain_evidence(&self, agent: &str, call_id: &str, name: ToolName, content: &str) {
        let mut evidence = self.tool_evidence.lock().await;
        if name.reads_vault() {
            evidence.push(PackedEvidence {
                id: format!("tool_{agent}_{call_id}"),
                source: EvidenceSource::Vault,
                origin: format!("{} via {agent}", name.as_str()),
                text: content.to_owned(),
                supports_personal_claim: true,
            });
        } else if name.reads_session() {
            for (index, line) in content.lines().enumerate() {
                let trimmed = line.trim_start_matches("- ");
                let label = rendered_session_label(trimmed);
                let supports_personal_claim =
                    label.is_some_and(session_label_is_candidate_evidence);
                let (source, origin) = if supports_personal_claim {
                    (EvidenceSource::Session, label.unwrap_or("candidate"))
                } else {
                    (EvidenceSource::SemanticQuestion, "session context")
                };
                evidence.push(PackedEvidence {
                    id: format!("tool_{agent}_{call_id}_{index}"),
                    source,
                    origin: origin.to_owned(),
                    text: trimmed.to_owned(),
                    supports_personal_claim,
                });
            }
        } else if name.reads_screen() {
            evidence.push(PackedEvidence {
                id: format!("tool_{agent}_{call_id}"),
                source: EvidenceSource::Screen,
                origin: "validated selected-display tool".to_owned(),
                text: content.to_owned(),
                supports_personal_claim: false,
            });
        }
    }

    pub fn new(
        app: &AppHandle,
        run_id: u64,
        question_revision: u64,
        cancellation: RunCancellation,
    ) -> Self {
        Self {
            app: app.clone(),
            run_id,
            question_revision,
            cancellation,
            injection_leases: Mutex::new(HashMap::new()),
            seen_call_ids: Mutex::new(HashSet::new()),
            audited_injections: Mutex::new(HashSet::new()),
            tool_evidence: Mutex::new(Vec::new()),
        }
    }

    async fn lease(&self, name: ToolName) -> Result<ToolArtifactLease> {
        let state = self.app.state::<AppState>();
        if self.cancellation.is_cancelled()
            || !state
                .runs
                .authorizes_artifact(self.run_id, self.question_revision)
                .await
        {
            return Err(AppError::cancelled("tool call belongs to a stale run"));
        }
        if !state.conversation.is_running().await {
            return Err(AppError::cancelled(
                "tool call belongs to a stopped interview session",
            ));
        }
        let latest = state
            .conversation
            .latest()
            .ok_or_else(|| AppError::cancelled("conversation authority is unavailable"))?;
        if latest.question_revision != self.question_revision {
            return Err(AppError::cancelled(
                "tool call question revision is no longer current",
            ));
        }
        let config = state.config().await;
        let screen_tool = name.reads_screen();
        let vault_tool = name.reads_vault();
        if vault_tool && !config.privacy.allow_vault_access {
            return Err(AppError::validation(
                "vault-tool privacy authority is disabled",
            ));
        }
        // Two authorities, not one. The privacy setting above is this machine
        // saying whether the notes may be read at all; this is the session
        // saying whether the candidate's own history may be brought into this
        // particular interview. An interview can legitimately permit a
        // generated answer and not permit it to be grounded in a private vault.
        if vault_tool {
            crate::compliance::ComplianceGate::require(
                &self.app,
                crate::compliance::Capability::Rag,
            )
            .await?;
        }
        if screen_tool && (!config.features.vision || !config.privacy.allow_screen_capture) {
            return Err(AppError::validation(
                "screen-tool privacy authority is disabled",
            ));
        }
        Ok(ToolArtifactLease {
            run_id: self.run_id,
            question_revision: self.question_revision,
            selected_display: config.overlay.ticker.display,
            screen_tool,
            vault_tool,
            screen_frame: None,
            screen_analysis_key: None,
            tool_name: name.as_str().to_owned(),
            result_items: 0,
            result_chars: 0,
        })
    }

    async fn audit_outbound_tool_result(&self, lease: &ToolArtifactLease) {
        let state = self.app.state::<AppState>();
        let config = state.config().await;
        if !config.privacy.outbound_inspector {
            return;
        }
        let Ok(model) = config.models.resolve(ModelRole::UnderstandingOrchestrator) else {
            return;
        };
        let id = state.inspector.record(Outbound {
            role: ModelRole::UnderstandingOrchestrator,
            provider: model.provider,
            model: model.model.clone(),
            used_fallback: false,
            provenance: Provenance {
                tool_outputs: vec![ToolOutputProvenance {
                    tool: lease.tool_name.clone(),
                    source: lease
                        .tool_name
                        .parse::<ToolName>()
                        .map_or("refusal", provenance)
                        .to_owned(),
                    items: lease.result_items,
                    chars: lease.result_chars,
                }],
                ..Provenance::default()
            },
            messages: 1,
            prompt_chars: lease.result_chars,
            payload: None,
        });
        state.inspector.complete(
            id,
            Outcome::Succeeded {
                latency_ms: 0,
                prompt_tokens: None,
                completion_tokens: None,
            },
        );
    }

    async fn validate_lease(&self, lease: &ToolArtifactLease) -> Result<()> {
        let state = self.app.state::<AppState>();
        if self.cancellation.is_cancelled()
            || lease.run_id != self.run_id
            || lease.question_revision != self.question_revision
            || !state
                .runs
                .authorizes_artifact(lease.run_id, lease.question_revision)
                .await
        {
            return Err(AppError::cancelled("tool artifact lease is stale"));
        }
        if !state.conversation.is_running().await
            || state
                .conversation
                .latest()
                .is_none_or(|reading| reading.question_revision != lease.question_revision)
        {
            return Err(AppError::cancelled(
                "tool artifact session or question authority changed",
            ));
        }
        if lease.screen_tool {
            let config = state.config().await;
            if !config.features.vision
                || !config.privacy.allow_screen_capture
                || config.overlay.ticker.display != lease.selected_display
            {
                return Err(AppError::validation(
                    "screen display or privacy authority changed",
                ));
            }
            if let Some((display, frame_hash)) = lease.screen_frame.as_ref() {
                let current = state
                    .screen_context
                    .latest_metadata_on_selected_display(Some(display.as_str()));
                if current.as_ref().is_none_or(|frame| {
                    frame.display.as_str() != display.as_str()
                        || frame.frame_hash.as_str() != frame_hash.as_str()
                }) {
                    return Err(AppError::validation(
                        "screen frame artifact changed before injection",
                    ));
                }
            }
            if let Some(key) = lease.screen_analysis_key.as_ref() {
                let context = state.screen_context.context_on_selected_display(
                    key.question_revision,
                    key.fidelity,
                    Some(key.display.as_str()),
                );
                let Some(context) = context.filter(|context| &context.key == key) else {
                    return Err(AppError::validation(
                        "screen analysis artifact changed before injection",
                    ));
                };
                if !crate::vision::cache::validate_context_authority(&state, &context).await {
                    return Err(AppError::validation(
                        "screen analysis authority changed before injection",
                    ));
                }
            }
        }
        if lease.vault_tool && !state.config().await.privacy.allow_vault_access {
            return Err(AppError::validation(
                "vault privacy authority changed before injection",
            ));
        }
        Ok(())
    }

    fn structured_refusal(
        &self,
        agent: &str,
        call_id: &str,
        name: &str,
        status: &str,
        message: impl Into<String>,
    ) -> String {
        json!({
            "ok": false,
            "status": status,
            "call_id": call_id,
            "requesting_agent": agent,
            "run_id": self.run_id,
            "question_revision": self.question_revision,
            "tool": name,
            "items": 0,
            "content": message.into(),
        })
        .to_string()
    }

    async fn execute_inner(
        &self,
        agent: &str,
        call_id: &str,
        name: &str,
        arguments: &str,
    ) -> String {
        if !self
            .seen_call_ids
            .lock()
            .await
            .insert((agent.to_owned(), call_id.to_owned()))
        {
            return self.structured_refusal(
                agent,
                call_id,
                name,
                "duplicate_call_id",
                "This function call identifier was already observed and was not executed again.",
            );
        }
        let Ok(tool_name) = name.parse::<ToolName>() else {
            return self.structured_refusal(
                agent,
                call_id,
                name,
                "unknown_tool",
                "Only registered local read tools are available.",
            );
        };
        if !ToolName::APPROVED_RESPONSES.contains(&tool_name) {
            return self.structured_refusal(
                agent,
                call_id,
                name,
                "tool_not_approved",
                "This registered tool is not approved for Responses orchestration.",
            );
        }
        let arguments: Value = match serde_json::from_str(arguments) {
            Ok(arguments) => arguments,
            Err(_error) => {
                return self.structured_refusal(
                    agent,
                    call_id,
                    name,
                    "invalid_arguments",
                    "Tool arguments were not valid JSON.",
                );
            }
        };
        if let Err(_error) = tool_name.validate_arguments(&arguments) {
            return self.structured_refusal(
                agent,
                call_id,
                name,
                "invalid_arguments",
                "Tool arguments did not match the approved local schema.",
            );
        }

        let mut lease = match self.lease(tool_name).await {
            Ok(lease) => lease,
            Err(_error) => {
                return self.structured_refusal(
                    agent,
                    call_id,
                    name,
                    "stale_or_unauthorized",
                    "Tool authority was stale or disabled before execution.",
                );
            }
        };
        match self
            .app
            .state::<AppState>()
            .runs
            .claim_tool_call_for(self.run_id, self.question_revision)
            .await
        {
            ToolCallClaim::Reserved => {}
            ToolCallClaim::BudgetExhausted => {
                lease.screen_tool = false;
                lease.vault_tool = false;
                lease.screen_frame = None;
                lease.screen_analysis_key = None;
                self.injection_leases.lock().await.insert(
                    (agent.to_owned(), call_id.to_owned(), name.to_owned()),
                    lease,
                );
                return self.structured_refusal(
                    agent,
                    call_id,
                    name,
                    "budget_exhausted",
                    "The six-call local tool budget for this question revision is exhausted.",
                );
            }
            ToolCallClaim::StaleRun => {
                return self.structured_refusal(
                    agent,
                    call_id,
                    name,
                    "stale_or_unauthorized",
                    "The run lost authority before tool execution.",
                );
            }
        }

        let call = ToolCall::new(call_id, name, arguments);
        let outcome = tokio::select! {
            biased;
            () = self.cancellation.cancelled() => {
                return self.structured_refusal(
                    agent,
                    call_id,
                    name,
                    "stale_or_unauthorized",
                    "The run was cancelled during tool execution.",
                );
            }
            outcome = tools::execute(&self.app, &call, TOOL_TIMEOUT) => outcome,
        };
        if let Some(artifact) = outcome.screen_artifact.as_ref() {
            lease.screen_frame = Some((
                artifact.frame.display.clone(),
                artifact.frame.frame_hash.clone(),
            ));
            lease.screen_analysis_key.clone_from(&artifact.analysis_key);
        }
        lease.result_items = outcome.items;
        lease.result_chars = outcome.content.chars().count().min(MAX_RESULT_CHARACTERS);
        if let Err(_error) = self.validate_lease(&lease).await {
            return self.structured_refusal(
                agent,
                call_id,
                name,
                "stale_result",
                "Tool authority changed before the result could be used.",
            );
        }
        if outcome.ok {
            self.retain_evidence(agent, call_id, tool_name, &outcome.content)
                .await;
        }
        self.injection_leases.lock().await.insert(
            (agent.to_owned(), call_id.to_owned(), name.to_owned()),
            lease,
        );

        let (content, truncated) = bounded(&outcome.content, MAX_RESULT_CHARACTERS);
        json!({
            "ok": outcome.ok,
            "status": if outcome.ok { "completed" } else { "tool_failed" },
            "call_id": call_id,
            "requesting_agent": agent,
            "run_id": self.run_id,
            "question_revision": self.question_revision,
            "tool": name,
            "items": outcome.items,
            "elapsed_ms": outcome.elapsed_ms,
            "content": content,
            "truncated": truncated,
            "provenance": {
                "source": provenance(tool_name),
                "personal_evidence_scope": personal_evidence_scope(tool_name),
            },
        })
        .to_string()
    }
}

#[async_trait]
impl ResponsesToolHandler for RunResponsesToolHandler {
    async fn execute(
        &self,
        agent: &str,
        call_id: &str,
        name: &str,
        arguments: &str,
    ) -> Result<String> {
        Ok(self.execute_inner(agent, call_id, name, arguments).await)
    }

    async fn validate_injection(&self, agent: &str, call_id: &str, name: &str) -> Result<()> {
        let key = (agent.to_owned(), call_id.to_owned(), name.to_owned());
        let lease = self.injection_leases.lock().await.get(&key).cloned();
        if let Some(lease) = lease {
            self.validate_lease(&lease).await?;
            if self.audited_injections.lock().await.insert(key) {
                self.audit_outbound_tool_result(&lease).await;
            }
            return Ok(());
        }

        // Invalid/unknown calls have no derived artifact, but their structured
        // refusal still belongs to the exact active run and may be injected so
        // the requesting agent can recover. Never turn an unknown name into an
        // executable local action.
        let state = self.app.state::<AppState>();
        if self.cancellation.is_cancelled()
            || !state
                .runs
                .authorizes_artifact(self.run_id, self.question_revision)
                .await
        {
            return Err(AppError::cancelled(
                "tool refusal lost run authority before injection",
            ));
        }
        if self.audited_injections.lock().await.insert(key) {
            self.audit_outbound_tool_result(&ToolArtifactLease {
                run_id: self.run_id,
                question_revision: self.question_revision,
                selected_display: None,
                screen_tool: false,
                vault_tool: false,
                screen_frame: None,
                screen_analysis_key: None,
                tool_name: name.to_owned(),
                result_items: 0,
                result_chars: 0,
            })
            .await;
        }
        Ok(())
    }

    async fn acquire_injection_authority(
        &self,
        agent: &str,
        call_id: &str,
        name: &str,
    ) -> Result<Box<dyn Send>> {
        let state = self.app.state::<AppState>();
        let authority = state.lock_config_mutation_owned().await;
        self.validate_injection(agent, call_id, name).await?;
        Ok(Box::new(authority))
    }
}

fn rendered_session_label(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let rest = line.strip_prefix('[')?;
    let (label, _) = rest.split_once(']')?;
    Some(label.trim())
}

fn provenance(name: ToolName) -> &'static str {
    match name {
        ToolName::SearchVault
        | ToolName::SearchVaultMulti
        | ToolName::GetNote
        | ToolName::GetNoteSection
        | ToolName::GetCandidateProfile
        | ToolName::GetProjectContext => "vault",
        ToolName::SearchSession | ToolName::GetRecentTurns | ToolName::GetPreviousQuestions => {
            "session"
        }
        ToolName::GetCurrentScreenContext | ToolName::CaptureSelectedScreen => "screen",
    }
}

fn personal_evidence_scope(name: ToolName) -> &'static str {
    match name {
        ToolName::SearchVault
        | ToolName::SearchVaultMulti
        | ToolName::GetNote
        | ToolName::GetNoteSection
        | ToolName::GetCandidateProfile
        | ToolName::GetProjectContext => "candidate_vault",
        ToolName::SearchSession | ToolName::GetRecentTurns => {
            "mixed_session_use_only_candidate_labelled_lines"
        }
        ToolName::GetPreviousQuestions
        | ToolName::GetCurrentScreenContext
        | ToolName::CaptureSelectedScreen => "none",
    }
}

fn bounded(text: &str, maximum: usize) -> (String, bool) {
    if text.chars().count() <= maximum {
        return (text.to_owned(), false);
    }
    let mut value = text.chars().take(maximum).collect::<String>();
    value.push_str("\n…(tool result truncated)");
    (value, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn result_bounds_are_explicit_and_unicode_safe() {
        let (value, truncated) = bounded(&"é".repeat(20), 7);
        assert!(truncated);
        assert!(value.starts_with(&"é".repeat(7)));
        assert!(value.ends_with("(tool result truncated)"));
    }

    #[test]
    fn hosted_collaboration_actions_are_not_registered_tools() {
        for action in [
            "spawn_agent",
            "send_message",
            "followup_task",
            "wait_agent",
            "interrupt_agent",
            "list_agents",
        ] {
            assert!(action.parse::<ToolName>().is_err());
        }
    }

    #[test]
    fn call_identity_is_scoped_to_requesting_agent() {
        let mut seen = HashSet::new();
        assert!(seen.insert(("/root".to_owned(), "call_1".to_owned())));
        assert!(seen.insert(("/root/evidence".to_owned(), "call_1".to_owned())));
        assert!(!seen.insert(("/root".to_owned(), "call_1".to_owned())));
    }
}
