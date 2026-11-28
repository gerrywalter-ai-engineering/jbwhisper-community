//! The Candidate Voice Profile, end to end through the real subsystem.
//!
//! Nothing here is mocked. The store writes to a real directory, the extractor
//! derives from real sentences, the selector runs the production classification
//! the answer path runs, and the prompt is the one an answer request would
//! carry.
//!
//! The claim being checked is the specification's own acceptance list: a
//! profile can be built from candidate-authored samples, generated answers do
//! not train it, examples are chosen by question category, the package carries
//! voice separately from evidence, and none of it costs a second model call.
//!
//! Grounding leakage — the property that makes this feature safe rather than
//! merely nice — has its own file, `candidate_voice_grounding.rs`, because it
//! is the one that must never be quietly weakened to make another test pass.

use std::time::Instant;

use sb_interviewer_lib::config::{ReadinessConfig, TrainingConfig, VoiceConfig};
use sb_interviewer_lib::context::{ContextBuilder, EvidenceSource};
use sb_interviewer_lib::conversation::Intent;
use sb_interviewer_lib::ingest::ReviewStatus;
use sb_interviewer_lib::retrieval::AnswerMode;
use sb_interviewer_lib::training::session::{PairCapture, PairStatus, ReviewedPair};
use sb_interviewer_lib::training::{
    voice_sample_for, CaptureKind, CloseReason, Speaker, TrainingMode,
};
use sb_interviewer_lib::voice::{
    self, examples, renderer, store, AnswerVoice, CandidateVoiceProfile, SpeechPace, VoiceCategory,
    VoiceExample, VoiceSampleSource, VoiceStore,
};

/// Answers long enough to show a shape, in four categories, in one voice.
///
/// Written here and nowhere else: no production code matches on this text, so a
/// derived characteristic that turns up below was measured rather than
/// recognised.
fn spoken_answers() -> Vec<(VoiceCategory, &'static str, &'static str)> {
    vec![
        (
            VoiceCategory::Tradeoff,
            "Kafka or RabbitMQ for this workflow?",
            "Kafka, because the ordering guarantee is the thing we actually needed. The \
             trade-off is operational weight, and in practice we could carry it.",
        ),
        (
            VoiceCategory::SystemDesign,
            "How would you design the reporting side?",
            "Split the write path from the read path first. In production the reporting queries \
             are what fall over, and they do not need to be consistent to be useful.",
        ),
        (
            VoiceCategory::TechnicalExplanation,
            "How do you keep a cache correct?",
            "Put the version in the key. In practice that turns cache invalidation from a \
             distributed problem into a naming problem, and nothing stale can be read.",
        ),
        (
            VoiceCategory::Behavioral,
            "Tell me about a disagreement.",
            "I asked what they were optimising for. Once that was on the table the disagreement \
             turned out to be about the deadline rather than the design.",
        ),
        (
            VoiceCategory::Leadership,
            "How do you handle a struggling engineer?",
            "I pair with them on something real for a week. In practice you learn more in two \
             afternoons than in a month of one-to-ones, and so do they.",
        ),
        (
            VoiceCategory::Career,
            "Why are you leaving?",
            "The interesting problem had been solved. In practice the next two years there would \
             have been maintenance, and I would rather build the next thing.",
        ),
        (
            VoiceCategory::Experience,
            "Have you run this in production?",
            "Yes, for about two years. The trade-off we lived with was a slower deploy in \
             exchange for a rollback that always worked, and I would take that again.",
        ),
        (
            VoiceCategory::Coding,
            "How would you write the rate limiter?",
            "A token bucket per user, held in a shared store so it survives a restart. In \
             practice the awkward part is the clock, not the algorithm.",
        ),
    ]
}

/// A store on disk holding a full set of spoken samples, already derived.
fn trained_store() -> (tempfile::TempDir, VoiceStore, VoiceConfig) {
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = VoiceStore::open(temporary.path().join("voice"));
    let config = VoiceConfig::default();

    for (category, question, answer) in spoken_answers() {
        store
            .add_sample(
                voice::sample(
                    category,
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

fn reviewed_pair(category: &str, question: &str, answer: &str) -> ReviewedPair {
    captured_pair(CaptureKind::Interview, category, question, answer)
}

/// One captured pair, already filed.
///
/// Built through the production constructor rather than field by field, so
/// every derived property these tests read — who spoke it, whether it may
/// teach voice, what it would weigh — is the one the capture path computes.
fn captured_pair(kind: CaptureKind, category: &str, question: &str, answer: &str) -> ReviewedPair {
    let mut pair = ReviewedPair::from_capture(
        PairCapture {
            revision: 1,
            id: format!("tq_{}", question.len()),
            question: question.to_owned(),
            answer: answer.to_owned(),
            category: category.to_owned(),
            tags: Vec::new(),
            asked_by: None,
            started_at_ms: 0,
            ended_at_ms: 0,
            confidence: 0.9,
            confidence_breakdown: None,
            close_reason: CloseReason::Settled,
            transcript: Vec::new(),
            mode: TrainingMode::Live,
            capture_kind: kind,
            speaker: Speaker::Candidate,
            speaker_confidence: 1.0,
            interrupted: false,
            analysis: None,
        },
        &TrainingConfig::default(),
    );
    // These tests are about what a *saved* pair teaches.
    pair.status = PairStatus::Saved;
    pair.review_status = ReviewStatus::Approved;
    pair
}

// ---------------------------------------------------------------------------
// Acceptance criterion 1: a profile can be built from candidate-authored
// samples.
// ---------------------------------------------------------------------------

#[test]
fn a_profile_is_built_from_the_candidates_own_answers() {
    let (_temporary, store, config) = trained_store();
    let profile = store.profile();

    profile.validate().expect("a derived profile must be valid");
    assert_eq!(profile.approved_sample_count, spoken_answers().len());
    assert!(
        profile.confidence > 0.0,
        "a profile derived from eight real answers must believe something"
    );
    // Derived rather than defaulted: these are measurements of the text above.
    assert!(
        profile.directness >= 0.6,
        "these answers all lead with the answer; directness was {}",
        profile.directness
    );
    assert!(
        profile
            .preferred_phrases
            .iter()
            .any(|phrase| phrase == "in practice"),
        "the phrase this person actually reaches for must be learned: {:?}",
        profile.preferred_phrases
    );
    assert!(
        profile
            .explanation_patterns
            .iter()
            .any(|pattern| pattern.contains("stops after")),
        "the profile must know how long an answer runs: {:?}",
        profile.explanation_patterns
    );
    assert!(
        store.summary(&config, &ReadinessConfig::default()).ready,
        "{profile:?}"
    );
}

// ---------------------------------------------------------------------------
// Acceptance criteria 2, 3, 4, 5: where samples may come from.
// ---------------------------------------------------------------------------

#[test]
fn a_live_training_answer_becomes_a_spoken_sample() {
    // Criterion 2. The microphone channel is the whole basis on which live
    // training attributes anything, so a live pair is recorded speech.
    let pair = reviewed_pair(
        "System Design",
        "How would you shard this?",
        "By tenant, because the queries never cross a tenant boundary and the hot tenants can \
         then be moved on their own.",
    );

    let sample = voice_sample_for(
        &pair,
        TrainingMode::Live,
        ReviewStatus::Approved,
        &VoiceConfig::default(),
    )
    .expect("a saved live pair teaches voice");

    assert_eq!(sample.source, VoiceSampleSource::SpokenTraining);
    assert_eq!(sample.category, VoiceCategory::SystemDesign);
    assert!(sample.approved);
}

#[test]
fn a_harvested_exchange_is_trusted_less_than_recorded_speech() {
    // Criterion 3. Harvesting reads one audio channel and works out who was
    // speaking from the words, which is a judgement rather than a measurement.
    let pair = reviewed_pair(
        "Leadership",
        "How did you handle the disagreement?",
        "I asked what they were optimising for, and it turned out we disagreed about the \
         deadline rather than about the design.",
    );

    let sample = voice_sample_for(
        &pair,
        TrainingMode::Transcript,
        ReviewStatus::Approved,
        &VoiceConfig::default(),
    )
    .expect("a saved harvested pair teaches voice");

    assert_eq!(sample.source, VoiceSampleSource::HarvestedInterview);
    assert!(
        sample.source.weight() < VoiceSampleSource::SpokenTraining.weight(),
        "a model's reading of a transcript must weigh less than the microphone"
    );
}

#[test]
fn a_calibration_teaches_style_and_never_the_candidates_history() {
    // Design decision D2 and acceptance criterion 3, from the voice side. Both
    // calibrations produce a sample — that is what they are for — and both are
    // trusted less than an answer given in an interview, because in one the
    // words are not the candidate's and in the other the subject is not.
    for (kind, expected) in [
        (
            CaptureKind::ReadingCalibration,
            VoiceSampleSource::ReadingCalibration,
        ),
        (
            CaptureKind::ParaphraseCalibration,
            VoiceSampleSource::ParaphraseCalibration,
        ),
    ] {
        let pair = captured_pair(
            kind,
            "General",
            "Read this aloud in your normal speaking voice.",
            "The service was split in two so the reporting queries stopped competing with the \
             writes, which is what had been falling over.",
        );

        assert!(
            !pair.evidence_eligible,
            "{kind} must never become candidate evidence"
        );
        assert!(pair.voice_eligible, "{kind} must still teach voice");

        let sample = voice_sample_for(
            &pair,
            TrainingMode::Live,
            ReviewStatus::Approved,
            &VoiceConfig::default(),
        )
        .expect("a calibration teaches style");

        assert_eq!(sample.source, expected);
        assert!(
            sample.source.weight() < VoiceSampleSource::SpokenTraining.weight(),
            "a calibration must weigh less than a real interview answer"
        );
        assert!(
            sample.source.weight() > VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer.weight(),
            "and more than something this application wrote"
        );
    }

    assert!(
        VoiceSampleSource::ParaphraseCalibration.weight()
            > VoiceSampleSource::ReadingCalibration.weight(),
        "the candidate's own words outrank a script they were handed"
    );
}

#[test]
fn a_calibration_capture_actually_reaches_the_voice_store() {
    // The other half of the same rule, through the real store rather than
    // through `voice_sample_for` alone. Phase 2 is the first time a calibration
    // can be *kept*: `learn_voice` runs only inside a save, and the evidence
    // save refuses this capture kind — so before the voice-only destination
    // existed, a calibration session captured five passages and taught nothing.
    for (kind, expected) in [
        (
            CaptureKind::ReadingCalibration,
            VoiceSampleSource::ReadingCalibration,
        ),
        (
            CaptureKind::ParaphraseCalibration,
            VoiceSampleSource::ParaphraseCalibration,
        ),
    ] {
        let temporary = tempfile::tempdir().expect("temp dir");
        let store = VoiceStore::open(temporary.path());
        let config = VoiceConfig::default();

        let pair = captured_pair(
            kind,
            "General",
            "A reliable system is not only one that works under normal conditions.",
            "A reliable system is not only one that works under normal conditions. It should \
             also fail predictably, expose useful signals, and recover without creating a \
             second problem.",
        );
        let sample = voice_sample_for(&pair, kind_mode(kind), ReviewStatus::Approved, &config)
            .expect("a calibration is worth keeping as style");

        assert!(
            store
                .add_sample(sample, &config)
                .expect("the store admits the candidate's own speech"),
            "{kind} must reach the profile"
        );

        let profile = store.profile();
        assert_eq!(profile.examples.len(), 1, "{kind}");
        let kept = &profile.examples[0];
        assert_eq!(kept.source, expected, "{kind} keeps its own provenance");
        assert!(
            (kept.source.weight() - expected.weight()).abs() < f32::EPSILON,
            "and the weight that provenance carries"
        );
        assert!(
            kept.source.weight() < VoiceSampleSource::SpokenTraining.weight(),
            "below an answer they gave in an interview"
        );
        assert!(kept.approved, "their own speech arrives approved");

        // And it is still not evidence, at the far end of the journey.
        assert!(!pair.evidence_eligible, "{kind}");
    }
}

#[test]
fn a_calibrations_timings_reach_the_profile_and_an_older_profile_still_loads() {
    // Pace is folded in additively: `profile.json` written before this field
    // existed has no pace, and the store must read it rather than refuse it —
    // a newer version is refused by design, and an upgrade must not trigger
    // that.
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = VoiceStore::open(temporary.path());
    let config = VoiceConfig::default();

    assert!(
        store
            .summary(&config, &ReadinessConfig::default())
            .pace
            .is_none(),
        "nothing is claimed about pace until something has been measured"
    );

    store
        .record_pace(SpeechPace {
            words_per_minute: 150.0,
            pause_frequency_per_minute: 4.0,
            mean_pause_ms: 600,
            typical_answer_ms: 42_000,
            turn_taking_delay_ms: 900,
            samples: 1,
        })
        .expect("a measurement");
    store
        .record_pace(SpeechPace {
            words_per_minute: 130.0,
            pause_frequency_per_minute: 6.0,
            mean_pause_ms: 800,
            typical_answer_ms: 38_000,
            turn_taking_delay_ms: 1_100,
            samples: 1,
        })
        .expect("another");

    let pace = store
        .summary(&config, &ReadinessConfig::default())
        .pace
        .expect("measured twice");
    assert_eq!(pace.samples, 2);
    assert!(
        (pace.words_per_minute - 140.0).abs() < 0.01,
        "the average of what was measured, not the last of it: {}",
        pace.words_per_minute
    );

    // It survives a rebuild, which derives everything else from the examples.
    store
        .add_sample(
            voice::sample(
                VoiceCategory::General,
                "How do you keep a service reliable?",
                "I want to understand the failure modes first, because that decides the \
                 architecture and the alerting rather than the other way round.",
                VoiceSampleSource::ReadingCalibration,
                0.9,
            ),
            &config,
        )
        .expect("admitted");
    store.rebuild(&config).expect("derived");
    assert_eq!(
        store
            .summary(&config, &ReadinessConfig::default())
            .pace
            .map(|pace| pace.samples),
        Some(2),
        "a rebuild derives style from the examples and must not forget the timings"
    );

    // A profile written before pace existed: the field is simply absent.
    let older = serde_json::to_string(&CandidateVoiceProfile::default()).expect("json");
    let older: serde_json::Value = serde_json::from_str(&older).expect("value");
    let mut older = older.as_object().expect("an object").clone();
    older.remove("pace");
    std::fs::write(store.path(), serde_json::to_string(&older).expect("json")).expect("written");

    let reopened = VoiceStore::open(temporary.path());
    assert!(
        reopened
            .summary(&config, &ReadinessConfig::default())
            .pace
            .is_none(),
        "an older profile has no pace, and that is not a reason to refuse it"
    );
    assert_eq!(
        reopened.profile().version,
        sb_interviewer_lib::voice::PROFILE_VERSION,
        "and the stored version did not have to move for the field to be added"
    );
}

/// The mode a capture of this kind was made in.
fn kind_mode(kind: CaptureKind) -> TrainingMode {
    match kind {
        CaptureKind::ReadingCalibration => TrainingMode::ReadingCalibration,
        CaptureKind::ParaphraseCalibration => TrainingMode::ParaphraseCalibration,
        _ => TrainingMode::Live,
    }
}

#[test]
fn an_answer_the_interviewer_gave_never_teaches_the_candidates_voice() {
    // The rule that makes harvesting safe at all. An interviewer explaining
    // their own question is not the candidate's knowledge and is not the
    // candidate's voice, and neither the vault nor the profile may take it.
    let mut pair = reviewed_pair(
        "System Design",
        "How does consistent hashing work?",
        "So the way it works is that each node owns an arc of the ring, and adding one only \
         moves the keys in that arc.",
    );
    pair.answered_by_candidate = false;

    for mode in [TrainingMode::Live, TrainingMode::Transcript] {
        assert!(
            voice_sample_for(&pair, mode, ReviewStatus::Approved, &VoiceConfig::default())
                .is_none(),
            "{mode:?} must refuse an answer the interviewer gave"
        );
    }
}

#[test]
fn an_edited_answer_is_attributed_to_the_person_who_edited_it() {
    // Section 10.3. If the candidate rewrote it, the final wording is theirs
    // regardless of where the draft came from.
    let pair = reviewed_pair(
        "Career",
        "Why are you leaving?",
        "The interesting problem had been solved, and the next two years there would have been \
         maintenance.",
    );

    let sample = voice_sample_for(
        &pair,
        TrainingMode::Transcript,
        ReviewStatus::Edited,
        &VoiceConfig::default(),
    )
    .expect("an edited pair teaches voice");

    assert_eq!(sample.source, VoiceSampleSource::UserEditedAnswer);
}

#[test]
fn a_generated_answer_is_never_added_automatically() {
    // Criterion 4, and the defence against the feedback loop in section 11.
    // There is exactly one way for generated text to reach the profile, and it
    // has a person's finger on it.
    let (_temporary, store, config) = trained_store();
    let before = store.profile().examples.len();

    let unapproved = VoiceExample {
        approved: false,
        ..voice::sample(
            VoiceCategory::General,
            "How do you scale reads?",
            "Read replicas behind a connection pool, with the pool sized to the slowest replica \
             rather than the fastest.",
            VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer,
            1.0,
        )
    };

    let refusal = store
        .add_sample(unapproved, &config)
        .expect_err("generated text must not be admissible on its own");
    assert!(refusal
        .to_string()
        .contains("never becomes one automatically"));
    assert_eq!(store.profile().examples.len(), before);

    // Nothing on the training path can produce the generated source either.
    for status in [
        ReviewStatus::Automatic,
        ReviewStatus::Approved,
        ReviewStatus::Edited,
    ] {
        for mode in [TrainingMode::Live, TrainingMode::Transcript] {
            let sample = voice_sample_for(
                &reviewed_pair(
                    "General",
                    "How do you scale reads?",
                    "Read replicas behind a pool sized to the slowest replica rather than the \
                     fastest one.",
                ),
                mode,
                status,
                &config,
            )
            .expect("candidate material");
            assert!(
                sample.source.is_candidate_authored(),
                "{status:?}/{mode:?} produced {}",
                sample.source
            );
        }
    }
}

#[test]
fn an_explicitly_approved_generated_answer_is_kept_under_the_weaker_source() {
    // Criterion 5, the other half: approval is possible, and it is labelled.
    let (_temporary, store, config) = trained_store();

    store
        .add_sample(
            voice::sample(
                VoiceCategory::General,
                "How do you scale reads?",
                "Read replicas behind a connection pool, sized to the slowest replica rather \
                 than the fastest.",
                VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer,
                1.0,
            ),
            &config,
        )
        .expect("an approved generated answer is admissible");

    let stored = store
        .examples()
        .into_iter()
        .find(|example| example.source == VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer)
        .expect("stored");

    assert!(stored.approved);
    assert!((stored.source.weight() - 0.60).abs() < f32::EPSILON);
}

#[test]
fn a_sample_the_candidate_rejects_stops_shaping_answers() {
    // Criterion 5. Approving is only half a control; rejecting has to work, and
    // has to be visible afterwards rather than silently vanishing.
    let (_temporary, store, config) = trained_store();
    let target = store
        .examples()
        .into_iter()
        .find(|example| example.category == VoiceCategory::Behavioral)
        .expect("a behavioural sample");

    store
        .set_approved(&target.id, false, &config)
        .expect("rejected");

    let selected = examples::select(
        &store.profile(),
        VoiceCategory::Behavioral,
        3,
        config.min_example_words,
        config.max_example_chars,
    );
    assert!(
        selected
            .iter()
            .all(|example| !example.answer.contains("what they were optimising for")),
        "a rejected sample must not reach a prompt: {selected:?}"
    );
    assert!(
        store
            .examples()
            .iter()
            .any(|example| example.id == target.id),
        "a rejected sample stays visible so somebody can see what they turned down"
    );
}

// ---------------------------------------------------------------------------
// Acceptance criterion 6: the package carries voice separately from evidence.
// ---------------------------------------------------------------------------

#[test]
fn voice_is_not_an_evidence_source() {
    // Criterion 6 and the closing invariant, checked structurally rather than
    // by reading the prompt. If a `Voice` variant is ever added to
    // `EvidenceSource`, this fails — which is the point.
    for source in EvidenceSource::RENDER_ORDER {
        let name = format!("{source:?}").to_lowercase();
        assert!(
            !name.contains("voice"),
            "voice must never become an evidence source; found {source:?}"
        );
    }
}

#[test]
fn the_package_carries_voice_beside_the_evidence_rather_than_among_it() {
    let (_temporary, store, config) = trained_store();
    let context = store
        .context_for(VoiceCategory::Tradeoff, &with_voice(&config))
        .expect("a trained profile renders");

    let package = ContextBuilder::new(
        "Kafka or RabbitMQ for this workflow?",
        AnswerMode::ModelOnly,
        2_000,
    )
    .with_voice(Some(context))
    .build();

    assert!(package.voice.is_some());
    assert!(
        package.evidence.is_empty(),
        "voice must not become a piece of evidence"
    );
    // And it does not license a personal claim.
    assert!(!package.has_personal_evidence());
    assert!(package.render().contains("NO CANDIDATE EVIDENCE"));
}

#[test]
fn a_voice_only_request_is_still_declared_to_the_inspector() {
    // Section 22: voice data goes out under the same outbound disclosure as
    // everything else, because these are the candidate's own sentences.
    let (_temporary, store, config) = trained_store();
    let package = ContextBuilder::new("Kafka or RabbitMQ?", AnswerMode::ModelOnly, 2_000)
        .with_voice(store.context_for(VoiceCategory::Tradeoff, &with_voice(&config)))
        .build();

    let provenance = package.provenance();

    assert!(provenance.voice_examples > 0);
    assert!(provenance.voice_profile);
    assert!(provenance.carries_local_context());
    assert!(
        provenance.vault_chunks.is_empty(),
        "style examples must not be reported as vault evidence"
    );
}

// ---------------------------------------------------------------------------
// Acceptance criteria 8 and 9: category-relevant examples, labelled as style.
// ---------------------------------------------------------------------------

#[test]
fn the_examples_a_question_gets_match_the_kind_of_question_it_is() {
    // Criterion 8, on the specification's own two examples.
    let (_temporary, store, config) = trained_store();
    let config = with_voice(&config);

    let behavioural = examples::classify_question(
        "Tell me about a disagreement with an architect",
        Intent::Behavioral,
        AnswerMode::Hybrid,
        &[],
    );
    assert_eq!(behavioural, VoiceCategory::Leadership);

    let technical = examples::classify_question(
        "Kafka or RabbitMQ for this workflow?",
        Intent::Question,
        AnswerMode::ModelOnly,
        &[],
    );
    assert_eq!(technical, VoiceCategory::Tradeoff);

    let leadership_prompt = store
        .context_for(behavioural, &config)
        .expect("renders")
        .examples;
    let tradeoff_prompt = store
        .context_for(technical, &config)
        .expect("renders")
        .examples;

    assert_eq!(leadership_prompt[0].category, VoiceCategory::Leadership);
    assert_eq!(tradeoff_prompt[0].category, VoiceCategory::Tradeoff);
    assert_ne!(
        leadership_prompt, tradeoff_prompt,
        "two different kinds of question must not get the same style examples"
    );
}

#[test]
fn the_selection_respects_the_configured_cap() {
    // Criterion 13's "sample selection respects configured cap", and the reason
    // it is a hard cap: examples are the expensive part of the voice section.
    let (_temporary, store, _) = trained_store();

    for cap in [0usize, 1, 2, 3] {
        let config = VoiceConfig {
            max_prompt_examples: cap,
            answer_voice: Some(AnswerVoice::MyVoice),
            ..VoiceConfig::default()
        };
        let selected = store
            .context_for(VoiceCategory::Tradeoff, &config)
            .map(|context| context.examples.len())
            .unwrap_or_default();
        assert!(selected <= cap, "cap {cap} produced {selected} examples");
    }
}

#[test]
fn the_rendered_section_says_it_is_style_and_nothing_else() {
    // Criterion 9. This wording is load-bearing: without it a model reading a
    // block of the candidate's sentences treats them as true of the candidate.
    let (_temporary, store, config) = trained_store();
    let package = ContextBuilder::new("Kafka or RabbitMQ?", AnswerMode::ModelOnly, 2_000)
        .with_voice(store.context_for(VoiceCategory::Tradeoff, &with_voice(&config)))
        .build();
    let rendered = package.render();

    assert!(rendered.contains(voice::VOICE_HEADING));
    assert!(rendered.contains("STYLE ONLY"));
    assert!(rendered.contains("NOT evidence of the candidate's history"));
    assert!(rendered.contains("the grounding rules win"));
    // And it arrives after the evidence, so nothing above it can be read as
    // qualified by it.
    let voice_at = rendered.find(voice::VOICE_HEADING).expect("heading");
    let evidence_at = rendered.find("NO CANDIDATE EVIDENCE").expect("warning");
    assert!(voice_at > evidence_at);
}

// ---------------------------------------------------------------------------
// Acceptance criterion 12: the candidate can turn this off.
// ---------------------------------------------------------------------------

#[test]
fn the_neutral_voice_produces_the_prompt_this_application_had_before() {
    // Criterion 12, and the safety property behind shipping this switched on:
    // an interview answered in the neutral voice is byte-for-byte the interview
    // this application gave before the voice subsystem existed.
    let (_temporary, store, config) = trained_store();
    let neutral = VoiceConfig {
        answer_voice: Some(AnswerVoice::Neutral),
        ..config
    };

    let with_neutral = ContextBuilder::new("Kafka or RabbitMQ?", AnswerMode::ModelOnly, 2_000)
        .with_voice(store.context_for(VoiceCategory::Tradeoff, &neutral))
        .build();
    let without_voice_at_all =
        ContextBuilder::new("Kafka or RabbitMQ?", AnswerMode::ModelOnly, 2_000).build();

    assert!(with_neutral.voice.is_none());
    assert_eq!(with_neutral.render(), without_voice_at_all.render());
}

#[test]
fn disabling_the_feature_silences_every_selection() {
    let (_temporary, store, _) = trained_store();
    let off = VoiceConfig {
        enabled: false,
        ..VoiceConfig::default()
    };

    for voice in AnswerVoice::ALL {
        let config = VoiceConfig {
            answer_voice: Some(*voice),
            ..off.clone()
        };
        assert!(
            store
                .context_for(VoiceCategory::Tradeoff, &config)
                .is_none(),
            "{voice} must be silent when the feature is switched off"
        );
    }
}

#[test]
fn resetting_deletes_the_profile_and_the_samples_from_disk() {
    // Criterion 12's second half, and section 22: "off" and "gone" are
    // different promises, and reset has to keep the second one.
    let (temporary, store, config) = trained_store();
    let path = store.path();
    assert!(path.exists());

    store.reset().expect("reset");

    assert!(!path.exists(), "the file itself must be gone, not emptied");
    assert!(store.profile().examples.is_empty());
    assert_eq!(
        store
            .summary(&config, &ReadinessConfig::default())
            .approved_sample_count,
        0
    );
    assert!(store
        .context_for(VoiceCategory::Tradeoff, &with_voice(&config))
        .is_none_or(|context| context.examples.is_empty()));
    drop(temporary);
}

// ---------------------------------------------------------------------------
// Persistence.
// ---------------------------------------------------------------------------

#[test]
fn a_profile_survives_a_restart_and_a_corrupt_one_does_not_stop_the_launch() {
    let temporary = tempfile::tempdir().expect("temp dir");
    let directory = temporary.path().join("voice");
    let config = VoiceConfig::default();

    {
        let store = VoiceStore::open(&directory);
        for (category, question, answer) in spoken_answers() {
            store
                .add_sample(
                    voice::sample(
                        category,
                        question,
                        answer,
                        VoiceSampleSource::SpokenTraining,
                        0.92,
                    ),
                    &config,
                )
                .expect("admissible");
        }
        store.rebuild(&config).expect("derived");
    }

    let reopened = VoiceStore::open(&directory);
    assert_eq!(
        reopened.profile().examples.len(),
        spoken_answers().len(),
        "a profile must survive a restart"
    );

    // And an unreadable one is moved aside rather than failing the launch: a
    // voice profile is not worth refusing to start over.
    std::fs::write(directory.join("profile.json"), "{ truncated").expect("write");
    let after_damage = VoiceStore::open(&directory);
    assert_eq!(after_damage.profile(), CandidateVoiceProfile::default());
    assert!(directory.join("profile.json.unreadable").exists());
}

#[test]
fn a_profile_moves_between_machines_intact() {
    // Section 21 asks the store to support export and import; this is what that
    // is actually for.
    let (_temporary, store, config) = trained_store();
    let exported = store.export().expect("exported");

    let elsewhere = tempfile::tempdir().expect("temp dir");
    let other = VoiceStore::open(elsewhere.path().join("voice"));
    other.import(&exported, &config).expect("imported");

    assert_eq!(
        other.profile().examples.len(),
        store.profile().examples.len()
    );
    assert_eq!(other.profile().tone, store.profile().tone);
    // Derived again on arrival, by this build's extractor rather than by
    // whatever wrote the file.
    assert!(other.profile().confidence > 0.0);
}

#[test]
fn a_stored_profile_this_build_cannot_read_is_refused_rather_than_guessed_at() {
    let temporary = tempfile::tempdir().expect("temp dir");
    let directory = temporary.path().join("voice");
    std::fs::create_dir_all(&directory).expect("dir");

    let future = CandidateVoiceProfile {
        version: voice::PROFILE_VERSION + 1,
        ..CandidateVoiceProfile::default()
    };
    std::fs::write(
        directory.join("profile.json"),
        serde_json::to_string(&future).expect("json"),
    )
    .expect("write");

    assert_eq!(
        VoiceStore::open(&directory).profile().version,
        voice::PROFILE_VERSION
    );
}

#[test]
fn an_invalid_range_is_refused_by_the_parser() {
    // Criterion 13's "profile parser rejects invalid versions/ranges".
    let broken = CandidateVoiceProfile {
        preferred_sentence_words: voice::RangePreference::new(30, 4, 9),
        ..CandidateVoiceProfile::default()
    };
    assert!(broken.validate().is_err());

    let impossible = CandidateVoiceProfile {
        formality: 2.5,
        ..CandidateVoiceProfile::default()
    };
    assert!(impossible.validate().is_err());
}

// ---------------------------------------------------------------------------
// Acceptance criterion 7 and section 23.5: the live path stays one model call.
// ---------------------------------------------------------------------------

#[test]
fn building_the_voice_section_costs_no_model_call_and_no_measurable_time() {
    // Section 17 forbids a second generation pass and section 23.5 asks for the
    // style layer to be negligible against network latency. Both are properties
    // of this being a synchronous local function, so that is what is measured:
    // a thousand selections, against a single provider round trip which is tens
    // of milliseconds at its very best.
    let (_temporary, store, config) = trained_store();
    let config = with_voice(&config);

    let began = Instant::now();
    for _ in 0..1_000 {
        let context = store
            .context_for(VoiceCategory::Tradeoff, &config)
            .expect("renders");
        std::hint::black_box(renderer::render(&context));
    }
    let elapsed = began.elapsed();

    assert!(
        elapsed.as_millis() < 1_000,
        "a thousand voice sections took {elapsed:?}; this runs on the critical path of every \
         answer and must not be visible next to a model round trip"
    );
}

// ---------------------------------------------------------------------------
// Style: the prompt says what was measured.
// ---------------------------------------------------------------------------

#[test]
fn the_prompt_carries_the_measured_length_directness_and_avoided_phrases() {
    // Section 23.3, deliberately checked against the *profile's own* numbers
    // rather than against fixed strings: the assertion is that what was
    // measured is what is asked for, not that a particular sentence exists.
    let (_temporary, store, config) = trained_store();
    let profile = store.profile();
    let rendered = renderer::render(
        &store
            .context_for(VoiceCategory::Tradeoff, &with_voice(&config))
            .expect("renders"),
    );

    assert!(
        rendered.contains(&format!(
            "usually {}–{} sentences",
            profile.preferred_answer_sentences.min, profile.preferred_answer_sentences.max
        )),
        "the rendered length must be the measured length:\n{rendered}"
    );
    assert!(rendered.contains("leads with the answer"));
    assert!(
        rendered.contains("never sounds like them"),
        "the avoided phrases must reach the prompt:\n{rendered}"
    );
    assert!(
        rendered.contains("certainly"),
        "a model tell must be named as something to avoid:\n{rendered}"
    );
}

#[test]
fn an_explicit_answer_length_outranks_the_measured_one() {
    // Section 18: where voice style and an explicit user setting disagree, the
    // setting wins. This is the one place they can, and it is the difference
    // between a profile that describes somebody and a profile that constrains
    // them — a fortnight of three-sentence answers must not mean they can never
    // ask for a longer one.
    let (_temporary, store, config) = trained_store();
    let measured = store.profile().preferred_answer_sentences;

    let detailed = VoiceConfig {
        answer_length: sb_interviewer_lib::voice::AnswerLength::Detailed,
        ..with_voice(&config)
    };
    let rendered = renderer::render(
        &store
            .context_for(VoiceCategory::Tradeoff, &detailed)
            .expect("renders"),
    );

    assert!(rendered.contains("usually 4–7 sentences"), "{rendered}");
    assert!(
        !rendered.contains(&format!(
            "usually {}–{} sentences",
            measured.min, measured.max
        )),
        "the measured length must not also be asked for:
{rendered}"
    );

    // And the default overrules nothing, so what was measured is what is asked
    // for until somebody says otherwise.
    let default_rendered = renderer::render(
        &store
            .context_for(VoiceCategory::Tradeoff, &with_voice(&config))
            .expect("renders"),
    );
    assert!(default_rendered.contains(&format!(
        "usually {}–{} sentences",
        measured.min, measured.max
    )));
}

#[test]
fn a_preset_voice_ignores_the_learned_profile_entirely() {
    // Section 19's other two options. Somebody told to keep a register flat in
    // an assessment must be able to, without deleting the profile they spent
    // weeks building.
    let (_temporary, store, config) = trained_store();

    for (voice, marker) in [
        (AnswerVoice::ExecutiveConcise, "then stop"),
        (AnswerVoice::TechnicalDetailed, "failure mode"),
    ] {
        let selected = VoiceConfig {
            answer_voice: Some(voice),
            ..config.clone()
        };
        let context = store
            .context_for(VoiceCategory::Tradeoff, &selected)
            .expect("a preset always renders");

        assert!(context.examples.is_empty(), "{voice} must use no examples");
        assert!(context.summary.contains(marker), "{voice}: {context:?}");
    }

    // The profile is untouched by having been bypassed.
    assert_eq!(store.profile().examples.len(), spoken_answers().len());
}

#[test]
fn my_voice_becomes_the_default_only_once_it_has_been_earned() {
    // Section 19: My Voice is offered as the default after a threshold, and
    // Neutral before it — which is the behaviour this application already had.
    let temporary = tempfile::tempdir().expect("temp dir");
    let store = VoiceStore::open(temporary.path().join("voice"));
    let config = VoiceConfig::default();

    assert_eq!(store.default_answer_voice(&config), AnswerVoice::Neutral);

    for (category, question, answer) in spoken_answers() {
        store
            .add_sample(
                voice::sample(
                    category,
                    question,
                    answer,
                    VoiceSampleSource::SpokenTraining,
                    0.92,
                ),
                &config,
            )
            .expect("admissible");
    }
    store.rebuild(&config).expect("derived");

    assert_eq!(store.default_answer_voice(&config), AnswerVoice::MyVoice);
}

#[test]
fn the_admission_rules_are_one_function_rather_than_four_call_sites() {
    // Section 11's rules, checked where they are enforced. A fifth caller added
    // later cannot bypass them, because there is only one door.
    let config = VoiceConfig::default();
    let good = voice::sample(
        VoiceCategory::General,
        "How do you scale reads?",
        "Read replicas behind a connection pool sized to the slowest replica rather than the \
         fastest one.",
        VoiceSampleSource::SpokenTraining,
        0.9,
    );
    store::admit(&good, &config).expect("a real answer is admissible");

    let empty = VoiceExample {
        answer: "   ".to_owned(),
        ..good.clone()
    };
    assert!(store::admit(&empty, &config).is_err());

    let short = VoiceExample {
        answer: "Yes.".to_owned(),
        ..good.clone()
    };
    assert!(store::admit(&short, &config).is_err());

    let uncertain = VoiceExample {
        source: VoiceSampleSource::HarvestedInterview,
        confidence: 0.4,
        ..good.clone()
    };
    assert!(store::admit(&uncertain, &config).is_err());

    let unapproved = VoiceExample {
        source: VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer,
        approved: false,
        ..good
    };
    assert!(store::admit(&unapproved, &config).is_err());
}

/// The configuration with My Voice explicitly chosen.
///
/// Explicit rather than relying on the threshold, so a test asserting what the
/// section contains does not silently become a test of whether the fixture
/// cleared the confidence floor.
fn with_voice(config: &VoiceConfig) -> VoiceConfig {
    VoiceConfig {
        answer_voice: Some(AnswerVoice::MyVoice),
        ..config.clone()
    }
}
