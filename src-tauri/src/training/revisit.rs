//! Asking something again, to find out whether the answer got better.
//!
//! Every question this application has ever put to the candidate is already on
//! disk with its wording — [`CoverageEntry::question`], written whenever an
//! answer arrives. Until now nothing read it back. Readiness counted the
//! entries, the generator was shown them so it would not write them again, and
//! the questions themselves were never seen twice.
//!
//! That makes one thing impossible to know, and it is the thing somebody
//! training for an interview most wants to know: **am I getting better at
//! this?** Readiness answers "how much has been learned about you", which rises
//! with volume. It does not answer "is the second answer better than the
//! first", because there has never been a second answer to the same question.
//!
//! ```text
//!   coverage.json ─► answered before, still comparable
//!                          │
//!                    at most one in five ─► asked again
//!                          │
//!            the earlier pair travels with it ─► two answers, one question
//! ```
//!
//! **The cap is a running invariant, not a quota.** A guided session has no
//! length: it runs until somebody stops it. So there is no total to take twenty
//! per cent of ahead of time, and [`may_revisit`] instead refuses any slot that
//! *would* push the share over the line. That works out to the fifth question,
//! then the tenth, and it is correct at every point in a run of any length —
//! including one that ends after three questions, which gets none, which is the
//! honest answer.
//!
//! **Which question comes back is random; that it comes back is not.** The
//! unpredictability worth having is not knowing which of your old answers is
//! about to be tested — that is what stops somebody rehearsing one and calling
//! it progress. Making the *slot* random as well would only mean some sessions
//! silently produce no comparison at all, which is the one outcome this exists
//! to prevent. So an eligible slot is always taken, and the draw decides what
//! goes in it.
//!
//! **Only questions with an answer to compare against.** An entry whose pair is
//! gone, or that never cleared the gates, is a question with nothing on the
//! other side of it. Putting one of those again would spend a fifth of the
//! session on a comparison nobody can make.

use super::store::CoverageEntry;
use crate::voice::VoiceCategory;

/// The most of a session that may be questions already answered, as a
/// percentage.
///
/// A whole number rather than a fraction because the comparison in
/// [`may_revisit`] is exact arithmetic: at twenty per cent the fifth question
/// is the first that may be a revisit, and a float that landed a hair above
/// `0.2` would silently make it the sixth.
pub const DEFAULT_SHARE_PERCENT: u32 = 20;

/// A question worth putting again, and where the earlier answer is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revisitable {
    pub question: String,
    pub fingerprint: String,
    pub category: VoiceCategory,
    /// The level it was asked at, so it can be put again at the same one. A
    /// question made easier the second time would compare two different things.
    pub difficulty: u8,
    /// The pair holding the earlier answer. Never `None` — an entry without one
    /// is not a candidate, because there would be nothing to compare against.
    pub pair_id: String,
    /// When it was last answered. Milliseconds since the Unix epoch.
    pub answered_at_ms: u64,
}

/// Whether the next question is allowed to be one already answered.
///
/// `asked` is how many have been put this session and `revisited` how many of
/// those were revisits, both counted *before* the question being decided. So
/// the question under consideration is the `asked + 1`th, and it is allowed
/// when making it a revisit would still leave the share inside the cap.
///
/// Integer arithmetic on purpose. `(revisited + 1) / (asked + 1) <= 0.2` in
/// floating point is a comparison that is right for the numbers anybody tests
/// with and wrong for some they do not, and the failure would be one question
/// of drift that nobody ever notices.
#[must_use]
pub fn may_revisit(asked: usize, revisited: usize, share_percent: u32) -> bool {
    if share_percent == 0 {
        return false;
    }
    let share = u64::from(share_percent);
    let taken = (revisited as u64 + 1) * 100;
    let total = (asked as u64 + 1) * share;
    taken <= total
}

/// Everything answered before that could be put again.
///
/// Deduplicated by fingerprint, keeping the most recent answer: the same
/// question answered three times is one thing to ask again, and the comparison
/// worth drawing is against the last attempt rather than the first.
///
/// `asked_this_session` is fingerprints, not wording — the caller has them, and
/// asking somebody the same question twice inside one sitting is a bug rather
/// than a comparison.
#[must_use]
pub fn candidates(coverage: &[CoverageEntry], asked_this_session: &[String]) -> Vec<Revisitable> {
    let mut found: Vec<Revisitable> = Vec::new();

    for entry in coverage {
        // A calibration is not a question, and an entry that failed its gates
        // has no answer worth holding a second one up against.
        if !entry.counts_towards_a_category() || !entry.usable {
            continue;
        }
        let Some(pair_id) = entry.pair_id.clone() else {
            continue;
        };
        if asked_this_session
            .iter()
            .any(|asked| asked == &entry.question_fingerprint)
        {
            continue;
        }

        let candidate = Revisitable {
            question: entry.question.clone(),
            fingerprint: entry.question_fingerprint.clone(),
            category: entry.category,
            difficulty: entry.difficulty,
            pair_id,
            answered_at_ms: entry.at_ms,
        };

        match found
            .iter_mut()
            .find(|seen| seen.fingerprint == candidate.fingerprint)
        {
            Some(seen) if seen.answered_at_ms < candidate.answered_at_ms => *seen = candidate,
            Some(_) => {}
            None => found.push(candidate),
        }
    }

    // A stable order, so the draw below is a function of its seed and not of
    // whatever order the entries happened to be written in. Oldest first, then
    // by fingerprint to break a tie that two answers in the same millisecond
    // would otherwise leave to chance.
    found.sort_by(|left, right| {
        left.answered_at_ms
            .cmp(&right.answered_at_ms)
            .then_with(|| left.fingerprint.cmp(&right.fingerprint))
    });
    found
}

/// Draw one, from a seed.
///
/// Seeded rather than sampled from the thread's generator so that the choice
/// can be asserted: "this seed picks that question" is a test, and "a question
/// came back" is not. The caller supplies something that differs per slot —
/// the session id and how many questions have been asked — which is
/// unpredictable to the candidate without being unpredictable to a test.
///
/// Uniform enough for the job. The modulo bias over a list of a few hundred
/// questions against a 64-bit draw is far below anything that matters when the
/// thing being chosen is which interview question you get.
#[must_use]
pub fn draw<'a>(candidates: &'a [Revisitable], seed: &str) -> Option<&'a Revisitable> {
    if candidates.is_empty() {
        return None;
    }
    let hash = blake3::hash(seed.as_bytes());
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&hash.as_bytes()[..8]);
    let roll = u64::from_le_bytes(bytes);

    let index = usize::try_from(roll % candidates.len() as u64).unwrap_or(0);
    candidates.get(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::training::kinds::CaptureKind;

    const DAY_MS: u64 = 86_400_000;

    fn entry(question: &str, at_ms: u64) -> CoverageEntry {
        CoverageEntry {
            question_fingerprint: super::super::readiness::fingerprint(question),
            question: question.to_owned(),
            category: VoiceCategory::Leadership,
            pair_id: Some(format!("tq_{at_ms}")),
            difficulty: 3,
            at_ms,
            words: 120,
            confidence: 0.9,
            usable: true,
            capture_kind: CaptureKind::Interview,
        }
    }

    // --- the cap ------------------------------------------------------------

    #[test]
    fn the_first_four_questions_can_never_be_revisits() {
        for asked in 0..4 {
            assert!(
                !may_revisit(asked, 0, DEFAULT_SHARE_PERCENT),
                "question {} was allowed to be a revisit",
                asked + 1
            );
        }
    }

    #[test]
    fn the_fifth_question_may_be() {
        assert!(may_revisit(4, 0, DEFAULT_SHARE_PERCENT));
    }

    #[test]
    fn a_second_revisit_waits_until_the_tenth() {
        assert!(!may_revisit(8, 1, DEFAULT_SHARE_PERCENT));
        assert!(may_revisit(9, 1, DEFAULT_SHARE_PERCENT));
    }

    /// The property the whole module exists to hold. Walked rather than
    /// reasoned about: at no point in a run of any length may the share of
    /// revisits exceed the cap.
    #[test]
    fn the_share_never_exceeds_the_cap_at_any_point_in_a_run() {
        let mut revisited = 0_usize;

        for asked in 0..500_usize {
            if may_revisit(asked, revisited, DEFAULT_SHARE_PERCENT) {
                revisited += 1;
            }
            let total = asked + 1;
            assert!(
                revisited * 100 <= total * DEFAULT_SHARE_PERCENT as usize,
                "after {total} questions, {revisited} were revisits"
            );
        }
    }

    #[test]
    fn a_share_of_zero_switches_it_off_entirely() {
        assert!(!may_revisit(1_000, 0, 0));
    }

    #[test]
    fn a_share_of_a_hundred_allows_every_slot() {
        assert!(may_revisit(0, 0, 100));
        assert!(may_revisit(7, 7, 100));
    }

    // --- what may come back -------------------------------------------------

    #[test]
    fn a_calibration_is_not_a_question_to_ask_again() {
        let mut reading = entry("Read this passage.", DAY_MS);
        reading.capture_kind = CaptureKind::ReadingCalibration;

        assert!(candidates(&[reading], &[]).is_empty());
    }

    #[test]
    fn an_answer_that_failed_its_gates_has_nothing_to_compare_against() {
        let mut thin = entry("Tell me about a disagreement.", DAY_MS);
        thin.usable = false;

        assert!(candidates(&[thin], &[]).is_empty());
    }

    #[test]
    fn an_entry_with_no_pair_is_not_a_candidate() {
        let mut orphan = entry("Tell me about a disagreement.", DAY_MS);
        orphan.pair_id = None;

        assert!(candidates(&[orphan], &[]).is_empty());
    }

    #[test]
    fn nothing_asked_this_session_comes_back_in_the_same_session() {
        let asked = entry("Tell me about a disagreement.", DAY_MS);
        let fingerprint = asked.question_fingerprint.clone();

        assert!(candidates(&[asked], &[fingerprint]).is_empty());
    }

    #[test]
    fn the_same_question_answered_twice_is_one_candidate_at_its_latest_answer() {
        let first = entry("Tell me about a disagreement.", DAY_MS);
        let again = entry("Tell me about a disagreement.", 30 * DAY_MS);

        let found = candidates(&[first, again], &[]);

        assert_eq!(found.len(), 1);
        assert_eq!(found[0].answered_at_ms, 30 * DAY_MS);
        assert_eq!(found[0].pair_id, format!("tq_{}", 30 * DAY_MS));
    }

    #[test]
    fn a_candidate_keeps_the_level_it_was_asked_at() {
        let mut hard = entry("What would change your mind?", DAY_MS);
        hard.difficulty = 5;

        assert_eq!(candidates(&[hard], &[])[0].difficulty, 5);
    }

    #[test]
    fn candidates_come_back_in_a_stable_order() {
        let entries = vec![
            entry("Third.", 3 * DAY_MS),
            entry("First.", DAY_MS),
            entry("Second.", 2 * DAY_MS),
        ];

        let order: Vec<String> = candidates(&entries, &[])
            .into_iter()
            .map(|found| found.question)
            .collect();

        assert_eq!(order, vec!["First.", "Second.", "Third."]);
    }

    // --- the draw -----------------------------------------------------------

    #[test]
    fn nothing_to_draw_from_is_not_a_panic() {
        assert_eq!(draw(&[], "seed"), None);
    }

    #[test]
    fn the_same_seed_draws_the_same_question() {
        let pool = candidates(
            &[
                entry("First.", DAY_MS),
                entry("Second.", 2 * DAY_MS),
                entry("Third.", 3 * DAY_MS),
            ],
            &[],
        );

        assert_eq!(draw(&pool, "session-a:4"), draw(&pool, "session-a:4"));
    }

    #[test]
    fn different_slots_do_not_all_draw_the_same_question() {
        let pool = candidates(
            &(0..40)
                .map(|index| entry(&format!("Question {index}."), (index + 1) as u64 * DAY_MS))
                .collect::<Vec<_>>(),
            &[],
        );

        let drawn: std::collections::HashSet<&str> = (0..20)
            .filter_map(|slot| draw(&pool, &format!("session-a:{slot}")))
            .map(|found| found.question.as_str())
            .collect();

        // Not a distribution test — just that the seed is actually reaching the
        // draw. A `draw` that ignored it would return one question twenty times.
        assert!(
            drawn.len() > 5,
            "twenty slots drew only {} questions",
            drawn.len()
        );
    }

    #[test]
    fn a_draw_always_lands_inside_the_pool() {
        let pool = candidates(&[entry("Only one.", DAY_MS)], &[]);

        for slot in 0..50 {
            assert_eq!(
                draw(&pool, &format!("s:{slot}")).map(|found| found.question.as_str()),
                Some("Only one.")
            );
        }
    }
}
