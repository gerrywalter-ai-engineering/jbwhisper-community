//! Category-aware guided training, through the real subsystem.
//!
//! Nothing here is mocked. The coverage record is written to a real directory
//! by the real store, readiness is the arithmetic the panel reads, and the plan
//! is the one a session would be built from.
//!
//! The claim being checked is phase 3's own invariant: **a question put to the
//! candidate as an interview question comes from a model, every time**. There
//! is no bank, no cached list and no fallback, so a provider that cannot be
//! reached produces an error somebody sees rather than a question somebody
//! believes an interviewer would have asked. That is checked twice — once
//! against behaviour, and once against the source, because a fallback is
//! exactly the kind of convenience that gets added later with the best of
//! intentions and breaks nothing that fails loudly.

use std::path::{Path, PathBuf};

use sb_interviewer_lib::config::{AppConfig, ReadinessConfig, VoiceConfig};
use sb_interviewer_lib::llm::LlmClient;
use sb_interviewer_lib::secrets::SecretStore;
use sb_interviewer_lib::training::questions::{QuestionRequest, SelectionReason};
use sb_interviewer_lib::training::readiness::{
    assess, fingerprint, CategoryProgress, ReadinessLevel, Shortfall,
};
use sb_interviewer_lib::training::store::{CoverageEntry, TrainingStore};
use sb_interviewer_lib::training::{plan, questions, CaptureKind};
use sb_interviewer_lib::voice::{CandidateVoiceProfile, VoiceCategory};

const NOW: u64 = 1_800_000_000_000;
const DAY_MS: u64 = 86_400_000;

fn store() -> (tempfile::TempDir, TrainingStore) {
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = TrainingStore::new(temporary.path().join("training"), "sessions");
    (temporary, store)
}

/// One answer, as it is recorded when a pair is accepted.
fn answered(
    category: VoiceCategory,
    question: &str,
    kind: CaptureKind,
    at_ms: u64,
) -> CoverageEntry {
    CoverageEntry {
        question_fingerprint: fingerprint(question),
        question: question.to_owned(),
        category,
        pair_id: Some(format!("tq_{}", fingerprint(question))),
        difficulty: 2,
        at_ms,
        words: 90,
        confidence: 0.95,
        usable: true,
        capture_kind: kind,
    }
}

fn progress(store: &TrainingStore, now_ms: u64) -> Vec<CategoryProgress> {
    assess(
        &store.coverage().entries,
        &CandidateVoiceProfile::default(),
        &VoiceConfig::default(),
        &ReadinessConfig::default(),
        now_ms,
    )
}

fn readiness_of(progress: &[CategoryProgress], category: VoiceCategory) -> ReadinessLevel {
    progress
        .iter()
        .find(|entry| entry.category() == category)
        .expect("every category is assessed")
        .readiness
        .level
}

// ---------------------------------------------------------------------------
// The invariant: questions come from a model, and only from a model.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_provider_that_cannot_be_reached_yields_an_error_and_never_a_question() {
    // With no credential configured there is no model to ask, and the honest
    // answer is to say so. A canned question here would look exactly like the
    // feature working, right up until somebody sat a real interview having
    // trained against four questions this application wrote itself.
    let client = LlmClient::new();
    let config = AppConfig::default();
    let secrets = SecretStore::from_pairs([]);

    let outcome = questions::generate(
        &client,
        &config,
        &secrets,
        &QuestionRequest {
            category: VoiceCategory::SystemDesign,
            difficulty: 3,
            reason: SelectionReason::WeakestCategory,
            role: None,
            job_brief: None,
            asked_this_session: &[],
            covered: &[],
            covered_fingerprints: &[],
        },
    )
    .await;

    let error = outcome.expect_err("with no provider reachable there is no question");
    assert!(
        !error.to_string().trim().is_empty(),
        "and the error has to say something"
    );
}

#[test]
fn nothing_in_the_training_path_can_produce_a_question_without_a_model() {
    // A structural invariant, checked the way `provider_boundary.rs` checks
    // its own: this kind of rule decays quietly, because a fallback list added
    // for a demo fails no test and makes the product look better.
    //
    // Two files may name a question at all. `scripts.rs` holds the one
    // specification §16.5 mandates, and says at length why it is allowed;
    // everywhere else, a question is something a model wrote a moment ago.
    let shipped = read("src/training/scripts.rs");
    assert!(
        shipped.contains("Tell me about a production problem you had to investigate"),
        "the one shipped question is specification §16.5's own"
    );
    assert!(
        shipped.contains("onboarding_question"),
        "and it is reachable by a name that says what it is for"
    );

    for module in ["src/training/questions.rs", "src/training/guided.rs"] {
        let source = read(module);
        let production = production_half(&source);
        for tell in [
            "Tell me about",
            "How would you design",
            "Why are you looking",
            "Explain eventual",
        ] {
            assert!(
                !production.contains(tell),
                "{module} contains a written question (`{tell}`), which is a question bank"
            );
        }
        assert!(
            !production.to_lowercase().contains("fallback"),
            "{module} mentions a fallback; there is no fallback"
        );
    }

    // And the one call that produces questions goes to a model.
    let source = read("src/training/questions.rs");
    let generator = production_half(&source);
    assert!(generator.contains("client.complete::<Generated>"));
    // Its own model role since 04bd5f4, so question writing can be routed and metered on its own.
    assert!(generator.contains("ModelRole::TrainingQuestion"));
}

// ---------------------------------------------------------------------------
// Coverage: what has actually been asked.
// ---------------------------------------------------------------------------

#[test]
fn one_entry_is_recorded_for_each_answer_and_a_calibration_never_counts() {
    let (_temporary, store) = store();

    for (index, kind) in [
        CaptureKind::Interview,
        CaptureKind::WarmUp,
        CaptureKind::Drill,
        CaptureKind::ReadingCalibration,
        CaptureKind::ParaphraseCalibration,
    ]
    .into_iter()
    .enumerate()
    {
        store
            .record_coverage(answered(
                VoiceCategory::Experience,
                &format!("question {index}"),
                kind,
                NOW,
            ))
            .expect("recorded");
    }

    let record = store.coverage();
    assert_eq!(record.entries.len(), 5, "one entry per accepted pair");
    assert_eq!(
        record.counted().count(),
        3,
        "an interview answer, a warm-up and a drill count; two calibrations do not"
    );

    let progress = progress(&store, NOW);
    let experience = progress
        .iter()
        .find(|entry| entry.category() == VoiceCategory::Experience)
        .expect("assessed");
    assert_eq!(
        experience.readiness.samples, 3,
        "reading a passage aloud is not answering a question"
    );
}

#[test]
fn a_whole_calibration_leaves_every_category_untrained() {
    // Acceptance criterion 3, from the readiness side. Somebody who has only
    // ever calibrated has a voice profile and no trained categories, and the
    // panel must say so rather than showing five passages as progress.
    let (_temporary, store) = store();
    for (index, category) in VoiceCategory::ALL.iter().enumerate() {
        store
            .record_coverage(answered(
                *category,
                &format!("passage {index}"),
                CaptureKind::ReadingCalibration,
                NOW,
            ))
            .expect("recorded");
    }

    for entry in progress(&store, NOW) {
        assert_eq!(
            entry.readiness.level,
            ReadinessLevel::NotTrained,
            "{} was calibrated, not trained",
            entry.category()
        );
        assert_eq!(entry.readiness.shortfall, Some(Shortfall::NoSamples));
    }
}

// ---------------------------------------------------------------------------
// Readiness and the plan, over the record on disk.
// ---------------------------------------------------------------------------

#[test]
fn training_a_category_moves_it_up_the_ladder_and_the_plan_moves_on() {
    let (_temporary, store) = store();
    let config = ReadinessConfig::default();

    assert_eq!(
        readiness_of(&progress(&store, NOW), VoiceCategory::SystemDesign),
        ReadinessLevel::NotTrained
    );

    let first = plan::build(&progress(&store, NOW), None, None, None, &config, NOW);
    assert!(
        !first.items.is_empty(),
        "there is always somewhere to start"
    );
    assert!(first.estimated_minutes > 0);
    assert!(first.projected_readiness > first.overall_readiness);

    for index in 0..config.target_samples {
        store
            .record_coverage(answered(
                VoiceCategory::SystemDesign,
                &format!("How would you handle case {index}?"),
                CaptureKind::Interview,
                NOW,
            ))
            .expect("recorded");
    }

    let trained = progress(&store, NOW);
    assert!(
        readiness_of(&trained, VoiceCategory::SystemDesign) >= ReadinessLevel::Usable,
        "a full set of varied answers is a usable category"
    );
    let second = plan::build(&trained, None, None, None, &config, NOW);
    assert!(
        second
            .items
            .iter()
            .all(|item| item.category != VoiceCategory::SystemDesign),
        "and the next session works on something else"
    );
    assert!(second.overall_readiness > first.overall_readiness);
}

#[test]
fn correcting_the_category_of_an_answer_moves_the_readiness_with_it() {
    // Phase 3 records a coverage entry when a pair is queued, from whatever the
    // categoriser said at the time. Specification §7 step 6 lets a reviewer
    // disagree — and a correction that stopped at the review panel would leave
    // readiness counting the answer under a subject nobody answered, which is
    // the same failure as never having corrected it.
    let (_temporary, store) = store();
    let config = ReadinessConfig::default();

    // A full set of leadership answers, every one of them filed as technical.
    let mut pairs = Vec::new();
    for index in 0..config.target_samples {
        let entry = answered(
            VoiceCategory::TechnicalExplanation,
            &format!("Tell me about a time you had to lead through case {index}."),
            CaptureKind::Interview,
            NOW,
        );
        pairs.push(entry.pair_id.clone().expect("a pair"));
        store.record_coverage(entry).expect("recorded");
    }

    let before = progress(&store, NOW);
    assert!(readiness_of(&before, VoiceCategory::TechnicalExplanation) >= ReadinessLevel::Usable);
    assert_eq!(
        readiness_of(&before, VoiceCategory::Leadership),
        ReadinessLevel::NotTrained,
        "nothing has been credited to leadership yet"
    );

    for pair in &pairs {
        assert!(
            store
                .recategorise(pair, VoiceCategory::Leadership)
                .expect("rewritten"),
            "the entry for {pair} must be found"
        );
    }

    let after = progress(&store, NOW);
    assert!(
        readiness_of(&after, VoiceCategory::Leadership) >= ReadinessLevel::Usable,
        "the answers count towards the subject they were actually about"
    );
    assert_eq!(
        readiness_of(&after, VoiceCategory::TechnicalExplanation),
        ReadinessLevel::NotTrained,
        "and they stop counting towards the one they were not"
    );
    assert_eq!(
        store.coverage().entries.len(),
        config.target_samples,
        "a correction moves entries; it never adds them"
    );
}

#[test]
fn a_category_nobody_has_trained_since_the_spring_comes_back_into_the_plan() {
    let (_temporary, store) = store();
    let config = ReadinessConfig::default();
    for category in VoiceCategory::ALL {
        for index in 0..config.target_samples {
            store
                .record_coverage(answered(
                    *category,
                    &format!("{category} question {index}"),
                    CaptureKind::Interview,
                    NOW,
                ))
                .expect("recorded");
        }
    }

    let fresh = plan::build(&progress(&store, NOW), None, None, None, &config, NOW);
    assert!(fresh.items.is_empty(), "everything is trained today");

    let later = NOW + 200 * DAY_MS;
    let stale = plan::build(&progress(&store, later), None, None, None, &config, later);
    assert!(
        !stale.items.is_empty(),
        "and none of it is still true two hundred days later"
    );
    assert!(stale
        .items
        .iter()
        .all(|item| item.reason == SelectionReason::Staleness));
    for entry in progress(&store, later) {
        assert!(entry.readiness.stale);
        assert!(
            entry.readiness.coverage > 0.99,
            "the answers did not go anywhere; only their recency did"
        );
    }
}

fn read(relative: &str) -> String {
    let path: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!("{} could not be read: {error}", path.display());
    })
}

/// The half of a module that ships, with its unit tests cut off.
fn production_half(source: &str) -> &str {
    source
        .split("#[cfg(test)]")
        .next()
        .expect("every module has a body")
}
