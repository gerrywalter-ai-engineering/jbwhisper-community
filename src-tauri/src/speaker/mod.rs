//! Minimal source and transcript attribution compatibility.
//!
//! This module intentionally does not identify people. VAD remains source-aware
//! signal processing only; speaker recognition, diarization, and enrollment are
//! outside the minimal VAD scope.

mod types;

pub use types::{
    attributed_recovery_label, attributed_session_label, attributed_transcript_label,
    degraded_session_source_label, degraded_source_label, is_candidate_session_evidence,
    session_label_is_candidate_evidence, AttributionMethod, AttributionRevision,
    SpeakerAttribution, SpeakerId, SpeakerRole,
};
