//! Drills, simulation, and the loop that closes on what somebody actually said.
//!
//! Nothing here is mocked. The voice store is a real store in a real
//! directory, the session record is written and read back by the real one, and
//! the measurements are the arithmetic the panel shows.
//!
//! Three claims are being checked, and each is a rule the specification states
//! rather than a behaviour that happens to be convenient.
//!
//! **A question put to a candidate comes from a model, every time.** Phase 3
//! pinned that for the questions a guided session asks; a follow-up and a
//! challenge are questions too, and a provider that cannot be reached produces
//! an error somebody sees rather than "Can you elaborate on that?".
//!
//! **A drill measures and never marks.** Specification §9.4 says the purpose is
//! not psychological scoring and §4.1 forbids telling somebody they communicate
//! badly, so a concision step reports a duration against a limit and a depth
//! step reports a density — and the person is never the subject of either.
//!
//! **An untouched generated answer never closes the learning loop.**
//! Specification §8 names the failure by name: a system that learns from its
//! own unedited output progressively trains itself to sound like itself. Only
//! the wording a person changed reaches the voice store, and it reaches it
//! through the one door.

use std::path::{Path, PathBuf};

use sb_interviewer_lib::config::{AppConfig, TrainingConfig, VoiceConfig};
use sb_interviewer_lib::ingest::training::ReviewStatus;
use sb_interviewer_lib::llm::LlmClient;
use sb_interviewer_lib::secrets::SecretStore;
use sb_interviewer_lib::training::drills::{
    self, DrillAudience, DrillKind, DrillPressure, DrillRun,
};
use sb_interviewer_lib::training::followup::{self, FollowUpRequest};
use sb_interviewer_lib::training::improvement;
use sb_interviewer_lib::training::pairing::{CloseReason, ConfidenceBreakdown, PairCandidate};
use sb_interviewer_lib::training::questions::{SelectionReason, TrainingQuestion};
use sb_interviewer_lib::training::session::{
    voice_sample_for, PairCapture, ReviewedPair, TrainingMode, TrainingOptions,
};
use sb_interviewer_lib::training::simulation::{self, Turn};
use sb_interviewer_lib::training::store::{
    AskedQuestion, QuestionOutcome, StoredSession, TrainingStore, SESSION_VERSION,
};
use sb_interviewer_lib::training::{CaptureKind, Speaker};
use sb_interviewer_lib::voice::{VoiceSampleSource, VoiceStore};

const NOW: u64 = 1_800_000_000_000;

/// The answer a model proposed, in the register a model proposes things in.
const PROPOSED: &str = "It is important to note that, generally speaking, the approach we would \
                        take here involves introducing a caching layer in front of the \
                        persistence tier. Furthermore, this would reduce read load \
                        considerably. In conclusion, caching is usually the right first step.";

/// The same answer, in the words the candidate would actually use.
const SPOKEN: &str = "We put a cache in front of Postgres, keyed by tenant. Reads dropped by \
                      about eighty percent and the write path did not change at all, which is \
                      why it was worth doing first.";

fn question(text: &str) -> TrainingQuestion {
    TrainingQuestion::new(
        text,
        sb_interviewer_lib::voice::VoiceCategory::SystemDesign,
        3,
        SelectionReason::WeakestCategory,
    )
}

fn candidate(answer: &str, started_at_ms: u64, ended_at_ms: u64) -> PairCandidate {
    PairCandidate {
        question_revision: 1,
        question: "Explain your caching layer.".to_owned(),
        answer: answer.to_owned(),
        asked_by: None,
        started_at_ms,
        ended_at_ms,
        confidence: 1.0,
        confidence_breakdown: ConfidenceBreakdown {
            total: 1.0,
            reading: ConfidenceBreakdown::READING,
            completeness: ConfidenceBreakdown::COMPLETENESS,
            length: ConfidenceBreakdown::LENGTH,
            uninterrupted: ConfidenceBreakdown::UNINTERRUPTED,
        },
        transcript: Vec::new(),
        close_reason: CloseReason::Settled,
        requires_review: false,
        review_reasons: Vec::new(),
        interrupted: false,
    }
}

/// One captured pair, as the review panel holds it.
fn pair(answer: &str) -> ReviewedPair {
    ReviewedPair::from_capture(
        PairCapture {
            id: "tp_improvement".to_owned(),
            revision: 1,
            question: "Explain your caching layer.".to_owned(),
            answer: answer.to_owned(),
            category: "System Design".to_owned(),
            tags: Vec::new(),
            asked_by: None,
            started_at_ms: 0,
            ended_at_ms: 30_000,
            confidence: 0.95,
            confidence_breakdown: None,
            close_reason: CloseReason::Settled,
            transcript: Vec::new(),
            mode: TrainingMode::Live,
            capture_kind: CaptureKind::Interview,
            speaker: Speaker::Candidate,
            speaker_confidence: 1.0,
            interrupted: false,
            analysis: None,
        },
        &TrainingConfig::default(),
    )
}

// ---------------------------------------------------------------------------
// The invariant: a follow-up and a challenge are questions, and questions come
// from a model.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_provider_that_cannot_be_reached_yields_an_error_and_never_a_stock_follow_up() {
    // Phase 3 pinned this for the questions a guided session asks. A follow-up
    // is put to the candidate the same way and is believed the same way, so it
    // is refused the same way: "Can you elaborate on that?" would look exactly
    // like the feature working, and would be the only follow-up this
    // application ever asked.
    let client = LlmClient::new();
    let config = AppConfig::default();
    let secrets = SecretStore::from_pairs([]);
    let request = FollowUpRequest {
        asked: "How would you shard the write path?",
        answer: "We hashed on tenant id, which meant one tenant could still swamp a shard.",
        category: sb_interviewer_lib::voice::VoiceCategory::SystemDesign,
        difficulty: 3,
        role: None,
        job_brief: None,
        follow_up_to: "tq_parent",
    };

    let outcome = followup::follow_up(&client, &config, &secrets, &request).await;
    let error = outcome.expect_err("with no provider reachable there is no follow-up");
    assert!(!error.to_string().trim().is_empty());

    let outcome = followup::challenge(
        &client,
        &config,
        &secrets,
        &request,
        DrillPressure::Skepticism,
    )
    .await;
    let error = outcome.expect_err("and no challenge either");
    assert!(!error.to_string().trim().is_empty());
}

#[test]
fn nothing_in_the_conversational_path_can_produce_a_question_without_a_model() {
    // The structural half, checked the way `guided_training.rs` checks its
    // own: this kind of rule decays quietly, because a stock follow-up added
    // for a demo fails no test and makes the product look better.
    for module in [
        "src/training/followup.rs",
        "src/training/simulation.rs",
        "src/training/drills.rs",
    ] {
        let source = read(module);
        assert!(
            !code_of(production_half(&source))
                .to_lowercase()
                .contains("fallback"),
            "{module} mentions a fallback; there is no fallback"
        );
    }

    // The two modules with no prompt in them may not contain a question at
    // all. `followup.rs` is scanned differently below, because its prompt
    // names the generic follow-ups in order to forbid them — and a test that
    // could not tell a prohibition from a bank would be unwritable.
    for module in ["src/training/simulation.rs", "src/training/drills.rs"] {
        let source = read(module);
        let production = production_half(&source);
        for tell in [
            "Can you elaborate",
            "Tell me more about that",
            "Why did you choose that approach",
        ] {
            assert!(
                !production.contains(tell),
                "{module} contains a written question (`{tell}`), which is a question bank"
            );
        }
    }

    let source = read("src/training/followup.rs");
    let generator = production_half(&source);
    // Every question this module produces comes out of one model call...
    assert!(generator.contains("client.complete::<Generated>"));
    assert!(generator.contains("ModelRole::ConversationIntelligence"));
    // ...and the only question-shaped strings in it are the ones the prompt
    // names so that a model does not write them.
    for forbidden in ["Can you elaborate?", "Why did you choose that approach?"] {
        assert_eq!(
            generator.matches(forbidden).count(),
            1,
            "`{forbidden}` appears outside the prompt that forbids it"
        );
    }
    assert!(generator.contains("you must not write them"));
}

// ---------------------------------------------------------------------------
// Concision and depth: specification §9.5 and §9.6.
// ---------------------------------------------------------------------------

#[test]
fn a_concision_drill_runs_three_steps_at_three_limits_and_says_which_were_met() {
    // The measurement §9.5 exists for: the same person, the same question,
    // three lengths — so the profile learns how they sound at each.
    let mut run = DrillRun::new(
        DrillKind::Concision,
        question("Explain your caching layer."),
    );
    let spoken = [
        ("Cache in front of Postgres. Reads dropped.", 14_000u64),
        (
            "We cache reads in front of Postgres, keyed by tenant, and reads dropped a long way.",
            41_000,
        ),
        (
            "We cache reads in front of Postgres, keyed by tenant. It dropped read load by about \
             eighty percent, the write path did not change, and the invalidation goes through \
             the same event we already published.",
            104_000,
        ),
    ];

    let mut limits = Vec::new();
    let mut met = Vec::new();
    for (index, (answer, duration_ms)) in spoken.iter().enumerate() {
        let step = run.step().expect("a step");
        assert_eq!(step.index, index);
        assert_eq!(step.total, 3);
        let seconds = step.seconds.expect("a concision step names its limit");
        limits.push(seconds);

        let result = drills::measure(index, Some(seconds), &candidate(answer, 0, *duration_ms));
        met.push(result.within_limit.expect("a limit was set"));
        assert!(result.words > 0);
        assert!(result.words_per_minute > 0.0);
        run.advance(Some(result));
    }

    assert_eq!(limits, vec![20, 45, 90], "specification §9.5's own three");
    assert_eq!(
        met,
        vec![true, true, false],
        "each step records whether it finished inside its own limit"
    );
    assert!(run.step().is_none(), "and then the drill is over");

    // And the measurement of the step that *ended* the drill is reachable. A
    // step carries the one before it, so without a summary the third answer of
    // a concision drill is measured, filed and never shown — which takes the
    // point out of an exercise that exists to compare three lengths.
    let summary = run.summary("drill-1");
    assert_eq!(summary.session_id, "drill-1");
    assert_eq!(summary.kind, DrillKind::Concision);
    assert_eq!(summary.question, "Explain your caching layer.");
    assert_eq!(
        summary
            .steps
            .iter()
            .map(|step| step.seconds)
            .collect::<Vec<_>>(),
        vec![Some(20), Some(45), Some(90)]
    );
    assert_eq!(
        summary.results.len(),
        3,
        "every answer in the run, including the last one"
    );
    assert_eq!(summary.results[2].step, 2);
    assert_eq!(summary.results[2].within_limit, Some(false));
    for (index, result) in summary.results.iter().enumerate() {
        assert_eq!(
            result.step, index,
            "a result says which step of the plan it measured"
        );
    }

    // And the vocabulary a system that graded people would need is not in the
    // module at all. Specification §4.1: never tell somebody they are a poor
    // communicator, and never imply it either.
    let drills = read("src/training/drills.rs");
    let source = code_of(production_half(&drills)).to_lowercase();
    for judgement in [
        "too slow",
        "rambling",
        "waffle",
        "poor communicator",
        "failed the",
    ] {
        assert!(
            !source.contains(judgement),
            "a drill does not say `{judgement}`"
        );
    }
}

#[test]
fn a_depth_drill_moves_the_density_without_needing_the_voice_to_move() {
    // Specification §9.6's actual claim: control over technical density
    // *without changing the candidate's voice*. So the drill has worked when
    // the density differs — and it has not failed because directness and
    // formality stayed exactly where they were.
    let mut run = DrillRun::new(DrillKind::Depth, question("Explain your caching layer."));
    let answers = [
        "We keep recent results close to the service so the same request does not have to be \
         worked out twice.",
        "We keep recent results in a cache so the same query does not have to run twice against \
         the database.",
        "We keep recent results in Redis in front of Postgres so the same query does not have to \
         run twice against the database.",
    ];

    let mut densities = Vec::new();
    let mut audiences = Vec::new();
    for (index, answer) in answers.iter().enumerate() {
        let step = run.step().expect("a step");
        audiences.push(step.audience.expect("a depth step names its room"));
        let result = drills::measure(index, None, &candidate(answer, 0, 20_000));
        assert_eq!(result.within_limit, None, "a depth step sets no limit");
        densities.push(result.technical_density);
        run.advance(Some(result));
    }

    assert_eq!(
        audiences,
        vec![
            DrillAudience::Recruiter,
            DrillAudience::SeniorEngineer,
            DrillAudience::Architect
        ],
        "specification §9.6's own ladder"
    );
    assert!(
        densities[2] > densities[0],
        "the architect answer is denser than the recruiter one: {densities:?}"
    );

    // The voice itself: the same person, opening the same way, at the same
    // level of formality. Nothing here has to move for the drill to have
    // worked, and this is the assertion that says so.
    let measured: Vec<_> = answers
        .iter()
        .map(|answer| sb_interviewer_lib::voice::measure_text(answer))
        .collect();
    for reading in &measured {
        assert!(
            (reading.directness - measured[0].directness).abs() < f32::EPSILON,
            "the candidate still opens by answering"
        );
        assert!(
            (reading.formality - measured[0].formality).abs() < f32::EPSILON,
            "and still speaks at the same register"
        );
    }
}

#[test]
fn a_finished_drill_can_still_be_read_after_the_session_has_stopped() {
    // The same reason `calibration_summary` is read from disk rather than from
    // memory: the panel unmounts, the session ends, and somebody comes back to
    // look at what they did.
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = TrainingStore::new(temporary.path().join("training"), "sessions");

    let mut run = DrillRun::new(DrillKind::Depth, question("Explain your caching layer."));
    for index in 0..3 {
        run.advance(Some(drills::measure(
            index,
            None,
            &candidate(
                "We keep recent results in Redis in front of Postgres.",
                0,
                20_000,
            ),
        )));
    }

    let stored = StoredSession {
        drill: Some(run.summary("drill-1")),
        ..session("drill-1", TrainingMode::Drill)
    };
    let writer = store.begin(&stored).expect("a session directory");
    writer
        .update(|session| session.ended_at_ms = Some(NOW + 60_000))
        .expect("the session closes");

    let summary = drills::latest_summary(&store).expect("the last drill");
    assert_eq!(summary.session_id, "drill-1");
    assert_eq!(summary.kind, DrillKind::Depth);
    assert_eq!(summary.results.len(), 3, "including the one that ended it");
    assert_eq!(
        summary
            .steps
            .iter()
            .map(|step| step.audience)
            .collect::<Vec<_>>(),
        vec![
            Some(DrillAudience::Recruiter),
            Some(DrillAudience::SeniorEngineer),
            Some(DrillAudience::Architect)
        ]
    );
    for result in &summary.results {
        assert!(result.technical_density > 0.0, "each room has its density");
    }
}

// ---------------------------------------------------------------------------
// Simulation: specification §4.3, and the relation it must capture.
// ---------------------------------------------------------------------------

#[test]
fn a_simulation_captures_the_follow_up_relation_and_it_survives_the_session() {
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = TrainingStore::new(temporary.path().join("training"), "sessions");

    // The turn the simulation would take after one answer, decided by the same
    // arithmetic the driver uses.
    let opening = question("How would you shard the write path?");
    assert_eq!(
        simulation::choose_turn(std::slice::from_ref(&opening), true, false),
        Turn::FollowUp
    );

    let mut follow_up = question("What did you do about the tenant that swamped a shard?");
    follow_up.reason = SelectionReason::FollowUp;
    follow_up.follow_up_to = Some(opening.id.clone());

    let writer = store
        .begin(&session("simulation-1", TrainingMode::Simulation))
        .expect("a session directory");
    writer
        .record_questions(&[
            asked(1, &opening, None),
            asked(2, &follow_up, follow_up.follow_up_to.clone()),
        ])
        .expect("the record is written");

    // Read back through the real store: the relation §4.3 asks to be captured
    // is still there once the session that produced it has ended.
    let record = store.questions("simulation-1");
    assert_eq!(record.questions.len(), 2);
    assert!(
        record.questions[0].follow_up_to.is_none(),
        "the opening question follows nothing"
    );
    assert_eq!(
        record.questions[1].follow_up_to.as_deref(),
        Some(opening.id.as_str()),
        "and the follow-up says which answer it was about"
    );
}

#[test]
fn a_simulation_changes_the_subject_rather_than_following_one_answer_forever() {
    let opening = question("How would you shard the write path?");
    let mut asked = vec![opening.clone()];
    for step in 0..2 {
        let mut follow_up = question(&format!("Follow-up number {step}?"));
        follow_up.follow_up_to = Some(opening.id.clone());
        asked.push(follow_up);
    }
    assert_eq!(
        simulation::choose_turn(&asked, true, false),
        Turn::NewSubject,
        "a thread runs two deep and then the interview moves on"
    );
}

// ---------------------------------------------------------------------------
// The learning loop: specification §4.7 and §8.
// ---------------------------------------------------------------------------

#[test]
fn the_delta_is_computed_from_the_wording_the_pair_was_captured_with() {
    // Design decision D8: phase 1 kept `original_answer` so that this stays
    // computable after the correction has overwritten `answer`.
    let mut captured = pair(PROPOSED);
    captured.answer = SPOKEN.to_owned();
    captured.edited = true;

    assert_eq!(
        captured.original_answer, PROPOSED,
        "the wording as captured survives the correction that improved it"
    );
    let delta = improvement::compare(&captured.id, &captured.original_answer, &captured.answer);

    assert_eq!(delta.pair_id, captured.id);
    assert_eq!(delta.generated_words, PROPOSED.split_whitespace().count());
    assert_eq!(delta.spoken_words, SPOKEN.split_whitespace().count());
    assert!(delta.length_ratio < 1.0, "{}", delta.length_ratio);
    assert!(delta.formality_change < 0.0, "{}", delta.formality_change);
    assert!(delta.hedging_change < 0.0, "{}", delta.hedging_change);
    assert!(
        delta.technical_density_change > 0.0,
        "{}",
        delta.technical_density_change
    );
}

#[test]
fn the_wording_the_candidate_chose_is_admitted_and_the_one_they_were_given_is_not() {
    // Specification §4.7's last line: only the user-edited or user-spoken
    // result receives high training weight. Checked through the real store, so
    // the weight is the one the profile would actually be rebuilt with.
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = VoiceStore::open(temporary.path().join("voice"));
    let config = VoiceConfig::default();

    let mut improved = pair(PROPOSED);
    improved.answer = SPOKEN.to_owned();
    improved.edited = true;

    let sample = voice_sample_for(&improved, TrainingMode::Live, ReviewStatus::Edited, &config)
        .expect("the candidate's own wording is a voice sample");
    assert_eq!(sample.source, VoiceSampleSource::UserEditedAnswer);
    assert_eq!(sample.answer, SPOKEN, "the version they chose, verbatim");
    assert!(
        sample.source.weight() > VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer.weight(),
        "the wording somebody wrote outweighs the wording they only approved"
    );
    assert!(store.add_sample(sample, &config).expect("admissible"));

    // The store holds one sample, and it is the spoken one. The proposed
    // wording is in `original_answer` and nowhere else.
    let profile = store.profile();
    assert_eq!(profile.examples.len(), 1);
    assert_eq!(profile.examples[0].answer, SPOKEN);
    assert!(
        !profile
            .examples
            .iter()
            .any(|example| example.answer.contains("It is important to note")),
        "the proposed wording never reached the profile"
    );
}

#[test]
fn an_untouched_generated_answer_cannot_reach_the_voice_store_at_any_weight() {
    // Specification §8's trap, closed at both ends.
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = VoiceStore::open(temporary.path().join("voice"));
    let config = VoiceConfig::default();

    // One: the rule the improvement path asks before it learns anything.
    assert!(!improvement::rewritten(PROPOSED, PROPOSED));
    assert!(!improvement::rewritten(
        PROPOSED,
        &format!("  {PROPOSED}  ")
    ));
    assert!(improvement::rewritten(PROPOSED, SPOKEN));

    // Two: the one door, which refuses generated text that nobody approved
    // whatever weight it was labelled with.
    let unapproved = sb_interviewer_lib::voice::VoiceExample {
        approved: false,
        ..sb_interviewer_lib::voice::sample(
            sb_interviewer_lib::voice::VoiceCategory::SystemDesign,
            "Explain your caching layer.",
            PROPOSED,
            VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer,
            1.0,
        )
    };
    assert!(sb_interviewer_lib::voice::admit(&unapproved, &config).is_err());
    assert!(store.add_sample(unapproved, &config).is_err());
    assert!(store.profile().examples.is_empty());

    // Three: and the improvement path has no way to reach the store with the
    // original wording, because it never builds a sample from it.
    let source = read("src/training/improvement.rs");
    let production = production_half(&source);
    assert!(!production.contains("original_answer,\n                spoken"));
    assert!(
        production.contains("self.learn_voice("),
        "there is one way in, and it is the one every other save uses"
    );
    let body = production
        .split("pub async fn answer_improvement(")
        .nth(1)
        .expect("the command has a body");
    assert!(
        body.find("if !rewritten(").expect("the rule is enforced")
            < body.find("self.learn_voice(").expect("the loop is closed"),
        "an untouched answer returns before anything is learned from it"
    );
}

/// One training session as it is kept on disk.
fn session(id: &str, mode: TrainingMode) -> StoredSession {
    StoredSession {
        version: SESSION_VERSION,
        id: id.to_owned(),
        name: id.to_owned(),
        mode,
        capture_kind: CaptureKind::Interview,
        started_at_ms: NOW,
        ended_at_ms: None,
        captured: 0,
        saved: 0,
        pending: 0,
        rejected: 0,
        language: None,
        config: TrainingConfig::default(),
        options: TrainingOptions::default(),
        calibration: Vec::new(),
        profile_before: None,
        profile_after: None,
        improvements: Vec::new(),
        drill: None,
    }
}

/// One question as the session record keeps it.
fn asked(
    revision: u64,
    question: &TrainingQuestion,
    follow_up_to: Option<String>,
) -> AskedQuestion {
    AskedQuestion {
        revision,
        question: question.question.clone(),
        question_fingerprint: question.fingerprint(),
        follow_up_to,
        category: question.category,
        difficulty: question.difficulty,
        capture_kind: CaptureKind::Interview,
        at_ms: NOW,
        outcome: QuestionOutcome::Answered,
        pair_id: None,
        revisit_of: None,
        words: 90,
        duration_ms: 30_000,
        confidence: 0.95,
        usable: true,
        needs_review: false,
        evidence_saved: false,
    }
}

fn read(relative: &str) -> String {
    let path: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!("{} could not be read: {error}", path.display());
    })
}

/// A module's code, with its documentation and comments taken out.
///
/// These modules quote the rules they are keeping — "there is no fallback",
/// "never tell somebody they are a poor communicator" — and a scan that could
/// not tell a prohibition from the thing it prohibits would be unwritable.
fn code_of(source: &str) -> String {
    source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The half of a module that ships, with its unit tests cut off.
fn production_half(source: &str) -> &str {
    source
        .split("#[cfg(test)]")
        .next()
        .expect("every module has a body")
}
