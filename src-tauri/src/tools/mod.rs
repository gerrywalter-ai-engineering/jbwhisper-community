//! The local retrieval tool server.
//!
//! The model never touches the filesystem. It asks for a search or a named
//! note, and this layer decides whether that is allowed, resolves it inside the
//! vault boundary, runs it under a timeout, and hands back text.
//!
//! ```text
//!   model ──► tool call (untrusted JSON)
//!                │
//!                ├─ is this a tool we published?
//!                ├─ are the arguments the right shape?
//!                ├─ does this path resolve inside the vault?
//!                ├─ clamp the limits
//!                └─ run it under a timeout
//!                │
//!             text ──► model
//! ```
//!
//! A refusal comes back as a result the model can read rather than an error
//! that aborts the turn. "That note does not exist" is something it can act on;
//! a dropped turn during an interview is not.

pub mod executor;
pub mod spec;

pub use executor::{execute, ToolCall, ToolOutcome};
pub use spec::{definitions, responses_definitions, ToolName};
