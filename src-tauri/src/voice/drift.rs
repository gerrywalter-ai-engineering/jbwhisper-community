//! Whether the profile still describes how this person speaks.
//!
//! Specification §9.8 and design decision D9. A voice profile is a measurement
//! of a corpus, and a corpus is a photograph: somebody who becomes more
//! concise, moves from a delivery role to an architecture one, starts
//! interviewing in a second language, or simply decides to stop hedging is
//! still being answered in the register they had six months ago, and nothing
//! in the application would ever say so. This module says so.
//!
//! ```text
//!   newest N samples ──► the same extractor ──┐
//!                                             ├─► per-axis change ─► state
//!   what people corrected ────────────────────┘
//! ```
//!
//! **Arithmetic, never a model call.** Every number here is a subtraction
//! between two runs of [`super::extractor::rebuild`] — the identical measurer
//! the stored profile was derived from, given the recent samples instead of all
//! of them. Asking a model whether somebody sounds different would buy an
//! opinion about a difference that can be computed, and would disagree with the
//! profile the first time either was tuned. It also keeps this off the answer
//! path entirely: nothing here is reached while somebody is waiting to speak.
//!
//! **A correction is stronger evidence than a measurement.** Phase 6 left
//! [`crate::training::improvement::StyleDelta`] on disk for every pair somebody
//! reworded, and those are read here rather than only the samples. The
//! difference matters. A measured change can be an accident of what was asked —
//! five system-design questions in a row raise technical density without
//! anybody's style having moved. A correction is the candidate reading the
//! wording this application proposed and saying *not like that, like this*,
//! which is intent rather than sampling noise, and it is signed by the person
//! the profile is meant to describe. So the two are combined with the
//! correction weighted at twice the measurement.
//!
//! **`InsufficientRecentData` is an answer.** Reporting `Stable` over three
//! samples would be the machine saying "nothing has changed" when what it means
//! is "I have not heard you lately", and the whole point of drift is that the
//! second is the state somebody should act on differently.

use serde::{Deserialize, Serialize};

use crate::config::VoiceConfig;
use crate::macros::string_enum;
use crate::training::improvement::StyleDelta;

use super::extractor;
use super::profile::{CandidateVoiceProfile, SpeechPace, VoiceExample};

string_enum! {
    /// What the comparison came to.
    DriftState {
        /// The recent samples say what the profile says.
        Stable => "stable",
        /// Something has moved, and not far enough to be worth redoing the
        /// profile over. Shown rather than hidden: it is the early warning.
        MinorDrift => "minor_drift",
        /// The profile no longer describes how this person speaks.
        UpdateRecommended => "update_recommended",
        /// Not enough recent speech to say anything. Never dressed up as
        /// [`Self::Stable`].
        InsufficientRecentData => "insufficient_recent_data",
    }
}

/// How the recent samples compare with the stored profile.
///
/// Every change is *recent minus stored*, so a positive number means the recent
/// answers are more of that thing. The three `0..=1` axes are the ones the
/// profile itself carries; sentence length is in words.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriftReport {
    pub state: DriftState,
    /// Samples in the recent window that was measured.
    pub recent_samples: usize,
    /// Usable samples the stored profile was derived from.
    pub compared_against: usize,
    pub directness_change: f32,
    pub formality_change: f32,
    pub technical_density_change: f32,
    /// Words per sentence, recent minus stored.
    pub sentence_length_change: f32,
    /// Speaking rate, as a share of what it was: `0.15` is fifteen per cent
    /// faster. `None` unless there is a pace on both sides of the window —
    /// pace is measured from transcript timings, and a profile that has only
    /// ever been fed text has none.
    pub pace_change: Option<f32>,
    /// Corrections behind this reading.
    ///
    /// Not in the specification's sketch of this type, and needed to read it
    /// honestly: `directness_change` means something different when a person
    /// produced it by rewording four answers than when it fell out of the last
    /// five things they happened to be asked, and a report that could not say
    /// which would be two different findings under one number.
    pub corrections: usize,
    /// When the recent window opens, in milliseconds since the Unix epoch.
    /// `None` when there is no window to open.
    pub since_ms: Option<u64>,
}

impl DriftReport {
    /// Nothing to compare. The state a new profile is in, and the one a profile
    /// whose samples all predate the window falls back to.
    fn insufficient(recent_samples: usize, compared_against: usize, since_ms: Option<u64>) -> Self {
        Self {
            state: DriftState::InsufficientRecentData,
            recent_samples,
            compared_against,
            directness_change: 0.0,
            formality_change: 0.0,
            technical_density_change: 0.0,
            sentence_length_change: 0.0,
            pace_change: None,
            corrections: 0,
            since_ms,
        }
    }

    /// Whether this is a reason to train.
    ///
    /// One place rather than a comparison at each call site, because the
    /// training plan and the metrics panel must not be able to disagree about
    /// what "recommended" means.
    pub const fn recommends_update(&self) -> bool {
        matches!(self.state, DriftState::UpdateRecommended)
    }
}

/// Compare the newest samples with the stored profile.
///
/// `corrections` are the style deltas from recent training sessions — what
/// somebody changed about wording this application proposed. Pass an empty
/// slice for a purely unsupervised reading; the report says which it was.
///
/// `pace_before` is the profile's pace as it stood when the window opened,
/// which is what makes a speaking-rate change measurable at all: the profile
/// holds one merged pace and nothing else records the old one. `None` where
/// there is no such snapshot, and the report then carries no pace change rather
/// than a zero.
pub fn assess(
    profile: &CandidateVoiceProfile,
    corrections: &[StyleDelta],
    pace_before: Option<SpeechPace>,
    config: &VoiceConfig,
) -> DriftReport {
    let usable: Vec<&VoiceExample> = profile
        .usable_examples(config.min_example_words)
        .collect::<Vec<_>>();

    // Newest first, with the identifier as a tie-break so two samples stored in
    // the same millisecond do not make the window depend on iteration order.
    let mut ordered = usable.clone();
    ordered.sort_by(|left, right| {
        right
            .created_at_ms
            .cmp(&left.created_at_ms)
            .then_with(|| left.id.cmp(&right.id))
    });

    let window = config.drift_recent_samples.max(2);
    let recent: Vec<VoiceExample> = ordered
        .iter()
        .take(window)
        .map(|example| (*example).clone())
        .collect();
    let since_ms = recent
        .iter()
        .map(|example| example.created_at_ms)
        .min()
        .filter(|at_ms| *at_ms > 0);

    // Two ways there is nothing to say, and they are the same answer. A window
    // that never filled is not a reading of how somebody speaks now; a profile
    // with nothing outside the window is being compared against itself, which
    // would report perfect stability for a person who has only ever given five
    // answers.
    if recent.len() < window || usable.len() <= recent.len() {
        return DriftReport::insufficient(recent.len(), usable.len(), since_ms);
    }

    // The same measurer, given the recent samples instead of all of them.
    // Rebuilding a throwaway profile rather than re-deriving the axes is the
    // whole point: a change to how technical density is counted has to move
    // both sides of this subtraction, or drift starts reporting the difference
    // between two measurers rather than between two months.
    let recent_profile = extractor::rebuild(
        &CandidateVoiceProfile {
            examples: recent,
            ..CandidateVoiceProfile::default()
        },
        config,
    );

    let measured = Axes {
        directness: recent_profile.directness - profile.directness,
        formality: recent_profile.formality - profile.formality,
        technical_density: recent_profile.technical_density - profile.technical_density,
        sentence_length: words_per_sentence(&recent_profile) - words_per_sentence(profile),
    };

    let supervised = supervised_axes(corrections);
    let combined = measured.combined_with(supervised.as_ref());
    let pace_change = pace_change(pace_before, profile.pace);

    DriftReport {
        state: state_for(&combined, pace_change, profile, config),
        recent_samples: window,
        compared_against: usable.len(),
        directness_change: combined.directness,
        formality_change: combined.formality,
        technical_density_change: combined.technical_density,
        sentence_length_change: combined.sentence_length,
        pace_change,
        corrections: corrections.len(),
        since_ms,
    }
}

/// The four style axes a change is reported on.
#[derive(Debug, Clone, Copy, Default)]
struct Axes {
    directness: f32,
    formality: f32,
    technical_density: f32,
    /// Words per sentence, not a fraction.
    sentence_length: f32,
}

impl Axes {
    /// Fold the corrections in, at twice the weight of the measurement.
    ///
    /// The module documentation says why: a measured change can be an accident
    /// of what somebody was asked, and a correction is somebody saying what
    /// they wanted instead. Two to one rather than a replacement, because a
    /// single reworded answer is still one answer — it is stronger evidence,
    /// not the only evidence.
    fn combined_with(self, supervised: Option<&Self>) -> Self {
        let Some(supervised) = supervised else {
            return self;
        };
        let weigh = |measured: f32, corrected: f32| corrected.mul_add(2.0, measured) / 3.0;
        Self {
            directness: weigh(self.directness, supervised.directness),
            formality: weigh(self.formality, supervised.formality),
            technical_density: weigh(self.technical_density, supervised.technical_density),
            sentence_length: weigh(self.sentence_length, supervised.sentence_length),
        }
    }
}

/// What the corrections say, as a mean over them.
///
/// Every [`StyleDelta`] is already *spoken minus proposed* on these axes,
/// measured by the same extractor, so the mean is a change in the same units
/// and the same direction as the measured one. `None` over no corrections,
/// which is not a change of zero.
fn supervised_axes(corrections: &[StyleDelta]) -> Option<Axes> {
    if corrections.is_empty() {
        return None;
    }
    let count = corrections.len() as f32;
    let mut axes = Axes::default();
    for delta in corrections {
        axes.directness += delta.directness_change;
        axes.formality += delta.formality_change;
        axes.technical_density += delta.technical_density_change;
        axes.sentence_length += delta.sentence_length_change;
    }
    Some(Axes {
        directness: axes.directness / count,
        formality: axes.formality / count,
        technical_density: axes.technical_density / count,
        sentence_length: axes.sentence_length / count,
    })
}

/// Where the profile puts a sentence's length, in words.
fn words_per_sentence(profile: &CandidateVoiceProfile) -> f32 {
    profile.preferred_sentence_words.preferred as f32
}

/// How much faster or slower, as a share of what it was.
///
/// Both paces are running means over every capture behind them, so a genuine
/// change in speaking rate arrives damped rather than in full — which is the
/// right direction to err in for a number that recommends redoing somebody's
/// profile.
fn pace_change(before: Option<SpeechPace>, now: Option<SpeechPace>) -> Option<f32> {
    let (before, now) = (before?, now?);
    if !before.is_sound() || !now.is_sound() || before.words_per_minute <= f32::EPSILON {
        return None;
    }
    Some((now.words_per_minute - before.words_per_minute) / before.words_per_minute)
}

/// The worst axis decides, and nothing averages it away.
///
/// A person who says the same amount in half as many words has drifted, however
/// steady their formality stayed. Sentence length is scaled by the length the
/// profile expects, because four words is a different event for somebody who
/// answers in eight-word sentences than for somebody who answers in thirty.
fn state_for(
    change: &Axes,
    pace_change: Option<f32>,
    profile: &CandidateVoiceProfile,
    config: &VoiceConfig,
) -> DriftState {
    let sentence_scale = profile.preferred_sentence_words.preferred.max(1) as f32;
    let mut worst = change
        .directness
        .abs()
        .max(change.formality.abs())
        .max(change.technical_density.abs())
        .max(change.sentence_length.abs() / sentence_scale);
    if let Some(pace) = pace_change {
        worst = worst.max(pace.abs());
    }

    if worst >= config.drift_update_change {
        DriftState::UpdateRecommended
    } else if worst >= config.drift_minor_change {
        DriftState::MinorDrift
    } else {
        DriftState::Stable
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice::profile::{VoiceCategory, VoiceSampleSource};

    /// A long, hedged, formal answer. Deliberately verbose so that swapping it
    /// for the terse one below moves every axis at once.
    const HEDGED: &str = "Well, I think it generally depends on what the team was optimising \
                          for at the time, and furthermore the constraints were not entirely \
                          within our control. Therefore we usually approached it by talking \
                          it through with the people who owned the surrounding services, \
                          which typically took a while. Moreover, the outcome was probably \
                          about as good as it could have been in the circumstances.";

    /// The same register, said the way somebody direct says it.
    const DIRECT: &str = "We moved the write path onto Kafka and the queue drained. I split \
                          the consumer group so one slow partition stopped holding the rest \
                          up, and the backlog went from forty minutes to under one. In \
                          production the only thing that mattered was the retry budget.";

    fn example(id: &str, answer: &str, created_at_ms: u64) -> VoiceExample {
        VoiceExample {
            id: id.to_owned(),
            category: VoiceCategory::SystemDesign,
            question: "How did you handle the backlog?".to_owned(),
            answer: answer.to_owned(),
            source: VoiceSampleSource::SpokenTraining,
            approved: true,
            confidence: 0.9,
            created_at_ms,
        }
    }

    /// A profile built from `answers`, the way the store would build it.
    fn profile(answers: &[(&str, &str, u64)]) -> CandidateVoiceProfile {
        let examples = answers
            .iter()
            .map(|(id, answer, at_ms)| example(id, answer, *at_ms))
            .collect();
        extractor::rebuild(
            &CandidateVoiceProfile {
                examples,
                ..CandidateVoiceProfile::default()
            },
            &VoiceConfig::default(),
        )
    }

    fn correction(directness: f32, sentence_length: f32) -> StyleDelta {
        StyleDelta {
            pair_id: "tp_1".to_owned(),
            generated_words: 120,
            spoken_words: 60,
            length_ratio: 0.5,
            sentence_length_change: sentence_length,
            directness_change: directness,
            formality_change: 0.0,
            technical_density_change: 0.0,
            opening_changed: true,
            hedging_change: -0.4,
            kept_phrases: Vec::new(),
            dropped_phrases: Vec::new(),
        }
    }

    #[test]
    fn a_thin_profile_says_so_rather_than_saying_stable() {
        // Three samples is not a reading of how somebody speaks now, and
        // "stable" would be the machine claiming to know something it does not.
        let answers = [
            ("a", HEDGED, 1_000),
            ("b", HEDGED, 2_000),
            ("c", HEDGED, 3_000),
        ];

        let report = assess(
            &profile(&answers),
            &[],
            None,
            &VoiceConfig {
                drift_recent_samples: 5,
                ..VoiceConfig::default()
            },
        );

        assert_eq!(report.state, DriftState::InsufficientRecentData);
        assert_eq!(report.recent_samples, 3);
        assert!(
            report.directness_change.abs() < f32::EPSILON,
            "and no change is invented: {report:?}"
        );
        assert_eq!(report.pace_change, None);
    }

    #[test]
    fn a_profile_with_nothing_outside_the_window_is_not_compared_with_itself() {
        // Exactly the window's worth of samples: the "recent" set and the
        // profile are the same corpus, so every axis would subtract to zero and
        // report perfect stability for somebody nobody has any history for.
        let answers = [
            ("a", HEDGED, 1_000),
            ("b", HEDGED, 2_000),
            ("c", HEDGED, 3_000),
        ];
        let config = VoiceConfig {
            drift_recent_samples: 3,
            ..VoiceConfig::default()
        };

        let report = assess(&profile(&answers), &[], None, &config);

        assert_eq!(report.state, DriftState::InsufficientRecentData);
        assert_eq!(report.compared_against, 3);
    }

    #[test]
    fn speaking_differently_lately_is_reported_as_drift() {
        let mut answers: Vec<(&str, &str, u64)> = Vec::new();
        for (index, id) in ["a", "b", "c", "d", "e", "f"].into_iter().enumerate() {
            answers.push((id, HEDGED, 1_000 + index as u64));
        }
        for (index, id) in ["g", "h", "i"].into_iter().enumerate() {
            answers.push((id, DIRECT, 9_000 + index as u64));
        }

        let config = VoiceConfig {
            drift_recent_samples: 3,
            ..VoiceConfig::default()
        };
        let report = assess(&profile(&answers), &[], None, &config);

        assert_eq!(report.state, DriftState::UpdateRecommended);
        assert_eq!(report.recent_samples, 3);
        assert_eq!(report.compared_against, 9);
        assert!(
            report.directness_change > 0.0,
            "the recent answers open by answering: {report:?}"
        );
        assert_eq!(report.since_ms, Some(9_000));
        assert_eq!(report.corrections, 0, "nobody corrected anything");
    }

    #[test]
    fn speaking_the_same_way_is_stable() {
        let answers: Vec<(&str, &str, u64)> = ["a", "b", "c", "d", "e", "f", "g", "h"]
            .into_iter()
            .enumerate()
            .map(|(index, id)| (id, HEDGED, 1_000 + index as u64))
            .collect();

        let config = VoiceConfig {
            drift_recent_samples: 3,
            ..VoiceConfig::default()
        };
        let report = assess(&profile(&answers), &[], None, &config);

        assert_eq!(report.state, DriftState::Stable);
        assert!(!report.recommends_update());
    }

    #[test]
    fn a_correction_weighs_more_than_the_measurement_it_disagrees_with() {
        // Identical samples throughout, so the unsupervised reading is flat and
        // every bit of the change below comes from what people actually asked
        // for. Specification §9.7: the preferred version is supervised signal.
        let answers: Vec<(&str, &str, u64)> = ["a", "b", "c", "d", "e", "f", "g", "h"]
            .into_iter()
            .enumerate()
            .map(|(index, id)| (id, HEDGED, 1_000 + index as u64))
            .collect();
        let profile = profile(&answers);
        let config = VoiceConfig {
            drift_recent_samples: 3,
            ..VoiceConfig::default()
        };

        let unsupervised = assess(&profile, &[], None, &config);
        assert_eq!(unsupervised.state, DriftState::Stable);

        let corrected = assess(
            &profile,
            &[correction(0.9, -6.0), correction(0.9, -6.0)],
            None,
            &config,
        );

        assert_eq!(corrected.state, DriftState::UpdateRecommended);
        assert_eq!(corrected.corrections, 2);
        assert!(
            corrected.directness_change > unsupervised.directness_change,
            "the corrections say the wording was not direct enough: {corrected:?}"
        );
    }

    #[test]
    fn a_speaking_rate_that_has_moved_is_drift_on_its_own() {
        let answers: Vec<(&str, &str, u64)> = ["a", "b", "c", "d", "e", "f", "g", "h"]
            .into_iter()
            .enumerate()
            .map(|(index, id)| (id, HEDGED, 1_000 + index as u64))
            .collect();
        let mut profile = profile(&answers);
        profile.pace = Some(SpeechPace {
            words_per_minute: 190.0,
            pause_frequency_per_minute: 4.0,
            mean_pause_ms: 400,
            typical_answer_ms: 60_000,
            turn_taking_delay_ms: 900,
            samples: 12,
        });
        let before = SpeechPace {
            words_per_minute: 140.0,
            ..profile.pace.expect("pace")
        };

        let config = VoiceConfig {
            drift_recent_samples: 3,
            ..VoiceConfig::default()
        };
        let report = assess(&profile, &[], Some(before), &config);

        assert_eq!(report.state, DriftState::UpdateRecommended);
        let change = report.pace_change.expect("a pace on both sides");
        assert!((change - 50.0 / 140.0).abs() < 0.01, "{change}");
    }

    #[test]
    fn a_profile_that_has_never_been_timed_reports_no_pace_change() {
        // The rule `docs/BENCHMARKS.md` states, applied to a person: a
        // measurement nobody took is absent, never zero.
        let answers: Vec<(&str, &str, u64)> = ["a", "b", "c", "d", "e", "f", "g", "h"]
            .into_iter()
            .enumerate()
            .map(|(index, id)| (id, HEDGED, 1_000 + index as u64))
            .collect();
        let config = VoiceConfig {
            drift_recent_samples: 3,
            ..VoiceConfig::default()
        };

        let report = assess(&profile(&answers), &[], None, &config);
        assert_eq!(report.pace_change, None);
    }

    #[test]
    fn an_empty_profile_has_nothing_to_compare() {
        let report = assess(
            &CandidateVoiceProfile::default(),
            &[],
            None,
            &VoiceConfig::default(),
        );

        assert_eq!(report.state, DriftState::InsufficientRecentData);
        assert_eq!(report.recent_samples, 0);
        assert_eq!(report.compared_against, 0);
        assert_eq!(report.since_ms, None);
    }
}
