//! Test-only audio harness for deterministic conversation fixtures.
//!
//! This module is compiled only for Rust tests and the explicit `test-audio`
//! feature. Production config and IPC do not expose it.

pub mod manifest;
pub mod mixer;
pub mod source;

pub use manifest::{EchoSpec, FixtureEvent, FixtureManifest, FixtureSpeaker};
pub use mixer::{MixedSource, TimelineMixer};
pub use source::WavTrack;
