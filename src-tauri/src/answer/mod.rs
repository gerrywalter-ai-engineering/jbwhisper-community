//! The answer engine.
//!
//! The end of the loop: a frontier model reads the fused context and writes
//! something a person can say out loud, streaming so they can start reading it
//! before it is finished.
//!
//! The rule that matters most lives in [`prompt`]. The model may reason freely
//! from what it knows — that is most of what makes an answer good — and may
//! claim the *candidate's* experience only where evidence supports it. A
//! confident invented anecdote is the worst thing this application could
//! produce: fluent, plausible, and repeated aloud by someone who cannot check
//! it.
//!
//! When every configured model fails, the overlay says so. There is no canned
//! answer and no filler phrase, because those would be read aloud too.

pub mod coding;
pub mod diagram;
pub mod engine;
pub mod escalation;
pub mod orchestration;
pub mod orchestrator;
pub mod prompt;
pub mod supervisor;
pub mod tool_handler;
pub mod visible;
pub mod workspace;

pub use coding::{coding_request, CODING_PROMPT};
pub use diagram::{Diagram, DiagramGrammar, DiagramKind, DiagramReady, DIAGRAM_EVENT};
pub use engine::{AnswerEngine, AnswerTelemetry, Generation};
pub use escalation::{
    adjudication, decide, draft, EscalationDecision, EscalationReason, ADJUDICATOR_PROMPT,
};
pub use orchestration::{OrchestrationDecision, SpecialistReport, SpecialistTask};
pub use orchestrator::{answer_question, should_answer, AnswerRun};
pub use prompt::{mode_instruction, user_message, SYSTEM_PROMPT};
pub use supervisor::{RunCancellation, RunHandle, RunSnapshot, RunStatus, RunSupervisor};
pub use tool_handler::RunResponsesToolHandler;
pub use visible::VisibleAnswerClock;
