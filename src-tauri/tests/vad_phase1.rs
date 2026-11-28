//! Phase 1 speaker-attribution data-contract acceptance tests.

use sb_interviewer_lib::audio::AudioSource;
use sb_interviewer_lib::bridge::protocol as mirror;
use sb_interviewer_lib::config::AppConfig;
use sb_interviewer_lib::context::ContextBuilder;
use sb_interviewer_lib::retrieval::AnswerMode;
use sb_interviewer_lib::session::SessionEvent;
use sb_interviewer_lib::speaker::{
    attributed_transcript_label, AttributionMethod, AttributionRevision, SpeakerAttribution,
    SpeakerId, SpeakerRole,
};
use sb_interviewer_lib::stt::events::{TranscriptEvent, TranscriptPartial};
use sb_interviewer_lib::stt::transcript::{TranscriptSegment, TranscriptStore};

fn speaker(id: &str, source: AudioSource, role: SpeakerRole) -> SpeakerAttribution {
    SpeakerAttribution {
        speaker_id: SpeakerId::new(id),
        display_name: None,
        role,
        source,
        acoustic_confidence: 0.9,
        role_confidence: 0.8,
        method: AttributionMethod::SessionCluster,
        revision: AttributionRevision::default(),
    }
}

fn segment(id: u64, source: AudioSource, text: &str) -> TranscriptSegment {
    TranscriptSegment {
        id,
        source,
        text: text.to_owned(),
        started_at_ms: 10,
        ended_at_ms: 20,
        speaker: None,
        overlap_group: None,
        attribution_pending: false,
        attribution_revision: AttributionRevision::default(),
    }
}

#[test]
fn old_transcript_payloads_default_new_fields_and_round_trip_unchanged() {
    let old =
        r#"{"kind":"partial","source":"system","text":"hello","startedAtMs":1,"receivedAtMs":2}"#;
    let event: TranscriptEvent = serde_json::from_str(old).expect("old event remains readable");
    let TranscriptEvent::Partial(TranscriptPartial {
        speaker,
        overlap_group,
        attribution_pending,
        attribution_revision,
        ..
    }) = &event
    else {
        panic!("expected partial");
    };
    assert!(speaker.is_none());
    assert!(overlap_group.is_none());
    assert!(!attribution_pending);
    assert_eq!(*attribution_revision, AttributionRevision::default());
    assert_eq!(serde_json::to_string(&event).expect("round trip"), old);

    let old_segment =
        r#"{"id":7,"source":"microphone","text":"answer","startedAtMs":3,"endedAtMs":4}"#;
    let segment: TranscriptSegment =
        serde_json::from_str(old_segment).expect("old segment remains readable");
    assert!(segment.speaker.is_none());
    assert_eq!(
        serde_json::to_string(&segment).expect("round trip"),
        old_segment
    );
}

#[test]
fn old_session_json_defaults_attribution_without_inventing_a_candidate() {
    let old = r#"{"kind":"transcript","at_ms":9,"source":"microphone","text":"answer"}"#;
    let event: SessionEvent = serde_json::from_str(old).expect("old JSONL line remains readable");
    let SessionEvent::Transcript {
        speaker,
        overlap_group,
        attribution_pending,
        attribution_revision,
        ..
    } = event
    else {
        panic!("expected transcript");
    };
    assert!(
        speaker.is_none(),
        "microphone must not manufacture identity"
    );
    assert!(overlap_group.is_none());
    assert!(!attribution_pending);
    assert_eq!(attribution_revision, AttributionRevision::default());
}

#[test]
fn attributed_session_and_mirror_payloads_round_trip() {
    let event = SessionEvent::Transcript {
        at_ms: 9,
        source: AudioSource::System,
        text: "question".to_owned(),
        speaker: Some(speaker(
            "speaker_2",
            AudioSource::System,
            SpeakerRole::Interviewer,
        )),
        overlap_group: Some(3),
        attribution_pending: true,
        attribution_revision: AttributionRevision::new(5),
    };
    let encoded = serde_json::to_string(&event).expect("session serializes");
    let decoded: SessionEvent = serde_json::from_str(&encoded).expect("session round trip");
    let SessionEvent::Transcript {
        speaker,
        overlap_group,
        attribution_pending,
        attribution_revision,
        ..
    } = decoded
    else {
        panic!("expected transcript");
    };
    assert_eq!(speaker.expect("speaker").speaker_id.as_str(), "speaker_2");
    assert_eq!(overlap_group, Some(3));
    assert!(attribution_pending);
    assert_eq!(attribution_revision, AttributionRevision::new(5));

    let old_wire = r#"{"id":1,"source":"system","text":"question","startedAtMs":1,"endedAtMs":2}"#;
    let decoded: mirror::SttFinal =
        serde_json::from_str(old_wire).expect("old mirror frame remains readable");
    assert!(decoded.speaker.is_none());
    assert_eq!(decoded.attribution_revision, 0);
    assert_eq!(
        serde_json::to_string(&decoded).expect("wire round trip"),
        old_wire
    );
}

#[test]
fn source_and_speaker_are_independent_axes() {
    let first = speaker("speaker_1", AudioSource::System, SpeakerRole::Interviewer);
    let second = speaker("speaker_2", AudioSource::System, SpeakerRole::Host);
    assert_eq!(
        first.source, second.source,
        "one source may carry two people"
    );
    assert_ne!(first.speaker_id, second.speaker_id);

    let first_on_mic = speaker(
        "speaker_1",
        AudioSource::Microphone,
        SpeakerRole::Interviewer,
    );
    assert_eq!(first.speaker_id, first_on_mic.speaker_id);
    assert_ne!(
        first.source, first_on_mic.source,
        "one person may cross sources"
    );
}

#[test]
fn audio_source_has_no_implicit_identity_or_role_conversion() {
    let boundary = include_str!("../src/speaker/types.rs");
    for forbidden in [
        "impl From<AudioSource> for SpeakerId",
        "impl From<AudioSource> for SpeakerRole",
        "impl Into<SpeakerId> for AudioSource",
        "impl Into<SpeakerRole> for AudioSource",
    ] {
        assert!(
            !boundary.contains(forbidden),
            "found forbidden conversion: {forbidden}"
        );
    }
}

#[test]
fn turn_windows_follow_speaker_identity_when_it_is_available() {
    let store = TranscriptStore::new();
    for (id, source, text) in [
        ("speaker_1", AudioSource::System, "one"),
        ("speaker_2", AudioSource::System, "two"),
        ("speaker_1", AudioSource::Microphone, "three"),
    ] {
        store.commit_attributed_versioned(
            source,
            text.to_owned(),
            0,
            Some(speaker(id, source, SpeakerRole::Interviewer)),
            None,
            false,
        );
    }

    let two_turns = store.recent_turns(2, 1_000);
    assert_eq!(
        two_turns
            .iter()
            .map(|item| item.text.as_str())
            .collect::<Vec<_>>(),
        vec!["two", "three"],
        "speaker changes split turns even on one source, while one speaker may cross sources"
    );
}

#[test]
fn attribution_correction_preserves_segment_and_text_revisions() {
    let store = TranscriptStore::new();
    let committed = store.commit_attributed_versioned(
        AudioSource::System,
        "How would you scale it?".to_owned(),
        200,
        Some(speaker(
            "speaker_1",
            AudioSource::System,
            SpeakerRole::Interviewer,
        )),
        None,
        false,
    );
    assert!(committed.changed);
    let before = committed.value.expect("segment");

    let corrected = store.correct_attribution(
        before.id,
        Some(speaker(
            "speaker_2",
            AudioSource::System,
            SpeakerRole::Interviewer,
        )),
        Some(8),
        false,
    );
    assert!(corrected.changed);
    let after = corrected.value.expect("same segment");

    assert_eq!(after.id, before.id);
    assert_eq!(after.text, before.text);
    assert_eq!(after.source, before.source);
    assert_eq!(after.started_at_ms, before.started_at_ms);
    assert_eq!(after.ended_at_ms, before.ended_at_ms);
    assert_eq!(
        corrected.revision.transcript_revision,
        committed.revision.transcript_revision
    );
    assert_eq!(
        corrected.revision.source_revision,
        committed.revision.source_revision
    );
    assert!(corrected.revision.attribution_revision > committed.revision.attribution_revision);
    assert_eq!(
        after.attribution_revision,
        corrected.revision.attribution_revision
    );
    assert_eq!(
        after.speaker.as_ref().expect("speaker").revision,
        after.attribution_revision
    );

    let same_again = store.correct_attribution(
        after.id,
        Some(speaker(
            "speaker_2",
            AudioSource::System,
            SpeakerRole::Interviewer,
        )),
        Some(8),
        false,
    );
    assert_eq!(
        same_again.revision.attribution_revision, corrected.revision.attribution_revision,
        "the caller's stale metadata revision is not itself a correction"
    );
    assert!(!same_again.changed);
}

#[test]
fn role_aware_and_degraded_context_rendering_are_explicit() {
    let old = vec![
        segment(1, AudioSource::System, "question"),
        segment(2, AudioSource::Microphone, "answer"),
    ];
    let old_package = ContextBuilder::new("next", AnswerMode::Hybrid, 2_000)
        .with_recent_turns(&old, old.len(), AudioSource::System)
        .build();
    assert_eq!(
        old_package.recent_conversation,
        vec!["[interviewer] question", "[candidate] answer"],
        "the disabled subsystem must preserve legacy bytes"
    );
    assert!(
        old[1].speaker.is_none(),
        "legacy label did not become a role"
    );

    let mut attributed = old[0].clone();
    attributed.speaker = Some(speaker(
        "speaker_2",
        AudioSource::System,
        SpeakerRole::Interviewer,
    ));
    assert_eq!(
        attributed_transcript_label(
            attributed.source,
            attributed.speaker.as_ref(),
            AudioSource::System,
        ),
        "speaker_2, system, interviewer"
    );
}

#[test]
fn prompt_facing_shapes_contain_no_voiceprint_or_embedding_payload() {
    let mut attributed = segment(1, AudioSource::System, "question");
    attributed.speaker = Some(speaker(
        "speaker_2",
        AudioSource::System,
        SpeakerRole::Interviewer,
    ));
    let package = ContextBuilder::new("next", AnswerMode::Hybrid, 2_000)
        .with_recent_turns(&[attributed], 1, AudioSource::System)
        .build();
    let prompt_json = serde_json::to_string(&package).expect("prompt package serializes");
    let lower = prompt_json.to_ascii_lowercase();
    assert!(!lower.contains("voiceprint"));
    assert!(!lower.contains("embedding"));
}

#[test]
#[cfg(not(feature = "test-audio"))]
fn test_ground_truth_is_not_a_production_serde_or_config_value() {
    assert!(serde_json::from_str::<AttributionMethod>(r#""test_ground_truth""#).is_err());
    let config = serde_json::to_string(&AppConfig::default()).expect("config serializes");
    assert!(!config.contains("test_ground_truth"));

    let ordinary = serde_json::to_string(&speaker(
        "speaker_1",
        AudioSource::System,
        SpeakerRole::Unknown,
    ))
    .expect("ordinary IPC attribution serializes");
    assert!(!ordinary.contains("test_ground_truth"));
}
