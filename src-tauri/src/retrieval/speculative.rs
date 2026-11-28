//! Speculative retrieval.
//!
//! Retrieval starts while the interviewer is still speaking. By the time the
//! question ends, the notes are usually already on the table — which is the
//! difference between an answer that arrives with the pause and one that
//! arrives after it.
//!
//! What makes it safe is that speculation only ever *pre-warms*. It never
//! answers, never shows anything, and never commits: a guess that turns out
//! wrong costs one search and is discarded. The real loop still runs on the
//! finished question.

use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use tokio::sync::watch;

use crate::conversation::{InterviewState, QuestionStatus};
use crate::retrieval::fusion::Candidate;

/// How long a speculative pool stays useful.
///
/// Long enough to cover the pause between a question ending and the answer
/// starting; short enough that a pool from two questions ago is never reused.
const FRESHNESS_MS: u64 = 20_000;

/// Below this, a forming question is too vague to search for. "So could you—"
/// retrieves noise and warms nothing.
const MIN_QUESTION_CHARS: usize = 25;

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeculationStats {
    pub started: u64,
    /// Speculations whose results were used by the real answer.
    pub used: u64,
    /// Speculations discarded because the question changed underneath them.
    pub wasted: u64,
}

impl SpeculationStats {
    /// How often speculation paid off. Worth watching: if this is low, the
    /// feature is costing money for nothing.
    pub fn hit_rate(&self) -> f64 {
        if self.started == 0 {
            return 0.0;
        }
        self.used as f64 / self.started as f64
    }
}

/// Which run and semantic question a preparation belongs to.
///
/// Word overlap decides whether a forming question is worth searching again.
/// It does not decide whether the result may be *used*: that is the semantic
/// question revision, which the understanding model owns. A pool warmed while
/// revision 7 was forming is evidence for revision 7 and for nothing else, no
/// matter how similar revision 8 happens to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparationLease {
    pub run_id: u64,
    pub question_revision: u64,
}

/// A pre-warmed candidate pool.
#[derive(Debug, Clone)]
struct Warmed {
    lease: PreparationLease,
    /// The forming question this was searched for.
    question: String,
    candidates: Vec<Candidate>,
    at: Instant,
}

/// Holds at most one speculative pool.
#[derive(Debug)]
pub struct Speculation {
    warmed: RwLock<Option<Warmed>>,
    /// The question a search is running for right now, if any.
    in_flight: RwLock<Option<String>>,
    stats: RwLock<SpeculationStats>,
    /// Bumped whenever a search stops being in flight, so a waiting answer is
    /// woken by the search finishing rather than by polling for it.
    settled: watch::Sender<u64>,
}

impl Default for Speculation {
    fn default() -> Self {
        Self {
            warmed: RwLock::new(None),
            in_flight: RwLock::new(None),
            stats: RwLock::new(SpeculationStats::default()),
            settled: watch::channel(0).0,
        }
    }
}

impl Speculation {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a search is running right now.
    pub fn is_preparing(&self) -> bool {
        self.in_flight
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// Wait for preparation already under way, and no longer than `bound`.
    ///
    /// The question has finished being asked; the search that started while it
    /// was forming may be a few hundred milliseconds from returning. Waiting
    /// briefly for it is the whole point of having started early. Waiting
    /// indefinitely would hand the latency back, so the bound is the answer:
    /// past it, the answer proceeds with whatever completed, and the search's
    /// result is still stored for nothing worse than a wasted pool.
    ///
    /// Returns whether preparation had settled by the time this returned.
    pub async fn settle(&self, bound: Duration) -> bool {
        // Subscribing before the check is what makes this free of lost wakeups:
        // a search finishing after this point marks the receiver as changed.
        let mut settled = self.settled.subscribe();
        if !self.is_preparing() {
            return true;
        }

        tokio::time::timeout(bound, async {
            while settled.changed().await.is_ok() {
                if !self.is_preparing() {
                    return;
                }
            }
        })
        .await
        .is_ok()
    }

    fn mark_settled(&self) {
        self.settled.send_modify(|generation| *generation += 1);
    }

    /// Claim the right to search for this forming question.
    ///
    /// The conversation model re-reads a forming question every few hundred
    /// milliseconds. Without this, one hesitant sentence would launch a dozen
    /// identical searches — so a claim is refused while a search is already
    /// running, and refused again if the pool already on the table covers the
    /// question.
    pub fn claim(&self, lease: PreparationLease, question: &str) -> bool {
        let mut in_flight = self
            .in_flight
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if in_flight.is_some() {
            return false;
        }

        // A pool warmed for a different revision covers nothing here, however
        // similar it reads: it can never be consumed by this question.
        let covered = self
            .warmed
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|warmed| {
                warmed.lease.question_revision == lease.question_revision
                    && warmed.at.elapsed().as_millis() as u64 <= FRESHNESS_MS
                    && overlaps(&warmed.question, question)
            });
        if covered {
            return false;
        }

        *in_flight = Some(question.to_owned());
        true
    }

    /// Release a claim whose search produced nothing worth keeping.
    pub fn abandon(&self) {
        *self
            .in_flight
            .write()
            .unwrap_or_else(PoisonError::into_inner) = None;
        self.mark_settled();
    }

    /// Whether this reading is worth speculating on.
    ///
    /// Only a *forming* question: a complete one goes straight to the real
    /// loop, and speculating on it would run the same search twice.
    pub fn should_speculate(state: &InterviewState) -> bool {
        if state.question_status != QuestionStatus::Forming || !state.needs_rag {
            return false;
        }

        state
            .active_question
            .as_deref()
            .is_some_and(|question| question.trim().chars().count() >= MIN_QUESTION_CHARS)
    }

    /// Record a pool warmed for a forming question, releasing the claim.
    pub fn store(&self, lease: PreparationLease, question: String, candidates: Vec<Candidate>) {
        self.stats
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .started += 1;

        *self.warmed.write().unwrap_or_else(PoisonError::into_inner) = Some(Warmed {
            lease,
            question,
            candidates,
            at: Instant::now(),
        });
        self.abandon();
    }

    /// Take the warmed pool if it belongs to this semantic question.
    ///
    /// Consumes it either way: a pool is used once, and leaving a stale one
    /// behind is how a previous question's notes end up in this answer.
    ///
    /// The run may differ from the one that warmed the pool — a failed question
    /// is retried under a new run at the same revision, and the notes it warmed
    /// are still the right notes. A different revision is a different question.
    pub fn take_for(&self, question_revision: u64) -> Option<Vec<Candidate>> {
        let warmed = self
            .warmed
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take()?;

        let fresh = warmed.at.elapsed().as_millis() as u64 <= FRESHNESS_MS;
        let owned = warmed.lease.question_revision == question_revision;

        let mut stats = self.stats.write().unwrap_or_else(PoisonError::into_inner);
        if fresh && owned {
            stats.used += 1;
            Some(warmed.candidates)
        } else {
            stats.wasted += 1;
            None
        }
    }

    /// Drop whatever is warmed. Used when the question changes materially.
    pub fn discard(&self) {
        if self
            .warmed
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .is_some()
        {
            self.stats
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .wasted += 1;
        }
    }

    pub fn stats(&self) -> SpeculationStats {
        self.stats
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Whether the finished question is recognisably the one that was forming.
///
/// Word overlap rather than prefix matching: a model tidies "so could you walk
/// me through the—" into "Could you describe your inference runtime?", so the
/// strings differ at the start while meaning the same thing.
fn overlaps(warmed: &str, question: &str) -> bool {
    let warmed_words = significant_words(warmed);
    if warmed_words.is_empty() {
        return false;
    }

    let question_words = significant_words(question);
    let shared = warmed_words
        .iter()
        .filter(|word| question_words.contains(*word))
        .count();

    // Half the warmed question's substance surviving is enough: the pool is a
    // starting point that the real loop will judge and extend anyway.
    shared * 2 >= warmed_words.len()
}

/// Words worth comparing: the ones that carry the topic.
fn significant_words(text: &str) -> Vec<String> {
    const NOISE: &[&str] = &[
        "the", "a", "an", "and", "or", "but", "so", "you", "your", "yours", "me", "my", "i", "we",
        "us", "it", "is", "was", "were", "be", "been", "to", "of", "in", "on", "for", "with",
        "how", "what", "why", "did", "do", "does", "can", "could", "would", "about", "that",
        "this", "then", "there", "here", "walk", "tell", "through",
    ];

    text.to_lowercase()
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| word.len() > 2 && !NOISE.contains(word))
        .map(ToOwned::to_owned)
        .collect()
}

/// Shared handle for the engine.
pub type Shared = Arc<Speculation>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::{Complexity, Intent};
    use crate::retrieval::fusion::Retriever;

    fn state(status: QuestionStatus, question: &str, needs_rag: bool) -> InterviewState {
        InterviewState {
            questions: Vec::new(),
            intent: Intent::Question,
            question_status: status,
            is_new_question: true,
            active_question: Some(question.to_owned()),
            answer_goal: Some("Answer the question.".into()),
            constraints: Vec::new(),
            topics: Vec::new(),
            needs_rag,
            needs_personal_context: true,
            needs_session_memory: false,
            needs_screen: false,
            screen_fidelity: crate::conversation::ScreenFidelity::None,
            complexity: Complexity::Medium,
            confidence: 0.9,
            specialist_hints: Vec::new(),
            interviewer_count: 1,
            current_speaker: None,
        }
    }

    fn candidate(id: &str) -> Candidate {
        Candidate {
            id: id.to_owned(),
            path: "Notes/A.md".to_owned(),
            heading_path: Vec::new(),
            text: "content".to_owned(),
            modified_at: "t".to_owned(),
            lexical_rank: Some(1),
            semantic_rank: None,
            lexical_score: Some(1.0),
            semantic_score: None,
            fused_score: 0.5,
            retriever: Retriever::Lexical,
        }
    }

    #[test]
    fn a_forming_question_long_enough_to_search_is_speculated_on() {
        assert!(Speculation::should_speculate(&state(
            QuestionStatus::Forming,
            "So could you walk me through how your inference runtime",
            true
        )));
    }

    #[test]
    fn a_barely_started_question_is_not_worth_searching_for() {
        // "So could you—" retrieves noise and warms nothing.
        assert!(!Speculation::should_speculate(&state(
            QuestionStatus::Forming,
            "So could you",
            true
        )));
    }

    #[test]
    fn a_complete_question_is_not_speculated_on() {
        // It goes straight to the real loop; speculating would search twice.
        assert!(!Speculation::should_speculate(&state(
            QuestionStatus::Complete,
            "How did you cut the tail latency in the runtime?",
            true
        )));
    }

    #[test]
    fn a_question_needing_no_notes_is_not_speculated_on() {
        assert!(!Speculation::should_speculate(&state(
            QuestionStatus::Forming,
            "What does ACID actually stand for again",
            false
        )));
    }

    fn lease(question_revision: u64) -> PreparationLease {
        PreparationLease {
            run_id: question_revision * 10,
            question_revision,
        }
    }

    #[test]
    fn a_warmed_pool_is_used_for_the_question_it_became() {
        // The model tidies the transcript, so the strings differ while the
        // substance survives. The revision is what says they are the same
        // question.
        let speculation = Speculation::new();
        speculation.store(
            lease(7),
            "walk me through how your inference runtime handles GPU memory".into(),
            vec![candidate("a")],
        );

        let taken = speculation.take_for(7).expect("used");

        assert_eq!(taken.len(), 1);
        assert_eq!(speculation.stats().used, 1);
    }

    #[test]
    fn a_pool_warmed_for_a_different_question_is_discarded() {
        // The interviewer changed subject mid-sentence, so understanding
        // published a new semantic revision.
        let speculation = Speculation::new();
        speculation.store(
            lease(7),
            "walk me through how your inference runtime handles GPU memory".into(),
            vec![candidate("a")],
        );

        assert!(speculation.take_for(8).is_none());
        assert_eq!(speculation.stats().wasted, 1);
        assert_eq!(speculation.stats().used, 0);
    }

    #[test]
    fn a_similar_reading_of_a_newer_question_cannot_consume_an_older_pool() {
        // Word overlap decides whether to search again. It must never decide
        // what an answer is allowed to use: two revisions can read almost
        // identically and still be different questions.
        let speculation = Speculation::new();
        speculation.store(
            lease(7),
            "inference runtime GPU memory pressure".into(),
            vec![candidate("a")],
        );

        assert!(speculation.take_for(8).is_none());
        assert_eq!(speculation.stats().used, 0);
    }

    #[test]
    fn a_retry_of_the_same_question_still_uses_its_prepared_pool() {
        // A failed run is retried under a new run id at the same revision. The
        // notes it warmed are still the right notes.
        let speculation = Speculation::new();
        speculation.store(
            PreparationLease {
                run_id: 41,
                question_revision: 7,
            },
            "inference runtime GPU memory".into(),
            vec![candidate("a")],
        );

        assert!(speculation.take_for(7).is_some());
        assert_eq!(speculation.stats().used, 1);
    }

    #[test]
    fn a_pool_is_consumed_even_when_it_is_not_used() {
        // Leaving a stale pool behind is how a previous question's notes end up
        // in this answer.
        let speculation = Speculation::new();
        speculation.store(
            lease(7),
            "inference runtime GPU memory".into(),
            vec![candidate("a")],
        );

        assert!(speculation.take_for(8).is_none());
        assert!(
            speculation.take_for(7).is_none(),
            "the pool was consumed by the first attempt"
        );
    }

    #[test]
    fn taking_from_an_empty_speculation_yields_nothing() {
        assert!(Speculation::new().take_for(1).is_none());
    }

    #[test]
    fn discarding_counts_as_waste() {
        let speculation = Speculation::new();
        speculation.store(
            lease(7),
            "inference runtime memory".into(),
            vec![candidate("a")],
        );
        speculation.discard();

        assert_eq!(speculation.stats().wasted, 1);
        assert!(speculation.take_for(7).is_none());
    }

    #[test]
    fn discarding_nothing_costs_nothing() {
        let speculation = Speculation::new();
        speculation.discard();
        assert_eq!(speculation.stats().wasted, 0);
    }

    #[test]
    fn the_hit_rate_reports_whether_speculation_is_paying_off() {
        let speculation = Speculation::new();
        assert!(
            speculation.stats().hit_rate() < f64::EPSILON,
            "no speculation yet"
        );

        speculation.store(
            lease(7),
            "inference runtime GPU memory".into(),
            vec![candidate("a")],
        );
        speculation.take_for(7);
        assert!((speculation.stats().hit_rate() - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn a_forming_question_is_only_searched_for_once_while_the_search_runs() {
        // The conversation model re-reads a forming question every few hundred
        // milliseconds; without the claim, one sentence launches a dozen
        // identical searches.
        let speculation = Speculation::new();
        assert!(speculation.claim(lease(7), "inference runtime GPU memory pressure"));
        assert!(!speculation.claim(lease(7), "inference runtime GPU memory pressure now"));

        speculation.store(
            lease(7),
            "inference runtime GPU memory pressure".into(),
            Vec::new(),
        );
        assert!(
            !speculation.claim(lease(7), "inference runtime GPU memory pressure"),
            "the pool already on the table covers it"
        );
    }

    #[test]
    fn a_new_revision_searches_again_even_for_the_same_words() {
        // The existing pool cannot be consumed by the new revision, so treating
        // it as coverage would leave that question with nothing prepared.
        let speculation = Speculation::new();
        speculation.store(
            lease(7),
            "inference runtime GPU memory pressure".into(),
            vec![candidate("a")],
        );

        assert!(speculation.claim(lease(8), "inference runtime GPU memory pressure"));
    }

    #[tokio::test]
    async fn nothing_in_flight_settles_without_waiting() {
        let speculation = Speculation::new();
        let began = Instant::now();

        assert!(speculation.settle(Duration::from_secs(5)).await);
        assert!(began.elapsed() < Duration::from_millis(200));
    }

    #[tokio::test]
    async fn a_finished_question_waits_for_the_search_that_is_nearly_back() {
        // Starting early buys nothing if the answer walks past the result a
        // few milliseconds before it lands.
        let speculation = Arc::new(Speculation::new());
        assert!(speculation.claim(lease(7), "inference runtime GPU memory pressure"));

        let writer = Arc::clone(&speculation);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            writer.store(
                lease(7),
                "inference runtime GPU memory pressure".into(),
                vec![candidate("a")],
            );
        });

        assert!(speculation.settle(Duration::from_secs(5)).await);
        assert!(speculation.take_for(7).is_some());
    }

    #[tokio::test]
    async fn preparation_that_outruns_its_bound_does_not_hold_the_answer() {
        // The bound is the whole safety property: a search that never returns
        // must not become the reason nobody gets an answer.
        let speculation = Speculation::new();
        assert!(speculation.claim(lease(7), "inference runtime GPU memory pressure"));

        let began = Instant::now();
        assert!(!speculation.settle(Duration::from_millis(50)).await);
        assert!(began.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_search_that_produced_nothing_releases_its_claim() {
        let speculation = Speculation::new();
        assert!(speculation.claim(lease(7), "inference runtime GPU memory"));
        speculation.abandon();
        assert!(speculation.claim(lease(7), "inference runtime GPU memory"));
    }

    #[test]
    fn a_claim_is_granted_when_the_interviewer_changes_subject() {
        let speculation = Speculation::new();
        speculation.store(
            lease(7),
            "inference runtime GPU memory".into(),
            vec![candidate("a")],
        );
        assert!(speculation.claim(lease(7), "notice period and salary expectations"));
    }

    #[test]
    fn common_words_do_not_make_two_questions_look_related() {
        // Without stripping them, every question overlaps every other.
        assert!(!overlaps(
            "so could you tell me about the thing you did",
            "so could you tell me what you would do"
        ));
    }

    #[test]
    fn a_rephrased_question_still_matches() {
        assert!(overlaps(
            "walk me through the allocator change and the latency numbers",
            "Describe the allocator change and its effect on latency numbers."
        ));
    }
}
