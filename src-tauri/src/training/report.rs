//! What a training session came to.
//!
//! Specification §7 step 9. One document, written once, at stop:
//!
//! ```text
//!   questions.json ─┐
//!   session.json ───┼─► report ─► report.json
//!   readiness ──────┤
//!   plan ───────────┘
//! ```
//!
//! **It is not a mark.** Specification §18 opens by saying these numbers exist
//! to improve the system rather than to grade the person, and every figure here
//! is a count of something that happened or arithmetic over it. There is no
//! score, no grade and no ranking of the candidate against anything.
//!
//! **It is written from files, not from memory.** The review queue is cleared
//! when the next session starts, so a report built from it could only ever
//! describe the session that just ended. Everything here comes from documents
//! in the session's own directory, which is why a report can still be produced
//! for a session that finished last week.
//!
//! **`profile_before` is snapshotted at Start.** The report's job is to say what
//! the session changed, and by the time anybody asks the profile has already
//! moved. There is no record of what it used to be, and deriving one backwards
//! from the samples the session added would be a guess wearing the clothes of a
//! measurement — so [`crate::training::store::StoredSession`] carries the
//! snapshot from the moment the session opened.
//!
//! **`next_actions` is [`crate::training::plan::build`].** A second recommender
//! would be a second thing to disagree with the training plan the panel already
//! shows, and the two would drift the first time either was tuned.

use serde::{Deserialize, Serialize};

use crate::config::ReadinessConfig;
use crate::voice::{CandidateVoiceProfile, SpeechPace, VoiceTone};

use super::plan::TrainingPlanItem;
use super::readiness::{level_for, CategoryProgress, CategoryReadiness, ReadinessLevel};
use super::session::TrainingMode;
use super::store::{AskedQuestion, QuestionOutcome};

/// How many categories the report names on each side.
///
/// Two, because specification §7 step 9's worked example names two. A report
/// that listed all nine under both headings would be the readiness table again
/// with a different title.
const REPORTED_CATEGORIES: usize = 2;

/// The voice profile at one moment.
///
/// Deliberately small. A full profile is examples and phrase lists, and a
/// report that embedded two of them would be mostly the candidate's own
/// sentences printed twice — what a reader wants is the five things that
/// actually moved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSnapshot {
    pub confidence: f32,
    /// The same number on the ladder of specification §12.
    ///
    /// Carried rather than left to the renderer: the mapping is thresholds from
    /// `[training.readiness]`, which the renderer cannot see, and a second copy
    /// of it in TypeScript is a second thing to get out of step with a
    /// configuration change.
    pub level: ReadinessLevel,
    pub sample_count: usize,
    pub tone: VoiceTone,
    /// The preferred answer length as a range, in sentences.
    pub preferred_sentences: (usize, usize),
    /// `None` until something with usable timings has been captured.
    pub pace: Option<SpeechPace>,
}

impl ProfileSnapshot {
    /// Take the snapshot.
    ///
    /// No `VoiceConfig`, deliberately, unlike every other projection of this
    /// profile: the counts here are the store's own totals rather than the
    /// usable subset, so nothing about this reading depends on where the
    /// minimum example length happens to be set today. A report written last
    /// month must not change because a threshold moved this morning.
    pub fn of(profile: &CandidateVoiceProfile, readiness: &ReadinessConfig) -> Self {
        Self {
            confidence: profile.confidence,
            level: level_for(profile.confidence, readiness),
            // Every sample the store holds, not just the usable ones: this is
            // the number the report's `voice_samples_added` is a difference of,
            // and a sample that arrived is a sample the session added whether
            // or not it was long enough to be drawn on yet.
            sample_count: profile.examples.len(),
            tone: profile.tone,
            preferred_sentences: (
                profile.preferred_answer_sentences.min,
                profile.preferred_answer_sentences.max,
            ),
            pace: profile.pace,
        }
    }
}

/// What one training session came to.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrainingReport {
    pub session_id: String,
    pub mode: TrainingMode,
    pub started_at_ms: u64,
    pub duration_ms: u64,
    /// Every question put to the candidate, answered or not.
    ///
    /// From `questions.json` rather than from the coverage record, which only
    /// ever hears about a question once an answer has arrived for it.
    pub questions: usize,
    /// Answers that cleared the gates they were eligible for.
    pub usable: usize,
    /// Answers left for a person rather than filed on their own.
    ///
    /// A different question from [`Self::usable`] and not its complement: one
    /// asks what the answer taught, the other whether the machine was sure
    /// enough to act alone, and an answer can be both.
    pub needs_review: usize,
    pub rejected: usize,
    pub voice_samples_added: usize,
    pub evidence_entries_added: usize,
    /// Mean over the answers that arrived. Zero for a session with none, which
    /// is the honest reading of "no answers ran for any length of time".
    pub average_answer_ms: u64,
    pub average_words: usize,
    pub strongest: Vec<CategoryReadiness>,
    pub weakest: Vec<CategoryReadiness>,
    pub profile_before: ProfileSnapshot,
    pub profile_after: ProfileSnapshot,
    /// What to train next. The training plan, not a second opinion about it.
    pub next_actions: Vec<TrainingPlanItem>,
}

/// Everything a report is built from.
///
/// A struct rather than a dozen arguments for the reason [`super::session::
/// PairCapture`] is one: the same report is produced at stop and rebuilt from
/// disk afterwards, and two call sites assembling ten arguments in the right
/// order is one call site assembling them in the wrong one.
#[derive(Debug)]
pub struct ReportInput<'a> {
    pub session_id: &'a str,
    pub mode: TrainingMode,
    pub started_at_ms: u64,
    /// Wall clock, at stop. Equal to `started_at_ms` for a session that has not
    /// stopped, which reads as a zero duration rather than as a negative one.
    pub ended_at_ms: u64,
    pub questions: &'a [AskedQuestion],
    pub profile_before: ProfileSnapshot,
    pub profile_after: ProfileSnapshot,
    /// Where every category stands *after* the session.
    pub progress: &'a [CategoryProgress],
    pub next_actions: Vec<TrainingPlanItem>,
}

/// Build the report.
///
/// Pure arithmetic over what it is handed — no clock, no store, no model — so
/// the same inputs produce the same document whether it is being written at
/// stop or rebuilt from files a week later.
pub fn build(input: ReportInput<'_>) -> TrainingReport {
    let answered: Vec<&AskedQuestion> = input
        .questions
        .iter()
        .filter(|question| question.answered())
        .collect();

    TrainingReport {
        session_id: input.session_id.to_owned(),
        mode: input.mode,
        started_at_ms: input.started_at_ms,
        duration_ms: input.ended_at_ms.saturating_sub(input.started_at_ms),
        questions: input.questions.len(),
        usable: input
            .questions
            .iter()
            .filter(|question| question.outcome == QuestionOutcome::Answered && question.usable)
            .count(),
        needs_review: input
            .questions
            .iter()
            .filter(|question| {
                question.outcome == QuestionOutcome::Answered && question.needs_review
            })
            .count(),
        rejected: input
            .questions
            .iter()
            .filter(|question| question.outcome == QuestionOutcome::Rejected)
            .count(),
        // A difference rather than a tally kept alongside. The voice store is
        // the only thing that knows whether a sample was actually admitted —
        // it refuses duplicates and anything too short to show a shape — so
        // counting the attempts here would report samples that were never kept.
        voice_samples_added: input
            .profile_after
            .sample_count
            .saturating_sub(input.profile_before.sample_count),
        evidence_entries_added: input
            .questions
            .iter()
            .filter(|question| question.evidence_saved)
            .count(),
        average_answer_ms: mean(answered.iter().map(|question| question.duration_ms)),
        average_words: mean(answered.iter().map(|question| question.words as u64)) as usize,
        strongest: strongest(input.progress),
        weakest: weakest(input.progress),
        profile_before: input.profile_before,
        profile_after: input.profile_after,
        next_actions: input.next_actions,
    }
}

/// The mean, or zero over nothing.
///
/// Written out rather than left to `sum / len` at three call sites, because two
/// of the three are over a list that is empty in the ordinary case: a session
/// somebody started and stopped without saying anything must produce a report,
/// not a panic.
fn mean(values: impl Iterator<Item = u64>) -> u64 {
    let mut total: u64 = 0;
    let mut count: u64 = 0;
    for value in values {
        total = total.saturating_add(value);
        count += 1;
    }
    if count == 0 {
        return 0;
    }
    total / count
}

/// The categories this candidate is furthest along in.
///
/// Categories with nothing in them are left out. "Strongest: Leadership, 0%" is
/// not a strength, and printing it under that heading would be the report
/// telling somebody something untrue about themselves — which is the one thing
/// specification §18 rules out.
fn strongest(progress: &[CategoryProgress]) -> Vec<CategoryReadiness> {
    let mut ranked: Vec<&CategoryProgress> = progress
        .iter()
        .filter(|entry| entry.readiness.usable_samples > 0 && entry.readiness.readiness > 0.0)
        .collect();
    // Descending, and ties fall back to the declaration order of the category
    // so the same measurements always name the same two.
    ranked.sort_by(|left, right| {
        right
            .readiness
            .readiness
            .total_cmp(&left.readiness.readiness)
            .then_with(|| order(left).cmp(&order(right)))
    });
    ranked
        .into_iter()
        .take(REPORTED_CATEGORIES)
        .map(|entry| entry.readiness.clone())
        .collect()
}

/// The categories that need the most work.
///
/// Everything is eligible here, including a category with nothing in it — that
/// is exactly the one worth naming — but never a category already named as a
/// strength, which only happens when there is barely anything to rank.
fn weakest(progress: &[CategoryProgress]) -> Vec<CategoryReadiness> {
    let strong: Vec<_> = strongest(progress)
        .into_iter()
        .map(|entry| entry.category)
        .collect();

    let mut ranked: Vec<&CategoryProgress> = progress
        .iter()
        .filter(|entry| !strong.contains(&entry.category()))
        .collect();
    ranked.sort_by(|left, right| {
        left.readiness
            .readiness
            .total_cmp(&right.readiness.readiness)
            .then_with(|| order(left).cmp(&order(right)))
    });
    ranked
        .into_iter()
        .take(REPORTED_CATEGORIES)
        .map(|entry| entry.readiness.clone())
        .collect()
}

/// Where a category sits in its own declaration order, for a stable tie-break.
fn order(entry: &CategoryProgress) -> usize {
    crate::voice::VoiceCategory::ALL
        .iter()
        .position(|category| *category == entry.category())
        .unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::VoiceConfig;
    use crate::training::kinds::CaptureKind;
    use crate::training::readiness::assess;
    use crate::training::store::CoverageEntry;
    use crate::voice::VoiceCategory;

    const NOW: u64 = 1_800_000_000_000;

    fn asked(revision: u64, outcome: QuestionOutcome) -> AskedQuestion {
        AskedQuestion {
            revision,
            question: format!("Question {revision}?"),
            question_fingerprint: crate::training::readiness::fingerprint(&format!(
                "Question {revision}?"
            )),
            follow_up_to: None,
            revisit_of: None,
            category: VoiceCategory::SystemDesign,
            difficulty: 2,
            capture_kind: CaptureKind::Interview,
            at_ms: NOW,
            outcome,
            pair_id: (outcome != QuestionOutcome::Asked).then(|| format!("tq_{revision}")),
            words: 0,
            duration_ms: 0,
            confidence: 0.0,
            usable: false,
            needs_review: false,
            evidence_saved: false,
        }
    }

    fn snapshot(samples: usize) -> ProfileSnapshot {
        ProfileSnapshot {
            confidence: 0.5,
            level: ReadinessLevel::Basic,
            sample_count: samples,
            tone: VoiceTone::ConversationalProfessional,
            preferred_sentences: (2, 5),
            pace: None,
        }
    }

    fn report(questions: &[AskedQuestion], progress: &[CategoryProgress]) -> TrainingReport {
        build(ReportInput {
            session_id: "monday",
            mode: TrainingMode::Guided,
            started_at_ms: NOW,
            ended_at_ms: NOW + 60_000,
            questions,
            profile_before: snapshot(3),
            profile_after: snapshot(7),
            progress,
            next_actions: Vec::new(),
        })
    }

    #[test]
    fn a_session_that_captured_nothing_still_produces_a_report() {
        // Every average here is over a list that is empty in this case, and
        // "started and stopped without saying anything" is an ordinary way for
        // a session to end.
        let built = report(&[], &[]);

        assert_eq!(built.questions, 0);
        assert_eq!(built.usable, 0);
        assert_eq!(built.average_answer_ms, 0);
        assert_eq!(built.average_words, 0);
        assert!(built.strongest.is_empty());
        assert!(built.weakest.is_empty());
        assert_eq!(built.duration_ms, 60_000);
    }

    #[test]
    fn a_question_nobody_answered_is_counted_and_never_called_usable() {
        let mut answered = asked(1, QuestionOutcome::Answered);
        answered.usable = true;
        answered.words = 80;
        answered.duration_ms = 40_000;

        let questions = [
            answered,
            asked(2, QuestionOutcome::Unanswered),
            asked(3, QuestionOutcome::Skipped),
        ];
        let built = report(&questions, &[]);

        assert_eq!(built.questions, 3, "all three were put to the candidate");
        assert_eq!(built.usable, 1);
        assert_eq!(built.rejected, 0);
        // And the averages are over the one that actually happened, not over
        // three with two zeroes dragging them down.
        assert_eq!(built.average_answer_ms, 40_000);
        assert_eq!(built.average_words, 80);
    }

    #[test]
    fn what_the_session_taught_the_profile_is_a_difference_of_two_snapshots() {
        let built = report(&[], &[]);
        assert_eq!(built.voice_samples_added, 4);

        // And a profile that lost samples during the session — somebody
        // deleting one mid-sitting — does not report a negative as a huge
        // positive.
        let shrunk = build(ReportInput {
            session_id: "monday",
            mode: TrainingMode::Guided,
            started_at_ms: NOW,
            ended_at_ms: NOW,
            questions: &[],
            profile_before: snapshot(7),
            profile_after: snapshot(3),
            progress: &[],
            next_actions: Vec::new(),
        });
        assert_eq!(shrunk.voice_samples_added, 0);
    }

    #[test]
    fn a_category_with_nothing_in_it_is_never_a_strength() {
        let entries: Vec<CoverageEntry> = (0..6)
            .map(|index| CoverageEntry {
                question_fingerprint: crate::training::readiness::fingerprint(&format!(
                    "design question {index}"
                )),
                question: format!("design question {index}"),
                category: VoiceCategory::SystemDesign,
                pair_id: Some(format!("tq_{index}")),
                difficulty: 3,
                at_ms: NOW,
                words: 120,
                confidence: 0.95,
                usable: true,
                capture_kind: CaptureKind::Interview,
            })
            .collect();

        let progress = assess(
            &entries,
            &CandidateVoiceProfile::default(),
            &VoiceConfig::default(),
            &ReadinessConfig::default(),
            NOW,
        );
        let built = report(&[], &progress);

        assert_eq!(
            built.strongest.len(),
            1,
            "only one category has anything in it"
        );
        assert_eq!(built.strongest[0].category, VoiceCategory::SystemDesign);
        assert_eq!(built.weakest.len(), REPORTED_CATEGORIES);
        assert!(
            !built
                .weakest
                .iter()
                .any(|entry| entry.category == VoiceCategory::SystemDesign),
            "the one category with answers in it is not also the weakest"
        );
    }
}
