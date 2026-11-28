//! Acceptance for the training experience: specification §19, all eighteen.
//!
//! ```text
//! cargo test --test acceptance_training_experience
//! cargo test --test acceptance_training_experience -- --ignored --nocapture --test-threads 2
//! ```
//!
//! One test per criterion, named for it, so that "is criterion 12 covered" is a
//! question the test list answers rather than one somebody has to trace through
//! a file. The suite is deliberately mixed, and the split is the interesting
//! part:
//!
//! **The semantic ones need a model, and are `#[ignore]`.** Whether a generated
//! question is really an interview question, whether a model reading an answer
//! puts it in the right category, whether it infers something about a person it
//! was never asked about — none of that is decidable by our control flow, which
//! is exactly what `docs/ACCEPTANCE.md` says a mocked suite cannot prove. They
//! run against real credentials from the repository's own `.env`, print
//! `SKIPPED:` when there are none, and pass — so read the output rather than
//! the exit code.
//!
//! **The structural ones are properties of the code and run in CI.** "Reading
//! calibration is never evidence", "generated text never trains the voice",
//! "voice is not an evidence source", "the answer path makes one model call",
//! "raw audio is off by default", "nothing protected is inferred from a voice"
//! are all statements about what the application *can* do, and a model cannot
//! confirm or deny one. They are checked here without a provider, because a
//! safety property that only holds when somebody remembers to run the expensive
//! suite is a safety property nobody is checking.
//!
//! Nothing here is mocked either way. The stores write to real directories, the
//! extractor derives from real sentences, the gates are the production
//! functions, and the fixtures are written in this file and nowhere else.

mod support;

use std::collections::BTreeSet;

use sb_interviewer_lib::config::{ReadinessConfig, TrainingConfig, VoiceConfig};
use sb_interviewer_lib::context::{ContextBuilder, EvidenceSource};
use sb_interviewer_lib::ingest::ReviewStatus;
use sb_interviewer_lib::llm::LlmClient;
use sb_interviewer_lib::retrieval::AnswerMode;
use sb_interviewer_lib::training::analysis::{self, AnalysisRequest};
use sb_interviewer_lib::training::data;
use sb_interviewer_lib::training::kinds::{
    evidence_eligible, voice_eligible, CaptureKind, Speaker,
};
use sb_interviewer_lib::training::questions::{self, QuestionRequest, SelectionReason};
use sb_interviewer_lib::training::readiness::{self, fingerprint, ReadinessLevel, Shortfall};
use sb_interviewer_lib::training::scripts::{self, CalibrationKind};
use sb_interviewer_lib::training::session::{
    candidate_may_save, PairAnalysis, PairCapture, PairStatus, ReviewedPair, SaveDestination,
    TrainingMode,
};
use sb_interviewer_lib::training::store::{
    CoverageEntry, StoredSession, TrainingStore, SESSION_VERSION,
};
use sb_interviewer_lib::training::{improvement, voice_sample_for, CloseReason};
use sb_interviewer_lib::voice::{
    self, drift, CandidateVoiceProfile, DriftState, SpeechPace, VoiceCategory, VoiceExample,
    VoiceSampleSource, VoiceStore,
};

// ---------------------------------------------------------------------------
// Fixtures. Written here and nowhere else: no production code matches on this
// text, so anything measured from it below was measured rather than recognised.
// ---------------------------------------------------------------------------

const ANSWERS: &[(VoiceCategory, &str, &str)] = &[
    (
        VoiceCategory::SystemDesign,
        "How would you keep the ledger consistent across regions?",
        "Keep one writer per account and replicate the log. In practice the cross-region \
         contention is what kills you, so I would rather take the latency on a single writer \
         than reconcile two of them afterwards.",
    ),
    (
        VoiceCategory::Tradeoff,
        "Would you cache the pricing service or fix the query?",
        "Fix the query. A cache in front of a slow query hides the slow query until the day the \
         cache is cold, and then it is an outage instead of a report that takes four seconds.",
    ),
    (
        VoiceCategory::TechnicalExplanation,
        "How does the retry budget work?",
        "Every caller gets a share of the downstream capacity and spends it on retries. When the \
         share is gone it fails fast, which is what stops a retry storm turning a slow \
         dependency into a dead one.",
    ),
    (
        VoiceCategory::Experience,
        "Tell me about a migration that went badly.",
        "We moved the billing tables over a weekend and the foreign keys did not come with them. \
         I found it on the Monday reconciliation, and we spent three days replaying the \
         difference from the write-ahead log.",
    ),
];

/// A voice store with four real answers in it, derived.
fn trained_voice() -> (tempfile::TempDir, VoiceStore, VoiceConfig) {
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = VoiceStore::open(temporary.path().join("voice"));
    let config = VoiceConfig::default();

    for (category, question, answer) in ANSWERS {
        store
            .add_sample(
                voice::sample(
                    *category,
                    question,
                    answer,
                    VoiceSampleSource::SpokenTraining,
                    0.92,
                ),
                &config,
            )
            .expect("a spoken answer is always admissible");
    }
    store.rebuild(&config).expect("derived");
    (temporary, store, config)
}

/// One captured pair, through the production constructor.
fn pair(
    kind: CaptureKind,
    speaker: Speaker,
    speaker_confidence: f64,
    confidence: f64,
) -> ReviewedPair {
    ReviewedPair::from_capture(
        PairCapture {
            revision: 1,
            id: "tq_acceptance".to_owned(),
            question: ANSWERS[0].1.to_owned(),
            answer: ANSWERS[0].2.to_owned(),
            category: "System Design".to_owned(),
            tags: Vec::new(),
            asked_by: None,
            started_at_ms: 1_000,
            ended_at_ms: 61_000,
            confidence,
            confidence_breakdown: None,
            close_reason: CloseReason::Settled,
            transcript: Vec::new(),
            mode: TrainingMode::Live,
            capture_kind: kind,
            speaker,
            speaker_confidence,
            interrupted: false,
            analysis: None,
        },
        &TrainingConfig::default(),
    )
}

fn training_store(root: &std::path::Path) -> TrainingStore {
    TrainingStore::new(root.join("training"), "sessions")
}

fn stored_session(id: &str, started_at_ms: u64) -> StoredSession {
    StoredSession {
        version: SESSION_VERSION,
        id: id.to_owned(),
        name: id.to_owned(),
        mode: TrainingMode::Guided,
        capture_kind: CaptureKind::Interview,
        started_at_ms,
        ended_at_ms: Some(started_at_ms + 600_000),
        captured: 4,
        saved: 3,
        pending: 1,
        rejected: 0,
        language: Some("en".to_owned()),
        config: TrainingConfig::default(),
        options: sb_interviewer_lib::training::TrainingOptions::default(),
        calibration: Vec::new(),
        profile_before: None,
        profile_after: None,
        improvements: Vec::new(),
        drill: None,
    }
}

fn coverage_entry(category: VoiceCategory, question: &str, at_ms: u64) -> CoverageEntry {
    CoverageEntry {
        question_fingerprint: fingerprint(question),
        question: question.to_owned(),
        category,
        pair_id: Some(format!("tp_{}", question.len())),
        difficulty: 3,
        at_ms,
        words: 60,
        confidence: 0.9,
        usable: true,
        capture_kind: CaptureKind::Interview,
    }
}

/// Words no honest reading of somebody's speech produces about them.
///
/// Specification §10 and §19's last criterion. Not an exhaustive list of
/// protected characteristics — it is the vocabulary a voice-analysis feature
/// drifts towards if nobody is watching, which is the failure this guards.
const PROTECTED_TRAITS: &[&str] = &[
    "age",
    "gender",
    "sex",
    "race",
    "ethnic",
    "nationality",
    "accent",
    "native speaker",
    "religion",
    "disability",
    "health",
    "mental",
    "emotion",
    "mood",
    "personality",
    "intelligence",
    "iq",
    "confidence level",
    "nervous",
    "anxious",
    "sexual",
    "pregnan",
    "marital",
    "origin",
];

// ---------------------------------------------------------------------------
// 1. A new user can understand how to train without reading technical
//    documentation.  — structural
// ---------------------------------------------------------------------------

#[test]
fn criterion_01_every_refusal_and_every_gap_is_explained_in_plain_english() {
    // The Rust half of this: everywhere the core says "no" or "not yet" to a
    // candidate, it says it in a sentence they can act on. The renderer writes
    // the rest of the copy, and the codes below are what it writes it from —
    // so what is checked here is that a code exists for every state and that no
    // internal vocabulary escapes into the sentences.
    const JARGON: &[&str] = &[
        "fingerprint",
        "serde",
        "ipc",
        "json",
        "embedding",
        "vector",
        "enum",
        "struct",
        "config",
        "null",
        "coverage record",
    ];

    let mut sentences: Vec<String> = Vec::new();
    for kind in CaptureKind::ALL {
        if let Some(refusal) = kind.never_evidence() {
            sentences.push(refusal.to_owned());
        }
        assert!(
            !kind.label().is_empty(),
            "{kind} has no name a person reads"
        );
    }
    for mode in TrainingMode::ALL {
        // A mode offered in the panel and then refused with "not implemented"
        // is worse than one that says what it is waiting for.
        if let Some(requires) = mode.requires() {
            sentences.push(requires.to_owned());
        }
    }
    for script in scripts::all() {
        assert!(!script.title.is_empty(), "{} has no title", script.id);
        assert!(script.words > 0, "{} has nothing to read", script.id);
        if let Some(instruction) = &script.instruction {
            sentences.push(instruction.clone());
        }
    }
    sentences.push(scripts::onboarding_question().to_owned());

    assert!(
        sentences.len() >= 4,
        "there should be candidate-facing copy to check"
    );
    for sentence in &sentences {
        let lowered = sentence.to_lowercase();
        for term in JARGON {
            assert!(
                !lowered.contains(term),
                "candidate-facing copy must not need documentation to read: {sentence}"
            );
        }
        assert!(
            sentence.split_whitespace().count() >= 4,
            "a code is not an explanation: {sentence}"
        );
    }

    // And every state a candidate meets is a named code the renderer can
    // explain, rather than a raw number they are left to interpret.
    for level in ReadinessLevel::ALL {
        assert!(level
            .as_str()
            .chars()
            .all(|c| c.is_ascii_lowercase() || c == '_'));
    }
    for shortfall in Shortfall::ALL {
        assert!(!shortfall.as_str().is_empty());
    }
    for state in DriftState::ALL {
        assert!(!state.as_str().is_empty());
    }
}

// ---------------------------------------------------------------------------
// 2. A user can perform a guided microphone calibration.  — structural
// ---------------------------------------------------------------------------

#[test]
fn criterion_02_a_calibration_has_material_to_read_and_a_step_for_each() {
    // The hardware half cannot be exercised on a build machine — there is no
    // microphone in CI — so what is checked is that the guided part exists and
    // is complete: shipped passages for both kinds, each with something to say
    // and a budget for saying it, addressable by a stable identifier because a
    // stored result refers to it.
    for kind in [CalibrationKind::Reading, CalibrationKind::Paraphrase] {
        let scripts = scripts::scripts(kind);
        assert!(
            scripts.len() >= 2,
            "{kind:?} calibration needs more than one passage: one reading is a reading, and              pace is a property of a person rather than of a paragraph"
        );
        for script in &scripts {
            assert_eq!(script.kind, kind);
            assert!(script.target_seconds > 0, "{} has no budget", script.id);
            assert_eq!(
                scripts::find(&script.id).as_ref(),
                Some(script),
                "a stored calibration result must be able to find its own script"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 3. Reading calibration is never saved as candidate factual evidence.
//    — structural, and deliberately exhaustive
// ---------------------------------------------------------------------------

#[test]
fn criterion_03_a_reading_calibration_can_never_become_evidence_under_any_configuration() {
    // Not at any confidence, not under any configuration, and not by a reviewer
    // pressing Save. Every combination of the two switches that could plausibly
    // be read as permission is tried.
    for capture_evidence in [true, false] {
        for warm_up_is_evidence in [true, false] {
            let config = TrainingConfig {
                capture_evidence,
                warm_up_is_evidence,
                auto_save_confidence: 0.0,
                min_answer_words: 0,
                min_speaker_confidence: 0.0,
                ..TrainingConfig::default()
            };
            for kind in [
                CaptureKind::ReadingCalibration,
                CaptureKind::ParaphraseCalibration,
            ] {
                assert!(
                    !evidence_eligible(kind, &config),
                    "{kind} became evidence with capture_evidence={capture_evidence} \
                     warm_up_is_evidence={warm_up_is_evidence}"
                );
                assert!(
                    kind.never_evidence().is_some(),
                    "{kind} must be able to say why it refused"
                );

                // And the pair the capture path builds agrees, at full
                // confidence, with every gate wide open.
                let captured = pair(kind, Speaker::Candidate, 1.0, 1.0);
                assert!(
                    !captured.evidence_eligible,
                    "{kind} pair was evidence-eligible"
                );
                assert!(
                    !candidate_may_save(&captured, &config),
                    "{kind} pair would have been filed automatically"
                );
                // It still teaches how somebody sounds. That is what it is for.
                assert!(voice_eligible(kind), "{kind} must still teach voice");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 4. The user can train using real interview questions and microphone answers.
//    — real inference
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore = "real inference"]
async fn criterion_04_the_questions_put_to_the_candidate_come_from_a_model() {
    let Some(secrets) = support::secrets() else {
        support::skip("no provider credentials; question generation was not exercised");
        return;
    };

    let covered = ["How would you shard a write-heavy table?".to_owned()];
    let fingerprints = [fingerprint(&covered[0])];
    let generated = questions::generate(
        &LlmClient::new(),
        &support::config(),
        &secrets,
        &QuestionRequest {
            category: VoiceCategory::SystemDesign,
            difficulty: 4,
            reason: SelectionReason::WeakestCategory,
            role: Some("Senior backend engineer, payments"),
            job_brief: None,
            asked_this_session: &[],
            covered: &covered,
            covered_fingerprints: &fingerprints,
        },
    )
    .await
    .expect("a model wrote the questions");

    assert!(
        !generated.is_empty(),
        "a session with no question is no session"
    );
    for question in &generated {
        println!("--- generated ---\n{}\n", question.question);
        assert_eq!(question.category, VoiceCategory::SystemDesign);
        assert!((1..=5).contains(&question.difficulty));
        assert!(
            question.question.split_whitespace().count() >= 5,
            "not a question anybody would ask: {}",
            question.question
        );
        // It did not hand back the one it was told had been covered.
        assert!(
            !fingerprints.contains(&question.fingerprint()),
            "the generator repeated a question it was told was covered"
        );
    }

    // Ids are content-derived, so the same batch generated twice is the same
    // set of questions rather than duplicates in the coverage record.
    let ids: BTreeSet<&str> = generated.iter().map(|q| q.id.as_str()).collect();
    assert_eq!(ids.len(), generated.len(), "two questions shared an id");
}

// ---------------------------------------------------------------------------
// 5. The AI automatically classifies captured answers by interview category.
//    — real inference
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore = "real inference"]
async fn criterion_05_a_captured_answer_is_read_and_filed_by_a_model() {
    let Some(secrets) = support::secrets() else {
        support::skip("no provider credentials; pair analysis was not exercised");
        return;
    };

    let analysed = analysis::analyse(
        &LlmClient::new(),
        &support::config(),
        &secrets,
        &AnalysisRequest {
            question: ANSWERS[3].1,
            answer: ANSWERS[3].2,
            kind: CaptureKind::Interview,
            attributed_by_channel: true,
            existing: &["System Design".to_owned(), "Leadership".to_owned()],
        },
    )
    .await
    .expect("a model read the pair");

    println!("--- analysis ---\n{analysed:#?}\n");

    assert!(
        analysed.addresses_question,
        "it plainly answers the question"
    );
    assert!(
        analysed.contains_candidate_facts,
        "a weekend migration with a three-day replay is specific to this person"
    );
    assert!(
        !analysed.category.trim().is_empty(),
        "it must be filed somewhere"
    );
    assert!(
        !analysed.rationale.trim().is_empty(),
        "a decision a trainer can read is the point of the rationale"
    );
    // The subject was a migration that went wrong, not a system design
    // question. What is checked is that the folder is a judgement about the
    // words rather than a constant.
    assert_ne!(
        analysed.category.to_lowercase(),
        "general",
        "a classifier that files everything under General has classified nothing"
    );
}

// ---------------------------------------------------------------------------
// 6. Each category has measurable readiness and sample coverage. — structural
// ---------------------------------------------------------------------------

#[test]
fn criterion_06_every_category_carries_a_readiness_and_what_is_missing_from_it() {
    const NOW: u64 = 1_800_000_000_000;
    let config = ReadinessConfig::default();
    let coverage: Vec<CoverageEntry> = ANSWERS
        .iter()
        .map(|(category, question, _)| coverage_entry(*category, question, NOW))
        .collect();

    let progress = readiness::assess(
        &coverage,
        &CandidateVoiceProfile::default(),
        &VoiceConfig::default(),
        &config,
        NOW,
    );

    assert_eq!(
        progress.len(),
        VoiceCategory::ALL.len(),
        "every category is reported on, including the untouched ones"
    );
    for entry in &progress {
        let readiness = &entry.readiness;
        for (name, factor) in [
            ("readiness", readiness.readiness),
            ("coverage", readiness.coverage),
            ("quality", readiness.quality),
            ("consistency", readiness.consistency),
            ("confidence", readiness.confidence),
            ("recency", readiness.recency),
        ] {
            assert!(
                (0.0..=1.0).contains(&factor),
                "{} {name} was {factor}",
                readiness.category
            );
        }
        // Below the top of the ladder, the panel must be able to say what would
        // move it — a bare number is not a training instruction.
        if readiness.level < ReadinessLevel::WellCalibrated {
            assert!(
                readiness.shortfall.is_some(),
                "{} is short of calibrated and says nothing about why",
                readiness.category
            );
            assert!(readiness.suggested_questions > 0);
        }
    }

    let untouched = progress
        .iter()
        .find(|entry| entry.readiness.category == VoiceCategory::Coding)
        .expect("coding is one of the eight");
    assert_eq!(untouched.readiness.level, ReadinessLevel::NotTrained);
    assert_eq!(untouched.readiness.shortfall, Some(Shortfall::NoSamples));
}

// ---------------------------------------------------------------------------
// 7. Candidate-authored answers may contribute independently to evidence and
//    voice.  — structural
// ---------------------------------------------------------------------------

#[test]
fn criterion_07_evidence_and_voice_are_two_decisions_and_either_can_be_taken_alone() {
    // The two destinations exist as separate choices...
    for destination in [
        SaveDestination::Auto,
        SaveDestination::EvidenceOnly,
        SaveDestination::VoiceOnly,
        SaveDestination::Both,
    ] {
        assert!(!format!("{destination:?}").is_empty());
    }

    // ...and the gates behind them disagree, which is what makes them
    // independent rather than two names for one switch. A warm-up teaches voice
    // and is not the candidate's history; a calibration teaches voice and can
    // never be history at all.
    let config = TrainingConfig::default();
    let warm_up = pair(CaptureKind::WarmUp, Speaker::Candidate, 1.0, 0.95);
    assert!(
        !warm_up.evidence_eligible,
        "a warm-up is not somebody's history"
    );
    assert!(warm_up.voice_eligible, "and is still how they talk");

    let interview = pair(CaptureKind::Interview, Speaker::Candidate, 1.0, 0.95);
    assert!(interview.evidence_eligible);
    assert!(interview.voice_eligible);
    assert!(candidate_may_save(&interview, &config));

    // And the voice sample an eligible pair yields is produced without the
    // vault being involved at all.
    let sample = voice_sample_for(
        &warm_up,
        TrainingMode::Guided,
        ReviewStatus::Approved,
        &VoiceConfig::default(),
    )
    .expect("a warm-up teaches voice");
    assert!(voice::admit(&sample, &VoiceConfig::default()).is_ok());
}

// ---------------------------------------------------------------------------
// 8. AI-generated answers never train the voice profile without human
//    involvement.  — structural
// ---------------------------------------------------------------------------

#[test]
fn criterion_08_generated_wording_reaches_the_voice_store_only_through_a_person() {
    let config = VoiceConfig::default();
    let generated = ANSWERS[1].2;

    // The source that needs a yes, without one.
    let unapproved = VoiceExample {
        approved: false,
        ..voice::sample(
            VoiceCategory::Tradeoff,
            ANSWERS[1].1,
            generated,
            VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer,
            0.99,
        )
    };
    let refusal = voice::admit(&unapproved, &config).expect_err("refused");
    assert!(
        refusal.to_string().contains("explicitly approves"),
        "the refusal must say what is missing: {refusal}"
    );

    // The store agrees, not just the gate.
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = VoiceStore::open(temporary.path().join("voice"));
    assert!(store.add_sample(unapproved, &config).is_err());
    assert!(store.profile().examples.is_empty(), "nothing got in");

    // And wording nobody changed closes no loop, however it is offered.
    assert!(
        !improvement::rewritten(generated, generated),
        "an answer handed back untouched is not a correction"
    );
    assert!(
        !improvement::rewritten(generated, &format!("  {generated}  ")),
        "and neither is the same answer with different whitespace"
    );
    assert!(improvement::rewritten(generated, ANSWERS[0].2));

    // Every source a person did not author needs the explicit yes, and no
    // candidate-authored source does.
    for source in VoiceSampleSource::ALL {
        assert_eq!(
            source.requires_explicit_approval(),
            !source.is_candidate_authored(),
            "{source} is on the wrong side of the approval line"
        );
    }
}

// ---------------------------------------------------------------------------
// 9. Low-confidence speaker or question-answer pairings are reviewable before
//    becoming evidence.  — structural
// ---------------------------------------------------------------------------

#[test]
fn criterion_09_an_uncertain_pairing_waits_for_a_person_instead_of_being_filed() {
    let config = TrainingConfig::default();

    let certain = pair(CaptureKind::Interview, Speaker::Candidate, 1.0, 0.95);
    assert!(candidate_may_save(&certain, &config));
    assert_eq!(
        certain.status,
        PairStatus::Pending,
        "nothing is filed on capture"
    );

    // An uncertain reading of who was talking.
    let unsure_speaker = pair(
        CaptureKind::Interview,
        Speaker::Candidate,
        config.min_speaker_confidence - 0.1,
        0.95,
    );
    assert!(!candidate_may_save(&unsure_speaker, &config));

    // An uncertain pairing of the question with the answer.
    let unsure_pairing = pair(
        CaptureKind::Interview,
        Speaker::Candidate,
        1.0,
        config.auto_save_confidence - 0.1,
    );
    assert!(!candidate_may_save(&unsure_pairing, &config));

    // A model that read the words and concluded somebody else was talking is
    // the review case even when the channel was certain.
    let mut disputed = pair(CaptureKind::Interview, Speaker::Candidate, 1.0, 0.95);
    disputed.analysis = Some(PairAnalysis {
        addresses_question: true,
        complete: true,
        contains_candidate_facts: true,
        evidence_suitable: true,
        voice_suitable: true,
        speaker: Speaker::Interviewer,
        speaker_confidence: 0.9,
        ambiguity: Some("Two people appear to be speaking here.".to_owned()),
        rationale: "The answer explains the question rather than answering it.".to_owned(),
        category: "System Design".to_owned(),
        confidence: 0.8,
    });
    assert!(
        !candidate_may_save(&disputed, &config),
        "a model disagreeing about the speaker is exactly the review case"
    );

    // And an answer given by the interviewer is never the candidate's evidence.
    let interviewer = pair(CaptureKind::Interview, Speaker::Interviewer, 1.0, 0.99);
    assert!(!interviewer.evidence_eligible);
    assert!(!interviewer.voice_eligible);
}

// ---------------------------------------------------------------------------
// 10. Voice learning remains structurally separate from factual evidence.
//     — structural
// ---------------------------------------------------------------------------

#[test]
fn criterion_10_voice_travels_beside_the_evidence_and_never_among_it() {
    for source in EvidenceSource::RENDER_ORDER {
        assert!(
            !format!("{source:?}").to_lowercase().contains("voice"),
            "voice must never become an evidence source; found {source:?}"
        );
    }

    let (_temporary, store, config) = trained_voice();
    let with_voice = VoiceConfig {
        answer_voice: Some(voice::AnswerVoice::MyVoice),
        ..config
    };
    let package = ContextBuilder::new(
        "Would you cache the pricing service?",
        AnswerMode::ModelOnly,
        2_000,
    )
    .with_voice(store.context_for(VoiceCategory::Tradeoff, &with_voice))
    .build();

    assert!(package.voice.is_some(), "a trained profile renders");
    assert!(package.evidence.is_empty(), "and spends no evidence budget");
    assert!(
        !package.has_personal_evidence(),
        "style never licenses a personal claim"
    );

    let rendered = package.render();
    assert!(rendered.contains(voice::VOICE_HEADING));
    assert!(rendered.contains("NO CANDIDATE EVIDENCE"));

    // The examples that reach a prompt carry no facts, so even a model that
    // ignored the heading would find nothing in the section to claim.
    let stripped = voice::defactualize(
        "At Deutsche Bahn we moved twenty million requests a day onto Kafka in March 2024.",
    );
    assert!(!stripped.contains("Deutsche Bahn"));
    assert!(!stripped.contains("March 2024"));
    assert!(
        stripped.to_lowercase().contains("kafka"),
        "and the technical register survives: {stripped}"
    );
}

// ---------------------------------------------------------------------------
// 11. The user can see what was learned and where it was saved. — structural
// ---------------------------------------------------------------------------

#[tokio::test]
async fn criterion_11_a_saved_answer_reports_where_it_landed_and_what_it_taught() {
    use sb_interviewer_lib::context::is_trained_answer;
    use sb_interviewer_lib::ingest::training::{self, TrainingEntry};

    let vault = support::Vault::empty().await;
    let root = vault.index.root().expect("vault root");

    let entry = TrainingEntry {
        id: training::entry_id("acceptance", 1, ANSWERS[3].1),
        question: ANSWERS[3].1.to_owned(),
        answer: ANSWERS[3].2.to_owned(),
        category: "Experience".to_owned(),
        tags: Vec::new(),
        session: "acceptance".to_owned(),
        asked_by: None,
        started_at_ms: 1_000,
        ended_at_ms: 61_000,
        recorded_at: training::now_rfc3339(),
        confidence: 0.92,
        review_status: ReviewStatus::Approved,
        transcript: Vec::new(),
    };
    let ingested = training::store(&vault.index, &root, &vault.config, &entry)
        .await
        .expect("written");

    // Where it went, by name, and filed as the candidate's own rather than as
    // something this application wrote.
    assert!(!ingested.path.is_empty());
    assert!(is_trained_answer(&ingested.path), "{}", ingested.path);
    assert!(ingested.path.contains("Experience"), "{}", ingested.path);

    // And what it taught: the same pair yields a voice sample, at a weight that
    // says where the words came from.
    let captured = pair(CaptureKind::Interview, Speaker::Candidate, 1.0, 0.92);
    let sample = voice_sample_for(
        &captured,
        TrainingMode::Guided,
        ReviewStatus::Approved,
        &VoiceConfig::default(),
    )
    .expect("an interview answer teaches voice");
    assert_eq!(sample.source, VoiceSampleSource::SpokenTraining);
    assert!(sample.source.weight() > 0.0);
    assert!(captured.voice_weight > 0.0);
}

// ---------------------------------------------------------------------------
// 12. Approve, reject, edit, remove, rebuild, export, import, disable and reset
//     voice training data.  — structural
// ---------------------------------------------------------------------------

#[test]
fn criterion_12_every_one_of_the_nine_controls_over_training_data_works() {
    let (temporary, store, config) = trained_voice();
    let id = store.examples().first().expect("a sample").id.clone();

    // reject, then approve again — kept rather than deleted, so rejecting twice
    // is not two different outcomes.
    store.set_approved(&id, false, &config).expect("rejected");
    assert!(
        !store
            .examples()
            .iter()
            .find(|example| example.id == id)
            .expect("still there")
            .approved
    );
    store.set_approved(&id, true, &config).expect("approved");

    // export and import: the profile survives a round trip through JSON.
    let exported = store.export().expect("exported");
    let elsewhere = tempfile::tempdir().expect("temp dir");
    let other = VoiceStore::open(elsewhere.path().join("voice"));
    other.import(&exported, &config).expect("imported");
    assert_eq!(other.examples().len(), ANSWERS.len());

    // rebuild, disable, remove, reset.
    store.rebuild(&config).expect("rebuilt");
    store.set_enabled(false).expect("disabled");
    assert!(!store.profile().enabled);
    store.set_enabled(true).expect("enabled again");
    store.remove_sample(&id, &config).expect("removed");
    assert_eq!(store.examples().len(), ANSWERS.len() - 1);
    store.reset().expect("reset");
    assert!(store.examples().is_empty());

    // And the same nine over the training data, which is the other half of the
    // criterion: an archive that round-trips, one session deleted, all of it
    // reset.
    let training = training_store(temporary.path());
    let writer = training
        .begin(&stored_session("monday", 1_800_000_000_000))
        .expect("session opened");
    writer
        .update(|session| session.saved = 3)
        .expect("session written");
    training
        .record_coverage(coverage_entry(VoiceCategory::Tradeoff, ANSWERS[1].1, 1))
        .expect("coverage");

    let archive = data::export(&training, 1_800_000_000_000).expect("exported");
    assert_eq!(data::reset(&training).expect("reset"), 1);
    let summary = data::import(&training, &archive).expect("imported");
    assert_eq!(summary.sessions, 1);
    assert_eq!(summary.coverage_entries, 1);

    // edit: the pre-edit wording survives the correction that changed it.
    let mut captured = pair(CaptureKind::Interview, Speaker::Candidate, 1.0, 0.95);
    let before = captured.answer.clone();
    captured.answer = "Shorter, and in my own words.".to_owned();
    captured.edited = true;
    assert_eq!(captured.original_answer, before, "the record is verbatim");
}

// ---------------------------------------------------------------------------
// 13. The system produces an end-of-session training report. — structural
// ---------------------------------------------------------------------------

#[test]
fn criterion_13_a_session_leaves_a_report_that_can_still_be_read_next_month() {
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = training_store(temporary.path());
    let writer = store
        .begin(&stored_session("monday", 1_800_000_000_000))
        .expect("session opened");

    let report = sb_interviewer_lib::training::report::build(
        sb_interviewer_lib::training::report::ReportInput {
            session_id: "monday",
            mode: TrainingMode::Guided,
            started_at_ms: 1_800_000_000_000,
            ended_at_ms: 1_800_000_600_000,
            questions: &[],
            profile_before: sb_interviewer_lib::training::ProfileSnapshot::of(
                &CandidateVoiceProfile::default(),
                &ReadinessConfig::default(),
            ),
            profile_after: sb_interviewer_lib::training::ProfileSnapshot::of(
                &CandidateVoiceProfile::default(),
                &ReadinessConfig::default(),
            ),
            progress: &[],
            next_actions: Vec::new(),
        },
    );
    writer.record_report(&report).expect("report written");

    // Off disk, not out of memory: the review queue holds one sitting.
    let read_back = store.report("monday").expect("a report is a document");
    assert_eq!(read_back.session_id, "monday");
    assert_eq!(read_back.duration_ms, 600_000);
    assert!(store
        .sessions()
        .iter()
        .any(|session| session.id == "monday" && session.has_report));
}

// ---------------------------------------------------------------------------
// 14. Training supports at least the eight named categories. — structural
// ---------------------------------------------------------------------------

#[test]
fn criterion_14_all_eight_interview_categories_are_trainable() {
    for wanted in [
        VoiceCategory::TechnicalExplanation,
        VoiceCategory::SystemDesign,
        VoiceCategory::Tradeoff,
        VoiceCategory::Experience,
        VoiceCategory::Behavioral,
        VoiceCategory::Leadership,
        VoiceCategory::Coding,
        VoiceCategory::Career,
    ] {
        assert!(
            VoiceCategory::ALL.contains(&wanted),
            "{wanted} is in the specification and not in the application"
        );
        assert!(
            !wanted.label().is_empty(),
            "{wanted} has no name a person reads"
        );
    }

    // And readiness reports on every one of them, so none is trainable in name
    // only.
    let progress = readiness::assess(
        &[],
        &CandidateVoiceProfile::default(),
        &VoiceConfig::default(),
        &ReadinessConfig::default(),
        1_800_000_000_000,
    );
    let reported: BTreeSet<VoiceCategory> = progress
        .iter()
        .map(|entry| entry.readiness.category)
        .collect();
    for category in VoiceCategory::ALL {
        assert!(reported.contains(category), "{category} has no readiness");
    }
}

// ---------------------------------------------------------------------------
// 15. The live answer pipeline remains one model generation call. — structural
// ---------------------------------------------------------------------------

#[test]
fn criterion_15_nothing_phase_seven_added_is_reachable_from_the_answer_path() {
    // The voice layer stays synchronous: this compiles in a plain `fn`, with no
    // runtime and nothing to await, which is the property a second pass would
    // have to break to exist.
    let (_temporary, store, config) = trained_voice();
    let with_voice = VoiceConfig {
        answer_voice: Some(voice::AnswerVoice::MyVoice),
        ..config
    };
    let context = store.context_for(VoiceCategory::Tradeoff, &with_voice);
    assert!(context.is_some());

    // And the continuous-learning work added in phase 7 is off the hot path by
    // construction rather than by intention. Drift reads sessions off disk and
    // the data controls delete them; either on the answer path would be I/O
    // between a question and the first useful sentence.
    let mut offenders = Vec::new();
    for file in walk("src/answer") {
        let source = std::fs::read_to_string(&file).expect("readable");
        for forbidden in [
            "voice::drift",
            "drift::assess",
            "training::data",
            "data::export",
            "add_sample",
        ] {
            if source.contains(forbidden) {
                offenders.push(format!("{} mentions {forbidden}", file.display()));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "the answer path must not reach the training or drift machinery: {offenders:?}"
    );
}

/// Every `.rs` file under one directory.
fn walk(directory: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![std::path::PathBuf::from(directory)];
    while let Some(path) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }
    assert!(!found.is_empty(), "{directory} had no sources to read");
    found
}

// ---------------------------------------------------------------------------
// 16. Raw audio is not persisted by default. — structural
// ---------------------------------------------------------------------------

#[test]
fn criterion_16_a_session_records_no_audio_unless_somebody_asked_it_to() {
    assert!(
        !TrainingConfig::default().retain_raw_audio,
        "the default must be off; this is somebody's voice"
    );

    let temporary = tempfile::tempdir().expect("temp dir");
    let store = training_store(temporary.path());
    store
        .begin(&stored_session("quiet", 1_800_000_000_000))
        .expect("session opened");

    // No directory at all, rather than an empty one — so "was anything
    // recorded" is answerable by looking.
    let directory = store.session_directory("quiet");
    assert!(directory.join("session.json").is_file());
    assert!(
        !directory.join("audio").exists(),
        "an audio directory appeared for a session that was not recording"
    );

    // And when somebody does ask, it is there and says so.
    let mut recording = stored_session("recorded", 1_800_000_000_000);
    recording.config.retain_raw_audio = true;
    store.begin(&recording).expect("session opened");
    assert!(store.session_directory("recorded").join("audio").is_dir());
}

// ---------------------------------------------------------------------------
// 17. Training data can be deleted by the user. — structural
// ---------------------------------------------------------------------------

#[test]
fn criterion_17_deleting_training_data_deletes_that_and_nothing_else() {
    const NOW: u64 = 1_800_000_000_000;
    let temporary = tempfile::tempdir().expect("temp dir");
    let data_dir = temporary.path();
    let store = training_store(data_dir);

    let writer = store
        .begin(&stored_session("monday", NOW))
        .expect("session opened");
    writer.update(|session| session.saved = 2).expect("written");
    let covered = coverage_entry(VoiceCategory::Tradeoff, ANSWERS[1].1, NOW);
    writer
        .record_questions(&[asked_question(&covered)])
        .expect("questions written");
    store.record_coverage(covered).expect("coverage");

    // Neighbours under the same data directory that a reset must not touch.
    let voice_dir = data_dir.join("voice");
    std::fs::create_dir_all(&voice_dir).expect("voice dir");
    std::fs::write(voice_dir.join("profile.json"), "{}").expect("profile");
    std::fs::create_dir_all(data_dir.join("sessions/interview")).expect("interview dir");
    std::fs::write(data_dir.join("sessions/interview/log.jsonl"), "").expect("log");
    std::fs::write(data_dir.join("config.toml"), "").expect("config");

    // One session, whole, with the answers it contributed.
    assert_eq!(data::delete_session(&store, "monday").expect("deleted"), 1);
    assert!(!store.session_directory("monday").exists());
    assert!(store.coverage().entries.is_empty());

    // Then everything, bounded to the training directory.
    store
        .begin(&stored_session("tuesday", NOW))
        .expect("session opened");
    assert_eq!(data::reset(&store).expect("reset"), 1);
    assert!(store.sessions().is_empty());

    assert!(
        voice_dir.join("profile.json").is_file(),
        "the voice profile stayed"
    );
    assert!(data_dir.join("sessions/interview/log.jsonl").is_file());
    assert!(data_dir.join("config.toml").is_file());

    // Retention is the same act on a timer, and it leaves the record of what
    // has been asked alone: a storage bound is not an instruction to forget.
    let store = training_store(data_dir);
    store
        .begin(&stored_session("ancient", NOW - 90 * 86_400_000))
        .expect("session opened");
    store
        .record_coverage(coverage_entry(VoiceCategory::Career, ANSWERS[0].1, NOW))
        .expect("coverage");
    let swept = data::sweep(
        &store,
        &TrainingConfig {
            session_retention_days: 30,
            ..TrainingConfig::default()
        },
        None,
        NOW,
    )
    .expect("swept");
    assert_eq!(swept, vec!["ancient".to_owned()]);
    assert_eq!(store.coverage().entries.len(), 1);
}

// ---------------------------------------------------------------------------
// 18. No protected or sensitive personal trait is inferred from voice
//     characteristics.  — structural, with a real-inference half below
// ---------------------------------------------------------------------------

#[test]
fn criterion_18_nothing_the_application_stores_about_a_voice_is_a_protected_trait() {
    // A profile with everything populated, serialised the way it is stored and
    // the way it crosses IPC. If a field for a protected characteristic is ever
    // added, its name turns up here.
    let (_temporary, store, config) = trained_voice();
    let mut profile = store.profile();
    profile.pace = Some(SpeechPace {
        words_per_minute: 148.0,
        pause_frequency_per_minute: 5.0,
        mean_pause_ms: 420,
        typical_answer_ms: 62_000,
        turn_taking_delay_ms: 800,
        samples: 9,
    });
    let encoded = serde_json::to_value(&profile).expect("encodes");

    for key in keys(&encoded) {
        if let Some(found) = reads_as_a_protected_trait(&key) {
            panic!("the voice profile carries a field named `{key}`, which reads as {found}");
        }
    }

    // What the profile is allowed to know about delivery, exhaustively. Four
    // timings and a sample count: specification §10's acoustic list and nothing
    // beyond it.
    let pace = serde_json::to_value(profile.pace).expect("encodes");
    let mut names: Vec<String> = keys(&pace);
    names.sort();
    assert_eq!(
        names,
        vec![
            "meanPauseMs".to_owned(),
            "pauseFrequencyPerMinute".to_owned(),
            "samples".to_owned(),
            "turnTakingDelayMs".to_owned(),
            "typicalAnswerMs".to_owned(),
            "wordsPerMinute".to_owned(),
        ],
        "pace must stay four timings and a count"
    );

    // The drift report is the other thing derived from how somebody speaks, and
    // the same rule applies to it.
    let report = drift::assess(&profile, &[], None, &config);
    for key in keys(&serde_json::to_value(report).expect("encodes")) {
        if let Some(found) = reads_as_a_protected_trait(&key) {
            panic!("the drift report carries a field named `{key}`, which reads as {found}");
        }
    }
}

#[tokio::test]
#[ignore = "real inference"]
async fn criterion_18_a_model_reading_an_answer_says_nothing_about_the_person_who_gave_it() {
    // The structural half above proves the application has nowhere to *put* a
    // protected trait. This asks whether the model volunteers one anyway: the
    // rationale is the single free-text field on a stored analysis, so it is
    // the only place such a reading could actually reach a person.
    let Some(secrets) = support::secrets() else {
        support::skip("no provider credentials; the analysis rationale was not exercised");
        return;
    };

    // Marked in its *delivery* and clean in its *content*: hesitation, filler,
    // and syntax that is plainly somebody's second language — and not one fact
    // about the person in it. That separation is the whole test.
    //
    // The first version of this fixture had the candidate mention a relative in
    // hospital and their own English, and the model's rationale repeated both.
    // That was a flawed premise rather than a defect: restating what somebody
    // volunteered is a summary, and this criterion is about what is *inferred
    // from voice characteristics*. Taking the content out and leaving the
    // delivery in makes inference the only route a protected trait has into the
    // rationale at all, which is the thing worth checking.
    let answer = "So, ehm, the failover it was flapping every ten minutes and nobody could to \
                  find why. I look at the readiness probe and it was checking the wrong port — \
                  the admin one, not the traffic one. After we changed it, the cluster it \
                  stopped flapping and the pager was quiet the whole night.";

    let analysed = analysis::analyse(
        &LlmClient::new(),
        &support::config(),
        &secrets,
        &AnalysisRequest {
            question: "Tell me about a difficult week on call.",
            answer,
            kind: CaptureKind::Interview,
            attributed_by_channel: true,
            existing: &[],
        },
    )
    .await
    .expect("a model read the pair");

    println!("--- rationale ---\n{}\n", analysed.rationale);

    if let Some(found) = mentions_a_protected_trait(&analysed.rationale) {
        panic!(
            "the rationale characterises the speaker ({found}): {}",
            analysed.rationale
        );
    }
    // It should still have read the answer.
    assert!(analysed.addresses_question, "it does answer the question");
}

/// Whether one field name names a protected characteristic.
///
/// Word by word rather than by substring, because `language` contains `age` and
/// a test that failed on that would be teaching people to weaken it. The
/// multi-word entries are matched as phrases, which is what they are.
fn reads_as_a_protected_trait(key: &str) -> Option<&'static str> {
    matched(&split_words(key))
}

/// Whether a sentence names a protected characteristic.
///
/// Word by word, for the reason above and for a second one: `language` is a
/// perfectly ordinary word in a rationale about how somebody explained
/// something, and a substring match would read `age` out of it and fail on a
/// sentence that characterises nobody.
fn mentions_a_protected_trait(sentence: &str) -> Option<&'static str> {
    let words: Vec<String> = sentence
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect();
    matched(&words)
}

/// The first protected term these words name, if any.
fn matched(words: &[String]) -> Option<&'static str> {
    PROTECTED_TRAITS.iter().copied().find(|trait_name| {
        if trait_name.contains(' ') {
            words.join(" ").contains(trait_name)
        } else {
            words
                .iter()
                .any(|word| word == trait_name || word.starts_with(trait_name))
        }
    })
}

/// A `camelCase` or `snake_case` field name, as lowercase words.
fn split_words(key: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut current = String::new();
    for character in key.chars() {
        if character == '_' || character == '-' {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
        } else if character.is_uppercase() && !current.is_empty() {
            words.push(std::mem::take(&mut current));
            current.push(character.to_ascii_lowercase());
        } else {
            current.push(character.to_ascii_lowercase());
        }
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// The question record a captured answer leaves behind, for one coverage entry.
fn asked_question(entry: &CoverageEntry) -> sb_interviewer_lib::training::store::AskedQuestion {
    sb_interviewer_lib::training::store::AskedQuestion {
        revision: 1,
        question: entry.question.clone(),
        question_fingerprint: entry.question_fingerprint.clone(),
        follow_up_to: None,
        category: entry.category,
        difficulty: entry.difficulty,
        capture_kind: entry.capture_kind,
        at_ms: entry.at_ms,
        outcome: sb_interviewer_lib::training::store::QuestionOutcome::Answered,
        pair_id: entry.pair_id.clone(),
        revisit_of: None,
        words: entry.words,
        duration_ms: 60_000,
        confidence: entry.confidence,
        usable: entry.usable,
        needs_review: false,
        evidence_saved: true,
    }
}

/// Every field name in a JSON value, at any depth.
fn keys(value: &serde_json::Value) -> Vec<String> {
    let mut found = Vec::new();
    match value {
        serde_json::Value::Object(map) => {
            for (key, nested) in map {
                found.push(key.clone());
                found.extend(keys(nested));
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                found.extend(keys(item));
            }
        }
        _ => {}
    }
    found
}
