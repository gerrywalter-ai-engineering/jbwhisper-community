//! Chat-completions client for every non-realtime model role.
//!
//! One place that knows how to talk to a provider, so the phases above it —
//! conversation intelligence, the retrieval planner, the evidence judge, the
//! answer engine — express themselves in roles and schemas rather than in HTTP.
//!
//! Two rules it enforces on their behalf:
//!
//! * **Structured output is validated locally.** A model that returns something
//!   the schema rejects is retried, then failed over. It is never patched up
//!   with invented defaults, because a fabricated `needs_rag: false` is
//!   indistinguishable from a real one downstream.
//! * **A failure is a failure.** When the primary, its fallback and the global
//!   fallback role have all failed, the caller gets an error. There is no
//!   canned reply.

pub mod breaker;
pub mod client;
pub mod cost;
pub mod local;
pub mod reliability;
pub mod responses;

pub use breaker::{Breakers, CircuitState, CircuitStatus};
pub use client::{
    ChatMessage, ChatRequest, ChatRole, JsonSchema, LlmClient, LlmUsage, OutboundDispatchAuthority,
};
pub use reliability::{Failure, FailureKind};
pub use responses::{HostedResponse, ResponsesClient, ResponsesToolHandler};
