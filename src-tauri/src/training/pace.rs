//! How fast somebody speaks, how often they stop, and how long they take to
//! start.
//!
//! Specification §4.1 and §10 *Acoustic / Pace*. Four measurements and no
//! fifth: **speaking rate, pauses, answer duration and turn-taking delay.**
//!
//! §10 is explicit and it is worth repeating where the code is rather than only
//! in the specification: nothing here may infer a protected or sensitive trait
//! from a voice. Not mental state, not personality, not intelligence, not
//! honesty, not health, not ethnicity, not age. Timing is timing. It is kept
//! because an answer delivered at the candidate's own pace sounds like theirs
//! and one delivered at a model's default does not, and for no other reason.
//!
//! ## Where the numbers come from
//!
//! Transcript timestamps, and nothing else. No audio stream is opened here, no
//! waveform is read, and [`crate::audio`] is not touched — a committed
//! transcript line already carries the millisecond it landed on, and that is
//! the whole of the input. Raw audio is not persisted by default, so a
//! measurement that needed it would be a measurement that could not be repeated.
//!
//! That input is coarse, and the arithmetic below is honest about it. A line is
//! committed on the falling edge of speech, so we know when the candidate
//! *stopped* talking and never when they started. Everything that needs a start
//! is therefore a **bound**: the fastest a run of words could plausibly have
//! been said is subtracted from the interval it landed in, and whatever is left
//! over was silence. That under-counts pauses and over-counts rate, always in
//! the same direction, which is what makes averaging many captures worth doing
//! — see [`SpeechPace::merged`].

use crate::audio::AudioSource;
use crate::ingest::TranscriptLine;
use crate::voice::SpeechPace;

/// The briskest rate anybody sustains in conversation, in words per minute.
///
/// Used as a floor on how long a run of words took, never as a claim about how
/// fast anyone speaks. Ordinary professional speech is 120–150; 200 is the top
/// of the range a person holds for more than a sentence, so time beyond it is
/// time nobody was speaking in.
const FASTEST_WPM: u64 = 200;

/// Silence shorter than this is a breath rather than a pause.
///
/// A quarter of a second is the gap between two clauses; four tenths is the gap
/// somebody notices. Below it the measurement would be counting the transcript
/// provider's endpointing rather than the speaker.
const MIN_PAUSE_MS: u64 = 400;

/// What one capture's timings say.
///
/// [`Self::pace`] is the part that folds into the profile. The rest is what a
/// single capture can say about itself and a lifetime average cannot: how many
/// times this particular answer stopped, and over how long.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measured {
    pub pace: SpeechPace,
    /// Silences longer than [`MIN_PAUSE_MS`] inside the answer.
    pub pause_count: usize,
    /// Words the candidate actually said.
    pub words: usize,
    /// From the first word to the last, silences included.
    pub speech_ms: u64,
}

/// Measure one closed capture.
///
/// `transcript` is everything said while the pair was open, both channels;
/// only the microphone lines are the candidate. `started_at_ms` is when the
/// question was put or the script was armed, `ended_at_ms` when the last word
/// landed — both session-relative, both from the pairing machine.
///
/// `None` when there is nothing to measure: no words, or no time between the
/// two stamps. A harvested pair has neither, which is why pace is fed by the
/// live paths and not by a transcript read after the fact.
pub fn measure(
    transcript: &[TranscriptLine],
    started_at_ms: u64,
    ended_at_ms: u64,
) -> Option<Measured> {
    let spoken: Vec<&TranscriptLine> = transcript
        .iter()
        .filter(|line| line.source == AudioSource::Microphone && !line.text.trim().is_empty())
        .collect();

    let first = spoken.first()?;
    let words: usize = spoken.iter().map(|line| words_in(&line.text)).sum();
    if words == 0 {
        return None;
    }
    let duration_ms = ended_at_ms.checked_sub(started_at_ms)?;
    if duration_ms == 0 {
        return None;
    }

    // What the candidate waited before answering, less the time the first thing
    // they said must have taken. A lower bound on the silence: the line landed
    // at `first.at_ms`, and its own words account for part of the way there.
    let turn_taking_delay_ms = first
        .at_ms
        .saturating_sub(started_at_ms)
        .saturating_sub(fastest_ms(words_in(&first.text)));

    // From the estimated first word to the last, silences included. At least a
    // millisecond, so nothing below divides by zero: a single committed line
    // leaves `duration - delay` equal to the time its own words needed, which
    // is small but never nothing.
    let speech_ms = duration_ms.saturating_sub(turn_taking_delay_ms).max(1);

    let mut pauses: Vec<u64> = Vec::new();
    for pair in spoken.windows(2) {
        let (previous, next) = (pair[0], pair[1]);
        let silence = next
            .at_ms
            .saturating_sub(previous.at_ms)
            .saturating_sub(fastest_ms(words_in(&next.text)));
        if silence >= MIN_PAUSE_MS {
            pauses.push(silence);
        }
    }

    let minutes = speech_ms as f32 / 60_000.0;
    let mean_pause_ms = if pauses.is_empty() {
        0
    } else {
        pauses.iter().sum::<u64>() / pauses.len() as u64
    };

    Some(Measured {
        pace: SpeechPace {
            words_per_minute: words as f32 / minutes,
            pause_frequency_per_minute: pauses.len() as f32 / minutes,
            mean_pause_ms,
            typical_answer_ms: duration_ms,
            turn_taking_delay_ms,
            samples: 1,
        },
        pause_count: pauses.len(),
        words,
        speech_ms,
    })
}

/// The least time `words` can have taken, in milliseconds.
const fn fastest_ms(words: usize) -> u64 {
    (words as u64) * 60_000 / FASTEST_WPM
}

fn words_in(text: &str) -> usize {
    text.split_whitespace().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(source: AudioSource, text: &str, at_ms: u64) -> TranscriptLine {
        TranscriptLine {
            source,
            text: text.to_owned(),
            at_ms,
        }
    }

    /// Ten words, said in one line that lands one second in.
    fn ten_words() -> String {
        "one two three four five six seven eight nine ten".to_owned()
    }

    #[test]
    fn a_steady_answer_measures_the_rate_it_was_actually_said_at() {
        // Two lines of ten words each. The first lands at 4 s, the second at
        // 8 s, and the answer closes with the second. Ten words cannot take
        // less than 3 s at 200 wpm, so the delay before speaking is 4 - 3 = 1 s
        // and the speaking window is 8 - 1 = 7 s. Twenty words in 7 s is
        // 171.4 words a minute.
        let transcript = vec![
            line(AudioSource::System, "Read this aloud.", 0),
            line(AudioSource::Microphone, &ten_words(), 4_000),
            line(AudioSource::Microphone, &ten_words(), 8_000),
        ];

        let measured = measure(&transcript, 0, 8_000).expect("measurable");

        assert_eq!(measured.words, 20);
        assert_eq!(measured.pace.turn_taking_delay_ms, 1_000);
        assert_eq!(measured.speech_ms, 7_000);
        assert!(
            (measured.pace.words_per_minute - 20.0 * 60_000.0 / 7_000.0).abs() < 0.01,
            "{}",
            measured.pace.words_per_minute
        );
        assert_eq!(measured.pace.typical_answer_ms, 8_000);
        assert_eq!(measured.pace.samples, 1);

        // The gap between the two lines is 4 s and the second line's words
        // account for 3 s of it, so one second of it was silence.
        assert_eq!(measured.pause_count, 1);
        assert_eq!(measured.pace.mean_pause_ms, 1_000);
        assert!(
            (measured.pace.pause_frequency_per_minute - 60_000.0 / 7_000.0).abs() < 0.01,
            "{}",
            measured.pace.pause_frequency_per_minute
        );
    }

    #[test]
    fn a_gap_the_words_themselves_explain_is_not_a_pause() {
        // The lines are four seconds apart and ten words long, which is 3 s of
        // speech at the fastest anybody talks — leaving a second of silence,
        // just over the threshold. Squeeze the same words into 3.3 s and there
        // is nothing left over to call a pause.
        let transcript = vec![
            line(AudioSource::Microphone, &ten_words(), 3_000),
            line(AudioSource::Microphone, &ten_words(), 6_300),
        ];

        let measured = measure(&transcript, 0, 6_300).expect("measurable");
        assert_eq!(measured.pause_count, 0, "300 ms is a breath");
        assert_eq!(measured.pace.mean_pause_ms, 0);
    }

    #[test]
    fn an_empty_transcript_measures_nothing_rather_than_dividing_by_zero() {
        assert!(measure(&[], 0, 10_000).is_none());
        assert!(measure(
            &[line(
                AudioSource::System,
                "Only the question was asked.",
                500
            )],
            0,
            10_000
        )
        .is_none(),);
        assert!(
            measure(&[line(AudioSource::Microphone, "   ", 500)], 0, 10_000).is_none(),
            "whitespace is not speech"
        );
    }

    #[test]
    fn a_single_line_and_a_zero_length_turn_both_survive() {
        // The degenerate cases, and the reason `speech_ms` has a floor. One
        // committed line says only "they had finished by now", so the rate is
        // the fastest those words could have been said at rather than the rate
        // they were — a bound, and the reason `samples` exists.
        let single = vec![line(AudioSource::Microphone, &ten_words(), 5_000)];
        let measured = measure(&single, 0, 5_000).expect("still measurable");
        assert_eq!(measured.pause_count, 0);
        assert_eq!(measured.speech_ms, 3_000, "what ten words must have taken");
        assert!(
            (measured.pace.words_per_minute - FASTEST_WPM as f32).abs() < 0.01,
            "a bound, not a measurement: {}",
            measured.pace.words_per_minute
        );
        assert!(measured.pace.words_per_minute.is_finite());

        // No time passed at all, and a turn that ended before it started.
        assert!(measure(&single, 5_000, 5_000).is_none());
        assert!(measure(&single, 6_000, 5_000).is_none());
    }

    #[test]
    fn only_the_candidate_is_measured() {
        // The interviewer talking over the answer is in the transcript, and it
        // is not part of how fast the candidate speaks.
        let transcript = vec![
            line(AudioSource::Microphone, &ten_words(), 4_000),
            line(
                AudioSource::System,
                "Sorry, go on — that is interesting",
                5_000,
            ),
            line(AudioSource::Microphone, &ten_words(), 8_000),
        ];

        let measured = measure(&transcript, 0, 8_000).expect("measurable");
        assert_eq!(
            measured.words, 20,
            "the interviewer's words are not counted"
        );
    }

    #[test]
    fn averaging_two_captures_weighs_them_by_how_much_they_saw() {
        // `merged` is the profile's, and this is what feeds it: one capture is
        // a bound, and the average of many is a measurement.
        let first = measure(
            &[
                line(AudioSource::Microphone, &ten_words(), 4_000),
                line(AudioSource::Microphone, &ten_words(), 8_000),
            ],
            0,
            8_000,
        )
        .expect("measurable")
        .pace;
        let second = SpeechPace {
            words_per_minute: 100.0,
            pause_frequency_per_minute: 0.0,
            mean_pause_ms: 0,
            typical_answer_ms: 2_000,
            turn_taking_delay_ms: 0,
            samples: 3,
        };

        let merged = first.merged(second);
        assert_eq!(merged.samples, 4);
        assert!(
            merged.words_per_minute < first.words_per_minute,
            "three slower samples must pull the average down"
        );
        assert!(merged.words_per_minute > second.words_per_minute);
    }
}
