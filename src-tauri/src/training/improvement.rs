//! The difference between the wording we had and the wording they would use.
//!
//! Specification §4.7 and §8, and design decision D8. Phase 1 kept
//! [`ReviewedPair::original_answer`] and an append-only `edit_history` for
//! exactly this: what a captured or proposed answer said before anybody
//! touched it, so that what somebody changed about it stays reconstructable
//! after the change has been made.
//!
//! ```text
//!   answer we had  ─┐
//!                   ├─► measure both ─► StyleDelta ─► kept with the session
//!   answer they gave ┘        │
//!                             └─ wording actually changed? ─► voice store
//! ```
//!
//! **Measured, never asked.** Every axis of [`StyleDelta`] is arithmetic over
//! [`crate::voice::measure_text`] — the same extractor the voice profile is
//! built from — so the delta describes the difference in the terms the profile
//! actually learns in. A model call here would buy an opinion about a
//! difference that can be computed, and would then disagree with the profile
//! the first time either was tuned.
//!
//! **An untouched answer never closes the loop.** Specification §8 says the
//! system must never learn from wording nobody changed, because a profile
//! trained on its own output progressively learns to sound like itself. So
//! [`rewritten`] is the gate, [`crate::voice::store::admit`] is still the only
//! door, and the sample that goes through it is the *candidate's* wording at
//! the weight [`crate::voice::VoiceSampleSource::UserEditedAnswer`] earns —
//! never the original, at any weight.

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager as _};

use crate::error::{AppError, Result};
use crate::ingest::training::ReviewStatus;
use crate::state::AppState;
use crate::voice::TextMeasurement;

use super::session::{PairEdit, TrainingSession};

/// What somebody changed about an answer.
///
/// Every field is a measurement of the two texts rather than a judgement about
/// either. Nothing here says the new version is better — specification §9.7's
/// claim is only that it is *preferred*, which is a fact about who wrote it
/// and not about its quality.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StyleDelta {
    /// The pair this compares, so the delta stays attached to the exchange it
    /// came from once it is in the session file.
    pub pair_id: String,
    /// Words in the answer as it stood before anybody touched it.
    pub generated_words: usize,
    /// Words in the version the candidate would actually give.
    pub spoken_words: usize,
    /// Spoken ÷ generated. Below one is compression, which is the commonest
    /// correction there is.
    pub length_ratio: f32,
    /// Words per sentence, spoken minus generated. Negative is shorter
    /// sentences.
    pub sentence_length_change: f32,
    /// How much more the answer opens by answering, `-1..=1`.
    pub directness_change: f32,
    pub formality_change: f32,
    pub technical_density_change: f32,
    /// Whether the answer stopped delaying its opening, or started.
    pub opening_changed: bool,
    /// Hedges per sentence, spoken minus generated. Negative is fewer.
    pub hedging_change: f32,
    /// Phrases the proposed answer used that survived into the spoken one.
    pub kept_phrases: Vec<String>,
    /// Phrases it used that did not.
    pub dropped_phrases: Vec<String>,
}

/// Measure what changed between two versions of one answer.
///
/// Pure and deterministic, so the property specification §8 needs — that the
/// delta is a measurement rather than an opinion — can be checked without a
/// provider, and so the same pair compared twice produces the same delta.
pub fn compare(pair_id: &str, generated: &str, spoken: &str) -> StyleDelta {
    let before = crate::voice::measure_text(generated);
    let after = crate::voice::measure_text(spoken);

    let was = crate::voice::phrases_in(generated);
    let now = crate::voice::phrases_in(spoken);
    let (kept, dropped): (Vec<String>, Vec<String>) =
        was.into_iter().partition(|phrase| now.contains(phrase));

    StyleDelta {
        pair_id: pair_id.to_owned(),
        generated_words: before.words,
        spoken_words: after.words,
        length_ratio: ratio(after.words, before.words),
        sentence_length_change: after.words_per_sentence - before.words_per_sentence,
        directness_change: after.directness - before.directness,
        formality_change: after.formality - before.formality,
        technical_density_change: after.technical_density - before.technical_density,
        opening_changed: opening_changed(before, after),
        hedging_change: after.hedging - before.hedging,
        kept_phrases: kept,
        dropped_phrases: dropped,
    }
}

/// Whether the answer still opens the way it did.
///
/// The extractor's own reading of an opening — does the first sentence answer,
/// or delay — rather than a string comparison of the first few words. It is
/// the axis the voice profile learns as `directness`, so this reports the
/// change the profile would actually see.
const fn opening_changed(before: TextMeasurement, after: TextMeasurement) -> bool {
    before.direct_opening != after.direct_opening
}

/// Whether a person actually changed the wording.
///
/// The rule of specification §8, in one function so that every caller asks it
/// rather than re-deriving it: the loop closes on wording somebody chose, and
/// on nothing else. Compared through the application's one normaliser, so a
/// difference of punctuation or casing is not mistaken for a rewrite — and an
/// answer handed back exactly as it was given is refused whatever the
/// whitespace says.
pub fn rewritten(generated: &str, spoken: &str) -> bool {
    let generated = crate::answer::supervisor::normalize_question(generated);
    let spoken = crate::answer::supervisor::normalize_question(spoken);
    !spoken.is_empty() && spoken != generated
}

fn ratio(spoken: usize, generated: usize) -> f32 {
    if generated == 0 {
        return 0.0;
    }
    spoken as f32 / generated as f32
}

impl TrainingSession {
    /// Compare a captured or proposed answer with the wording the candidate
    /// would actually use, and learn from the second one.
    ///
    /// Specification §4.7's whole flow, and §8's rule at the end of it. Three
    /// things happen, in this order and never another:
    ///
    /// 1. the delta is measured and kept with the session, so §9.7's
    ///    "captured ≠ preferred" survives the correction that made it true,
    /// 2. the correction is applied to the pair, which is what puts the
    ///    original wording into `edit_history` rather than over the top of it,
    /// 3. and the voice profile learns — from the candidate's version, through
    ///    [`crate::voice::store::admit`] like everything else.
    ///
    /// **Step three does not happen for an answer nobody changed.** That is
    /// the trap §8 names by name: a system that closed the loop on its own
    /// untouched output would train itself to sound more like itself, one
    /// session at a time, and it would look like it was working the whole way.
    /// The delta is still returned — measuring a difference of nothing is a
    /// perfectly honest measurement — and nothing reaches the voice store.
    pub async fn answer_improvement(
        &self,
        app: &AppHandle,
        id: &str,
        spoken: &str,
    ) -> Result<StyleDelta> {
        let spoken = spoken.trim();
        if spoken.is_empty() {
            return Err(AppError::validation(
                "there is no preferred wording to compare: say or type the version you would \
                 actually give.",
            ));
        }

        let pair = self
            .find_pair(id)
            .ok_or_else(|| AppError::validation(format!("no captured pair `{id}`")))?;
        // The wording as it stood before anybody touched it, which is what
        // phase 1 kept `original_answer` for. Not `answer`, which is already
        // the result of any earlier correction — comparing against that would
        // measure the last edit rather than the whole difference.
        let delta = compare(&pair.id, &pair.original_answer, spoken);
        self.record_improvement(&delta);

        if !rewritten(&pair.original_answer, spoken) {
            tracing::info!(
                target: "training",
                pair = %pair.id,
                "the wording was not changed, so nothing is learned from it"
            );
            return Ok(delta);
        }

        // Recorded as an edit, which is what makes the sample the candidate's
        // own: `voice_source` re-attributes an edited answer to whoever
        // rewrote it, and `record_edit` keeps the version it replaced.
        let updated = self.update(
            app,
            id,
            PairEdit {
                answer: Some(spoken.to_owned()),
                ..PairEdit::default()
            },
        )?;

        let state = app.state::<AppState>();
        let config = state.config().await;
        self.learn_voice(&state, &updated, ReviewStatus::Edited, &config);
        tracing::info!(
            target: "training",
            pair = %pair.id,
            generated_words = delta.generated_words,
            spoken_words = delta.spoken_words,
            "learned the candidate's own wording for a proposed answer"
        );
        Ok(delta)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROPOSED: &str = "It is important to note that, generally, the approach we would take \
                            here involves introducing a caching layer. Furthermore, this would \
                            reduce load on the database considerably. In conclusion, caching is \
                            usually the right first step.";
    const SPOKEN: &str = "We put a cache in front of Postgres. Reads dropped by about eighty \
                          percent, and the write path did not change at all.";

    #[test]
    fn the_delta_is_measured_from_the_two_versions() {
        let delta = compare("tp_1", PROPOSED, SPOKEN);

        assert_eq!(delta.pair_id, "tp_1");
        assert_eq!(delta.generated_words, PROPOSED.split_whitespace().count());
        assert_eq!(delta.spoken_words, SPOKEN.split_whitespace().count());
        assert!(
            delta.length_ratio < 1.0,
            "the spoken version is shorter: {}",
            delta.length_ratio
        );
        assert!(
            delta.formality_change < 0.0,
            "the formal connectives went: {}",
            delta.formality_change
        );
        assert!(
            delta.technical_density_change > 0.0,
            "and named the actual database: {}",
            delta.technical_density_change
        );
        assert!(
            delta.hedging_change < 0.0,
            "and stopped qualifying: {}",
            delta.hedging_change
        );
    }

    #[test]
    fn the_same_comparison_twice_is_the_same_delta() {
        // It is a measurement, not an opinion, so it does not move.
        assert_eq!(
            compare("tp_1", PROPOSED, SPOKEN),
            compare("tp_1", PROPOSED, SPOKEN)
        );
    }

    #[test]
    fn a_phrase_that_survived_is_told_apart_from_one_that_did_not() {
        let delta = compare(
            "tp_2",
            "In practice, the trade-off is between latency and cost. For example, a cache buys \
             one at the price of the other.",
            "In practice you are trading latency against cost, and a cache is how you buy it.",
        );

        assert!(delta.kept_phrases.contains(&"in practice".to_owned()));
        assert!(delta.dropped_phrases.contains(&"for example".to_owned()));
        assert!(delta
            .dropped_phrases
            .contains(&"the trade-off is".to_owned()));
        assert!(
            !delta
                .kept_phrases
                .iter()
                .any(|kept| delta.dropped_phrases.contains(kept)),
            "a phrase is kept or dropped, never both"
        );
    }

    #[test]
    fn a_changed_opening_is_recorded_and_an_unchanged_one_is_not() {
        let hedged_to_direct = compare(
            "tp_3",
            "Well, I think the answer depends on the workload.",
            "Read-heavy traffic goes to the replicas and everything else to the primary.",
        );
        assert!(hedged_to_direct.opening_changed);

        let direct_throughout = compare(
            "tp_4",
            "We sharded on tenant id.",
            "We sharded on tenant identifier instead.",
        );
        assert!(!direct_throughout.opening_changed);
    }

    #[test]
    fn an_untouched_answer_is_not_a_rewrite_however_it_is_spaced() {
        // Specification §8's rule, at the one function that decides it.
        assert!(!rewritten(PROPOSED, PROPOSED));
        assert!(!rewritten(PROPOSED, &format!("  {PROPOSED}  ")));
        assert!(!rewritten(PROPOSED, &PROPOSED.to_uppercase()));
        assert!(!rewritten(PROPOSED, "   "));
        assert!(rewritten(PROPOSED, SPOKEN));
    }

    #[test]
    fn an_untouched_answer_still_measures_as_a_difference_of_nothing() {
        // The delta is honest about it rather than refusing to be computed;
        // what it does not do is close the loop, which the caller decides.
        let delta = compare("tp_5", PROPOSED, PROPOSED);
        assert!((delta.length_ratio - 1.0).abs() < f32::EPSILON);
        assert!((delta.formality_change).abs() < f32::EPSILON);
        assert!((delta.hedging_change).abs() < f32::EPSILON);
        assert!(!delta.opening_changed);
        assert!(delta.dropped_phrases.is_empty());
    }

    #[test]
    fn the_loop_is_closed_only_after_the_rewrite_check() {
        // Specification §8, pinned against the source: the guard has to run
        // before anything reaches the voice store, and a later edit that moved
        // the learning above it would still pass every behavioural test here.
        let source = include_str!("improvement.rs");
        let body = source
            .split("pub async fn answer_improvement(")
            .nth(1)
            .expect("the command has a body");
        let guard = body.find("if !rewritten(").expect("the rule is enforced");
        let learn = body.find("self.learn_voice(").expect("the loop is closed");
        assert!(
            guard < learn,
            "an untouched answer must return before anything is learned from it"
        );
        assert!(
            body[guard..learn].contains("return Ok(delta)"),
            "and it must return rather than fall through"
        );
        // And there is one door: nothing here builds a sample of its own.
        let production = source
            .split("#[cfg(test)]")
            .next()
            .expect("the module has a body");
        assert!(!production.contains("VoiceExample {"));
        assert!(!production.contains("add_sample"));
    }

    #[test]
    fn nothing_here_asks_a_model_what_the_difference_was() {
        // Design decision D8: the delta is deterministic. A model call would
        // buy an opinion about something that can be computed, and would
        // disagree with the profile the first time either was tuned.
        let production = include_str!("improvement.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("the module has a body");
        assert!(!production.contains("ChatRequest"));
        assert!(!production.contains("ModelRole"));
        assert!(production.contains("crate::voice::measure_text"));
    }
}
