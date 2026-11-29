//! The interview loop.
//!
//! ```text
//!   question ─► retrieval loop ─► context package ─► answer (streaming)
//! ```
//!
//! This is the path the specification calls the minimum product intelligence
//! loop, end to end. Everything it touches has already been built and tested in
//! isolation; what this adds is the ordering, the versioning that keeps a stale
//! answer off the screen, and the decision about *when* to run at all.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};

use serde::Serialize;
use tauri::{AppHandle, Emitter as _, Manager as _};

use crate::answer::diagram;
use crate::answer::engine::{
    AnswerDelta, AnswerDone, AnswerError, AnswerStarted, AnswerVariant, Generation,
};
use crate::answer::escalation;
use crate::answer::orchestration;
use crate::answer::supervisor::RunTimings;
use crate::answer::workspace::{self, Announce};
use crate::benchmark::Stage;
use crate::config::{OrchestrationMode, Provider};
use crate::context::ContextBuilder;
use crate::conversation::{InterviewState, QuestionStatus};
use crate::error::Result;
use crate::retrieval::{retrieval_loop, AnswerMode};
use crate::session::workspace::Part;
use crate::session::SessionEvent;
use crate::state::AppState;

/// What one run produced, for diagnostics.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AnswerRun {
    pub version: u64,
    pub question: String,
    /// The rest of the turn, when more than one thing was asked. Carried so the
    /// vault note records what was actually asked rather than only its head.
    pub also_asked: Vec<String>,
    pub answer: String,
    pub evidence_used: usize,
    /// Candidates that were already on the table when the question finished.
    pub warmed_candidates: usize,
    pub escalation: escalation::EscalationDecision,
    pub retrieval_ms: u64,
    pub total_ms: u64,
    /// Who asked, when the interviewers could be told apart. Kept so the
    /// stored exchange records it.
    #[serde(skip)]
    asker: Option<String>,
    /// Session-only metadata retained until post-DONE bookkeeping completes.
    #[serde(skip)]
    grounded: bool,
    #[serde(skip)]
    evidence_ids: Vec<String>,
}

/// Whether this reading is worth answering.
///
/// Answering a half-formed question wastes the budget on a guess that the next
/// reading will invalidate; answering a statement produces a reply to something
/// nobody asked.
pub fn should_answer(state: &InterviewState) -> bool {
    state.question_status == QuestionStatus::Complete && state.has_question()
}

/// Supervisor-owned entry point. The run/version is allocated synchronously
/// before this future is spawned, so an older task cannot start late and claim
/// authority over a newer semantic question.
pub async fn answer_question(
    app: &AppHandle,
    run_id: u64,
    state: &InterviewState,
    conversation: &str,
    question_revision: u64,
    version: u64,
    cancellation: &crate::answer::supervisor::RunCancellation,
) -> Result<AnswerRun> {
    use crate::conversation::memory::{self, ConversationStore};
    let app_state = app.state::<AppState>();
    // Capture one namespace for the whole operation. A vault switch may cancel
    // this turn, but may never redirect its state or evidence into another vault.
    let identity = app_state.vault.identity().ok();
    let session_id = app_state.session.read().await.as_ref().map(|session| {
        blake3::hash(session.path().to_string_lossy().as_bytes())
            .to_hex()
            .to_string()
    });
    let store = identity
        .as_ref()
        .map(|id| {
            let store = ConversationStore::open(&app_state.vault.conversation_path()?, id)?;
            Ok::<_, crate::error::AppError>(match session_id.clone() {
                Some(id) => store.with_conversation(id),
                None => store,
            })
        })
        .transpose()?;
    let history = store
        .as_ref()
        .map(|s| s.recent(1))
        .transpose()?
        .unwrap_or_default();
    let original = state.active_question.as_deref().unwrap_or(conversation);
    let mut turn = store
        .as_ref()
        .map(|s| s.begin(original, &state.topics))
        .transpose()?;
    let mut resolved_state = state.clone();
    let follows =
        state.intent == crate::conversation::Intent::FollowUp || memory::is_follow_up(original);
    let mut contextual_conversation = original.to_owned();
    if follows && !history.is_empty() {
        let config = app_state.config().await;
        let resolution = tokio::select! {
            biased;
            () = cancellation.cancelled() => Err(crate::error::AppError::cancelled("query resolution cancelled")),
            value = memory::resolve(&app_state.llm, &config, &app_state.secrets, original, &history, conversation) => value,
        };
        let (question, unresolved, entities) = match resolution {
            Ok(value) => (value.question, value.unresolved_references, value.entities),
            Err(error) => {
                // A failed rewrite does not send isolated pronouns into search.
                let context = history
                    .last()
                    .map(|p| {
                        format!(
                            "{}; documents: {}; topics: {}",
                            p.resolved_question,
                            p.active_documents.join(", "),
                            p.topics.join(", ")
                        )
                    })
                    .unwrap_or_default();
                (
                    format!("{original} (parent topic: {context})"),
                    vec![format!("reference resolution failed: {error}")],
                    Vec::new(),
                )
            }
        };
        contextual_conversation.clone_from(&question);
        if !crate::retrieval::overview::is_overview(original) {
            resolved_state.intent = crate::conversation::Intent::FollowUp;
        }
        resolved_state.active_question = Some(question.clone());
        if let Some(first) = resolved_state.questions.first_mut() {
            first.question.clone_from(&question);
        }
        if history
            .last()
            .is_some_and(|p| !p.active_documents.is_empty())
        {
            resolved_state.needs_rag = true;
            resolved_state.needs_session_memory = true;
        }
        if let Some(turn) = turn.as_mut() {
            turn.resolved_question = question;
            turn.unresolved_references = unresolved;
            turn.active_entities = entities;
        }
    } else if let Some(turn) = turn.as_mut() {
        // A new standalone subject starts with fresh document scope.
        turn.active_documents.clear();
        turn.active_entities.clear();
    }
    if let (Some(store), Some(turn)) = (&store, turn.as_mut()) {
        turn.status = "retrieving".into();
        store.save(turn)?;
    }
    if identity != app_state.vault.identity().ok() {
        return Err(crate::error::AppError::cancelled(
            "vault changed while resolving the conversation",
        ));
    }
    let result = answer_question_inner(
        app,
        run_id,
        &resolved_state,
        &contextual_conversation,
        question_revision,
        version,
        cancellation,
    )
    .await;
    if let (Some(store), Some(turn)) = (&store, turn.as_mut()) {
        match &result {
            Ok(answer) => {
                turn.answer.clone_from(&answer.answer);
                turn.resolved_question.clone_from(&answer.question);
                turn.status = "complete".into();
                // Only source chunks from this same active vault can become
                // reusable evidence. Generated answer files cannot ground turns.
                if identity == app_state.vault.identity().ok() {
                    let index = app_state.vault.store();
                    for id in &answer.evidence_ids {
                        if let Some(chunk) = index.chunk_by_id(id)? {
                            if !crate::context::is_generated_answer(&chunk.path) {
                                turn.evidence_ids.push(chunk.id.clone());
                                turn.source_references.push(format!(
                                    "{} > {} [{}]",
                                    chunk.path,
                                    chunk.heading_path.join(" > "),
                                    chunk.id
                                ));
                                if !turn.active_documents.contains(&chunk.path) {
                                    turn.active_documents.push(chunk.path);
                                }
                            }
                        }
                    }
                } else {
                    turn.status = "cancelled_vault_changed".into();
                }
            }
            Err(error) => {
                turn.status = "failed".into();
                turn.answer = error.to_string();
            }
        }
        store.save(turn)?;
    }
    result
}

async fn answer_question_inner(
    app: &AppHandle,
    run_id: u64,
    state: &InterviewState,
    conversation: &str,
    question_revision: u64,
    version: u64,
    cancellation: &crate::answer::supervisor::RunCancellation,
) -> Result<AnswerRun> {
    let began = std::time::Instant::now();
    let app_state = app.state::<AppState>();
    let config = app_state.config().await;
    // The live switches, once, for this whole turn. A toggle from here on
    // applies to the next question and never to an answer being written.
    let switches = app_state.interview.switches();

    if cancellation.is_cancelled() {
        return Err(crate::error::AppError::cancelled("answer run cancelled"));
    }

    // From here until the overlay draws something, someone is waiting with
    // nothing to read. That is the interval the reader actually experiences.
    app_state.visible_answer.begin(version, began);

    let question = state
        .active_question
        .clone()
        .unwrap_or_else(|| conversation.to_owned());
    // Kept with the answer for repeat matching: the active question can be
    // just the last sentence of what was asked.
    if let Some(goal) = state.answer_goal.as_deref() {
        app_state.interview.note_goal(version, goal);
    }

    // Asked before in this interview and answered from the notes: served from
    // the record before anything is searched. No search, no model call (spec
    // §9.13); the search is still on the record, as answered from it (§9.11).
    // Only when every ask in this reading was answered before: the reader can
    // keep an answered question at the head of its list while a new task
    // follows it, and serving the old answer then answered the coding task
    // with the architecture answer (live run).
    let unanswered: Vec<&str> = state
        .questions
        .iter()
        .map(|ask| ask.question.as_str())
        .filter(|ask| app_state.interview.answered_before(ask).is_none())
        .collect();
    let every_ask_answered = unanswered.is_empty();
    if !every_ask_answered && app_state.interview.answered_before(&question).is_some() {
        // A repeat that is answered again: which ask kept it from the record.
        tracing::info!(target: "answer", version, ?unanswered, "a known question with a new ask beside it; answering, not serving from the record");
    }
    // The active question re-read in other words ("…architecture of a token
    // bucket rate limiter") may not match, while every ask beside it does:
    // then the answer those asks were given is the one.
    if let Some(cached) = every_ask_answered
        .then(|| {
            app_state
                .interview
                .answered_before(&question)
                .or_else(|| {
                    state
                        .questions
                        .iter()
                        .find_map(|ask| app_state.interview.answered_before(&ask.question))
                })
                .or_else(|| {
                    state
                        .answer_goal
                        .as_deref()
                        .and_then(|goal| app_state.interview.answered_before(goal))
                })
        })
        .flatten()
    {
        // Shown only where an answer may be shown at all: a stored answer is
        // still an answer, and Restricted Live permits none.
        crate::compliance::ComplianceGate::require(app, crate::compliance::Capability::LiveAnswer)
            .await?;
        let kind = crate::retrieval::kind::classify(&question);
        let served = cancellation.emit_if_active(|| {
            let opened = app_state.interview.search(
                version,
                &question,
                kind,
                crate::session::repo::SearchRecord {
                    raw: question.clone(),
                    query: question.clone(),
                    mode: "repository".to_owned(),
                    from_cache: true,
                    index_revision: workspace::index_revision(&app_state),
                    ..Default::default()
                },
            );
            workspace::turn_committed(app, opened.as_ref());
            let _ = workspace::started(
                app,
                &AnswerStarted {
                    version,
                    variant: AnswerVariant::Original,
                    question: question.clone(),
                    answer_mode: AnswerMode::RagDominant,
                    provider: "interview".to_owned(),
                    model: format!("answered at Q{}", cached.turn_id),
                    grounded: true,
                },
                Announce {
                    evidence_only: true,
                    from_cache: true,
                    ..Announce::default()
                },
            );
            let _ = workspace::done(
                app,
                &AnswerDone {
                    version,
                    variant: AnswerVariant::Original,
                    text: cached.text.clone(),
                    first_token_ms: 0,
                    total_ms: began.elapsed().as_millis() as u64,
                },
                "",
            );
        });
        if served.is_none() {
            return Err(crate::error::AppError::cancelled("answer run cancelled"));
        }
        app_state.answer.finish_owned(version, false);
        tracing::info!(target: "answer", version, turn = cached.turn_id, "a repeated question, answered from the record before any search");
        return Ok(AnswerRun {
            version,
            question,
            also_asked: Vec::new(),
            answer: cached.text,
            evidence_used: 0,
            warmed_candidates: 0,
            escalation: escalation::EscalationDecision::served_from_record(),
            asker: None,
            retrieval_ms: 0,
            total_ms: began.elapsed().as_millis() as u64,
            grounded: true,
            evidence_ids: Vec::new(),
        });
    }

    // Whatever preparation found while this was still being asked. The pool is
    // claimed by semantic question revision rather than by how the finished
    // wording reads, so a pool warmed for an abandoned question cannot leak
    // into the next answer. Taking it also clears it.
    //
    // A search that is nearly back is worth the short wait it needs — that is
    // what starting it early bought. Cancellation still wins immediately: a
    // superseded question must not sit here holding the bound.
    let warm = if config.features.speculative_retrieval {
        let bound = RunTimings::from(config.latency).preparation;
        let settled = tokio::select! {
            biased;
            () = cancellation.cancelled() => {
                return Err(crate::error::AppError::cancelled("preparation cancelled"));
            }
            settled = app_state.speculation.settle(bound) => settled,
        };
        if !settled {
            tracing::info!(
                target: "retrieval",
                question_revision,
                bound_ms = bound.as_millis() as u64,
                "preparation outran its bound; answering with what completed"
            );
        }
        app_state
            .speculation
            .take_for(question_revision)
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let retrieval_future = retrieval_loop::run(
        &app_state.llm,
        &app_state.vault,
        &config,
        &app_state.secrets,
        state,
        conversation,
        warm,
    );
    // Retrieval is bounded by the run's first-token deadline, not by the run's
    // hard one. Left unbounded it will happily spend the entire budget looking
    // for notes that are not there — planning, two passes, nothing found — and
    // the run is then killed at twelve seconds having produced nothing at all.
    //
    // That is the worst possible trade. An answer without the candidate's own
    // evidence is still a useful answer, and the prompt already refuses to
    // claim personal experience it cannot support, so the failure mode of
    // continuing is honest. The failure mode of waiting is silence.
    let retrieval_deadline =
        if state.needs_rag || crate::retrieval::overview::is_overview(&question) {
            None // local structural retrieval must not be replaced with an ungrounded fast answer
        } else {
            app_state.runs.ttft_deadline(run_id).await
        };
    let retrieval = tokio::select! {
        biased;
        () = cancellation.cancelled() => {
            return Err(crate::error::AppError::cancelled("retrieval cancelled"));
        }
        () = orchestration::elapsed_at(retrieval_deadline) => {
            tracing::warn!(
                target: "retrieval",
                question_revision,
                "retrieval outran the first-token deadline; answering without it"
            );
            retrieval_loop::RetrievalResult::abandoned(state)
        }
        result = retrieval_future => match result {
            Ok(result) => result,
            // No vault attached (always so in the Community Edition, where the
            // Second Brain is a Pro feature): answer without the person's notes
            // rather than not at all. The prompt already refuses to claim
            // experience it cannot support.
            Err(error) if !app_state.vault.is_configured() => {
                tracing::info!(target: "retrieval", %error, "no vault attached; answering without notes");
                let mut without = retrieval_loop::RetrievalResult::abandoned(state);
                without.plan.needs_rag = false;
                without.plan.answer_mode = AnswerMode::ModelOnly;
                without
            }
            Err(error) => return Err(error),
        },
    };

    // The vault is searched for every question. When the loop took its
    // model-only fast path nothing was searched, so a bounded local search
    // runs here instead: keyword at once, hybrid within the grounding budget,
    // answered from the interview repository when this query was searched
    // before. Notes found this way reach the answer like any others.
    let mut retrieval = retrieval;
    let mut quick_search = None;
    if retrieval.passes.is_empty()
        && retrieval.evidence.is_empty()
        && config.privacy.allow_vault_access
    {
        // Bounded by the target, not the hard limit: this is the general
        // question the planner sent straight to the model, and the semantic
        // side waiting out 900 ms would slow every one of them down.
        let mut bounded = config.clone();
        bounded.live.grounding_max_ms = bounded.live.grounding_target_ms;
        let (grounding, from_cache) =
            crate::live::ground::ground_in_interview(&app_state, &bounded, &question).await;
        if cancellation.is_cancelled() {
            return Err(crate::error::AppError::cancelled("vault search cancelled"));
        }
        if grounding.grounded {
            retrieval.evidence.clone_from(&grounding.candidates);
            retrieval.plan.needs_rag = true;
            if retrieval.plan.answer_mode == AnswerMode::ModelOnly {
                retrieval.plan.answer_mode = AnswerMode::Hybrid;
            }
        }
        quick_search = Some((grounding, from_cache));
    }

    // Two different waits: how long before there was anything to judge, and
    // how long the judging took. Only recorded when the loop actually searched
    // — a plan that needed no notes did not spend this time.
    if retrieval.plan.needs_rag {
        app_state
            .benchmarks
            .record(Stage::QuestionToRetrieval, retrieval.first_candidates_ms);
        app_state.benchmarks.record(
            Stage::RetrievalToEvidence,
            retrieval
                .elapsed_ms
                .saturating_sub(retrieval.first_candidates_ms),
        );
    }

    let (mut package, screen_authority) = build_package(
        app,
        &config,
        &retrieval,
        &question,
        question_revision,
        state,
    )
    .await;
    if let Some(screen) = screen_authority.as_ref() {
        let key = serde_json::to_string(&screen.key)
            .unwrap_or_else(|_| format!("screen-revision-{question_revision}"));
        if !app_state
            .runs
            .set_screen_artifact(run_id, question_revision, key)
            .await
        {
            return Err(crate::error::AppError::cancelled(
                "screen artifact lost run authority before fusion",
            ));
        }
    }

    // The capability this particular question needs, now that retrieval has
    // chosen a mode.
    //
    // Coding is gated separately from speech because they are separately
    // authorisable: an interview may permit a spoken answer and not a written
    // solution, or the reverse. A refusal here is a policy outcome rather than
    // a provider failure, and it happens before a single generation request is
    // built — which is the property the acceptance suite checks.
    let needed = if package.answer_mode == AnswerMode::Coding {
        crate::compliance::Capability::CodingAnswer
    } else {
        crate::compliance::Capability::LiveAnswer
    };
    let admission = crate::compliance::ComplianceGate::require(app, needed).await?;

    // The decision travels with the request from here on. Every provider call
    // this run makes is built from `package`, so attaching it once means the
    // inspector can answer "under what authority did this leave the machine"
    // for all of them without each call site remembering to say so.
    //
    // Identifiers only, and local: the fields are for the inspector and the
    // audit log, and nothing in them is put in the request body.
    package.compliance = Some(
        admission.provenance(
            app_state
                .compliance_session()
                .await
                .map(|authorization| authorization.session_id),
        ),
    );

    // How much thinking this question deserves. Decided after retrieval, so
    // the evidence that came back — or did not — counts towards it.
    let escalated = escalation::decide(&config, state, &retrieval);

    // On the record before anything is generated: what was searched, and the
    // notes this answer is given. The notes are shown at once — the first
    // readable line costs no model latency.
    let index_revision = workspace::index_revision(&app_state);
    let (search, strong) = match &quick_search {
        Some((grounding, from_cache)) => (
            grounding.search_record(&question, index_revision.clone(), *from_cache),
            grounding
                .evidence_record(index_revision.clone(), config.live.evidence_min_score())
                .is_some_and(|evidence| {
                    evidence.strength == crate::session::workspace::Strength::Strong
                }),
        ),
        None => (
            crate::session::repo::SearchRecord {
                raw: question.clone(),
                query: retrieval
                    .passes
                    .iter()
                    .flat_map(|pass| pass.queries.iter().cloned())
                    .collect::<Vec<_>>()
                    .join("; "),
                mode: if retrieval.passes.is_empty() {
                    "skipped".to_owned()
                } else {
                    "planned".to_owned()
                },
                elapsed_ms: retrieval.elapsed_ms,
                index_revision: index_revision.clone(),
                ..Default::default()
            },
            retrieval
                .judgement
                .as_ref()
                .is_some_and(|judgement| judgement.sufficient),
        ),
    };
    let has_notes = cancellation
        .emit_if_active(|| workspace::classic_evidence(app, version, &package, search, strong))
        .ok_or_else(|| crate::error::AppError::cancelled("answer run cancelled"))?;

    // The same question on the same notes was already answered in this
    // interview: show that answer. No second search, no second model call.
    if has_notes {
        let ids: Vec<String> = workspace::vault_excerpts(&package)
            .into_iter()
            .take(crate::session::workspace::EXCERPTS_SHOWN)
            .map(|excerpt| excerpt.id)
            .collect();
        if let Some(cached) = app_state.interview.cached_grounded(&question, &ids) {
            let served = cancellation.emit_if_active(|| {
                let _ = workspace::started(
                    app,
                    &AnswerStarted {
                        version,
                        variant: AnswerVariant::Original,
                        question: question.clone(),
                        answer_mode: package.answer_mode,
                        provider: "interview".to_owned(),
                        model: format!("answered at Q{}", cached.turn_id),
                        grounded: true,
                    },
                    Announce {
                        evidence_only: true,
                        from_cache: true,
                        ..Announce::default()
                    },
                );
                let _ = workspace::done(
                    app,
                    &AnswerDone {
                        version,
                        variant: AnswerVariant::Original,
                        text: cached.text.clone(),
                        first_token_ms: 0,
                        total_ms: began.elapsed().as_millis() as u64,
                    },
                    "",
                );
            });
            if served.is_none() {
                return Err(crate::error::AppError::cancelled("answer run cancelled"));
            }
            app_state.answer.finish_owned(version, false);
            tracing::info!(target: "answer", version, turn = cached.turn_id, "answered from the interview");
            return Ok(AnswerRun {
                version,
                question,
                also_asked: Vec::new(),
                answer: cached.text,
                evidence_used: package.evidence.len(),
                warmed_candidates: retrieval.warmed_candidates,
                escalation: escalated,
                asker: package.asker.clone(),
                retrieval_ms: retrieval.elapsed_ms,
                total_ms: began.elapsed().as_millis() as u64,
                grounded: true,
                evidence_ids: ids,
            });
        }
    }

    tracing::info!(
        target: "answer",
        version,
        mode = package.answer_mode.as_str(),
        evidence = package.evidence.len(),
        dropped = package.dropped_evidence,
        approx_tokens = package.approx_tokens,
        grounded = package.has_personal_evidence(),
        warmed = retrieval.warmed_candidates,
        role = escalated.role.as_str(),
        escalated = escalated.escalate,
        deliberate = escalated.deliberate,
        "answering"
    );

    // Hosted mode is experimental and capability-declared. Any rejection,
    // beta schema failure, or transport failure falls through to the bounded
    // Rust fan-out below; cancellation never falls back into more work.
    let mut orchestration_fallback = None;
    if config.orchestration.enabled
        && config.orchestration.mode == OrchestrationMode::HostedMultiAgentBeta
        && !config.orchestration.hosted_multi_agent_beta
    {
        orchestration_fallback = Some("hosted_beta_not_enabled".to_owned());
        emit_orchestration(
            app,
            orchestration::ERROR_EVENT,
            run_id,
            question_revision,
            "hosted_multi_agent_beta",
            "fallback",
            &[],
            orchestration_fallback.as_deref(),
        );
    }
    if config.orchestration.enabled
        && config.orchestration.mode == OrchestrationMode::HostedMultiAgentBeta
        && config.orchestration.hosted_multi_agent_beta
        && !crate::llm::responses::HOSTED_MULTI_AGENT_LIVE_PROOF_AVAILABLE
    {
        orchestration_fallback = Some("hosted_live_proof_unavailable".to_owned());
        emit_orchestration(
            app,
            orchestration::ERROR_EVENT,
            run_id,
            question_revision,
            "hosted_multi_agent_beta",
            "fallback",
            &[],
            orchestration_fallback.as_deref(),
        );
    }
    if config.orchestration.enabled
        && config.orchestration.mode == OrchestrationMode::HostedMultiAgentBeta
        && config.orchestration.hosted_multi_agent_beta
        && crate::llm::responses::HOSTED_MULTI_AGENT_LIVE_PROOF_AVAILABLE
    {
        emit_orchestration(
            app,
            orchestration::STARTED_EVENT,
            run_id,
            question_revision,
            "hosted_multi_agent_beta",
            "started",
            &[],
            None,
        );
        match hosted_answer(
            app,
            &config,
            &package,
            screen_authority.as_ref(),
            run_id,
            version,
            question_revision,
            cancellation,
            began,
        )
        .await
        {
            Ok(hosted) => {
                // The hosted path returns here, before the diagram step below;
                // its answers get their picture too.
                spawn_diagram(
                    app,
                    version,
                    question.clone(),
                    hosted.answer.clone(),
                    package.provenance(),
                    DiagramFor::Interview,
                );
                return Ok(AnswerRun {
                    version,
                    question,
                    also_asked: state
                        .asks()
                        .iter()
                        .skip(1)
                        .map(|ask| ask.question.clone())
                        .collect(),
                    answer: hosted.answer,
                    evidence_used: package.evidence.len(),
                    warmed_candidates: retrieval.warmed_candidates,
                    escalation: escalated,
                    asker: package.asker.clone(),
                    retrieval_ms: retrieval.elapsed_ms,
                    total_ms: began.elapsed().as_millis() as u64,
                    grounded: package.has_personal_evidence(),
                    evidence_ids: package
                        .evidence
                        .iter()
                        .map(|item| item.id.clone())
                        .collect(),
                });
            }
            Err(error) if error.is_cancelled() => {
                emit_orchestration(
                    app,
                    orchestration::CANCELLED_EVENT,
                    run_id,
                    question_revision,
                    "hosted_multi_agent_beta",
                    "cancelled",
                    &[],
                    None,
                );
                return Err(error);
            }
            Err(error) => {
                let reason = hosted_fallback_reason(&error).to_owned();
                emit_orchestration(
                    app,
                    orchestration::ERROR_EVENT,
                    run_id,
                    question_revision,
                    "hosted_multi_agent_beta",
                    "fallback",
                    &[],
                    Some(&reason),
                );
                orchestration_fallback = Some(reason);
                tracing::warn!(target: "orchestration", %error, "hosted Multi-agent unavailable; using bounded fan-out");
            }
        }
    }

    if config.orchestration.enabled {
        emit_orchestration(
            app,
            orchestration::STARTED_EVENT,
            run_id,
            question_revision,
            "bounded_fanout",
            "started",
            &[],
            orchestration_fallback.as_deref(),
        );
    }
    let bounded = match orchestration::bounded_specialists(
        app,
        &app_state.llm,
        &config,
        &app_state.secrets,
        state,
        &question,
        run_id,
        question_revision,
        cancellation,
        |lifecycle| {
            let event = if lifecycle.status == "started" {
                orchestration::AGENT_STARTED_EVENT
            } else {
                orchestration::AGENT_DONE_EVENT
            };
            emit_agent_orchestration(
                app,
                event,
                run_id,
                question_revision,
                "bounded_fanout",
                &opaque_agent_id("bounded", &lifecycle.task_id),
                lifecycle.kind.as_str(),
                lifecycle.status,
                lifecycle.duration_ms,
                (lifecycle.status != "started").then_some(lifecycle.status),
                package.evidence.len(),
            );
        },
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(error) if error.is_cancelled() => {
            emit_orchestration(
                app,
                orchestration::CANCELLED_EVENT,
                run_id,
                question_revision,
                "bounded_fanout",
                "cancelled",
                &[],
                orchestration_fallback.as_deref(),
            );
            return Err(error);
        }
        Err(error) => {
            let reason = "bounded_orchestration_failure";
            emit_orchestration(
                app,
                orchestration::ERROR_EVENT,
                run_id,
                question_revision,
                "bounded_fanout",
                "fallback",
                &[],
                Some(reason),
            );
            orchestration_fallback = Some(reason.to_owned());
            tracing::warn!(target: "orchestration", %error, "bounded orchestration failed; using direct answer path");
            orchestration::BoundedSpecialistOutcome::default()
        }
    };
    let specialist_deadline_reached = bounded.deadline_reached;
    let specialist_reports = bounded.reports;
    let tool_evidence = bounded.tool_evidence;
    orchestration::validate_report_authority(&specialist_reports, run_id, question_revision)?;
    if cancellation.is_cancelled()
        || !app_state
            .runs
            .authorizes_artifact(run_id, question_revision)
            .await
    {
        return Err(crate::error::AppError::cancelled(
            "specialist reports lost run authority before fusion",
        ));
    }
    let specialist_types = bounded
        .selected_kinds
        .iter()
        .map(|kind| kind.as_str().to_owned())
        .collect::<Vec<_>>();
    if config.orchestration.enabled {
        emit_orchestration_done(
            app,
            run_id,
            question_revision,
            if orchestration_fallback.as_deref() == Some("bounded_orchestration_failure") {
                "direct"
            } else {
                "bounded_fanout"
            },
            // A run that synthesized from partial reports completed; it did not
            // fail. Saying so separately is what makes a slow specialist
            // visible instead of merely absent.
            if specialist_deadline_reached {
                "completed_at_ttft_deadline"
            } else {
                "completed"
            },
            &specialist_types,
            orchestration_fallback.as_deref(),
            RunCost {
                tool_calls: app_state.runs.tool_calls_used(run_id).await,
                // What preparation had ready before the question finished: the
                // warmed notes, and a screen reading that did not have to be
                // captured on the critical path.
                prepared_hits: retrieval.warmed_candidates
                    + usize::from(screen_authority.is_some()),
                elapsed_ms: began.elapsed().as_millis() as u64,
            },
        );
    }
    if !app_state
        .runs
        .set_specialist_reports(run_id, specialist_reports.len())
        .await
    {
        return Err(crate::error::AppError::cancelled(
            "specialist reports lost run authority before caching",
        ));
    }

    if !specialist_reports.is_empty() || !tool_evidence.is_empty() {
        package = ContextBuilder::from_package(package, config.retrieval.evidence_token_budget)
            .with_packed_evidence(tool_evidence)
            .with_packed_evidence(orchestration::personal_claim_evidence(&specialist_reports))
            .with_specialist_evidence(orchestration::specialist_evidence(&specialist_reports))
            .build();
    }

    let current_privacy = app_state.config().await.privacy;
    retain_permitted_evidence(&mut package.evidence, &current_privacy);
    if cancellation.is_cancelled()
        || !app_state
            .runs
            .authorizes_artifact(run_id, question_revision)
            .await
    {
        return Err(crate::error::AppError::cancelled(
            "final synthesis lost current run authority",
        ));
    }

    let used_specialists = !specialist_reports.is_empty();
    // Notes on record and still in the package: the answer is written in two
    // parts, from the notes first and live after.
    let kind = crate::retrieval::kind::classify_with_mode(&question, package.answer_mode);
    // Never for a coding turn: the short notes part is cut to a few sentences,
    // and the code went with it (live run: a coding answer of 427 characters
    // and no code card). The code is the answer.
    let two_part = kind != crate::session::workspace::TurnKind::Coding
        && package.answer_mode != AnswerMode::Coding
        && switches.two_part(has_notes && !workspace::vault_excerpts(&package).is_empty());
    let mut generation = Generation::new(&package, version)
        .with_role(escalated.role)
        .with_two_part(two_part)
        .with_instruction(turn_instruction(switches, kind))
        .with_screen_authority(screen_authority.as_ref());
    generation = generation.with_cancellation(cancellation.clone());
    if !specialist_reports.is_empty() {
        generation = generation.with_messages(orchestration::synthesis_messages(&package));
    } else if escalated.deliberate && screen_authority.is_none() {
        let drafting = deliberate(&app_state, &config, &package, &question);
        let messages = tokio::select! {
            biased;
            () = cancellation.cancelled() => {
                return Err(crate::error::AppError::cancelled("deliberation cancelled"));
            }
            messages = drafting => messages,
        };
        if let Some(messages) = messages {
            generation = generation.with_messages(messages);
        }
    } else if escalated.deliberate {
        // Drafting launches multiple provider attempts whose lifetimes are not
        // owned by the screen-cache revocation barrier. Keep screen-derived
        // context on the single final answer path, which revalidates its lease
        // immediately before every provider attempt.
        tracing::info!(target: "answer", "screen-backed answer bypasses uncoordinated deliberation drafts");
    }

    // Everything before the first token of the answer: retrieval, the screen,
    // the package, the escalation decision.
    let before_generation = began.elapsed().as_millis() as u64;

    let answer = app_state
        .answer
        .answer(app, &config, &app_state.secrets, &generation)
        .await?;

    // Time to *first* token, not to the finished answer: the person reading
    // this aloud starts on the first clause. Recorded only on success, so a
    // superseded question never lands in the p95 as a cancellation.
    //
    // A run that consulted specialists is held to its own target. Charging its
    // extra seconds to the direct stage would make every orchestrated question
    // look like a regression in the direct path.
    let first_token_ms = before_generation + app_state.answer.telemetry().last_first_token_ms;
    app_state.benchmarks.record(
        if package.answer_mode == AnswerMode::Coding {
            Stage::QuestionToCodeToken
        } else if used_specialists {
            Stage::QuestionToOrchestratedToken
        } else {
            Stage::QuestionToAnswerToken
        },
        first_token_ms,
    );
    // The picture, if the answer has one in it.
    //
    // Spawned *before* the grounded review, and neither is awaited. Both are
    // background work that begins once the answer has streamed, and this is the
    // one whose output belongs to the answer already on the screen — the review
    // may replace that answer with a better-grounded one, so starting the
    // diagram first is what keeps it a diagram of what the reader is looking at.
    spawn_diagram_with(
        app,
        version,
        question.clone(),
        answer.clone(),
        package.provenance(),
        DiagramFor::Interview,
        switches.diagram_policy(kind),
    );

    if should_review_grounding(&retrieval, &package) {
        spawn_grounded_review(
            app,
            version,
            question_revision,
            state.clone(),
            conversation.to_owned(),
        );
    }

    Ok(AnswerRun {
        version,
        question,
        // Everything after the head. The head is already `question`, and
        // repeating it would put the first ask in the note twice.
        also_asked: state
            .asks()
            .iter()
            .skip(1)
            .map(|ask| ask.question.clone())
            .collect(),
        answer,
        evidence_used: package.evidence.len(),
        warmed_candidates: retrieval.warmed_candidates,
        escalation: escalated,
        asker: package.asker.clone(),
        retrieval_ms: retrieval.elapsed_ms,
        total_ms: began.elapsed().as_millis() as u64,
        grounded: package.has_personal_evidence(),
        evidence_ids: package
            .evidence
            .iter()
            .map(|item| item.id.clone())
            .collect(),
    })
}

/// The structure a turn's kind asks of its answer, under the live switches.
pub(crate) const fn turn_instruction(
    switches: crate::session::workspace::LiveSwitches,
    kind: crate::session::workspace::TurnKind,
) -> Option<&'static str> {
    if switches.staff_coding(kind) {
        Some(crate::answer::coding::STAFF_CODING_INSTRUCTION)
    } else if matches!(kind, crate::session::workspace::TurnKind::Architecture) {
        Some(crate::answer::coding::ARCHITECTURE_SHAPE_INSTRUCTION)
    } else {
        None
    }
}

/// Whose answer a diagram is drawn for, which decides what must permit it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DiagramFor {
    /// An answer during a real interview: only while live answering is
    /// permitted for the session, like the answer itself.
    Interview,
    /// Agent 02's answer in a simulated training interview. Training is not
    /// an interview session and holds no live-answer authorisation, so that
    /// check refused every training diagram; the draft it is drawn from ran
    /// under training's own entitlement, and so does its diagram.
    Training,
}

impl DiagramFor {
    pub(crate) const fn needs_live_answer_permission(self) -> bool {
        matches!(self, Self::Interview)
    }
}

/// Draw the answer's diagram, if it has one, holding nothing up.
///
/// Everything here is best effort. A model that is slow, refuses, or produces
/// something [`diagram::sanitise`] will not accept ends as silence, because the
/// alternative — an error surfaced during an interview about a picture nobody
/// asked for — would be worse than no picture.
pub(crate) fn spawn_diagram(
    app: &AppHandle,
    version: u64,
    question: String,
    answer: String,
    provenance: crate::privacy::Provenance,
    purpose: DiagramFor,
) {
    // Callers without a turn-start snapshot read the switches now, which is
    // the moment their answer finished.
    let policy = app
        .state::<AppState>()
        .interview
        .switches()
        .diagram_policy(crate::retrieval::kind::classify(&question));
    spawn_diagram_with(app, version, question, answer, provenance, purpose, policy);
}

/// [`spawn_diagram`] under a policy the caller took at the start of its turn.
pub(crate) fn spawn_diagram_with(
    app: &AppHandle,
    version: u64,
    question: String,
    answer: String,
    provenance: crate::privacy::Provenance,
    purpose: DiagramFor,
    policy: crate::session::workspace::DiagramPolicy,
) {
    if policy == crate::session::workspace::DiagramPolicy::Skip {
        tracing::info!(target: "answer", version, "no diagram: the Diagrams switch is off");
        return;
    }
    spawn_diagram_checked(
        app, version, question, answer, provenance, purpose, true, policy,
    );
}

/// The same, choosing whether a newer answer supersedes this one's diagram.
///
/// An attached answer has its own version range and never becomes the engine's
/// "current" version, so the supersession check would discard every one of its
/// diagrams. The Answer window drops a diagram whose block has gone, which is
/// the check that matters for it.
#[allow(clippy::too_many_arguments)]
fn spawn_diagram_checked(
    app: &AppHandle,
    version: u64,
    question: String,
    answer: String,
    provenance: crate::privacy::Provenance,
    purpose: DiagramFor,
    require_current: bool,
    policy: crate::session::workspace::DiagramPolicy,
) {
    let required = policy == crate::session::workspace::DiagramPolicy::Required;
    let session = app.state::<AppState>().lifecycle.token();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let app_state = app.state::<AppState>();
        if !session.live() {
            return;
        }
        // The same capability the answer itself ran under. A diagram is another
        // outbound request carrying interview-derived text, so an install where
        // live answering is not permitted does not get to make it quietly.
        if purpose.needs_live_answer_permission()
            && !crate::compliance::ComplianceGate::permits(
                &app,
                crate::compliance::Capability::LiveAnswer,
            )
            .await
        {
            tracing::info!(target: "answer", version, "no diagram: live answering is not permitted");
            return;
        }
        let config = app_state.config().await;
        let drawn = if required {
            let attempt = diagram::plan_required(
                &app_state.llm,
                &config,
                &app_state.secrets,
                &question,
                &answer,
                provenance,
            )
            .await;
            if attempt.diagram.is_none() {
                // A required diagram that could not be drawn is on the record,
                // with why, rather than silently missing.
                let reason = attempt.reason.unwrap_or_else(|| "no diagram".into());
                tracing::warn!(target: "answer", version, %reason, "a required diagram could not be drawn");
                app_state
                    .interview
                    .diagram_failed(version, &reason, attempt.retries);
            }
            attempt.diagram
        } else {
            diagram::plan(
                &app_state.llm,
                &config,
                &app_state.secrets,
                &question,
                &answer,
                provenance,
            )
            .await
        };
        let Some(diagram) = drawn else {
            return;
        };
        // Drawn for a session that has since ended: not shown, not recorded.
        if !session.live() {
            return;
        }

        // The answer may have been superseded while this was being drawn. A
        // diagram of the previous system under the current answer is worse than
        // no diagram: it looks like an answer to the question on screen.
        if require_current && !app_state.answer.is_current(version) {
            tracing::info!(
                target: "answer",
                version,
                "diagram discarded; its answer was superseded"
            );
            return;
        }

        tracing::info!(
            target: "answer",
            version,
            kind = diagram.kind.as_str(),
            "diagram ready"
        );
        let _ = workspace::diagram(&app, &diagram::DiagramReady { version, diagram }, required);
    });
}

fn should_review_grounding(
    retrieval: &crate::retrieval::RetrievalResult,
    package: &crate::context::ContextPackage,
) -> bool {
    package.answer_mode == AnswerMode::ModelOnly
        && !package.has_personal_evidence()
        && retrieval.evidence.is_empty()
        && retrieval.passes.is_empty()
        && !retrieval.exhausted
}

fn spawn_grounded_review(
    app: &AppHandle,
    version: u64,
    question_revision: u64,
    state: InterviewState,
    conversation: String,
) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(error) =
            grounded_review(&app, version, question_revision, &state, &conversation).await
        {
            tracing::warn!(
                target: "answer",
                version,
                question_revision,
                %error,
                "grounded answer review failed"
            );
        }
    });
}

async fn grounded_review(
    app: &AppHandle,
    version: u64,
    question_revision: u64,
    state: &InterviewState,
    conversation: &str,
) -> Result<()> {
    let began = std::time::Instant::now();
    let app_state = app.state::<AppState>();
    let config = app_state.config().await;
    if !config.privacy.allow_vault_access || !app_state.answer.is_current(version) {
        return Ok(());
    }

    let retrieval = retrieval_loop::run_grounded_review(
        &app_state.llm,
        &app_state.vault,
        &config,
        &app_state.secrets,
        state,
        conversation,
    )
    .await?;
    if !app_state.answer.is_current(version) {
        return Ok(());
    }

    let config = app_state.config().await;
    if !config.privacy.allow_vault_access {
        return Ok(());
    }

    let mut package =
        build_grounded_review_package(app, &config, &retrieval, state, question_revision).await;
    if !package.has_personal_evidence() {
        let _ = workspace::error(
            app,
            &AnswerError {
                version,
                variant: AnswerVariant::Grounded,
                message: "No grounded answer found in candidate notes.".to_owned(),
            },
        );
        return Ok(());
    }

    let admission =
        crate::compliance::ComplianceGate::require(app, crate::compliance::Capability::LiveAnswer)
            .await?;
    package.compliance = Some(
        admission.provenance(
            app_state
                .compliance_session()
                .await
                .map(|authorization| authorization.session_id),
        ),
    );

    tracing::info!(
        target: "answer",
        version,
        question_revision,
        evidence = package.evidence.len(),
        grounded = package.has_personal_evidence(),
        review_ms = began.elapsed().as_millis() as u64,
        "streaming grounded answer variant"
    );

    let generation = Generation::new(&package, version).with_variant(AnswerVariant::Grounded);
    let _answer = app_state
        .answer
        .answer(app, &config, &app_state.secrets, &generation)
        .await?;
    Ok(())
}

async fn build_grounded_review_package(
    app: &AppHandle,
    config: &crate::config::AppConfig,
    retrieval: &crate::retrieval::RetrievalResult,
    expected_state: &InterviewState,
    question_revision: u64,
) -> crate::context::ContextPackage {
    let app_state = app.state::<AppState>();
    let question = expected_state
        .active_question
        .clone()
        .unwrap_or_else(|| "the current question".to_owned());
    let contradictions = retrieval
        .judgement
        .as_ref()
        .map(|judgement| judgement.contradictions.clone())
        .unwrap_or_default();

    let mut builder = ContextBuilder::new(
        question.clone(),
        retrieval.plan.answer_mode,
        config.retrieval.evidence_token_budget,
    )
    // Every ask in the turn, not just the head. Without this a three-part
    // question reaches the model as its first part with the other two sitting
    // in the recent turns, where they read as background rather than as
    // things somebody is waiting to hear answered.
    .with_asks(expected_state.asks())
    .with_vault_evidence(&without_our_own_previous_answer(
        &retrieval.evidence,
        &question,
    ))
    .retrieval_incomplete(retrieval.exhausted)
    .with_retrieval_diagnostic(retrieval.diagnostic())
    .with_contradictions(contradictions)
    .with_asker(expected_state.current_speaker.as_deref())
    // Style, on the same package, in the same request. Not a second pass.
    .with_voice(voice_context(
        &app_state,
        config,
        expected_state,
        retrieval.plan.answer_mode,
    ));

    if expected_state.needs_session_memory
        && crate::compliance::ComplianceGate::permits(
            app,
            crate::compliance::Capability::SessionMemory,
        )
        .await
    {
        let semantic_questions = app_state
            .conversation
            .semantic_questions_before(question_revision, 8);
        builder = builder.with_semantic_questions(&semantic_questions);
    }

    builder.build()
}

/// How this answer should be worded, or nothing.
///
/// Synchronous and local by construction: a read of the stored profile, a
/// category decided from the understanding reading that has already been made,
/// and a bounded selection over a capped example list. Section 17 forbids a
/// second model call on the live path and section 23.5 asks for the style layer
/// to be negligible against network latency — both are properties of this
/// function having no await in it, so it deliberately has none.
///
/// `None` whenever voice is off, unchosen, or empty, and `None` is the case
/// that matters: it is what makes an answer in the neutral voice identical to
/// the answer this application gave before the voice subsystem existed.
fn voice_context(
    app_state: &AppState,
    config: &crate::config::AppConfig,
    expected_state: &InterviewState,
    mode: crate::retrieval::AnswerMode,
) -> Option<crate::voice::VoiceContext> {
    let category = crate::voice::classify(expected_state, mode);
    app_state.voice.context_for(category, &config.voice)
}

#[allow(clippy::too_many_arguments)]
async fn hosted_answer(
    app: &AppHandle,
    config: &crate::config::AppConfig,
    package: &crate::context::ContextPackage,
    screen_authority: Option<&crate::vision::ScreenContextView>,
    run_id: u64,
    version: u64,
    question_revision: u64,
    cancellation: &crate::answer::supervisor::RunCancellation,
    question_began: std::time::Instant,
) -> Result<crate::llm::HostedResponse> {
    let app_state = app.state::<AppState>();
    let route = config
        .models
        .resolve(crate::config::ModelRole::UnderstandingOrchestrator)?;
    let model = route.model.clone();
    let question = package.question.clone();
    let answer_mode = package.answer_mode;
    let grounded = package.has_personal_evidence();
    let began = std::time::Instant::now();

    // Derived screen text has the same dispatch barrier as the ordinary answer
    // engine. The guard is conservatively held for this experimental request;
    // privacy revocation cannot return while a screen-backed hosted run is
    // active.
    let screen_config_guard = if let Some(context) = screen_authority {
        let guard = app_state.lock_config_mutation().await;
        if !crate::vision::cache::validate_context_authority(&app_state, context).await {
            return Err(crate::error::AppError::validation(
                "screen context authority changed before hosted dispatch",
            ));
        }
        Some(guard)
    } else {
        None
    };

    let tool_handler = crate::answer::RunResponsesToolHandler::new(
        app,
        run_id,
        question_revision,
        cancellation.clone(),
    );
    let tool_definitions = crate::tools::responses_definitions();
    let response = app_state
        .responses
        .run_hosted(
            config,
            &app_state.secrets,
            orchestration::hosted_input(package, config.orchestration.max_specialists),
            package.provenance(),
            &tool_definitions,
            Some(&tool_handler),
            cancellation,
        )
        .await;
    drop(screen_config_guard);
    let response = response?;

    if cancellation.is_cancelled()
        || !app_state
            .runs
            .authorizes_artifact(run_id, question_revision)
            .await
        || app_state.answer.current_version() != version
    {
        return Err(crate::error::AppError::cancelled(
            "hosted answer superseded before completion",
        ));
    }

    // All awaited bookkeeping completes before the first visible answer event.
    // Once DONE is emitted this function performs no further await and returns
    // directly to the supervisor as a successful production result.
    if !app_state
        .runs
        .set_response_id(run_id, response.response_id.clone())
        .await
        || !app_state
            .runs
            .set_specialist_reports(run_id, response.specialist_paths.len())
            .await
    {
        return Err(crate::error::AppError::cancelled(
            "hosted run lost ownership before publication",
        ));
    }
    let hosted_types = response
        .specialist_paths
        .iter()
        .map(|_| "hosted".to_owned())
        .collect::<Vec<_>>();
    let emitted = cancellation
        .emit_if_active(|| {
            for observation in &response.agent_observations {
                let event = if observation.outcome == "started" {
                    orchestration::AGENT_STARTED_EVENT
                } else if observation.outcome == "run_completed" {
                    orchestration::AGENT_DONE_EVENT
                } else {
                    orchestration::AGENT_MESSAGE_EVENT
                };
                emit_agent_orchestration(
                    app,
                    event,
                    run_id,
                    question_revision,
                    "hosted_multi_agent_beta",
                    &opaque_agent_id("hosted", &observation.agent_path),
                    observation.kind,
                    observation.outcome,
                    observation.duration_ms,
                    Some(observation.outcome),
                    package.evidence.len(),
                );
            }
            emit_orchestration(
                app,
                orchestration::DONE_EVENT,
                run_id,
                question_revision,
                "hosted_multi_agent_beta",
                "completed",
                &hosted_types,
                None,
            );
            let _ = workspace::started(
                app,
                &AnswerStarted {
                    version,
                    variant: AnswerVariant::Original,
                    question,
                    answer_mode,
                    provider: Provider::OpenAi.as_str().to_owned(),
                    model,
                    grounded,
                },
                Announce::default(),
            );
            let mut first_visible_answer_ms = None;
            for chunk in &response.answer_chunks {
                let first_candidate = first_visible_answer_ms.is_none();
                let emitted_delta = workspace::delta(
                    app,
                    &AnswerDelta {
                        version,
                        variant: AnswerVariant::Original,
                        text: chunk.clone(),
                    },
                    Part::Live,
                );
                if first_candidate && emitted_delta.is_ok() {
                    first_visible_answer_ms = Some(began.elapsed().as_millis() as u64);
                    app_state.benchmarks.record(
                        if package.answer_mode == AnswerMode::Coding {
                            Stage::QuestionToCodeToken
                        } else {
                            Stage::QuestionToAnswerToken
                        },
                        question_began.elapsed().as_millis() as u64,
                    );
                }
            }
            workspace::done(
                app,
                &AnswerDone {
                    version,
                    variant: AnswerVariant::Original,
                    text: response.answer.clone(),
                    first_token_ms: first_visible_answer_ms.unwrap_or(0),
                    total_ms: began.elapsed().as_millis() as u64,
                },
                "",
            )
        })
        .is_some();
    if !emitted {
        return Err(crate::error::AppError::cancelled(
            "hosted answer completion cancelled",
        ));
    }
    Ok(response)
}

#[allow(clippy::too_many_arguments)]
fn emit_orchestration(
    app: &AppHandle,
    event: &str,
    run_id: u64,
    question_revision: u64,
    mode: &str,
    status: &str,
    specialist_types: &[String],
    fallback_reason: Option<&str>,
) {
    let _ = app.emit(
        event,
        &orchestration::OrchestrationDiagnostic {
            run_id,
            question_revision,
            mode: mode.to_owned(),
            status: status.to_owned(),
            specialist_count: specialist_types.len(),
            specialist_types: specialist_types.to_vec(),
            fallback_reason: fallback_reason.map(str::to_owned),
            agent_id: None,
            specialist_kind: None,
            duration_ms: None,
            outcome: None,
            provenance_count: None,
            tool_calls: None,
            prepared_hits: None,
            elapsed_ms: None,
        },
    );
}

/// What one run actually cost, in counts rather than content.
///
/// Every field here is a number: how many tool calls were spent, how much
/// context preparation had ready before the question finished, how long it all
/// took. None of it can identify a note, a query, or anything on the screen.
#[derive(Debug, Clone, Copy, Default)]
struct RunCost {
    tool_calls: u8,
    prepared_hits: usize,
    elapsed_ms: u64,
}

// A diagnostic event is a flat record. Grouping its fields would only move the
// same values one level down on their way to `serde`.
#[allow(clippy::too_many_arguments)]
fn emit_orchestration_done(
    app: &AppHandle,
    run_id: u64,
    question_revision: u64,
    mode: &str,
    status: &str,
    specialist_types: &[String],
    fallback_reason: Option<&str>,
    cost: RunCost,
) {
    let _ = app.emit(
        orchestration::DONE_EVENT,
        &orchestration::OrchestrationDiagnostic {
            run_id,
            question_revision,
            mode: mode.to_owned(),
            status: status.to_owned(),
            specialist_count: specialist_types.len(),
            specialist_types: specialist_types.to_vec(),
            fallback_reason: fallback_reason.map(str::to_owned),
            agent_id: None,
            specialist_kind: None,
            duration_ms: None,
            outcome: None,
            provenance_count: None,
            tool_calls: Some(cost.tool_calls),
            prepared_hits: Some(cost.prepared_hits),
            elapsed_ms: Some(cost.elapsed_ms),
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn emit_agent_orchestration(
    app: &AppHandle,
    event: &str,
    run_id: u64,
    question_revision: u64,
    mode: &str,
    agent_id: &str,
    specialist_kind: &str,
    status: &str,
    duration_ms: Option<u64>,
    outcome: Option<&str>,
    provenance_count: usize,
) {
    let _ = app.emit(
        event,
        &orchestration::OrchestrationDiagnostic {
            run_id,
            question_revision,
            mode: mode.to_owned(),
            status: status.to_owned(),
            specialist_count: 1,
            specialist_types: vec![specialist_kind.to_owned()],
            fallback_reason: None,
            agent_id: Some(agent_id.to_owned()),
            specialist_kind: Some(specialist_kind.to_owned()),
            duration_ms,
            outcome: outcome.map(str::to_owned),
            provenance_count: Some(provenance_count),
            tool_calls: None,
            prepared_hits: None,
            elapsed_ms: None,
        },
    );
}

fn opaque_agent_id(namespace: &str, raw: &str) -> String {
    let mut hasher = DefaultHasher::new();
    namespace.hash(&mut hasher);
    raw.hash(&mut hasher);
    format!("{namespace}-{:016x}", hasher.finish())
}

fn hosted_fallback_reason(error: &crate::error::AppError) -> &'static str {
    match error.kind() {
        "validation" => "capability_or_provider_policy",
        "missing_credential" => "credential_unavailable",
        _ if error.to_string().contains("request rejected") => "beta_schema_or_policy_failure",
        _ if error.to_string().contains("provider unavailable") => "transport_failure",
        _ if error.to_string().contains("credential rejected") => "credential_rejected",
        _ => "hosted_provider_failure",
    }
}

/// Best-effort work that begins only after `answer://done` has been emitted.
/// It is intentionally outside the run's hard provider deadline: a slow or
/// failed session append must never turn an already-visible answer into an
/// equal-version failure.
pub(crate) async fn postprocess_answer(app: &AppHandle, answer: &AnswerRun) {
    record(
        app,
        SessionEvent::Answer {
            at_ms: 0,
            question: answer.question.clone(),
            text: answer.answer.clone(),
            grounded: answer.grounded,
            evidence_ids: answer.evidence_ids.clone(),
        },
    )
    .await;

    // Every ask this answer covered can find it again, not only the one the
    // turn is filed under (live Stage B: filed as "Walk me through the
    // architecture.", the rate-limiter question beside it was never matched).
    app.state::<AppState>()
        .interview
        .remember_asks(answer.version, &answer.also_asked);

    store_answer_in_vault(app, answer).await;
}

/// Drop this application's own earlier answer to the question being asked.
///
/// Every answer is written back to the vault and reindexed, which is what lets
/// a later interview find it. Within one question that becomes a loop: three
/// screenshots of three different screens produced three answers, and each new
/// answer retrieved the previous one as evidence and repeated its description
/// of the *old* screen instead of reading the new one. Observed as evidence
/// climbing 4, 5, 6 across the three, and the same screen described each time.
///
/// Only answers to this same question are dropped. An answer to a different
/// question is ordinary context and often useful — what is being removed is
/// the model's own last attempt at the very thing it is attempting now.
fn without_our_own_previous_answer(
    evidence: &[crate::retrieval::Candidate],
    question: &str,
) -> Vec<crate::retrieval::Candidate> {
    let asked = normalise_for_comparison(question);
    if asked.is_empty() {
        return evidence.to_vec();
    }
    evidence
        .iter()
        .filter(|candidate| {
            if !crate::context::is_generated_answer(&candidate.path) {
                return true;
            }
            // The note's file name carries the question it answered, so a
            // path that contains this question is our own last attempt at it.
            let filed_as = normalise_for_comparison(&candidate.path);
            !(filed_as.contains(&asked) || asked.contains(&filed_as))
        })
        .cloned()
        .collect()
}

/// Lowercase alphanumerics and single spaces, for comparing a question against
/// a note title that was derived from one.
fn normalise_for_comparison(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut spaced = true;
    for character in text.chars() {
        if character.is_alphanumeric() {
            out.extend(character.to_lowercase());
            spaced = false;
        } else if !spaced {
            out.push(' ');
            spaced = true;
        }
    }
    out.trim().to_owned()
}

/// The subject folders already in use, so the categoriser reuses a name.
///
/// Read from disk rather than the index, because the folders exist whether or
/// not a scan has run, and this is filing rather than search. A vault that
/// cannot be listed yields nothing, which just means the model picks freely.
fn existing_categories(root: &crate::vault::VaultRoot) -> Vec<String> {
    let parent = root.path().join(crate::context::GENERATED_ANSWERS_FOLDER);
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut categories: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    categories.sort();
    categories
}

/// Put the exchange in the vault, so a follow-up can retrieve it.
///
/// Deliberately here rather than on the answer path: writing a note and
/// reindexing is filesystem work, and an interview should never wait on it. A
/// failure is logged and dropped for the same reason — the answer is already on
/// screen, and a vault that could not be written is not a reason to turn a
/// delivered answer into an error.
async fn store_answer_in_vault(app: &AppHandle, answer: &AnswerRun) {
    let state = app.state::<AppState>();
    let config = state.config().await;
    if !config.privacy.allow_vault_access {
        return;
    }
    let Ok(root) = state.vault.root() else {
        return;
    };

    // Filing happens here, after the answer is on screen, so the model call it
    // costs is spent on nobody's waiting time. The categories already in the
    // vault go with it so the model reuses "GenAI" rather than inventing
    // "Generative AI" beside it.
    let category = crate::ingest::categorise(
        &state.llm,
        &config,
        &state.secrets,
        &answer.question,
        &existing_categories(&root),
    )
    .await;

    let answered = crate::ingest::AnsweredQuestion {
        question: answer.question.clone(),
        also_asked: answer.also_asked.clone(),
        // Saved without screen narration, so a later answer drawn from this
        // note never repeats "What I see here is …".
        answer: crate::answer::prompt::without_screen_narration(&answer.answer),
        grounded: answer.grounded,
        asker: answer.asker.clone(),
        category,
    };
    match crate::ingest::store_answer(&state.vault, &root, &config, &answered).await {
        Ok(stored) => tracing::info!(
            target: "ingest",
            path = %stored.path,
            grounded = answer.grounded,
            "answer written back to the vault"
        ),
        Err(error) => tracing::warn!(
            target: "ingest",
            %error,
            "could not write the answer back to the vault"
        ),
    }
}

/// How long an attached question waits for the candidate's notes. Retrieval
/// that is not back by then is skipped: the attached context is what this
/// answer is about, and an answer without notes beats a late one.
const ATTACHED_RETRIEVAL_BOUND: std::time::Duration = std::time::Duration::from_secs(4);

/// Answer a question the person typed, or one built from what they showed —
/// every screen, a pasted image, a dropped file.
///
/// The ordinary pipeline, entered without a spoken question: the attached
/// context is already in the session's attachment memory, and
/// [`build_package`] carries it in as evidence, exactly as it does for a
/// follow-up asked aloud later. Retrieval, the compliance gate, the streaming
/// engine, the diagram and the vault write-back are the same ones a spoken
/// question gets. What differs is ownership: this run is not the supervisor's,
/// so it carries its own cancellation token and its own version range.
pub(crate) async fn answer_attached(
    app: &AppHandle,
    question: &str,
    origin: Option<crate::vision::ask::ContextOrigin>,
    requires_code: bool,
    version: u64,
    cancellation: &crate::answer::supervisor::RunCancellation,
) -> Result<AnswerRun> {
    use crate::conversation::memory::{self, ConversationStore};
    let began = std::time::Instant::now();
    let app_state = app.state::<AppState>();
    let config = app_state.config().await;

    // The same conversation record a spoken turn writes, so a follow-up —
    // typed or spoken — resolves "it" against this question.
    let identity = app_state.vault.identity().ok();
    let session_id = crate::vision::ask::session_key(&app_state).await;
    let store = identity
        .as_ref()
        .map(|id| {
            let store = ConversationStore::open(&app_state.vault.conversation_path()?, id)?;
            Ok::<_, crate::error::AppError>(match session_id.clone() {
                Some(id) => store.with_conversation(id),
                None => store,
            })
        })
        .transpose()?;
    let history = store
        .as_ref()
        .map(|s| s.recent(1))
        .transpose()?
        .unwrap_or_default();
    let mut turn = store.as_ref().map(|s| s.begin(question, &[])).transpose()?;

    // A typed follow-up ("and its complexity?") is rewritten against the last
    // turn, as a spoken one is. Attached questions already say what they are.
    let mut resolved = question.to_owned();
    if origin.is_none() && memory::is_follow_up(question) && !history.is_empty() {
        match memory::resolve(
            &app_state.llm,
            &config,
            &app_state.secrets,
            question,
            &history,
            question,
        )
        .await
        {
            Ok(value) => {
                resolved = value.question;
                if let Some(turn) = turn.as_mut() {
                    turn.resolved_question.clone_from(&resolved);
                    turn.unresolved_references = value.unresolved_references;
                    turn.active_entities = value.entities;
                }
            }
            Err(error) => {
                tracing::warn!(target: "answer", %error, "could not resolve the typed follow-up; answering it as asked");
            }
        }
    }

    let state = attached_state(&resolved, requires_code);
    let retrieval = tokio::select! {
        biased;
        () = cancellation.cancelled() => {
            return Err(crate::error::AppError::cancelled("attached answer cancelled"));
        }
        () = tokio::time::sleep(ATTACHED_RETRIEVAL_BOUND) => {
            tracing::info!(target: "retrieval", version, "retrieval outran the attached-question bound; answering without notes");
            retrieval_loop::RetrievalResult::abandoned(&state)
        }
        result = retrieval_loop::run(
            &app_state.llm,
            &app_state.vault,
            &config,
            &app_state.secrets,
            &state,
            &resolved,
            Vec::new(),
        ) => result.unwrap_or_else(|error| {
            tracing::warn!(target: "retrieval", %error, "retrieval failed for an attached question; answering without notes");
            retrieval_loop::RetrievalResult::abandoned(&state)
        }),
    };
    let mut retrieval = retrieval;
    retrieval.plan.answer_mode =
        crate::vision::ask::attached_answer_mode(retrieval.plan.answer_mode, origin, requires_code);

    // Revision zero: no spoken question owns this, so the rolling screen cache
    // has nothing to offer it — the screens were read and attached already.
    let (mut package, _no_cached_screen) =
        build_package(app, &config, &retrieval, &resolved, 0, &state).await;

    let needed = attached_capability(package.answer_mode);
    let admission = crate::compliance::ComplianceGate::require(app, needed).await?;
    package.compliance = Some(
        admission.provenance(
            app_state
                .compliance_session()
                .await
                .map(|authorization| authorization.session_id),
        ),
    );
    let current_privacy = app_state.config().await.privacy;
    retain_permitted_evidence(&mut package.evidence, &current_privacy);

    let escalated = escalation::decide(&config, &state, &retrieval);
    tracing::info!(
        target: "answer",
        version,
        mode = package.answer_mode.as_str(),
        evidence = package.evidence.len(),
        role = escalated.role.as_str(),
        "answering an attached question"
    );
    let attached_switches = app_state.interview.switches();
    let attached_kind = crate::retrieval::kind::classify_with_mode(&resolved, package.answer_mode);
    let generation = Generation::new(&package, version)
        .with_role(escalated.role)
        .with_instruction(turn_instruction(attached_switches, attached_kind))
        .with_cancellation(cancellation.clone());
    let answer = app_state
        .answer
        .answer(app, &config, &app_state.secrets, &generation)
        .await;
    let answer = match answer {
        Ok(answer) => answer,
        Err(error) => {
            if let (Some(store), Some(turn)) = (&store, turn.as_mut()) {
                turn.status = "failed".into();
                turn.answer = error.to_string();
                let _ = store.save(turn);
            }
            return Err(error);
        }
    };

    let policy = attached_switches.diagram_policy(crate::retrieval::kind::classify_with_mode(
        &resolved,
        package.answer_mode,
    ));
    if policy != crate::session::workspace::DiagramPolicy::Skip {
        spawn_diagram_checked(
            app,
            version,
            resolved.clone(),
            answer.clone(),
            package.provenance(),
            DiagramFor::Interview,
            false,
            policy,
        );
    }

    if let (Some(store), Some(turn)) = (&store, turn.as_mut()) {
        turn.answer.clone_from(&answer);
        turn.resolved_question.clone_from(&resolved);
        turn.status = "complete".into();
        store.save(turn)?;
    }

    let run = AnswerRun {
        version,
        question: resolved,
        also_asked: Vec::new(),
        answer,
        evidence_used: package.evidence.len(),
        warmed_candidates: 0,
        escalation: escalated,
        asker: None,
        retrieval_ms: retrieval.elapsed_ms,
        total_ms: began.elapsed().as_millis() as u64,
        grounded: package.has_personal_evidence(),
        evidence_ids: package
            .evidence
            .iter()
            .map(|item| item.id.clone())
            .collect(),
    };
    postprocess_answer(app, &run).await;
    Ok(run)
}

/// The capability an attached answer needs: coding is authorised separately
/// from speech, as on the spoken path.
fn attached_capability(mode: AnswerMode) -> crate::compliance::Capability {
    if mode == AnswerMode::Coding {
        crate::compliance::Capability::CodingAnswer
    } else {
        crate::compliance::Capability::LiveAnswer
    }
}

/// Read already-validated rolling screen context for the current understanding.
///
/// This answer path never captures or uploads pixels. The session worker/tool
/// owns that privacy boundary, upload budget, and exact-key validation.
async fn cached_screen_context(
    app: &AppHandle,
    expected_revision: u64,
    expected_state: &InterviewState,
) -> Option<crate::vision::ScreenContextView> {
    // What the answer waits for is the *lookup*, not the capture: the frame and
    // its reading were prepared while the question was still being asked. If
    // this drifts towards the capture target, that overlap has stopped working.
    let lookup_began = std::time::Instant::now();
    let app_state = app.state::<AppState>();
    let config = app_state.config().await;
    if !config.features.vision || !config.privacy.allow_screen_capture {
        tracing::info!(target: "answer", "screen context is switched off in current settings");
        return None;
    }
    if !app_state.conversation.is_running().await {
        return None;
    }
    // An explicit screenshot is its own authority to look. The transcript
    // decides whether a spoken question is about the screen; a person pressing
    // the hotkey is pointing at something the transcript may never mention.
    // Privacy is unaffected — every gate above and below this still applies.
    let manual = app_state.screen_context.manual_screen_fidelity();
    let wanted_fidelity = manual.unwrap_or(expected_state.screen_fidelity);

    let reading = app_state.conversation.latest()?;
    if manual.is_none() && !screen_request_matches(&reading, expected_revision, expected_state) {
        return None;
    }
    let context = app_state.screen_context.context_on_selected_display(
        expected_revision,
        wanted_fidelity,
        config.overlay.ticker.display.as_deref(),
    )?;
    // Re-read every mutable authority after obtaining the cached value. A
    // settings update or newer understanding may have raced the lookup; never
    // consume the cloned analysis when its session/revision was invalidated.
    let current_config = app_state.config().await;
    let current = app_state.conversation.latest()?;
    if !app_state.screen_context.stats().running
        || !current_config.features.vision
        || !current_config.privacy.allow_screen_capture
        || (manual.is_none() && !current.state.needs_screen)
        || current.question_revision != expected_revision
        || current.question_revision != context.key.question_revision
        || wanted_fidelity != context.key.fidelity
        || (manual.is_none() && current.state.screen_fidelity != expected_state.screen_fidelity)
        || current_config
            .overlay
            .ticker
            .display
            .as_deref()
            .is_some_and(|selected| selected != context.key.display)
    {
        return None;
    }
    if !context.analysis.is_legible() {
        tracing::info!(target: "answer", "cached screen context is not legible enough to use");
        return None;
    }

    // Recorded only when a reading was actually produced: a question that had
    // no screen context did not spend this time, and counting it as zero would
    // flatter the p95 with every non-screen question in the session.
    app_state.benchmarks.record(
        Stage::QuestionToCachedScreen,
        lookup_began.elapsed().as_millis() as u64,
    );

    record(
        app,
        SessionEvent::Screenshot {
            at_ms: 0,
            display: context.frame.display.clone(),
            width: context.frame.width,
            height: context.frame.height,
        },
    )
    .await;
    // Session events contain metadata only. Keep the internal authority lease
    // attached to the derived reading for the final provider-boundary check.
    Some(context)
}

fn screen_request_matches(
    reading: &crate::conversation::VersionedState,
    expected_revision: u64,
    expected_state: &InterviewState,
) -> bool {
    reading.question_revision == expected_revision
        && expected_state.needs_screen
        && reading.state.needs_screen
        && !matches!(
            expected_state.screen_fidelity,
            crate::conversation::ScreenFidelity::None
        )
        && reading.state.screen_fidelity == expected_state.screen_fidelity
}

/// Assemble everything the answer model gets to see.
///
/// The fusion point: recent conversation, the vault evidence the judge chose,
/// and — when the question is about something visible — the screen, all in one
/// request rather than answered separately. "What's wrong with this code?"
/// needs both what is on screen and how this candidate has solved that kind of
/// thing before.
async fn build_package(
    app: &AppHandle,
    config: &crate::config::AppConfig,
    retrieval: &crate::retrieval::RetrievalResult,
    question: &str,
    question_revision: u64,
    expected_state: &InterviewState,
) -> (
    crate::context::ContextPackage,
    Option<crate::vision::ScreenContextView>,
) {
    let app_state = app.state::<AppState>();
    let contradictions = retrieval
        .judgement
        .as_ref()
        .map(|judgement| judgement.contradictions.clone())
        .unwrap_or_default();

    // The revision-bound understanding is the sole authority for whether the
    // answer may consume screen context. Retrieval can suggest search tactics,
    // but it cannot independently veto a validated screen request.
    let screen = cached_screen_context(app, question_revision, expected_state).await;

    let mut builder = ContextBuilder::new(
        question.to_owned(),
        retrieval.plan.answer_mode,
        if crate::retrieval::overview::is_overview(question) {
            // Every structural excerpt must reach synthesis; ordinary top-K and
            // interview evidence budgets must not omit later chapters.
            retrieval
                .evidence
                .iter()
                .map(|c| {
                    (c.text.chars().count() + c.path.len() + c.heading_trail().len() + 64)
                        .div_ceil(4)
                })
                .sum::<usize>()
                + 4_000
        } else {
            config.retrieval.evidence_token_budget
        },
    )
    .with_asks(expected_state.asks())
    .with_vault_evidence(&without_our_own_previous_answer(
        &retrieval.evidence,
        &expected_state
            .active_question
            .clone()
            .unwrap_or_else(|| question_revision.to_string()),
    ))
    .retrieval_incomplete(retrieval.exhausted)
    .with_retrieval_diagnostic(retrieval.diagnostic())
    .with_contradictions(contradictions)
    // Who asked matters on a panel: the recruiter and the engineer want
    // different answers to the same words, and an answer aimed at neither is
    // the usual result of not knowing which one is speaking.
    .with_asker(expected_state.current_speaker.as_deref())
    // How the candidate says it. Chosen from the same understanding reading
    // that decided everything above, so no extra model call is spent on style.
    .with_voice(voice_context(
        &app_state,
        config,
        expected_state,
        retrieval.plan.answer_mode,
    ));

    // What was said earlier in this interview is its own permission. It is not
    // the candidate's notes and it is not this question — it is the other
    // participants' words, reused, and a session may be authorised to answer
    // without being authorised to keep quoting back what was said ten minutes
    // ago.
    if expected_state.needs_session_memory
        && crate::compliance::ComplianceGate::permits(
            app,
            crate::compliance::Capability::SessionMemory,
        )
        .await
    {
        let semantic_questions = app_state
            .conversation
            .semantic_questions_before(question_revision, 8);
        builder = builder.with_semantic_questions(&semantic_questions);
    }

    if let Some(context) = screen.as_ref() {
        builder = builder.with_screen_context(context.analysis.describe());
    }

    // What the person showed this session — every screen at once, a pasted
    // image, a dropped file. Carried into every answer until the session
    // ends, so a follow-up asked aloud is answered against the same task.
    builder = builder.with_packed_evidence(crate::vision::ask::session_evidence(app).await);

    (builder.build(), screen)
}

/// Remove what current privacy settings forbid from an answer package.
///
/// Screen-derived text goes when screen capture is off. A file or a paste the
/// person attached is not screen capture — they handed it over — so it stays.
fn retain_permitted_evidence(
    evidence: &mut Vec<crate::context::PackedEvidence>,
    privacy: &crate::config::PrivacyConfig,
) {
    use crate::context::EvidenceSource;
    evidence.retain(|item| match item.source {
        EvidenceSource::Vault => privacy.allow_vault_access,
        EvidenceSource::Screen => {
            privacy.allow_screen_capture || crate::vision::ask::is_uploaded_evidence(&item.id)
        }
        _ => true,
    });
}

/// The understanding an attached question is answered under.
///
/// Built here rather than asked of the conversation model: the person stated
/// the question (or pointed at it), so there is nothing to interpret, and a
/// model call to restate it would cost time and money for no information.
fn attached_state(question: &str, requires_code: bool) -> InterviewState {
    InterviewState {
        intent: crate::conversation::Intent::Question,
        question_status: QuestionStatus::Complete,
        is_new_question: true,
        questions: Vec::new(),
        active_question: Some(question.to_owned()),
        answer_goal: Some(if requires_code {
            "Write a working solution to what was shown, then explain it briefly.".to_owned()
        } else {
            "Answer what was shown or asked, concretely.".to_owned()
        }),
        constraints: Vec::new(),
        topics: Vec::new(),
        // The candidate's notes are still worth a look: how they solved this
        // kind of thing before is what makes the answer theirs.
        needs_rag: true,
        needs_personal_context: false,
        needs_session_memory: false,
        // The context is already read and attached as evidence; nothing else
        // may go and capture a screen for this question.
        needs_screen: false,
        screen_fidelity: crate::conversation::ScreenFidelity::None,
        complexity: if requires_code {
            crate::conversation::Complexity::High
        } else {
            crate::conversation::Complexity::Medium
        },
        confidence: 1.0,
        specialist_hints: Vec::new(),
        interviewer_count: 1,
        current_speaker: None,
    }
}

/// Draft with two models and build the request that asks a third to choose.
///
/// Only the adjudication is streamed, so the reader still sees text arriving
/// rather than a long blank pause while the drafts are written.
///
/// `None` falls back to the ordinary single-model answer: a deliberation that
/// could not gather two opinions has nothing to deliberate about, and the
/// question still needs answering.
async fn deliberate(
    app_state: &AppState,
    config: &crate::config::AppConfig,
    package: &crate::context::ContextPackage,
    question: &str,
) -> Option<Vec<(String, String)>> {
    let drafts = escalation::draft(&app_state.llm, config, &app_state.secrets, package).await;
    let messages = escalation::adjudication(question, &drafts);

    if messages.is_none() {
        tracing::info!(target: "answer", drafts = drafts.len(), "not enough drafts to adjudicate");
    }
    messages
}

/// Start searching for a question that is still being asked.
///
/// Runs detached: the conversation loop must keep reading while this works, or
/// the speculation would cost exactly the latency it is meant to save.
///
/// The search is the plain hybrid one, not the planned loop — there is no
/// finished question to plan for, and calling a model on a half-sentence would
/// spend the budget this is trying to protect.
/// Append to the session log, if one is open.
async fn record(app: &AppHandle, event: SessionEvent) {
    let app_state = app.state::<AppState>();
    let session = app_state.session.read().await.clone();

    if let Some(session) = session {
        // Stamp the time here so callers do not each need the session clock.
        let stamped = stamp(event, session.elapsed_ms());
        if let Err(error) = session.append(stamped) {
            tracing::warn!(target: "session", %error, "could not record event");
        }
    }
}

/// Fill in the elapsed time on an event built without one.
fn stamp(event: SessionEvent, at_ms: u64) -> SessionEvent {
    match event {
        SessionEvent::Answer {
            question,
            text,
            grounded,
            evidence_ids,
            ..
        } => SessionEvent::Answer {
            at_ms,
            question,
            text,
            grounded,
            evidence_ids,
        },
        SessionEvent::Screenshot {
            display,
            width,
            height,
            ..
        } => SessionEvent::Screenshot {
            at_ms,
            display,
            width,
            height,
        },
        other => other,
    }
}

/// Watch for complete questions and answer them.
///
/// One answer at a time: a new question supersedes the previous one through the
/// engine's version counter rather than by racing two streams onto the overlay.
pub fn spawn(app: &AppHandle) -> tauri::async_runtime::JoinHandle<()> {
    crate::answer::supervisor::spawn(app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{Complexity, Intent};

    #[test]
    fn each_kind_gets_the_structure_its_switches_ask_for() {
        use crate::session::workspace::{LiveSwitches, TurnKind};
        let on = LiveSwitches::default();
        let off = LiveSwitches {
            coding_tests: false,
            ..on
        };
        assert_eq!(
            turn_instruction(on, TurnKind::Coding),
            Some(crate::answer::coding::STAFF_CODING_INSTRUCTION)
        );
        assert_eq!(
            turn_instruction(off, TurnKind::Coding),
            None,
            "off falls back to the short contract"
        );
        assert_eq!(
            turn_instruction(on, TurnKind::Architecture),
            Some(crate::answer::coding::ARCHITECTURE_SHAPE_INSTRUCTION)
        );
        assert_eq!(turn_instruction(on, TurnKind::Experience), None);
    }

    #[test]
    fn a_required_diagram_is_hinted_toward_the_shape_the_question_asks_for() {
        use crate::answer::diagram::{intent_kind, DiagramKind};
        assert_eq!(
            intent_kind("Walk me through the request path of a login."),
            DiagramKind::SequenceDiagram
        );
        assert_eq!(
            intent_kind("Design the data model for a ride sharing app."),
            DiagramKind::ErDiagram
        );
        assert_eq!(
            intent_kind("What deployment would you use for a multi-region API?"),
            DiagramKind::DeploymentDiagram
        );
        assert_eq!(
            intent_kind("How would you design a rate limiter?"),
            DiagramKind::SystemArchitecture
        );
    }

    #[test]
    fn training_diagrams_do_not_wait_for_an_interview_authorisation() {
        // A live training run asked for an architecture diagram twice and got
        // "live answering is not permitted": training holds no interview
        // session. Interview answers keep the check.
        assert!(DiagramFor::Interview.needs_live_answer_permission());
        assert!(!DiagramFor::Training.needs_live_answer_permission());
    }

    fn state(status: QuestionStatus, question: Option<&str>) -> InterviewState {
        InterviewState {
            questions: Vec::new(),
            intent: Intent::Question,
            question_status: status,
            is_new_question: true,
            active_question: question.map(ToOwned::to_owned),
            answer_goal: question.map(|_| "Answer the question.".to_owned()),
            constraints: Vec::new(),
            topics: Vec::new(),
            needs_rag: true,
            needs_personal_context: false,
            needs_session_memory: false,
            needs_screen: false,
            screen_fidelity: crate::conversation::ScreenFidelity::None,
            complexity: Complexity::Medium,
            confidence: 0.9,
            specialist_hints: Vec::new(),
            interviewer_count: 1,
            current_speaker: None,
        }
    }

    #[test]
    fn a_complete_question_is_answered() {
        assert!(should_answer(&state(
            QuestionStatus::Complete,
            Some("Why a ring buffer?")
        )));
    }

    #[test]
    fn a_forming_question_is_not_answered_yet() {
        // Answering a half-formed question spends the budget on a guess the
        // next reading invalidates.
        assert!(!should_answer(&state(
            QuestionStatus::Forming,
            Some("Why a ring")
        )));
    }

    #[test]
    fn screen_context_rejects_a_newer_unrelated_question_revision() {
        let expected = InterviewState {
            questions: Vec::new(),
            needs_screen: true,
            screen_fidelity: crate::conversation::ScreenFidelity::High,
            ..state(QuestionStatus::Complete, Some("Explain this code"))
        };
        let newer = crate::conversation::VersionedState {
            version: 22,
            transcript_revision: 30,
            question_revision: 8,
            state: expected.clone(),
            provider: "test".into(),
            model: "test".into(),
            latency_ms: 1,
            used_fallback: false,
            context: "newer question".into(),
        };
        assert!(!screen_request_matches(&newer, 7, &expected));
        assert!(screen_request_matches(&newer, 8, &expected));
        let mut no_longer_screen = newer;
        no_longer_screen.state.needs_screen = false;
        assert!(!screen_request_matches(&no_longer_screen, 8, &expected));
    }

    #[test]
    fn a_statement_is_not_answered() {
        assert!(!should_answer(&state(QuestionStatus::None, None)));
    }

    #[test]
    fn a_complete_status_with_no_text_is_not_answered() {
        assert!(!should_answer(&state(QuestionStatus::Complete, None)));
        assert!(!should_answer(&state(QuestionStatus::Complete, Some("  "))));
    }

    #[test]
    fn answer_orchestrator_has_no_legacy_direct_screen_upload_path() {
        let source = include_str!("orchestrator.rs");
        let direct_analysis = ["vision::", "analyse("].concat();
        let direct_capture = ["vision::", "capture("].concat();
        assert!(!source.contains(&direct_analysis));
        assert!(!source.contains(&direct_capture));
    }

    #[test]
    fn understanding_is_the_only_screen_context_gate_in_answer_assembly() {
        let source = include_str!("orchestrator.rs");
        let legacy_double_gate = ["if retrieval.plan.", "needs_screen"].concat();
        assert!(!source.contains(&legacy_double_gate));
        let expected = InterviewState {
            questions: Vec::new(),
            needs_screen: true,
            screen_fidelity: crate::conversation::ScreenFidelity::Low,
            ..state(QuestionStatus::Complete, Some("What is visible?"))
        };
        let reading = crate::conversation::VersionedState {
            version: 1,
            transcript_revision: 1,
            question_revision: 1,
            state: expected.clone(),
            provider: "test".into(),
            model: "test".into(),
            latency_ms: 1,
            used_fallback: false,
            context: String::new(),
        };
        assert!(screen_request_matches(&reading, 1, &expected));
    }

    #[test]
    fn screen_backed_packages_never_enter_uncoordinated_deliberation() {
        let source = include_str!("orchestrator.rs");
        assert!(source.contains("escalated.deliberate && screen_authority.is_none()"));
        assert!(source.contains("screen-backed answer bypasses uncoordinated deliberation"));

        let engine = include_str!("engine.rs");
        let validation = engine
            .find("validate_context_authority(&state, context).await")
            .expect("async screen lease validation");
        let request = engine
            .find("let messages = generation.messages()")
            .expect("provider request assembly");
        assert!(
            validation < request,
            "screen authority must be checked immediately before request assembly"
        );
    }

    #[test]
    fn done_to_production_success_has_no_async_postprocessing_boundary() {
        // Line endings are the checkout's business, not this test's: a file
        // that arrives with CRLF must not fail an assertion about control flow.
        let source = include_str!("orchestrator.rs").replace("\r\n", "\n");
        let after_generation = source
            .split_once(".answer(app, &config, &app_state.secrets, &generation)\n        .await?;")
            .expect("answer generation boundary")
            .1;
        let before_success = after_generation
            .split_once("Ok(AnswerRun {")
            .expect("answer production result")
            .0;
        assert!(
            !before_success.contains(".await"),
            "nothing after answer://done may re-enter the hard-deadline future"
        );

        let supervisor = include_str!("supervisor.rs");
        let deadline = supervisor
            .find("run_within_deadline(")
            .expect("hard deadline wrapper");
        let postprocess = supervisor
            .find("postprocess_answer(&handle, &answer).await")
            .expect("best-effort postprocessing");
        assert!(
            deadline < postprocess,
            "postprocessing follows answer production"
        );
    }

    #[test]
    fn hosted_done_is_the_last_operation_before_success_returns() {
        let source = include_str!("orchestrator.rs");
        let hosted = source
            .split_once("async fn hosted_answer(")
            .expect("hosted answer function")
            .1
            .split_once("fn emit_orchestration(")
            .expect("end of hosted answer function")
            .0;
        let publication = hosted
            .split_once("let emitted = cancellation")
            .expect("atomic hosted publication")
            .1;
        // Every answer event goes through the workspace layer, which records
        // it before emitting; the order of the three calls is what matters.
        let started = publication
            .find("workspace::started(")
            .expect("started event");
        let delta = publication.find("workspace::delta(").expect("delta event");
        let done = publication
            .find("&AnswerDone")
            .expect("answer done payload");
        let success = publication.find("Ok(response)").expect("success return");
        assert!(started < delta && delta < done && done < success);
        assert!(
            !publication[..success].contains(".await"),
            "hosted DONE must not be followed by awaited bookkeeping"
        );
    }

    #[test]
    fn hosted_transport_never_publishes_partial_text_before_fallback_is_decided() {
        let responses = include_str!("../llm/responses.rs");
        let streaming_callback = ["on_root", "_delta"].concat();
        assert!(!responses.contains(&streaming_callback));
        assert!(responses.contains("self.root_chunks.push(delta.to_owned())"));
        assert!(responses.contains("answer_chunks = state.root_chunks"));
        assert!(responses.contains("final_answer_if_terminal"));
    }

    #[test]
    fn bounded_diagnostic_agent_ids_do_not_expose_model_task_ids() {
        let raw = "candidate-salary-analysis";
        let first = opaque_agent_id("bounded", raw);
        assert_eq!(first, opaque_agent_id("bounded", raw));
        assert!(!first.contains(raw));

        let hosted_path = "/root/model_chosen_task_name";
        let hosted = opaque_agent_id("hosted", hosted_path);
        assert!(hosted.starts_with("hosted-"));
        assert!(!hosted.contains(hosted_path));

        let source = include_str!("orchestrator.rs");
        assert!(source.contains("opaque_agent_id(\"hosted\", &observation.agent_path)"));
    }

    /// A refused capability must produce no generation request at all.
    ///
    /// The property the acceptance suite states as "zero provider calls", held
    /// here against the source because the alternative is a test that needs a
    /// provider to prove one was not called.
    ///
    /// What it checks is an ordering: the gate has to sit above escalation,
    /// deliberation, the hosted path and the direct one, because each of those
    /// is a route to a model.
    #[test]
    fn nothing_reaches_a_model_before_the_capability_is_required() {
        let source = include_str!("orchestrator.rs");
        let body = source
            .split_once("async fn answer_question_inner(")
            .expect("the answer path")
            .1
            .split_once("\nasync fn hosted_answer(")
            .expect("its end")
            .0;

        let gate = body
            .find("ComplianceGate::require(app, needed)")
            .expect("the capability gate must be in the answer path");

        for generation in ["escalation::decide(", "deliberate(", "hosted_answer("] {
            let at = body
                .find(generation)
                .unwrap_or_else(|| panic!("{generation} should still be part of the answer path"));
            assert!(
                at > gate,
                "{generation} runs before the capability is required; a refused answer would \
                 already have reached a model"
            );
        }
    }

    /// Coding is gated on its own capability, not on the spoken one.
    ///
    /// An interview may permit a spoken answer and not a written solution, or
    /// the reverse. Collapsing them into one check would make the finer of the
    /// two permissions unreachable.
    #[test]
    fn a_coding_answer_asks_for_the_coding_capability() {
        let source = include_str!("orchestrator.rs");
        let body = source
            .split_once("async fn answer_question_inner(")
            .expect("the answer path")
            .1;
        let choice = body
            .split_once("let needed = ")
            .expect("the capability choice")
            .1
            .split_once(';')
            .expect("its end")
            .0;

        assert!(choice.contains("AnswerMode::Coding"));
        assert!(choice.contains("Capability::CodingAnswer"));
        assert!(choice.contains("Capability::LiveAnswer"));
    }

    #[test]
    fn an_attached_question_is_answered_as_a_complete_stated_question() {
        let state = attached_state("Solve the task on screens 01–02: two-sum", true);

        assert!(
            should_answer(&state),
            "nothing to wait for: the person stated it"
        );
        assert_eq!(
            state.active_question.as_deref(),
            Some("Solve the task on screens 01–02: two-sum")
        );
        assert!(state.needs_rag, "the candidate's notes are still consulted");
        assert!(
            !state.needs_screen,
            "nothing may capture again for this question"
        );
        assert_eq!(
            state.complexity,
            Complexity::High,
            "a coding task gets the stronger budget"
        );
        assert!(state.validate().is_ok(), "{:?}", state.validate());

        let plain = attached_state("What does this PDF ask?", false);
        assert_eq!(plain.complexity, Complexity::Medium);
    }

    #[test]
    fn attached_coding_answers_need_the_coding_capability() {
        assert_eq!(
            attached_capability(AnswerMode::Coding),
            crate::compliance::Capability::CodingAnswer
        );
        assert_eq!(
            attached_capability(AnswerMode::ScreenDominant),
            crate::compliance::Capability::LiveAnswer
        );
    }

    #[test]
    fn the_attached_path_gates_before_it_generates() {
        let source = include_str!("orchestrator.rs");
        let body = source
            .split_once("pub(crate) async fn answer_attached(")
            .expect("the attached path")
            .1
            .split_once("\nfn attached_capability(")
            .expect("its end")
            .0;
        let gate = body
            .find("ComplianceGate::require(app, needed)")
            .expect("the capability gate");
        let generate = body.find(".answer(app, &config").expect("the generation");
        let filter = body
            .find("retain_permitted_evidence(")
            .expect("the privacy filter");
        assert!(gate < generate, "a refused answer must not reach a model");
        assert!(
            filter < generate,
            "privacy is applied before the request is built"
        );
    }

    fn evidence(
        id: &str,
        source: crate::context::EvidenceSource,
    ) -> crate::context::PackedEvidence {
        crate::context::PackedEvidence {
            id: id.into(),
            source,
            origin: "test".into(),
            text: "text".into(),
            supports_personal_claim: false,
        }
    }

    #[test]
    fn with_screen_capture_off_attached_files_stay_and_screen_text_goes() {
        use crate::context::EvidenceSource;
        let mut items = vec![
            evidence("screen", EvidenceSource::Screen),
            evidence("attached_screen_1", EvidenceSource::Screen),
            evidence("attached_file_2", EvidenceSource::Screen),
            evidence("note", EvidenceSource::Vault),
        ];
        let mut privacy = crate::config::AppConfig::default().privacy;
        privacy.allow_screen_capture = false;
        privacy.allow_vault_access = true;

        retain_permitted_evidence(&mut items, &privacy);

        let kept: Vec<_> = items.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(kept, ["attached_file_2", "note"]);

        privacy.allow_vault_access = false;
        retain_permitted_evidence(&mut items, &privacy);
        assert_eq!(items.len(), 1, "vault notes go when vault access is off");
    }

    /// Session memory is asked for where it is read, not once at the top.
    ///
    /// Reusing what was said earlier in the interview is a different permission
    /// from answering: it is the other participants' words, quoted back.
    #[test]
    fn session_memory_is_gated_where_it_is_gathered() {
        let source = include_str!("orchestrator.rs");
        let body = source
            .split_once("async fn build_package(")
            .expect("the package builder")
            .1
            .split_once("\n/// Draft with two models")
            .expect("its end")
            .0;

        let gate = body
            .find("Capability::SessionMemory")
            .expect("session memory must be gated");
        let read = body
            .find("semantic_questions_before(")
            .expect("session memory must still be readable");
        assert!(
            gate < read,
            "the permission must be checked before the questions are gathered"
        );
    }
}
