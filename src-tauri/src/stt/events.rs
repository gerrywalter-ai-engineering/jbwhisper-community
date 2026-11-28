//! Transcript events.
//!
//! Every event carries the source it came from. The interviewer's voice on
//! system audio and the candidate's on the microphone are separate transcripts,
//! and merging them would make the conversation model's job impossible.

use serde::{Deserialize, Serialize};

use crate::audio::AudioSource;
use crate::speaker::{AttributionRevision, SpeakerAttribution};
use crate::stt::transcript::TranscriptRevision;

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// Text the provider is still revising.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptPartial {
    pub source: AudioSource,
    pub text: String,
    /// Milliseconds on the audio engine's timeline where this utterance began.
    pub started_at_ms: u64,
    /// Milliseconds on the same timeline when the text arrived.
    pub received_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<SpeakerAttribution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap_group: Option<u64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub attribution_pending: bool,
    #[serde(default, skip_serializing_if = "AttributionRevision::is_zero")]
    pub attribution_revision: AttributionRevision,
}

/// Text the provider has committed to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptFinal {
    pub source: AudioSource,
    pub text: String,
    pub started_at_ms: u64,
    pub received_at_ms: u64,
    /// Always true. Present so the renderer can discriminate on the field, the
    /// way the specification describes.
    #[serde(rename = "final")]
    pub final_: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<SpeakerAttribution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap_group: Option<u64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub attribution_pending: bool,
    #[serde(default, skip_serializing_if = "AttributionRevision::is_zero")]
    pub attribution_revision: AttributionRevision,
}

/// Connection state, surfaced so the UI can be honest about what is happening
/// instead of showing a stale transcript from a socket that died.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Connecting,
    Ready,
    Reconnecting,
    Closed,
    /// Every configured model failed. Nothing is transcribing.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TranscriptEvent {
    Partial(TranscriptPartial),
    Final(TranscriptFinal),
    /// Identity-only correction of an already committed segment.
    AttributionCorrected(crate::stt::TranscriptSegment),
    /// The provider's own endpointing noticed speech. Used for segment
    /// boundaries, never for deciding what was meant.
    SpeechStarted {
        source: AudioSource,
        at_ms: u64,
    },
    SpeechStopped {
        source: AudioSource,
        at_ms: u64,
    },
    State {
        source: AudioSource,
        state: SessionState,
        provider: String,
        model: String,
        /// Why, when the state is unwelcome.
        message: Option<String>,
    },
}

/// Internal delivery envelope pairing an event with the exact transcript
/// revisions observed by ingestion. This type is deliberately not serialized:
/// renderer-facing Tauri events continue to use `TranscriptEvent` unchanged.
#[derive(Debug, Clone)]
pub struct StampedTranscriptEvent {
    pub event: TranscriptEvent,
    pub transcript_revision: u64,
    pub source_revision: u64,
    pub attribution_revision: AttributionRevision,
}

impl StampedTranscriptEvent {
    pub const fn new(event: TranscriptEvent, revision: TranscriptRevision) -> Self {
        Self {
            event,
            transcript_revision: revision.transcript_revision,
            source_revision: revision.source_revision,
            attribution_revision: revision.attribution_revision,
        }
    }
}

impl TranscriptEvent {
    pub const fn source(&self) -> AudioSource {
        match self {
            Self::Partial(partial) => partial.source,
            Self::Final(final_) => final_.source,
            Self::AttributionCorrected(segment) => segment.source,
            Self::SpeechStarted { source, .. }
            | Self::SpeechStopped { source, .. }
            | Self::State { source, .. } => *source,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partials_and_finals_are_distinguishable_in_json() {
        let partial = TranscriptEvent::Partial(TranscriptPartial {
            source: AudioSource::System,
            text: "could you explain".into(),
            started_at_ms: 1_000,
            received_at_ms: 1_240,
            speaker: None,
            overlap_group: None,
            attribution_pending: false,
            attribution_revision: AttributionRevision::default(),
        });
        let value = serde_json::to_value(&partial).expect("serialises");
        assert_eq!(value["kind"], "partial");
        assert_eq!(value["source"], "system");
        assert_eq!(value["text"], "could you explain");
    }

    #[test]
    fn a_final_says_so_on_the_wire() {
        let event = TranscriptEvent::Final(TranscriptFinal {
            source: AudioSource::Microphone,
            text: "yes".into(),
            started_at_ms: 0,
            received_at_ms: 10,
            final_: true,
            speaker: None,
            overlap_group: None,
            attribution_pending: false,
            attribution_revision: AttributionRevision::default(),
        });
        let value = serde_json::to_value(&event).expect("serialises");
        assert_eq!(value["kind"], "final");
        assert_eq!(value["final"], true);
    }

    #[test]
    fn every_event_reports_its_source() {
        let event = TranscriptEvent::State {
            source: AudioSource::Aux,
            state: SessionState::Reconnecting,
            provider: "openai".into(),
            model: "gpt-4o-transcribe".into(),
            message: Some("connection reset".into()),
        };
        assert_eq!(event.source(), AudioSource::Aux);
    }
}
