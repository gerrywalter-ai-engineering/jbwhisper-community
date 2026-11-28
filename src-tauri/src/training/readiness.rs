//! How ready one interview category is, and what is missing from it.
//!
//! Design decision D3 and specification §6. A sample count is not readiness:
//! eight answers to the same question, given a year ago, in three words each,
//! is eight samples and nothing else. So readiness is the product of five
//! conditions, each in `0..=1`:
//!
//! ```text
//! readiness = coverage × quality × consistency × confidence × recency
//! ```
//!
//! A product rather than a weighted sum, because these are conditions and not
//! contributions. A weighted sum lets volume buy its way past staleness; a
//! product says a category nobody has trained since spring is not ready however
//! many answers it holds. The result maps onto the ladder of specification §12,
//! and the thresholds — like every target and weight here — live in
//! `[training.readiness]` rather than in the arithmetic.
//!
//! **This is not a model call, and must not become one.** Every input is
//! already a measurement: how many answers were captured, how long they were,
//! how sure the capture was, how alike their shape is, and when the last one
//! arrived. Counting things that have been counted is not a semantic judgement,
//! so standing rule 11 neither applies nor is stretched — what a category
//! *means*, and what to ask about it, is where the model comes in, and that is
//! [`super::questions`].
//!
//! Two deliberate asymmetries:
//!
//! **Coverage comes from [`super::store::CoverageEntry`], consistency from the
//! voice profile.** They are different records answering different questions.
//! The coverage record says what was *asked* — including the answers too short
//! to keep, which are exactly the ones a category needs to know about. The
//! profile holds what was *kept*, which is the only set whose style can be
//! compared with itself.
//!
//! **What is missing is a code, never a sentence.** [`Shortfall`] is the lowest
//! of the factors above, named; the renderer turns it into English, because
//! phases 1 and 2 both settled that the copy lives in one place and saying it
//! in two languages is how the two come to disagree.

use serde::{Deserialize, Serialize};

use crate::config::{ReadinessConfig, VoiceConfig};
use crate::macros::string_enum;
use crate::voice::{CandidateVoiceProfile, VoiceCategory, VoiceExample};

use super::store::CoverageEntry;

string_enum! {
    /// How far along one category is. Specification §12.
    ///
    /// Declared lowest first, and the ordering is load-bearing: "one level up"
    /// is `>` on this type, and `suggested_questions` is defined against it.
    ReadinessLevel {
        /// Nothing has been asked, or nothing usable came back.
        NotTrained => "not_trained",
        Starting => "starting",
        Basic => "basic",
        Usable => "usable",
        Strong => "strong",
        WellCalibrated => "well_calibrated",
    }
}

// Written out rather than derived, for the reason `CaptureKind` gives:
// `string_enum!` generates the enum and `#[derive(Default)]` needs `#[default]`
// on a variant, which the macro has no way to place.
#[allow(clippy::derivable_impls)]
impl Default for ReadinessLevel {
    fn default() -> Self {
        Self::NotTrained
    }
}

impl ReadinessLevel {
    /// The next rung up, or `None` at the top.
    pub fn next(self) -> Option<Self> {
        let index = Self::ALL.iter().position(|level| *level == self)?;
        Self::ALL.get(index + 1).copied()
    }
}

string_enum! {
    /// The single most useful thing a category is missing.
    ///
    /// A code the renderer explains, never a sentence. There is exactly one
    /// because a list of seven complaints is not advice: the answer to "what
    /// should I do next" has to be one thing, and it is whichever factor is
    /// furthest from 1.
    Shortfall {
        /// Nothing usable has been captured in this category at all.
        NoSamples => "no_samples",
        /// Some, but below the configured target.
        TooFewSamples => "too_few_samples",
        /// The answers are shorter than a shape can be read from.
        AnswersTooShort => "answers_too_short",
        /// The same question, asked again. Specification §7 step 3: ten
        /// near-identical questions are worth less than three varied ones.
        TooSimilar => "too_similar",
        /// The captures themselves were uncertain.
        LowConfidence => "low_confidence",
        /// Nothing has been trained here for long enough that it may no longer
        /// be how this person answers.
        Stale => "stale",
        /// The answers do not agree with each other about their own shape.
        Inconsistent => "inconsistent",
    }
}

/// Where one category stands, and what would move it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryReadiness {
    pub category: VoiceCategory,
    /// The product of the five factors below, `0..=1`.
    pub readiness: f32,
    pub level: ReadinessLevel,
    /// Answers captured in this category, usable or not.
    pub samples: usize,
    /// Those that cleared the gates they were eligible for.
    pub usable_samples: usize,
    /// Distinct questions behind them.
    pub questions_asked: usize,
    pub coverage: f32,
    pub quality: f32,
    pub consistency: f32,
    pub confidence: f32,
    pub recency: f32,
    pub last_trained_at_ms: Option<u64>,
    pub stale: bool,
    /// What is missing, as data. `None` when nothing is.
    pub shortfall: Option<Shortfall>,
    /// Answers that would move this category one level up, at the quality it
    /// has already shown. `0` when it is already at the top.
    pub suggested_questions: usize,
}

/// One category's measurements, and the arithmetic over them.
///
/// The measurements are private because they are inputs rather than a readout:
/// what crosses IPC is [`Self::readiness`]. What they are kept for is the
/// projection — [`Self::projected`] re-runs the same formula as if more answers
/// had landed, which is what `suggested_questions` and a training plan's
/// `projected_readiness` are both built from.
#[derive(Debug, Clone)]
pub struct CategoryProgress {
    pub readiness: CategoryReadiness,
    measured: Measured,
}

impl CategoryProgress {
    pub const fn category(&self) -> VoiceCategory {
        self.measured.category
    }

    /// What readiness would be with `extra` more answers of the quality this
    /// category has already shown, captured now.
    ///
    /// A projection and not a promise. It assumes what the plan asks for:
    /// varied questions — so the distinct count rises with the sample count —
    /// answered in the same voice, at the same length, with the same confidence
    /// as the ones already captured. A category with nothing measured yet is
    /// projected at the configured target instead, because there is nothing
    /// else to go on and a plan that assumed the worst would recommend nothing.
    pub fn projected(&self, extra: usize, config: &ReadinessConfig, now_ms: u64) -> f32 {
        self.measured
            .with_added(extra, config, now_ms)
            .factors(config, now_ms)
            .readiness
    }

    /// How many more answers it takes to reach `target`, capped by
    /// `max_suggested_questions`.
    ///
    /// `0` when the category is already there. The cap is returned rather than
    /// zero when no number of answers would do it: a category held back by its
    /// consistency cannot be fixed by volume, and saying "0 more" would read as
    /// "nothing needed".
    pub fn questions_to_reach(
        &self,
        target: ReadinessLevel,
        config: &ReadinessConfig,
        now_ms: u64,
    ) -> usize {
        if self.readiness.level >= target {
            return 0;
        }
        (1..=config.max_suggested_questions.max(1))
            .find(|extra| level_for(self.projected(*extra, config, now_ms), config) >= target)
            .unwrap_or_else(|| config.max_suggested_questions.max(1))
    }
}

/// The measurements one category's readiness is computed from.
#[derive(Debug, Clone, Copy)]
struct Measured {
    category: VoiceCategory,
    samples: usize,
    usable: usize,
    /// Distinct question fingerprints behind every counted answer, usable or
    /// not. What the panel shows: an answer too short to learn from was still
    /// a question this candidate was asked.
    asked: usize,
    /// Distinct fingerprints behind the *usable* answers. What the arithmetic
    /// uses, because a question whose answer taught nothing has not been
    /// covered however clearly it was put.
    distinct: usize,
    mean_words: f32,
    mean_confidence: f32,
    /// How alike the shape of the kept samples is, from
    /// [`crate::voice::extractor::style_consistency`].
    consistency: f32,
    last_trained_at_ms: Option<u64>,
}

/// The five factors, and the product of them.
#[derive(Debug, Clone, Copy)]
struct Factors {
    coverage: f32,
    quality: f32,
    /// The length half of quality, kept separately because it is the half a
    /// shortfall can name.
    length: f32,
    consistency: f32,
    confidence: f32,
    recency: f32,
    /// Distinct questions over usable answers. Not a factor in the product —
    /// asking the same question twice already fails to raise coverage — but it
    /// is a shortfall worth naming on its own.
    diversity: f32,
    readiness: f32,
}

impl Measured {
    /// The empty category: asked nothing, kept nothing.
    const fn nothing(category: VoiceCategory) -> Self {
        Self {
            category,
            samples: 0,
            usable: 0,
            asked: 0,
            distinct: 0,
            mean_words: 0.0,
            mean_confidence: 0.0,
            // Nothing to disagree with itself. Coverage is what holds an empty
            // category at zero, and it does so on its own.
            consistency: 1.0,
            last_trained_at_ms: None,
        }
    }

    fn factors(&self, config: &ReadinessConfig, now_ms: u64) -> Factors {
        let target = config.target_samples.max(1) as f32;
        // Usable answers against the target, capped by how many different
        // questions they answer. Six answers to one question are six samples
        // and one question covered, and specification §7 step 3 is explicit
        // that the second reading is the one that matters — without the cap a
        // category could be asked the same thing until it read as finished.
        let varied = if config.min_distinct_ratio <= 0.0 {
            f32::INFINITY
        } else {
            self.distinct as f32 / (target * config.min_distinct_ratio)
        };
        let coverage = unit((self.usable as f32 / target).min(varied));
        let length = unit(self.mean_words / config.target_answer_words.max(1) as f32);
        let confidence = unit(self.mean_confidence);
        let against_minimum = if config.min_confidence <= 0.0 {
            1.0
        } else {
            unit(self.mean_confidence / config.min_confidence as f32)
        };

        let weights = config.length_weight + config.confidence_weight;
        let quality = if weights <= 0.0 {
            // Refused by `ReadinessConfig::validate`; treated as "no opinion"
            // rather than as a division by zero for a configuration that
            // somehow reached here anyway.
            1.0
        } else {
            unit(
                (length * config.length_weight + against_minimum * config.confidence_weight)
                    / weights,
            )
        };

        let consistency = unit(self.consistency);
        let recency = self.recency(config, now_ms);
        let diversity = if self.usable == 0 {
            // Nothing asked cannot be repetitive, and `NoSamples` is the
            // shortfall that belongs to an empty category.
            1.0
        } else {
            unit(self.distinct as f32 / self.usable as f32)
        };

        Factors {
            coverage,
            quality,
            length,
            consistency,
            confidence,
            recency,
            diversity,
            readiness: unit(coverage * quality * consistency * confidence * recency),
        }
    }

    /// How much of this category's training still counts.
    ///
    /// Exponential decay on a configurable half-life rather than a cliff: the
    /// day after a category goes stale is not meaningfully different from the
    /// day before, and a step there would make the panel move for no reason
    /// anybody could see. A category nobody has ever trained decays to nothing
    /// immediately, which is what having no last-trained date means.
    fn recency(&self, config: &ReadinessConfig, now_ms: u64) -> f32 {
        let Some(last) = self.last_trained_at_ms else {
            return 0.0;
        };
        let elapsed_days = now_ms.saturating_sub(last) as f32 / 86_400_000.0;
        let half_life = config.recency_half_life_days.max(f32::EPSILON);
        unit((0.5f32).powf(elapsed_days / half_life))
    }

    /// This category with `extra` more answers, captured now.
    fn with_added(&self, extra: usize, config: &ReadinessConfig, now_ms: u64) -> Self {
        if extra == 0 {
            return *self;
        }
        // What a new answer is assumed to be: this category's own measured
        // answer, or one that clears the configured target when there is
        // nothing measured to go on.
        let (words, confidence) = if self.usable == 0 {
            (config.target_answer_words as f32, 1.0)
        } else {
            (self.mean_words, self.mean_confidence)
        };
        let blend = |mean: f32, assumed: f32| {
            (mean * self.usable as f32 + assumed * extra as f32) / (self.usable + extra) as f32
        };

        Self {
            samples: self.samples + extra,
            usable: self.usable + extra,
            // A plan asks for varied questions, so every projected answer is a
            // question this category has not been asked.
            asked: self.asked + extra,
            distinct: self.distinct + extra,
            mean_words: blend(self.mean_words, words),
            mean_confidence: blend(self.mean_confidence, confidence),
            last_trained_at_ms: Some(now_ms),
            ..*self
        }
    }
}

/// The normalised question, hashed.
///
/// The application's one normaliser, so "the same question" means the same
/// thing to the coverage record, the pairing machine and the harvester. Hashed
/// rather than stored twice because this is what a question is *compared* by,
/// and the wording itself is on the entry beside it for anything that has to
/// show it to a person or to a model.
pub fn fingerprint(question: &str) -> String {
    let normalised = crate::answer::supervisor::normalize_question(question);
    format!("qf_{}", &blake3::hash(normalised.as_bytes()).to_hex()[..16])
}

/// Where every category stands.
///
/// One entry per [`VoiceCategory`], in declaration order and including the ones
/// with nothing in them — a category missing from the list would read as a
/// category that does not exist, and "you have never trained this" is the most
/// useful thing the panel can say.
pub fn assess(
    coverage: &[CoverageEntry],
    profile: &CandidateVoiceProfile,
    voice: &VoiceConfig,
    config: &ReadinessConfig,
    now_ms: u64,
) -> Vec<CategoryProgress> {
    VoiceCategory::ALL
        .iter()
        .map(|category| {
            let measured = measure(*category, coverage, profile, voice);
            progress(measured, config, now_ms)
        })
        .collect()
}

/// The mean readiness across every category, `0..=1`.
///
/// A plain mean rather than a weighted one: no category is more important than
/// another until somebody names a role, and that weighting belongs to the plan.
pub fn overall(progress: &[CategoryProgress]) -> f32 {
    if progress.is_empty() {
        return 0.0;
    }
    let total: f32 = progress.iter().map(|entry| entry.readiness.readiness).sum();
    unit(total / progress.len() as f32)
}

fn measure(
    category: VoiceCategory,
    coverage: &[CoverageEntry],
    profile: &CandidateVoiceProfile,
    voice: &VoiceConfig,
) -> Measured {
    let counted: Vec<&CoverageEntry> = coverage
        .iter()
        .filter(|entry| entry.counts_towards_a_category() && entry.category == category)
        .collect();
    if counted.is_empty() {
        return Measured::nothing(category);
    }

    let usable: Vec<&&CoverageEntry> = counted.iter().filter(|entry| entry.usable).collect();
    let asked = distinct_questions(counted.iter().copied());
    let fingerprints = distinct_questions(usable.iter().map(|entry| **entry));

    let count = usable.len().max(1) as f32;
    let mean_words = usable.iter().map(|entry| entry.words as f32).sum::<f32>() / count;
    let mean_confidence = usable
        .iter()
        .map(|entry| entry.confidence as f32)
        .sum::<f32>()
        / count;

    // The kept samples, which are the only ones whose shape can be compared.
    let examples: Vec<&VoiceExample> = profile
        .usable_examples(voice.min_example_words)
        .filter(|example| example.category == category)
        .collect();

    Measured {
        category,
        samples: counted.len(),
        usable: usable.len(),
        asked,
        distinct: fingerprints,
        mean_words,
        mean_confidence,
        consistency: crate::voice::extractor::style_consistency(&examples),
        last_trained_at_ms: counted.iter().map(|entry| entry.at_ms).max(),
    }
}

/// How many different questions a set of answers is behind.
fn distinct_questions<'a>(entries: impl Iterator<Item = &'a CoverageEntry>) -> usize {
    let mut fingerprints: Vec<&str> = entries
        .map(|entry| entry.question_fingerprint.as_str())
        .collect();
    fingerprints.sort_unstable();
    fingerprints.dedup();
    fingerprints.len()
}

fn progress(measured: Measured, config: &ReadinessConfig, now_ms: u64) -> CategoryProgress {
    let factors = measured.factors(config, now_ms);
    let level = level_for(factors.readiness, config);
    let stale = measured.last_trained_at_ms.is_some() && factors.recency < config.stale_below;

    let readiness = CategoryReadiness {
        category: measured.category,
        readiness: factors.readiness,
        level,
        samples: measured.samples,
        usable_samples: measured.usable,
        questions_asked: measured.asked,
        coverage: factors.coverage,
        quality: factors.quality,
        consistency: factors.consistency,
        confidence: factors.confidence,
        recency: factors.recency,
        last_trained_at_ms: measured.last_trained_at_ms,
        stale,
        shortfall: shortfall_for(&measured, &factors, config),
        suggested_questions: 0,
    };

    let mut entry = CategoryProgress {
        readiness,
        measured,
    };
    // Computed last, because it is defined against the level the rest of this
    // just produced.
    entry.readiness.suggested_questions = match level.next() {
        Some(next) => entry.questions_to_reach(next, config, now_ms),
        None => 0,
    };
    entry
}

/// Which rung a readiness figure sits on.
///
/// Public because specification §12 asks for the ladder rather than the number
/// *everywhere* a readiness or a confidence is shown, and the thresholds live
/// in `[training.readiness]` where a renderer cannot see them. A second copy of
/// this mapping in TypeScript would be a second thing to forget when somebody
/// retunes the configuration.
pub fn level_for(readiness: f32, config: &ReadinessConfig) -> ReadinessLevel {
    let thresholds = config.thresholds();
    let mut level = ReadinessLevel::NotTrained;
    for (index, threshold) in thresholds.iter().enumerate() {
        if readiness >= *threshold {
            // `ALL` is the ladder in order, and `thresholds` is the same ladder
            // from `Starting` up — so index + 1 is the rung this threshold
            // opens. Both are walked by a test.
            if let Some(reached) = ReadinessLevel::ALL.get(index + 1) {
                level = *reached;
            }
        }
    }
    level
}

/// The single most useful thing missing: whichever factor is furthest from 1.
///
/// Deliberately mechanical. "What should I do next" is a question about the
/// arithmetic, not about the person, and picking the lowest factor means the
/// advice cannot disagree with the number beside it. Ties go to the earlier
/// entry, which is why the order below runs from the concrete — no answers at
/// all — to the diffuse.
fn shortfall_for(
    measured: &Measured,
    factors: &Factors,
    config: &ReadinessConfig,
) -> Option<Shortfall> {
    let candidates = [
        (
            Shortfall::NoSamples,
            if measured.usable == 0 { 0.0 } else { 1.0 },
        ),
        (
            Shortfall::TooSimilar,
            // Scaled against the configured floor, so a category whose
            // questions are as varied as they are asked to be reads as 1.0
            // rather than as slightly short of perfect.
            //
            // Ahead of `TooFewSamples`, because the coverage factor is capped
            // by exactly this — so when the two agree, they agree about the
            // same six answers to one question, and "ask something different"
            // is the useful half of that.
            if config.min_distinct_ratio <= 0.0 {
                1.0
            } else {
                unit(factors.diversity / config.min_distinct_ratio)
            },
        ),
        (Shortfall::TooFewSamples, factors.coverage),
        (Shortfall::AnswersTooShort, factors.length),
        (Shortfall::LowConfidence, factors.confidence),
        (Shortfall::Stale, factors.recency),
        (Shortfall::Inconsistent, factors.consistency),
    ];

    let (shortfall, value) =
        candidates
            .into_iter()
            .fold(
                None,
                |lowest: Option<(Shortfall, f32)>, candidate| match lowest {
                    Some((_, best)) if best <= candidate.1 => lowest,
                    _ => Some(candidate),
                },
            )?;
    (value < 1.0).then_some(shortfall)
}

fn unit(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::training::kinds::CaptureKind;

    const DAY_MS: u64 = 86_400_000;
    const NOW: u64 = 1_800_000_000_000;

    fn config() -> ReadinessConfig {
        ReadinessConfig::default()
    }

    /// One answer that was captured, as full and as confident as they come.
    fn entry(category: VoiceCategory, question: &str, at_ms: u64) -> CoverageEntry {
        CoverageEntry {
            question_fingerprint: fingerprint(question),
            question: question.to_owned(),
            category,
            pair_id: None,
            difficulty: 3,
            at_ms,
            words: 80,
            confidence: 1.0,
            usable: true,
            capture_kind: CaptureKind::Interview,
        }
    }

    /// `count` answers to different questions, all captured now.
    fn full_set(category: VoiceCategory, count: usize) -> Vec<CoverageEntry> {
        (0..count)
            .map(|index| entry(category, &format!("question number {index}"), NOW))
            .collect()
    }

    fn assessed(coverage: &[CoverageEntry], now_ms: u64) -> Vec<CategoryProgress> {
        assess(
            coverage,
            &CandidateVoiceProfile::default(),
            &VoiceConfig::default(),
            &config(),
            now_ms,
        )
    }

    fn of(progress: &[CategoryProgress], category: VoiceCategory) -> CategoryReadiness {
        progress
            .iter()
            .find(|entry| entry.category() == category)
            .expect("every category is assessed")
            .readiness
            .clone()
    }

    #[test]
    fn a_category_with_nothing_in_it_is_not_trained_at_zero() {
        let progress = assessed(&[], NOW);
        assert_eq!(progress.len(), VoiceCategory::ALL.len());

        for entry in &progress {
            let readiness = &entry.readiness;
            assert!(
                (readiness.readiness - 0.0).abs() < f32::EPSILON,
                "{} scored {}",
                readiness.category,
                readiness.readiness
            );
            assert_eq!(readiness.level, ReadinessLevel::NotTrained);
            assert_eq!(readiness.shortfall, Some(Shortfall::NoSamples));
            assert_eq!(readiness.samples, 0);
            assert_eq!(readiness.usable_samples, 0);
            assert!(readiness.last_trained_at_ms.is_none());
            assert!(
                !readiness.stale,
                "a category nobody has trained is untrained, not stale"
            );
            assert!(
                readiness.suggested_questions > 0,
                "and it must say how to start"
            );
        }
    }

    #[test]
    fn every_factor_at_one_is_a_readiness_of_one() {
        // The formula itself. Six varied answers, all long, all certain, all
        // captured this instant, and no kept samples to disagree with each
        // other — every factor is exactly 1, so the product must be.
        let coverage = full_set(VoiceCategory::SystemDesign, config().target_samples);
        let readiness = of(&assessed(&coverage, NOW), VoiceCategory::SystemDesign);

        for (name, factor) in [
            ("coverage", readiness.coverage),
            ("quality", readiness.quality),
            ("consistency", readiness.consistency),
            ("confidence", readiness.confidence),
            ("recency", readiness.recency),
        ] {
            assert!(
                (factor - 1.0).abs() < 1e-5,
                "{name} was {factor}, and every factor was set up to be 1.0"
            );
        }
        assert!((readiness.readiness - 1.0).abs() < 1e-5);
        assert_eq!(readiness.level, ReadinessLevel::WellCalibrated);
        assert_eq!(readiness.shortfall, None, "nothing is missing");
        assert_eq!(
            readiness.suggested_questions, 0,
            "and there is no level above this one to suggest questions towards"
        );
    }

    #[test]
    fn a_stale_category_loses_its_recency_and_keeps_its_coverage() {
        // The property a product formula exists for: the answers are still
        // there and still good, and the category is no longer ready.
        let coverage = full_set(VoiceCategory::Leadership, config().target_samples);
        let fresh = of(&assessed(&coverage, NOW), VoiceCategory::Leadership);
        let old = of(
            &assessed(&coverage, NOW + 120 * DAY_MS),
            VoiceCategory::Leadership,
        );

        assert!(!fresh.stale);
        assert!(old.stale, "four months without training this category");
        assert!(
            (old.coverage - fresh.coverage).abs() < f32::EPSILON,
            "the answers did not go anywhere"
        );
        assert_eq!(old.usable_samples, fresh.usable_samples);
        assert!(old.recency < fresh.recency);
        assert!(old.readiness < fresh.readiness);
        assert_eq!(old.shortfall, Some(Shortfall::Stale));
        assert_eq!(
            old.last_trained_at_ms,
            Some(NOW),
            "and it still says when it was last trained"
        );
    }

    #[test]
    fn recency_halves_over_the_configured_half_life() {
        let coverage = full_set(VoiceCategory::Coding, config().target_samples);
        let half_life = config().recency_half_life_days as u64 * DAY_MS;
        let later = of(&assessed(&coverage, NOW + half_life), VoiceCategory::Coding);

        assert!(
            (later.recency - 0.5).abs() < 0.01,
            "a half-life is a half: {}",
            later.recency
        );
    }

    #[test]
    fn the_ladder_is_the_configured_one() {
        // The thresholds decide the level and nothing else does, so a build
        // that shipped a different ladder would fail here rather than in
        // somebody's panel.
        let config = ReadinessConfig {
            starting_at: 0.10,
            basic_at: 0.30,
            usable_at: 0.50,
            strong_at: 0.70,
            well_calibrated_at: 0.90,
            ..config()
        };
        config.validate().expect("a valid ladder");

        for (readiness, expected) in [
            (0.0, ReadinessLevel::NotTrained),
            (0.09, ReadinessLevel::NotTrained),
            (0.10, ReadinessLevel::Starting),
            (0.29, ReadinessLevel::Starting),
            (0.30, ReadinessLevel::Basic),
            (0.50, ReadinessLevel::Usable),
            (0.70, ReadinessLevel::Strong),
            (0.90, ReadinessLevel::WellCalibrated),
            (1.0, ReadinessLevel::WellCalibrated),
        ] {
            assert_eq!(level_for(readiness, &config), expected, "at {readiness}");
        }
    }

    #[test]
    fn the_suggested_questions_are_the_ones_that_actually_move_it() {
        // The claim the number makes. Three answers in, ask how many more it
        // takes to move up a rung, add exactly that many at the quality this
        // category has already shown, and the rung has to move.
        let mut coverage = full_set(VoiceCategory::Behavioral, 3);
        let before = of(&assessed(&coverage, NOW), VoiceCategory::Behavioral);
        assert!(before.suggested_questions > 0);
        assert!(before.level < ReadinessLevel::WellCalibrated);

        for index in 0..before.suggested_questions {
            coverage.push(entry(
                VoiceCategory::Behavioral,
                &format!("a further question {index}"),
                NOW,
            ));
        }
        let after = of(&assessed(&coverage, NOW), VoiceCategory::Behavioral);

        assert!(
            after.level > before.level,
            "{} answers were supposed to move {} up from {}, and it is still {}",
            before.suggested_questions,
            before.category,
            before.level,
            after.level
        );
        // And not one fewer: the number is the smallest that works.
        let mut one_short = full_set(VoiceCategory::Behavioral, 3);
        for index in 0..before.suggested_questions.saturating_sub(1) {
            one_short.push(entry(
                VoiceCategory::Behavioral,
                &format!("a further question {index}"),
                NOW,
            ));
        }
        assert_eq!(
            of(&assessed(&one_short, NOW), VoiceCategory::Behavioral).level,
            before.level,
            "one fewer answer must not have been enough"
        );
    }

    #[test]
    fn asking_the_same_question_again_is_noticed() {
        // Specification §7 step 3. Six answers, one question: coverage is met
        // and the category has learned one thing.
        let coverage: Vec<CoverageEntry> = (0..6)
            .map(|_| entry(VoiceCategory::Career, "Why are you looking?", NOW))
            .collect();
        let readiness = of(&assessed(&coverage, NOW), VoiceCategory::Career);

        assert_eq!(readiness.samples, 6);
        assert_eq!(
            readiness.questions_asked, 1,
            "one question, asked six times"
        );
        assert_eq!(readiness.shortfall, Some(Shortfall::TooSimilar));
        assert!(
            readiness.coverage < 0.3,
            "one question is not a covered category, whatever the sample count: {}",
            readiness.coverage
        );
        assert!(
            readiness.level < ReadinessLevel::Usable,
            "and asking it a seventh time must not finish the category"
        );
    }

    #[test]
    fn short_answers_are_named_as_the_thing_that_is_missing() {
        let coverage: Vec<CoverageEntry> = (0..6)
            .map(|index| CoverageEntry {
                words: 6,
                ..entry(VoiceCategory::Experience, &format!("question {index}"), NOW)
            })
            .collect();
        let readiness = of(&assessed(&coverage, NOW), VoiceCategory::Experience);

        assert_eq!(readiness.shortfall, Some(Shortfall::AnswersTooShort));
        assert!(readiness.quality < 1.0);
        assert!(readiness.coverage > 0.99, "the answers were all there");
    }

    #[test]
    fn an_uncertain_capture_is_named_as_the_thing_that_is_missing() {
        let coverage: Vec<CoverageEntry> = (0..6)
            .map(|index| CoverageEntry {
                confidence: 0.45,
                ..entry(VoiceCategory::Tradeoff, &format!("question {index}"), NOW)
            })
            .collect();
        let readiness = of(&assessed(&coverage, NOW), VoiceCategory::Tradeoff);

        assert_eq!(readiness.shortfall, Some(Shortfall::LowConfidence));
        assert!((readiness.confidence - 0.45).abs() < 1e-5);
    }

    #[test]
    fn an_answer_that_cleared_no_gate_is_counted_and_not_credited() {
        // The distinction the coverage record exists for: the question *was*
        // asked, so the category is not untouched, and the answer taught
        // nothing, so it is not ready either.
        let coverage: Vec<CoverageEntry> = (0..4)
            .map(|index| CoverageEntry {
                usable: false,
                ..entry(
                    VoiceCategory::TechnicalExplanation,
                    &format!("question {index}"),
                    NOW,
                )
            })
            .collect();
        let readiness = of(
            &assessed(&coverage, NOW),
            VoiceCategory::TechnicalExplanation,
        );

        assert_eq!(readiness.samples, 4);
        assert_eq!(readiness.usable_samples, 0);
        assert_eq!(
            readiness.questions_asked, 4,
            "an answer too short to learn from was still a question somebody was asked"
        );
        assert_eq!(readiness.shortfall, Some(Shortfall::NoSamples));
        assert_eq!(readiness.level, ReadinessLevel::NotTrained);
    }

    #[test]
    fn a_passage_read_aloud_never_makes_a_category_look_trained() {
        // Acceptance criterion 3's other half. A full set of reading
        // calibrations in a category leaves that category exactly as untrained
        // as it was, because reading a passage is not answering a question.
        let coverage: Vec<CoverageEntry> = (0..8)
            .map(|index| CoverageEntry {
                capture_kind: CaptureKind::ReadingCalibration,
                ..entry(VoiceCategory::Leadership, &format!("passage {index}"), NOW)
            })
            .collect();
        let readiness = of(&assessed(&coverage, NOW), VoiceCategory::Leadership);

        assert_eq!(readiness.samples, 0);
        assert_eq!(readiness.level, ReadinessLevel::NotTrained);
        assert_eq!(readiness.shortfall, Some(Shortfall::NoSamples));
        assert!(readiness.last_trained_at_ms.is_none());
    }

    #[test]
    fn every_level_and_every_shortfall_has_a_stable_wire_name() {
        // Adding a variant without deciding what it is called on the wire, or
        // where it sits on the ladder, breaks here.
        assert_eq!(
            ReadinessLevel::ALL,
            &[
                ReadinessLevel::NotTrained,
                ReadinessLevel::Starting,
                ReadinessLevel::Basic,
                ReadinessLevel::Usable,
                ReadinessLevel::Strong,
                ReadinessLevel::WellCalibrated,
            ]
        );
        for level in ReadinessLevel::ALL {
            assert_eq!(
                level
                    .as_str()
                    .parse::<ReadinessLevel>()
                    .expect("round trips"),
                *level
            );
        }
        assert_eq!(ReadinessLevel::default(), ReadinessLevel::NotTrained);
        assert_eq!(ReadinessLevel::NotTrained.as_str(), "not_trained");
        assert_eq!(
            ReadinessLevel::WellCalibrated.next(),
            None,
            "there is nothing above the top of the ladder"
        );
        assert_eq!(
            ReadinessLevel::NotTrained.next(),
            Some(ReadinessLevel::Starting)
        );

        assert_eq!(
            Shortfall::ALL,
            &[
                Shortfall::NoSamples,
                Shortfall::TooFewSamples,
                Shortfall::AnswersTooShort,
                Shortfall::TooSimilar,
                Shortfall::LowConfidence,
                Shortfall::Stale,
                Shortfall::Inconsistent,
            ]
        );
        for shortfall in Shortfall::ALL {
            assert_eq!(
                shortfall
                    .as_str()
                    .parse::<Shortfall>()
                    .expect("round trips"),
                *shortfall
            );
        }
    }

    #[test]
    fn every_category_is_assessed_whether_or_not_it_has_been_trained() {
        // A category missing from the list reads as a category that does not
        // exist, and "you have never trained this" is the useful sentence.
        let coverage = full_set(VoiceCategory::Coding, 2);
        let progress = assessed(&coverage, NOW);

        let categories: Vec<VoiceCategory> =
            progress.iter().map(CategoryProgress::category).collect();
        assert_eq!(categories, VoiceCategory::ALL.to_vec());
        assert!(overall(&progress) > 0.0);
        assert!(overall(&progress) < 1.0);
        assert!(overall(&[]) < f32::EPSILON, "nothing assessed is nothing");
    }

    #[test]
    fn the_same_question_worded_differently_is_the_same_fingerprint() {
        assert_eq!(
            fingerprint("Kafka or RabbitMQ?"),
            fingerprint("  kafka  or   rabbitmq  ")
        );
        assert_ne!(
            fingerprint("Kafka or RabbitMQ?"),
            fingerprint("SQL or NoSQL?")
        );
        assert!(fingerprint("anything").starts_with("qf_"));
    }
}
