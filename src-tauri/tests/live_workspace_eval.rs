//! The live workspace eval set, offline.
//!
//! ```text
//! cargo test --test live_workspace_eval -- --nocapture
//! ```
//!
//! The fixture vault in `enhancements/live-workspace/eval/vault` is indexed
//! by the real index, and every question in `questions.json` goes through the
//! same local grounding the live answer path uses: compress the question,
//! keyword search, keep only what actually matches, decide the strength. No
//! model and no network, so it runs in CI and on every phase.
//!
//! What it holds the workspace to (spec §4 F1, §9):
//!
//! * a vault-answerable question finds its note first, ≥ 90 %;
//! * the search is far inside the 900 ms budget;
//! * a general-knowledge question is not grounded in somebody's notes;
//! * the local classifier names the kind an engineer would, ≥ 90 %.

mod support;

use std::time::Instant;

use sb_interviewer_lib::live::ground::{
    compress_query, keyword_candidates, strength_of, GroundMode,
};
use sb_interviewer_lib::retrieval::kind::classify;
use sb_interviewer_lib::session::workspace::{Strength, TurnKind};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct Question {
    q: String,
    #[serde(default)]
    note: Option<String>,
    kind: TurnKind,
}

#[derive(Debug, Deserialize)]
struct EvalSet {
    vault: Vec<Question>,
    general: Vec<Question>,
    architecture: Vec<Question>,
    coding: Vec<Question>,
}

fn eval_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("enhancements")
        .join("live-workspace")
        .join("eval")
}

fn load() -> (EvalSet, Vec<(String, String)>) {
    let dir = eval_dir();
    let set: EvalSet = serde_json::from_str(
        &std::fs::read_to_string(dir.join("questions.json")).expect("questions.json"),
    )
    .expect("questions.json parses");
    let vault = dir.join("vault");
    let mut notes = Vec::new();
    for folder in std::fs::read_dir(&vault).expect("vault") {
        let folder = folder.expect("entry").path();
        for file in std::fs::read_dir(&folder).expect("folder") {
            let file = file.expect("entry").path();
            let relative = file
                .strip_prefix(&vault)
                .expect("inside the vault")
                .to_string_lossy()
                .replace('\\', "/");
            notes.push((relative, std::fs::read_to_string(&file).expect("note")));
        }
    }
    notes.sort();
    (set, notes)
}

fn percentile(mut values: Vec<f64>, p: f64) -> f64 {
    values.sort_by(f64::total_cmp);
    let index = ((values.len() as f64 - 1.0) * p).round() as usize;
    values[index]
}

#[test]
fn the_eval_set_is_complete() {
    let (set, notes) = load();
    assert_eq!(set.vault.len(), 30);
    assert_eq!(set.general.len(), 15);
    assert_eq!(set.architecture.len(), 10);
    assert_eq!(set.coding.len(), 10);
    assert_eq!(notes.len(), 10);
    for question in &set.vault {
        let note = question
            .note
            .as_deref()
            .expect("a vault question names its note");
        assert!(
            notes.iter().any(|(path, _)| path == note),
            "{note} is not in the fixture vault"
        );
    }
}

#[test]
fn the_local_classifier_names_the_kind() {
    let (set, _) = load();
    let all: Vec<&Question> = set
        .vault
        .iter()
        .chain(&set.general)
        .chain(&set.architecture)
        .chain(&set.coding)
        .collect();
    let misses: Vec<String> = all
        .iter()
        .filter(|question| classify(&question.q) != question.kind)
        .map(|question| {
            format!(
                "{:?} → {:?}, expected {:?}",
                question.q,
                classify(&question.q),
                question.kind
            )
        })
        .collect();
    let accuracy = 1.0 - misses.len() as f64 / all.len() as f64;
    println!(
        "kind accuracy {:.1} % ({} of {})",
        accuracy * 100.0,
        all.len() - misses.len(),
        all.len()
    );
    for miss in &misses {
        println!("  miss: {miss}");
    }
    assert!(accuracy >= 0.9, "kind accuracy {accuracy:.2}: {misses:#?}");
}

#[tokio::test]
async fn vault_questions_find_their_note_first_and_general_ones_find_none() {
    let (set, notes) = load();
    let borrowed: Vec<(&str, &str)> = notes
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_str()))
        .collect();
    let Some(vault) = support::Vault::with_notes(&borrowed).await else {
        return;
    };
    let config = &vault.config;
    let min_score = config.live.evidence_min_score();

    let ground = |question: &str| {
        let began = Instant::now();
        let query = compress_query(question);
        let hits = vault
            .index
            .search_text(&query, config.retrieval.fts_candidates)
            .unwrap_or_default();
        let candidates = keyword_candidates(&hits, config, &query);
        (candidates, began.elapsed().as_secs_f64() * 1000.0)
    };

    // Vault-answerable: the right note first.
    let mut first = 0;
    let mut strong = 0;
    let mut latencies = Vec::new();
    for question in &set.vault {
        let expected = question.note.as_deref().unwrap_or_default();
        let (candidates, elapsed) = ground(&question.q);
        latencies.push(elapsed);
        let top = candidates.first().map(|candidate| candidate.path.as_str());
        if top == Some(expected) {
            first += 1;
        } else {
            println!(
                "  wrong note: {:?} → {top:?}, expected {expected}",
                question.q
            );
        }
        if !candidates.is_empty()
            && strength_of(&candidates, GroundMode::Keyword, min_score) == Strength::Strong
        {
            strong += 1;
        }
    }
    let first_rate = f64::from(first) / set.vault.len() as f64;
    let p50 = percentile(latencies.clone(), 0.5);
    let p95 = percentile(latencies, 0.95);
    println!(
        "correct note first {:.1} % · strong {strong}/30 · keyword p50 {p50:.1} ms · p95 {p95:.1} ms",
        first_rate * 100.0
    );
    assert!(first_rate >= 0.9, "correct note first only {first_rate:.2}");
    assert!(
        p95 <= 900.0,
        "keyword grounding p95 {p95:.1} ms is over the budget"
    );

    // General knowledge: nobody's notes.
    let grounded: Vec<String> = set
        .general
        .iter()
        .filter_map(|question| {
            let (candidates, _) = ground(&question.q);
            candidates
                .first()
                .map(|candidate| format!("{:?} → {}", question.q, candidate.path))
        })
        .collect();
    let clean = 1.0 - grounded.len() as f64 / set.general.len() as f64;
    println!("general questions not grounded {:.1} %", clean * 100.0);
    for line in &grounded {
        println!("  grounded anyway: {line}");
    }
    assert!(
        clean >= 0.8,
        "general questions grounded in notes: {grounded:#?}"
    );
}
