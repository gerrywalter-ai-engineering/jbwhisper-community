//! Training Mode.
//!
//! The live interview path answers questions. Training Mode does the opposite:
//! it listens to a question, waits for the candidate to answer it in their own
//! words, and files that exchange in the vault so the *next* interview can be
//! grounded in it.
//!
//! ```text
//!   transcript ─► understanding ─┬─ live ─────► answer the question
//!                                └─ training ─► pair ─► review ─► vault ─► index
//! ```
//!
//! It is a mode, not a fork. Audio, transcription and understanding are the same
//! subsystems running the same way; the only thing training changes is what
//! happens once a question has been understood. With training off, every line of
//! the answer pipeline behaves exactly as it did before this module existed.
//!
//! The safety property is where the output lands. A trained entry holds words
//! the candidate said with their own voice, captured from the microphone
//! channel, so it is filed as their own history and may ground a personal claim
//! — unlike an answer this application generated, which is filed elsewhere and
//! may not. [`crate::ingest::training`] documents that boundary in full.
//!
//! What a capture is *allowed* to become is decided in one place, [`kinds`],
//! because the same recording means different things depending on why it was
//! made: an answer given in a mock interview is the candidate's own history,
//! and a passage read aloud from a script is their delivery of somebody else's
//! sentences. [`store`] holds each session's own files — its settings, its
//! transcript, and later its analysis and report — and writes nothing at all
//! outside a running session.
//!
//! Calibration is the same machinery with the question coming from
//! [`scripts`] rather than from an interviewer: [`calibration`] drives the set,
//! [`comparison`] says what the candidate did with the text, and [`pace`]
//! measures the timing of it from the transcript's own stamps. [`preflight`]
//! answers, before any of that starts, whether it can work at all.
//!
//! What a model makes of a finished pair is [`analysis`]: one call after the
//! pair closes that answers every question specification §7 step 5 asks —
//! including which folder it belongs in, so a training pair costs one model
//! call rather than two. It never rewrites the sample, and a failure sends the
//! pair to review rather than dropping it.
//!
//! Guided training is the same machinery again with the question coming from a
//! model. [`store`]'s coverage record says what has actually been asked,
//! [`readiness`] turns that into how ready each category is and what is missing
//! from it, [`plan`] turns *that* into the session to run next, [`questions`]
//! asks a model for the questions themselves — there is no bank, and a provider
//! failure is an error somebody sees — and [`guided`] puts them in front of the
//! candidate one at a time.
//!
//! Phase 6 puts the two halves of a real interview back together.
//! [`followup`] is the one model call that reads the question just asked and
//! the answer just given and writes the question an interviewer who had
//! listened would ask next — which is what makes [`simulation`] a conversation
//! rather than eight unrelated questions read out in order, and what supplies
//! a challenge in [`drills`], where the same question is worked through at
//! three lengths, for three audiences, or under §9.4's named pressures.
//! [`improvement`] closes the loop specification §8 describes and names its
//! trap: the delta between the wording somebody was given and the wording they
//! would actually use is measured, deterministically, on the axes the voice
//! profile is built from — and only the version a person changed is ever
//! learned from.
//!
//! What a person may do to all of it afterwards is [`data`]: export it, put it
//! back, delete one session or every session, and let
//! `session_retention_days` remove what it is allowed to. Two rules hold there
//! and both are enforced rather than promised — nothing outside
//! `<data_dir>/training/` is ever deleted, and clearing the training data does
//! not quietly take the voice profile with it.
//!
//! What a session came to is [`report`], written once at stop into the session's
//! own directory so it can still be shown next month, and [`metrics`] is the
//! same arithmetic widened to the whole system — specification §18, whose first
//! line is that these numbers exist to improve the machinery rather than to
//! grade the person. Both read [`store`]'s record of what was actually *asked*,
//! which is the one thing the coverage record cannot say: coverage gains an
//! entry when an answer arrives, so a question put into silence leaves no trace
//! in it at all.

pub mod analysis;
pub mod calibration;
pub mod comparison;
pub mod data;
pub mod drills;
pub mod evidence;
pub mod followup;
pub mod guided;
pub mod harvest;
pub mod improvement;
pub mod kinds;
pub mod metrics;
pub mod pace;
pub mod pairing;
pub mod plan;
pub mod preflight;
pub mod questions;
pub mod readiness;
pub mod report;
pub mod revisit;
pub mod scripts;
pub mod session;
pub mod simulation;
pub mod store;

pub use analysis::AnalysisRequest;
pub use calibration::{
    latest_summary, CalibrationResult, CalibrationRun, CalibrationStep, CalibrationSummary,
};
pub use data::{ExportedSession, TrainingExport, TrainingImport};
pub use drills::{
    DrillAudience, DrillKind, DrillPressure, DrillResult, DrillRun, DrillStep, DrillStepPlan,
    DrillSummary,
};
pub use followup::FollowUpRequest;
pub use guided::GuidedRun;
pub use harvest::HarvestedPair;
pub use improvement::StyleDelta;
pub use kinds::{evidence_eligible, voice_eligible, CaptureKind, Speaker};
pub use metrics::{SessionMetrics, SystemMetrics, TrainingMetrics, VoiceMetrics};
pub use pairing::{CloseReason, ConfidenceBreakdown, PairCandidate, Pairing, QuestionReading};
pub use plan::{TrainingPlan, TrainingPlanItem};
pub use preflight::{
    preflight, PreflightCheck, PreflightCheckId, PreflightProblem, PreflightState,
    TrainingPreflight,
};
pub use questions::{SelectionReason, TrainingQuestion};
pub use readiness::{CategoryProgress, CategoryReadiness, ReadinessLevel, Shortfall};
pub use report::{ProfileSnapshot, TrainingReport};
pub use revisit::Revisitable;
pub use scripts::{CalibrationKind, CalibrationScript};
pub use session::{
    candidate_may_save, training_modes, voice_sample_for, PairAnalysis, PairCapture,
    PairEditRecord, ReviewedPair, SaveDestination, TrainingMode, TrainingModeInfo, TrainingOptions,
    TrainingSession, TrainingStatus, PAIR_EVENT, STATUS_EVENT,
};
pub use simulation::Turn;
pub use store::{
    AskedQuestion, CoverageEntry, CoverageRecord, QuestionOutcome, QuestionRecord, StoredSession,
    TrainingSessionRef, TrainingStore,
};
