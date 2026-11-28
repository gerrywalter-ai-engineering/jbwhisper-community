//! Conversation intelligence.
//!
//! The first place in the pipeline where a model decides what something
//! *means*. Everything before it — capture, resampling, VAD, transcription —
//! moves signal around. This asks: is that a question yet, and what would
//! answering it take?
//!
//! No regex, keyword list or heuristic is the authority here. The model's
//! reply is validated against a schema and rejected if it does not fit; it is
//! never patched up with defaults, because an invented `needs_rag: false` is
//! indistinguishable from a real one by the time the retrieval planner sees it.

pub mod engine;
pub mod routing;
pub mod state;

pub use engine::{
    state_request, ConversationEngine, ConversationTelemetry, SemanticQuestionEvent, SYSTEM_PROMPT,
};
pub use routing::{QuestionRoutingDecision, QuestionRoutingPolicy};
pub use state::{
    AskedQuestion, Complexity, Intent, InterviewState, QuestionStatus, ScreenFidelity,
    SpecialistKind, UnderstandingSnapshot, VersionedState,
};

pub mod memory;
