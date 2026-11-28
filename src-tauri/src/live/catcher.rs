//! The live interview with the live avatar: answered the way training is.
//!
//! The interviewer's question is taken straight from the transcription —
//! speech started, speech stopped and the final text, the way training knows
//! Agent 01's last word — the text model drafts the answer (the answer field),
//! and the answer is spoken by the own voice when it is switched on and ready,
//! otherwise by GPT-Live, which is handed exactly that text (as Agent 02 in
//! training) and never hears the call. The conversation reader stays out of
//! the answer's path: it needed one model call per reading and, live on
//! 2026-11-23, three readings and 30 s before it called the first question
//! complete.
//!
//! Everything here is plain state, so every case is tested without a call.

/// How an interview answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterviewRoute {
    /// Agent 02 without the avatar: GPT-Live hears the call and answers on
    /// its own output.
    GptLive,
    /// With the live avatar: every answer is drafted from the question the
    /// transcription caught, then spoken (see [`answer_voice`]).
    Drafted,
}

/// The route for an interview. Drafted only when the own voice speaks the
/// avatar's answers (it needs the text). With GPT-Live's voice the avatar takes
/// the direct route: GPT-Live hears the call and its audio goes straight to the
/// face. Measured 2026-11-24: drafted 5.7-8.0 s from the question's end to the
/// voice, direct 0.3-1.6 s (the transcription, the "question finished" call,
/// the draft and the handoff all leave the critical path).
pub const fn interview_route(avatar_active: bool, own_voice_on: bool) -> InterviewRoute {
    if avatar_active && own_voice_on {
        InterviewRoute::Drafted
    } else {
        InterviewRoute::GptLive
    }
}

/// The route the interview takes right now: direct, also with the own voice
/// (GPT-Live's words are spoken in it as they come). The drafted route is
/// kept for comparison (`JBW_ROUTE=drafted`).
pub fn route_now() -> InterviewRoute {
    let drafted =
        std::env::var("JBW_ROUTE").is_ok_and(|route| route.eq_ignore_ascii_case("drafted"));
    if drafted {
        interview_route(crate::avatar::is_active(), crate::avatar::own_voice_on())
    } else {
        InterviewRoute::GptLive
    }
}

/// Who speaks a drafted answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerVoice {
    /// The person's own voice (worker TTS from their recordings). GPT-Live is
    /// not heard and not even opened.
    Own,
    /// GPT-Live, handed the drafted text: the own voice is off, still warming
    /// up, or failed.
    GptLive,
}

/// The own voice speaks whenever it is switched on and ready; otherwise
/// GPT-Live does, so an answer is never left unspoken.
pub const fn answer_voice(own_voice_on: bool, own_voice_ready: bool) -> AnswerVoice {
    if own_voice_on && own_voice_ready {
        AnswerVoice::Own
    } else {
        AnswerVoice::GptLive
    }
}

/// After a question mark, how long the interviewer must stay quiet before the
/// question counts as asked.
pub const QUICK_MS: u64 = 250;
/// The interviewer goes on within this long after a question was taken, and
/// before its answer is heard: the rest belongs to the same question.
pub const MERGE_MS: u64 = 3_000;
/// A question ending with a question mark is taken this long after its text,
/// even while the speaker goes on (a monologue, or a second sentence): what
/// follows before the answer is heard joins it (see [`MERGE_MS`]). Without
/// it a speaker who never paused was never answered (live 2026-11-24).
pub const ASKED_WHILE_TALKING_MS: u64 = 1_200;
/// A "speech started" with no stop after this long is a lost event, not a
/// fifteen-second question.
const STUCK_MS: u64 = 15_000;
/// Shorter than this is not a question ("Okay.").
const MIN_CHARS: usize = 8;
/// A remark ("Let's move on to system design.") is kept this long as the
/// lead-in of the question that follows.
pub const CONTEXT_MS: u64 = 15_000;
/// At most this much lead-in.
const CONTEXT_CHARS: usize = 300;

/// A question the interviewer has finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caught {
    pub question: String,
    /// It extends the question taken just before, whose answer is replaced.
    pub replaces: bool,
}

/// Follows the interviewer's speech and says when a question is finished.
#[derive(Debug, Default)]
pub struct QuestionCatcher {
    settle_ms: u64,
    text: String,
    speaking_since: Option<u64>,
    stopped_at: u64,
    heard_at: u64,
    last: Option<(String, u64)>,
    answer_started: bool,
    merging: bool,
    /// Remarks heard before the question, and when.
    context: Option<(String, u64)>,
    /// Why the last finished words were not taken as a question (for the log).
    skipped: Option<&'static str>,
}

impl QuestionCatcher {
    /// `settle_ms`: how long the interviewer must stay quiet after words that
    /// do not end with a question mark (Live settings, "answer settle").
    pub fn new(settle_ms: u64) -> Self {
        Self {
            settle_ms: settle_ms.clamp(300, 2_000),
            ..Self::default()
        }
    }

    pub fn speech_started(&mut self, now: u64) {
        if self.speaking_since.is_none() {
            self.speaking_since = Some(now);
        }
    }

    pub fn speech_stopped(&mut self, now: u64) {
        self.speaking_since = None;
        self.stopped_at = now;
    }

    /// A final transcript line from the interviewer.
    pub fn heard(&mut self, text: &str, now: u64) {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            return;
        }
        if self.text.is_empty() {
            if let Some((last, at)) = &self.last {
                if !self.answer_started && now.saturating_sub(*at) <= MERGE_MS && !is_farewell(last)
                {
                    self.text.clone_from(last);
                    self.merging = true;
                }
            }
        }
        if !self.text.is_empty() {
            self.text.push(' ');
        }
        self.text.push_str(&text);
        self.heard_at = now;
    }

    /// The answer to the last question is being heard: what the interviewer
    /// says now is a new question, not the rest of that one.
    pub fn answer_started(&mut self) {
        self.answer_started = true;
    }

    /// Why the last finished words were not taken, once.
    pub fn take_skipped(&mut self) -> Option<&'static str> {
        self.skipped.take()
    }

    /// The finished question, once the interviewer has been quiet long enough.
    pub fn due(&mut self, now: u64) -> Option<Caught> {
        if self.text.is_empty() {
            return None;
        }
        if let Some(since) = self.speaking_since {
            let asked = self.text.ends_with('?')
                && looks_like_question(&self.text)
                && now >= self.heard_at + ASKED_WHILE_TALKING_MS;
            if !asked && now.saturating_sub(since) < STUCK_MS {
                return None;
            }
            if !asked {
                self.speaking_since = None;
            }
        }
        // The final arrives a little after the speech stopped; a stop from an
        // earlier utterance says nothing about this one.
        let quiet_since =
            if self.stopped_at > 0 && self.heard_at.saturating_sub(self.stopped_at) <= MERGE_MS {
                self.stopped_at
            } else {
                self.heard_at
            };
        let wait = if self.text.ends_with('?') {
            QUICK_MS
        } else {
            self.settle_ms
        };
        if self.speaking_since.is_none() && now < quiet_since + wait {
            return None;
        }
        let mut question = std::mem::take(&mut self.text);
        let replaces = std::mem::take(&mut self.merging);
        if !replaces && (is_farewell(&question) || is_greeting(&question)) {
            // Always answered, never a lead-in for something later.
            self.context = None;
        } else if !replaces {
            if question.chars().count() < MIN_CHARS || is_acknowledgement(&question) {
                self.skipped = Some("a reaction, not a question");
                return None;
            }
            // A remark is not answered: it leads in to the next question.
            if !looks_like_question(&question) {
                let mut lead = match self.context.take() {
                    Some((lead, at)) if now.saturating_sub(at) <= CONTEXT_MS => lead + " ",
                    _ => String::new(),
                };
                lead.push_str(&question);
                let skip = lead.chars().count().saturating_sub(CONTEXT_CHARS);
                self.context = Some((lead.chars().skip(skip).collect(), now));
                self.skipped = Some("a remark, kept as the lead-in of the next question");
                return None;
            }
            if let Some((lead, at)) = self.context.take() {
                if now.saturating_sub(at) <= CONTEXT_MS {
                    question = format!("{lead} {question}");
                }
            }
        }
        self.last = Some((question.clone(), now));
        self.answer_started = false;
        Some(Caught { question, replaces })
    }
}

fn words(text: &str) -> Vec<String> {
    text.split(|ch: char| !ch.is_alphanumeric() && ch != '\'')
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Whether words ask something: a question mark, a question word or a request
/// ("Tell me…", "Erzählen Sie…", "I'd like to hear…") at the start of a
/// sentence. A remark ("Let's wrap up this section.") or a statement read out
/// ("Multi-threading allows threads to run at once.") is not answered.
pub fn looks_like_question(text: &str) -> bool {
    const STARTS: &[&str] = &[
        // English question words, auxiliaries and requests.
        "what",
        "what's",
        "whats",
        "why",
        "how",
        "how's",
        "when",
        "where",
        "which",
        "who",
        "whom",
        "whose",
        "can",
        "could",
        "would",
        "will",
        "do",
        "does",
        "did",
        "is",
        "are",
        "was",
        "were",
        "have",
        "has",
        "had",
        "should",
        "shall",
        "may",
        "might",
        "tell",
        "describe",
        "explain",
        "walk",
        "give",
        "name",
        "compare",
        "design",
        "implement",
        "write",
        "imagine",
        "suppose",
        "talk",
        "share",
        "define",
        "list",
        "show",
        "sketch",
        "outline",
        "elaborate",
        "discuss",
        "introduce",
        "summarize",
        "summarise",
        "please",
        // German.
        "was",
        "warum",
        "wieso",
        "weshalb",
        "wie",
        "wann",
        "wo",
        "woran",
        "worauf",
        "womit",
        "welche",
        "welcher",
        "welches",
        "welchen",
        "wer",
        "wen",
        "wem",
        "können",
        "könnten",
        "kannst",
        "könntest",
        "würden",
        "würdest",
        "haben",
        "hast",
        "hatten",
        "sind",
        "bist",
        "ist",
        "gibt",
        "erzählen",
        "erzähl",
        "erzählt",
        "beschreiben",
        "beschreib",
        "erklären",
        "erklär",
        "nennen",
        "nenn",
        "vergleichen",
        "entwerfen",
        "stellen",
        "geben",
        "gib",
        "zeigen",
        "skizzieren",
        "schildern",
        "bitte",
    ];
    const ASKS: &[&str] = &[
        "like to hear",
        "like you to",
        "like to know",
        "want to know",
        "interested in hearing",
        "curious",
        "your experience",
        "möchte gern",
        "möchte wissen",
        "möchte hören",
        "würde mich interessieren",
        "mich würde interessieren",
        "würde interessieren",
        "interessiert mich",
        "ihre erfahrung",
        "deine erfahrung",
    ];
    if text.trim_end().ends_with('?') {
        return true;
    }
    let lower = text.to_lowercase();
    if ASKS.iter().any(|ask| lower.contains(ask)) {
        return true;
    }
    lower
        .split(|ch: char| matches!(ch, '.' | '!' | ';' | ':'))
        .filter_map(|sentence| {
            sentence
                .split(|ch: char| ch.is_whitespace() || ch == ',')
                .find(|word| !word.is_empty())
                .map(|word| word.trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '\''))
        })
        .any(|first| {
            // "So, how…", "Okay, tell me…": the filler before is skipped.
            STARTS.contains(&first)
        })
        || lower
            .split(|ch: char| matches!(ch, '.' | '!' | ';' | ':'))
            .any(|sentence| {
                let mut words = sentence
                    .split(|ch: char| ch.is_whitespace() || ch == ',')
                    .filter(|word| !word.is_empty())
                    .map(|word| word.trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '\''));
                matches!(
                    words.next(),
                    Some(
                        "so" | "okay"
                            | "ok"
                            | "and"
                            | "now"
                            | "also"
                            | "then"
                            | "und"
                            | "also,"
                            | "jetzt"
                            | "dann"
                            | "gut"
                            | "alright"
                    )
                ) && words.next().is_some_and(|second| STARTS.contains(&second))
            })
}

/// A goodbye or thanks for the interview ("Auf Wiedersehen", "Ciao",
/// "schönen Tag noch", "thank you for your time"): always answered, with the
/// candidate's goodbye. Live 2026-11-24 they were taken for remarks and the
/// interviewer was left without an answer.
pub fn is_farewell(text: &str) -> bool {
    const PHRASES: &[&str] = &[
        "auf wiedersehen",
        "wiedersehen",
        "tschüss",
        "tschüs",
        "ciao",
        "bye",
        "goodbye",
        "good bye",
        "see you",
        "bis bald",
        "bis dann",
        "bis später",
        "schönen tag",
        "schönen abend",
        "schönes wochenende",
        "nice day",
        "nice weekend",
        "great day",
        "thank you for your time",
        "thanks for your time",
        "danke für das gespräch",
        "danke für ihre zeit",
        "danke für deine zeit",
        "dank für das gespräch",
        "thank you for the interview",
        "thanks for the interview",
        "danke für das interview",
        "wir melden uns",
        "we'll be in touch",
        "we will be in touch",
    ];
    let lower = text.to_lowercase();
    PHRASES.iter().any(|phrase| lower.contains(phrase))
}

/// A greeting ("Hallo", "Guten Morgen", "Nice to meet you"): answered.
pub fn is_greeting(text: &str) -> bool {
    const PHRASES: &[&str] = &[
        "guten morgen",
        "guten tag",
        "good morning",
        "good afternoon",
        "good evening",
        "nice to meet you",
        "schön dich",
        "schön sie",
        "freut mich",
        "herzlich willkommen",
        "welcome",
    ];
    let lower = text.to_lowercase();
    PHRASES.iter().any(|phrase| lower.contains(phrase))
        || matches!(
            words(text).first().map(String::as_str),
            Some("hallo" | "hello" | "hey" | "hi" | "servus" | "moin")
        )
}

/// "Okay, great." — a reaction, not a question.
pub fn is_acknowledgement(text: &str) -> bool {
    const FILLERS: &[&str] = &[
        "ok",
        "okay",
        "mhm",
        "mm",
        "hmm",
        "hm",
        "right",
        "yes",
        "yeah",
        "yep",
        "ja",
        "gut",
        "genau",
        "alles",
        "klar",
        "super",
        "great",
        "thanks",
        "thank",
        "you",
        "danke",
        "cool",
        "good",
        "sure",
        "uh",
        "um",
        "äh",
        "ähm",
        "aha",
        "nice",
        "perfect",
        "perfekt",
        "prima",
        "verstehe",
        "understood",
        "i",
        "see",
        "schön",
        "toll",
        "sehr",
    ];
    let words = words(text);
    !words.is_empty() && words.iter().all(|word| FILLERS.contains(&word.as_str()))
}

/// Words too common to tell an echo from a new sentence ("the", "you", "und").
const COMMON: &[&str] = &[
    "the", "and", "you", "for", "are", "was", "were", "with", "that", "this", "have", "has", "had",
    "not", "but", "can", "will", "would", "your", "our", "they", "them", "then", "than", "what",
    "when", "how", "who", "why", "about", "into", "from", "there", "here", "just", "also", "very",
    "okay", "yes", "thank", "thanks", "now", "der", "die", "das", "und", "ich", "sie", "wir",
    "ihr", "ist", "sind", "war", "mit", "für", "auf", "den", "dem", "des", "ein", "eine", "einen",
    "nicht", "auch", "noch", "wie", "was", "dass", "aber", "oder", "bei", "von", "zum", "zur",
    "jetzt", "danke", "gut", "ganz", "sehr", "mal", "hier", "dann",
];

/// The words that say something: longer than two letters and not common.
fn telling(text: &str) -> Vec<String> {
    words(text)
        .into_iter()
        .filter(|word| word.chars().count() > 2 && !COMMON.contains(&word.as_str()))
        .collect()
}

/// Whether heard text is Agent 02's own answer coming back (through the call:
/// the interviewer's speaker into their microphone, or the capture): while
/// the voice plays or just after, half of its telling words are in the
/// answer; later, nearly all are. Common words do not count - with them every
/// "Okay, thank you for the call." looked like the answer and the interviewer
/// was not heard any more (live 2026-11-24).
pub fn is_echo(heard: &str, said: &str, voice_recent: bool) -> bool {
    let heard_text = heard;
    let words_of = |text: &str| words(text).len();
    let heard = telling(heard);
    let said: std::collections::HashSet<String> = telling(said).into_iter().collect();
    if heard.is_empty() {
        // Only common words ("Okay, thank you."): the interviewer's reaction,
        // never an answer worth repeating - not an echo.
        return false;
    }
    let found = heard.iter().filter(|word| said.contains(*word)).count();
    if voice_recent {
        // A full sentence with a single telling word ("Okay, thank you for the
        // call.") is the interviewer; a lone fragment ("DBot.") is the echo.
        if heard.len() == 1 {
            return found == 1 && words_of(heard_text) < 3;
        }
        found >= 2 && found * 2 >= heard.len()
    } else {
        heard.len() >= 3 && found * 10 >= heard.len() * 8
    }
}

/// The answer as it is spoken: no character is read out. "DBot / Alpega"
/// becomes "DBot, Alpega", "(o1)" becomes "o1", "&" a word; markup, quotes and
/// symbols are dropped (design note, 2026-11-24: "never speak special characters").
pub fn speakable(text: &str, german: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        let next = chars.get(index + 1).copied();
        match ch {
            '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '*' | '#' | '_' | '~' | '`' | '|'
            | '"' | '„' | '“' | '”' | '«' | '»' | '•' | '^' | '\\' => out.push(' '),
            '/' => out.push_str(", "),
            '&' => out.push_str(if german { " und " } else { " and " }),
            '→' | '⇒' | '←' => out.push_str(", "),
            '-' if next == Some('>') => {
                out.push_str(", ");
                index += 1;
            }
            '=' if next == Some('>') => {
                out.push_str(", ");
                index += 1;
            }
            '=' => out.push(' '),
            // Apostrophes inside words stay ("I'm", "geht's"); others go.
            '\'' | '’' => {
                let inside = out.chars().last().is_some_and(char::is_alphanumeric)
                    && next.is_some_and(char::is_alphanumeric);
                out.push(if inside { '\'' } else { ' ' });
            }
            _ => out.push(ch),
        }
        index += 1;
    }
    // Tidy the spacing the replacements left: no space before punctuation, no
    // doubled commas.
    let mut tidy = out.split_whitespace().collect::<Vec<_>>().join(" ");
    for (from, to) in [
        (" ,", ","),
        (" .", "."),
        (" !", "!"),
        (" ?", "?"),
        (" :", ":"),
        (" ;", ";"),
        (",,", ","),
        (", ,", ","),
    ] {
        while tidy.contains(from) {
            tidy = tidy.replace(from, to);
        }
    }
    tidy.trim_start_matches([',', ' ']).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_own_voice_needs_drafted_answers() {
        assert_eq!(interview_route(true, true), InterviewRoute::Drafted);
        assert_eq!(
            interview_route(true, false),
            InterviewRoute::GptLive,
            "avatar with GPT-Live's voice: direct"
        );
        assert_eq!(
            interview_route(false, true),
            InterviewRoute::GptLive,
            "no avatar: GPT-Live answers as before"
        );
        assert_eq!(interview_route(false, false), InterviewRoute::GptLive);
    }

    #[test]
    fn the_own_voice_speaks_when_ready_and_gpt_live_steps_in_otherwise() {
        assert_eq!(
            answer_voice(true, true),
            AnswerVoice::Own,
            "GPT-Live is not heard"
        );
        assert_eq!(
            answer_voice(true, false),
            AnswerVoice::GptLive,
            "warming up or failed: never silent"
        );
        assert_eq!(
            answer_voice(false, true),
            AnswerVoice::GptLive,
            "switched off"
        );
        assert_eq!(answer_voice(false, false), AnswerVoice::GptLive);
    }

    #[test]
    fn questions_and_requests_are_told_from_remarks() {
        for question in [
            "What is multi-threading in Java, and how is it implemented?",
            "Tell me about your last project.",
            "So, how would you scale it.",
            "Okay, walk me through the design.",
            "Describe a conflict in your team.",
            "I'd like to hear about your experience with Kafka.",
            "Erzählen Sie mir von Ihrem letzten Projekt.",
            "Wie gehen Sie mit Konflikten um.",
            "Mich würde interessieren, wie Sie testen.",
            "Design a URL shortener.",
        ] {
            assert!(looks_like_question(question), "{question}");
        }
        for remark in [
            "Or explicitly caught.",
            "We're almost there.",
            "Let's wrap up this section with question twenty.",
            "Multi-threading allows multiple threads to execute simultaneously.",
            "Das war sehr gut.",
            "Interesting point.",
        ] {
            assert!(!looks_like_question(remark), "{remark}");
        }
    }

    #[test]
    fn a_remark_is_not_answered_but_leads_into_the_next_question() {
        let mut catcher = QuestionCatcher::new(900);
        catcher.speech_stopped(1_000);
        catcher.heard("Let's move on to system design.", 1_300);
        assert_eq!(catcher.due(3_000), None, "a remark is not answered");
        catcher.speech_stopped(5_000);
        catcher.heard("How would you design a URL shortener?", 5_300);
        let caught = catcher.due(5_300).expect("asked");
        assert_eq!(
            caught.question,
            "Let's move on to system design. How would you design a URL shortener?"
        );
        assert!(!caught.replaces);
    }

    #[test]
    fn an_old_remark_does_not_lead_into_a_later_question() {
        let mut catcher = QuestionCatcher::new(900);
        catcher.heard("Or explicitly caught.", 1_000);
        assert_eq!(catcher.due(2_000), None);
        catcher.heard("What is a deadlock?", 1_000 + CONTEXT_MS + 5_000);
        let caught = catcher.due(1_000 + CONTEXT_MS + 6_000).expect("asked");
        assert_eq!(caught.question, "What is a deadlock?");
    }

    #[test]
    fn a_statement_read_out_after_a_question_is_not_a_new_question() {
        // Live 2026-11-23: the interviewer's clip read the answer out too.
        let mut catcher = QuestionCatcher::new(900);
        catcher.speech_stopped(1_000);
        catcher.heard(
            "What is multi-threading in Java, and how is it implemented?",
            1_200,
        );
        assert!(catcher.due(1_300).is_some());
        catcher.answer_started();
        catcher.speech_stopped(6_000);
        catcher.heard(
            "Multi-threading allows multiple threads to execute simultaneously.",
            6_300,
        );
        assert_eq!(catcher.due(8_000), None);
    }

    #[test]
    fn a_question_mark_is_answered_as_soon_as_the_interviewer_stops() {
        let mut catcher = QuestionCatcher::new(900);
        catcher.speech_started(1_000);
        catcher.speech_stopped(4_000);
        catcher.heard("What is encapsulation in Java?", 4_400);
        assert_eq!(catcher.due(4_200), None, "nothing before the quiet time");
        let caught = catcher.due(4_400).expect("asked");
        assert_eq!(caught.question, "What is encapsulation in Java?");
        assert!(!caught.replaces);
        assert_eq!(catcher.due(5_000), None, "taken once");
    }

    #[test]
    fn words_without_a_question_mark_wait_for_the_settle_time() {
        let mut catcher = QuestionCatcher::new(900);
        catcher.speech_started(0);
        catcher.speech_stopped(3_000);
        catcher.heard("Erzählen Sie mir von Ihrem letzten Projekt.", 3_500);
        assert_eq!(catcher.due(3_800), None);
        assert_eq!(catcher.due(3_899), None);
        assert!(catcher.due(3_900).is_some());
    }

    #[test]
    fn nothing_is_taken_while_the_interviewer_still_speaks() {
        let mut catcher = QuestionCatcher::new(900);
        catcher.speech_started(0);
        catcher.speech_stopped(2_000);
        catcher.heard("Let's talk about Kafka.", 2_400);
        catcher.speech_started(2_600);
        assert_eq!(catcher.due(4_000), None, "a second sentence is coming");
        catcher.speech_stopped(5_000);
        catcher.heard("How do consumers recover after a crash?", 5_300);
        let caught = catcher.due(5_300).expect("asked");
        assert_eq!(
            caught.question,
            "Let's talk about Kafka. How do consumers recover after a crash?"
        );
    }

    #[test]
    fn the_rest_of_a_question_said_before_the_answer_is_heard_joins_it() {
        let mut catcher = QuestionCatcher::new(900);
        catcher.speech_stopped(1_000);
        catcher.heard("How would you design a rate limiter?", 1_200);
        assert!(catcher.due(1_300).is_some());
        catcher.speech_started(1_800);
        catcher.speech_stopped(3_000);
        catcher.heard("For fifty thousand requests per second?", 3_200);
        let caught = catcher.due(3_300).expect("the whole question");
        assert!(caught.replaces);
        assert_eq!(
            caught.question,
            "How would you design a rate limiter? For fifty thousand requests per second?"
        );
    }

    #[test]
    fn after_the_answer_is_heard_the_interviewer_asks_a_new_question() {
        let mut catcher = QuestionCatcher::new(900);
        catcher.speech_stopped(1_000);
        catcher.heard("What is a deadlock?", 1_200);
        assert!(catcher.due(1_300).is_some());
        catcher.answer_started();
        catcher.speech_stopped(2_500);
        catcher.heard("And how do you avoid it?", 2_700);
        let caught = catcher.due(2_800).expect("asked");
        assert!(!caught.replaces);
        assert_eq!(caught.question, "And how do you avoid it?");
    }

    #[test]
    fn a_late_continuation_is_its_own_question() {
        let mut catcher = QuestionCatcher::new(900);
        catcher.heard("What is a deadlock?", 1_000);
        assert!(catcher.due(1_300).is_some());
        catcher.heard("Tell me about your team.", 1_000 + MERGE_MS + 1_000);
        let caught = catcher.due(1_000 + MERGE_MS + 2_000).expect("asked");
        assert!(!caught.replaces);
    }

    #[test]
    fn reactions_and_fragments_are_not_questions() {
        let mut catcher = QuestionCatcher::new(900);
        catcher.heard("Okay.", 0);
        assert_eq!(catcher.due(5_000), None);
        catcher.heard("Alles klar, super.", 6_000);
        assert_eq!(catcher.due(9_000), None);
        catcher.heard("Okay, thank you.", 10_000);
        assert_eq!(catcher.due(13_000), None);
        assert!(is_acknowledgement("Mhm, genau."));
        assert!(!is_acknowledgement("Okay, what is a monad?"));
    }

    #[test]
    fn a_question_is_taken_while_the_speaker_goes_on() {
        let mut catcher = QuestionCatcher::new(900);
        catcher.speech_started(0);
        catcher.speech_stopped(2_000);
        catcher.heard("So who was there? What was the goal?", 2_400);
        catcher.speech_started(2_600);
        assert_eq!(catcher.due(3_000), None, "not at once");
        let caught = catcher
            .due(2_400 + ASKED_WHILE_TALKING_MS)
            .expect("asked while talking on");
        assert_eq!(caught.question, "So who was there? What was the goal?");
        // What follows before the answer is heard joins it.
        catcher.speech_stopped(4_500);
        catcher.heard("Take your time.", 4_700);
        let joined = catcher.due(5_700).expect("joined");
        assert!(joined.replaces);
    }

    #[test]
    fn a_remark_while_talking_waits_for_the_pause() {
        let mut catcher = QuestionCatcher::new(900);
        catcher.speech_stopped(1_000);
        catcher.heard("Let's talk about Kafka.", 1_200);
        catcher.speech_started(1_500);
        assert_eq!(catcher.due(10_000), None);
        assert_eq!(
            catcher.take_skipped(),
            None,
            "still waiting, nothing skipped yet"
        );
    }

    #[test]
    fn a_skipped_remark_says_why() {
        let mut catcher = QuestionCatcher::new(900);
        catcher.heard("We're almost there.", 0);
        assert_eq!(catcher.due(2_000), None);
        assert!(catcher
            .take_skipped()
            .is_some_and(|why| why.contains("remark")));
        assert_eq!(catcher.take_skipped(), None, "once");
    }

    #[test]
    fn a_lost_stop_event_does_not_block_the_question_for_good() {
        let mut catcher = QuestionCatcher::new(900);
        catcher.speech_started(0);
        catcher.heard("Tell me your notice period.", 2_000);
        assert_eq!(catcher.due(10_000), None);
        assert!(catcher.due(STUCK_MS + 1).is_some());
    }

    #[test]
    fn the_interviewer_is_heard_while_the_answer_plays() {
        // Live 2026-11-24: all dropped as echo because of "the", "you", "for".
        let answer = "Thank you for the question. At DBot I built the planning service for the call routing, \
                      and now we can scale it.";
        assert!(!is_echo("Okay, thank you for the call.", answer, true));
        assert!(!is_echo("And now we can stop the call.", answer, true));
        assert!(!is_echo("Bye-bye.", answer, true));
        assert!(!is_echo("You still there?", answer, true));
        // The real echo, back through the call.
        assert!(is_echo(
            "I built the planning service for the call routing",
            answer,
            true
        ));
        assert!(is_echo("DBot.", answer, true));
    }

    #[test]
    fn goodbyes_and_greetings_are_answered() {
        // Live 2026-11-24: taken for remarks and reactions, not answered.
        for (said, expected) in [
            (
                "Okay, ich danke dir. Ich wünsche noch einen schönen Tag.",
                true,
            ),
            ("Auf Wiedersehen.", true),
            ("Ciao", true),
            ("Thank you for your time, have a nice day.", true),
            ("Hallo, schön dich zu sehen.", true),
            ("Guten Morgen", true),
        ] {
            let mut catcher = QuestionCatcher::new(900);
            catcher.heard(said, 0);
            assert_eq!(catcher.due(2_000).is_some(), expected, "{said}");
        }
        assert!(is_farewell("Ciao"));
        assert!(
            !is_farewell("Danke."),
            "a thank-you mid-interview is no goodbye"
        );
        assert!(!is_greeting("Okay, kein Problem."));
        // A goodbye does not join the next question.
        let mut catcher = QuestionCatcher::new(900);
        catcher.heard("Auf Wiedersehen.", 0);
        assert!(catcher.due(2_000).is_some());
        catcher.heard("What is Kafka?", 3_000);
        assert_eq!(
            catcher.due(4_000).map(|caught| caught.question),
            Some("What is Kafka?".to_owned())
        );
    }

    #[test]
    fn special_characters_are_never_spoken() {
        assert_eq!(
            speakable("At DBot / Alpega I led the team.", false),
            "At DBot, Alpega I led the team."
        );
        assert_eq!(
            speakable("We used the o1 model (o1) for it.", false),
            "We used the o1 model o1 for it."
        );
        assert_eq!(
            speakable("Kafka & Redis -> faster.", false),
            "Kafka and Redis, faster."
        );
        assert_eq!(speakable("Kafka & Redis", true), "Kafka und Redis");
        assert_eq!(
            speakable("**Fast** and #simple [here]", false),
            "Fast and simple here"
        );
        assert_eq!(
            speakable("I'm sure, geht's gut.", false),
            "I'm sure, geht's gut."
        );
        assert_eq!(
            speakable("Ein \"Plan\" für Q1/Q2", true),
            "Ein Plan für Q1, Q2"
        );
    }

    #[test]
    fn the_own_voice_heard_back_is_not_a_question() {
        let answer = "Encapsulation means a class keeps its state private and exposes behaviour \
                      through methods, so invariants hold.";
        // While it plays: the transcription of the own voice.
        assert!(is_echo(
            "a class keeps its state private and exposes behaviour",
            answer,
            true
        ));
        assert!(
            is_echo("Encapsulation.", answer, true),
            "a fragment of the answer while it plays"
        );
        // A real interruption while it plays.
        assert!(!is_echo(
            "Sorry, can you give a concrete example from your work?",
            answer,
            true
        ));
        // Long after: only a near repeat is the echo.
        assert!(is_echo(
            "Encapsulation means a class keeps its state private",
            answer,
            false
        ));
        assert!(!is_echo(
            "What does encapsulation mean for testing?",
            answer,
            false
        ));
        assert!(!is_echo("What is polymorphism?", answer, false));
    }

    #[test]
    fn german_echo_is_recognised_too() {
        let answer = "Kapselung bedeutet, dass eine Klasse ihren Zustand privat hält.";
        assert!(is_echo(
            "dass eine Klasse ihren Zustand privat hält",
            answer,
            true
        ));
        assert!(!is_echo(
            "Was ist der Unterschied zu Vererbung?",
            answer,
            true
        ));
    }
}
