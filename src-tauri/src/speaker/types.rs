use std::fmt;

use serde::{Deserialize, Serialize};

use crate::audio::AudioSource;

/// Stable identity assigned within a session.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SpeakerId(pub String);

impl SpeakerId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SpeakerId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeakerRole {
    Candidate,
    Interviewer,
    Host,
    #[default]
    Unknown,
}

impl fmt::Display for SpeakerRole {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = match self {
            Self::Candidate => "candidate",
            Self::Interviewer => "interviewer",
            Self::Host => "host",
            Self::Unknown => "unknown",
        };
        formatter.write_str(value)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttributionMethod {
    EnrolledVoice,
    SessionCluster,
    SourcePrior,
    SemanticResolution,
    /// Deterministic labels may enter only through test builds and fixtures.
    #[cfg(any(test, feature = "test-audio"))]
    TestGroundTruth,
    #[default]
    Unknown,
}

/// Monotonic revision of identity metadata, independent of transcript text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AttributionRevision(pub u64);

impl AttributionRevision {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }

    pub const fn is_zero(&self) -> bool {
        self.0 == 0
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeakerAttribution {
    pub speaker_id: SpeakerId,
    pub display_name: Option<String>,
    pub role: SpeakerRole,
    /// Transport on which this observation arrived. It is evidence, not
    /// identity: the same speaker can appear on several sources and vice versa.
    pub source: AudioSource,
    pub acoustic_confidence: f32,
    pub role_confidence: f32,
    pub method: AttributionMethod,
    pub revision: AttributionRevision,
}

/// Exact source-only labels used before speaker attribution existed.
///
/// This deliberately returns an untyped string. A missing attribution remains
/// `None`; the legacy word "candidate" must never manufacture a Candidate role.
pub const fn degraded_source_label(
    source: AudioSource,
    questions_from: AudioSource,
) -> &'static str {
    if matches!(
        (source, questions_from),
        (AudioSource::System, AudioSource::System)
            | (AudioSource::Microphone, AudioSource::Microphone)
            | (AudioSource::Aux, AudioSource::Aux)
    ) {
        return "interviewer";
    }

    match source {
        AudioSource::Microphone => "candidate",
        AudioSource::System | AudioSource::Aux => "other",
    }
}

/// Exact historical labels used by session recovery and markdown ingestion.
pub const fn degraded_session_source_label(source: AudioSource) -> &'static str {
    match source {
        AudioSource::System => "interviewer",
        AudioSource::Microphone => "me",
        AudioSource::Aux => "other",
    }
}

/// Label presented to prompt-facing transcript renderers.
///
/// Attributed turns include identity, transport, and role. With no attribution
/// the byte-for-byte legacy source-only label is returned.
pub fn attributed_transcript_label(
    source: AudioSource,
    attribution: Option<&SpeakerAttribution>,
    questions_from: AudioSource,
) -> String {
    attribution.map_or_else(
        || degraded_source_label(source, questions_from).to_owned(),
        |speaker| format!("{}, {}, {}", speaker.speaker_id, source, speaker.role),
    )
}

pub fn attributed_session_label(
    source: AudioSource,
    attribution: Option<&SpeakerAttribution>,
) -> String {
    attributed_label_with_fallback(source, attribution, degraded_session_source_label(source))
}

pub fn attributed_recovery_label(
    source: AudioSource,
    attribution: Option<&SpeakerAttribution>,
) -> String {
    attributed_label_with_fallback(source, attribution, source.as_str())
}

/// Whether a transcript segment may support candidate-history claims.
///
/// Speaker attribution is authoritative when present. Source-only fallback is
/// retained only for legacy lines that predate attribution.
pub fn is_candidate_session_evidence(
    source: AudioSource,
    attribution: Option<&SpeakerAttribution>,
    questions_from: AudioSource,
) -> bool {
    attribution.map_or_else(
        || degraded_source_label(source, questions_from) == "candidate",
        |speaker| speaker.role == SpeakerRole::Candidate,
    )
}

/// Predicate for rendered session labels after tool output has been bounded.
///
/// Accepts both the legacy `[candidate]` label and attributed labels such as
/// `[speaker_1, microphone, candidate]`.
pub fn session_label_is_candidate_evidence(label: &str) -> bool {
    let label = label.trim();
    label == "candidate"
        || label
            .rsplit(',')
            .next()
            .is_some_and(|role| role.trim() == "candidate")
}

fn attributed_label_with_fallback(
    source: AudioSource,
    attribution: Option<&SpeakerAttribution>,
    fallback: &str,
) -> String {
    attribution.map_or_else(
        || fallback.to_owned(),
        |speaker| format!("{}, {}, {}", speaker.speaker_id, source, speaker.role),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attribution(source: AudioSource, id: &str) -> SpeakerAttribution {
        SpeakerAttribution {
            speaker_id: SpeakerId::new(id),
            display_name: None,
            role: SpeakerRole::Interviewer,
            source,
            acoustic_confidence: 0.91,
            role_confidence: 0.83,
            method: AttributionMethod::TestGroundTruth,
            revision: AttributionRevision::new(4),
        }
    }

    #[test]
    fn role_aware_label_carries_identity_transport_and_role() {
        assert_eq!(
            attributed_transcript_label(
                AudioSource::System,
                Some(&attribution(AudioSource::System, "speaker_2")),
                AudioSource::System,
            ),
            "speaker_2, system, interviewer"
        );
    }

    #[test]
    fn degraded_labels_are_byte_for_byte_compatible() {
        assert_eq!(
            attributed_transcript_label(AudioSource::Microphone, None, AudioSource::System,),
            "candidate"
        );
        assert_eq!(degraded_session_source_label(AudioSource::Microphone), "me");
    }

    #[test]
    fn transport_is_not_identity() {
        let one_on_system = attribution(AudioSource::System, "speaker_1");
        let one_on_microphone = attribution(AudioSource::Microphone, "speaker_1");
        let two_on_system = attribution(AudioSource::System, "speaker_2");

        assert_eq!(one_on_system.speaker_id, one_on_microphone.speaker_id);
        assert_ne!(one_on_system.speaker_id, two_on_system.speaker_id);
        assert_eq!(one_on_system.source, two_on_system.source);
    }

    #[test]
    fn test_ground_truth_is_available_only_to_test_builds() {
        let json = serde_json::to_string(&AttributionMethod::TestGroundTruth)
            .expect("test method serializes inside the test harness");
        assert_eq!(json, "\"test_ground_truth\"");
    }
}
