//! The language guard: every answer is written and spoken in the language the
//! interviewer is using right now, directly in that language — never written
//! in English first and translated (live training: a German question got a
//! German draft that Agent 02 then spoke in English).
//!
//! The language follows the latest question, so a switch mid-interview is
//! followed from the next question on. Only one translation is allowed: notes
//! and excerpts written in another language are carried over into the
//! answer's language.

use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    English,
    German,
}

impl Lang {
    pub const fn name(self) -> &'static str {
        match self {
            Self::English => "English",
            Self::German => "German",
        }
    }

    const fn code(self) -> u8 {
        match self {
            Self::English => 1,
            Self::German => 2,
        }
    }

    const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::English),
            2 => Some(Self::German),
            _ => None,
        }
    }
}

const GERMAN: &[&str] = &[
    "der",
    "die",
    "das",
    "und",
    "ist",
    "nicht",
    "sie",
    "ich",
    "wie",
    "was",
    "warum",
    "wann",
    "mit",
    "für",
    "ein",
    "eine",
    "einen",
    "haben",
    "habe",
    "werden",
    "würden",
    "wir",
    "zu",
    "auf",
    "den",
    "dem",
    "des",
    "ihnen",
    "ihr",
    "ihre",
    "können",
    "welche",
    "welchen",
    "wenn",
    "auch",
    "oder",
    "aber",
    "bei",
    "von",
    "sich",
    "noch",
    "schon",
    "erzählen",
    "erklären",
    "beschreiben",
    "gehen",
    "um",
    "dass",
    "mir",
    "uns",
    "sind",
    "wird",
    "kann",
    "im",
    "zum",
    "zur",
    "über",
    "jemals",
    "sollte",
    "würde",
];

const ENGLISH: &[&str] = &[
    "the", "and", "is", "not", "you", "your", "what", "why", "when", "how", "with", "for", "a",
    "an", "have", "would", "we", "to", "on", "of", "which", "if", "also", "or", "but", "at",
    "from", "about", "tell", "explain", "describe", "do", "does", "did", "are", "can", "could",
    "me", "that", "this", "it", "in", "ever", "should",
];

/// The language of `text`, when there are enough words to tell.
pub fn detect(text: &str) -> Option<Lang> {
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphabetic())
        .filter(|word| !word.is_empty())
        .collect();
    if words.len() < 3 {
        return None;
    }
    let german = words.iter().filter(|word| GERMAN.contains(word)).count()
        + lower
            .chars()
            .filter(|c| matches!(c, 'ä' | 'ö' | 'ü' | 'ß'))
            .count()
            .min(3);
    let english = words.iter().filter(|word| ENGLISH.contains(word)).count();
    if german >= 2 && german > english {
        Some(Lang::German)
    } else if english >= 2 && english > german {
        Some(Lang::English)
    } else {
        None
    }
}

/// The interview's current language: the latest question that said clearly.
#[derive(Debug, Default)]
pub struct Current(AtomicU8);

/// The one interview language every answer path follows.
pub static CURRENT: Current = Current(AtomicU8::new(0));

/// The language chosen in the answer window: 0 follows the question (Auto),
/// otherwise every answer is in that language.
static CHOSEN: AtomicU8 = AtomicU8::new(0);

/// The language a training's questions are in, set while Training Evidence is
/// loaded (0 when none).
static TRAINING: AtomicU8 = AtomicU8::new(0);

/// The answer window's choice: `None` is Auto.
pub fn set_chosen(lang: Option<Lang>) {
    CHOSEN.store(lang.map_or(0, Lang::code), Ordering::SeqCst);
}

pub fn chosen() -> Option<Lang> {
    Lang::from_code(CHOSEN.load(Ordering::SeqCst))
}

pub fn set_training(lang: Option<Lang>) {
    TRAINING.store(lang.map_or(0, Lang::code), Ordering::SeqCst);
}

/// The language a training runs in: the chosen one, else the questions'.
pub fn training_language() -> Option<Lang> {
    chosen().or_else(|| Lang::from_code(TRAINING.load(Ordering::SeqCst)))
}

/// The language this answer is written in: the window's choice, else the
/// question's, else the interview's latest.
pub fn for_question(question: &str) -> Option<Lang> {
    let followed = CURRENT.follow(question);
    chosen().or(followed)
}

impl Lang {
    pub fn parse(code: &str) -> Option<Self> {
        match code {
            "en" => Some(Self::English),
            "de" => Some(Self::German),
            _ => None,
        }
    }

    pub const fn as_code(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::German => "de",
        }
    }
}

impl Current {
    /// Follow `question`'s language if it is clear; the language now in force.
    pub fn follow(&self, question: &str) -> Option<Lang> {
        if let Some(lang) = detect(question) {
            self.0.store(lang.code(), Ordering::SeqCst);
        }
        self.get()
    }

    pub fn get(&self) -> Option<Lang> {
        Lang::from_code(self.0.load(Ordering::SeqCst))
    }

    pub fn reset(&self) {
        self.0.store(0, Ordering::SeqCst);
    }
}

/// The instruction every answer path carries for `lang`.
pub fn answer_rule(lang: Lang) -> String {
    let name = lang.name();
    format!(
        "LANGUAGE: The interviewer is speaking {name}. Write and speak the whole answer directly \
         in {name}, from the first word — think and formulate in {name}; never write it in \
         another language first and translate it. Keep technical names as they are (Spring, \
         Kafka, @Transactional, REST). Notes or excerpts written in another language are the \
         only thing you carry over: state their facts in {name}."
    )
}

/// What Agent 02's voice is told: say it in this language, never translate it.
pub fn speak_rule(lang: Lang) -> String {
    let name = lang.name();
    format!(
        "Say it in {name}, exactly in the language it is written in; do not translate it into \
         any other language."
    )
}

/// What a running voice is told when the answer window's switch changes.
pub fn switch_instruction(for_interviewer: bool) -> String {
    if for_interviewer {
        return interviewer_switch(chosen());
    }
    match chosen() {
        Some(lang) => {
            let name = lang.name();
            format!(
                "From now on, answer only in {name}, directly in {name}, whatever language \
                 the question is in."
            )
        }
        None => FOLLOW_SPOKEN_LANGUAGE.to_owned(),
    }
}

/// What the interviewer (Agent 01 in Training) is told when the language
/// switch changes. Never the answering rule: told "always answer in the
/// interviewer's language", Agent 01 began answering, and spoke Agent 02's
/// answer itself (seen 2026-11-21 on DE -> Auto).
fn interviewer_switch(lang: Option<Lang>) -> String {
    let language = match lang {
        Some(lang) => {
            let name = lang.name();
            format!(
                "From your next question on, ask every question and follow-up directly in {name}."
            )
        }
        None => "From your next question on, ask each question in the language it is written in \
                 your plan."
            .to_owned(),
    };
    format!(
        "{language} You are the interviewer: you only ask questions and react briefly. Never \
         answer a question yourself, never repeat, continue or summarise the candidate's answer, \
         and do not speak because of this note - wait until the candidate has finished."
    )
}

/// The standing rule for a voice that hears the interview itself.
pub const FOLLOW_SPOKEN_LANGUAGE: &str = "Language: always answer in the language the interviewer \
     is speaking in their latest question — German to a German question, English to an English \
     one — directly, never in another language first. When they switch language, switch with \
     them from that question on. Prepared answers you are handed are already in the right \
     language: say them in that language, never translate them.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_interviewer_is_never_told_to_answer_when_the_language_switches() {
        for lang in [Some(Lang::German), Some(Lang::English), None] {
            let text = interviewer_switch(lang);
            assert!(text.contains("Never answer a question yourself"), "{text}");
            assert!(!text.contains("always answer"), "{text}");
            assert!(!text.contains("Prepared answers"), "{text}");
        }
        assert!(interviewer_switch(Some(Lang::German)).contains("directly in German"));
        assert!(interviewer_switch(None).contains("language it is written in"));
    }

    #[test]
    fn german_and_english_questions_are_told_apart() {
        assert_eq!(
            detect(
                "Erzählen Sie mir von der komplexesten Java-Anwendung, die Sie entwickelt haben."
            ),
            Some(Lang::German)
        );
        assert_eq!(
            detect("Wie gehen Sie mit verteilten Transaktionen um?"),
            Some(Lang::German)
        );
        assert_eq!(
            detect("Tell me about the most complex Java application you have developed."),
            Some(Lang::English)
        );
        assert_eq!(
            detect("What happens when Kafka consumers fail?"),
            Some(Lang::English)
        );
        assert_eq!(detect("Kafka?"), None);
    }

    #[test]
    fn the_language_follows_the_latest_clear_question() {
        let current = Current::default();
        assert_eq!(
            current.follow("Tell me about your last project, please."),
            Some(Lang::English)
        );
        assert_eq!(
            current.follow("Wie entwerfen Sie eine hochverfügbare Architektur?"),
            Some(Lang::German)
        );
        // Too short to tell: the language stays.
        assert_eq!(current.follow("Okay."), Some(Lang::German));
        assert!(answer_rule(Lang::German).contains("directly in German"));
    }
}
