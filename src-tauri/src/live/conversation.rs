//! One training interview's turns, as bookkeeping the duplex loop drives.
//!
//! ```text
//!  Agent 01 words ─► Prethink ─► DraftRequest (revision, question, history)
//!  draft text/done ─► Relay ─► Handoff, then more of it ─► Agent 02
//!  Agent 01 asks again ─► close: fidelity check, remember (question, answer)
//! ```
//!
//! Split out of `run_duplex`'s macros so the per-turn rules — which history a
//! follow-up is drafted with, which draft may be handed over, what is
//! remembered once an answer is over — are pure and tested. The loop keeps the
//! side effects: spawning drafts, appends to the sessions, the answer box.

use std::collections::VecDeque;
use std::time::Duration;

use crate::live::prethink::{unsupported_claims, words, Handoff, Prepared, Prethink, Relay};

/// Earlier exchanges each draft is given: an opening question and five
/// follow-ups stay bound to everything said before them.
pub const MAX_HISTORY_EXCHANGES: usize = 6;

/// The history's share of a draft prompt. An answer is at most 140 words
/// (about 900 characters), so six exchanges fit; a long transcript kept when
/// no draft was handed over drops the oldest exchanges first.
pub const MAX_HISTORY_CHARS: usize = 9_000;

/// A simulated training interview ends on its own after this long.
pub const MAX_TRAINING_RUN: Duration = Duration::from_secs(5 * 60);

/// Whether a training run that began `elapsed_ms` ago has reached its limit.
pub fn over_training_limit(elapsed_ms: u64) -> bool {
    u128::from(elapsed_ms) >= MAX_TRAINING_RUN.as_millis()
}

/// The status line shown when a training run reached its limit.
pub fn training_limit_message() -> String {
    format!(
        "Training stopped after {} minutes",
        MAX_TRAINING_RUN.as_secs() / 60
    )
}

/// A draft to start: the question as heard, and the exchanges before it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftRequest {
    pub revision: u64,
    pub question: String,
    /// Earlier `(question, answer)` pairs, oldest first.
    pub history: Vec<(String, String)>,
}

/// An answer that is over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closed {
    pub asked: String,
    pub said: String,
    /// What Agent 02 was given to say; empty when it answered without one.
    pub prepared: String,
    /// Names and numbers Agent 02 said that neither `prepared` nor `asked` has.
    pub added: Vec<String>,
}

/// The diagram to draw for the answer handed over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagram<P> {
    pub question: String,
    pub answer: String,
    pub revision: u64,
    pub provenance: P,
}

/// What to do with a delegation Agent 02 opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delegated {
    /// Its answer is already handed over: tell it to say it, on this id.
    AlreadyAnswered(String),
    /// Held for the hand-off; an older held one is replaced and must be
    /// answered now, or it stays open.
    Held { superseded: Option<String> },
}

/// The turns of one training interview. `P` is the provenance of a draft.
#[derive(Debug)]
pub struct Conversation<P> {
    prethink: Prethink,
    relay: Relay,
    history: VecDeque<(String, String)>,
    said: String,
    /// The newest draft's text so far.
    draft_text: (u64, String),
    /// The provenance of the latest draft taken by the relay.
    provenance: Option<(u64, P)>,
    pending_delegation: Option<String>,
    turn_over_at: u64,
}

impl<P> Default for Conversation<P> {
    fn default() -> Self {
        Self {
            prethink: Prethink::new(),
            relay: Relay::new(),
            history: VecDeque::new(),
            said: String::new(),
            draft_text: (0, String::new()),
            provenance: None,
            pending_delegation: None,
            turn_over_at: 0,
        }
    }
}

impl<P: Clone> Conversation<P> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Agent 01's words, now heard. A new question while Agent 02's answer is
    /// handed over ends that answer first. A delta with no words in it (a
    /// trailing space or full stop arriving late) never ends an answer.
    pub fn interviewer_said(&mut self, delta: &str, now_ms: u64) -> Option<Closed> {
        let closed = if self.relay.may_speak() && !words(delta).is_empty() {
            self.close()
        } else {
            None
        };
        self.prethink.heard(delta, now_ms);
        closed
    }

    /// Agent 01 holds the floor again (its voiced audio). Before the hand-off
    /// that means its question was not finished after all. Only the floor says
    /// so: a late transcript delta without audio once cleared the end of the
    /// turn with nothing left to set it again, and Agent 02 never spoke.
    pub fn interviewer_has_floor(&mut self) {
        if self.relay.is_turn_over() && !self.relay.may_speak() {
            self.relay.resumed();
        }
    }

    /// Agent 02's words, now heard.
    pub fn candidate_said(&mut self, delta: &str) {
        self.said.push_str(delta);
    }

    /// A draft to start now, while Agent 01 is still asking.
    pub fn due(&mut self, now_ms: u64) -> Option<DraftRequest> {
        let (revision, question) = self.prethink.due(now_ms)?;
        Some(self.request(revision, question))
    }

    /// Agent 01 is asking a question from the Training Evidence list: draft its
    /// full listed wording now rather than after the turn ends (live training:
    /// every answer started 3.3–3.5 s after the question). `None` once drafted.
    pub fn listed_early(&mut self, listed: &str) -> Option<DraftRequest> {
        let (revision, question) = self.prethink.listed(listed)?;
        Some(self.request(revision, question))
    }

    /// Agent 01 has finished asking the listed question already drafted early:
    /// that draft stands. Redrafting the final wording ("Sure. Tell me about…")
    /// threw the early draft away and the answer started 3.5 s late again.
    pub fn turn_ended_listed(&mut self, now_ms: u64) {
        self.prethink.settled();
        self.relay.turn_over(now_ms);
        self.turn_over_at = now_ms;
    }

    /// Agent 01 has finished asking: the final wording, if it needs a draft.
    pub fn turn_ended(&mut self, now_ms: u64) -> Option<DraftRequest> {
        let request = self
            .prethink
            .turn_ended()
            .map(|(revision, question)| self.request(revision, question));
        self.relay.turn_over(now_ms);
        self.turn_over_at = now_ms;
        request
    }

    fn request(&mut self, revision: u64, question: String) -> DraftRequest {
        self.relay.want(revision);
        DraftRequest {
            revision,
            question,
            history: self.history(),
        }
    }

    /// A draft's text as it is written. Text from an older revision than the
    /// newest one seen is stale: resetting on it once dropped the newer
    /// draft's opening, and its next sentence was handed over cut in half.
    pub fn draft_text(&mut self, revision: u64, delta: &str) {
        if revision < self.draft_text.0 {
            return;
        }
        if revision > self.draft_text.0 {
            self.draft_text = (revision, String::new());
        }
        self.draft_text.1.push_str(delta);
        // Agent 02 speaks the prose; the code stays on screen.
        self.relay.streamed(
            revision,
            &crate::live::prethink::without_code(&self.draft_text.1),
        );
    }

    /// A draft has finished. Only the latest revision of this turn is taken,
    /// with its provenance: a stale one once overwrote it and cost the next
    /// answer its diagram.
    pub fn draft_done(&mut self, revision: u64, prepared: Prepared, provenance: P) -> bool {
        let prepared = match prepared {
            Prepared::Answer(text) => Prepared::Answer(crate::answer::prompt::guard_identity(
                &crate::live::prethink::without_code(&text),
            )),
            other => other,
        };
        let taken = self.relay.prepared(revision, prepared);
        if taken {
            self.provenance = Some((revision, provenance));
        }
        taken
    }

    /// The hand-off, once per turn.
    pub fn handoff(&mut self, now_ms: u64) -> Option<Handoff> {
        self.relay.handoff(now_ms)
    }

    /// The next part of an answer handed over while still being written.
    pub fn more(&mut self) -> Option<String> {
        self.relay.more()
    }

    /// The diagram for the answer handed over, once it has finished.
    pub fn diagram(&mut self) -> Option<Diagram<P>> {
        let (revision, provenance) = self.provenance.clone()?;
        if self.relay.handed().map(|handoff| handoff.revision) != Some(revision) {
            return None;
        }
        let answer = self.relay.take_for_diagram()?;
        Some(Diagram {
            question: self.prethink.question(),
            answer,
            revision,
            provenance,
        })
    }

    /// Agent 02 opened a delegation.
    pub fn delegated(&mut self, id: String) -> Delegated {
        if self.relay.may_speak() {
            Delegated::AlreadyAnswered(id)
        } else {
            Delegated::Held {
                superseded: self.pending_delegation.replace(id),
            }
        }
    }

    /// The held delegation the hand-off answers.
    pub fn take_delegation(&mut self) -> Option<String> {
        self.pending_delegation.take()
    }

    /// Agent 02's answer is over: check it against what it was given, remember
    /// the exchange, and start listening for the next question.
    pub fn close(&mut self) -> Option<Closed> {
        let said = std::mem::take(&mut self.said);
        let asked = self.prethink.question();
        let closed = self.relay.handed().cloned().map(|handoff| {
            // What Agent 02 was given: the whole draft once it has finished
            // (its rest is handed as it comes), else every part handed so far.
            // An answer handed without a draft has none, even if one finished
            // after the deadline: Agent 02 never had it.
            let prepared = if handoff.answer.is_some() {
                self.relay
                    .full_answer()
                    .map_or_else(|| self.relay.given().to_owned(), str::to_owned)
            } else {
                String::new()
            };
            let added = unsupported_claims(&said, &[&prepared, &asked]);
            let kept = if prepared.is_empty() {
                said.trim().to_owned()
            } else {
                prepared.clone()
            };
            self.remember(asked.clone(), kept);
            Closed {
                asked,
                said,
                prepared,
                added,
            }
        });
        self.prethink.next_turn();
        self.relay.next_turn();
        self.provenance = None;
        closed
    }

    fn remember(&mut self, asked: String, answer: String) {
        self.history.push_back((asked, answer));
        while self.history.len() > MAX_HISTORY_EXCHANGES {
            self.history.pop_front();
        }
        while self.history.len() > 1 && self.history_chars() > MAX_HISTORY_CHARS {
            self.history.pop_front();
        }
    }

    fn history_chars(&self) -> usize {
        self.history
            .iter()
            .map(|(asked, said)| asked.chars().count() + said.chars().count())
            .sum()
    }

    /// The earlier exchanges, oldest first.
    pub fn history(&self) -> Vec<(String, String)> {
        self.history.iter().cloned().collect()
    }

    pub const fn may_speak(&self) -> bool {
        self.relay.may_speak()
    }

    pub const fn may_show(&self) -> bool {
        self.relay.may_show()
    }

    /// Agent 02's answer is audible; true the first time per turn.
    pub fn voiced(&mut self) -> bool {
        self.relay.voiced()
    }

    /// Everything Agent 01 has said this turn.
    pub fn question(&self) -> String {
        self.prethink.question()
    }

    pub const fn turn_over_at(&self) -> u64 {
        self.turn_over_at
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::draft::draft_messages;
    use crate::live::prethink::{DRAFT_DEADLINE_MS, PARTIAL_AFTER_MS};

    type Talk = Conversation<u64>;

    const OPENING: &str = "Design an order platform with Kafka, an outbox and a Redis cache?";
    const ANSWER_0: &str = "I'd write each order and an outbox row in one transaction. A relay \
        publishes the outbox to Kafka, and a Redis cache in front of the read model serves \
        order lookups.";
    #[rustfmt::skip]
    const FOLLOW_UPS: [(&str, &str); 5] = [
        ("You mentioned the outbox pattern. How would you handle a poison message there?",
         "I'd retry it three times with backoff, then park it on a dead-letter topic with the \
          error, so the relay keeps moving."),
        ("And how does that interact with the Redis cache you described?",
         "The cache is only updated by the consumer after a successful write, so a parked message \
          never reaches Redis and the cache stays consistent."),
        ("What happens to the dead-letter topic you just mentioned when someone fixes the bug?",
         "I'd replay it through the same consumer, which is idempotent on the order id, so \
          replays are safe."),
        ("You said idempotent on the order id. Where is that state kept?",
         "In a processed-events table keyed by order id and event id, written in the same \
          transaction as the change."),
        ("Going back to the relay you described first: how do you scale it?",
         "I'd partition the outbox by order id and run one relay per partition, which keeps \
          per-order ordering on Kafka."),
    ];

    /// Agent 01 asks `question` at `now`; the draft it starts.
    fn ask(talk: &mut Talk, question: &str, now: u64) -> DraftRequest {
        assert_eq!(
            talk.interviewer_said(question, now),
            None,
            "nothing open to close"
        );
        talk.due(now).expect("a question mark drafts at once")
    }

    /// The draft for `request` streams in two parts and finishes; Agent 01
    /// finishes asking; the answer is handed over and spoken.
    fn answer(talk: &mut Talk, request: &DraftRequest, text: &str, now: u64) -> Handoff {
        let split = text.find(". ").map_or(text.len(), |index| index + 2);
        talk.draft_text(request.revision, &text[..split]);
        talk.draft_text(request.revision, &text[split..]);
        assert!(talk.draft_done(
            request.revision,
            Prepared::Answer(text.into()),
            request.revision
        ));
        assert_eq!(
            talk.turn_ended(now),
            None,
            "the draft answers the final wording"
        );
        let handoff = talk.handoff(now).expect("handed over");
        assert_eq!(handoff.revision, request.revision);
        assert_eq!(handoff.answer.as_deref(), Some(text));
        assert!(talk.may_speak());
        assert!(!talk.may_show(), "hidden until audible");
        assert!(talk.voiced(), "first audio");
        assert!(talk.may_show());
        assert_eq!(
            talk.diagram().map(|diagram| diagram.answer).as_deref(),
            Some(text)
        );
        assert_eq!(talk.diagram(), None, "one diagram per answer");
        talk.candidate_said(text);
        handoff
    }

    #[test]
    fn five_follow_ups_are_each_drafted_with_every_earlier_question_and_answer() {
        let mut talk = Talk::new();
        let opening = ask(&mut talk, OPENING, 0);
        assert!(
            opening.history.is_empty(),
            "the first question has no history"
        );
        answer(&mut talk, &opening, ANSWER_0, 1_000);

        let mut expected = vec![(OPENING.to_owned(), ANSWER_0.to_owned())];
        let mut last_revision = opening.revision;
        for (turn, (question, prepared)) in FOLLOW_UPS.iter().enumerate() {
            let now = 10_000 * (turn as u64 + 1);
            // The follow-up begins: the last answer is closed and remembered.
            let closed = talk
                .interviewer_said(question, now)
                .expect("the new question closes the last answer");
            assert!(
                closed.added.is_empty(),
                "Agent 02 said only what it was given"
            );
            assert!(!talk.may_speak() && !talk.may_show(), "turn state reset");
            assert_eq!(talk.diagram(), None, "no diagram before the new hand-off");
            assert_eq!(talk.handoff(now), None, "nothing stale to hand over");
            let request = talk.due(now).expect("drafted");

            assert!(request.revision > last_revision, "revisions keep counting");
            last_revision = request.revision;
            assert_eq!(
                request.question, *question,
                "the follow-up is the latest question"
            );
            assert_eq!(
                request.history, expected,
                "bound to every earlier Q/A, in order"
            );

            // What the drafter is actually shown.
            let messages = draft_messages("Engineer", "", "", &request.history, &request.question);
            let user = &messages[1].1;
            let mut from = 0;
            for (asked, said) in &expected {
                let block = format!("Interviewer: {asked}\nCandidate: {said}");
                let at = user[from..]
                    .find(&block)
                    .expect("every earlier exchange, verbatim");
                from += at + block.len();
            }
            assert!(user.contains(&format!("The interviewer just said:\n{question}")));
            assert!(messages[0].1.contains("Stay consistent with it"));

            answer(&mut talk, &request, prepared, now + 1_000);
            expected.push(((*question).to_owned(), (*prepared).to_owned()));
        }
        let closed = talk.close().expect("the last answer");
        assert_eq!(closed.prepared, FOLLOW_UPS[4].1);
        assert_eq!(talk.history().len(), MAX_HISTORY_EXCHANGES);
        assert_eq!(
            talk.history()[0].0,
            OPENING,
            "the opening is still remembered"
        );
    }

    #[test]
    fn an_answer_handed_in_parts_is_remembered_whole() {
        let mut talk = Talk::new();
        let request = ask(&mut talk, OPENING, 0);
        talk.turn_ended(100);
        let first = "I'd write each order and an outbox row in one transaction.";
        talk.draft_text(request.revision, &format!("{first} A re"));
        let handoff = talk
            .handoff(100 + PARTIAL_AFTER_MS)
            .expect("the first sentence goes");
        assert!(!handoff.complete);
        talk.draft_text(request.revision, "lay publishes it to Kafka. Then");
        assert_eq!(
            talk.more().as_deref(),
            Some("A relay publishes it to Kafka.")
        );
        talk.draft_done(
            request.revision,
            Prepared::Answer(format!(
                "{first} A relay publishes it to Kafka. Then Redis."
            )),
            1,
        );
        assert_eq!(talk.more().as_deref(), Some("Then Redis."));
        talk.voiced();
        talk.candidate_said(first);
        // Agent 01 asks again while Agent 02 is on its first sentence.
        let closed = talk.interviewer_said("Why Redis?", 5_000).expect("closed");
        let whole = format!("{first} A relay publishes it to Kafka. Then Redis.");
        assert_eq!(closed.prepared, whole);
        assert_eq!(talk.history(), vec![(OPENING.to_owned(), whole)]);
    }

    #[test]
    fn an_answer_cut_short_before_its_draft_finished_keeps_every_part_it_was_given() {
        let mut talk = Talk::new();
        let request = ask(&mut talk, OPENING, 0);
        talk.turn_ended(0);
        let first = "I'd write each order and an outbox row in one transaction.";
        let second = "A relay publishes it to Kafka.";
        talk.draft_text(request.revision, &format!("{first} A re"));
        assert_eq!(
            talk.handoff(PARTIAL_AFTER_MS)
                .expect("handed")
                .answer
                .as_deref(),
            Some(first)
        );
        talk.draft_text(request.revision, "lay publishes it to Kafka. Th");
        assert_eq!(talk.more().as_deref(), Some(second));
        // Regression: only the first part was remembered (and checked against).
        let closed = talk.interviewer_said("Why Kafka?", 3_000).expect("closed");
        assert_eq!(closed.prepared, format!("{first} {second}"));
        assert_eq!(talk.history()[0].1, format!("{first} {second}"));
    }

    #[test]
    fn a_draft_finishing_after_the_deadline_is_not_what_agent_02_said() {
        let mut talk = Talk::new();
        let request = ask(&mut talk, OPENING, 0);
        talk.turn_ended(0);
        let handoff = talk.handoff(DRAFT_DEADLINE_MS).expect("overdue");
        assert_eq!(handoff.answer, None);
        // Regression: the late draft was remembered and used as the source.
        talk.draft_done(
            request.revision,
            Prepared::Answer("At Acme we used 40 nodes.".into()),
            1,
        );
        talk.voiced();
        talk.candidate_said("I'd approach it with an outbox.");
        let closed = talk.close().expect("closed");
        assert_eq!(closed.prepared, "");
        assert_eq!(talk.history()[0].1, "I'd approach it with an outbox.");
    }

    #[test]
    fn a_late_draft_of_the_last_question_never_reaches_the_next() {
        let mut talk = Talk::new();
        let first = ask(&mut talk, OPENING, 0);
        talk.turn_ended(0);
        talk.draft_text(
            first.revision,
            "I'd write each order and an outbox row in one go. More",
        );
        talk.handoff(PARTIAL_AFTER_MS).expect("handed in parts");
        talk.voiced();
        talk.interviewer_said("Why Kafka for the orders?", 5_000)
            .expect("closed");
        // The first draft only finishes now, and its tail streams in.
        talk.draft_text(first.revision, " text.");
        assert!(!talk.draft_done(first.revision, Prepared::Answer("Old.".into()), 99));
        assert_eq!(talk.handoff(5_000), None, "Agent 01 has not finished");
        let second = talk.due(5_000).expect("drafted");
        talk.draft_done(
            second.revision,
            Prepared::Answer("Kafka keeps order per key.".into()),
            2,
        );
        talk.turn_ended(6_000);
        let handoff = talk.handoff(6_000).expect("handed");
        assert_eq!(
            handoff.answer.as_deref(),
            Some("Kafka keeps order per key.")
        );
        let diagram = talk.diagram().expect("the new answer gets its diagram");
        assert_eq!(diagram.provenance, 2);
    }

    #[test]
    fn stale_text_from_an_older_revision_does_not_cut_the_newer_draft() {
        let mut talk = Talk::new();
        talk.interviewer_said("Design an order platform.", 0);
        let first = talk.due(1_000).expect("rev 1");
        talk.interviewer_said(" With Kafka and Redis?", 1_200);
        let second = talk.due(1_200).expect("rev 2");
        talk.turn_ended(1_300);
        talk.draft_text(
            second.revision,
            "I'd put Kafka between the order service and ",
        );
        // Regression: this reset the text, and rev 2 continued mid-sentence.
        talk.draft_text(first.revision, "An old sentence.");
        talk.draft_text(
            second.revision,
            "the payment service. Redis caches order reads. ",
        );
        let handoff = talk.handoff(1_300 + PARTIAL_AFTER_MS).expect("handed");
        assert_eq!(
            handoff.answer.as_deref(),
            Some("I'd put Kafka between the order service and the payment service. Redis caches order reads.")
        );
    }

    #[test]
    fn a_late_transcript_without_the_floor_does_not_stall_the_hand_off() {
        let mut talk = Talk::new();
        let request = ask(&mut talk, OPENING, 0);
        talk.turn_ended(1_000);
        // Regression: this used to clear the end of the turn, and only the
        // floor passing could set it again — which it never did.
        talk.interviewer_said(" Take your time.", 1_100);
        talk.draft_done(request.revision, Prepared::Answer(ANSWER_0.into()), 1);
        assert!(
            talk.handoff(1_200).is_some(),
            "Agent 02 still gets its answer"
        );
    }

    #[test]
    fn agent_01_taking_the_floor_back_holds_the_hand_off_until_it_finishes_again() {
        let mut talk = Talk::new();
        let request = ask(&mut talk, OPENING, 0);
        talk.turn_ended(1_000);
        talk.interviewer_has_floor();
        talk.draft_done(request.revision, Prepared::Answer(ANSWER_0.into()), 1);
        assert_eq!(talk.handoff(1_200), None, "Agent 01 is talking again");
        talk.turn_ended(3_000);
        assert_eq!(talk.handoff(3_000).expect("handed").waited_ms, 0);
        talk.interviewer_has_floor();
        assert!(
            talk.may_speak(),
            "after the hand-off the floor changes nothing"
        );
    }

    #[test]
    fn a_word_less_delta_after_the_hand_off_does_not_end_the_answer() {
        let mut talk = Talk::new();
        let request = ask(&mut talk, OPENING, 0);
        answer(&mut talk, &request, ANSWER_0, 1_000);
        assert_eq!(talk.interviewer_said(" .", 1_100), None);
        assert!(talk.may_speak(), "Agent 02 keeps its answer");
        assert!(talk.interviewer_said("Why Redis?", 9_000).is_some());
    }

    #[test]
    fn a_second_delegation_before_the_hand_off_hands_back_the_first() {
        let mut talk = Talk::new();
        assert_eq!(
            talk.delegated("d1".into()),
            Delegated::Held { superseded: None }
        );
        // Regression: the first id was overwritten and never answered.
        assert_eq!(
            talk.delegated("d2".into()),
            Delegated::Held {
                superseded: Some("d1".into())
            }
        );
        let request = ask(&mut talk, OPENING, 0);
        talk.draft_done(request.revision, Prepared::Answer(ANSWER_0.into()), 1);
        talk.turn_ended(0);
        talk.handoff(0).expect("handed");
        assert_eq!(talk.take_delegation().as_deref(), Some("d2"));
        assert_eq!(talk.take_delegation(), None);
        assert_eq!(
            talk.delegated("d3".into()),
            Delegated::AlreadyAnswered("d3".into())
        );
    }

    #[test]
    fn the_history_keeps_six_exchanges_within_its_character_budget() {
        let mut talk = Talk::new();
        for turn in 0..8 {
            talk.remember(format!("Q{turn}"), format!("A{turn}"));
        }
        let history = talk.history();
        assert_eq!(history.len(), MAX_HISTORY_EXCHANGES);
        assert_eq!(history[0].0, "Q2");
        assert_eq!(history[5].0, "Q7");

        let long = "word ".repeat(MAX_HISTORY_CHARS / 10);
        for turn in 0..4 {
            talk.remember(format!("L{turn}"), long.clone());
        }
        assert!(talk.history_chars() <= MAX_HISTORY_CHARS);
        assert_eq!(
            talk.history().last().map(|(asked, _)| asked.as_str()),
            Some("L3")
        );
        talk.remember("huge".into(), "x".repeat(MAX_HISTORY_CHARS * 2));
        assert_eq!(
            talk.history().len(),
            1,
            "the latest exchange is always kept"
        );
    }

    #[test]
    fn a_training_run_stops_at_five_minutes() {
        assert_eq!(MAX_TRAINING_RUN, Duration::from_secs(300));
        assert!(!over_training_limit(0));
        assert!(!over_training_limit(299_999));
        assert!(over_training_limit(300_000));
        assert!(over_training_limit(u64::MAX));
        assert_eq!(training_limit_message(), "Training stopped after 5 minutes");
    }
}
