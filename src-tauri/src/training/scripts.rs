//! The material the application asks the candidate to say.
//!
//! Design decision D7 and specification §16. Five passages to read aloud and
//! two paragraphs to explain in their own words, fixed and shipped, because a
//! calibration is a *measurement* and a measurement needs the same stimulus
//! every time: if the passage changed between two sessions, the difference in
//! pace between them would say as much about the text as about the person.
//!
//! This is the one place standing rule 11 allows fixed text. A reading passage
//! is stimulus material — nobody is being asked what they know, they are being
//! asked to speak — and the same is true of a paragraph handed over to be
//! reworded. A question put to the candidate *as an interview question* is not
//! allowed to be canned, and none of these is one.
//!
//! **None of this is ever evidence.** The words in a reading passage are this
//! application's, not the candidate's, and the subject of a paraphrase was
//! chosen for them; [`crate::training::kinds::evidence_eligible`] refuses both
//! kinds before the vault path is reachable. They teach delivery, and delivery
//! is all they teach.
//!
//! ## Where the text comes from
//!
//! §16.1–§16.3 (neutral, technical, trade-off), §16.4 (the paraphrase prompt)
//! and §16.5 (the experience prompt) are copied from the specification word for
//! word, including its American spelling, because a specification that quotes
//! shipped text and shipped text that quotes a specification have to agree.
//! §4.1 asks for five reading passages, so the experience-style and leadership
//! passages are written here in the same register: short sentences and long
//! ones, a number, an abbreviation, trade-off language and a natural
//! transition, which is what §4.5 says the reading material has to contain for
//! the measurement to be worth anything.
//!
//! One deliberate departure from §16.5. The specification says the answer to
//! the experience prompt "may become evidence after review"; design decision D2
//! and acceptance criterion 3 say a paraphrase capture never can, and the
//! phases document is the contract. So the story somebody tells here teaches
//! how they tell it and nothing else — if they want it in the vault, they
//! answer it again in a training session, where the question came from a model
//! and the capture is an interview answer.

use serde::{Deserialize, Serialize};

use crate::macros::string_enum;

string_enum! {
    /// Which calibration a script belongs to.
    ///
    /// The two differ in what the candidate is asked to do with the text, and
    /// therefore in what can be measured from it: a reading can be compared
    /// word for word with its source, and a paraphrase can only be compared
    /// with it as an idea.
    CalibrationKind {
        /// Read the passage aloud. Specification §4.5.
        Reading => "reading",
        /// Read it silently, then explain the same thing in your own words.
        /// Specification §4.6.
        Paraphrase => "paraphrase",
    }
}

impl CalibrationKind {
    /// The training mode that runs this set.
    pub const fn mode(self) -> crate::training::session::TrainingMode {
        match self {
            Self::Reading => crate::training::session::TrainingMode::ReadingCalibration,
            Self::Paraphrase => crate::training::session::TrainingMode::ParaphraseCalibration,
        }
    }
}

/// One thing the candidate is asked to say, and what it is for.
///
/// `words` and `target_seconds` are on the script rather than derived by the
/// renderer because the comparison uses them too — the compression of a
/// paraphrase is measured against `words`, and a reading that took four times
/// `target_seconds` is a reading with something in it worth looking at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalibrationScript {
    /// Stable across builds: a stored result refers to it.
    pub id: String,
    pub kind: CalibrationKind,
    pub title: String,
    /// What is put in front of the candidate: the passage to read, or the
    /// paragraph to explain.
    pub text: String,
    /// What to do with it. `None` when the text says so itself.
    pub instruction: Option<String>,
    /// Words in [`Self::text`], counted the way everything else in training
    /// counts words.
    pub words: usize,
    /// Roughly how long this step should take, at an unhurried speaking pace.
    /// A budget for the panel, never a limit: nothing stops a slow reader.
    pub target_seconds: u32,
}

impl CalibrationScript {
    /// The line the pairing machine is armed with.
    ///
    /// The text itself rather than the instruction, for two reasons. Every
    /// reading passage carries the same instruction, and the pairing machine
    /// refuses a second pair for a question it has already captured — so
    /// arming with the instruction would silently drop passages two through
    /// five. And as a voice example the pairing reads correctly: this is the
    /// formal wording that was put in front of them, and that is how they said
    /// it.
    pub fn prompt(&self) -> &str {
        &self.text
    }

    /// The vault-style label this script's subject falls under.
    ///
    /// Only ever used to pick which shelf a voice example sits on —
    /// [`crate::voice::category_from_label`] reads it — because a calibration
    /// never reaches the vault and so never needs a folder. Known here rather
    /// than asked of a model: we wrote the passage, so we know what it is
    /// about, and a model call to rediscover that would be a call spent on
    /// nothing.
    pub fn category(&self) -> &'static str {
        match self.id.as_str() {
            "read_technical" => "Technical",
            "read_tradeoff" => "Trade-offs",
            "read_experience" | "para_experience" => "Experience",
            "read_leadership" => "Leadership",
            "para_cache" => "System Design",
            // The neutral passage, and anything added without an opinion.
            _ => "General",
        }
    }
}

/// Specification §4.1, verbatim. The same instruction on every passage, because
/// the thing being measured is an ordinary speaking voice and the surest way to
/// lose it is to let somebody think they are auditioning.
const READ_ALOUD: &str = "Read this aloud in your normal professional speaking voice. Do not try \
                          to sound like a presenter. Speak as if you were explaining it to an \
                          interviewer.";

/// Specification §16.1.
const NEUTRAL: &str = "A reliable system is not only one that works under normal conditions. It \
                       should also fail predictably, expose useful signals, and recover without \
                       creating a second problem. In production I usually want to understand the \
                       failure modes first, because that affects architecture, observability, and \
                       testing from the beginning.";

/// Specification §16.2.
const TECHNICAL: &str = "For an event-driven service I would separate delivery guarantees from \
                         business idempotency. A broker can retry a message, but the receiving \
                         service still needs a safe way to recognize duplicate work. The exact \
                         design depends on the consistency requirement, throughput, and what \
                         failure the business can tolerate.";

/// Specification §16.3.
const TRADEOFF: &str = "I would not choose a technology only because it can scale further. I \
                        would first look at the actual workload, operating model, failure modes, \
                        and team experience. A simpler system that comfortably meets the \
                        requirement is often the better production decision.";

/// Specification §4.1 asks for an experience-style paragraph and §16 ships
/// none, so this is written to the same brief: numbers, an abbreviation, a
/// trade-off, and a sentence long enough to need breath in the middle of it.
const EXPERIENCE: &str = "The incident started with a slow queue. Latency on the reporting API \
                          had climbed from 90 ms to about four seconds over two days, and the \
                          dashboards only showed the last hour, so nobody had noticed the trend. \
                          We traced it to an index that had stopped being used after a schema \
                          change. Adding it back fixed the symptom in minutes, but the more \
                          useful outcome was the alert we added afterwards, which watches the \
                          trend rather than the current value.";

/// The fifth passage §4.1 asks for. Deliberately about how a decision is made
/// rather than about managing people: the register is what is being measured,
/// and a passage somebody disagrees with is a passage they read badly.
const LEADERSHIP: &str = "Good technical leadership is mostly about making decisions reviewable. \
                          When I disagree with a design, I try to say what would change my mind, \
                          because a decision nobody can argue with is a decision nobody has \
                          really checked. On a team of eight that meant writing the trade-off \
                          down in two or three sentences before we started, not afterwards. It \
                          also meant being clear about which calls were mine to make and which \
                          were not.";

/// Specification §16.4, the paragraph and the ask.
const PARAPHRASE_SOURCE: &str = "A distributed cache can reduce database load and improve \
                                 response time, but it also introduces invalidation, \
                                 consistency, and operational complexity.";
const PARAPHRASE_ASK: &str = "Explain this in your own words as if an interviewer had asked \
                              whether you would add Redis to a production system.";

/// Specification §16.5.
const EXPERIENCE_PROMPT: &str = "Tell me about a production problem you had to investigate. \
                                 Explain what you saw first, how you narrowed it down, what you \
                                 changed, and what you learned from it.";

/// What to do with §16.5's prompt. The specification shows the prompt and says
/// what the candidate should do with it in prose; this is that sentence, so the
/// panel has one to render.
const EXPERIENCE_ASK: &str = "Answer this out loud with your own experience, in your own words.";

/// The one interview question this application ships.
///
/// Specification §16.5, verbatim, and the single exception to standing rule 11
/// in the whole training path. Every other question put to a candidate as an
/// interview question comes from a model, every time; this one is written down,
/// and here is why that is allowed:
///
/// * The specification mandates it as training material — §16 ships it beside
///   the passages, and §13 phase B puts "answer 3 simple professional
///   questions" straight after them.
/// * It is used **only when the experience category has no coverage at all**,
///   which is the session before any question has ever been asked. From the
///   second question onwards there is a coverage record to write against, and
///   [`crate::training::questions`] takes over.
/// * It is not a category-training question and does not pretend to be. It asks
///   for one thing — something that actually happened to this person — which is
///   the one question that needs no knowledge of them to be worth asking.
///
/// Unlike the calibration material around it, **this is an interview capture**:
/// [`crate::training::kinds::CaptureKind::Interview`], evidence-eligible after
/// review, because the answer is the candidate's own history rather than their
/// delivery of ours. That is the phases document's own ruling, and it is why
/// the answer to this belongs to guided training rather than to the calibration
/// driver even though the wording sits in this file with the rest of the
/// shipped text.
pub fn onboarding_question() -> &'static str {
    EXPERIENCE_PROMPT
}

/// Every script of one kind, in the order they are put to the candidate.
///
/// The reading set opens neutral and ends on the two that ask for a register
/// rather than a subject, which is §4.1's recommended order: the first passage
/// is the one somebody is still finding their voice on, and it should be the
/// one that matters least.
pub fn scripts(kind: CalibrationKind) -> Vec<CalibrationScript> {
    match kind {
        CalibrationKind::Reading => vec![
            reading("read_neutral", "Reliability", NEUTRAL),
            reading("read_technical", "Delivery and idempotency", TECHNICAL),
            reading("read_tradeoff", "Choosing a technology", TRADEOFF),
            reading("read_experience", "A production incident", EXPERIENCE),
            reading("read_leadership", "Leading a decision", LEADERSHIP),
        ],
        CalibrationKind::Paraphrase => vec![
            paraphrase(
                "para_cache",
                "A distributed cache",
                PARAPHRASE_SOURCE,
                PARAPHRASE_ASK,
                60,
            ),
            paraphrase(
                "para_experience",
                "A problem you investigated",
                EXPERIENCE_PROMPT,
                EXPERIENCE_ASK,
                120,
            ),
        ],
    }
}

/// Every script of every kind, for the panel that lists what a calibration
/// involves before somebody starts one.
pub fn all() -> Vec<CalibrationScript> {
    let mut every = scripts(CalibrationKind::Reading);
    every.extend(scripts(CalibrationKind::Paraphrase));
    every
}

/// One script by its identifier, for a stored result being read back.
pub fn find(id: &str) -> Option<CalibrationScript> {
    all().into_iter().find(|script| script.id == id)
}

/// A passage to read aloud.
///
/// `target_seconds` is the word count at 140 words a minute — an unhurried
/// professional reading pace — rounded up, rather than a number typed in beside
/// each passage where it would drift the moment somebody fixed a typo.
fn reading(id: &str, title: &str, text: &str) -> CalibrationScript {
    let words = word_count(text);
    CalibrationScript {
        id: id.to_owned(),
        kind: CalibrationKind::Reading,
        title: title.to_owned(),
        text: text.to_owned(),
        instruction: Some(READ_ALOUD.to_owned()),
        words,
        target_seconds: seconds_at(words, 140),
    }
}

/// A paragraph to explain in the candidate's own words.
///
/// `target_seconds` is given rather than derived: the budget is for the answer,
/// and the whole point of the exercise is that nobody knows how long that will
/// be until they have said it.
fn paraphrase(
    id: &str,
    title: &str,
    text: &str,
    instruction: &str,
    target_seconds: u32,
) -> CalibrationScript {
    CalibrationScript {
        id: id.to_owned(),
        kind: CalibrationKind::Paraphrase,
        title: title.to_owned(),
        text: text.to_owned(),
        instruction: Some(instruction.to_owned()),
        words: word_count(text),
        target_seconds,
    }
}

fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

/// How long `words` takes at `wpm`, rounded up to the second.
fn seconds_at(words: usize, wpm: u32) -> u32 {
    let words = u32::try_from(words).unwrap_or(u32::MAX);
    words.saturating_mul(60).div_ceil(wpm.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_specifications_own_passages_are_shipped_word_for_word() {
        // §16.1–§16.5. Checked on the opening and closing clause of each rather
        // than on the whole string, so this test fails when somebody improves
        // the text and not when somebody reflows the source file.
        assert!(NEUTRAL.starts_with("A reliable system is not only one that works"));
        assert!(NEUTRAL.ends_with("testing from the beginning."));
        assert!(TECHNICAL.starts_with("For an event-driven service I would separate"));
        assert!(
            TECHNICAL.contains("recognize duplicate work"),
            "the specification's spelling is the shipped spelling"
        );
        assert!(TRADEOFF.starts_with("I would not choose a technology only because"));
        assert!(TRADEOFF.ends_with("the better production decision."));
        assert!(PARAPHRASE_SOURCE.starts_with("A distributed cache can reduce database load"));
        assert!(PARAPHRASE_ASK.contains("add Redis to a production system"));
        assert!(EXPERIENCE_PROMPT.starts_with("Tell me about a production problem"));
        assert!(READ_ALOUD.contains("Do not try to sound like a presenter."));
    }

    #[test]
    fn every_script_is_complete_and_counts_its_own_words() {
        // The shape the driver depends on: a script with no text is a step that
        // shows nothing, and a word count that disagrees with the text makes
        // every compression measurement taken against it wrong.
        for script in all() {
            assert!(!script.id.trim().is_empty(), "{script:?}");
            assert!(!script.title.trim().is_empty(), "{}", script.id);
            assert!(!script.text.trim().is_empty(), "{}", script.id);
            assert_eq!(
                script.words,
                script.text.split_whitespace().count(),
                "{} must count its own words",
                script.id
            );
            assert!(script.words >= 20, "{} is too short to measure", script.id);
            assert!(
                script.target_seconds >= 10,
                "{} needs a usable budget",
                script.id
            );
            assert!(
                script
                    .instruction
                    .as_deref()
                    .is_some_and(|instruction| !instruction.trim().is_empty()),
                "{} must say what to do with it",
                script.id
            );
            assert_eq!(
                find(&script.id).as_ref(),
                Some(&script),
                "a stored result must be able to find its script again"
            );
        }
    }

    #[test]
    fn the_reading_set_covers_the_five_registers_the_specification_asks_for() {
        // §4.1: neutral, technical, trade-off, experience-style, leadership.
        let reading = scripts(CalibrationKind::Reading);
        let ids: Vec<&str> = reading.iter().map(|script| script.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "read_neutral",
                "read_technical",
                "read_tradeoff",
                "read_experience",
                "read_leadership",
            ]
        );
        assert!(reading
            .iter()
            .all(|script| script.kind == CalibrationKind::Reading));

        let paraphrase = scripts(CalibrationKind::Paraphrase);
        assert_eq!(paraphrase.len(), 2, "§16.4 and §16.5");
        assert!(paraphrase
            .iter()
            .all(|script| script.kind == CalibrationKind::Paraphrase));
    }

    #[test]
    fn no_two_scripts_share_an_identifier_or_a_prompt() {
        // Both halves matter. A repeated identifier would overwrite a result;
        // a repeated prompt would be dropped by the pairing machine, which
        // refuses a second pair for a question it has already captured — so
        // passages two through five would silently produce nothing.
        let scripts = all();
        for (index, script) in scripts.iter().enumerate() {
            for other in &scripts[index + 1..] {
                assert_ne!(script.id, other.id);
                assert_ne!(script.prompt(), other.prompt());
            }
        }
    }

    #[test]
    fn every_script_knows_which_shelf_its_style_example_sits_on() {
        // The label is read by `voice::category_from_label`, and a label that
        // maps to General everywhere would put all five passages in one bucket.
        use crate::voice::{category_from_label, VoiceCategory};

        let mapped: Vec<VoiceCategory> = all()
            .iter()
            .map(|script| category_from_label(script.category()))
            .collect();
        assert!(mapped.contains(&VoiceCategory::TechnicalExplanation));
        assert!(mapped.contains(&VoiceCategory::Tradeoff));
        assert!(mapped.contains(&VoiceCategory::Experience));
        assert!(mapped.contains(&VoiceCategory::Leadership));
        assert!(mapped.contains(&VoiceCategory::SystemDesign));
        assert!(mapped.contains(&VoiceCategory::General));
    }

    #[test]
    fn the_reading_material_holds_what_a_measurement_needs_to_see() {
        // §4.5: short and long sentences, technical terminology, numbers,
        // abbreviations, trade-off language and natural transitions. Checked
        // across the set rather than passage by passage, because no single
        // paragraph should have to carry all of it.
        let text = scripts(CalibrationKind::Reading)
            .iter()
            .map(|script| script.text.clone())
            .collect::<Vec<_>>()
            .join(" ");

        assert!(text.contains("90 ms"), "numbers and an abbreviation");
        assert!(text.contains("API"));
        assert!(text.contains("trade-off"));
        assert!(text.contains("but"), "trade-off language");
        assert!(text.contains("because"), "a natural transition");
        assert!(text.contains("idempotency"), "technical terminology");

        // A short sentence and a long one, in the same set.
        let sentences: Vec<usize> = text
            .split(". ")
            .map(|sentence| sentence.split_whitespace().count())
            .collect();
        assert!(sentences.iter().any(|words| *words <= 8), "a short one");
        assert!(sentences.iter().any(|words| *words >= 30), "and a long one");
    }

    #[test]
    fn a_kind_names_the_mode_that_runs_it() {
        use crate::training::session::TrainingMode;
        assert_eq!(
            CalibrationKind::Reading.mode(),
            TrainingMode::ReadingCalibration
        );
        assert_eq!(
            CalibrationKind::Paraphrase.mode(),
            TrainingMode::ParaphraseCalibration
        );
        assert_eq!(CalibrationKind::Reading.as_str(), "reading");
    }

    #[test]
    fn the_one_shipped_interview_question_is_the_specifications_own() {
        // The single exception to standing rule 11, pinned so that a second
        // shipped question would have to come here and argue for itself.
        assert_eq!(onboarding_question(), EXPERIENCE_PROMPT);
        assert!(onboarding_question().starts_with("Tell me about a production problem"));
        assert!(onboarding_question().contains("what you learned from it"));
    }

    #[test]
    fn a_budget_is_the_reading_time_rather_than_a_number_somebody_typed() {
        assert_eq!(seconds_at(140, 140), 60);
        assert_eq!(seconds_at(70, 140), 30);
        // Rounded up: a passage never gets less time than it takes.
        assert_eq!(seconds_at(1, 140), 1);
        assert_eq!(seconds_at(0, 140), 0);
    }
}
