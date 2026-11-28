//! Audio frames and their source identity.
//!
//! A frame carries where it came from all the way through the pipeline. The
//! interviewer's voice arriving on system audio and the candidate's voice on the
//! microphone are two different conversations, and everything downstream — the
//! transcript, the ticker, the conversation model — depends on not confusing
//! them.

use std::sync::Arc;

use serde::Serialize;

use crate::macros::string_enum;

string_enum! {
    /// Where a frame was captured.
    AudioSource {
        /// Windows output device, captured through WASAPI loopback: everything
        /// the machine plays, which in an interview is the other person.
        System => "system",
        Microphone => "microphone",
        /// Optional third input, e.g. a second interface or a room mic.
        Aux => "aux",
    }
}

/// How a source reads in a transcript shown to a model.
///
/// A product decision, not a model one, and the only place it is made. Three
/// copies of this mapping existed — in the conversation engine, the context
/// package and the answer orchestrator — and each would have had to learn about
/// practice mode separately. The one that was missed would have shown the model
/// a transcript in which nobody asked anything.
///
/// `questions_from` is the source carrying the questions: system audio during a
/// real interview, because that is whatever the machine is playing. Whichever
/// source that is reads as the interviewer. The microphone is the candidate
/// unless it is itself the question source — that is practice mode, where there
/// is no candidate, only somebody rehearsing, and labelling their own voice
/// "candidate" would tell the model the questions came from the person being
/// asked.
pub const fn speaker_label(source: AudioSource, questions_from: AudioSource) -> &'static str {
    crate::speaker::degraded_source_label(source, questions_from)
}

/// One frame of mono audio, resampled to the pipeline's working rate.
#[derive(Debug, Clone)]
pub struct AudioFrame {
    pub source: AudioSource,
    /// Nanoseconds since the engine started. Monotonic, and comparable across
    /// sources because they share one clock.
    pub timestamp_ns: u64,
    pub sample_rate: u32,
    /// Always 1: the pipeline works in mono. The device's own channel count is
    /// reported separately in telemetry.
    pub channels: u16,
    /// Normalised to -1.0..=1.0.
    pub samples: Arc<[f32]>,
    /// Whether local VAD considered this frame speech. Signal processing only —
    /// it says somebody is talking, never what they mean.
    pub speech: bool,
    /// RMS level of this frame.
    pub level_dbfs: f32,
}

impl AudioFrame {
    /// Little-endian signed 16-bit PCM, which is what the transcription
    /// providers want on the wire.
    pub fn to_pcm16le(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.samples.len() * 2);
        for &sample in self.samples.iter() {
            bytes.extend_from_slice(&to_i16(sample).to_le_bytes());
        }
        bytes
    }

    pub fn duration_ms(&self) -> u32 {
        if self.sample_rate == 0 {
            return 0;
        }
        u32::try_from(self.samples.len() * 1000 / self.sample_rate as usize).unwrap_or(u32::MAX)
    }
}

/// Convert a normalised sample to 16-bit PCM.
///
/// Scaling by 32767 rather than 32768 keeps the positive and negative sides
/// symmetric, so a full-scale sine does not clip on one half only.
fn to_i16(sample: f32) -> i16 {
    let clamped = sample.clamp(-1.0, 1.0);
    // `as` on a float that is already clamped and finite is exact enough here;
    // rounding avoids a systematic bias towards zero.
    (clamped * 32767.0).round() as i16
}

/// RMS level in dBFS. Silence reports [`SILENCE_DBFS`] rather than -inf.
pub const SILENCE_DBFS: f32 = -100.0;

pub fn level_dbfs(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return SILENCE_DBFS;
    }

    let sum_squares: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
    let rms = (sum_squares / samples.len() as f64).sqrt();

    if rms <= 1e-10 {
        return SILENCE_DBFS;
    }

    (20.0 * rms.log10()).max(f64::from(SILENCE_DBFS)) as f32
}

/// Interleaved multi-channel samples averaged down to mono.
///
/// Averaging rather than taking the first channel: a headset that only carries
/// the voice on the right channel is common enough that dropping a channel
/// would silently halve the signal.
pub fn downmix_to_mono(interleaved: &[f32], channels: u16, out: &mut Vec<f32>) {
    let channels = usize::from(channels.max(1));

    if channels == 1 {
        out.extend_from_slice(interleaved);
        return;
    }

    let scale = 1.0 / channels as f32;
    for chunk in interleaved.chunks_exact(channels) {
        out.push(chunk.iter().sum::<f32>() * scale);
    }
}

/// Telemetry for the device behind a source, as the driver actually opened it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamFormat {
    pub device: String,
    pub sample_rate: u32,
    pub channels: u16,
}

#[cfg(test)]
mod tests {
    // These assertions compare values the functions return verbatim against the
    // constants they were built from, so exact equality is the point.
    #![allow(clippy::float_cmp)]

    use super::*;

    #[test]
    fn full_scale_sample_maps_to_full_scale_pcm() {
        assert_eq!(to_i16(1.0), 32767);
        assert_eq!(to_i16(-1.0), -32767);
        assert_eq!(to_i16(0.0), 0);
    }

    #[test]
    fn an_interview_labels_the_machine_output_as_the_interviewer() {
        assert_eq!(
            speaker_label(AudioSource::System, AudioSource::System),
            "interviewer"
        );
        assert_eq!(
            speaker_label(AudioSource::Microphone, AudioSource::System),
            "candidate"
        );
        assert_eq!(
            speaker_label(AudioSource::Aux, AudioSource::System),
            "other"
        );
    }

    #[test]
    fn practice_mode_labels_the_microphone_as_the_one_asking() {
        // There is no candidate when somebody is rehearsing alone. Labelling
        // their own voice "candidate" tells the model the questions came from
        // the person being asked, and it correctly reports no question.
        assert_eq!(
            speaker_label(AudioSource::Microphone, AudioSource::Microphone),
            "interviewer"
        );
        assert_eq!(
            speaker_label(AudioSource::System, AudioSource::Microphone),
            "other"
        );
    }

    #[test]
    fn exactly_one_source_is_ever_the_interviewer() {
        // Two would mean two revision sequences claiming the same evaluation,
        // and the staleness check would drop every reading from whichever lost.
        for questions_from in AudioSource::ALL {
            let interviewers = AudioSource::ALL
                .iter()
                .filter(|source| speaker_label(**source, *questions_from) == "interviewer")
                .count();
            assert_eq!(interviewers, 1, "for {questions_from}");
        }
    }

    #[test]
    fn samples_beyond_full_scale_clip_rather_than_wrap() {
        assert_eq!(to_i16(4.2), 32767);
        assert_eq!(to_i16(-4.2), -32767);
    }

    #[test]
    fn pcm_is_little_endian_pairs() {
        let frame = AudioFrame {
            source: AudioSource::Microphone,
            timestamp_ns: 0,
            sample_rate: 16_000,
            channels: 1,
            samples: Arc::from(vec![0.0, 1.0].into_boxed_slice()),
            speech: false,
            level_dbfs: SILENCE_DBFS,
        };

        assert_eq!(frame.to_pcm16le(), vec![0x00, 0x00, 0xff, 0x7f]);
    }

    #[test]
    fn silence_reports_a_floor_not_negative_infinity() {
        assert_eq!(level_dbfs(&[0.0; 128]), SILENCE_DBFS);
        assert_eq!(level_dbfs(&[]), SILENCE_DBFS);
    }

    #[test]
    fn full_scale_square_wave_is_zero_dbfs() {
        let samples: Vec<f32> = (0..128)
            .map(|i| if i % 2 == 0 { 1.0 } else { -1.0 })
            .collect();
        assert!((level_dbfs(&samples) - 0.0).abs() < 0.01);
    }

    #[test]
    fn halving_amplitude_costs_six_decibels() {
        let loud: Vec<f32> = vec![0.5; 64];
        let quiet: Vec<f32> = vec![0.25; 64];
        let difference = level_dbfs(&loud) - level_dbfs(&quiet);
        assert!(
            (difference - 6.02).abs() < 0.05,
            "difference was {difference}"
        );
    }

    #[test]
    fn stereo_downmix_averages_both_channels() {
        let mut mono = Vec::new();
        // Left carries the signal, right is silent.
        downmix_to_mono(&[1.0, 0.0, -1.0, 0.0], 2, &mut mono);
        assert_eq!(mono, vec![0.5, -0.5]);
    }

    #[test]
    fn mono_downmix_is_a_passthrough() {
        let mut mono = Vec::new();
        downmix_to_mono(&[0.1, 0.2, 0.3], 1, &mut mono);
        assert_eq!(mono, vec![0.1, 0.2, 0.3]);
    }

    #[test]
    fn a_trailing_partial_frame_is_not_emitted_as_a_whole_one() {
        let mut mono = Vec::new();
        // Five samples of stereo is two complete frames plus a stray sample.
        downmix_to_mono(&[1.0, 1.0, 1.0, 1.0, 1.0], 2, &mut mono);
        assert_eq!(mono.len(), 2);
    }
}
