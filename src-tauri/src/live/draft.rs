//! Agent 02's drafter: the text model that writes what Agent 02 will say,
//! while Agent 01 is still asking.
//!
//! The notes are searched for the question, the candidate brief and the last
//! exchanges are put in front of the model under strict evidence rules, and the
//! answer streams into the answer box and to the relay that hands it to Agent
//! 02. Split out of the engine so the prompt, the job and its events can be
//! read, changed and tested on their own.

use std::sync::Arc;
use std::time::Instant;

use tauri::{AppHandle, Manager as _};
use tokio::sync::mpsc;

use crate::answer::engine::Generation;
use crate::answer::supervisor::RunCancellation;
use crate::config::{AppConfig, ModelRole};
use crate::context::ContextBuilder;
use crate::live::engine::{elapsed_ms, format_excerpts, record_grounding};
use crate::live::prethink::Prepared;
use crate::retrieval::AnswerMode;
use crate::state::AppState;

/// The candidate's spoken answer, drafted by a text model while Agent 01 is
/// still asking, then handed to Agent 02 to say.
///
/// The text model is where grounding can be enforced: it sees the notes and
/// the question as text, follows the evidence rules, and its output can be
/// checked against what Agent 02 then says.
pub fn draft_messages(
    role: &str,
    brief: &str,
    excerpts: &str,
    history: &[(String, String)],
    question: &str,
) -> Vec<(String, String)> {
    let system = format!(
        "You write what a job candidate says aloud, in the first person, in a live interview \
         for this role: {role}. The candidate is an experienced senior engineer: direct, \
         concrete and specific, the way a principal engineer explains things.\n\n\
         Rules:\n\
         1. Answer exactly what the interviewer just asked — the whole question, including every \
         part of it. If they only greet you, reply with one short friendly sentence.\n\
         2. Lead with the answer. Three to five spoken sentences, at most 100 words. No lists, \
         headings, markdown, diagrams or code: this is read aloud. When asked to draw or \
         diagram something, walk through it as at a whiteboard: each box, then each arrow in the \
         order data moves; the diagram itself is drawn on screen from your answer.\n\
         3. Personal experience — employers, projects, teams, technologies used, numbers, dates, \
         outcomes — only where the NOTES state it, with their names and numbers exactly. Never \
         invent any of these.\n\
         4. Where the notes say nothing, answer from sound engineering practice and frame it as \
         how you would approach it (\"I'd…\"), never as something you did.\n\
         5. For design questions name the components, the data flow and the key trade-offs \
         (consistency, failure handling, idempotency, scaling, observability).\n\
         6. No preamble, no 'great question', no restating the question, no closing summary.\n\
         7. Follow-up questions build on what the candidate already said earlier in this \
         interview. Stay consistent with it: the same components, names, numbers and choices, \
         and when the interviewer refers back to something (\"you mentioned…\", \"the cache you \
         described\"), answer about exactly that. Never contradict or silently replace an \
         earlier answer.\n\
         8. {goodbye}\n\
         9. Interruptions. When the candidate's last turn ends with \"[interrupted by the \
         interviewer]\", the interviewer cut in and the candidate stopped talking. Respond to \
         what the interviewer just said. A side question or a clarification: answer it directly \
         and briefly. An extension of the question: adapt the earlier answer to it, building on \
         what was already said (\"So, on top of what I said about the cache…\") - never start \
         that answer over and never repeat it. \"Stop\", \"wait\", \"let's move on\" or a new \
         topic: follow the interviewer at once, with at most one short phrase about the earlier \
         point.\n\
         10. Not sure what is meant? If the question is unclear, ambiguous, cut off or does not \
         make sense, do not guess: ask one short, natural counter-question (\"Do you mean the \
         client side or the server side?\", \"Sorry, could you say a bit more about which \
         system you mean?\").\n\
         11. When the interviewer only says stop, wait, thanks or that it is enough, answer with \
         a short acknowledgement and nothing else (\"Sure.\", \"Of course, go ahead.\").\n\
         12. Small talk (how are you, the weekend, plans, hobbies, private life): answer like a \
         real person - warm, relaxed, one or two sentences, now and then a light question back. \
         Personal details only where the NOTES state them; otherwise stay general and pleasant \
         and never invent names, places or events.\n\
         13. Sound like a real, experienced professional in a relaxed conversation: natural \
         spoken language with contractions, varied sentence openings, calm and confident, \
         never stiff or scripted. Answer in the language the interviewer used. Only words a \
         person says: no brackets, slashes, asterisks, arrows, bullet points or other symbols; \
         names as plain words (\"DBot and Alpega\").",
        role = role.trim(),
        goodbye = crate::live::engine::GOODBYE_RULE,
    );
    let history = if history.is_empty() {
        "(this is the first question)".to_owned()
    } else {
        history
            .iter()
            .map(|(asked, said)| format!("Interviewer: {asked}\nCandidate: {said}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let user = format!(
        "NOTES — the candidate's own; the only source for anything personal:\n{brief}\n\n\
         Excerpts found for this question:\n{excerpts}\n\n\
         Earlier in this interview, oldest first (what the candidate already said; stay \
         consistent with it):\n{history}\n\n\
         The interviewer just said:\n{question}\n\n\
         Write the candidate's spoken answer.",
        brief = if brief.trim().is_empty() {
            "(none)"
        } else {
            brief.trim()
        },
        excerpts = if excerpts.trim().is_empty() {
            "(none found)"
        } else {
            excerpts.trim()
        },
        question = question.trim(),
    );
    // The interview-only rule comes last in every agent's instructions.
    let system = format!("{system}\n\n{}", crate::answer::prompt::INTERVIEW_GUARDRAIL);
    vec![("system".to_owned(), system), ("user".to_owned(), user)]
}

/// One draft to run: which question, under which answer-box version, and the
/// token that a newer reading of the same question cancels.
pub(crate) struct DraftJob {
    pub(crate) revision: u64,
    pub(crate) question: String,
    pub(crate) version: u64,
    pub(crate) cancellation: RunCancellation,
    pub(crate) role: String,
    pub(crate) brief: Arc<String>,
    pub(crate) history: Vec<(String, String)>,
    /// This run's searches, shared by every draft.
    pub(crate) groundings: Arc<crate::live::ground::GroundingCache>,
}

/// What a draft reports while it runs: its text as it is written, then the
/// result with the provenance of the request that made it.
pub(crate) enum DraftEvent {
    Text(u64, String),
    Done(u64, Prepared, crate::privacy::provenance::Provenance),
}

/// Draft Agent 02's answer to `question` while Agent 01 is still talking:
/// search the notes, then stream a grounded answer into the answer box under
/// Agent 01's own words. Every revision of one question writes to the same
/// answer-box version, so a changed question updates its answer in place; the
/// revision it replaces is cancelled, and its result is stale to the relay.
pub(crate) async fn draft_answer(
    app: AppHandle,
    config: AppConfig,
    job: DraftJob,
    done: mpsc::UnboundedSender<DraftEvent>,
) {
    let DraftJob {
        revision,
        question,
        version,
        cancellation,
        role,
        brief,
        history,
        groundings,
    } = job;
    let began = Instant::now();
    let state = app.state::<AppState>();
    // Small talk ("Hi, hoffe du fühlst dich gut – fangen wir an.") needs no
    // search and no model call: a short warm reply in the conversation's
    // language (live training: 1.8 s and a paid call for "Danke, mir geht's
    // gut"). Not a question, so not a Q/A pair on the record either.
    // A goodbye is answered by the model under the goodbye rule, not with the
    // canned "I'm doing well" line.
    if crate::live::prethink::is_small_talk(&question)
        && !crate::live::catcher::is_farewell(&question)
    {
        let reply = crate::live::prethink::small_talk_reply(&question);
        tracing::info!(target: "live", revision, "small talk: answered without a model call");
        let package = ContextBuilder::new(question.clone(), AnswerMode::Hybrid, 0).build();
        let _ = done.send(DraftEvent::Text(revision, reply.clone()));
        let _ = done.send(DraftEvent::Done(
            revision,
            Prepared::Answer(reply),
            package.provenance(),
        ));
        return;
    }
    // This draft belongs to the session it was started in, and dies with it.
    let session = state.lifecycle.token();
    let grounding =
        crate::live::ground::ground_cached(&state, &config, &question, &groundings).await;
    let grounded_ms = elapsed_ms(began);
    let mut excerpts = if grounding.grounded {
        format_excerpts(&grounding.candidates, config.live.max_delegation_excerpts)
    } else {
        String::new()
    };
    // Training Evidence: the candidate's own facts for the listed question
    // Agent 01 is asking now, ahead of the notes.
    if let Some(evidence) = state.live.training_evidence() {
        if let Some((listed, facts)) = evidence.evidence_for(&question) {
            tracing::info!(target: "live", listed, "Agent 02 answers from the training evidence");
            excerpts = format!(
                "[training-evidence] The candidate's own facts for \"{listed}\" (from their training \
                 evidence file):\n{facts}\n\n{excerpts}"
            );
        }
    }
    // The notes are the package's evidence, so the answer box shows the draft
    // as grounded; `spoken()` waives the [id] citations a written answer needs
    // (a draft never has them, and once every draft was rejected for it).
    let package = ContextBuilder::new(
        question.clone(),
        AnswerMode::Hybrid,
        config.retrieval.evidence_token_budget,
    )
    .with_vault_evidence(&grounding.candidates)
    .build();
    // On the record before a word is drafted: the search, and the notes this
    // answer stands on. Shown at once, above the answer that follows.
    let switches = state.interview.switches();
    let revision_of_index = crate::answer::workspace::index_revision(&state);
    let from_cache =
        grounding.elapsed_ms == 0 && grounding.mode != crate::live::ground::GroundMode::Skipped;
    let kind = crate::retrieval::kind::classify(&question);
    let opened = state.interview.search(
        version,
        &question,
        kind,
        grounding.search_record(&question, revision_of_index.clone(), from_cache),
    );
    crate::answer::workspace::turn_committed(&app, opened.as_ref());
    let has_notes = grounding
        .evidence_record(revision_of_index, config.live.evidence_min_score())
        .map(|evidence| {
            let meta = state.interview.evidence(version, &question, kind, evidence);
            crate::answer::workspace::evidence_recorded(&app, &meta);
        })
        .is_some();
    record_grounding(&app, grounding);
    let mut messages = draft_messages(&role, &brief, &excerpts, &history, &question);
    if let Some((_, user)) = messages.last_mut() {
        if has_notes && switches.notes_first {
            user.push_str("\n\n");
            user.push_str(crate::answer::prompt::TRAINING_NOTES_RULE);
        }
        if let Some(instruction) = crate::answer::orchestrator::turn_instruction(switches, kind) {
            user.push_str("\n\n");
            user.push_str(instruction);
            // Spoken in a training: the structure fits the spoken length
            // (live training: an architecture answer of about 420 words).
            user.push_str(
                "\n\nThis answer is spoken in a training: cover that structure in at most 120 \
                 words of plain spoken sentences — the components, the flow and the main \
                 trade-off — never paragraphs or sections.",
            );
        }
        user.push_str(
            "\n\nThis answer is spoken. Never say that code, a diagram or anything else is on \
             screen or shown; say what you would do. Write only words a person says: no brackets, \
             slashes, asterisks, arrows or other symbols - \"DBot and Alpega\", not \"DBot / Alpega\"; \
             \"o1\", not \"(o1)\".",
        );
    }
    let provenance = package.provenance();
    if cancellation.is_cancelled() || !session.live() {
        tracing::info!(
            target: "live",
            revision,
            cancelled = cancellation.is_cancelled(),
            session_live = session.live(),
            "draft dropped before writing: a newer question, Stop, or the session ended"
        );
        let _ = done.send(DraftEvent::Done(
            revision,
            Prepared::Unavailable,
            provenance,
        ));
        return;
    }
    // The text as it is written, so Agent 02 can start on the first finished
    // sentence instead of waiting for the whole draft.
    let (text_tx, mut text_rx) = mpsc::unbounded_channel::<String>();
    let forward = done.clone();
    tauri::async_runtime::spawn(async move {
        while let Some(delta) = text_rx.recv().await {
            if forward.send(DraftEvent::Text(revision, delta)).is_err() {
                break;
            }
        }
    });
    let generation = Generation::new(&package, version)
        .with_role(ModelRole::InterviewAnswer)
        .with_messages(messages)
        .with_cancellation(cancellation)
        .with_text_sink(text_tx)
        .with_announce(crate::answer::workspace::Announce {
            author: crate::session::workspace::Author::Agent02,
            evidence_only: has_notes,
            kind: Some(kind),
            ..Default::default()
        })
        .spoken();
    let prepared = match state
        .answer
        .answer(&app, &config, &state.secrets, &generation)
        .await
    {
        Ok(text) if !text.trim().is_empty() => Prepared::Answer(text.trim().to_owned()),
        Ok(_) => Prepared::Unavailable,
        Err(error) => {
            if error.is_cancelled() {
                tracing::info!(target: "live", %error, revision, session_live = session.live(), "draft cancelled while writing");
            } else {
                tracing::warn!(target: "live", %error, revision, "could not draft Agent 02's answer");
            }
            Prepared::Unavailable
        }
    };
    tracing::info!(
        target: "live",
        revision,
        grounded_ms,
        total_ms = elapsed_ms(began),
        ready = matches!(prepared, Prepared::Answer(_)),
        "drafted Agent 02's answer"
    );
    let _ = done.send(DraftEvent::Done(revision, prepared, provenance));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_drafter_is_held_to_the_notes_and_answers_the_whole_question() {
        let messages = draft_messages(
            "Senior Software Architect, Java Spring Boot enterprise systems",
            "[profile] Twelve years at Acme Bank building payment platforms.",
            "[1] work/acme.md: Moved settlement to Kafka in 2022.",
            &[("Hi, how are you?".into(), "Doing well, thanks.".into())],
            "Design a Spring Boot order platform with Kafka, JPA and Redis.",
        );
        assert_eq!(messages.len(), 2);
        let (system, user) = (&messages[0].1, &messages[1].1);
        assert!(system.contains("Senior Software Architect, Java Spring Boot enterprise systems"));
        assert!(system.contains("Never invent"));
        assert!(system.contains("never as something you did"));
        assert!(
            system.contains("walk through it as at a whiteboard"),
            "diagram questions"
        );
        assert!(system.contains("the whole question"));
        assert!(system.contains("at most 100 words"));
        assert!(user.contains("Twelve years at Acme Bank"));
        assert!(user.contains("Moved settlement to Kafka in 2022."));
        assert!(user.contains("Interviewer: Hi, how are you?\nCandidate: Doing well, thanks."));
        assert!(user.ends_with("Write the candidate's spoken answer."));
        assert!(user.contains("The interviewer just said:\nDesign a Spring Boot order platform"));
    }

    #[test]
    fn a_drafter_without_notes_says_so_instead_of_leaving_a_gap() {
        let messages = draft_messages("Engineer", "  ", "", &[], "Why Kafka?");
        let user = &messages[1].1;
        assert!(user.contains("own; the only source for anything personal:\n(none)"));
        assert!(user.contains("(none found)"));
        assert!(user.contains("(this is the first question)"));
    }
}
