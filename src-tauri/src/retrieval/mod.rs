//! Agentic retrieval.
//!
//! The layer that decides what evidence an answer needs and goes and gets it.
//! Deliberately *not* question → top-k chunks → append → answer: a model plans
//! the search, sees what came back, and decides whether to look again.
//!
//! ```text
//!   question ─► planner (LLM) ─► queries
//!                   │
//!                   ▼
//!             local tools ─► candidates
//!                   │
//!                   ▼
//!            judge (LLM) ─► enough? ──no──► another search
//!                   │
//!                  yes
//!                   ▼
//!             selected evidence
//! ```
//!
//! Local code finds candidates. The model decides what matters. Neither does
//! the other's job.

pub mod engine;
pub mod fusion;
pub mod judge;
pub mod kind;
pub mod plan;
pub mod planner;
#[path = "loop_.rs"]
pub mod retrieval_loop;
pub mod speculative;

pub use engine::{retrieve, RetrievalOutcome};
pub use fusion::{Candidate, Retriever};
pub use judge::{judge, EvidenceJudgement};
pub use plan::{AnswerMode, RetrievalPlan};
pub use planner::{plan, plan_request, tool_calls, with_tools};
pub use retrieval_loop::{run, run_grounded_review, RetrievalPass, RetrievalResult};
pub use speculative::{PreparationLease, Speculation, SpeculationStats};

pub mod overview;
