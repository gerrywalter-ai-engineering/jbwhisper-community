//! Associating a question with the answer that was actually given to it.
//!
//! Pure logic. No app handle, no clock, no I/O — time arrives as milliseconds
//! from the start of the session, so every branch below can be exercised
//! exhaustively without a running session or a real interview.
//!
//! The hard part is not spotting the question; understanding already does that,
//! and does it with a real model. The hard part is knowing when the answer has
//! *finished*. A spoken answer is not one transcript segment: somebody pauses
//! mid-sentence to think, picks up again, qualifies what they just said, and the
//! local VAD reports every one of those gaps as silence. Treating each segment
//! as a separate answer would fill the vault with fragments, and treating the
//! first one as the whole answer would record the opening clause of everything
//! the candidate ever said.
//!
//! So an answer stays open, and closes on the first of three things:
//!
//! * the microphone has been quiet for longer than a person pauses mid-thought;
//! * the interviewer has moved on to a genuinely different question;
//! * the turn has run long enough that whatever is happening, it is one answer.
//!
//! The other half is knowing whose words are whose. When speaker attribution is
//! present, role is authoritative. Source-only fallback is retained only for
//! legacy transcript lines that predate attribution.

use crate::audio::AudioSource;
use crate::config::TrainingConfig;
use crate::ingest::TranscriptLine;
use crate::speaker::{SpeakerAttribution, SpeakerRole};

const MIN_TRAINING_ROLE_CONFIDENCE: f32 = 0.70;

/// Why an answer stopped being collected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    /// The candidate stopped talking for long enough.
    Settled,
    /// The interviewer asked something genuinely different.
    NewQuestion,
    /// The turn ran past the cap. Whatever is being said, it is one answer.
    LengthLimit,
    /// Training was stopped or paused while this was open.
    SessionEnded,
}

impl CloseReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Settled => "settled",
            Self::NewQuestion => "new_question",
            Self::LengthLimit => "length_limit",
            Self::SessionEnded => "session_ended",
        }
    }
}

/// Why a pairing is as confident as it is.
///
/// The same arithmetic [`PendingQuestion::confidence`] has always done,
/// reported rather than discarded. A single number cannot tell a reviewer the
/// difference between "we were sure of the question and you were talked over"
/// and "we barely caught the question and you spoke for a minute" — both come
/// out at 0.85, and they call for opposite decisions.
///
/// Each field is the *points this term contributed*, so they sum to
/// [`Self::total`] and each can be shown against the weight it could have
/// reached. Nothing here changes a score; adding a term to the scorer without
/// adding it here would be caught by the test that checks they still agree.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfidenceBreakdown {
    /// What the four terms below add up to, and exactly what `confidence` was
    /// before this type existed.
    pub total: f64,
    /// How sure understanding was that it had the question right, and whether
    /// it had a whole question at all rather than one still forming. Both are
    /// statements about the *question*, which is why they are one term.
    pub reading: f64,
    /// The answer reached its own end rather than being cut off at the turn
    /// cap.
    pub completeness: f64,
    /// It cleared the minimum length to be worth learning from.
    pub length: f64,
    /// The interviewer did not talk over it.
    pub uninterrupted: f64,
}

impl ConfidenceBreakdown {
    /// The most the reading term can contribute.
    pub const READING: f64 = 0.60;
    /// The most an uncut answer can contribute.
    pub const COMPLETENESS: f64 = 0.15;
    /// The most a long enough answer can contribute.
    pub const LENGTH: f64 = 0.15;
    /// The most an uninterrupted answer can contribute.
    pub const UNINTERRUPTED: f64 = 0.10;

    fn of(reading: f64, completeness: f64, length: f64, uninterrupted: f64) -> Self {
        Self {
            total: (reading + completeness + length + uninterrupted).clamp(0.0, 1.0),
            reading,
            completeness,
            length,
            uninterrupted,
        }
    }
}

/// A question and the answer that followed it, ready to be reviewed.
#[derive(Debug, Clone, PartialEq)]
pub struct PairCandidate {
    pub question_revision: u64,
    pub question: String,
    pub answer: String,
    pub asked_by: Option<String>,
    pub started_at_ms: u64,
    pub ended_at_ms: u64,
    /// Always [`ConfidenceBreakdown::total`]. Kept as its own field because
    /// most of the application wants the number and not the reasons.
    pub confidence: f64,
    /// The same number, with the terms it was made of.
    pub confidence_breakdown: ConfidenceBreakdown,
    pub transcript: Vec<TranscriptLine>,
    pub close_reason: CloseReason,
    pub requires_review: bool,
    pub review_reasons: Vec<String>,
    /// The interviewer spoke while this answer was being given.
    ///
    /// Folded into `confidence` as well, because an interruption usually means
    /// the pairing is about to be wrong. Carried separately because the two say
    /// different things to whoever reviews the pair — "this may be the wrong
    /// answer to this question" and "you were talked over" — and because a
    /// simulation interrupts on purpose and will want to count them.
    pub interrupted: bool,
}

impl PairCandidate {
    /// Whether this may be filed without anybody looking at it.
    ///
    /// Two conditions, and the second is not redundant. A confident reading of a
    /// question whose answer was "yes" is still a confident reading of nothing
    /// worth keeping, and "yes" is a real transcript segment that arrives all
    /// the time.
    pub fn may_save_automatically(&self, config: &TrainingConfig) -> bool {
        !self.requires_review
            && self.confidence >= config.auto_save_confidence
            && word_count(&self.answer) >= config.min_answer_words
    }
}

/// A question being answered right now.
#[derive(Debug, Clone)]
struct PendingQuestion {
    question_revision: u64,
    question: String,
    asked_by: Option<String>,
    /// Understanding's own confidence in the reading that produced it.
    reading_confidence: f64,
    /// Whether understanding called the question complete rather than forming.
    complete: bool,
    asked_at_ms: u64,
    /// Candidate-role lines only. Legacy unattributed microphone lines are the
    /// only source fallback accepted here.
    answer: Vec<TranscriptLine>,
    /// Everything said, both channels, in order — the evidence trail.
    transcript: Vec<TranscriptLine>,
    /// The interviewer said something after the candidate had started answering.
    interrupted: bool,
    /// Identity/overlap uncertainty that makes automatic save unsafe.
    requires_review: bool,
    review_reasons: Vec<String>,
    /// When the candidate last said anything.
    last_answer_at_ms: Option<u64>,
}

impl PendingQuestion {
    fn answer_text(&self) -> String {
        self.answer
            .iter()
            .map(|line| line.text.trim())
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// How sure we are that this question goes with this answer.
    ///
    /// Computed from what was observed rather than asked of a model. A model
    /// asked "is this the right answer to that question" would be guessing at
    /// the same evidence with more latency and less consistency, and the whole
    /// point of the number is to decide whether a *person* needs to look.
    /// The terms are returned rather than added up here, because a reviewer
    /// deciding whether to trust a pairing needs to know *which* of them was
    /// missing. [`PairCandidate::confidence`] is still the sum, unchanged.
    fn confidence(&self, config: &TrainingConfig, hit_length_limit: bool) -> ConfidenceBreakdown {
        let mut reading = 0.40 * self.reading_confidence.clamp(0.0, 1.0);
        if self.complete {
            // A question understanding only ever saw forming may be half a
            // question, and half a question paired with an answer is a wrong
            // record rather than an incomplete one.
            reading += 0.20;
        }
        let length = if word_count(&self.answer_text()) >= config.min_answer_words {
            0.15
        } else {
            0.0
        };
        let completeness = if hit_length_limit { 0.0 } else { 0.15 };
        // The interviewer talking over the answer usually means the pairing is
        // about to be wrong: they are redirecting, and what follows belongs to
        // the redirection.
        let uninterrupted = if self.interrupted { 0.0 } else { 0.10 };

        ConfidenceBreakdown::of(reading, completeness, length, uninterrupted)
    }

    fn close(self, config: &TrainingConfig, reason: CloseReason) -> Option<PairCandidate> {
        let answer = self.answer_text();
        if answer.trim().is_empty() {
            // A question nobody answered is not a training pair. It is a
            // question, and the session log already has it.
            return None;
        }

        let ended_at_ms = self
            .last_answer_at_ms
            .unwrap_or(self.asked_at_ms)
            .max(self.asked_at_ms);
        let breakdown = self.confidence(config, reason == CloseReason::LengthLimit);

        Some(PairCandidate {
            question_revision: self.question_revision,
            question: self.question,
            answer,
            asked_by: self.asked_by,
            started_at_ms: self.asked_at_ms,
            ended_at_ms,
            confidence: breakdown.total,
            confidence_breakdown: breakdown,
            transcript: self.transcript,
            close_reason: reason,
            requires_review: self.requires_review,
            review_reasons: self.review_reasons,
            interrupted: self.interrupted,
        })
    }
}

/// The pairing state machine for one training session.
#[derive(Debug, Default)]
pub struct Pairing {
    pending: Option<PendingQuestion>,
    /// Normalised questions already turned into pairs this session, so the same
    /// exchange is not captured twice.
    seen: Vec<String>,
}

impl Pairing {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_awaiting_answer(&self) -> bool {
        self.pending.is_some()
    }

    /// The question currently being answered, for the status panel.
    /// Which question of the session is open, if any.
    ///
    /// The key the record of what was *asked* is kept under. Exposed rather
    /// than returned from [`Self::observe_question`] because a reading that
    /// refines the open question and a reading that starts a new one are the
    /// same call from outside, and the difference is exactly what this answers.
    pub fn awaiting_revision(&self) -> Option<u64> {
        self.pending
            .as_ref()
            .map(|pending| pending.question_revision)
    }

    pub fn awaiting_question(&self) -> Option<&str> {
        self.pending
            .as_ref()
            .map(|pending| pending.question.as_str())
    }

    /// How much of an answer has been collected so far, in words.
    pub fn answer_words_so_far(&self) -> usize {
        self.pending
            .as_ref()
            .map_or(0, |pending| word_count(&pending.answer_text()))
    }

    /// Understanding has read the conversation.
    ///
    /// Returns a closed pair when this reading displaced one that was still
    /// being answered — the interviewer moved on, so whatever the candidate had
    /// said belongs to the question they were answering, not to the new one.
    pub fn observe_question(
        &mut self,
        config: &TrainingConfig,
        reading: QuestionReading,
    ) -> Option<PairCandidate> {
        let question = reading
            .question
            .map(str::trim)
            .filter(|question| !question.is_empty())?;
        if reading.question_revision == 0 {
            return None;
        }

        if let Some(pending) = self.pending.as_mut() {
            if pending.question_revision == reading.question_revision {
                // The same question, read again. Understanding tidies wording as
                // it hears more, and a clarification from the interviewer does
                // not raise the revision — so this is the follow-up case, and it
                // refines the question rather than starting a new pair.
                question.clone_into(&mut pending.question);
                pending.complete |= reading.complete;
                pending.reading_confidence = pending.reading_confidence.max(reading.confidence);
                if reading.asked_by.is_some() {
                    pending.asked_by = reading.asked_by.map(str::to_owned);
                }
                return None;
            }
        }

        // A genuinely different question. Close whatever was open first.
        let closed = self.take_pending(config, CloseReason::NewQuestion);

        self.pending = Some(PendingQuestion {
            question_revision: reading.question_revision,
            question: question.to_owned(),
            asked_by: reading.asked_by.map(str::to_owned),
            reading_confidence: reading.confidence,
            complete: reading.complete,
            asked_at_ms: reading.at_ms,
            answer: Vec::new(),
            transcript: vec![TranscriptLine {
                source: AudioSource::System,
                text: question.to_owned(),
                at_ms: reading.at_ms,
            }],
            interrupted: false,
            requires_review: false,
            review_reasons: Vec::new(),
            last_answer_at_ms: None,
        });

        closed
    }

    /// Somebody said something.
    ///
    /// Candidate-role text becomes an answer. Interviewer text is kept in the
    /// transcript — it is evidence, and a clarification mid-answer is part of
    /// what happened — but it can never be recorded as what the candidate said.
    pub fn observe_segment(&mut self, source: AudioSource, text: &str, at_ms: u64) {
        self.observe_attributed_segment(source, None, text, at_ms);
    }

    pub fn observe_attributed_segment(
        &mut self,
        source: AudioSource,
        speaker: Option<&SpeakerAttribution>,
        text: &str,
        at_ms: u64,
    ) {
        self.observe_attributed_segment_with_overlap(source, speaker, false, text, at_ms);
    }

    pub fn observe_attributed_segment_with_overlap(
        &mut self,
        source: AudioSource,
        speaker: Option<&SpeakerAttribution>,
        unresolved_overlap: bool,
        text: &str,
        at_ms: u64,
    ) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let Some(pending) = self.pending.as_mut() else {
            return;
        };

        pending.transcript.push(TranscriptLine {
            source,
            text: text.to_owned(),
            at_ms,
        });

        if unresolved_overlap {
            require_review(pending, "unresolved_overlap");
        }
        if has_low_role_confidence(speaker) {
            require_review(pending, "low_role_confidence");
        }

        if is_candidate_turn(source, speaker) {
            pending.answer.push(TranscriptLine {
                source,
                text: text.to_owned(),
                at_ms,
            });
            pending.last_answer_at_ms = Some(at_ms);
        } else if is_interviewer_turn(source, speaker) && pending.last_answer_at_ms.is_some() {
            // Only counts as an interruption once the candidate has started.
            // The interviewer finishing their own sentence before anybody has
            // replied is just the question still being asked.
            pending.interrupted = true;
        }
    }

    /// Close the answer if it has stopped growing or run too long.
    ///
    /// Called on a timer, because silence produces no transcript events and the
    /// commonest way an answer ends is that the candidate stops talking.
    pub fn tick(&mut self, config: &TrainingConfig, now_ms: u64) -> Option<PairCandidate> {
        let pending = self.pending.as_ref()?;

        if now_ms.saturating_sub(pending.asked_at_ms) >= config.max_answer_ms {
            return self.take_pending(config, CloseReason::LengthLimit);
        }
        let last = pending.last_answer_at_ms?;
        if now_ms.saturating_sub(last) >= config.answer_settle_ms {
            return self.take_pending(config, CloseReason::Settled);
        }
        None
    }

    /// Close whatever is open, because training is stopping or pausing.
    pub fn finish(&mut self, config: &TrainingConfig) -> Option<PairCandidate> {
        self.take_pending(config, CloseReason::SessionEnded)
    }

    /// Whether this question has already produced a pair this session.
    ///
    /// Uses the same measure the answer supervisor uses to tell a follow-up from
    /// a repeat, so the two agree about what "the same question" means.
    pub fn already_captured(&self, question: &str) -> bool {
        let normalised = crate::answer::supervisor::normalize_question(question);
        if normalised.is_empty() {
            return false;
        }
        self.seen
            .iter()
            .any(|seen| !crate::answer::supervisor::asks_something_else(seen, &normalised))
    }

    fn take_pending(
        &mut self,
        config: &TrainingConfig,
        reason: CloseReason,
    ) -> Option<PairCandidate> {
        let pending = self.pending.take()?;
        let question = pending.question.clone();
        let candidate = pending.close(config, reason)?;

        // Recorded only when it actually became a pair. A question nobody
        // answered has not been captured, and the interviewer asking it again is
        // exactly when it should be captured.
        if self.already_captured(&question) {
            return None;
        }
        self.seen
            .push(crate::answer::supervisor::normalize_question(&question));
        Some(candidate)
    }
}

fn is_candidate_turn(source: AudioSource, speaker: Option<&SpeakerAttribution>) -> bool {
    speaker.map_or(source == AudioSource::Microphone, |speaker| {
        speaker.role == SpeakerRole::Candidate
    })
}

fn is_interviewer_turn(source: AudioSource, speaker: Option<&SpeakerAttribution>) -> bool {
    speaker.map_or(source == AudioSource::System, |speaker| {
        speaker.role == SpeakerRole::Interviewer
    })
}

fn has_low_role_confidence(speaker: Option<&SpeakerAttribution>) -> bool {
    speaker.is_some_and(|speaker| speaker.role_confidence < MIN_TRAINING_ROLE_CONFIDENCE)
}

fn require_review(pending: &mut PendingQuestion, reason: &str) {
    pending.requires_review = true;
    if !pending
        .review_reasons
        .iter()
        .any(|existing| existing == reason)
    {
        pending.review_reasons.push(reason.to_owned());
    }
}

/// What understanding read, reduced to what pairing needs.
///
/// A borrowed view rather than the whole `VersionedState`, so the state machine
/// has no dependency on the conversation module and can be driven from a test
/// with three lines of setup.
#[derive(Debug, Clone, Copy)]
pub struct QuestionReading<'a> {
    pub question_revision: u64,
    pub question: Option<&'a str>,
    pub complete: bool,
    pub confidence: f64,
    pub asked_by: Option<&'a str>,
    pub at_ms: u64,
}

fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> TrainingConfig {
        TrainingConfig::default()
    }

    fn question(revision: u64, text: &str, at_ms: u64) -> QuestionReading<'_> {
        QuestionReading {
            question_revision: revision,
            question: Some(text),
            complete: true,
            confidence: 0.9,
            asked_by: Some("Tom"),
            at_ms,
        }
    }

    fn attributed(role: SpeakerRole, source: AudioSource) -> SpeakerAttribution {
        SpeakerAttribution {
            speaker_id: crate::speaker::SpeakerId::new(format!("speaker_{role}")),
            display_name: None,
            role,
            source,
            acoustic_confidence: 0.9,
            role_confidence: 0.9,
            method: crate::speaker::AttributionMethod::SessionCluster,
            revision: crate::speaker::AttributionRevision::default(),
        }
    }

    /// The ordinary case, end to end: asked, answered, settled.
    fn answered(pairing: &mut Pairing, config: &TrainingConfig) -> PairCandidate {
        pairing.observe_question(
            config,
            question(1, "How did you cut the tail latency?", 1_000),
        );
        pairing.observe_segment(
            AudioSource::Microphone,
            "We replaced the allocator and pooled the request buffers, and p99 fell.",
            2_000,
        );
        pairing
            .tick(config, 2_000 + config.answer_settle_ms)
            .expect("the answer settled")
    }

    #[test]
    fn a_question_and_the_answer_that_followed_are_paired() {
        let config = config();
        let mut pairing = Pairing::new();
        let pair = answered(&mut pairing, &config);

        assert_eq!(pair.question, "How did you cut the tail latency?");
        assert!(pair.answer.contains("replaced the allocator"));
        assert_eq!(pair.asked_by.as_deref(), Some("Tom"));
        assert_eq!(pair.close_reason, CloseReason::Settled);
        assert_eq!(pair.started_at_ms, 1_000);
        assert_eq!(pair.ended_at_ms, 2_000);
    }

    #[test]
    fn an_answer_spread_over_several_segments_is_collected_into_one() {
        // The failure this exists to prevent: one reply becoming a dozen
        // entries, each holding a clause.
        let config = config();
        let mut pairing = Pairing::new();
        pairing.observe_question(&config, question(1, "Tell me about the migration.", 0));

        pairing.observe_segment(
            AudioSource::Microphone,
            "We moved it in three stages.",
            1_000,
        );
        pairing.observe_segment(
            AudioSource::Microphone,
            "The first was read traffic.",
            2_000,
        );
        pairing.observe_segment(
            AudioSource::Microphone,
            "Then writes, then the cutover.",
            3_000,
        );

        let pair = pairing
            .tick(&config, 3_000 + config.answer_settle_ms)
            .expect("settled");
        assert!(pair.answer.contains("three stages"));
        assert!(pair.answer.contains("read traffic"));
        assert!(pair.answer.contains("the cutover"));
        assert_eq!(pair.started_at_ms, 0);
        assert_eq!(pair.ended_at_ms, 3_000);
    }

    #[test]
    fn attributed_roles_override_transport_when_pairing_training_answers() {
        let config = config();
        let mut pairing = Pairing::new();
        pairing.observe_question(&config, question(1, "Where did the answer arrive?", 0));

        let interviewer_on_mic = attributed(SpeakerRole::Interviewer, AudioSource::Microphone);
        pairing.observe_attributed_segment(
            AudioSource::Microphone,
            Some(&interviewer_on_mic),
            "Let me restate the prompt.",
            1_000,
        );
        assert_eq!(pairing.answer_words_so_far(), 0);

        let candidate_on_system = attributed(SpeakerRole::Candidate, AudioSource::System);
        pairing.observe_attributed_segment(
            AudioSource::System,
            Some(&candidate_on_system),
            "The candidate answer followed the attributed role.",
            2_000,
        );

        let pair = pairing
            .tick(&config, 2_000 + config.answer_settle_ms)
            .expect("candidate-role answer settled");
        assert_eq!(
            pair.answer,
            "The candidate answer followed the attributed role."
        );
        assert!(!pair.answer.contains("restate"));
    }

    #[test]
    fn attributed_host_speech_is_not_candidate_training_material() {
        let config = config();
        let mut pairing = Pairing::new();
        pairing.observe_question(&config, question(1, "What did the host say?", 0));

        let host_on_mic = attributed(SpeakerRole::Host, AudioSource::Microphone);
        pairing.observe_attributed_segment(
            AudioSource::Microphone,
            Some(&host_on_mic),
            "The host should not be saved as the candidate.",
            1_000,
        );

        assert_eq!(pairing.answer_words_so_far(), 0);
        assert!(pairing
            .tick(&config, 1_000 + config.answer_settle_ms)
            .is_none());
    }

    #[test]
    fn a_pause_to_think_does_not_end_the_answer() {
        // Local VAD reports the gap somebody leaves mid-sentence as silence.
        // Closing on it would cut every considered answer in half.
        let config = config();
        let mut pairing = Pairing::new();
        pairing.observe_question(&config, question(1, "Why that design?", 0));
        pairing.observe_segment(
            AudioSource::Microphone,
            "Mainly because of the write path.",
            1_000,
        );

        assert!(
            pairing
                .tick(&config, 1_000 + config.answer_settle_ms - 1)
                .is_none(),
            "still within the pause a person leaves mid-thought"
        );

        pairing.observe_segment(AudioSource::Microphone, "It had to stay ordered.", 3_000);
        let pair = pairing
            .tick(&config, 3_000 + config.answer_settle_ms)
            .expect("settled once they really stopped");
        assert!(pair.answer.contains("write path"));
        assert!(pair.answer.contains("stay ordered"));
    }

    #[test]
    fn a_clarification_that_is_not_a_new_question_extends_rather_than_splits() {
        // Understanding does not raise the revision for a rewording or a
        // clarification, and neither does this.
        let config = config();
        let mut pairing = Pairing::new();
        pairing.observe_question(&config, question(1, "How did you test it?", 0));
        pairing.observe_segment(AudioSource::Microphone, "Mostly property tests.", 1_000);

        let refined = pairing.observe_question(
            &config,
            question(1, "How did you test it — I mean end to end?", 1_500),
        );
        assert!(refined.is_none(), "a clarification does not close the pair");

        pairing.observe_segment(
            AudioSource::Microphone,
            "End to end we replayed traffic.",
            2_000,
        );
        let pair = pairing
            .tick(&config, 2_000 + config.answer_settle_ms)
            .expect("settled");
        assert_eq!(pair.question, "How did you test it — I mean end to end?");
        assert!(pair.answer.contains("property tests"));
        assert!(pair.answer.contains("replayed traffic"));
    }

    #[test]
    fn a_genuinely_new_question_closes_the_open_pair_and_opens_another() {
        let config = config();
        let mut pairing = Pairing::new();
        pairing.observe_question(&config, question(1, "What did you own there?", 0));
        pairing.observe_segment(
            AudioSource::Microphone,
            "The ingestion service end to end.",
            1_000,
        );

        let closed = pairing
            .observe_question(&config, question(2, "And how big was the team?", 2_000))
            .expect("the first pair closed when the interviewer moved on");

        assert_eq!(closed.question, "What did you own there?");
        assert!(closed.answer.contains("ingestion service"));
        assert_eq!(closed.close_reason, CloseReason::NewQuestion);
        assert!(pairing.is_awaiting_answer());
        assert_eq!(
            pairing.awaiting_question(),
            Some("And how big was the team?")
        );
    }

    #[test]
    fn the_interviewers_words_are_never_recorded_as_the_candidates_answer() {
        // The invariant that makes it safe to file this as the candidate's own
        // history. Only the microphone channel can become an answer.
        let config = config();
        let mut pairing = Pairing::new();
        pairing.observe_question(&config, question(1, "What happened next?", 0));

        pairing.observe_segment(AudioSource::System, "Take your time.", 500);
        pairing.observe_segment(
            AudioSource::Microphone,
            "We rolled it back within the hour.",
            1_000,
        );
        pairing.observe_segment(AudioSource::System, "Right, and after that?", 1_500);

        let pair = pairing
            .tick(&config, 1_500 + config.answer_settle_ms)
            .expect("settled");
        assert!(pair.answer.contains("rolled it back"));
        assert!(!pair.answer.contains("Take your time"));
        assert!(!pair.answer.contains("and after that"));
        assert!(
            pair.transcript
                .iter()
                .any(|line| line.source == AudioSource::System),
            "but the interviewer's words stay in the evidence trail"
        );
    }

    #[test]
    fn an_interruption_lowers_confidence_rather_than_being_ignored() {
        let config = config();

        let mut clean = Pairing::new();
        let uninterrupted = answered(&mut clean, &config);

        let mut interrupted = Pairing::new();
        interrupted.observe_question(
            &config,
            question(1, "How did you cut the tail latency?", 1_000),
        );
        interrupted.observe_segment(
            AudioSource::Microphone,
            "We replaced the allocator and pooled the request buffers, and p99 fell.",
            2_000,
        );
        interrupted.observe_segment(AudioSource::System, "Sorry — I meant the read path.", 2_500);
        let pair = interrupted
            .tick(&config, 2_500 + config.answer_settle_ms)
            .expect("settled");

        assert!(
            pair.confidence < uninterrupted.confidence,
            "{} should be below {}",
            pair.confidence,
            uninterrupted.confidence
        );
        // And the fact itself survives the arithmetic. Folding it into one
        // number and dropping the flag lost the difference between "this
        // pairing is uncertain" and "you were talked over", which are
        // different things to tell somebody reviewing the pair.
        assert!(pair.interrupted);
        assert!(!uninterrupted.interrupted);
    }

    #[test]
    fn a_question_nobody_answered_never_becomes_a_pair() {
        let config = config();
        let mut pairing = Pairing::new();
        pairing.observe_question(&config, question(1, "Any questions for us?", 0));

        assert!(pairing.tick(&config, config.max_answer_ms).is_none());
        assert!(pairing.finish(&config).is_none());
    }

    #[test]
    fn an_answer_that_never_stops_is_closed_at_the_cap() {
        let config = config();
        let mut pairing = Pairing::new();
        pairing.observe_question(&config, question(1, "Walk me through the architecture.", 0));

        // Speaking continuously, so the settle window never elapses.
        let mut at = 0;
        while at < config.max_answer_ms {
            at += 1_000;
            pairing.observe_segment(AudioSource::Microphone, "and then another service", at);
        }

        let pair = pairing
            .tick(&config, config.max_answer_ms)
            .expect("closed at the cap");
        assert_eq!(pair.close_reason, CloseReason::LengthLimit);
        assert!(
            pair.confidence < 1.0,
            "hitting the cap is a reason to be less sure, not more"
        );
    }

    #[test]
    fn the_same_question_asked_twice_is_captured_once() {
        let config = config();
        let mut pairing = Pairing::new();

        let first = answered(&mut pairing, &config);
        assert!(pairing.already_captured(&first.question));

        pairing.observe_question(
            &config,
            question(2, "How did you cut the tail latency?", 10_000),
        );
        pairing.observe_segment(AudioSource::Microphone, "As I said, the allocator.", 11_000);
        assert!(
            pairing
                .tick(&config, 11_000 + config.answer_settle_ms)
                .is_none(),
            "the same exchange must not be filed twice"
        );
    }

    #[test]
    fn a_different_question_is_not_mistaken_for_a_repeat() {
        let config = config();
        let mut pairing = Pairing::new();
        answered(&mut pairing, &config);

        pairing.observe_question(&config, question(2, "How did you cut memory use?", 10_000));
        pairing.observe_segment(
            AudioSource::Microphone,
            "We interned the label strings.",
            11_000,
        );
        let pair = pairing
            .tick(&config, 11_000 + config.answer_settle_ms)
            .expect("a different question is a different pair");
        assert!(pair.answer.contains("interned"));
    }

    #[test]
    fn a_confident_complete_uninterrupted_answer_saves_itself() {
        let config = config();
        let mut pairing = Pairing::new();
        let pair = answered(&mut pairing, &config);

        assert!(
            pair.confidence >= config.auto_save_confidence,
            "{}",
            pair.confidence
        );
        assert!(pair.may_save_automatically(&config));
    }

    #[test]
    fn an_uncertain_pairing_waits_for_a_person() {
        // The brief's rule: mark uncertain pairings for review rather than
        // silently saving incorrect knowledge.
        let config = config();
        let mut pairing = Pairing::new();
        pairing.observe_question(
            &config,
            QuestionReading {
                question_revision: 1,
                question: Some("Something about the pipeline?"),
                complete: false,
                confidence: 0.3,
                asked_by: None,
                at_ms: 0,
            },
        );
        pairing.observe_segment(AudioSource::Microphone, "Yeah.", 1_000);

        let pair = pairing
            .tick(&config, 1_000 + config.answer_settle_ms)
            .expect("settled");
        assert!(pair.confidence < config.auto_save_confidence);
        assert!(!pair.may_save_automatically(&config));
    }

    #[test]
    fn a_confident_reading_of_a_one_word_answer_still_waits_for_a_person() {
        // Confidence is about the pairing being right, not about the answer
        // being worth keeping. "Yes" is a real segment and useless as knowledge.
        let config = config();
        let mut pairing = Pairing::new();
        pairing.observe_question(&config, question(1, "Did you own the rollout?", 0));
        pairing.observe_segment(AudioSource::Microphone, "Yes.", 1_000);

        let pair = pairing
            .tick(&config, 1_000 + config.answer_settle_ms)
            .expect("settled");
        assert!(!pair.may_save_automatically(&config));
    }

    #[test]
    fn nothing_is_collected_before_a_question_has_been_asked() {
        let config = config();
        let mut pairing = Pairing::new();

        pairing.observe_segment(AudioSource::Microphone, "Morning, thanks for having me.", 0);
        assert!(!pairing.is_awaiting_answer());
        assert!(pairing.tick(&config, 60_000).is_none());
    }

    #[test]
    fn a_reading_with_no_question_is_ignored() {
        let config = config();
        let mut pairing = Pairing::new();

        pairing.observe_question(
            &config,
            QuestionReading {
                question_revision: 1,
                question: None,
                complete: false,
                confidence: 0.9,
                asked_by: None,
                at_ms: 0,
            },
        );
        pairing.observe_question(
            &config,
            QuestionReading {
                question_revision: 0,
                question: Some("Before any revision exists"),
                complete: true,
                confidence: 0.9,
                asked_by: None,
                at_ms: 0,
            },
        );

        assert!(!pairing.is_awaiting_answer());
    }

    #[test]
    fn stopping_training_closes_what_was_open() {
        let config = config();
        let mut pairing = Pairing::new();
        pairing.observe_question(&config, question(1, "What would you do differently?", 0));
        pairing.observe_segment(
            AudioSource::Microphone,
            "I would have shipped the metrics first.",
            1_000,
        );

        let pair = pairing.finish(&config).expect("closed on stop");
        assert_eq!(pair.close_reason, CloseReason::SessionEnded);
        assert!(pair.answer.contains("metrics first"));
        assert!(!pairing.is_awaiting_answer());
    }

    #[test]
    fn progress_is_visible_while_an_answer_is_being_given() {
        let config = config();
        let mut pairing = Pairing::new();
        assert_eq!(pairing.answer_words_so_far(), 0);

        pairing.observe_question(&config, question(1, "How did you approach it?", 0));
        pairing.observe_segment(AudioSource::Microphone, "One service at a time.", 1_000);
        assert_eq!(pairing.answer_words_so_far(), 5);
    }

    /// Every term of the breakdown, and the total they must still add up to.
    fn sums(pair: &PairCandidate) -> f64 {
        let breakdown = pair.confidence_breakdown;
        breakdown.reading + breakdown.completeness + breakdown.length + breakdown.uninterrupted
    }

    #[test]
    fn the_breakdown_adds_up_to_the_score_the_pairing_machine_produced() {
        // The whole point of publishing the terms is that they are the *same*
        // arithmetic. A breakdown that did not reconcile with the number the
        // gates use would be a second scorer, quietly drifting.
        let config = config();

        let mut clean = Pairing::new();
        let confident = answered(&mut clean, &config);

        let mut cut_off = Pairing::new();
        cut_off.observe_question(&config, question(1, "Walk me through the architecture.", 0));
        let mut at = 0;
        while at < config.max_answer_ms {
            at += 1_000;
            cut_off.observe_segment(AudioSource::Microphone, "and then another service", at);
        }
        let capped = cut_off
            .tick(&config, config.max_answer_ms)
            .expect("closed at the cap");

        let mut short = Pairing::new();
        short.observe_question(&config, question(1, "Did you own the rollout?", 0));
        short.observe_segment(AudioSource::Microphone, "Yes.", 1_000);
        let one_word = short
            .tick(&config, 1_000 + config.answer_settle_ms)
            .expect("settled");

        let mut unsure = Pairing::new();
        unsure.observe_question(
            &config,
            QuestionReading {
                question_revision: 1,
                question: Some("Something about the pipeline?"),
                complete: false,
                confidence: 0.3,
                asked_by: None,
                at_ms: 0,
            },
        );
        unsure.observe_segment(AudioSource::Microphone, "Yeah.", 1_000);
        let uncertain = unsure
            .tick(&config, 1_000 + config.answer_settle_ms)
            .expect("settled");

        for pair in [&confident, &capped, &one_word, &uncertain] {
            assert!(
                (pair.confidence - pair.confidence_breakdown.total).abs() < f64::EPSILON,
                "the published total must be the score itself: {pair:?}"
            );
            assert!(
                (sums(pair) - pair.confidence).abs() < 1e-9,
                "the terms must add up to the score: {pair:?}"
            );
        }

        // And each term says what it is for, so a reviewer can tell one kind of
        // doubt from another.
        let breakdown = confident.confidence_breakdown;
        assert!((breakdown.completeness - ConfidenceBreakdown::COMPLETENESS).abs() < f64::EPSILON);
        assert!((breakdown.length - ConfidenceBreakdown::LENGTH).abs() < f64::EPSILON);
        assert!(
            (breakdown.uninterrupted - ConfidenceBreakdown::UNINTERRUPTED).abs() < f64::EPSILON
        );

        // An answer cut off at the cap loses the completeness term and nothing
        // else; a one-word answer loses the length term and nothing else.
        assert!(capped.confidence_breakdown.completeness.abs() < f64::EPSILON);
        assert!(
            (capped.confidence_breakdown.length - ConfidenceBreakdown::LENGTH).abs() < f64::EPSILON
        );
        assert!(one_word.confidence_breakdown.length.abs() < f64::EPSILON);
        assert!(
            (one_word.confidence_breakdown.completeness - ConfidenceBreakdown::COMPLETENESS).abs()
                < f64::EPSILON
        );
        // A half-read question is a reading problem, and shows up as one.
        assert!(uncertain.confidence_breakdown.reading < ConfidenceBreakdown::READING);
    }

    #[test]
    fn an_interruption_costs_exactly_the_term_that_names_it() {
        let config = config();

        let mut clean = Pairing::new();
        let uninterrupted = answered(&mut clean, &config);

        let mut talked_over = Pairing::new();
        talked_over.observe_question(
            &config,
            question(1, "How did you cut the tail latency?", 1_000),
        );
        talked_over.observe_segment(
            AudioSource::Microphone,
            "We replaced the allocator and pooled the request buffers, and p99 fell.",
            2_000,
        );
        talked_over.observe_segment(AudioSource::System, "Sorry — I meant the read path.", 2_500);
        let pair = talked_over
            .tick(&config, 2_500 + config.answer_settle_ms)
            .expect("settled");

        assert!(pair.confidence_breakdown.uninterrupted.abs() < f64::EPSILON);
        assert!(
            (pair.confidence_breakdown.reading - uninterrupted.confidence_breakdown.reading).abs()
                < f64::EPSILON,
            "being talked over says nothing about whether the question was read right"
        );
        assert!((sums(&pair) - pair.confidence).abs() < 1e-9);
    }
}
