//! Training Mode, end to end against the real vault, indexer and retrieval.
//!
//! Nothing here is mocked. The entry is written by the production code path, the
//! index is the real SQLite/FTS5 index, the search is the one the model's tools
//! call, and the evidence packaging is the one the answer prompt is built from.
//!
//! The claim being checked is the one the brief ends on: a question-and-answer
//! pair captured from live audio can be saved to the Obsidian vault and
//! retrieved as grounded RAG knowledge. The capture half is covered
//! exhaustively by the pairing engine's own tests, which can drive every branch
//! deterministically; this covers everything after it.

mod support;

use sb_interviewer_lib::audio::AudioSource;
use sb_interviewer_lib::context::{
    is_generated_answer, is_trained_answer, ContextBuilder, EvidenceSource,
};
use sb_interviewer_lib::ingest::training::{self, ReviewStatus, TrainingEntry, TranscriptLine};
use sb_interviewer_lib::ingest::TranscriptLine as ReexportedLine;
use sb_interviewer_lib::retrieval::fusion::{Candidate, Retriever};
use sb_interviewer_lib::retrieval::AnswerMode;

fn entry() -> TrainingEntry {
    TrainingEntry {
        id: training::entry_id("acceptance", 1, "How did you cut the tail latency?"),
        question: "How did you cut the tail latency?".to_owned(),
        answer: "We replaced the allocator and pooled the request buffers. p99 went from \
                 410ms to 74ms over the following week."
            .to_owned(),
        category: "Performance".to_owned(),
        tags: vec!["latency".to_owned()],
        session: "acceptance".to_owned(),
        asked_by: Some("Tom".to_owned()),
        started_at_ms: 412_300,
        ended_at_ms: 448_900,
        recorded_at: training::now_rfc3339(),
        confidence: 0.82,
        review_status: ReviewStatus::Approved,
        transcript: vec![
            TranscriptLine {
                source: AudioSource::System,
                text: "How did you cut the tail latency?".to_owned(),
                at_ms: 412_300,
            },
            TranscriptLine {
                source: AudioSource::Microphone,
                text: "We replaced the allocator and pooled the request buffers.".to_owned(),
                at_ms: 418_000,
            },
        ],
    }
}

/// A captured answer reaches the vault as a readable, fully-described note.
#[tokio::test]
async fn a_captured_answer_becomes_an_obsidian_note_with_its_metadata() {
    let vault = support::Vault::empty().await;
    let root = vault.index.root().expect("vault root");

    let entry = entry();
    let ingested = training::store(&vault.index, &root, &vault.config, &entry)
        .await
        .expect("the trained answer was written");

    // Where it landed decides how it is treated later, so it is worth asserting
    // rather than assuming.
    assert!(
        is_trained_answer(&ingested.path),
        "a captured answer must be filed as the candidate's own: {}",
        ingested.path
    );
    assert!(
        !is_generated_answer(&ingested.path),
        "and must never be mistaken for one this application wrote: {}",
        ingested.path
    );
    assert!(ingested.path.contains("Performance"), "{}", ingested.path);

    let written = std::fs::read_to_string(root.resolve(&ingested.path).expect("resolves"))
        .expect("the note is on disk");

    // Every field the brief asks an entry to carry.
    for expected in [
        "source_kind: trained_answer",
        "trained: true",
        "category: \"Performance\"",
        "session: \"acceptance\"",
        "asked_by: \"Tom\"",
        "answered_by: candidate",
        "started_at_ms: 412300",
        "ended_at_ms: 448900",
        "confidence: 0.82",
        "review_status: approved",
        "## Question",
        "## Answer",
        "## Transcript",
    ] {
        assert!(written.contains(expected), "missing {expected}:\n{written}");
    }

    // The evidence trail: the words themselves, with their timestamps.
    assert!(written.contains("410ms to 74ms"));
    assert!(written.contains("**interviewer**"));
    assert!(written.contains("**candidate**"));
}

/// Saving indexes it, so the next question can find it.
#[tokio::test]
async fn a_saved_answer_is_immediately_searchable() {
    let vault = support::Vault::empty().await;
    let root = vault.index.root().expect("vault root");

    let before = vault.index.status().stats.chunks;
    training::store(&vault.index, &root, &vault.config, &entry())
        .await
        .expect("stored");

    let after = vault.index.status().stats;
    assert!(
        after.chunks > before,
        "storing a trained answer must index it: {before} -> {}",
        after.chunks
    );

    // The same lexical search the model's `search_vault` tool runs.
    let hits = vault
        .index
        .search_text("allocator pooled request buffers", 8)
        .expect("search ran");
    assert!(
        hits.iter().any(|hit| is_trained_answer(&hit.path)),
        "the trained answer should come back from a search of its own words"
    );
}

/// And when it comes back, it counts as the candidate's own evidence — with a
/// citation pointing at the file it came from.
#[tokio::test]
async fn a_retrieved_trained_answer_grounds_the_claim_and_cites_its_source() {
    let vault = support::Vault::empty().await;
    let root = vault.index.root().expect("vault root");

    let ingested = training::store(&vault.index, &root, &vault.config, &entry())
        .await
        .expect("stored");

    let hits = vault
        .index
        .search_text("allocator pooled request buffers", 8)
        .expect("search ran");
    let hit = hits
        .iter()
        .find(|hit| is_trained_answer(&hit.path))
        .expect("the trained answer was retrieved");

    let candidates = vec![Candidate {
        id: hit.id.clone(),
        path: hit.path.clone(),
        heading_path: hit.heading_path.clone(),
        text: hit.text.clone(),
        modified_at: hit.modified_at.clone(),
        lexical_rank: Some(1),
        semantic_rank: None,
        lexical_score: Some(hit.score),
        semantic_score: None,
        fused_score: 0.5,
        retriever: Retriever::Lexical,
    }];

    let package = ContextBuilder::new(
        "How did you cut the tail latency?",
        AnswerMode::RagDominant,
        4_000,
    )
    .with_vault_evidence(&candidates)
    .build();

    let packed = package
        .evidence
        .iter()
        .find(|item| is_trained_answer(&item.origin))
        .expect("the trained answer was packed as evidence");

    // The whole point: what the candidate said is their own history, so the
    // answer model may state it as such.
    assert_eq!(packed.source, EvidenceSource::Vault);
    assert!(
        package.has_personal_evidence(),
        "a trained answer must ground a personal claim"
    );

    // And the citation names the file it came from, so the claim is checkable.
    //
    // The origin is the vault path followed by the heading trail — a more
    // precise citation than the filename alone, because it points at the
    // section of the note the evidence was actually taken from.
    assert!(
        packed.origin.starts_with(&ingested.path),
        "the citation must name the file: {} does not start with {}",
        packed.origin,
        ingested.path
    );
    assert!(is_trained_answer(&packed.origin));
}

/// Re-processing the same exchange does not duplicate it.
#[tokio::test]
async fn the_same_exchange_captured_twice_keeps_one_identity() {
    let first = training::entry_id("monday", 3, "How did you cut the tail latency?");
    let again = training::entry_id("monday", 3, "  How did you CUT the tail latency?! ");

    assert_eq!(
        first, again,
        "a tidied rewording of one exchange is still that exchange"
    );
    assert_ne!(
        first,
        training::entry_id("monday", 4, "How did you cut the tail latency?"),
        "a different question is a different entry"
    );
}

/// The re-exported alias is the same type, so the public surface is one thing.
#[test]
fn the_transcript_line_type_is_re_exported_rather_than_duplicated() {
    let line: ReexportedLine = TranscriptLine {
        source: AudioSource::Microphone,
        text: "the same type".to_owned(),
        at_ms: 0,
    };
    assert_eq!(line.at_ms, 0);
}
