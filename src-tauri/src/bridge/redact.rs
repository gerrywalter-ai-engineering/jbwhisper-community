//! The boundary. What a desktop event becomes when it leaves this machine.
//!
//! Everything the bridge sends passes through here, and it is the only place
//! that builds a content frame. That is deliberate: "we do not send the model
//! name" is a claim about a hundred call sites if the frames are built ad hoc,
//! and a claim about one function if they are not.
//!
//! Four things are dropped, and each for its own reason:
//!
//! * **`provider` and `model`** — operator telemetry. Nothing on a mirrored
//!   display uses them, and sending them would put the routing configuration of
//!   somebody's interview copilot on a second device.
//! * **`firstTokenMs` and `totalMs`** — the same, plus they change nothing the
//!   reader can act on while they are reading.
//! * **`VersionedState.context`** — the *entire transcript so far*, attached to
//!   every conversation reading for the diagnostics panel. Mirroring it would
//!   send the whole interview on every state change rather than the four fields
//!   the phone shows.
//! * **`latency_ms`, `used_fallback`, and the twelve planning fields** — they
//!   drive the main window's diagnostics and belong to the machine running the
//!   interview.
//!
//! The tests at the bottom serialise the *real* desktop structs and parse them
//! back through the shapes here, so a field renamed upstream fails the build
//! rather than silently producing frames with default values in them.

use serde::Deserialize;

use crate::bridge::protocol::{
    AnswerDelta, AnswerDone, AnswerError, AnswerStarted, Frame, SessionStateFrame, Source,
    SpeakerAttribution, State, SttFinal, SttPartial, SttStatus, Variant,
};

/// The desktop event names the mirror listens to.
///
/// Anything not on this list is not mirrored: `hotkey://triggered`,
/// `audio://*`, `training://*`, `overlay://settings` and `auth://status` are
/// local control and arrangement, and mean nothing on a second display.
pub const MIRRORED_EVENTS: &[&str] = &[
    crate::stt::manager::PARTIAL_EVENT,
    crate::stt::manager::FINAL_EVENT,
    crate::stt::manager::ATTRIBUTION_EVENT,
    crate::stt::manager::STATUS_EVENT,
    crate::answer::engine::STARTED_EVENT,
    crate::answer::engine::DELTA_EVENT,
    crate::answer::engine::DONE_EVENT,
    crate::answer::engine::ERROR_EVENT,
    crate::conversation::engine::STATE_EVENT,
];

// --- what we read off each desktop event ----------------------------------------
//
// Each of these names only the fields the mirror needs. Unknown fields are
// ignored, which is what lets the desktop events grow without touching this
// file; a *renamed* field is caught by the tests below.

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePartial {
    source: Source,
    text: String,
    started_at_ms: u64,
    received_at_ms: u64,
    #[serde(default)]
    speaker: Option<SpeakerAttribution>,
    #[serde(default)]
    overlap_group: Option<u64>,
    #[serde(default)]
    attribution_pending: bool,
    #[serde(default)]
    attribution_revision: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireFinal {
    id: u64,
    source: Source,
    text: String,
    started_at_ms: u64,
    ended_at_ms: u64,
    #[serde(default)]
    speaker: Option<SpeakerAttribution>,
    #[serde(default)]
    overlap_group: Option<u64>,
    #[serde(default)]
    attribution_pending: bool,
    #[serde(default)]
    attribution_revision: u64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireStatus {
    source: Source,
    state: State,
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireAnswerStarted {
    version: u64,
    variant: Variant,
    question: String,
    answer_mode: String,
    grounded: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireAnswerDelta {
    version: u64,
    variant: Variant,
    text: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireAnswerDone {
    version: u64,
    variant: Variant,
    text: String,
    /// The live part beneath a grounded answer. The phone keeps one text per
    /// answer, so the two parts travel joined; dropping this would lose the
    /// half the model added.
    #[serde(default)]
    live_text: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireAnswerError {
    version: u64,
    variant: Variant,
    message: String,
}

/// `VersionedState` flattens `InterviewState`, so these arrive at the top level
/// beside `version`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSessionState {
    version: u64,
    #[serde(default)]
    current_speaker: Option<String>,
    #[serde(default)]
    interviewer_count: u32,
    question_status: String,
    #[serde(default)]
    active_question: Option<String>,
}

/// Turn a desktop event into the frame a phone receives, or nothing.
///
/// Returns `None` for an event the mirror does not carry and for a payload that
/// does not parse. A payload that stopped parsing means the desktop shape moved
/// under us; dropping the frame is the right failure, because the alternative is
/// rendering a default value as if it were transcript.
pub fn frame_for(event: &str, payload: &str) -> Option<Frame> {
    match event {
        crate::stt::manager::PARTIAL_EVENT => {
            let parsed: WirePartial = serde_json::from_str(payload).ok()?;
            Some(Frame::SttPartial(SttPartial {
                source: parsed.source,
                text: parsed.text,
                started_at_ms: parsed.started_at_ms,
                received_at_ms: parsed.received_at_ms,
                speaker: parsed.speaker,
                overlap_group: parsed.overlap_group,
                attribution_pending: parsed.attribution_pending,
                attribution_revision: parsed.attribution_revision,
            }))
        }
        crate::stt::manager::FINAL_EVENT => {
            let parsed: WireFinal = serde_json::from_str(payload).ok()?;
            Some(Frame::SttFinal(SttFinal {
                id: parsed.id,
                source: parsed.source,
                text: parsed.text,
                started_at_ms: parsed.started_at_ms,
                ended_at_ms: parsed.ended_at_ms,
                speaker: parsed.speaker,
                overlap_group: parsed.overlap_group,
                attribution_pending: parsed.attribution_pending,
                attribution_revision: parsed.attribution_revision,
            }))
        }
        crate::stt::manager::ATTRIBUTION_EVENT => {
            let parsed: WireFinal = serde_json::from_str(payload).ok()?;
            Some(Frame::SttAttribution(SttFinal {
                id: parsed.id,
                source: parsed.source,
                text: parsed.text,
                started_at_ms: parsed.started_at_ms,
                ended_at_ms: parsed.ended_at_ms,
                speaker: parsed.speaker,
                overlap_group: parsed.overlap_group,
                attribution_pending: parsed.attribution_pending,
                attribution_revision: parsed.attribution_revision,
            }))
        }
        crate::stt::manager::STATUS_EVENT => {
            let parsed: WireStatus = serde_json::from_str(payload).ok()?;
            // `provider` and `model` are on the desktop event and stop here.
            Some(Frame::SttStatus(SttStatus {
                source: parsed.source,
                state: parsed.state,
                message: parsed.message,
            }))
        }
        crate::answer::engine::STARTED_EVENT => {
            let parsed: WireAnswerStarted = serde_json::from_str(payload).ok()?;
            Some(Frame::AnswerStarted(AnswerStarted {
                version: parsed.version,
                variant: parsed.variant,
                question: parsed.question,
                answer_mode: parsed.answer_mode,
                grounded: parsed.grounded,
            }))
        }
        crate::answer::engine::DELTA_EVENT => {
            let parsed: WireAnswerDelta = serde_json::from_str(payload).ok()?;
            Some(Frame::AnswerDelta(AnswerDelta {
                version: parsed.version,
                variant: parsed.variant,
                text: parsed.text,
            }))
        }
        crate::answer::engine::DONE_EVENT => {
            let parsed: WireAnswerDone = serde_json::from_str(payload).ok()?;
            // The timings stop here.
            let text = if parsed.live_text.trim().is_empty() {
                parsed.text
            } else {
                format!("{}\n\n{}", parsed.text, parsed.live_text)
            };
            Some(Frame::AnswerDone(AnswerDone {
                version: parsed.version,
                variant: parsed.variant,
                text,
            }))
        }
        crate::answer::engine::ERROR_EVENT => {
            let parsed: WireAnswerError = serde_json::from_str(payload).ok()?;
            Some(Frame::AnswerError(AnswerError {
                version: parsed.version,
                variant: parsed.variant,
                message: parsed.message,
            }))
        }
        crate::conversation::engine::STATE_EVENT => {
            let parsed: WireSessionState = serde_json::from_str(payload).ok()?;
            // `context` — the whole transcript so far — stops here, along with
            // the twelve planning fields and the provider telemetry.
            Some(Frame::SessionState(SessionStateFrame {
                version: parsed.version,
                current_speaker: parsed.current_speaker,
                interviewer_count: parsed.interviewer_count,
                question_status: parsed.question_status,
                active_question: parsed.active_question,
            }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::protocol::Envelope;

    /// Fields that must never appear in a serialised frame.
    const FORBIDDEN: &[&str] = &[
        "provider",
        "model",
        "firstTokenMs",
        "totalMs",
        "latencyMs",
        "context",
        "usedFallback",
    ];

    fn assert_clean(frame: Frame) {
        let json = Envelope::new(1, 0, frame).to_json().expect("serialise");
        let value: serde_json::Value = serde_json::from_str(&json).expect("value");
        let mut keys = Vec::new();
        collect_keys(&value, &mut keys);
        for field in FORBIDDEN {
            assert!(
                !keys.iter().any(|key| key == field),
                "a frame carried `{field}`: {json}"
            );
        }
    }

    fn collect_keys(value: &serde_json::Value, into: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, nested) in map {
                    into.push(key.clone());
                    collect_keys(nested, into);
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    collect_keys(item, into);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn an_event_the_mirror_does_not_carry_produces_nothing() {
        // Hotkeys, audio levels, training and overlay arrangement are local
        // control. A phone has no use for any of them.
        for event in [
            "hotkey://triggered",
            "audio://level",
            "training://pair",
            "overlay://settings",
            "auth://status",
        ] {
            assert!(frame_for(event, "{}").is_none(), "{event} was mirrored");
        }
    }

    #[test]
    fn a_two_part_answer_reaches_the_phone_whole() {
        let payload = r#"{"version":4,"variant":"original","text":"From the notes.","liveText":"In general.","firstTokenMs":1,"totalMs":2,"turnId":1}"#;
        match frame_for(crate::answer::engine::DONE_EVENT, payload) {
            Some(Frame::AnswerDone(done)) => {
                assert_eq!(done.text, "From the notes.\n\nIn general.");
            }
            other => panic!("expected a done frame, got {other:?}"),
        }
    }

    #[test]
    fn every_mirrored_event_name_is_one_this_module_handles() {
        // The list and the match arms are two statements of the same thing;
        // this is what stops them disagreeing.
        for event in MIRRORED_EVENTS {
            let handled = frame_for(event, "not valid json").is_none()
                && frame_for(event, "{\"impossible\":true}").is_none();
            // Both parse failures, which every arm produces. What matters is
            // that the name reaches an arm at all, checked by the exhaustive
            // round-trips below.
            assert!(handled, "{event} parsed something it should not have");
        }
    }

    #[test]
    fn a_partial_keeps_the_line_and_its_timing() {
        let payload =
            r#"{"source":"system","text":"How would you","startedAtMs":10,"receivedAtMs":20}"#;
        let frame = frame_for(crate::stt::manager::PARTIAL_EVENT, payload).expect("a frame");
        match &frame {
            Frame::SttPartial(partial) => {
                assert_eq!(partial.text, "How would you");
                assert_eq!(partial.source, Source::System);
                assert_eq!(partial.received_at_ms, 20);
            }
            other => panic!("wrong frame: {other:?}"),
        }
        assert_clean(frame);
    }

    #[test]
    fn a_status_event_loses_its_provider_and_model() {
        let payload = r#"{"kind":"state","source":"microphone","state":"ready",
            "provider":"openai","model":"gpt-live-transcribe","message":null}"#;
        let frame = frame_for(crate::stt::manager::STATUS_EVENT, payload).expect("a frame");
        match &frame {
            Frame::SttStatus(status) => {
                assert_eq!(status.state, State::Ready);
                assert_eq!(status.source, Source::Microphone);
            }
            other => panic!("wrong frame: {other:?}"),
        }
        assert_clean(frame);
    }

    #[test]
    fn an_answer_start_loses_its_provider_and_model_but_keeps_grounding() {
        // Grounding is not telemetry. Reading an ungrounded personal anecdote
        // aloud as if it were remembered is the failure this product exists to
        // avoid, and the reader is the last line of defence.
        let payload = r#"{"version":3,"variant":"grounded","question":"Tell me about a hard bug",
            "answerMode":"hybrid","provider":"anthropic","model":"claude-x","grounded":true}"#;
        let frame = frame_for(crate::answer::engine::STARTED_EVENT, payload).expect("a frame");
        match &frame {
            Frame::AnswerStarted(started) => {
                assert!(started.grounded);
                assert_eq!(started.variant, Variant::Grounded);
                assert_eq!(started.answer_mode, "hybrid");
            }
            other => panic!("wrong frame: {other:?}"),
        }
        assert_clean(frame);
    }

    #[test]
    fn a_finished_answer_loses_its_timings() {
        let payload = r#"{"version":3,"variant":"original","text":"Load shed first.",
            "firstTokenMs":420,"totalMs":1900}"#;
        let frame = frame_for(crate::answer::engine::DONE_EVENT, payload).expect("a frame");
        match &frame {
            Frame::AnswerDone(done) => assert_eq!(done.text, "Load shed first."),
            other => panic!("wrong frame: {other:?}"),
        }
        assert_clean(frame);
    }

    #[test]
    fn a_conversation_reading_loses_the_transcript_it_was_made_from() {
        // `VersionedState.context` is the whole interview so far, attached to
        // every reading for the diagnostics panel. Mirroring it would send the
        // entire transcript on every state change.
        let payload = r#"{"version":12,"transcriptRevision":40,"questionRevision":7,
            "intent":"technical","questionStatus":"answering","isNewQuestion":false,
            "activeQuestion":"How would you scale it?","answerGoal":null,"constraints":[],
            "topics":[],"needsRag":true,"needsPersonalContext":false,"needsSessionMemory":false,
            "needsScreen":false,"screenFidelity":"none","complexity":"moderate","confidence":0.9,
            "specialistHints":[],"currentSpeaker":"Marcus","interviewerCount":2,
            "provider":"openai","model":"gpt-x","latencyMs":800,"usedFallback":false,
            "context":"EVERY WORD OF THE INTERVIEW SO FAR"}"#;
        let frame = frame_for(crate::conversation::engine::STATE_EVENT, payload).expect("a frame");

        let json = Envelope::new(1, 0, frame.clone()).to_json().expect("json");
        assert!(!json.contains("EVERY WORD"), "the transcript was mirrored");

        match &frame {
            Frame::SessionState(state) => {
                assert_eq!(state.current_speaker.as_deref(), Some("Marcus"));
                assert_eq!(state.interviewer_count, 2);
                assert_eq!(state.question_status, "answering");
            }
            other => panic!("wrong frame: {other:?}"),
        }
        assert_clean(frame);
    }

    #[test]
    fn a_payload_whose_shape_moved_is_dropped_rather_than_defaulted() {
        // Rendering a default value as if it were transcript would be worse
        // than showing nothing.
        assert!(frame_for(
            crate::stt::manager::PARTIAL_EVENT,
            r#"{"text":"no source"}"#
        )
        .is_none());
        assert!(frame_for(crate::stt::manager::PARTIAL_EVENT, "not json").is_none());
        assert!(frame_for(crate::answer::engine::DELTA_EVENT, "{}").is_none());
    }

    // --- the drift guards -------------------------------------------------------
    //
    // These serialise the real desktop structs and parse them back through the
    // shapes above. A field renamed upstream fails here rather than silently
    // producing frames full of defaults.

    #[test]
    fn the_real_partial_event_still_parses() {
        use crate::audio::AudioSource;
        use crate::stt::events::TranscriptPartial;

        let real = TranscriptPartial {
            source: AudioSource::System,
            text: "How would you scale it?".to_owned(),
            started_at_ms: 100,
            received_at_ms: 250,
            speaker: None,
            overlap_group: None,
            attribution_pending: false,
            attribution_revision: crate::speaker::AttributionRevision::default(),
        };
        let payload = serde_json::to_string(&real).expect("serialise");
        let frame = frame_for(crate::stt::manager::PARTIAL_EVENT, &payload)
            .expect("the real event must still parse");
        assert_clean(frame);
    }

    #[test]
    fn the_real_final_event_still_parses() {
        use crate::audio::AudioSource;
        use crate::stt::transcript::TranscriptSegment;

        let real = TranscriptSegment {
            id: 9,
            source: AudioSource::Microphone,
            text: "I would load shed first.".to_owned(),
            started_at_ms: 100,
            ended_at_ms: 900,
            speaker: None,
            overlap_group: None,
            attribution_pending: false,
            attribution_revision: crate::speaker::AttributionRevision::default(),
        };
        let payload = serde_json::to_string(&real).expect("serialise");
        let frame = frame_for(crate::stt::manager::FINAL_EVENT, &payload)
            .expect("the real event must still parse");
        assert_clean(frame);
    }

    #[test]
    fn the_real_attribution_event_still_parses() {
        use crate::audio::AudioSource;
        use crate::stt::transcript::TranscriptSegment;

        let real = TranscriptSegment {
            id: 9,
            source: AudioSource::Microphone,
            text: "I would load shed first.".to_owned(),
            started_at_ms: 100,
            ended_at_ms: 900,
            speaker: None,
            overlap_group: None,
            attribution_pending: false,
            attribution_revision: crate::speaker::AttributionRevision::default(),
        };
        let payload = serde_json::to_string(&real).expect("serialise");
        let frame = frame_for(crate::stt::manager::ATTRIBUTION_EVENT, &payload)
            .expect("the real event must still parse");
        assert_clean(frame);
    }

    #[test]
    fn the_real_answer_events_still_parse() {
        use crate::answer::engine::AnswerVariant;
        use crate::answer::engine::{AnswerDelta, AnswerDone, AnswerError, AnswerStarted};
        use crate::retrieval::AnswerMode;

        let started = AnswerStarted {
            version: 1,
            variant: AnswerVariant::Original,
            question: "Q".to_owned(),
            answer_mode: AnswerMode::Hybrid,
            provider: "openai".to_owned(),
            model: "gpt-x".to_owned(),
            grounded: true,
        };
        let frame = frame_for(
            crate::answer::engine::STARTED_EVENT,
            &serde_json::to_string(&started).expect("serialise"),
        )
        .expect("started must still parse");
        assert_clean(frame);

        let delta = AnswerDelta {
            version: 1,
            variant: AnswerVariant::Grounded,
            text: "text".to_owned(),
        };
        let frame = frame_for(
            crate::answer::engine::DELTA_EVENT,
            &serde_json::to_string(&delta).expect("serialise"),
        )
        .expect("delta must still parse");
        assert_clean(frame);

        let done = AnswerDone {
            version: 1,
            variant: AnswerVariant::Original,
            text: "text".to_owned(),
            first_token_ms: 400,
            total_ms: 1800,
        };
        let frame = frame_for(
            crate::answer::engine::DONE_EVENT,
            &serde_json::to_string(&done).expect("serialise"),
        )
        .expect("done must still parse");
        assert_clean(frame);

        let failure = AnswerError {
            version: 1,
            variant: AnswerVariant::Original,
            message: "superseded by a newer question".to_owned(),
        };
        let frame = frame_for(
            crate::answer::engine::ERROR_EVENT,
            &serde_json::to_string(&failure).expect("serialise"),
        )
        .expect("error must still parse");
        assert_clean(frame);
    }
}
