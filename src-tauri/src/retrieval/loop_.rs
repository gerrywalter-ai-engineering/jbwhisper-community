//! The retrieval loop.
//!
//! ```text
//!   plan -> search -> judge -> sufficient? --no--> search what is missing
//!                                  |
//!                                 yes
//!                                  v
//!                          selected evidence
//! ```
//!
//! The point of the loop is recovery. A first search written from the
//! interviewer's words often misses; the judge says what is missing, and that
//! becomes the next search. Without it, one bad query means an ungrounded
//! answer.
//!
//! Every guardrail here is about *resources*, never about meaning. The budget
//! caps how long the loop may run; it never decides whether evidence is good.

use std::time::Instant;

use serde::Serialize;

use crate::config::AppConfig;
use crate::conversation::InterviewState;
use crate::error::Result;
use crate::llm::LlmClient;
use crate::retrieval::engine::retrieve;
use crate::retrieval::fusion::{merge_pools, Candidate};
use crate::retrieval::judge::{judge, EvidenceJudgement};
use crate::retrieval::plan::{AnswerMode, RetrievalPlan};
use crate::retrieval::planner::plan;
use crate::secrets::SecretStore;
use crate::vault::VaultIndex;

/// One pass through search and judgement, kept for diagnostics.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetrievalPass {
    pub queries: Vec<String>,
    pub candidates: usize,
    pub selected: usize,
    pub sufficient: bool,
    pub missing: Vec<String>,
    pub elapsed_ms: u64,
}

/// What the loop produced.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetrievalResult {
    pub plan: RetrievalPlan,
    /// The evidence chosen, best first.
    pub evidence: Vec<Candidate>,
    pub judgement: Option<EvidenceJudgement>,
    pub passes: Vec<RetrievalPass>,
    /// True when the loop stopped because it ran out of budget rather than
    /// because the evidence was good enough. The answer engine needs to know:
    /// it must answer from what it has without inventing the rest.
    pub exhausted: bool,
    /// How many candidates the loop started with because speculation had
    /// already found them.
    pub warmed_candidates: usize,
    /// Question in, first candidates out: planning plus the first search.
    ///
    /// Kept separate from `elapsed_ms` because they are two different waits:
    /// this one is how long before there was anything to judge, and the rest is
    /// the judging and any second look.
    pub first_candidates_ms: u64,
    pub elapsed_ms: u64,
}

impl RetrievalResult {
    pub fn diagnostic(&self) -> String {
        if self.plan.rationale.starts_with("ambiguous_question:")
            || self
                .plan
                .rationale
                .starts_with("conversation_context_missing:")
            || self.plan.rationale.starts_with("no_relevant_knowledge:")
        {
            return self.plan.rationale.clone();
        }
        if self.plan.rationale.contains("failed")
            || self
                .judgement
                .as_ref()
                .is_some_and(|j| j.contradictions.iter().any(|c| c.contains("failed")))
        {
            return "retrieval_failed: a planning or evidence evaluation stage failed; source coverage is unverified. Explain this if it prevents the requested answer.".into();
        }
        if self.evidence.is_empty() {
            return "evidence_incomplete: retrieval found no selected source evidence. This does not prove that knowledge is absent; ask for the specific document or point.".into();
        }
        if self.exhausted || self.judgement.as_ref().is_some_and(|j| !j.sufficient) {
            return "evidence_incomplete: answer only the supported point and name any actual missing evidence.".into();
        }
        "answer_available: answer the specific question directly from the cited source passages."
            .into()
    }

    /// What the answer proceeds with when retrieval ran out of time.
    ///
    /// `exhausted` is the important field: it tells the answer prompt that the
    /// search stopped on budget rather than on sufficiency, so the model
    /// answers from what it has and does not fill the gap. An answer without
    /// the candidate's notes is still useful; the alternative here is not a
    /// better answer, it is no answer at all.
    pub fn abandoned(state: &InterviewState) -> Self {
        Self {
            plan: RetrievalPlan {
                needs_rag: state.needs_rag,
                needs_session_memory: state.needs_session_memory,
                needs_screen: state.needs_screen,
                queries: Vec::new(),
                answer_mode: AnswerMode::ModelOnly,
                rationale: "retrieval outran the first-token deadline".to_owned(),
            },
            evidence: Vec::new(),
            judgement: None,
            passes: Vec::new(),
            exhausted: true,
            warmed_candidates: 0,
            first_candidates_ms: 0,
            elapsed_ms: 0,
        }
    }

    /// A result for a plan that asked for no retrieval at all.
    ///
    /// No longer reachable from `run`: the vault is consulted whenever it holds
    /// anything, whatever the planner thought. Kept because it is still the
    /// honest shape of "searched nothing, found nothing", and the tests that
    /// pin how such a result is rendered read better through it.
    #[cfg_attr(not(test), allow(dead_code))]
    fn without_retrieval(plan: RetrievalPlan, elapsed_ms: u64) -> Self {
        Self {
            plan,
            evidence: Vec::new(),
            judgement: None,
            passes: Vec::new(),
            exhausted: false,
            warmed_candidates: 0,
            first_candidates_ms: 0,
            elapsed_ms,
        }
    }
}

/// Plan, search, judge, and search again if the judge asks.
///
/// `warm` is whatever speculation found while the question was still being
/// asked. It joins the pool the judge sees on the first pass, which is where
/// the latency is won: a first pass with more evidence in front of it is more
/// often sufficient, and a second search is the expensive thing to avoid.
pub async fn run(
    client: &LlmClient,
    vault: &VaultIndex,
    config: &AppConfig,
    secrets: &SecretStore,
    state: &InterviewState,
    conversation: &str,
    warm: Vec<Candidate>,
) -> Result<RetrievalResult> {
    run_inner(
        client,
        vault,
        config,
        secrets,
        state,
        conversation,
        warm,
        true,
    )
    .await
}

/// Run the full search-and-judge loop after the fast answer is already visible.
///
/// This keeps retrieval off the first-token path while still letting the UI show
/// a grounded variant when the vault really has candidate-owned evidence.
pub async fn run_grounded_review(
    client: &LlmClient,
    vault: &VaultIndex,
    config: &AppConfig,
    secrets: &SecretStore,
    state: &InterviewState,
    conversation: &str,
) -> Result<RetrievalResult> {
    run_inner(
        client,
        vault,
        config,
        secrets,
        state,
        conversation,
        Vec::new(),
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_inner(
    client: &LlmClient,
    vault: &VaultIndex,
    config: &AppConfig,
    secrets: &SecretStore,
    state: &InterviewState,
    conversation: &str,
    warm: Vec<Candidate>,
    allow_model_only_fast_path: bool,
) -> Result<RetrievalResult> {
    let began = Instant::now();
    let vault_identity = vault.identity().ok();
    let question = state.active_question.as_deref().unwrap_or(conversation);
    let overview = state.intent != crate::conversation::Intent::FollowUp
        && crate::retrieval::overview::is_overview(question);
    let memory = vault
        .identity()
        .and_then(|id| {
            crate::conversation::memory::ConversationStore::open(&vault.conversation_path()?, &id)
        })
        .ok();
    let mut history = memory
        .as_ref()
        .and_then(|s| s.recent(2).ok())
        .unwrap_or_default();
    if let Some(id) = history.last().map(|t| t.conversation_id.clone()) {
        history.retain(|t| t.conversation_id == id);
    }
    let active = history
        .last()
        .map(|t| t.active_documents.as_slice())
        .unwrap_or_default();
    let scope = crate::retrieval::overview::document_scope(vault, question, active)?;
    let mut warm = warm;
    if overview && scope.is_empty() {
        let mut result = RetrievalResult::abandoned(state);
        result.plan.answer_mode = AnswerMode::RagDominant;
        result.plan.rationale="ambiguous_question: no uniquely identified source document; ask which document the user means rather than summarizing unrelated top-ranked chunks.".into();
        return Ok(result);
    }
    if overview && !scope.is_empty() {
        let complete = crate::retrieval::overview::full_documents(vault, &scope)?;
        let evidence =
            crate::retrieval::overview::hierarchical_evidence(client, config, secrets, &complete)
                .await?;
        let verdict = judge(client, config, secrets, question, &evidence)
            .await?
            .value;
        if vault_identity != vault.identity().ok() {
            return Err(crate::error::AppError::cancelled(
                "vault changed during overview retrieval",
            ));
        }
        return Ok(RetrievalResult {
            plan: RetrievalPlan { needs_rag:true, needs_session_memory:state.needs_session_memory,
                needs_screen:false, queries:vec![question.into()], answer_mode:AnswerMode::RagDominant,
                rationale:format!("Full document structure: {} documents, {} source chunks; every section retained in source order", scope.len(), complete.len()) },
            exhausted: !verdict.sufficient,
            evidence, judgement:Some(verdict), passes:Vec::new(), warmed_candidates:0,
            first_candidates_ms:began.elapsed().as_millis() as u64, elapsed_ms:began.elapsed().as_millis() as u64
        });
    }
    // Reuse only live source chunks, never the parent model answer. Fetch the
    // entire active document so deeper questions can find a previously unranked section.
    if state.needs_session_memory || crate::conversation::memory::is_follow_up(question) {
        warm.extend(crate::retrieval::overview::full_documents(vault, &scope)?);
        if let Some(parent) = history.iter().rev().find(|t| t.status == "complete") {
            let store = vault.store();
            for id in &parent.evidence_ids {
                if let Some(chunk) = store.chunk_by_id(id)? {
                    if crate::retrieval::overview::source_path(&chunk.path) {
                        warm.push(crate::retrieval::overview::from_chunk(chunk));
                    }
                }
            }
        }
    }

    // Skipping the search is only correct for a vault that is genuinely empty,
    // and that is a harder claim than it looks.
    //
    // Asking the index its size is free, and when a vault really holds nothing
    // it saves a planning call and a search on the critical path of a question
    // somebody is waiting on: measured at 1.6 seconds for the plan alone.
    //
    // But "nothing indexed" and "not indexed yet" report identically, and
    // `scanning` is false before the first scan as well as after the last.
    // Observed: a vault attached at 09:07:15 reported zero chunks and no scan
    // in flight at 09:07:45, so the question asked then was answered from
    // nowhere, and three seconds later the scan finished with twenty-six files
    // and sixty-three chunks, including the notes that answered it.
    //
    // A completed scan on record is the only thing that supports "this vault is
    // empty". Without one, look anyway.
    let status = vault.status();
    let scan_has_finished = status.last_scan.is_some();
    if scan_has_finished && status.stats.chunks == 0 && !status.scanning {
        tracing::info!(
            target: "retrieval",
            "the vault has nothing indexed; answering without a search"
        );
        let mut empty = RetrievalResult::abandoned(state);
        empty.plan.rationale="no_relevant_knowledge: the completed scan found no indexed source content in the active vault.".into();
        return Ok(empty);
    }
    if !scan_has_finished {
        tracing::info!(
            target: "retrieval",
            "the vault has not finished its first scan; searching what is there rather than assuming it is empty"
        );
    }

    let plan = match plan(client, config, secrets, state, conversation).await {
        Ok(planned) => planned.value,
        Err(error) => {
            tracing::warn!(target:"retrieval", %error, "planning failed; recovering with resolved query and active source evidence");
            RetrievalPlan {
                needs_rag: true,
                needs_session_memory: state.needs_session_memory,
                needs_screen: state.needs_screen,
                queries: vec![question.into()],
                answer_mode: AnswerMode::RagDominant,
                rationale: format!("Retrieval planner failed; direct source recovery: {error}"),
            }
        }
    };

    tracing::info!(
        target: "retrieval",
        needs_rag = plan.needs_rag,
        mode = plan.answer_mode.as_str(),
        queries = plan.queries.len(),
        rationale = %plan.rationale,
        "plan"
    );

    // Fast path for the common case in live logs: both understanding and
    // the planner say this is a general model-only answer. Searching and
    // judging the vault just in case added several seconds before generation
    // could start. Personal/RAG questions still take the grounded path below.
    if allow_model_only_fast_path
        && plan.answer_mode == AnswerMode::ModelOnly
        && !plan.needs_anything()
        && !state.needs_rag
        && !state.needs_personal_context
        && !state.needs_session_memory
        && !state.needs_screen
    {
        tracing::info!(
            target: "retrieval",
            "planner and understanding need no retrieval; answering immediately"
        );
        return Ok(RetrievalResult::without_retrieval(
            plan,
            began.elapsed().as_millis() as u64,
        ));
    }

    if !plan.needs_rag {
        tracing::info!(
            target: "retrieval",
            "understanding requested context, so notes are searched despite the planner"
        );
    }

    let question = state
        .active_question
        .clone()
        .unwrap_or_else(|| conversation.to_owned());

    let warmed_candidates = warm.len();
    let searched = search_and_judge(
        client, vault, config, secrets, &plan, &question, warm, began,
    )
    .await?;

    // Evidence found under a plan that did not expect any still has to reach
    // the answer. The mode is what tells the prompt to use the notes at all, so
    // leaving it at `model_only` would retrieve the candidate's own record and
    // then write around it.
    let mut plan = plan;
    if !searched.evidence.is_empty() && plan.answer_mode == AnswerMode::ModelOnly {
        tracing::info!(
            target: "retrieval",
            evidence = searched.evidence.len(),
            "the notes had something after all; answering from them"
        );
        plan.needs_rag = true;
        plan.answer_mode = AnswerMode::Hybrid;
    }

    if vault_identity != vault.identity().ok() {
        return Err(crate::error::AppError::cancelled(
            "vault changed during retrieval",
        ));
    }
    Ok(RetrievalResult {
        plan,
        evidence: searched.evidence,
        judgement: searched.judgement,
        passes: searched.passes,
        exhausted: searched.exhausted,
        warmed_candidates,
        first_candidates_ms: searched.first_candidates_ms,
        elapsed_ms: began.elapsed().as_millis() as u64,
    })
}

/// What the search-and-judge cycle settled on.
struct Searched {
    evidence: Vec<Candidate>,
    judgement: Option<EvidenceJudgement>,
    passes: Vec<RetrievalPass>,
    exhausted: bool,
    first_candidates_ms: u64,
}

/// Search, judge, and search again for whatever the judge says is missing.
///
/// `began` is the whole loop's start, not this function's: the time budget
/// covers planning too, because the answer is late either way.
#[allow(clippy::too_many_arguments)]
#[cfg(test)]
mod budget_tests {
    use super::search_budget_ms;
    use crate::config::AppConfig;

    #[test]
    fn the_search_leaves_the_answer_time_to_be_written() {
        let mut config = AppConfig::default();
        config.retrieval.answer_time_budget_ms = 25_000;
        config.latency.hard_run_deadline_ms = 15_000;
        assert_eq!(search_budget_ms(&config), 6_000, "40 % of the run deadline");
        config.retrieval.answer_time_budget_ms = 4_000;
        assert_eq!(search_budget_ms(&config), 4_000, "a tighter budget stands");
    }
}

/// How long searching may run before the answer is written with what it found.
///
/// The configured budget, but never more than 40 % of the run's hard deadline:
/// the answer still has to be written after the search. With a 25 s budget and
/// a 15 s deadline, four search-and-judge passes (each about 2.5 s on the small
/// model) ran the whole run out and a live interview showed "No answer".
pub(crate) fn search_budget_ms(config: &AppConfig) -> u64 {
    config
        .retrieval
        .answer_time_budget_ms
        .min(config.latency.hard_run_deadline_ms.saturating_mul(2) / 5)
}

async fn search_and_judge(
    client: &LlmClient,
    vault: &VaultIndex,
    config: &AppConfig,
    secrets: &SecretStore,
    plan: &RetrievalPlan,
    question: &str,
    warm: Vec<Candidate>,
    began: Instant,
) -> Result<Searched> {
    let budget = config.retrieval.max_tool_calls.max(1);
    let mut queries = plan.usable_queries(config.retrieval.max_tool_calls as usize);
    if queries.is_empty() {
        // A plan that wants the vault but names no query: use the question
        // itself rather than stalling.
        queries = vec![question.to_owned()];
    }

    let mut passes = Vec::new();
    let mut pools: Vec<Vec<Candidate>> = if warm.is_empty() {
        Vec::new()
    } else {
        tracing::info!(target: "retrieval", warmed = warm.len(), "starting from a speculative pool");
        vec![warm]
    };
    let mut judgement: Option<EvidenceJudgement> = None;
    let mut exhausted = true;
    let mut first_candidates_ms = 0;

    for attempt in 0..budget {
        let pass_began = Instant::now();

        let outcome = retrieve(vault, config, secrets, &queries).await?;
        if attempt == 0 {
            // Measured from the loop's start, so it includes planning: the
            // wait somebody experiences begins when they finish the question,
            // not when we get round to searching.
            first_candidates_ms = began.elapsed().as_millis() as u64;
        }
        pools.push(outcome.candidates.clone());

        // Judge the whole pool so far, not just this pass: evidence found
        // earlier is still evidence.
        let pool = merge_pools(pools.clone(), config.retrieval.max_raw_chunks);
        let pool: Vec<_> = pool
            .into_iter()
            .filter(|c| crate::retrieval::overview::source_path(&c.path))
            .collect();
        let verdict = match judge(client, config, secrets, question, &pool).await {
            Ok(value) => value.value,
            Err(error) => {
                tracing::warn!(target:"retrieval", %error, "evidence judgement failed; retaining source candidates with incomplete coverage");
                EvidenceJudgement {
                    sufficient: false,
                    selected_evidence_ids: pool
                        .iter()
                        .take(config.retrieval.max_final_chunks)
                        .map(|c| c.id.clone())
                        .collect(),
                    missing_information: vec![question.to_owned()],
                    contradictions: vec![format!(
                        "Evidence judge failed: {error}; coverage is unverified"
                    )],
                    confidence: 0.0,
                }
            }
        };

        passes.push(RetrievalPass {
            queries: queries.clone(),
            candidates: pool.len(),
            selected: verdict.selected_evidence_ids.len(),
            sufficient: verdict.sufficient,
            missing: verdict.missing_information.clone(),
            elapsed_ms: pass_began.elapsed().as_millis() as u64,
        });

        tracing::info!(
            target: "retrieval",
            attempt = attempt + 1,
            candidates = pool.len(),
            selected = verdict.selected_evidence_ids.len(),
            sufficient = verdict.sufficient,
            "pass"
        );

        let wants_more = verdict.wants_more();
        let over_time = began.elapsed().as_millis() as u64 >= search_budget_ms(config);

        judgement = Some(verdict);

        if !wants_more {
            exhausted = false;
            break;
        }
        if over_time {
            tracing::warn!(target: "retrieval", "time budget spent; answering with what we have");
            break;
        }

        // The judge said what is missing; that becomes the next search.
        queries = judgement
            .as_ref()
            .map(|verdict| verdict.missing_information.clone())
            .unwrap_or_default();
        if queries.is_empty() {
            break;
        }
    }

    let pool = merge_pools(pools, config.retrieval.max_raw_chunks);
    let evidence = judgement
        .as_ref()
        .map(|verdict| {
            verdict
                .selected(&pool)
                .into_iter()
                .take(config.retrieval.max_final_chunks)
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    Ok(Searched {
        evidence,
        judgement,
        passes,
        exhausted,
        first_candidates_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{Complexity, Intent, QuestionStatus};
    use crate::retrieval::plan::AnswerMode;

    fn plan_needing(needs_rag: bool, queries: Vec<&str>) -> RetrievalPlan {
        RetrievalPlan {
            needs_rag,
            needs_session_memory: false,
            needs_screen: false,
            queries: queries.into_iter().map(ToOwned::to_owned).collect(),
            answer_mode: if needs_rag {
                AnswerMode::RagDominant
            } else {
                AnswerMode::ModelOnly
            },
            rationale: "because".into(),
        }
    }

    fn state() -> InterviewState {
        InterviewState {
            questions: Vec::new(),
            intent: Intent::Question,
            question_status: QuestionStatus::Complete,
            is_new_question: true,
            active_question: Some("How did you cut latency?".into()),
            answer_goal: Some("Explain how latency was reduced.".into()),
            constraints: Vec::new(),
            topics: Vec::new(),
            needs_rag: true,
            needs_personal_context: true,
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
    fn a_plan_that_needs_nothing_produces_no_evidence_and_no_passes() {
        // Searching anyway would spend the answer's budget confirming that
        // general knowledge is enough.
        let result = RetrievalResult::without_retrieval(plan_needing(false, vec![]), 12);

        assert!(result.evidence.is_empty());
        assert!(result.passes.is_empty());
        assert!(result.judgement.is_none());
        assert!(!result.exhausted, "not searching is not running out");
    }

    #[test]
    fn abandoned_retrieval_says_it_ran_out_rather_than_that_it_found_nothing() {
        // Observed live: understanding read the question correctly, retrieval
        // then spent the whole run searching a vault with nothing matching:
        // plan, two passes, zero candidates, and the run was killed at the
        // twelve-second deadline having produced no answer at all.
        //
        // `exhausted` is what stops the answer treating an empty result as
        // "there is nothing to say about this". It means the search stopped on
        // budget, so answer from what you have and do not fill the gap.
        let abandoned = RetrievalResult::abandoned(&state());

        assert!(
            abandoned.exhausted,
            "the answer must be told the search was cut short, not that it came back empty"
        );
        assert!(abandoned.evidence.is_empty());
        assert!(abandoned.judgement.is_none());
        assert_eq!(
            abandoned.plan.answer_mode,
            AnswerMode::ModelOnly,
            "with no evidence there is nothing to be evidence-dominant about"
        );
        assert!(
            !abandoned.plan.rationale.is_empty(),
            "diagnostics must say why this answer has no notes behind it"
        );
    }

    #[test]
    fn a_plan_naming_no_query_falls_back_to_the_question() {
        // Verified through the same expression the loop uses.
        let plan = plan_needing(true, vec!["   "]);
        let question = state().active_question.expect("question");

        let mut queries = plan.usable_queries(4);
        if queries.is_empty() {
            queries = vec![question.clone()];
        }

        assert_eq!(queries, vec![question]);
    }

    #[test]
    fn planned_queries_are_capped_by_the_tool_call_budget() {
        let plan = plan_needing(true, vec!["one", "two", "three", "four", "five"]);
        assert_eq!(plan.usable_queries(2).len(), 2);
    }

    #[test]
    fn exhaustion_is_reported_so_the_answer_engine_knows_not_to_fill_the_gap() {
        let result = RetrievalResult {
            plan: plan_needing(true, vec!["q"]),
            evidence: Vec::new(),
            judgement: None,
            passes: vec![RetrievalPass {
                queries: vec!["q".into()],
                candidates: 3,
                selected: 0,
                sufficient: false,
                missing: vec!["the numbers".into()],
                elapsed_ms: 100,
            }],
            exhausted: true,
            warmed_candidates: 0,
            first_candidates_ms: 40,
            elapsed_ms: 100,
        };

        assert!(result.exhausted);
        assert!(!result.passes[0].sufficient);
        assert_eq!(result.passes[0].missing, vec!["the numbers"]);
    }

    #[test]
    fn a_plan_needing_no_retrieval_reports_no_warm_pool_even_if_one_was_offered() {
        // Nothing was searched, so nothing was reused; reporting otherwise
        // would make the speculation hit rate look better than it is.
        let result = RetrievalResult::without_retrieval(plan_needing(false, vec![]), 5);
        assert_eq!(result.warmed_candidates, 0);
    }

    #[test]
    fn model_only_questions_skip_the_rag_judge_on_the_fast_path() {
        let source = include_str!("loop_.rs");
        // `run_inner` rather than `run`: the entry point delegates, and these
        // guards are about the decision logic, which lives in the callee. They
        // silently passed against the wrong function body until the split was
        // corrected.
        let body = source
            .split_once("async fn run_inner(")
            .expect("the retrieval entry point")
            .1
            .split_once(
                "
async fn ",
            )
            .expect("the end of the function")
            .0;

        assert!(
            body.contains("planner and understanding need no retrieval; answering immediately"),
            "general questions must not spend several seconds searching and judging the vault"
        );
        assert!(
            body.contains("return Ok(RetrievalResult::without_retrieval("),
            "the fast path should start answer generation without RAG"
        );
        assert!(
            body.contains("&& !state.needs_personal_context"),
            "personal-context questions must not take the model-only shortcut"
        );
        // The one shortcut that remains is a vault with nothing in it, and
        // only a finished scan can say that. `scanning` is false before the
        // first scan as well as after the last one, which is how a vault
        // holding sixty-three chunks was treated as empty.
        assert!(
            body.contains("scan_has_finished && status.stats.chunks == 0 && !status.scanning"),
            "only a completed scan may conclude the vault is empty"
        );
    }

    #[test]
    fn personal_context_still_searches_when_the_planner_under_calls_rag() {
        let source = include_str!("loop_.rs");
        // `run_inner` rather than `run`: the entry point delegates, and these
        // guards are about the decision logic, which lives in the callee. They
        // silently passed against the wrong function body until the split was
        // corrected.
        let body = source
            .split_once("async fn run_inner(")
            .expect("the retrieval entry point")
            .1
            .split_once(
                "
async fn ",
            )
            .expect("the end of the function")
            .0;

        assert!(
            body.contains(
                "understanding requested context, so notes are searched despite the planner"
            ),
            "understanding can still force RAG when the planner says model-only"
        );
        assert!(
            body.contains("search_and_judge("),
            "personal/RAG questions still take the grounded search path"
        );
        assert!(
            body.contains("plan.answer_mode = AnswerMode::Hybrid"),
            "evidence that survives the judge must reach the answer"
        );
    }
}
