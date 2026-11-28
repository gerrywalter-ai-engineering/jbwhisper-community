use sb_interviewer_lib::audio::AudioSource;
use sb_interviewer_lib::config::TrainingConfig;
use sb_interviewer_lib::conversation::{QuestionRoutingDecision, QuestionRoutingPolicy};
use sb_interviewer_lib::speaker::{
    AttributionMethod, AttributionRevision, SpeakerAttribution, SpeakerId, SpeakerRole,
};
use sb_interviewer_lib::training::{PairCandidate, Pairing, QuestionReading};

fn speaker(role: SpeakerRole, source: AudioSource, confidence: f32) -> SpeakerAttribution {
    SpeakerAttribution {
        speaker_id: SpeakerId::new(format!("speaker_{role}")),
        display_name: None,
        role,
        source,
        acoustic_confidence: 0.90,
        role_confidence: confidence,
        method: AttributionMethod::SessionCluster,
        revision: AttributionRevision::new(1),
    }
}

fn question() -> QuestionReading<'static> {
    QuestionReading {
        question_revision: 1,
        question: Some("How did you isolate the production latency regression?"),
        complete: true,
        confidence: 0.92,
        asked_by: Some("Tom"),
        at_ms: 1_000,
    }
}

fn close_pair(pairing: &mut Pairing, config: &TrainingConfig) -> PairCandidate {
    pairing
        .tick(config, 20_000)
        .expect("candidate answer should close")
}

#[test]
fn interviewer_roles_route_from_any_source_but_candidate_host_and_unknown_do_not() {
    let policy = QuestionRoutingPolicy::new(AudioSource::System, 0.70);

    assert_eq!(
        policy.decide(
            AudioSource::Microphone,
            Some(&speaker(
                SpeakerRole::Interviewer,
                AudioSource::Microphone,
                0.90
            )),
        ),
        QuestionRoutingDecision {
            should_evaluate: true,
            source_only_fallback: false,
        }
    );

    for role in [
        SpeakerRole::Candidate,
        SpeakerRole::Host,
        SpeakerRole::Unknown,
    ] {
        assert!(
            !policy
                .decide(
                    AudioSource::System,
                    Some(&speaker(role, AudioSource::System, 0.90))
                )
                .should_evaluate,
            "{role} must not trigger live answers"
        );
    }

    assert!(
        !policy
            .decide(
                AudioSource::System,
                Some(&speaker(
                    SpeakerRole::Interviewer,
                    AudioSource::System,
                    0.40
                )),
            )
            .should_evaluate,
        "low-confidence interviewer attribution needs review before routing"
    );
}

#[test]
fn source_only_fallback_is_retained_for_legacy_unattributed_transcripts() {
    let policy = QuestionRoutingPolicy::new(AudioSource::System, 0.70);

    assert!(policy.decide(AudioSource::System, None).should_evaluate);
    assert!(
        policy
            .decide(AudioSource::System, None)
            .source_only_fallback
    );
    assert!(!policy.decide(AudioSource::Microphone, None).should_evaluate);
}

#[test]
fn practice_mode_is_the_only_candidate_routing_exception() {
    let policy = QuestionRoutingPolicy::new(AudioSource::Microphone, 0.70);
    let candidate = speaker(SpeakerRole::Candidate, AudioSource::Microphone, 0.90);

    assert!(
        !policy
            .decide(AudioSource::Microphone, Some(&candidate))
            .should_evaluate
    );
    assert!(
        policy
            .for_practice()
            .decide(AudioSource::Microphone, Some(&candidate))
            .should_evaluate
    );
}

#[test]
fn low_confidence_candidate_answer_requires_review_before_training_save() {
    let config = TrainingConfig {
        auto_save_confidence: 0.50,
        min_answer_words: 4,
        ..TrainingConfig::default()
    };
    let mut pairing = Pairing::new();
    pairing.observe_question(&config, question());
    pairing.observe_attributed_segment(
        AudioSource::Microphone,
        Some(&speaker(
            SpeakerRole::Candidate,
            AudioSource::Microphone,
            0.45,
        )),
        "I compared retrieval and generation spans before changing the index.",
        2_000,
    );

    let pair = close_pair(&mut pairing, &config);

    assert!(pair.requires_review);
    assert!(pair
        .review_reasons
        .iter()
        .any(|reason| reason == "low_role_confidence"));
    assert!(!pair.may_save_automatically(&config));
}

#[test]
fn unresolved_overlap_blocks_automatic_training_save() {
    let config = TrainingConfig {
        auto_save_confidence: 0.50,
        min_answer_words: 4,
        ..TrainingConfig::default()
    };
    let mut pairing = Pairing::new();
    pairing.observe_question(&config, question());
    pairing.observe_attributed_segment_with_overlap(
        AudioSource::Microphone,
        Some(&speaker(
            SpeakerRole::Candidate,
            AudioSource::Microphone,
            0.90,
        )),
        true,
        "The trace separated retrieval time from generation time in each request.",
        2_000,
    );

    let pair = close_pair(&mut pairing, &config);

    assert!(pair.requires_review);
    assert!(pair
        .review_reasons
        .iter()
        .any(|reason| reason == "unresolved_overlap"));
    assert!(!pair.may_save_automatically(&config));
}

#[test]
fn host_interviewer_and_unknown_text_stay_out_of_candidate_answer() {
    let config = TrainingConfig {
        min_answer_words: 1,
        ..TrainingConfig::default()
    };
    let mut pairing = Pairing::new();
    pairing.observe_question(&config, question());
    pairing.observe_attributed_segment(
        AudioSource::Microphone,
        Some(&speaker(SpeakerRole::Host, AudioSource::Microphone, 0.90)),
        "Please move to the next section.",
        2_000,
    );
    pairing.observe_attributed_segment(
        AudioSource::System,
        Some(&speaker(
            SpeakerRole::Interviewer,
            AudioSource::System,
            0.90,
        )),
        "Let me clarify the question.",
        3_000,
    );
    pairing.observe_attributed_segment(
        AudioSource::Aux,
        Some(&speaker(SpeakerRole::Unknown, AudioSource::Aux, 0.90)),
        "Unknown room speech.",
        4_000,
    );

    assert!(
        pairing.tick(&config, 20_000).is_none(),
        "non-candidate roles are evidence only and cannot form a training answer"
    );
}
