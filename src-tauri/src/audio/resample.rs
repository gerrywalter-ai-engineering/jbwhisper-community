//! Rational sample-rate conversion.
//!
//! Windows hands us whatever the device is running at — 48 kHz for most output
//! endpoints, 44.1 kHz for plenty of microphones, sometimes 96 kHz — and the
//! transcription providers want 16 kHz. Both of those are exact rational ratios
//! (3:1 and 441:160), so this is a polyphase FIR resampler rather than anything
//! adaptive: integer arithmetic throughout, no accumulating phase drift over a
//! ninety-minute session, and a fixed cost per output sample.
//!
//! The filter is a windowed sinc low-pass placed at the lower of the two
//! Nyquist frequencies, which is what stops a 15 kHz sibilant at 48 kHz from
//! folding back to 1 kHz at 16 kHz and quietly corrupting the transcript.

use crate::error::{AppError, Result};

/// Taps per polyphase branch. 32 puts the stopband around -75 dB with the
/// Blackman window below, which is well past what 16 kHz speech needs, and
/// costs 32 multiply-adds per output sample.
const TAPS_PER_PHASE: usize = 32;

/// Cutoff as a fraction of the lower Nyquist. The remaining 10% is the
/// transition band; pushing it closer would need a longer filter.
const ROLLOFF: f64 = 0.90;

/// Guards against a pathological rate pair producing an enormous filter.
/// 44.1 kHz → 16 kHz needs 160 branches; anything past this is not a real
/// device.
const MAX_BRANCHES: usize = 2048;

#[derive(Debug)]
pub struct Resampler {
    input_rate: u32,
    output_rate: u32,
    /// Interpolation factor, `L`.
    up: usize,
    /// Decimation factor, `M`.
    down: usize,
    /// `coefficients[phase * TAPS_PER_PHASE + k]` is `h[phase + k * up]`.
    coefficients: Vec<f32>,
    /// Most recent `TAPS_PER_PHASE` input samples, newest at `head`.
    history: Vec<f32>,
    head: usize,
    /// Position within the interpolated grid: `(m * down) % up`.
    phase: usize,
    /// Input samples still to be consumed before the next output is due.
    pending: usize,
}

impl Resampler {
    pub fn new(input_rate: u32, output_rate: u32) -> Result<Self> {
        if input_rate == 0 || output_rate == 0 {
            return Err(AppError::validation("sample rates must be greater than 0"));
        }

        let divisor = gcd(input_rate, output_rate);
        let up = (output_rate / divisor) as usize;
        let down = (input_rate / divisor) as usize;

        if up > MAX_BRANCHES {
            return Err(AppError::validation(format!(
                "resampling {input_rate} Hz to {output_rate} Hz would need {up} polyphase branches"
            )));
        }

        Ok(Self {
            input_rate,
            output_rate,
            up,
            down,
            coefficients: design_filter(up, down),
            history: vec![0.0; TAPS_PER_PHASE],
            head: TAPS_PER_PHASE - 1,
            phase: 0,
            pending: 0,
        })
    }

    pub const fn input_rate(&self) -> u32 {
        self.input_rate
    }

    pub const fn output_rate(&self) -> u32 {
        self.output_rate
    }

    /// True when input and output rates match, so callers can skip the work.
    pub const fn is_passthrough(&self) -> bool {
        self.up == 1 && self.down == 1
    }

    /// Resample `input`, appending to `output`.
    ///
    /// Streaming-safe: state carries across calls, so splitting a signal at any
    /// boundary produces the same result as passing it in one piece.
    pub fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        output.reserve(input.len() * self.up / self.down + 1);

        for &sample in input {
            self.push(sample);

            if self.pending > 0 {
                self.pending -= 1;
                continue;
            }

            // Emit every output whose position falls on or before this input.
            loop {
                output.push(self.filter());

                self.phase += self.down;
                let advance = self.phase / self.up;
                self.phase %= self.up;

                if advance > 0 {
                    // This input sample has already been consumed.
                    self.pending = advance - 1;
                    break;
                }
            }
        }
    }

    /// Number of outputs `process` will produce for `input_len` samples, within
    /// one sample. Used for buffer sizing, not for correctness.
    pub const fn estimated_output_len(&self, input_len: usize) -> usize {
        input_len * self.up / self.down + 1
    }

    fn push(&mut self, sample: f32) {
        self.head = (self.head + 1) % self.history.len();
        self.history[self.head] = sample;
    }

    /// One polyphase branch: the newest sample and the `TAPS_PER_PHASE - 1`
    /// before it, against the coefficients for the current phase.
    fn filter(&self) -> f32 {
        let branch = self.phase * TAPS_PER_PHASE;
        let length = self.history.len();
        let mut accumulator = 0.0f32;

        for k in 0..TAPS_PER_PHASE {
            let index = (self.head + length - k) % length;
            accumulator += self.coefficients[branch + k] * self.history[index];
        }

        accumulator
    }
}

/// Windowed-sinc low-pass, rearranged into polyphase branches.
fn design_filter(up: usize, down: usize) -> Vec<f32> {
    let length = up * TAPS_PER_PHASE;

    // Normalised to the interpolated rate: whichever of the two rates is lower
    // sets the Nyquist we must protect.
    let cutoff = ROLLOFF / (2.0 * up.max(down) as f64);
    let centre = (length - 1) as f64 / 2.0;

    let mut prototype = vec![0.0f64; length];
    for (index, tap) in prototype.iter_mut().enumerate() {
        let offset = index as f64 - centre;
        // Interpolating by `up` leaves only one in `up` samples non-zero, so
        // the passband needs `up` times the gain to come back to unity.
        *tap = 2.0 * cutoff * sinc(2.0 * cutoff * offset) * blackman(index, length) * up as f64;
    }

    // h[phase + k * up] → coefficients[phase * TAPS_PER_PHASE + k]
    let mut coefficients = vec![0.0f32; length];
    for phase in 0..up {
        for k in 0..TAPS_PER_PHASE {
            coefficients[phase * TAPS_PER_PHASE + k] = prototype[phase + k * up] as f32;
        }
    }

    coefficients
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-12 {
        1.0
    } else {
        let pi_x = std::f64::consts::PI * x;
        pi_x.sin() / pi_x
    }
}

fn blackman(index: usize, length: usize) -> f64 {
    if length <= 1 {
        return 1.0;
    }
    let ratio = index as f64 / (length - 1) as f64;
    let tau = std::f64::consts::TAU;
    0.42 - 0.5 * (tau * ratio).cos() + 0.08 * (2.0 * tau * ratio).cos()
}

const fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let remainder = a % b;
        a = b;
        b = remainder;
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, frequency: f64, seconds: f64) -> Vec<f32> {
        let count = (f64::from(rate) * seconds) as usize;
        (0..count)
            .map(|n| {
                let t = n as f64 / f64::from(rate);
                (std::f64::consts::TAU * frequency * t).sin() as f32
            })
            .collect()
    }

    fn rms(samples: &[f32]) -> f64 {
        if samples.is_empty() {
            return 0.0;
        }
        let sum: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
        (sum / samples.len() as f64).sqrt()
    }

    /// Ignore the filter's start-up transient when comparing levels.
    fn steady_state(samples: &[f32]) -> &[f32] {
        let skip = samples.len() / 5;
        &samples[skip..]
    }

    #[test]
    fn common_rate_pairs_reduce_to_small_ratios() {
        let resampler = Resampler::new(48_000, 16_000).expect("valid");
        assert_eq!((resampler.up, resampler.down), (1, 3));

        let resampler = Resampler::new(44_100, 16_000).expect("valid");
        assert_eq!((resampler.up, resampler.down), (160, 441));
    }

    #[test]
    fn matching_rates_are_a_passthrough_ratio() {
        assert!(Resampler::new(16_000, 16_000)
            .expect("valid")
            .is_passthrough());
    }

    #[test]
    fn zero_rates_are_rejected() {
        assert!(Resampler::new(0, 16_000).is_err());
        assert!(Resampler::new(48_000, 0).is_err());
    }

    #[test]
    fn output_length_tracks_the_rate_ratio() {
        let mut resampler = Resampler::new(48_000, 16_000).expect("valid");
        let input = sine(48_000, 440.0, 1.0);
        let mut output = Vec::new();
        resampler.process(&input, &mut output);

        // One second in, one second out, within a sample.
        assert!(
            (output.len() as i64 - 16_000).abs() <= 1,
            "expected ~16000 samples, got {}",
            output.len()
        );
    }

    #[test]
    fn awkward_ratios_still_land_on_the_right_rate() {
        let mut resampler = Resampler::new(44_100, 16_000).expect("valid");
        let mut output = Vec::new();
        resampler.process(&sine(44_100, 440.0, 1.0), &mut output);

        assert!(
            (output.len() as i64 - 16_000).abs() <= 2,
            "expected ~16000 samples, got {}",
            output.len()
        );
    }

    #[test]
    fn speech_band_content_passes_through_at_its_original_level() {
        let mut resampler = Resampler::new(48_000, 16_000).expect("valid");
        let input = sine(48_000, 1_000.0, 0.5);
        let mut output = Vec::new();
        resampler.process(&input, &mut output);

        let ratio = rms(steady_state(&output)) / rms(&input);
        assert!(
            (ratio - 1.0).abs() < 0.05,
            "1 kHz should survive unattenuated, gain was {ratio}"
        );
    }

    #[test]
    fn content_above_the_new_nyquist_is_rejected_rather_than_folded_back() {
        // 15 kHz cannot exist at 16 kHz. Without the low-pass it would alias
        // down to 1 kHz and sit right in the middle of the speech band.
        let mut resampler = Resampler::new(48_000, 16_000).expect("valid");
        let input = sine(48_000, 15_000.0, 0.5);
        let mut output = Vec::new();
        resampler.process(&input, &mut output);

        let ratio = rms(steady_state(&output)) / rms(&input);
        assert!(
            ratio < 0.01,
            "15 kHz should be attenuated by at least 40 dB, gain was {ratio}"
        );
    }

    #[test]
    fn upsampling_works_too() {
        let mut resampler = Resampler::new(16_000, 48_000).expect("valid");
        let input = sine(16_000, 1_000.0, 0.25);
        let mut output = Vec::new();
        resampler.process(&input, &mut output);

        assert!(
            (output.len() as i64 - 12_000).abs() <= 2,
            "expected ~12000 samples, got {}",
            output.len()
        );
        let ratio = rms(steady_state(&output)) / rms(&input);
        assert!((ratio - 1.0).abs() < 0.05, "gain was {ratio}");
    }

    #[test]
    fn splitting_the_input_changes_nothing() {
        let input = sine(48_000, 700.0, 0.2);

        let mut whole = Vec::new();
        Resampler::new(48_000, 16_000)
            .expect("valid")
            .process(&input, &mut whole);

        // Deliberately ragged chunks, none of them a multiple of the ratio.
        let mut piecewise = Vec::new();
        let mut resampler = Resampler::new(48_000, 16_000).expect("valid");
        for chunk in input.chunks(577) {
            resampler.process(chunk, &mut piecewise);
        }

        assert_eq!(whole.len(), piecewise.len());
        for (index, (a, b)) in whole.iter().zip(piecewise.iter()).enumerate() {
            assert!((a - b).abs() < 1e-6, "sample {index} differs: {a} vs {b}");
        }
    }

    #[test]
    fn silence_in_silence_out() {
        let mut resampler = Resampler::new(44_100, 16_000).expect("valid");
        let mut output = Vec::new();
        resampler.process(&vec![0.0; 4_410], &mut output);

        assert!(!output.is_empty());
        assert!(output.iter().all(|&s| s.abs() < 1e-9));
    }

    #[test]
    fn a_direct_current_signal_keeps_its_amplitude() {
        let mut resampler = Resampler::new(48_000, 16_000).expect("valid");
        let mut output = Vec::new();
        resampler.process(&vec![0.5; 9_600], &mut output);

        let settled = steady_state(&output);
        for &sample in settled {
            assert!((sample - 0.5).abs() < 0.01, "DC gain drifted: {sample}");
        }
    }
}
