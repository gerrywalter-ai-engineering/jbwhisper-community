//! Native audio capture.
//!
//! ```text
//!  WASAPI device ─► capture callback ─► lock-free ring ─► drain task
//!                                                            │
//!                                        downmix ─► resample ─┤
//!                                                            ▼
//!                                           fixed frames ─► VAD ─► broadcast
//! ```
//!
//! The division of labour is deliberate. The callback runs on a driver thread
//! with a hard deadline and does nothing but convert and enqueue. Everything
//! that could take an unpredictable amount of time — resampling, framing,
//! publishing — happens on the other side of a ring buffer that cannot block
//! the driver.
//!
//! Nothing in here interprets what was said. VAD reports that somebody is
//! speaking; whether it was a question, and what kind, is a model's job.

pub mod capture;
pub mod devices;
pub mod engine;
pub mod frame;
pub mod resample;
pub mod vad;

pub use engine::{AudioEngine, AudioTelemetry, SourceTelemetry};
pub use frame::{speaker_label, AudioFrame, AudioSource};
