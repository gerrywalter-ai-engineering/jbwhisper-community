//! The mirror wire format, version 1.
//!
//! This module is the authority for the shapes in
//! `packages/mirror-protocol/src/wire.ts`. A test here writes one sample of
//! every frame into `packages/mirror-protocol/fixtures/`, and a vitest test
//! parses each one against the TypeScript types, so the two cannot drift
//! silently — which they would otherwise do the first time a field was added on
//! one side.
//!
//! **What is not here is as deliberate as what is.** Provider names, model ids
//! and latency numbers exist on the desktop events and are absent from every
//! frame below. They are operator telemetry: nothing on a mirrored display uses
//! them, and sending them would put the routing configuration on a second
//! device for no gain. `redact.rs` is where that is enforced and tested.

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;

/// The default port the bridge listens on.
///
/// Clear of `auth::loopback::PORTS`, which are registered redirect URIs and
/// must not be shared with a listener that accepts from off-machine.
pub const DEFAULT_PORT: u16 = 7850;

/// How many frames are kept for replay after a reconnect.
///
/// A few minutes of a busy interview. Past this the client is sent a snapshot
/// instead, which is correct but costs more than a replay.
pub const REPLAY_RING: usize = 512;

// --- payloads -------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Hello {
    /// Identifies one run of the server. A change means sequence numbers reset.
    pub run_id: String,
    pub app_version: String,
    pub protocol: u32,
    pub device_label: String,
    /// False when the compliance gate refuses `MirrorSession`.
    pub mirroring_allowed: bool,
    pub denied_reason: Option<String>,
}

/// Everything needed to rebuild the view from nothing.
///
/// Frames, not derived state. The answer-block lifecycle has asymmetries that
/// are easy to get subtly wrong — a grounded start never creates a block, an
/// error does — and reimplementing them here to build a snapshot would be
/// reimplementing them. Instead the server replays the frames that still
/// matter, and the client folds them with the reducer it already uses live.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub frames: Vec<Frame>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    System,
    Microphone,
    Aux,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Connecting,
    Ready,
    Reconnecting,
    Closed,
    Failed,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SpeakerRole {
    Candidate,
    Interviewer,
    Host,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AttributionMethod {
    EnrolledVoice,
    SessionCluster,
    SourcePrior,
    SemanticResolution,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerAttribution {
    pub speaker_id: String,
    pub display_name: Option<String>,
    pub role: SpeakerRole,
    pub source: Source,
    pub acoustic_confidence: f32,
    pub role_confidence: f32,
    pub method: AttributionMethod,
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SttPartial {
    pub source: Source,
    /// The whole line being spoken, not a delta.
    pub text: String,
    pub started_at_ms: u64,
    pub received_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<SpeakerAttribution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap_group: Option<u64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub attribution_pending: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub attribution_revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SttFinal {
    pub id: u64,
    pub source: Source,
    pub text: String,
    pub started_at_ms: u64,
    pub ended_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<SpeakerAttribution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap_group: Option<u64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub attribution_pending: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub attribution_revision: u64,
}

/// The desktop's status event with `provider` and `model` removed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SttStatus {
    pub source: Source,
    pub state: State,
    pub message: Option<String>,
}

/// The four fields of the conversation reading a mirror needs.
///
/// `VersionedState` carries roughly twenty; the rest drive the main window's
/// diagnostics and belong to the machine running the interview.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionStateFrame {
    pub version: u64,
    pub current_speaker: Option<String>,
    pub interviewer_count: u32,
    pub question_status: String,
    pub active_question: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Variant {
    Original,
    Grounded,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AnswerStarted {
    pub version: u64,
    pub variant: Variant,
    pub question: String,
    pub answer_mode: String,
    /// Whether anything grounds a personal claim. Mirrored because the reader
    /// needs to know when they are on their own memory.
    pub grounded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AnswerDelta {
    pub version: u64,
    pub variant: Variant,
    pub text: String,
}

/// The desktop's done event with `firstTokenMs` and `totalMs` removed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AnswerDone {
    pub version: u64,
    pub variant: Variant,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AnswerError {
    pub version: u64,
    pub variant: Variant,
    pub message: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ByeReason {
    Shutdown,
    Revoked,
    NotAuthorised,
    SessionEnded,
    Replaced,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Bye {
    pub reason: ByeReason,
}

// --- the frame union ------------------------------------------------------------

/// One frame's type and payload.
///
/// Tagged on `t` with the payload under `p`, matching the envelope. Externally
/// tagged rather than flattened so an unknown frame type on either side is one
/// unrecognised tag rather than a payload parsed as the wrong shape.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "t", content = "p")]
pub enum Frame {
    #[serde(rename = "hello")]
    Hello(Hello),
    #[serde(rename = "snapshot")]
    Snapshot(Snapshot),
    #[serde(rename = "stt.partial")]
    SttPartial(SttPartial),
    #[serde(rename = "stt.final")]
    SttFinal(SttFinal),
    #[serde(rename = "stt.attribution")]
    SttAttribution(SttFinal),
    #[serde(rename = "stt.status")]
    SttStatus(SttStatus),
    #[serde(rename = "session.state")]
    SessionState(SessionStateFrame),
    #[serde(rename = "answer.started")]
    AnswerStarted(AnswerStarted),
    #[serde(rename = "answer.delta")]
    AnswerDelta(AnswerDelta),
    #[serde(rename = "answer.done")]
    AnswerDone(AnswerDone),
    #[serde(rename = "answer.error")]
    AnswerError(AnswerError),
    #[serde(rename = "bye")]
    Bye(Bye),
    #[serde(rename = "ping")]
    Ping(Empty),
    #[serde(rename = "pong")]
    Pong(Empty),
}

/// A payload with no fields, so heartbeats keep the same envelope shape as
/// everything else rather than being a special case the client must handle.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Empty {}

impl Frame {
    /// Does this frame carry view content?
    ///
    /// Only these may appear inside a snapshot, and only these are subject to
    /// the compliance gate — a `hello` saying "not authorised" must still be
    /// deliverable.
    pub const fn is_content(&self) -> bool {
        matches!(
            self,
            Self::SttPartial(_)
                | Self::SttFinal(_)
                | Self::SttAttribution(_)
                | Self::SttStatus(_)
                | Self::SessionState(_)
                | Self::AnswerStarted(_)
                | Self::AnswerDelta(_)
                | Self::AnswerDone(_)
                | Self::AnswerError(_)
        )
    }
}

/// A frame with its sequence number, as it goes on the wire.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Envelope {
    pub v: u32,
    /// Monotonic within a run. Resets to 0 when `run_id` changes.
    pub seq: u64,
    /// Server clock, milliseconds. Display only; never used for ordering.
    pub ts: u64,
    #[serde(flatten)]
    pub frame: Frame,
}

impl Envelope {
    pub fn new(seq: u64, ts: u64, frame: Frame) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            seq,
            ts,
            frame,
        }
    }

    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One of every frame, for the round-trip and the fixtures.
    fn every_frame() -> Vec<(&'static str, Frame)> {
        vec![
            (
                "hello",
                Frame::Hello(Hello {
                    run_id: "run-a".to_owned(),
                    app_version: "0.1.0".to_owned(),
                    protocol: PROTOCOL_VERSION,
                    device_label: "Pixel 8".to_owned(),
                    mirroring_allowed: true,
                    denied_reason: None,
                }),
            ),
            (
                "snapshot",
                Frame::Snapshot(Snapshot {
                    frames: vec![Frame::AnswerDelta(AnswerDelta {
                        version: 1,
                        variant: Variant::Original,
                        text: "Load shed first.".to_owned(),
                    })],
                }),
            ),
            (
                "stt.partial",
                Frame::SttPartial(SttPartial {
                    source: Source::System,
                    text: "How would you".to_owned(),
                    started_at_ms: 1_000,
                    received_at_ms: 1_200,
                    speaker: None,
                    overlap_group: None,
                    attribution_pending: false,
                    attribution_revision: 0,
                }),
            ),
            (
                "stt.final",
                Frame::SttFinal(SttFinal {
                    id: 7,
                    source: Source::System,
                    text: "How would you scale it?".to_owned(),
                    started_at_ms: 1_000,
                    ended_at_ms: 2_400,
                    speaker: None,
                    overlap_group: None,
                    attribution_pending: false,
                    attribution_revision: 0,
                }),
            ),
            (
                "stt.attribution",
                Frame::SttAttribution(SttFinal {
                    id: 7,
                    source: Source::System,
                    text: "How would you scale it?".to_owned(),
                    started_at_ms: 1_000,
                    ended_at_ms: 2_400,
                    speaker: None,
                    overlap_group: None,
                    attribution_pending: false,
                    attribution_revision: 1,
                }),
            ),
            (
                "stt.status",
                Frame::SttStatus(SttStatus {
                    source: Source::Microphone,
                    state: State::Ready,
                    message: None,
                }),
            ),
            (
                "session.state",
                Frame::SessionState(SessionStateFrame {
                    version: 12,
                    current_speaker: Some("Marcus".to_owned()),
                    interviewer_count: 2,
                    question_status: "answering".to_owned(),
                    active_question: Some("How would you scale it?".to_owned()),
                }),
            ),
            (
                "answer.started",
                Frame::AnswerStarted(AnswerStarted {
                    version: 1,
                    variant: Variant::Original,
                    question: "How would you scale it?".to_owned(),
                    answer_mode: "hybrid".to_owned(),
                    grounded: true,
                }),
            ),
            (
                "answer.delta",
                Frame::AnswerDelta(AnswerDelta {
                    version: 1,
                    variant: Variant::Grounded,
                    text: "From your notes: ".to_owned(),
                }),
            ),
            (
                "answer.done",
                Frame::AnswerDone(AnswerDone {
                    version: 1,
                    variant: Variant::Original,
                    text: "Load shed first, then rate limit.".to_owned(),
                }),
            ),
            (
                "answer.error",
                Frame::AnswerError(AnswerError {
                    version: 2,
                    variant: Variant::Original,
                    message: "superseded by a newer question".to_owned(),
                }),
            ),
            (
                "bye",
                Frame::Bye(Bye {
                    reason: ByeReason::Revoked,
                }),
            ),
            ("ping", Frame::Ping(Empty {})),
            ("pong", Frame::Pong(Empty {})),
        ]
    }

    #[test]
    fn every_frame_survives_a_round_trip() {
        for (name, frame) in every_frame() {
            let envelope = Envelope::new(1, 1_756_771_200_000, frame.clone());
            let json = envelope.to_json().expect("serialise");
            let back: Envelope = serde_json::from_str(&json).expect("deserialise");
            assert_eq!(back, envelope, "{name} did not survive a round trip");
        }
    }

    #[test]
    fn the_envelope_is_flat_with_the_type_on_t() {
        // The TypeScript side reads `t` and `p` off the top level. A change
        // here that nested them would break every client silently.
        let envelope = Envelope::new(4711, 1_756_771_200_000, Frame::Ping(Empty {}));
        let json: serde_json::Value =
            serde_json::from_str(&envelope.to_json().expect("json")).expect("value");

        assert_eq!(json["v"], 1);
        assert_eq!(json["seq"], 4711);
        assert_eq!(json["t"], "ping");
        assert!(json["p"].is_object());
    }

    #[test]
    fn frame_names_match_the_typescript_union() {
        // Renaming a variant without renaming it on the wire is a silent
        // break; this is the list the client switches on.
        let names: Vec<String> = every_frame()
            .into_iter()
            .map(|(_, frame)| {
                let envelope = Envelope::new(0, 0, frame);
                let json: serde_json::Value =
                    serde_json::from_str(&envelope.to_json().expect("json")).expect("value");
                json["t"].as_str().expect("a tag").to_owned()
            })
            .collect();

        assert_eq!(
            names,
            vec![
                "hello",
                "snapshot",
                "stt.partial",
                "stt.final",
                "stt.attribution",
                "stt.status",
                "session.state",
                "answer.started",
                "answer.delta",
                "answer.done",
                "answer.error",
                "bye",
                "ping",
                "pong",
            ]
        );
    }

    #[test]
    fn only_view_content_counts_as_content() {
        // What the compliance gate withholds, and what a snapshot may contain.
        for (name, frame) in every_frame() {
            let expected = !matches!(name, "hello" | "snapshot" | "bye" | "ping" | "pong");
            assert_eq!(frame.is_content(), expected, "{name}");
        }
    }

    #[test]
    fn an_unknown_frame_type_is_refused_rather_than_parsed_as_another() {
        let json = r#"{"v":1,"seq":1,"ts":0,"t":"answer.telepathy","p":{}}"#;
        assert!(serde_json::from_str::<Envelope>(json).is_err());
    }

    /// Write one sample of every frame for the TypeScript side to parse.
    ///
    /// Not a test of behaviour: it is the mechanism that keeps `wire.ts`
    /// honest. Run with `cargo test -- --ignored write_wire_fixtures` after
    /// changing any shape above, and commit what it writes.
    #[test]
    #[ignore = "writes files; run deliberately after changing a frame shape"]
    fn write_wire_fixtures() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../packages/mirror-protocol/fixtures");
        std::fs::create_dir_all(&root).expect("fixtures directory");

        for (name, frame) in every_frame() {
            let envelope = Envelope::new(1, 1_756_771_200_000, frame);
            let json = serde_json::to_string_pretty(&envelope).expect("serialise");
            std::fs::write(root.join(format!("{name}.json")), format!("{json}\n"))
                .expect("write fixture");
        }
    }
}
