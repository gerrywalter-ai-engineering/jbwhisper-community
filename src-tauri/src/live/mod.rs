//! GPT-Live: OpenAI's full-duplex voice model.
//!
//! ```text
//!  question source ─► 24 kHz PCM16 ─► wss://…/v1/live/sessions ─► output transcript
//!  (system or mic)                         │        ▲                   │
//!                                          ▼        │                   ▼
//!                               delegation.created  commentary     answer box
//!                                          └─► vault ┘            (answer://*)
//! ```
//!
//! The classic answer path waits for a finished question, understands it,
//! retrieves, and then streams. GPT-Live listens and speaks at once, so its
//! first words exist while the question is still ending — which is the whole
//! reason to offer it. It is an alternative, selected in settings; nothing
//! about the classic path changes when it is off.
//!
//! * [`protocol`] — the wire format, as pure functions.
//! * [`turns`] — two overlapping transcripts into discrete answers.
//! * [`session`] — one WebSocket session.
//! * [`engine`] — the interview answerer and the training duplex.
//! * [`floor`] — in training, nobody speaks until the other agent has finished.
//! * [`ground`] — the answering agent searches the vault within 300/900 ms, and is
//!   briefed on the candidate from the vault before the first question.
//! * [`inject`] — an agent's voice as one of the application's own audio sources.
//! * [`playback`] — an agent's voice on a speaker.
//! * [`conversation`] — one training interview's turns: drafts, hand-offs, history.
//! * [`prethink`] — in training, Agent 02 drafts while Agent 01 asks and speaks
//!   only after Agent 01 has finished, with the prepared answer.

pub mod audio_test;
pub mod catcher;
pub mod conversation;
pub mod draft;
pub mod engine;
pub mod floor;
pub mod ground;
pub mod inject;
pub mod media;
pub mod playback;
pub mod prethink;
pub mod protocol;
pub mod session;
pub mod turns;
pub mod voices;

pub use engine::{
    DuplexCandidate, JobBrief, LiveManager, LiveMode, LiveStatus, LiveTelemetry, Opening,
};
pub use session::LiveSession;
