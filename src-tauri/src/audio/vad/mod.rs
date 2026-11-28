//! Voice activity detection.
//!
//! This is signal processing and nothing more. It may say *whether* somebody is
//! speaking; it must never be asked what they meant, whether they asked a
//! question, or whether a question has finished. Those are semantic judgements
//! and they belong to a model.
//!
//! Phase 2 splits the old energy detector from the speech-span lifecycle. The
//! capture callback still only enqueues samples; backend inference and span
//! bookkeeping live after resampling/framing.

mod energy;
pub mod segmenter;

pub use energy::Vad;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeechState {
    Silent,
    Speaking,
}

#[derive(Debug, Clone, Copy)]
pub struct VadDecision {
    pub state: SpeechState,
    pub level_dbfs: f32,
    /// True on the frame where the state flipped, so callers can open or close
    /// a segment without tracking the previous value themselves.
    pub changed: bool,
}

impl VadDecision {
    pub const fn is_speech(&self) -> bool {
        matches!(self.state, SpeechState::Speaking)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VadProbability {
    pub speech: f32,
    pub level_dbfs: f32,
}

impl VadProbability {
    pub fn clamped(speech: f32, level_dbfs: f32) -> Self {
        Self {
            speech: speech.clamp(0.0, 1.0),
            level_dbfs,
        }
    }
}

pub trait VadBackend: Send {
    fn reset(&mut self);
    fn process(&mut self, samples: &[f32], sample_rate: u32) -> VadProbability;
    fn version(&self) -> &'static str;
}
