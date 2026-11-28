//! The end-of-session report, and the metrics beside it.
//!
//! Nothing here is mocked. The session directory is a real directory written by
//! the real store, the voice profile is a real profile that real samples were
//! admitted into, the readiness is the arithmetic the panel reads, and the plan
//! is the one the panel shows.
//!
//! Two claims are being checked, and both are things phases 3 and 4 could not
//! say:
//!
//! **A question that was asked is written down when it is asked.** The coverage
//! record gains an entry when an *answer* arrives, so a question put into
//! silence was invisible to everything — and "questions attempted" is the first
//! number specification §18 asks for. It now has a source, and readiness, which
//! counts answers, is untouched by it.
//!
//! **A report is a document, not a view of memory.** The review queue holds one
//! sitting. A report read next month has to come off disk, so it is written
//! once at stop and read back from the session's own directory afterwards.

use std::path::Path;

use sb_interviewer_lib::config::{ReadinessConfig, TrainingConfig, VoiceConfig};
use sb_interviewer_lib::training::kinds::{CaptureKind, Speaker};
use sb_interviewer_lib::training::plan;
use sb_interviewer_lib::training::readiness::{assess, fingerprint, CategoryProgress};
use sb_interviewer_lib::training::report::{self, ProfileSnapshot, ReportInput, TrainingReport};
use sb_interviewer_lib::training::session::{PairAnalysis, TrainingMode, TrainingOptions};
use sb_interviewer_lib::training::store::{
    AskedQuestion, CoverageEntry, QuestionOutcome, StoredSession, TrainingStore, SESSION_VERSION,
};
use sb_interviewer_lib::voice::{
    CandidateVoiceProfile, VoiceCategory, VoiceSampleSource, VoiceStore,
};

const NOW: u64 = 1_800_000_000_000;

/// A long enough answer to clear every length gate the voice store has.
const LONG_ANSWER: &str = "We replaced the allocator and pooled the request buffers, then \
                           measured the tail again on the same traffic. The p99 came down from \
                           about nine hundred milliseconds to a hundred and forty, and the \
                           allocation rate stopped tracking request volume at all.";

fn training_dir(root: &Path) -> TrainingStore {
    TrainingStore::new(root.join("training"), "sessions")
}

fn stored(id: &str, profile_before: Option<ProfileSnapshot>) -> StoredSession {
    StoredSession {
        version: SESSION_VERSION,
        id: id.to_owned(),
        name: id.to_owned(),
        mode: TrainingMode::Guided,
        capture_kind: CaptureKind::Interview,
        started_at_ms: NOW,
        ended_at_ms: None,
        captured: 0,
        saved: 0,
        pending: 0,
        rejected: 0,
        language: Some("en".to_owned()),
        config: TrainingConfig::default(),
        options: TrainingOptions::default(),
        calibration: Vec::new(),
        profile_before,
        profile_after: None,
        improvements: Vec::new(),
        drill: None,
    }
}

/// A question that was asked, and nothing else yet.
fn asked(revision: u64, question: &str, category: VoiceCategory) -> AskedQuestion {
    AskedQuestion {
        revision,
        question: question.to_owned(),
        question_fingerprint: fingerprint(question),
        follow_up_to: None,
        category,
        difficulty: 3,
        capture_kind: CaptureKind::Interview,
        at_ms: NOW,
        outcome: QuestionOutcome::Asked,
        pair_id: None,
        revisit_of: None,
        words: 0,
        duration_ms: 0,
        confidence: 0.0,
        usable: false,
        needs_review: false,
        evidence_saved: false,
    }
}

/// The same question, once an answer closed against it.
fn answered(mut question: AskedQuestion, words: usize, duration_ms: u64) -> AskedQuestion {
    question.outcome = QuestionOutcome::Answered;
    question.pair_id = Some(format!("tq_{}", question.revision));
    question.words = words;
    question.duration_ms = duration_ms;
    question.confidence = 0.92;
    question.usable = true;
    question.evidence_saved = true;
    question
}

/// The coverage entry the capture path writes when an answer lands.
fn covered(question: &AskedQuestion) -> CoverageEntry {
    CoverageEntry {
        question_fingerprint: question.question_fingerprint.clone(),
        question: question.question.clone(),
        category: question.category,
        pair_id: question.pair_id.clone(),
        difficulty: question.difficulty,
        at_ms: question.at_ms,
        words: question.words,
        confidence: question.confidence,
        usable: question.usable,
        capture_kind: question.capture_kind,
    }
}

fn progress_of(store: &TrainingStore, profile: &CandidateVoiceProfile) -> Vec<CategoryProgress> {
    assess(
        &store.coverage().entries,
        profile,
        &VoiceConfig::default(),
        &ReadinessConfig::default(),
        NOW,
    )
}

fn snapshot(profile: &CandidateVoiceProfile) -> ProfileSnapshot {
    ProfileSnapshot::of(profile, &ReadinessConfig::default())
}

fn build(
    session_id: &str,
    questions: &[AskedQuestion],
    progress: &[CategoryProgress],
    before: ProfileSnapshot,
    after: ProfileSnapshot,
) -> TrainingReport {
    let next_actions =
        plan::build(progress, None, None, None, &ReadinessConfig::default(), NOW).items;
    report::build(ReportInput {
        session_id,
        mode: TrainingMode::Guided,
        started_at_ms: NOW,
        ended_at_ms: NOW + 1_122_000,
        questions,
        profile_before: before,
        profile_after: after,
        progress,
        next_actions,
    })
}

// ---------------------------------------------------------------------------
// A report is a document on disk.
// ---------------------------------------------------------------------------

#[test]
fn a_report_round_trips_through_the_session_directory() {
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = training_dir(temporary.path());
    let writer = store
        .begin(&stored(
            "monday",
            Some(snapshot(&CandidateVoiceProfile::default())),
        ))
        .expect("opened");

    let questions = [
        answered(
            asked(
                1,
                "Walk me through a system you designed.",
                VoiceCategory::SystemDesign,
            ),
            180,
            94_000,
        ),
        answered(
            asked(
                2,
                "Why Postgres rather than DynamoDB?",
                VoiceCategory::Tradeoff,
            ),
            120,
            66_000,
        ),
    ];
    writer.record_questions(&questions).expect("written");
    for question in &questions {
        store.record_coverage(covered(question)).expect("recorded");
    }

    let progress = progress_of(&store, &CandidateVoiceProfile::default());
    let report = build(
        "monday",
        &questions,
        &progress,
        snapshot(&CandidateVoiceProfile::default()),
        snapshot(&CandidateVoiceProfile::default()),
    );
    writer.record_report(&report).expect("written");

    let read = store.report("monday").expect("a report on disk");
    assert_eq!(read, report, "what was written is what comes back");
    assert_eq!(read.questions, 2);
    assert_eq!(read.usable, 2);
    assert_eq!(read.evidence_entries_added, 2);
    assert_eq!(read.average_words, 150);
    assert_eq!(read.average_answer_ms, 80_000);
    assert_eq!(read.duration_ms, 1_122_000);
    // Sibling then rename, so an interrupted write leaves nothing half-written.
    assert!(!writer.directory().join("report.json.tmp").exists());
    // And the listing notices it without being told.
    assert!(store.sessions()[0].has_report);
}

#[test]
fn a_report_survives_the_session_that_produced_it() {
    // The point of writing it at all. The review queue holds one sitting; a
    // report somebody opens next month has to come off disk, and every number
    // in it has to be what was true when the session ended rather than what is
    // true now.
    let temporary = tempfile::tempdir().expect("temp dir");
    let written = {
        let store = training_dir(temporary.path());
        let writer = store.begin(&stored("last-week", None)).expect("opened");
        let questions = [answered(
            asked(
                1,
                "Tell me about an outage you owned.",
                VoiceCategory::Experience,
            ),
            200,
            120_000,
        )];
        writer.record_questions(&questions).expect("written");
        store
            .record_coverage(covered(&questions[0]))
            .expect("recorded");

        let progress = progress_of(&store, &CandidateVoiceProfile::default());
        let report = build(
            "last-week",
            &questions,
            &progress,
            snapshot(&CandidateVoiceProfile::default()),
            snapshot(&CandidateVoiceProfile::default()),
        );
        writer.record_report(&report).expect("written");
        report
    };

    // Everything the running session held is gone: the writer, the queue, the
    // store handle. This is what a restart looks like.
    let reopened = training_dir(temporary.path());
    let read = reopened.report("last-week").expect("still there");

    assert_eq!(read, written);
    assert_eq!(read.session_id, "last-week");
    assert_eq!(read.questions, 1);
    assert!(reopened.report("never-happened").is_none());
}

#[test]
fn what_a_model_made_of_a_pair_outlives_the_queue_it_was_captured_in() {
    // The other half of the same problem. `pair_analysis` answered from the
    // in-memory queue, so every pair from a previous sitting read as "nothing
    // has looked at this" — which is a different and much worse statement.
    let temporary = tempfile::tempdir().expect("temp dir");
    let analysis = PairAnalysis {
        addresses_question: true,
        complete: true,
        contains_candidate_facts: true,
        evidence_suitable: true,
        voice_suitable: true,
        speaker: Speaker::Candidate,
        speaker_confidence: 0.94,
        ambiguity: None,
        rationale: "The answer names what was changed and what it measured.".to_owned(),
        category: "Performance".to_owned(),
        confidence: 0.88,
    };

    {
        let store = training_dir(temporary.path());
        let older = store.begin(&stored("older", None)).expect("opened");
        older
            .record_analysis("tq_older", &analysis)
            .expect("written");

        let mut newer_session = stored("newer", None);
        newer_session.started_at_ms = NOW + 1;
        let newer = store.begin(&newer_session).expect("opened");
        newer
            .record_analysis("tq_newer", &analysis)
            .expect("written");
    }

    let reopened = training_dir(temporary.path());
    assert_eq!(
        reopened.find_analysis("tq_older").as_ref(),
        Some(&analysis),
        "a pair from a session that ended is still explainable"
    );
    assert_eq!(reopened.find_analysis("tq_newer").as_ref(), Some(&analysis));
    assert!(reopened.find_analysis("tq_never_captured").is_none());
}

// ---------------------------------------------------------------------------
// A question that was asked is written down when it is asked.
// ---------------------------------------------------------------------------

#[test]
fn a_question_nobody_answered_is_counted_and_moves_no_readiness() {
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = training_dir(temporary.path());
    let writer = store.begin(&stored("quiet", None)).expect("opened");

    let spoken = answered(
        asked(1, "How would you shard this?", VoiceCategory::SystemDesign),
        160,
        88_000,
    );
    let mut silent = asked(
        2,
        "And how would you migrate it?",
        VoiceCategory::SystemDesign,
    );
    silent.outcome = QuestionOutcome::Unanswered;
    let mut waved_away = asked(3, "What would you monitor?", VoiceCategory::SystemDesign);
    waved_away.outcome = QuestionOutcome::Skipped;

    let questions = [spoken.clone(), silent, waved_away];
    writer.record_questions(&questions).expect("written");
    // Only the answered one reaches the coverage record. That is the capture
    // path's rule and this test exists to keep it: readiness counts answers.
    store.record_coverage(covered(&spoken)).expect("recorded");

    let progress = progress_of(&store, &CandidateVoiceProfile::default());
    let report = build(
        "quiet",
        &questions,
        &progress,
        snapshot(&CandidateVoiceProfile::default()),
        snapshot(&CandidateVoiceProfile::default()),
    );

    assert_eq!(report.questions, 3, "all three were put to the candidate");
    assert_eq!(report.usable, 1, "and one of them taught anything");
    assert_eq!(report.rejected, 0);

    let design = progress
        .iter()
        .find(|entry| entry.category() == VoiceCategory::SystemDesign)
        .expect("every category is assessed");
    assert_eq!(
        design.readiness.samples, 1,
        "readiness counts the answer, not the asking"
    );
    assert_eq!(design.readiness.questions_asked, 1);
    // And the coverage record — the one readiness reads — never heard about
    // the two that produced nothing.
    assert_eq!(store.coverage().entries.len(), 1);
}

#[test]
fn a_question_record_from_a_newer_build_is_refused_and_moved_aside() {
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = training_dir(temporary.path());
    let writer = store.begin(&stored("future", None)).expect("opened");
    writer
        .record_questions(&[asked(1, "Anything at all?", VoiceCategory::General)])
        .expect("written");

    let path = writer.directory().join("questions.json");
    let raw = std::fs::read_to_string(&path).expect("read");
    std::fs::write(&path, raw.replace("\"version\": 1", "\"version\": 99")).expect("written");

    assert!(
        store.questions("future").questions.is_empty(),
        "a record this build cannot read is not half-read"
    );
    assert!(path.with_extension("json.unreadable").exists());
}

// ---------------------------------------------------------------------------
// What the session taught the profile.
// ---------------------------------------------------------------------------

#[test]
fn the_two_profile_snapshots_differ_by_exactly_what_the_session_added() {
    let temporary = tempfile::tempdir().expect("temp dir");
    let voice = VoiceStore::open(temporary.path().join("voice"));
    let config = VoiceConfig::default();

    let before = snapshot(&voice.profile());
    assert_eq!(before.sample_count, 0);

    for question in [
        "How do you scale reads?",
        "How did you cut the tail latency?",
        "What broke in production last year?",
    ] {
        assert!(
            voice
                .add_sample(
                    sb_interviewer_lib::voice::sample(
                        VoiceCategory::SystemDesign,
                        question,
                        LONG_ANSWER,
                        VoiceSampleSource::SpokenTraining,
                        0.9,
                    ),
                    &config,
                )
                .expect("admitted"),
            "the store took the sample"
        );
    }
    let after = snapshot(&voice.profile());

    let store = training_dir(temporary.path());
    let report = build("taught", &[], &[], before.clone(), after.clone());

    assert_eq!(after.sample_count - before.sample_count, 3);
    assert_eq!(
        report.voice_samples_added, 3,
        "and the report says exactly that, rather than counting attempts"
    );
    // The snapshot carries the profile's own number rather than deriving a
    // second one, so the bits are identical rather than merely close.
    assert_eq!(
        after.confidence.to_bits(),
        voice.profile().confidence.to_bits()
    );
    assert_eq!(after.tone, voice.profile().tone);
    assert!(store.report("taught").is_none(), "nothing was written yet");
}

#[test]
fn what_to_do_next_is_the_training_plan_and_not_a_second_opinion() {
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = training_dir(temporary.path());

    let questions: Vec<AskedQuestion> = (1..=4)
        .map(|index| {
            answered(
                asked(
                    index,
                    &format!("design question number {index}"),
                    VoiceCategory::SystemDesign,
                ),
                140,
                70_000,
            )
        })
        .collect();
    for question in &questions {
        store.record_coverage(covered(question)).expect("recorded");
    }

    let progress = progress_of(&store, &CandidateVoiceProfile::default());
    let report = build(
        "planned",
        &questions,
        &progress,
        snapshot(&CandidateVoiceProfile::default()),
        snapshot(&CandidateVoiceProfile::default()),
    );

    let planned = plan::build(
        &progress,
        None,
        None,
        None,
        &ReadinessConfig::default(),
        NOW,
    );
    assert_eq!(
        report.next_actions, planned.items,
        "the report recommends what the planner recommends, item for item"
    );
    assert!(
        !report.next_actions.is_empty(),
        "there is always something worth another answer"
    );
    // And the plan carries the ladder beside the number, so the renderer never
    // has to work out which rung 0.31 is.
    assert_eq!(
        planned.overall_level,
        sb_interviewer_lib::training::readiness::level_for(
            planned.overall_readiness,
            &ReadinessConfig::default()
        )
    );
}

#[test]
fn a_session_that_captured_nothing_still_produces_a_report() {
    // Every average in the report is over a list that is empty here, and
    // "started and stopped without saying anything" is an ordinary way for a
    // session to end.
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = training_dir(temporary.path());
    let writer = store.begin(&stored("silent", None)).expect("opened");
    writer.record_questions(&[]).expect("written");

    let progress = progress_of(&store, &CandidateVoiceProfile::default());
    let report = build(
        "silent",
        &[],
        &progress,
        snapshot(&CandidateVoiceProfile::default()),
        snapshot(&CandidateVoiceProfile::default()),
    );
    writer.record_report(&report).expect("written");

    let read = store.report("silent").expect("a report on disk");
    assert_eq!(read.questions, 0);
    assert_eq!(read.usable, 0);
    assert_eq!(read.average_answer_ms, 0);
    assert_eq!(read.average_words, 0);
    assert_eq!(read.voice_samples_added, 0);
    assert!(
        read.strongest.is_empty(),
        "a category with nothing in it is never a strength"
    );
    assert!(!read.weakest.is_empty(), "but there is plenty to work on");
}

// ---------------------------------------------------------------------------
// Metrics.
// ---------------------------------------------------------------------------

#[test]
fn a_measurement_that_was_never_taken_is_absent_rather_than_zero() {
    use sb_interviewer_lib::benchmark::{Benchmarks, Stage};
    use sb_interviewer_lib::training::metrics;

    let benchmarks = Benchmarks::new();
    let cold = metrics::system_metrics(&benchmarks, 0, std::iter::empty(), 0.6);

    // `docs/BENCHMARKS.md` states the rule: zero reads as "instant", which is
    // the opposite of "never measured".
    assert_eq!(cold.pairing_latency_ms, None);
    assert_eq!(cold.harvest_ms, None);
    assert_eq!(cold.analysis_ms, None);
    assert_eq!(cold.rebuild_ms, None);
    assert_eq!(cold.ambiguous_speaker_rate, None);

    benchmarks.record(Stage::TrainingPairing, 1_400);
    benchmarks.record(Stage::TrainingPairAnalysis, 1_200);
    let warm = metrics::system_metrics(&benchmarks, 2, std::iter::empty(), 0.6);

    assert_eq!(warm.pairing_latency_ms, Some(1_400));
    assert_eq!(warm.analysis_ms, Some(1_200));
    assert_eq!(
        warm.harvest_ms, None,
        "and a stage still nothing exercised stays absent beside them"
    );
    assert_eq!(warm.store_failures, 2, "a counter is not a measurement");
}

#[test]
fn a_rebuild_is_timed_where_it_happens_rather_than_where_it_is_asked_for() {
    // The common rebuild is the one `add_sample` triggers on a threshold, so a
    // timing wrapped around the call sites would miss it entirely and report
    // "never measured" for a profile that had been derived a dozen times.
    use sb_interviewer_lib::benchmark::{Benchmarks, Stage};
    use std::sync::Arc;

    let temporary = tempfile::tempdir().expect("temp dir");
    let benchmarks = Arc::new(Benchmarks::new());
    let voice =
        VoiceStore::open(temporary.path().join("voice")).measured_by(Arc::clone(&benchmarks));

    let config = VoiceConfig {
        profile_rebuild_after_new_samples: 1,
        ..VoiceConfig::default()
    };
    voice
        .add_sample(
            sb_interviewer_lib::voice::sample(
                VoiceCategory::SystemDesign,
                "How do you scale reads?",
                LONG_ANSWER,
                VoiceSampleSource::SpokenTraining,
                0.9,
            ),
            &config,
        )
        .expect("admitted");

    assert_eq!(
        benchmarks.samples(Stage::VoiceProfileRebuild),
        1,
        "the rebuild inside the admission was measured"
    );
}
