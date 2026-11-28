use crate::audio::frame::level_dbfs;
use crate::config::{VadBackendKind, VadConfig};

use super::{SpeechState, VadBackend, VadDecision, VadProbability};

#[derive(Debug)]
pub struct EnergyBackend;

impl VadBackend for EnergyBackend {
    fn reset(&mut self) {}

    fn process(&mut self, samples: &[f32], _sample_rate: u32) -> VadProbability {
        let level = level_dbfs(samples);
        VadProbability::clamped(if level.is_finite() { 1.0 } else { 0.0 }, level)
    }

    fn version(&self) -> &'static str {
        "energy_dbfs_hysteresis"
    }
}

#[derive(Debug)]
pub struct Vad {
    config: VadConfig,
    backend: EnergyBackend,
    state: SpeechState,
    /// Milliseconds spent above the speech threshold while silent.
    rising_ms: u32,
    /// Milliseconds spent below the silence threshold while speaking.
    falling_ms: u32,
}

impl Vad {
    pub fn new(config: VadConfig) -> Self {
        Self {
            config,
            backend: EnergyBackend,
            state: SpeechState::Silent,
            rising_ms: 0,
            falling_ms: 0,
        }
    }

    pub const fn state(&self) -> SpeechState {
        self.state
    }

    pub const fn backend(&self) -> VadBackendKind {
        self.config.backend
    }

    pub fn backend_version(&self) -> &'static str {
        self.backend.version()
    }

    /// Feed one frame. `frame_ms` is how long the frame covers.
    pub fn process(&mut self, samples: &[f32], frame_ms: u32) -> VadDecision {
        let probability = self.backend.process(samples, 16_000);
        let level = probability.level_dbfs;

        if matches!(self.config.backend, VadBackendKind::Disabled) || !self.config.enabled {
            // Disabled VAD treats everything as speech: better to transcribe
            // silence than to drop a quietly spoken sentence.
            let changed = self.state != SpeechState::Speaking;
            self.state = SpeechState::Speaking;
            return VadDecision {
                state: self.state,
                level_dbfs: level,
                changed,
            };
        }

        let changed = match self.state {
            SpeechState::Silent => {
                if level >= self.config.speech_threshold_dbfs {
                    self.rising_ms = self.rising_ms.saturating_add(frame_ms);
                } else {
                    self.rising_ms = 0;
                }

                if self.rising_ms >= self.config.min_speech_ms {
                    self.state = SpeechState::Speaking;
                    self.rising_ms = 0;
                    self.falling_ms = 0;
                    true
                } else {
                    false
                }
            }
            SpeechState::Speaking => {
                if level <= self.config.silence_threshold_dbfs {
                    self.falling_ms = self.falling_ms.saturating_add(frame_ms);
                } else {
                    self.falling_ms = 0;
                }

                if self.falling_ms >= self.config.hangover_ms {
                    self.state = SpeechState::Silent;
                    self.rising_ms = 0;
                    self.falling_ms = 0;
                    true
                } else {
                    false
                }
            }
        };

        VadDecision {
            state: self.state,
            level_dbfs: level,
            changed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME_MS: u32 = 20;

    fn config() -> VadConfig {
        VadConfig {
            enabled: true,
            backend: VadBackendKind::Energy,
            speech_threshold_dbfs: -38.0,
            silence_threshold_dbfs: -45.0,
            min_speech_ms: 120,
            hangover_ms: 420,
            pre_roll_ms: 240,
            max_span_ms: 8_000,
        }
    }

    /// A frame at roughly the requested level.
    fn tone(dbfs: f32) -> Vec<f32> {
        let amplitude = 10f32.powf(dbfs / 20.0);
        (0..320)
            .map(|i| if i % 2 == 0 { amplitude } else { -amplitude })
            .collect()
    }

    fn silence() -> Vec<f32> {
        vec![0.0; 320]
    }

    #[test]
    fn a_quiet_room_is_never_speech() {
        let mut vad = Vad::new(config());
        for _ in 0..100 {
            assert!(!vad.process(&silence(), FRAME_MS).is_speech());
        }
    }

    #[test]
    fn speech_starts_only_after_the_minimum_duration() {
        let mut vad = Vad::new(config());
        let loud = tone(-20.0);

        // 120ms of minimum at 20ms per frame is six frames; the sixth is the
        // one that crosses.
        for frame in 1..6 {
            assert!(
                !vad.process(&loud, FRAME_MS).is_speech(),
                "frame {frame} should still be below the minimum"
            );
        }

        let decision = vad.process(&loud, FRAME_MS);
        assert!(decision.is_speech());
        assert!(
            decision.changed,
            "the crossing frame reports the transition"
        );
    }

    #[test]
    fn a_single_loud_transient_does_not_open_a_segment() {
        let mut vad = Vad::new(config());
        // A door closing: one loud frame, then quiet again.
        assert!(!vad.process(&tone(-6.0), FRAME_MS).is_speech());
        for _ in 0..10 {
            assert!(!vad.process(&silence(), FRAME_MS).is_speech());
        }
    }

    #[test]
    fn speech_survives_a_pause_shorter_than_the_hangover() {
        let mut vad = Vad::new(config());
        let loud = tone(-20.0);
        for _ in 0..6 {
            vad.process(&loud, FRAME_MS);
        }
        assert!(vad.process(&loud, FRAME_MS).is_speech());

        // 400ms of silence is inside the 420ms hangover: still speaking.
        for _ in 0..20 {
            assert!(vad.process(&silence(), FRAME_MS).is_speech());
        }
    }

    #[test]
    fn speech_ends_once_the_hangover_expires() {
        let mut vad = Vad::new(config());
        let loud = tone(-20.0);
        for _ in 0..6 {
            vad.process(&loud, FRAME_MS);
        }

        let mut ended = false;
        for _ in 0..40 {
            if vad.process(&silence(), FRAME_MS).changed {
                ended = true;
                break;
            }
        }
        assert!(ended, "speech should end after the hangover");
        assert_eq!(vad.state(), SpeechState::Silent);
    }

    #[test]
    fn a_level_between_the_thresholds_does_not_chatter() {
        let mut vad = Vad::new(config());
        // -41 dBFS is above the silence threshold and below the speech one:
        // whatever state we are in, it should hold.
        let between = tone(-41.0);

        for _ in 0..50 {
            let decision = vad.process(&between, FRAME_MS);
            assert!(!decision.changed);
            assert!(!decision.is_speech());
        }
    }

    #[test]
    fn disabled_vad_passes_everything_through_as_speech() {
        let mut config = config();
        config.enabled = false;
        let mut vad = Vad::new(config);

        assert!(vad.process(&silence(), FRAME_MS).is_speech());
    }

    #[test]
    fn disabled_backend_passes_everything_through_as_speech() {
        let mut config = config();
        config.backend = VadBackendKind::Disabled;
        let mut vad = Vad::new(config);

        assert!(vad.process(&silence(), FRAME_MS).is_speech());
    }

    #[test]
    fn the_reported_level_is_the_frame_level() {
        let mut vad = Vad::new(config());
        let decision = vad.process(&tone(-20.0), FRAME_MS);
        assert!(
            (decision.level_dbfs - -20.0).abs() < 0.1,
            "level was {}",
            decision.level_dbfs
        );
    }
}
