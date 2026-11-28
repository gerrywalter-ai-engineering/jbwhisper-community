//! The numbers that say whether this is working.
//!
//! Specification §18, and its first line is the design constraint: these exist
//! to improve the system, not to grade the human. Nothing here is a score, and
//! the four groups answer four different questions —
//!
//! ```text
//!   session   what the last sitting actually produced
//!   voice     what the profile is made of
//!   coverage  where every category stands            (readiness, unchanged)
//!   system    what the machinery cost to run
//! ```
//!
//! **A measurement that was never taken is absent, never zero.** `docs/
//! BENCHMARKS.md` states the rule and it is the reason every system timing here
//! is an `Option`: zero reads as "instant", which is the opposite of "we never
//! measured it", and a zero quietly averaged into somebody's idea of how fast
//! this is would be worse than no number at all.
//!
//! **The system timings come from [`crate::benchmark`].** That recorder already
//! collects stage latencies from the live application, keeps the sample count
//! beside every percentile, and returns nothing at all for a stage nothing
//! exercised. A second timing mechanism beside it would be a second set of
//! numbers to reconcile, measured differently, for the same four gaps.

use serde::Serialize;

use crate::benchmark::{Benchmarks, Stage};
use crate::config::{ReadinessConfig, VoiceConfig};
use crate::voice::{CandidateVoiceProfile, DriftState, VoiceCategoryCount};

use super::readiness::{level_for, CategoryReadiness, ReadinessLevel};
use super::session::PairAnalysis;
use super::store::{AskedQuestion, QuestionOutcome};

/// Everything the diagnostics panel shows about training.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrainingMetrics {
    pub session: SessionMetrics,
    pub voice: VoiceMetrics,
    pub coverage: Vec<CategoryReadiness>,
    pub system: SystemMetrics,
}

/// What the most recent session produced.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMetrics {
    /// Which session these are about. `None` when nothing has ever been run.
    pub session_id: Option<String>,
    /// Questions put to the candidate, answered or not.
    pub questions_attempted: usize,
    pub usable_answers: usize,
    pub rejected_answers: usize,
    /// The share of answers that waited for a person, `0..=1`.
    ///
    /// `None` over a session with no answers in it: a rate over nothing is a
    /// division by zero, and reporting it as 0.0 would say every answer was
    /// filed automatically when none existed.
    pub review_rate: Option<f32>,
    pub average_answer_ms: Option<u64>,
    pub average_words: Option<usize>,
    /// Mean confidence the pairing machine had in this session's pairings.
    pub pairing_confidence: Option<f32>,
}

/// What the voice profile is made of.
///
/// Specification §18's voice list, complete. `profile_drift` was left out until
/// phase 7 rather than reported as "stable", because a state nothing computed
/// is not a state — and `insufficient_recent_data` now says the same thing
/// honestly for a profile with nothing recent behind it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceMetrics {
    pub total_samples: usize,
    pub approved_samples: usize,
    /// Usable samples per category, in the panel's display order.
    pub samples_per_category: Vec<VoiceCategoryCount>,
    pub profile_confidence: f32,
    /// The same number on the ladder of specification §12.
    pub profile_level: ReadinessLevel,
    /// The preferred answer length as a range, in sentences.
    pub preferred_answer_length: (usize, usize),
    pub directness: f32,
    pub formality: f32,
    pub technical_density: f32,
    /// Whether the profile still describes how this person speaks.
    ///
    /// Specification §9.8, and §18's "profile drift". Not a number, because the
    /// interesting distinction is between "nothing has changed" and "I have not
    /// heard you lately" and a percentage cannot carry it. The per-axis
    /// arithmetic behind it is `voice_drift`.
    pub profile_drift: DriftState,
}

/// What the machinery cost to run.
///
/// Every timing is a p50 over whatever the benchmark recorder has collected
/// since launch — the typical case rather than the tail, because these are read
/// as "how long does this take" and a p95 over four samples is the slowest of
/// four. `None` means nothing has exercised that stage in this process.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemMetrics {
    /// A closed exchange until it is a reviewable pair.
    pub pairing_latency_ms: Option<u64>,
    /// A finished transcript until every exchange in it has been read out.
    pub harvest_ms: Option<u64>,
    /// One captured pair until a model has finished reading it.
    pub analysis_ms: Option<u64>,
    /// The voice profile being derived from its samples again.
    pub rebuild_ms: Option<u64>,
    /// Training-store writes that did not land, since launch.
    ///
    /// A count and not a timing, so zero is a real answer: nothing failed.
    pub store_failures: usize,
    /// The share of read pairs where who spoke was not clear, `0..=1`.
    ///
    /// `None` when nothing has been read — the same rule as the timings, and
    /// for the same reason: a rate over no pairs is not zero, it is unmeasured.
    pub ambiguous_speaker_rate: Option<f32>,
}

/// The session half of the metrics.
pub fn session_metrics(session_id: Option<&str>, questions: &[AskedQuestion]) -> SessionMetrics {
    let answered: Vec<&AskedQuestion> = questions
        .iter()
        .filter(|question| question.answered())
        .collect();

    SessionMetrics {
        session_id: session_id.map(str::to_owned),
        questions_attempted: questions.len(),
        usable_answers: questions
            .iter()
            .filter(|question| question.outcome == QuestionOutcome::Answered && question.usable)
            .count(),
        rejected_answers: questions
            .iter()
            .filter(|question| question.outcome == QuestionOutcome::Rejected)
            .count(),
        review_rate: ratio(
            answered
                .iter()
                .filter(|question| question.needs_review)
                .count(),
            answered.len(),
        ),
        average_answer_ms: mean(answered.iter().map(|question| question.duration_ms)),
        average_words: mean(answered.iter().map(|question| question.words as u64))
            .map(|words| words as usize),
        pairing_confidence: mean_f32(answered.iter().map(|question| question.confidence as f32)),
    }
}

/// The voice half of the metrics.
pub fn voice_metrics(
    profile: &CandidateVoiceProfile,
    voice: &VoiceConfig,
    readiness: &ReadinessConfig,
    profile_drift: DriftState,
) -> VoiceMetrics {
    VoiceMetrics {
        total_samples: profile.examples.len(),
        approved_samples: profile.usable_examples(voice.min_example_words).count(),
        samples_per_category: profile
            .category_counts(voice.min_example_words)
            .into_iter()
            .map(|(category, count)| VoiceCategoryCount {
                category,
                label: category.label().to_owned(),
                count,
            })
            .collect(),
        profile_confidence: profile.confidence,
        profile_level: level_for(profile.confidence, readiness),
        preferred_answer_length: (
            profile.preferred_answer_sentences.min,
            profile.preferred_answer_sentences.max,
        ),
        directness: profile.directness,
        formality: profile.formality,
        technical_density: profile.technical_density,
        profile_drift,
    }
}

/// The system half of the metrics.
///
/// `analyses` is what a model made of the pairs of the session being reported
/// on. A pair the model could not read at all is not in it — a failed analysis
/// is not an ambiguous speaker, and counting it as one would blame the wrong
/// thing for a provider being unreachable.
pub fn system_metrics<'a>(
    benchmarks: &Benchmarks,
    store_failures: usize,
    analyses: impl Iterator<Item = &'a PairAnalysis>,
    min_speaker_confidence: f64,
) -> SystemMetrics {
    let report = benchmarks.report("training metrics");
    let typical = |stage: Stage| {
        report
            .stages
            .iter()
            .find(|summary| summary.stage == stage)
            .map(|summary| summary.p50_ms)
    };

    let mut read = 0usize;
    let mut ambiguous = 0usize;
    for analysis in analyses {
        read += 1;
        if analysis.ambiguity.is_some() || analysis.speaker_confidence < min_speaker_confidence {
            ambiguous += 1;
        }
    }

    SystemMetrics {
        pairing_latency_ms: typical(Stage::TrainingPairing),
        harvest_ms: typical(Stage::TrainingHarvest),
        analysis_ms: typical(Stage::TrainingPairAnalysis),
        rebuild_ms: typical(Stage::VoiceProfileRebuild),
        store_failures,
        ambiguous_speaker_rate: ratio(ambiguous, read),
    }
}

/// A share of a total, or `None` over nothing.
fn ratio(part: usize, whole: usize) -> Option<f32> {
    (whole > 0).then(|| (part as f32 / whole as f32).clamp(0.0, 1.0))
}

/// The mean, or `None` over nothing.
fn mean(values: impl Iterator<Item = u64>) -> Option<u64> {
    let mut total: u64 = 0;
    let mut count: u64 = 0;
    for value in values {
        total = total.saturating_add(value);
        count += 1;
    }
    (count > 0).then(|| total / count)
}

/// The mean of a set of fractions, or `None` over nothing.
fn mean_f32(values: impl Iterator<Item = f32>) -> Option<f32> {
    let mut total = 0.0f32;
    let mut count = 0usize;
    for value in values {
        total += value;
        count += 1;
    }
    (count > 0).then(|| total / count as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::training::kinds::{CaptureKind, Speaker};
    use crate::voice::VoiceCategory;

    fn asked(outcome: QuestionOutcome, usable: bool, needs_review: bool) -> AskedQuestion {
        AskedQuestion {
            revision: 1,
            question: "How would you shard this?".to_owned(),
            question_fingerprint: crate::training::readiness::fingerprint("How would you shard?"),
            follow_up_to: None,
            revisit_of: None,
            category: VoiceCategory::SystemDesign,
            difficulty: 3,
            capture_kind: CaptureKind::Interview,
            at_ms: 1_800_000_000_000,
            outcome,
            pair_id: Some("tq_1".to_owned()),
            words: 100,
            duration_ms: 50_000,
            confidence: 0.8,
            usable,
            needs_review,
            evidence_saved: false,
        }
    }

    fn analysis(speaker_confidence: f64, ambiguity: Option<&str>) -> PairAnalysis {
        PairAnalysis {
            addresses_question: true,
            complete: true,
            contains_candidate_facts: true,
            evidence_suitable: true,
            voice_suitable: true,
            speaker: Speaker::Candidate,
            speaker_confidence,
            ambiguity: ambiguity.map(str::to_owned),
            rationale: "It names what was changed.".to_owned(),
            category: "System Design".to_owned(),
            confidence: 0.9,
        }
    }

    #[test]
    fn a_stage_nothing_exercised_is_absent_rather_than_instant() {
        // The rule `docs/BENCHMARKS.md` states, and the reason every timing
        // here is an Option: zero reads as "took no time at all".
        let benchmarks = Benchmarks::new();
        let system = system_metrics(&benchmarks, 0, std::iter::empty(), 0.6);

        assert_eq!(system.pairing_latency_ms, None);
        assert_eq!(system.harvest_ms, None);
        assert_eq!(system.analysis_ms, None);
        assert_eq!(system.rebuild_ms, None);
        assert_eq!(system.ambiguous_speaker_rate, None);
        // A counter is different: nothing failed is a real answer.
        assert_eq!(system.store_failures, 0);
    }

    #[test]
    fn a_stage_that_was_measured_reports_what_it_measured() {
        let benchmarks = Benchmarks::new();
        benchmarks.record(Stage::TrainingPairing, 900);
        benchmarks.record(Stage::TrainingPairing, 1_100);
        benchmarks.record(Stage::VoiceProfileRebuild, 12);

        let system = system_metrics(&benchmarks, 3, std::iter::empty(), 0.6);

        assert_eq!(system.pairing_latency_ms, Some(900));
        assert_eq!(system.rebuild_ms, Some(12));
        assert_eq!(system.harvest_ms, None, "and the others stay absent");
        assert_eq!(system.store_failures, 3);
    }

    #[test]
    fn an_unclear_speaker_is_counted_whether_it_was_named_or_measured() {
        let analyses = [
            analysis(0.95, None),
            analysis(0.95, Some("Two people may be speaking here.")),
            analysis(0.30, None),
            analysis(0.90, None),
        ];
        let system = system_metrics(&Benchmarks::new(), 0, analyses.iter(), 0.6);

        assert_eq!(system.ambiguous_speaker_rate, Some(0.5));
    }

    #[test]
    fn a_session_with_no_answers_reports_no_rate_rather_than_a_perfect_one() {
        let questions = [
            asked(QuestionOutcome::Unanswered, false, false),
            asked(QuestionOutcome::Skipped, false, false),
        ];
        let session = session_metrics(Some("monday"), &questions);

        assert_eq!(session.questions_attempted, 2);
        assert_eq!(session.usable_answers, 0);
        assert_eq!(session.review_rate, None);
        assert_eq!(session.average_answer_ms, None);
        assert_eq!(session.average_words, None);
        assert_eq!(session.pairing_confidence, None);
    }

    #[test]
    fn the_review_rate_is_over_the_answers_that_arrived() {
        let questions = [
            asked(QuestionOutcome::Answered, true, false),
            asked(QuestionOutcome::Answered, true, true),
            // Never answered, so it is attempted and out of the rate.
            asked(QuestionOutcome::Unanswered, false, false),
        ];
        let session = session_metrics(Some("monday"), &questions);

        assert_eq!(session.questions_attempted, 3);
        assert_eq!(session.usable_answers, 2);
        assert_eq!(session.review_rate, Some(0.5));
        assert_eq!(session.average_words, Some(100));
    }
}
