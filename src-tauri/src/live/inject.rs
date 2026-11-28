//! A GPT-Live agent's voice as one of the application's own audio sources.
//!
//! Training can have Agent 01 speak into System audio and Agent 02 into the
//! Microphone. The frames made here go onto the same channel capture uses, so
//! transcription, understanding, the answer path and the recorder hear an agent
//! exactly as they would hear a person on that source — no loopback cable, no
//! second device.
//!
//! Two things matter to what reads these frames. They must arrive at real-time
//! pace and without gaps, silence included, because transcription closes a turn
//! on a pause it can only see in a continuous stream; the caller feeds a fixed
//! slice per tick for that. And `speech` must behave like the capture VAD's,
//! with a hangover, or every short dip between words would end the turn.

use std::sync::Arc;

use crate::audio::resample::Resampler;
use crate::audio::{AudioFrame, AudioSource};
use crate::config::VadConfig;
use crate::error::Result;
use crate::live::playback::pcm16_to_f32;
use crate::live::protocol::SAMPLE_RATE;

#[derive(Debug)]
pub struct Injector {
    source: AudioSource,
    sample_rate: u32,
    frame_len: usize,
    frame_ms: u32,
    resampler: Resampler,
    resampled: Vec<f32>,
    pending: Vec<f32>,
    threshold_dbfs: f32,
    hangover_ms: u32,
    /// Milliseconds of speech hangover still to run.
    hold_ms: u32,
    emitted: u64,
}

impl Injector {
    /// Frames for `source` at the pipeline's working rate and frame length.
    pub fn new(
        source: AudioSource,
        sample_rate: u32,
        frame_ms: u32,
        vad: &VadConfig,
    ) -> Result<Self> {
        let frame_len = (sample_rate as usize * frame_ms as usize / 1000).max(1);
        Ok(Self {
            source,
            sample_rate,
            frame_len,
            frame_ms,
            resampler: Resampler::new(SAMPLE_RATE, sample_rate)?,
            resampled: Vec::new(),
            pending: Vec::with_capacity(frame_len * 2),
            threshold_dbfs: vad.speech_threshold_dbfs,
            hangover_ms: vad.hangover_ms,
            hold_ms: 0,
            emitted: 0,
        })
    }

    pub fn source(&self) -> AudioSource {
        self.source
    }

    /// PCM16 at 24 kHz in, whole frames out.
    pub fn push(&mut self, pcm16: &[u8]) -> Vec<AudioFrame> {
        let input: Vec<f32> = pcm16_to_f32(pcm16).collect();
        self.resampled.clear();
        if self.resampler.is_passthrough() {
            self.resampled.extend_from_slice(&input);
        } else {
            self.resampler.process(&input, &mut self.resampled);
        }
        self.pending.extend_from_slice(&self.resampled);

        let mut frames = Vec::new();
        while self.pending.len() >= self.frame_len {
            let samples: Arc<[f32]> = Arc::from(&self.pending[..self.frame_len]);
            self.pending.drain(..self.frame_len);

            let level = level_dbfs(&samples);
            if level >= self.threshold_dbfs {
                self.hold_ms = self.hangover_ms.max(self.frame_ms);
            } else {
                self.hold_ms = self.hold_ms.saturating_sub(self.frame_ms);
            }

            let timestamp_ns = self.emitted * 1_000_000_000 / u64::from(self.sample_rate);
            self.emitted += self.frame_len as u64;

            frames.push(AudioFrame {
                source: self.source,
                timestamp_ns,
                sample_rate: self.sample_rate,
                channels: 1,
                samples,
                speech: self.hold_ms > 0,
                level_dbfs: level,
            });
        }
        frames
    }
}

/// RMS level in dBFS, floored so silence is a number rather than -inf.
pub fn level_dbfs(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return -120.0;
    }
    let mean = samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32;
    (10.0 * mean.max(1e-12).log10()).max(-120.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vad() -> VadConfig {
        VadConfig {
            speech_threshold_dbfs: -40.0,
            hangover_ms: 60,
            ..VadConfig::default()
        }
    }

    /// 40 ms of 24 kHz PCM16 at a constant amplitude.
    fn slice(amplitude: i16) -> Vec<u8> {
        std::iter::repeat_n(amplitude.to_le_bytes(), 960)
            .flatten()
            .collect()
    }

    #[test]
    fn forty_milliseconds_become_two_twenty_millisecond_frames_at_the_working_rate() {
        let mut injector = Injector::new(AudioSource::System, 16_000, 20, &vad()).unwrap();
        // The resampler may hold back a few samples at first; over a few slices
        // it settles to exactly two frames per slice.
        let frames: usize = (0..10).map(|_| injector.push(&slice(0)).len()).sum();
        assert!((18..=20).contains(&frames), "{frames}");
        let frame = injector.push(&slice(0)).pop().unwrap();
        assert_eq!(frame.source, AudioSource::System);
        assert_eq!(frame.sample_rate, 16_000);
        assert_eq!(frame.samples.len(), 320);
    }

    #[test]
    fn silence_is_not_speech_and_loud_audio_is() {
        let mut injector = Injector::new(AudioSource::Microphone, 16_000, 20, &vad()).unwrap();
        for _ in 0..5 {
            injector.push(&slice(0));
        }
        assert!(injector.push(&slice(0)).iter().all(|frame| !frame.speech));
        let loud = injector.push(&slice(12_000));
        assert!(loud.iter().any(|frame| frame.speech));
    }

    #[test]
    fn speech_holds_through_a_short_dip_and_ends_after_the_hangover() {
        let mut injector = Injector::new(AudioSource::Microphone, 16_000, 20, &vad()).unwrap();
        for _ in 0..5 {
            injector.push(&slice(12_000));
        }
        // 40 ms of quiet is inside the 60 ms hangover: still speaking.
        let dip = injector.push(&slice(0));
        assert!(dip.first().is_some_and(|frame| frame.speech));
        // Well past it, the turn is over.
        let mut after = Vec::new();
        for _ in 0..5 {
            after.extend(injector.push(&slice(0)));
        }
        assert!(!after.last().unwrap().speech);
    }

    #[test]
    fn silence_has_a_floor() {
        assert_eq!(level_dbfs(&[0.0; 10]), -120.0);
        assert!(level_dbfs(&[0.5; 10]) > -10.0);
        assert_eq!(level_dbfs(&[]), -120.0);
    }
}
