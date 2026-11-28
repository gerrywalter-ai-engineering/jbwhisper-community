//! Offline acceptance for the live workspace (spec §8 phase 9, §9).
//!
//! ```text
//! cargo test --test live_workspace_acceptance -- --nocapture
//! ```
//!
//! The eval set's questions are driven through the interview repository the
//! way each answer path drives it, in all three cells of F8 — the classic
//! pipeline, Agent 01 → Agent 02 in training, and system audio answered by
//! Agent 02 — with the answerer and every switch changed mid-run. The notes
//! come from the fixture vault through the real local grounding, so evidence
//! is real evidence. Then the record is checked the way §9 states it.

mod support;

use std::sync::Arc;

use sb_interviewer_lib::live::ground::{
    compress_query, excerpt_of, keyword_candidates, strength_of, GroundMode,
};
use sb_interviewer_lib::retrieval::kind::classify;
use sb_interviewer_lib::session::repo::{
    project, EvidenceRecord, InterviewRepo, SearchRecord, StartRecord,
};
use sb_interviewer_lib::session::store::SessionStore;
use sb_interviewer_lib::session::workspace::{
    AnswerState, Answerer, Author, Basis, Part, SearchHit, TurnKind,
};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct Question {
    q: String,
}

#[derive(Debug, Deserialize)]
struct EvalSet {
    vault: Vec<Question>,
    general: Vec<Question>,
    architecture: Vec<Question>,
}

fn eval_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../enhancements/live-workspace/eval")
}

fn notes() -> Vec<(String, String)> {
    let vault = eval_dir().join("vault");
    let mut notes = Vec::new();
    for folder in std::fs::read_dir(&vault).expect("vault") {
        for file in std::fs::read_dir(folder.expect("folder").path()).expect("files") {
            let file = file.expect("file").path();
            let relative = file
                .strip_prefix(&vault)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            notes.push((relative, std::fs::read_to_string(&file).unwrap()));
        }
    }
    notes
}

/// One answer, the way its path drives the repository: search, notes if any,
/// start, stream in parts, finish.
fn answer(
    repo: &InterviewRepo,
    vault: &support::Vault,
    version: u64,
    question: &str,
    author: Author,
    notes_first: bool,
) {
    let config = &vault.config;
    let query = compress_query(question);
    let hits = vault
        .index
        .search_text(&query, config.retrieval.fts_candidates)
        .unwrap_or_default();
    let candidates = keyword_candidates(&hits, config, &query);
    let search = SearchRecord {
        raw: question.to_owned(),
        query,
        mode: "keyword".into(),
        elapsed_ms: 1,
        hits: candidates
            .iter()
            .map(|c| SearchHit {
                id: c.id.clone(),
                score: c.fused_score,
            })
            .collect(),
        index_revision: "fixture:10".into(),
        from_cache: false,
    };
    let evidence = (!candidates.is_empty()).then(|| EvidenceRecord {
        strength: strength_of(
            &candidates,
            GroundMode::Keyword,
            config.live.evidence_min_score(),
        ),
        excerpts: candidates.iter().map(excerpt_of).collect(),
        index_revision: "fixture:10".into(),
    });
    let has_notes = evidence.is_some();
    let kind = classify(question);

    match author {
        // The classic path knows its version before it searches.
        Author::Classic => {
            repo.search(version, question, kind, search);
            if let Some(evidence) = evidence {
                repo.evidence(version, question, kind, evidence);
            }
        }
        // GPT-Live searches while the question is still being asked.
        _ => repo.pending(author, question, search, evidence),
    }
    let two_part = has_notes && notes_first;
    let meta = repo.started(StartRecord {
        version,
        question: question.to_owned(),
        kind,
        author,
        evidence_only: two_part,
        mode: "hybrid".into(),
        ..StartRecord::default()
    });
    assert_eq!(
        meta.basis,
        if two_part {
            Basis::Grounded
        } else {
            Basis::Live
        },
        "{question}"
    );
    let grounded = "Short answer from the notes.";
    let live = "And in general, the trade-off is latency against cost.";
    if two_part {
        repo.delta(version, false, Part::Grounded, grounded);
        repo.delta(version, false, Part::Live, live);
        repo.finished(
            version,
            false,
            AnswerState::Done,
            grounded,
            live,
            None,
            120,
            900,
        );
    } else {
        repo.delta(version, false, Part::Live, live);
        repo.finished(version, false, AnswerState::Done, live, "", None, 120, 900);
    }
    if kind == TurnKind::Architecture {
        repo.diagram(
            version,
            "system_architecture",
            "flowchart",
            "flowchart LR\nA-->B",
            true,
        );
    }
}

#[tokio::test]
async fn every_answerer_produces_a_complete_honest_record() {
    let set: EvalSet =
        serde_json::from_str(&std::fs::read_to_string(eval_dir().join("questions.json")).unwrap())
            .unwrap();
    let owned = notes();
    let borrowed: Vec<(&str, &str)> = owned
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    let Some(vault) = support::Vault::with_notes(&borrowed).await else {
        return;
    };

    let directory = tempfile::tempdir().unwrap();
    let log = Arc::new(SessionStore::create(directory.path(), "acceptance").unwrap());
    let repo = InterviewRepo::new();
    repo.begin(Some(Arc::clone(&log)));

    // The three cells of F8, in one interview, with the answerer switched
    // between them and every switch flipped and flipped back on the way.
    let questions: Vec<&str> = set
        .vault
        .iter()
        .chain(&set.general)
        .chain(&set.architecture)
        .map(|question| question.q.as_str())
        .collect();
    let cells = [Author::Classic, Author::Agent02, Author::Agent02];
    let mut version = 0;
    for (index, question) in questions.iter().enumerate() {
        let cell = index * cells.len() / questions.len();
        let author = cells[cell];
        if index > 0 && cell != (index - 1) * cells.len() / questions.len() {
            repo.set_answerer(if author == Author::Classic {
                Answerer::Classic
            } else {
                Answerer::Agent02
            });
        }
        if index == 10 {
            repo.set_switch("notesFirst", "off");
        }
        if index == 12 {
            repo.set_switch("notesFirst", "on");
            repo.set_switch("diagrams", "always");
            repo.set_switch("codingTests", "off");
            repo.set_switch("screensJoin", "off");
        }
        if index == 14 {
            repo.set_switch("diagrams", "auto");
            repo.set_switch("codingTests", "on");
            repo.set_switch("screensJoin", "on");
        }
        version += 1;
        let notes_first = repo.switches().notes_first;
        answer(&repo, &vault, version, question, author, notes_first);
    }

    let state = repo.snapshot();

    // §9.11 — every committed question has a recorded vault search.
    assert_eq!(state.turns.len(), questions.len());
    assert!(
        state.turns.iter().all(|turn| !turn.searches.is_empty()),
        "a turn without a search"
    );

    // §9.12 — every grounded part resolves to stored evidence that is in the
    // vault at the recorded path; nothing is grounded without it.
    let mut grounded = 0;
    for turn in &state.turns {
        for answer in &turn.answers {
            if answer.basis == Basis::Grounded {
                grounded += 1;
                assert!(
                    !answer.evidence.is_empty(),
                    "grounded without evidence: {}",
                    turn.question
                );
                for id in &answer.evidence {
                    let excerpt = state.excerpts.get(id).expect("the excerpt is stored");
                    let (_, note) = owned
                        .iter()
                        .find(|(path, _)| *path == excerpt.path)
                        .expect("the note exists");
                    let probe: String = excerpt
                        .text
                        .split_whitespace()
                        .take(6)
                        .collect::<Vec<_>>()
                        .join(" ");
                    let flat = note.split_whitespace().collect::<Vec<_>>().join(" ");
                    assert!(
                        flat.contains(&probe),
                        "excerpt not in {}: {probe}",
                        excerpt.path
                    );
                }
            }
            assert_eq!(answer.state, AnswerState::Done);
        }
    }
    assert!(
        grounded >= 20,
        "only {grounded} grounded answers on a vault built for them"
    );

    // §9.14 — Agent 02 answered in both of its cells, one author per turn.
    let agent02 = state
        .turns
        .iter()
        .filter(|turn| {
            turn.answers
                .iter()
                .all(|answer| answer.author == Author::Agent02)
        })
        .count();
    assert!(
        agent02 >= questions.len() / 2,
        "Agent 02 answered {agent02} turns"
    );
    assert!(state.turns.iter().all(|turn| turn
        .answers
        .iter()
        .map(|answer| answer.author)
        .collect::<std::collections::HashSet<_>>()
        .len()
        == 1));

    // §9.4 — architecture turns carry their diagram.
    assert!(state
        .turns
        .iter()
        .filter(|turn| turn.kind == TurnKind::Architecture)
        .all(|turn| turn.answers.iter().any(|answer| answer.diagram.is_some())));

    // The switch changes are on the record, in order.
    assert!(
        state.switch_changes.len() >= 9,
        "{:?}",
        state.switch_changes
    );

    // §9.13 — a repeated question costs no search and no model call.
    let first = &state.turns[0];
    let ids = first.answers[0].evidence.clone();
    if !ids.is_empty() {
        let cached = repo
            .cached_grounded(&first.question, &ids)
            .expect("served from the interview");
        assert_eq!(cached.turn_id, first.turn_id);
    }

    // Replay equals the screen, and a restore after a crash brings it back.
    let events = SessionStore::read(log.path()).unwrap();
    let replayed = project(&events);
    let live_json = serde_json::to_value(&state).unwrap();
    let replay_json = serde_json::to_value(&replayed).unwrap();
    if live_json != replay_json {
        for key in ["turns", "excerpts", "switches", "answerer", "switchChanges"] {
            if live_json[key] != replay_json[key] {
                if key == "turns" {
                    for (index, (live, replay)) in live_json[key]
                        .as_array()
                        .unwrap()
                        .iter()
                        .zip(replay_json[key].as_array().unwrap())
                        .enumerate()
                    {
                        if live != replay {
                            for (field, value) in live.as_object().unwrap() {
                                assert!(
                                    replay[field] == *value,
                                    "turn {index} field {field}: live {value} replay {}",
                                    replay[field]
                                );
                            }
                        }
                    }
                }
                panic!(
                    "{key} differs: live {} replay {}",
                    live_json[key], replay_json[key]
                );
            }
        }
    }
    let restored = InterviewRepo::new();
    restored.restore(&events, None);
    assert_eq!(restored.snapshot().turns.len(), questions.len());

    println!(
        "turns {} · grounded {grounded} · Agent 02 turns {agent02} · switch changes {} · log lines {}",
        state.turns.len(),
        state.switch_changes.len(),
        events.len()
    );
}
