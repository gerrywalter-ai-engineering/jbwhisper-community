//! The semantic state of the conversation.
//!
//! Every field here is produced by a model. Nothing in this file guesses:
//! there is no keyword list that decides a sentence is a question, no heuristic
//! that decides a topic is "databases", and no default that fills in
//! `needs_rag` when the model did not say. A reply that does not satisfy the
//! schema is rejected and retried — a fabricated `false` is indistinguishable
//! from a real one by the time it reaches the retrieval planner.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::llm::client::JsonSchema;
use crate::macros::string_enum;

string_enum! {
    /// What the speaker is doing.
    Intent {
        None => "none",
        Statement => "statement",
        Question => "question",
        FollowUp => "follow_up",
        CodingTask => "coding_task",
        ScreenReference => "screen_reference",
        Behavioral => "behavioral",
        SystemDesign => "system_design",
    }
}

string_enum! {
    /// How far along a question is.
    ///
    /// `Forming` is the interesting one: it is what lets retrieval start before
    /// the interviewer has finished the sentence.
    QuestionStatus {
        None => "none",
        Forming => "forming",
        Complete => "complete",
    }
}

string_enum! {
    Complexity {
        Low => "low",
        Medium => "medium",
        High => "high",
    }
}

string_enum! {
    /// How much visual detail is required if the question refers to the screen.
    ScreenFidelity {
        None => "none",
        Low => "low",
        High => "high",
    }
}

string_enum! {
    /// A useful independent line of work for a later bounded orchestrator.
    SpecialistKind {
        Evidence => "evidence",
        SessionMemory => "session_memory",
        Screen => "screen",
        TechnicalReasoning => "technical_reasoning",
    }
}

/// One thing the interviewer actually asked.
///
/// A single turn can hold several. "Walk me through the architecture, then tell
/// me how you'd handle drift, and how you'd keep the reranker off the critical
/// path" is three answers a candidate has to give, and they get one turn to
/// give them.
///
/// Before this existed there was one question slot, and a turn overwrote it as
/// it went: the first two asks were not rejected, they were *replaced*, and the
/// retrieval planner filed them as background for the third. The observed
/// symptom was an interview where only the last thing asked was ever answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskedQuestion {
    /// The ask as a clear sentence, tidied the way `active_question` is.
    pub question: String,
    /// What a useful answer to *this* part must accomplish.
    ///
    /// The field that used to be singular for the whole turn, which is why
    /// parts went unanswered: one goal cannot describe three asks.
    pub answer_goal: String,
    /// Who asked it, when a panel can be told apart.
    ///
    /// Per question rather than per turn, because on a panel the second
    /// question is usually the second person.
    #[serde(deserialize_with = "deserialize_required_option")]
    pub asked_by: Option<String>,
}

/// The most asks one turn may carry.
///
/// Beyond this the model has misread a monologue as an interrogation. The
/// honest fallback is the first few rather than a list of nine, because a
/// candidate given nine goals answers none of them well.
const MAX_ASKS: usize = 4;

/// Below this confidence, a multi-part reading is not trusted.
///
/// Splitting is a semantic judgement, and a model that is unsure whether it
/// heard three questions has probably heard one long one. Falling back to the
/// head is the behaviour that existed before segmentation, so a low-confidence
/// turn is no worse off than it used to be.
const LOW_CONFIDENCE: f64 = 0.35;

/// Above this much shared wording, two goals are the same goal.
///
/// The same threshold `answer::supervisor` uses to tell two *turns* apart, for
/// the same reason: only near-identical text should collapse. Kept separately
/// because the questions are different ones — that compares a new question
/// against one already answered, this compares two asks inside one turn — and
/// a single helper serving both would have to know which it was doing.
const SAME_GOAL_OVERLAP: f64 = 0.8;

/// The model's reading of the conversation right now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "snake_case")]
pub struct InterviewState {
    pub intent: Intent,
    pub question_status: QuestionStatus,
    /// The model's semantic judgement that this is a different interviewer
    /// question from the previous active one supplied in the request.
    pub is_new_question: bool,
    /// Every ask in this turn, in the order they were asked.
    ///
    /// Empty when there is no question. One entry is the ordinary case and is
    /// deliberately kept cheap: an interview where nobody asks two things at
    /// once must behave exactly as it did before this field existed.
    #[serde(default)]
    pub questions: Vec<AskedQuestion>,
    /// The question as the model understands it, which is not necessarily the
    /// transcript verbatim — it may be tidied or completed from context.
    ///
    /// The head of [`Self::questions`], kept as its own field. Not redundancy —
    /// a compatibility seam. The settle check, the vault note, the mirror wire
    /// format and every existing test read a single question, and changing all
    /// of them at once is how a migration of this size goes wrong.
    #[serde(deserialize_with = "deserialize_required_option")]
    pub active_question: Option<String>,
    /// What a useful answer must accomplish, independently of its wording.
    #[serde(deserialize_with = "deserialize_required_option")]
    pub answer_goal: Option<String>,
    /// Explicit requirements or limits stated by the interviewer.
    pub constraints: Vec<String>,
    pub topics: Vec<String>,
    pub needs_rag: bool,
    pub needs_personal_context: bool,
    pub needs_session_memory: bool,
    pub needs_screen: bool,
    pub screen_fidelity: ScreenFidelity,
    pub complexity: Complexity,
    /// Model confidence in this reading, in the inclusive range 0..=1.
    pub confidence: f64,
    /// Suggestions only; the later root orchestrator remains authoritative.
    pub specialist_hints: Vec<SpecialistKind>,
    /// How many distinct interviewers have spoken recently, as the model reads
    /// the conversation.
    ///
    /// Read rather than measured. Diarising the waveform would tell us that two
    /// voices differ; it would not tell us that one of them chairs the panel,
    /// that a question was handed over rather than restarted, or that the
    /// second voice is a colleague who joined to ask about one specific thing.
    /// Those are the distinctions an answer has to get right, and they live in
    /// the words, not the audio.
    ///
    /// One means an ordinary interview. More means a panel, where questions
    /// arrive from several directions and the answer usually has to hold more
    /// context at once.
    pub interviewer_count: u8,
    /// Who is speaking in the most recent interviewer material, as a short
    /// label the model derives from the conversation — a name if one was used,
    /// otherwise a role such as "the recruiter" or "the engineer".
    ///
    /// The transcript arrives on two channels, not from two people: everything
    /// played through the machine is one `interviewer` stream, however many
    /// voices are in the room. Without attribution a question asked by a second
    /// interviewer reads as a continuation of the first one's sentence, and a
    /// question that is read as a continuation is a question nobody answers.
    #[serde(deserialize_with = "deserialize_required_option")]
    pub current_speaker: Option<String>,
}

impl InterviewState {
    /// Whether this state is worth acting on: a question that exists.
    pub fn has_question(&self) -> bool {
        matches!(
            self.question_status,
            QuestionStatus::Forming | QuestionStatus::Complete
        ) && self
            .active_question
            .as_ref()
            .is_some_and(|question| !question.trim().is_empty())
    }

    /// Whether the question has changed enough to be worth re-planning.
    ///
    /// Compares the question and the flags that drive retrieval; a new topic
    /// word or a complexity nudge is not on its own a reason to throw away
    /// in-flight work.
    pub fn materially_differs_from(&self, previous: &Self) -> bool {
        // The whole turn, not just its head. With `active_question` pinned to
        // the first ask, a turn that grows a second and third question leaves
        // the head untouched — and comparing only the head would call that
        // "unchanged" and answer against a view of the turn that is two
        // questions out of date.
        self.questions != previous.questions
            || self.active_question != previous.active_question
            || self.intent != previous.intent
            || self.question_status != previous.question_status
            || self.needs_rag != previous.needs_rag
            || self.needs_personal_context != previous.needs_personal_context
            || self.needs_session_memory != previous.needs_session_memory
            || self.needs_screen != previous.needs_screen
    }

    /// Validate constraints that serde itself does not enforce.
    pub fn validate(&self) -> Result<(), String> {
        if self.is_new_question && !self.has_question() {
            return Err("is_new_question can only be true for an actionable question".into());
        }
        // The head must agree with the list it heads. `normalize` establishes
        // that; this is what stops a later edit quietly breaking it.
        //
        // Deliberately not asserting that an actionable question *has* a list:
        // that is something `normalize` fills in, and requiring it here would
        // make validation depend on normalisation having already run. A state
        // with no list degrades to the single-question rendering, which is
        // exactly the behaviour that existed before asks did.
        if let Some(first) = self.questions.first() {
            if self.active_question.as_deref() != Some(first.question.as_str()) {
                return Err("active_question must be the first of questions".into());
            }
        }
        if self.questions.len() > MAX_ASKS {
            return Err("a turn may not carry more than four asks".into());
        }
        if !(0.0..=1.0).contains(&self.confidence) || !self.confidence.is_finite() {
            return Err("confidence must be finite and between 0 and 1".into());
        }
        if self.specialist_hints.len() > 3 {
            return Err("specialist_hints must contain at most three entries".into());
        }
        // Zero would mean nobody has asked anything, which is not a reading of
        // an interview; the ceiling is a panel, not a conference.
        if !(1..=8).contains(&self.interviewer_count) {
            return Err("interviewer_count must be between 1 and 8".into());
        }
        if self.needs_screen && self.screen_fidelity == ScreenFidelity::None {
            return Err("screen_fidelity must be low or high when needs_screen is true".into());
        }
        if !self.needs_screen && self.screen_fidelity != ScreenFidelity::None {
            return Err("screen_fidelity must be none when needs_screen is false".into());
        }
        Ok(())
    }

    /// Every ask in this turn. One entry in the ordinary case.
    pub fn asks(&self) -> &[AskedQuestion] {
        &self.questions
    }

    /// Whether this turn asked for more than one thing.
    pub fn is_multi_question(&self) -> bool {
        self.questions.len() > 1
    }

    /// Apply application-owned resource bounds without inventing semantics.
    pub fn normalize(&mut self) {
        self.normalize_questions();

        let mut unique = Vec::with_capacity(self.specialist_hints.len().min(3));
        for hint in self.specialist_hints.drain(..) {
            if !unique.contains(&hint) {
                unique.push(hint);
            }
            if unique.len() == 3 {
                break;
            }
        }
        self.specialist_hints = unique;
    }

    /// Reconcile the asks with the head, and apply the bounds.
    ///
    /// The order matters. Dropping empties first means the cap counts real
    /// asks; collapsing before the cap means three phrasings of one question do
    /// not consume the budget three genuine ones needed.
    ///
    /// Nothing here invents an ask. The only thing it synthesises is the
    /// single-entry list for a model that reported a question the old way, so
    /// that every reader downstream can rely on `questions` rather than having
    /// to handle both shapes.
    fn normalize_questions(&mut self) {
        // A turn with no question carries no asks, whatever the model attached.
        if !matches!(
            self.question_status,
            QuestionStatus::Forming | QuestionStatus::Complete
        ) {
            self.questions.clear();
            return;
        }

        for ask in &mut self.questions {
            ask.question = ask.question.trim().to_owned();
            ask.answer_goal = ask.answer_goal.trim().to_owned();
        }
        self.questions.retain(|ask| !ask.question.is_empty());

        // Two asks that want the same thing are one ask worded twice — a
        // restatement, or a speaker correcting themselves mid-breath. Answering
        // both spends the reader's turn saying the same thing twice.
        let mut kept: Vec<AskedQuestion> = Vec::with_capacity(self.questions.len());
        for ask in self.questions.drain(..) {
            let duplicate = kept.iter().any(|earlier| {
                !asks_something_different(&earlier.question, &ask.question)
                    || (!earlier.answer_goal.is_empty()
                        && !ask.answer_goal.is_empty()
                        && !asks_something_different(&earlier.answer_goal, &ask.answer_goal))
            });
            if !duplicate {
                kept.push(ask);
            }
        }
        self.questions = kept;
        self.questions.truncate(MAX_ASKS);

        // A model unsure of what it heard does not get to split the turn.
        if self.confidence < LOW_CONFIDENCE {
            self.questions.truncate(1);
        }

        if let Some(first) = self.questions.first() {
            // The seam: the head is the first ask, always.
            self.active_question = Some(first.question.clone());
            if self
                .answer_goal
                .as_ref()
                .is_none_or(|goal| goal.trim().is_empty())
                && !first.answer_goal.is_empty()
            {
                self.answer_goal = Some(first.answer_goal.clone());
            }
        } else {
            // A reading in the old shape — a question and no list. Give it a
            // list of one so nothing downstream has to know both shapes.
            let question = self
                .active_question
                .as_deref()
                .map(str::trim)
                .filter(|question| !question.is_empty())
                .map(str::to_owned);
            if let Some(question) = question {
                let answer_goal = self
                    .answer_goal
                    .clone()
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                self.active_question = Some(question.clone());
                self.questions.push(AskedQuestion {
                    question,
                    answer_goal,
                    asked_by: self.current_speaker.clone(),
                });
            }
        }
    }
}

/// Do two pieces of interviewer text want different things?
///
/// Word overlap against the shorter side, so an ask that merely gained a clause
/// is not counted as a second ask. Deliberately blunt: this only has to catch
/// the near-identical, and treating two genuinely different questions as one is
/// the failure that costs a candidate an answer.
fn asks_something_different(left: &str, right: &str) -> bool {
    let words = |text: &str| -> std::collections::HashSet<String> {
        text.split(|character: char| !character.is_alphanumeric())
            .filter(|part| !part.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let left = words(left);
    let right = words(right);
    if left.is_empty() || right.is_empty() {
        return !(left.is_empty() && right.is_empty());
    }
    let shared = left.intersection(&right).count();
    let shorter = left.len().min(right.len());
    (shared as f64 / shorter as f64) < SAME_GOAL_OVERLAP
}

fn deserialize_required_option<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

/// A state, with everything needed to tell whether it is still current.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionedState {
    /// Monotonic. The UI and the phases above ignore anything older than what
    /// they have already seen.
    pub version: u64,
    /// Raw transcript revision captured before the model call.
    pub transcript_revision: u64,
    /// Changes only when a materially different interviewer question lands.
    pub question_revision: u64,
    #[serde(flatten)]
    pub state: InterviewState,
    pub provider: String,
    pub model: String,
    pub latency_ms: u64,
    pub used_fallback: bool,
    /// The transcript this reading was made from, for the diagnostics panel.
    pub context: String,
}

/// Public name for the expanded understanding contract. `VersionedState`
/// remains available so current Rust and UI consumers keep compiling.
pub type UnderstandingSnapshot = VersionedState;

/// The JSON schema the model must satisfy.
///
/// Strict mode requires every property to be listed in `required` and
/// `additionalProperties` to be false, so an optional field is expressed as a
/// nullable type rather than an absent one.
pub fn schema() -> JsonSchema {
    JsonSchema {
        name: "interview_state".to_owned(),
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": [
                "intent",
                "question_status",
                "is_new_question",
                "questions",
                "active_question",
                "answer_goal",
                "constraints",
                "topics",
                "needs_rag",
                "needs_personal_context",
                "needs_session_memory",
                "needs_screen",
                "screen_fidelity",
                "complexity",
                "confidence",
                "specialist_hints",
                "interviewer_count",
                "current_speaker"
            ],
            "properties": {
                "intent": {
                    "type": "string",
                    "enum": string_values(Intent::ALL.iter().map(|value| value.as_str())),
                    "description": "What the most recent speaker is doing."
                },
                "question_status": {
                    "type": "string",
                    "enum": string_values(QuestionStatus::ALL.iter().map(|value| value.as_str())),
                    "description": "`forming` when a question is under way but not finished, `complete` when it is."
                },
                "is_new_question": {
                    "type": "boolean",
                    "description": "True only when the actionable interviewer question is semantically different from the previous active question supplied in the request."
                },
                "questions": {
                    "type": "array",
                    "description": "Every distinct thing the interviewer asked in this turn, in the order asked. Empty when there is no question. One entry is the normal case; use more only when answering one well would leave another unanswered.",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["question", "answer_goal", "asked_by"],
                        "properties": {
                            "question": {
                                "type": "string",
                                "description": "This ask, written as a sentence that stands on its own. Not necessarily the transcript verbatim: complete it from the earlier conversation when the wording alone would be meaningless, and carry the shared scenario into the ask that needs it."
                            },
                            "answer_goal": {
                                "type": "string",
                                "description": "What a useful answer to this particular ask must accomplish."
                            },
                            "asked_by": {
                                "type": ["string", "null"],
                                "description": "Who asked this one, when a panel can be told apart. Null when they cannot."
                            }
                        }
                    }
                },
                "active_question": {
                    "type": ["string", "null"],
                    "description": "The first entry of `questions`, repeated. Null when there is no question."
                },
                "answer_goal": {
                    "type": ["string", "null"],
                    "description": "What a useful answer must accomplish. Null when there is no question or task."
                },
                "constraints": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Requirements or limits explicitly stated by the interviewer."
                },
                "topics": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Short topic labels, e.g. 'GPU memory', 'retry semantics'. Empty when there is nothing specific."
                },
                "needs_rag": {
                    "type": "boolean",
                    "description": "Whether answering well requires searching the candidate's own notes."
                },
                "needs_personal_context": {
                    "type": "boolean",
                    "description": "Whether the answer must describe the candidate's own experience rather than general knowledge."
                },
                "needs_session_memory": {
                    "type": "boolean",
                    "description": "Whether the answer depends on something said earlier in this interview."
                },
                "needs_screen": {
                    "type": "boolean",
                    "description": "Whether the speaker is referring to something visible on screen."
                },
                "screen_fidelity": {
                    "type": "string",
                    "enum": string_values(ScreenFidelity::ALL.iter().map(|value| value.as_str())),
                    "description": "`none` without screen context, `low` for coarse relevance, `high` for exact code, text, diagrams, or UI details."
                },
                "complexity": {
                    "type": "string",
                    "enum": string_values(Complexity::ALL.iter().map(|value| value.as_str())),
                    "description": "How much reasoning a good answer needs."
                },
                "confidence": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 1,
                    "description": "Confidence in the complete reading, from 0 to 1."
                },
                "specialist_hints": {
                    "type": "array",
                    "maxItems": 3,
                    "items": {
                        "type": "string",
                        "enum": string_values(SpecialistKind::ALL.iter().map(|value| value.as_str()))
                    },
                    "description": "Up to three independent specialist capabilities that could help later orchestration."
                },
                "interviewer_count": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 8,
                    "description": "How many distinct interviewers have spoken so far, judged from the conversation: names, hand-offs, and who asks what. 1 for an ordinary one-to-one interview. Do not count the candidate."
                },
                "current_speaker": {
                    "type": ["string", "null"],
                    "maxLength": 60,
                    "description": "A short label for whoever spoke the most recent interviewer material: a name if one has been used, otherwise a role such as 'the recruiter' or 'the engineer'. Null when it cannot be told apart."
                }
            }
        }),
    }
}

fn string_values<'a>(values: impl Iterator<Item = &'a str>) -> Value {
    Value::Array(values.map(|value| json!(value)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(question: &str, goal: &str) -> AskedQuestion {
        AskedQuestion {
            question: question.to_owned(),
            answer_goal: goal.to_owned(),
            asked_by: None,
        }
    }

    /// A turn carrying the given asks, otherwise ordinary.
    fn turn(asks: Vec<AskedQuestion>) -> InterviewState {
        let mut state = state();
        state.questions = asks;
        state
    }

    #[test]
    fn a_reading_in_the_old_shape_still_produces_one_ask() {
        // A model that answered with a question and no list. Every reader
        // downstream relies on `questions`, so the list is synthesised rather
        // than left empty for them to special-case.
        let mut only_a_question = state();
        only_a_question.questions.clear();
        only_a_question.normalize();

        assert_eq!(only_a_question.questions.len(), 1);
        assert_eq!(
            only_a_question.questions[0].question,
            "How did you diagnose the slowdown?"
        );
        assert_eq!(
            only_a_question.questions[0].answer_goal,
            "Explain the candidate's diagnostic approach."
        );
        assert!(only_a_question.validate().is_ok());
    }

    #[test]
    fn the_head_is_the_first_ask() {
        // The compatibility seam. Everything that still reads a single
        // question reads the first thing asked, not the last — which is the
        // one the old code kept, and the reason the rest went missing.
        let mut three = turn(vec![
            ask("Walk me through the architecture.", "Describe the system."),
            ask(
                "How would you handle embedding drift?",
                "Explain migration.",
            ),
            ask(
                "How do you keep the reranker fast?",
                "Explain latency work.",
            ),
        ]);
        three.normalize();

        assert_eq!(
            three.active_question.as_deref(),
            Some("Walk me through the architecture.")
        );
        assert_eq!(three.questions.len(), 3);
        assert!(three.is_multi_question());
        assert!(three.validate().is_ok());
    }

    #[test]
    fn a_question_asked_twice_is_one_ask() {
        // A speaker restating themselves mid-breath. Answering both spends the
        // reader's turn saying the same thing twice.
        let mut restated = turn(vec![
            ask("What went wrong there?", "Explain the failure."),
            ask("What went wrong there really?", "Explain the failure."),
        ]);
        restated.normalize();

        assert_eq!(restated.questions.len(), 1);
        assert!(!restated.is_multi_question());
    }

    #[test]
    fn two_asks_that_want_different_things_both_survive() {
        // The case the collapse must not eat. These share almost no wording and
        // the second can be answered "no" while the first takes three minutes.
        let mut two = turn(vec![
            ask("What is your experience with Kafka?", "Describe the work."),
            ask(
                "Have you run it in production?",
                "Say whether they operated it.",
            ),
        ]);
        two.normalize();

        assert_eq!(two.questions.len(), 2);
    }

    #[test]
    fn a_turn_may_not_carry_more_asks_than_a_candidate_can_answer() {
        let mut monologue = turn(vec![
            ask("First distinct thing about storage?", "One."),
            ask("Second unrelated matter on networking?", "Two."),
            ask("Third separate topic covering deployment?", "Three."),
            ask("Fourth different area concerning testing?", "Four."),
            ask("Fifth other subject regarding hiring?", "Five."),
            ask("Sixth further point about budgets?", "Six."),
        ]);
        monologue.normalize();

        assert_eq!(monologue.questions.len(), MAX_ASKS);
        assert!(monologue.validate().is_ok());
    }

    #[test]
    fn a_model_unsure_what_it_heard_does_not_get_to_split_the_turn() {
        // Splitting is a judgement. Low confidence falls back to the head,
        // which is the behaviour that existed before segmentation — so an
        // uncertain turn is never worse off than it used to be.
        let mut unsure = turn(vec![
            ask("Walk me through the architecture.", "Describe the system."),
            ask(
                "How would you handle embedding drift?",
                "Explain migration.",
            ),
        ]);
        unsure.confidence = LOW_CONFIDENCE - 0.01;
        unsure.normalize();

        assert_eq!(unsure.questions.len(), 1);
        assert_eq!(
            unsure.active_question.as_deref(),
            Some("Walk me through the architecture.")
        );
    }

    #[test]
    fn a_turn_with_no_question_carries_no_asks() {
        // Whatever the model attached. A remark is not an ask, and leaving one
        // on a statement would have the supervisor answering small talk.
        let mut remark = turn(vec![ask("Nice to meet you.", "Nothing.")]);
        remark.question_status = QuestionStatus::None;
        remark.intent = Intent::Statement;
        remark.is_new_question = false;
        remark.active_question = None;
        remark.normalize();

        assert!(remark.questions.is_empty());
        assert!(remark.validate().is_ok());
    }

    #[test]
    fn an_empty_or_blank_ask_is_dropped_rather_than_carried() {
        let mut ragged = turn(vec![
            ask("   ", "nothing"),
            ask("  How do you test this?  ", "  Explain testing.  "),
        ]);
        ragged.normalize();

        assert_eq!(ragged.questions.len(), 1);
        assert_eq!(ragged.questions[0].question, "How do you test this?");
        assert_eq!(ragged.questions[0].answer_goal, "Explain testing.");
    }

    #[test]
    fn a_single_question_turn_is_left_exactly_as_it_was() {
        // The overwhelming majority of turns. If they change at all, the change
        // is a regression, so this compares the whole state rather than the
        // parts this feature happens to touch.
        let mut before = state();
        before.questions.clear();
        before.normalize();

        let mut after = before.clone();
        after.normalize();

        assert_eq!(before, after, "normalising twice must be a no-op");
        assert!(!after.is_multi_question());
    }

    #[test]
    fn the_head_disagreeing_with_its_list_is_refused() {
        // The corruption `normalize` exists to prevent, asserted so a later
        // edit that skips normalisation fails loudly rather than answering the
        // wrong question.
        let mut corrupted = turn(vec![ask("What did you measure?", "Explain.")]);
        corrupted.active_question = Some("Something else entirely.".into());

        assert!(corrupted.validate().is_err());
    }

    fn state() -> InterviewState {
        InterviewState {
            questions: Vec::new(),
            intent: Intent::Question,
            question_status: QuestionStatus::Complete,
            is_new_question: true,
            active_question: Some("How did you diagnose the slowdown?".into()),
            answer_goal: Some("Explain the candidate's diagnostic approach.".into()),
            constraints: Vec::new(),
            topics: vec!["performance".into()],
            needs_rag: true,
            needs_personal_context: true,
            needs_session_memory: false,
            needs_screen: false,
            screen_fidelity: ScreenFidelity::None,
            complexity: Complexity::Medium,
            confidence: 0.9,
            specialist_hints: vec![SpecialistKind::Evidence],
            interviewer_count: 1,
            current_speaker: None,
        }
    }

    #[test]
    fn the_schema_lists_every_field_as_required() {
        let schema = schema();
        let required = schema.schema["required"]
            .as_array()
            .expect("required list")
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();

        for field in [
            "intent",
            "question_status",
            "is_new_question",
            "active_question",
            "answer_goal",
            "constraints",
            "topics",
            "needs_rag",
            "needs_personal_context",
            "needs_session_memory",
            "needs_screen",
            "screen_fidelity",
            "complexity",
            "confidence",
            "specialist_hints",
        ] {
            assert!(required.contains(&field), "{field} must be required");
        }
        assert_eq!(schema.schema["additionalProperties"], false);
    }

    #[test]
    fn the_optional_question_is_nullable_rather_than_absent() {
        // Strict mode has no notion of an omitted property.
        let schema = schema();
        let kinds = schema.schema["properties"]["active_question"]["type"]
            .as_array()
            .expect("nullable type");
        assert!(kinds.iter().any(|kind| kind == "string"));
        assert!(kinds.iter().any(|kind| kind == "null"));
    }

    #[test]
    fn the_schema_enumerates_exactly_the_values_the_code_accepts() {
        let schema = schema();
        let intents = schema.schema["properties"]["intent"]["enum"]
            .as_array()
            .expect("enum");
        assert_eq!(intents.len(), Intent::ALL.len());
        for intent in Intent::ALL {
            assert!(intents.iter().any(|value| value == intent.as_str()));
        }
    }

    #[test]
    fn a_state_round_trips_through_json() {
        let json = serde_json::to_string(&state()).expect("serialises");
        let parsed: InterviewState = serde_json::from_str(&json).expect("deserialises");
        assert_eq!(parsed, state());
    }

    #[test]
    fn a_reply_missing_a_field_is_rejected_rather_than_defaulted() {
        // The whole point: no `needs_rag: false` gets invented.
        let partial = r#"{
            "intent": "question",
            "question_status": "complete",
            "active_question": "why?",
            "answer_goal": "Explain why.",
            "constraints": [],
            "topics": [],
            "needs_personal_context": false,
            "needs_session_memory": false,
            "needs_screen": false,
            "screen_fidelity": "none",
            "complexity": "low",
            "confidence": 0.8,
            "specialist_hints": []
        }"#;
        assert!(serde_json::from_str::<InterviewState>(partial).is_err());
    }

    #[test]
    fn an_unknown_enum_value_is_rejected() {
        let bad = r#"{
            "intent": "vibes",
            "question_status": "complete",
            "active_question": null,
            "answer_goal": null,
            "constraints": [],
            "topics": [],
            "needs_rag": false,
            "needs_personal_context": false,
            "needs_session_memory": false,
            "needs_screen": false,
            "screen_fidelity": "none",
            "complexity": "low",
            "confidence": 0.8,
            "specialist_hints": []
        }"#;
        assert!(serde_json::from_str::<InterviewState>(bad).is_err());
    }

    #[test]
    fn a_question_needs_both_a_status_and_some_text() {
        assert!(state().has_question());

        let mut blank = state();
        blank.active_question = Some("   ".into());
        assert!(!blank.has_question(), "whitespace is not a question");

        let mut none = state();
        none.question_status = QuestionStatus::None;
        assert!(!none.has_question());
    }

    #[test]
    fn a_forming_question_counts_so_retrieval_can_start_early() {
        let mut forming = state();
        forming.question_status = QuestionStatus::Forming;
        forming.active_question = Some("How did you diagnose".into());
        assert!(forming.has_question());
    }

    #[test]
    fn rewording_the_question_is_a_material_change() {
        let mut next = state();
        next.active_question = Some("How did you find the slowdown?".into());
        assert!(next.materially_differs_from(&state()));
    }

    #[test]
    fn a_new_topic_label_alone_is_not_worth_cancelling_work_for() {
        let mut next = state();
        next.topics.push("latency".into());
        next.complexity = Complexity::High;
        assert!(
            !next.materially_differs_from(&state()),
            "topics and complexity do not change what must be retrieved"
        );
    }

    #[test]
    fn flipping_a_retrieval_flag_is_a_material_change() {
        let mut next = state();
        next.needs_screen = true;
        assert!(next.materially_differs_from(&state()));
    }

    #[test]
    fn extra_fields_are_rejected() {
        let mut value = serde_json::to_value(state()).expect("serialises");
        value["invented"] = json!(true);
        assert!(serde_json::from_value::<InterviewState>(value).is_err());
    }

    #[test]
    fn every_expanded_field_is_required() {
        for field in [
            "is_new_question",
            "answer_goal",
            "constraints",
            "screen_fidelity",
            "confidence",
            "specialist_hints",
        ] {
            let mut value = serde_json::to_value(state()).expect("serialises");
            value.as_object_mut().expect("state object").remove(field);
            assert!(
                serde_json::from_value::<InterviewState>(value).is_err(),
                "missing {field} must be rejected"
            );
        }
    }

    #[test]
    fn an_interview_always_has_at_least_one_interviewer() {
        // Zero is not a reading of an interview, it is a reading that failed.
        // Letting it through would tell the orchestrator that nobody asked.
        let mut none = state();
        none.interviewer_count = 0;
        assert!(none.validate().is_err());

        let mut panel = state();
        panel.interviewer_count = 3;
        assert!(panel.validate().is_ok());

        let mut conference = state();
        conference.interviewer_count = 9;
        assert!(conference.validate().is_err());
    }

    #[test]
    fn bounded_fields_are_validated() {
        let mut invalid = state();
        invalid.confidence = 1.1;
        assert!(invalid.validate().is_err());

        let mut too_many = state();
        too_many.specialist_hints = vec![
            SpecialistKind::Evidence,
            SpecialistKind::SessionMemory,
            SpecialistKind::Screen,
            SpecialistKind::TechnicalReasoning,
        ];
        assert!(too_many.validate().is_err());

        too_many.normalize();
        assert!(too_many.validate().is_ok());
        assert_eq!(too_many.specialist_hints.len(), 3);
    }

    #[test]
    fn missing_or_invalid_new_question_signal_is_rejected() {
        let mut missing = serde_json::to_value(state()).expect("serialises");
        missing
            .as_object_mut()
            .expect("state object")
            .remove("is_new_question");
        assert!(serde_json::from_value::<InterviewState>(missing).is_err());

        let mut wrong_type = serde_json::to_value(state()).expect("serialises");
        wrong_type["is_new_question"] = json!("yes");
        assert!(serde_json::from_value::<InterviewState>(wrong_type).is_err());

        let mut no_question = state();
        no_question.intent = Intent::Statement;
        no_question.question_status = QuestionStatus::None;
        no_question.active_question = None;
        no_question.answer_goal = None;
        assert!(no_question.validate().is_err());
        no_question.is_new_question = false;
        assert!(no_question.validate().is_ok());
    }
}
