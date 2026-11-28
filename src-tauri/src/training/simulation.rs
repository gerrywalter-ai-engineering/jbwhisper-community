//! A free interview, rather than a list of questions.
//!
//! Specification §4.3. A simulation is [`super::guided`]'s driver with two
//! things added: the interviewer may follow up on what was just said, and it
//! may come back and push on an answer given earlier. That is the whole of the
//! difference, and it is deliberate — the same pairing machine collects the
//! answer, the same gates decide what it may become, the same coverage record
//! counts it. What changes is only where the next question comes from.
//!
//! ```text
//!   answer closes ─► what is the next turn?
//!                        ├─ follow-up  ─► followup::follow_up   (about that answer)
//!                        ├─ challenge  ─► followup::challenge   (pressure, §9.4)
//!                        └─ new subject ─► questions::generate  (the guided path)
//! ```
//!
//! **The two switches finally do something.** `allow_follow_ups` and
//! `allow_interruptions` have been on [`TrainingOptions`] since phase 1 and
//! have been read by nothing. They default to on in a simulation, because a
//! simulation without them is a guided session, and to off in a guided one,
//! because specification §7 step 4 is one question at a time by category.
//!
//! **The relation is the point.** §4.3 lists "follow-up relation" among the
//! things a simulation must capture, and it is
//! [`TrainingQuestion::follow_up_to`] — set on the question, carried into the
//! record of what was asked, and therefore still true after the session ends.
//! A follow-up whose parent was not recorded is a question that arrived from
//! nowhere.
//!
//! **Deciding is arithmetic; asking is a model call.** Whether this turn is a
//! follow-up, a challenge or a new subject is counting — how deep the current
//! thread already runs, and how long it has been since the last challenge — so
//! it is a pure function that can be checked without a provider. What to
//! actually say is a judgement about what the candidate said, so it comes from
//! [`super::followup`], and a provider that cannot be reached is an error
//! somebody sees rather than a stored question.

use tauri::{AppHandle, Manager as _};

use crate::error::Result;
use crate::state::AppState;

use super::drills::DrillPressure;
use super::followup::{self, FollowUpRequest};
use super::guided::GuidedRun;
use super::questions::TrainingQuestion;
use super::session::{TrainingMode, TrainingOptions, TrainingSession};

/// How many follow-ups may run off one question before the subject changes.
///
/// Two. A third is the interviewer who will not let a topic go, and a training
/// session that spent eight turns on one answer would have covered one
/// category — which is the repetition specification §7 step 3 warns about,
/// arriving by a different route.
const MAX_FOLLOW_UP_DEPTH: usize = 2;

/// How often the interviewer comes back and pushes on something.
///
/// Every fourth question, and never inside a follow-up thread: a challenge is
/// a change of register, and applying one part-way through a thread reads as
/// the same follow-up getting sharper rather than as the interview turning.
const CHALLENGE_EVERY: usize = 4;

/// What the next turn is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// Ask about the answer that was just given.
    FollowUp,
    /// Push on it, in the named way. Specification §9.4.
    Challenge(DrillPressure),
    /// Change the subject. The guided selector decides to what.
    NewSubject,
}

/// Whether this session may follow up on what was said.
///
/// On by default in a simulation, because a simulation without follow-ups is a
/// guided session with a different name. Off by default elsewhere, and a
/// single switch away — specification §9.3 is a training function in its own
/// right, not something only one mode may have.
pub fn follow_ups_allowed(options: &TrainingOptions, mode: TrainingMode) -> bool {
    options
        .allow_follow_ups
        .unwrap_or(mode == TrainingMode::Simulation)
}

/// Whether this session may interrupt and challenge an earlier answer.
///
/// Simulation only. A challenge changes what the session *is* — §4.3's
/// realistic interview against §7 step 4's one question at a time — so a
/// guided session cannot be talked into one by an option.
pub fn challenges_allowed(options: &TrainingOptions, mode: TrainingMode) -> bool {
    mode == TrainingMode::Simulation && options.allow_interruptions.unwrap_or(true)
}

/// Work out what the next turn should be.
///
/// Pure over the questions already asked, so the shape of a simulation can be
/// checked without a provider, a microphone or a running application.
pub fn choose_turn(asked: &[TrainingQuestion], follow_ups: bool, challenges: bool) -> Turn {
    if asked.is_empty() {
        // Nothing has been said, so there is nothing to be about.
        return Turn::NewSubject;
    }

    let depth = asked
        .iter()
        .rev()
        .take_while(|question| question.follow_up_to.is_some())
        .count();

    if challenges && depth == 0 && asked.len() % CHALLENGE_EVERY == 0 {
        return Turn::Challenge(pressure(asked.len()));
    }
    if follow_ups && depth < MAX_FOLLOW_UP_DEPTH {
        return Turn::FollowUp;
    }
    Turn::NewSubject
}

/// Which pressure this challenge applies.
///
/// Rotates through specification §9.4's six, so a long simulation meets all of
/// them rather than the same one every fourth question. Arithmetic over a
/// fixed list, which is why it is not a model call — what to *say* in order to
/// apply it is, and that is [`super::followup::challenge`]'s.
fn pressure(asked: usize) -> DrillPressure {
    let all = DrillPressure::ALL;
    all[(asked / CHALLENGE_EVERY).saturating_sub(1) % all.len()]
}

impl TrainingSession {
    /// The next question, when it is about something the candidate just said.
    ///
    /// `None` when this turn changes the subject, which is the guided
    /// selector's job and not this module's. An error when a model was asked
    /// and could not be reached: there is no stored follow-up, for the reason
    /// there is no stored question.
    pub(super) async fn conversational_question(
        &self,
        app: &AppHandle,
    ) -> Result<Option<TrainingQuestion>> {
        let options = self.options();
        let mode = self.mode();
        let follow_ups = follow_ups_allowed(&options, mode);
        let challenges = challenges_allowed(&options, mode);
        if !follow_ups && !challenges {
            return Ok(None);
        }

        let (turn, exchange, role) = {
            let run = self
                .guided
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(run) = run.as_ref() else {
                return Ok(None);
            };
            let turn = choose_turn(run.asked(), follow_ups, challenges);
            (
                turn,
                run.last_exchange().cloned(),
                run.role().map(str::to_owned),
            )
        };

        if turn == Turn::NewSubject {
            // The subject changes, which the guided selector decides. Nothing
            // is read and no model is called.
            return Ok(None);
        }
        // Nothing was said to the last question — it was skipped, or the
        // microphone heard silence — so there is nothing to follow up on and
        // the session moves on to a new subject rather than inventing one.
        let Some(exchange) = exchange.filter(|exchange| !exchange.answer.trim().is_empty()) else {
            return Ok(None);
        };

        let state = app.state::<AppState>();
        let config = state.config().await;
        let request = FollowUpRequest {
            asked: &exchange.question.question,
            answer: &exchange.answer,
            category: exchange.question.category,
            difficulty: exchange.question.difficulty,
            role: role.as_deref(),
            job_brief: options.job_brief.as_deref(),
            follow_up_to: &exchange.question.id,
        };

        let question = match turn {
            Turn::FollowUp => {
                followup::follow_up(&state.llm, &config, &state.secrets, &request).await?
            }
            Turn::Challenge(pressure) => {
                followup::challenge(&state.llm, &config, &state.secrets, &request, pressure).await?
            }
            Turn::NewSubject => return Ok(None),
        };
        Ok(Some(question))
    }
}

/// The last question and the answer it actually got.
///
/// Kept on the run rather than looked up in the review queue, because the
/// queue is populated by a detached task: by the time the next question is
/// being chosen the pair may not have been analysed, categorised or queued
/// yet, and a follow-up that waited for that would make the candidate wait for
/// it too.
#[derive(Debug, Clone)]
pub struct Exchange {
    pub question: TrainingQuestion,
    pub answer: String,
}

impl GuidedRun {
    /// The exchange the next turn may be about.
    pub fn last_exchange(&self) -> Option<&Exchange> {
        self.last_exchange.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::training::questions::SelectionReason;
    use crate::voice::VoiceCategory;

    fn question(text: &str) -> TrainingQuestion {
        TrainingQuestion::new(
            text,
            VoiceCategory::SystemDesign,
            2,
            SelectionReason::WeakestCategory,
        )
    }

    fn follow_up(text: &str, parent: &str) -> TrainingQuestion {
        let mut question = question(text);
        question.reason = SelectionReason::FollowUp;
        question.follow_up_to = Some(parent.to_owned());
        question
    }

    fn options(mode: TrainingMode) -> (bool, bool) {
        let options = TrainingOptions::default();
        (
            follow_ups_allowed(&options, mode),
            challenges_allowed(&options, mode),
        )
    }

    #[test]
    fn a_simulation_follows_up_and_a_guided_session_does_not() {
        // The switches phase 1 declared, finally deciding something.
        let (follow_ups, challenges) = options(TrainingMode::Simulation);
        assert!(follow_ups, "a simulation follows up by default");
        assert!(challenges, "and challenges by default");

        let (follow_ups, challenges) = options(TrainingMode::Guided);
        assert!(!follow_ups, "specification §7 step 4 is one at a time");
        assert!(!challenges);

        // And a guided session can be asked for follow-ups, but never talked
        // into challenging: that would make it a different mode.
        let asked = TrainingOptions {
            allow_follow_ups: Some(true),
            allow_interruptions: Some(true),
            ..TrainingOptions::default()
        };
        assert!(follow_ups_allowed(&asked, TrainingMode::Guided));
        assert!(!challenges_allowed(&asked, TrainingMode::Guided));
    }

    #[test]
    fn the_first_turn_of_a_session_cannot_be_about_anything() {
        assert_eq!(choose_turn(&[], true, true), Turn::NewSubject);
    }

    #[test]
    fn a_thread_runs_two_deep_and_then_the_subject_changes() {
        // Specification §9.3 wants conversation; §7 step 3 wants coverage.
        // Two is where those meet.
        let opening = vec![question("How would you shard the write path?")];
        assert_eq!(choose_turn(&opening, true, false), Turn::FollowUp);

        let mut thread = opening.clone();
        thread.push(follow_up("What swamped the shard?", &opening[0].id));
        assert_eq!(choose_turn(&thread, true, false), Turn::FollowUp);

        thread.push(follow_up("And what did you change?", &opening[0].id));
        assert_eq!(
            choose_turn(&thread, true, false),
            Turn::NewSubject,
            "a third follow-up is an interviewer who will not let go"
        );
    }

    #[test]
    fn the_interviewer_comes_back_and_pushes_on_something() {
        // Specification §4.3: "challenge an earlier answer". Due every fourth
        // question, and never part-way through a thread.
        let asked: Vec<TrainingQuestion> = (0..4)
            .map(|index| question(&format!("Question number {index}.")))
            .collect();
        assert!(matches!(
            choose_turn(&asked, true, true),
            Turn::Challenge(_)
        ));
        assert_eq!(
            choose_turn(&asked, true, false),
            Turn::FollowUp,
            "with interruptions switched off it is an ordinary follow-up"
        );

        let mut mid_thread = asked.clone();
        mid_thread.push(follow_up("What broke first?", &asked[3].id));
        assert_eq!(
            choose_turn(&mid_thread, true, true),
            Turn::FollowUp,
            "a challenge does not land in the middle of a thread"
        );
    }

    #[test]
    fn a_long_simulation_meets_every_pressure_rather_than_one() {
        let met: std::collections::BTreeSet<DrillPressure> = (1..=DrillPressure::ALL.len())
            .map(|round| pressure(round * CHALLENGE_EVERY))
            .collect();
        assert_eq!(
            met.len(),
            DrillPressure::ALL.len(),
            "specification §9.4 lists six, and a long enough interview should apply all of them"
        );
    }

    #[test]
    fn a_session_that_wants_neither_never_asks_a_model_for_one() {
        // The cheap refusal: no exchange is read and no call is made when the
        // session was not set up for this.
        let asked = vec![question("How would you shard the write path?")];
        assert_eq!(choose_turn(&asked, false, false), Turn::NewSubject);
    }
}
