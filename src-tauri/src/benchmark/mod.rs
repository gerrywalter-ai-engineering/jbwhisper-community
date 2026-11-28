//! Latency measurement.
//!
//! Eight gaps, each one something a person actually waits through. Time to
//! *first* token wherever it applies: someone reading an answer aloud can start
//! on the first clause, and measuring to the last one would report a number
//! nobody experiences.
//!
//! Three decisions worth knowing about:
//!
//! * **Percentiles are nearest-rank.** Every figure is a duration some request
//!   genuinely took, not an interpolation between two of them.
//! * **The sample count travels with every number.** A p95 over six samples is
//!   the slowest of six, and the report says so in those words rather than
//!   printing a tick.
//! * **Targets are targets, not thresholds that fail a build.** A missed number
//!   is information about this machine, this model and this network. Turning it
//!   red would mean the suite fails when somebody's wifi is slow.
//!
//! Reports stay on this machine. A latency profile says a good deal about how
//! somebody's interviews go.

pub mod recorder;
pub mod series;
pub mod stage;
pub mod store;

pub use recorder::{Benchmarks, Report, Timing};
pub use series::{Series, Summary};
pub use stage::Stage;
pub use store::{list, load, save};
