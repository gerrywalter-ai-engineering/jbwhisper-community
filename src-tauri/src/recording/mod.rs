//! Local recording.
//!
//! ```text
//!   audio broadcast ─► segment writers ─► *.pcm + segments.jsonl
//!   screen timer    ─► frame writer    ─► frames/*.jpg + frames.jsonl
//!                                              │
//!                                        stop  ▼
//!                                     merge ─► *.wav ─► validate ─► complete.json
//! ```
//!
//! Everything stays on this machine. Nothing here talks to a provider.
//!
//! The shape is chosen for the failure that actually happens: a ninety-minute
//! interview interrupted at minute eighty-nine. Segments are raw PCM, which has
//! no header to be made wrong by a crash; the manifest is append-only; and the
//! merge that turns them into a playable file reads without consuming, so it
//! can be run again. Recovery is therefore the ordinary path with one extra
//! step — pick up the segments the manifest never got to mention — rather than
//! a separate mode that only runs when something has already gone wrong.
//!
//! Raw segments are never deleted on their own. They are the only copy of an
//! interview that cannot be recorded twice.

pub mod merge;
pub mod recorder;
pub mod screen;
pub mod segments;
pub mod wav;

pub use merge::{cleanup, unfinished, Completion, MergedTrack};
pub use recorder::{Recorder, RecordingStatus};
pub use segments::{SegmentRecord, SegmentWriter};
pub use wav::Format;
