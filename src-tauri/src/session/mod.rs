//! Session memory.
//!
//! Everything that happened in this interview, written to disk as it happens.
//! A crash ninety minutes in must not take the transcript with it, so events
//! are appended one JSON line at a time and flushed immediately: a truncated
//! tail costs one event rather than the session.
//!
//! The model reaches into this through the tools in phase 6 rather than having
//! the whole session pasted into every prompt. That is the difference between
//! memory the model can consult and a transcript it has to wade through.

//! A session log has no closing marker, deliberately: writing one would make a
//! crash indistinguishable from a session that is still running. [`recovery`]
//! tells them apart by what a log holds rather than by a flag.

pub mod archive;
pub mod carry;
pub mod recovery;
pub mod repo;
pub mod store;
pub mod workspace;

pub use archive::{archive, ArchivedInterview};
pub use recovery::{recoverable, Recoverable};
pub use repo::InterviewRepo;
pub use store::{SessionEvent, SessionStore};
