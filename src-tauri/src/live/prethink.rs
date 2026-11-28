//! Agent 02 thinks while Agent 01 is still asking, and speaks only once Agent
//! 01 has finished — with an answer prepared from the candidate's own notes.
//!
//! ```text
//!  Agent 01 speaks ──► Prethink: question settles ─► draft rev 1 (text model,
//!        │                                            grounded, streams to the
//!        │  question changes ──────────────────────► draft rev 2   answer box)
//!        ▼
//!  quiet ≥ end of turn ─► Relay: latest draft ready ─► commentary to Agent 02
//!                                                      └► Agent 02 may speak
//! ```
//!
//! Why: GPT-Live decides for itself when to speak. Left free, Agent 02 starts
//! answering in the interviewer's first pause, to half a question and from
//! nothing but its own general knowledge; holding that audio until Agent 01
//! finished only delayed a wrong answer. Here nothing Agent 02 says before its
//! prepared answer has been handed over is ever heard, and what it is handed
//! answers the whole question, from the notes.
//!
//! Pure and clocked by the caller, so every rule here has a test.

use std::collections::BTreeSet;

/// Fewer words than this is not a question worth drafting for yet.
pub const MIN_QUESTION_WORDS: usize = 3;

/// Quiet after a finished sentence before the question so far is drafted.
/// Short: a draft that turns out to be early is replaced, not shown as final.
pub const DRAFT_SETTLE_MS: u64 = 350;

/// Once Agent 01 has finished, how long Agent 02 waits for its prepared
/// answer before it is told to answer briefly without one.
pub const DRAFT_DEADLINE_MS: u64 = 6_000;

/// A draft still being written may be handed over once its finished
/// sentences come to this many words: enough for Agent 02 to start a real
/// answer, not just "Sure." The rest follows while it speaks, because the text
/// model writes many times faster than anyone talks.
pub const MIN_FIRST_WORDS: usize = 8;
/// A draft still being written is handed over in parts only after this long.
/// Before that, Agent 02 waits for the whole answer: handed the opening alone,
/// it finished those sentences, paused for the rest, and Agent 01 took the
/// pause as the end of the answer and cut in — Agent 02's voice stopped mid-
/// answer (live run: cut after 5 s and 34 s). A whole answer on gpt-5.4-mini
/// is ready 1.4–2.1 s after the question, so this rarely costs anything.
pub const PARTIAL_AFTER_MS: u64 = 2_500;

/// What Agent 02 is told when no prepared answer could be made.
pub const NO_DRAFT: &str = "No prepared answer is available for this question. Answer it in two \
    or three sentences from general engineering practice, framed as how you would approach it. \
    Claim no personal experience, employer, project or number.";

/// Words that are not content: a turn made only of these is a backchannel or
/// a filler, never an answer and never a question.
#[rustfmt::skip]
const FILLERS: &[&str] = &[
    "ah", "aha", "alright", "got", "hm", "hmm", "huh", "i", "it", "let", "me", "mhm", "mm",
    "mm-hm", "mm-hmm", "mmhm", "mmm", "oh", "ok", "okay", "right", "see", "so", "sure", "think",
    "uh", "uh-huh", "uhm", "um", "umm", "well", "yeah", "yep", "yes",
];

/// A turn of at most this many words can be a filler.
const MAX_FILLER_WORDS: usize = 4;

/// Lower-case words, punctuation stripped, hyphens kept ("mm-hm").
pub fn words(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_whitespace())
        .map(|raw| {
            raw.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|word| !word.is_empty())
        .collect()
}

/// Whether a turn is only a listening sound or a hesitation ("mm-hm", "let me
/// think", "okay so"), with nothing in it to hear.
pub fn is_filler(text: &str) -> bool {
    let words = words(text);
    !words.is_empty()
        && words.len() <= MAX_FILLER_WORDS
        && words.iter().all(|word| FILLERS.contains(&word.as_str()))
}

/// Two readings of a question that differ only in fillers, case and
/// punctuation are the same question.
pub fn same_question(a: &str, b: &str) -> bool {
    let content = |text: &str| -> Vec<String> {
        words(text)
            .into_iter()
            .filter(|word| !FILLERS.contains(&word.as_str()))
            .collect()
    };
    content(a) == content(b)
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// When to draft an answer to what Agent 01 is asking.
#[derive(Debug, Default)]
pub struct Prethink {
    heard: String,
    last_heard_ms: u64,
    dirty: bool,
    /// The question the latest draft answers.
    drafted: Option<String>,
    revision: u64,
}

impl Prethink {
    pub fn new() -> Self {
        Self::default()
    }

    /// A fragment of Agent 01's own words, as it said them.
    pub fn heard(&mut self, delta: &str, now_ms: u64) {
        self.heard.push_str(delta);
        self.last_heard_ms = now_ms;
        self.dirty = true;
    }

    /// Everything Agent 01 has said this turn.
    pub fn question(&self) -> String {
        collapse(&self.heard)
    }

    /// The revision of the latest draft asked for.
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// A draft to start now, superseding any earlier one: `(revision, question)`.
    ///
    /// A question mark drafts at once; a finished sentence after
    /// [`DRAFT_SETTLE_MS`] of quiet; an unfinished one after twice that. The
    /// same question, re-read, is never drafted twice.
    pub fn due(&mut self, now_ms: u64) -> Option<(u64, String)> {
        if !self.dirty {
            return None;
        }
        let question = self.question();
        let quiet = now_ms.saturating_sub(self.last_heard_ms);
        let settled = if question.ends_with('?') {
            true
        } else if question.ends_with(['.', '!']) {
            quiet >= DRAFT_SETTLE_MS
        } else {
            quiet >= DRAFT_SETTLE_MS * 2
        };
        if !settled {
            return None;
        }
        self.dirty = false;
        if words(&question).len() < MIN_QUESTION_WORDS || is_pleasantry(&question) {
            return None;
        }
        self.redraft(question)
    }

    /// Agent 01 has finished its turn. The final reading is drafted unless the
    /// latest draft already answers it, whatever its length or punctuation.
    pub fn turn_ended(&mut self) -> Option<(u64, String)> {
        self.dirty = false;
        let question = self.question();
        if words(&question).is_empty() {
            return None;
        }
        self.redraft(question)
    }

    /// The turn ended on the listed question already drafted: nothing to redo.
    pub fn settled(&mut self) {
        self.dirty = false;
    }

    /// A listed Training Evidence question recognised while Agent 01 is still
    /// asking it: drafted at once from its full listed wording. Never half a
    /// question — the list says what the whole question is.
    pub fn listed(&mut self, question: &str) -> Option<(u64, String)> {
        self.redraft(question.to_owned())
    }

    fn redraft(&mut self, question: String) -> Option<(u64, String)> {
        // "Yes, go deeper" answers the last answer's offer: draft a deeper
        // answer about that question, not an answer to the word "yes".
        let question = match self.drafted.as_deref() {
            Some(previous) if crate::answer::prompt::is_deeper_request(&question) => {
                let topic = previous
                    .split(" (about: ")
                    .nth(1)
                    .map_or(previous, |rest| rest.trim_end_matches(')'));
                crate::answer::prompt::deeper_question(&question, topic)
            }
            _ => question,
        };
        // A deeper request names the question it follows, so it always shares
        // its words; it is only a re-read when the last draft was the same request.
        let deeper = question.starts_with(crate::answer::prompt::DEEPER_PREFIX);
        if self.drafted.as_deref().is_some_and(|drafted| {
            if deeper {
                drafted == question
            } else {
                same_question(drafted, &question)
            }
        }) {
            return None;
        }
        self.revision += 1;
        self.drafted = Some(question.clone());
        Some((self.revision, question))
    }

    /// Agent 01 starts a new turn: nothing heard yet. Revisions keep counting
    /// so a late draft from the last turn can never be taken for this one.
    pub fn next_turn(&mut self) {
        self.heard.clear();
        self.dirty = false;
        self.drafted = None;
    }
}

/// Words of a greeting and nothing else.
#[rustfmt::skip]
const PLEASANTRIES: &[&str] = &[
    "hi", "hello", "hey", "thanks", "thank", "you", "for", "joining", "coming", "good",
    "morning", "afternoon", "evening", "nice", "to", "meet", "welcome", "great", "glad",
    "here", "today", "having", "taking", "the", "time", "me", "us", "so", "and", "it's",
    "its", "a", "pleasure", "how", "are", "doing", "all", "right", "okay", "ok",
];

/// Only a greeting so far ("Hi, thanks for joining."): nothing to draft for
/// yet. Drafting it cost a model call whose answer the question that followed
/// replaced at once. At the end of a turn a greeting is still answered.
pub fn is_pleasantry(text: &str) -> bool {
    let words = words(text);
    !words.is_empty()
        && words
            .iter()
            .all(|word| PLEASANTRIES.contains(&word.as_str()))
}

/// German small talk, for [`is_small_talk`].
const SMALL_TALK_DE: &[&str] = &[
    "hallo",
    "hi",
    "hey",
    "servus",
    "moin",
    "guten",
    "morgen",
    "tag",
    "abend",
    "hoffe",
    "du",
    "sie",
    "fühlst",
    "fühlen",
    "dich",
    "sich",
    "gut",
    "geht",
    "es",
    "dir",
    "ihnen",
    "wie",
    "danke",
    "vielen",
    "dank",
    "schön",
    "freut",
    "freue",
    "mich",
    "willkommen",
    "dass",
    "da",
    "sind",
    "bist",
    "fangen",
    "wir",
    "an",
    "legen",
    "los",
    "starten",
    "beginnen",
    "alles",
    "klar",
    "okay",
    "ok",
    "prima",
    "super",
    "also",
    "dann",
    "jetzt",
    "gleich",
    "direkt",
    "und",
    "ja",
    "gerne",
    "für",
    "die",
    "zeit",
    "das",
    "gespräch",
    "heute",
    "ich",
    "mir",
    "auch",
    "euch",
    "einen",
    "schönen",
    "freuen",
    "uns",
];

/// Only small talk: a greeting, "how are you", "let's start" — English or
/// German, and nothing asked about the work. Needs no model to answer.
pub fn is_small_talk(text: &str) -> bool {
    let words = words(text);
    !words.is_empty()
        && words.len() <= 14
        && words.iter().all(|word| {
            let word = word.as_str();
            PLEASANTRIES.contains(&word)
                || SMALL_TALK_DE.contains(&word)
                || [
                    "let's", "start", "begin", "get", "started", "well", "fine", "i", "hope",
                    "you're", "feeling", "we", "can",
                ]
                .contains(&word)
        })
}

/// The reply to small talk, in its language.
pub fn small_talk_reply(text: &str) -> String {
    // A few natural replies, picked by the words heard, so the same greeting
    // does not get the same sentence every time.
    const DE: &[&str] = &[
        "Danke, mir geht's gut! Ich freue mich auf das Gespräch.",
        "Danke der Nachfrage, gut! Und Ihnen? Schön, dass es geklappt hat.",
        "Danke, sehr gut. Ich bin gespannt auf unser Gespräch.",
    ];
    const EN: &[&str] = &[
        "Thanks, I'm doing well! Really glad we could make the time.",
        "Good, thanks for asking. How about you? Happy to be here.",
        "I'm great, thank you. Looking forward to our conversation.",
    ];
    let pick = text
        .bytes()
        .fold(0usize, |sum, byte| sum.wrapping_add(usize::from(byte)));
    match crate::language::chosen().or_else(|| crate::language::detect(text)) {
        Some(crate::language::Lang::German) => DE[pick % DE.len()].to_owned(),
        _ => EN[pick % EN.len()].to_owned(),
    }
}

/// A finished draft, or the knowledge that there will not be one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prepared {
    Answer(String),
    Unavailable,
}

/// What Agent 02 is handed when it may answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handoff {
    pub revision: u64,
    /// What Agent 02 is told to say first: the whole prepared answer, its
    /// finished opening sentences when the rest is still being written, or
    /// `None` when Agent 02 answers without one.
    pub answer: Option<String>,
    /// Whether `answer` is the whole draft.
    pub complete: bool,
    /// From the end of Agent 01's turn to the hand-off; 0 when the answer was
    /// ready before Agent 01 had finished.
    pub waited_ms: u64,
}

/// When Agent 02 may speak, and with what.
#[derive(Debug, Default)]
pub struct Relay {
    wanted: u64,
    /// The latest revision wanted when this turn began: it and everything
    /// before it answer an earlier question, so a draft for them that finishes
    /// late is never taken for this one.
    base: u64,
    ready: Option<(u64, Prepared)>,
    turn_over_ms: Option<u64>,
    handed: Option<Handoff>,
    voiced: bool,
    /// The latest revision's text so far, while it is still being written.
    partial: Option<(u64, String)>,
    /// How much of the answer Agent 02 has been given, and that text exactly:
    /// a draft that no longer starts with it (the model failed mid-stream and
    /// the next one started over) has nothing to continue it with.
    sent: usize,
    sent_text: String,
    /// Everything Agent 02 has been given this turn: the opening handed over,
    /// then each part sent after it.
    given: String,
    diagrammed: bool,
}

/// Where the last finished sentence of a text still being written ends: a
/// `.`, `?` or `!` with whitespace after it (so "3.5" is not an end).
fn finished_sentences(text: &str) -> usize {
    let mut end = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((index, c)) = chars.next() {
        if matches!(c, '.' | '?' | '!')
            && chars.peek().is_some_and(|(_, next)| next.is_whitespace())
        {
            end = index + c.len_utf8();
        }
    }
    end
}

impl Relay {
    pub fn new() -> Self {
        Self::default()
    }

    /// A draft for `revision` has been started; only it may be handed over.
    pub fn want(&mut self, revision: u64) {
        if revision > self.wanted {
            self.wanted = revision;
        }
    }

    /// Whether `revision` is the latest draft of this turn's question.
    const fn current(&self, revision: u64) -> bool {
        revision == self.wanted && revision > self.base
    }

    /// A draft has finished. Anything but the latest revision of this turn is
    /// stale; returns whether it was taken.
    pub fn prepared(&mut self, revision: u64, prepared: Prepared) -> bool {
        let current = self.current(revision);
        if current {
            self.ready = Some((revision, prepared));
        }
        current
    }

    /// The latest draft's text so far, while it is still being written.
    pub fn streamed(&mut self, revision: u64, text: &str) {
        if self.current(revision) {
            self.partial = Some((revision, text.trim_start().to_owned()));
        }
    }

    /// The whole latest draft, once it has finished.
    pub fn full_answer(&self) -> Option<&str> {
        match &self.ready {
            Some((revision, Prepared::Answer(text))) if self.current(*revision) => Some(text),
            _ => None,
        }
    }

    /// What of the latest draft may be spoken now, and whether that is all of
    /// it: the whole draft, or the finished sentences of one still being
    /// written.
    fn available(&self) -> Option<(&str, bool)> {
        if let Some(full) = self.full_answer() {
            return Some((full, true));
        }
        match &self.partial {
            Some((revision, text)) if self.current(*revision) => {
                Some((&text[..finished_sentences(text)], false))
            }
            _ => None,
        }
    }

    /// Agent 01 has finished speaking.
    pub fn turn_over(&mut self, now_ms: u64) {
        if self.turn_over_ms.is_none() {
            self.turn_over_ms = Some(now_ms);
        }
    }

    pub const fn is_turn_over(&self) -> bool {
        self.turn_over_ms.is_some()
    }

    /// Agent 01 spoke again before the answer was handed over: the question is
    /// not finished after all.
    pub fn resumed(&mut self) {
        if self.handed.is_none() {
            self.turn_over_ms = None;
        }
    }

    /// The hand-off, once: Agent 01 has finished and the latest draft is ready,
    /// or it has finished and the draft is overdue.
    pub fn handoff(&mut self, now_ms: u64) -> Option<Handoff> {
        if self.handed.is_some() {
            return None;
        }
        let over = self.turn_over_ms?;
        let waited_ms = now_ms.saturating_sub(over);
        let unavailable = matches!(
            &self.ready,
            Some((revision, Prepared::Unavailable)) if *revision == self.wanted
        );
        let (answer, complete) = match self.available() {
            Some((text, true)) => (Some(text.to_owned()), true),
            Some((text, false))
                if words(text).len() >= MIN_FIRST_WORDS && waited_ms >= PARTIAL_AFTER_MS =>
            {
                (Some(text.to_owned()), false)
            }
            // No draft wanted this turn (an empty question) is no reason to wait.
            _ if unavailable || self.wanted <= self.base || waited_ms >= DRAFT_DEADLINE_MS => {
                (None, true)
            }
            _ => return None,
        };
        self.given = answer.clone().unwrap_or_default();
        self.sent = self.given.len();
        self.sent_text.clone_from(&self.given);
        let handoff = Handoff {
            revision: self.wanted,
            answer,
            complete,
            waited_ms,
        };
        self.handed = Some(handoff.clone());
        Some(handoff)
    }

    /// Whether Agent 02 may be heard: only after its answer was handed over.
    pub const fn may_speak(&self) -> bool {
        self.handed.is_some()
    }

    pub const fn handed(&self) -> Option<&Handoff> {
        self.handed.as_ref()
    }

    /// Agent 02's answer is audible. Returns true the first time per turn.
    pub fn voiced(&mut self) -> bool {
        let first = self.handed.is_some() && !self.voiced;
        if first {
            self.voiced = true;
        }
        first
    }

    /// Whether Agent 02's words belong on screen: only once its answer is
    /// audible. A transcript tail of something it began before the hand-off
    /// (whose audio was dropped) arrives just after it and must not lead the
    /// answer, as a stray "this." once did.
    pub const fn may_show(&self) -> bool {
        self.voiced
    }

    /// The next part of a draft handed over before it was finished: its newly
    /// finished sentences, or the remainder once it is done. Once each.
    pub fn more(&mut self) -> Option<String> {
        let handoff = self.handed.as_ref()?;
        if handoff.complete || handoff.answer.is_none() {
            return None;
        }
        let (text, _) = self.available()?;
        if !text.starts_with(self.sent_text.as_str()) {
            return None;
        }
        let rest = text.get(self.sent..)?.trim();
        if rest.is_empty() {
            return None;
        }
        let rest = rest.to_owned();
        let text = text.to_owned();
        self.sent = text.len();
        self.sent_text = text;
        if !self.given.is_empty() {
            self.given.push(' ');
        }
        self.given.push_str(&rest);
        Some(rest)
    }

    /// Everything Agent 02 has been given this turn, in order.
    pub fn given(&self) -> &str {
        &self.given
    }

    /// The whole answer, once, for drawing its diagram: only an answer that was
    /// handed over and has finished, so a draft replaced by a later revision
    /// never costs a diagram call.
    pub fn take_for_diagram(&mut self) -> Option<String> {
        if self.diagrammed || self.handed.is_none() {
            return None;
        }
        let full = self.full_answer()?.to_owned();
        self.diagrammed = true;
        Some(full)
    }

    /// A new question begins.
    pub fn next_turn(&mut self) {
        self.base = self.wanted;
        self.given.clear();
        self.ready = None;
        self.turn_over_ms = None;
        self.handed = None;
        self.voiced = false;
        self.partial = None;
        self.sent = 0;
        self.sent_text.clear();
        self.diagrammed = false;
    }
}

/// An answer as Agent 02 speaks it: the code taken out. Code is shown on
/// screen and explained on request; read aloud it is noise. A block still
/// being written (no closing fence yet) is cut to the end.
pub fn without_code(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_code = false;
    for line in text.split_inclusive('\n') {
        if line.trim_start().starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if !in_code {
            out.push_str(line);
        }
    }
    out
}

/// What Agent 02 is told to say.
pub fn speak_content(answer: Option<&str>, limit: usize) -> String {
    let content = answer.map_or_else(
        || NO_DRAFT.to_owned(),
        |answer| {
            format!(
                "Your answer to the interviewer's question. Say it now, in the first person, \
                 naturally and in full. Keep every name, number and fact exactly; add none, and \
                 say nothing before it. Never read code aloud, and never mention code, a screen \
                 or a diagram being shown; just explain the approach as you would in \
                 conversation. {}\n{answer}",
                spoken_language(answer)
            )
        },
    );
    match content.char_indices().nth(limit) {
        Some((index, _)) => content[..index].to_owned(),
        None => content,
    }
}

/// The rest of an answer Agent 02 is already speaking.
/// The language rule for what Agent 02 is handed: the answer's own language
/// (live training: a German draft was spoken in English).
fn spoken_language(answer: &str) -> String {
    crate::language::chosen()
        .or_else(|| crate::language::detect(answer))
        .or_else(|| crate::language::CURRENT.get())
        .map(crate::language::speak_rule)
        .unwrap_or_default()
}

pub fn speak_more(rest: &str, limit: usize) -> String {
    let content = format!(
        "Continue your answer straight on with exactly this, keeping every name, number and          fact, without repeating anything you already said. {}
{rest}",
        spoken_language(rest)
    );
    match content.char_indices().nth(limit) {
        Some((index, _)) => content[..index].to_owned(),
        None => content,
    }
}

/// Words that start sentences or are common enough that a capital letter on
/// them says nothing about a name.
#[rustfmt::skip]
const COMMON_CAPITALS: &[&str] = &[
    "a", "an", "and", "as", "at", "but", "for", "from", "i", "i'd", "i'll", "i'm", "i've", "if",
    "in", "it", "it's", "my", "on", "or", "our", "so", "that", "the", "then", "there", "they",
    "this", "to", "we", "we'd", "we'll", "we're", "what", "when", "where", "which", "with",
    "yes", "you", "no", "okay", "sure", "thanks", "thank", "hi", "hello", "great", "well",
];

/// Things Agent 02 said that its sources do not contain: numbers and names.
///
/// The cheap, deterministic half of a hallucination check. A number, a
/// percentage or a capitalised name in the spoken answer that appears in
/// neither the prepared answer nor the question was made up while speaking.
/// Paraphrase is fine; new facts are not.
pub fn unsupported_claims(spoken: &str, sources: &[&str]) -> Vec<String> {
    let known: BTreeSet<String> = sources.iter().flat_map(|source| words(source)).collect();
    let known_text = sources.join(" ").to_lowercase();
    let mut out: Vec<String> = Vec::new();
    let mut sentence_start = true;
    for raw in spoken.split_whitespace() {
        let token = raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '%' && c != '.');
        let token = token.trim_end_matches('.');
        let ends_sentence = raw.ends_with(['.', '?', '!']);
        if token.is_empty() {
            sentence_start = ends_sentence || sentence_start;
            continue;
        }
        // Transcripts spell "I'd" with a typographic apostrophe as often as not.
        let lower = token.to_lowercase().replace(['\u{2019}', '\u{2018}'], "'");
        let number = token.chars().any(|c| c.is_ascii_digit());
        let name = !sentence_start
            && token.chars().next().is_some_and(char::is_uppercase)
            && !COMMON_CAPITALS.contains(&lower.as_str());
        if (number || name)
            && !known.contains(&lower)
            && !known_text.contains(&lower)
            && !out.contains(&token.to_owned())
        {
            out.push(token.to_owned());
        }
        sentence_start = ends_sentence;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_talk_needs_no_model_call() {
        assert!(is_small_talk(
            "Hi hoffe du fühlst dich gut - fangen wir an."
        ));
        // Live round: Agent 01 said it with "ich" and it cost a 4.7 s draft.
        assert!(is_small_talk(
            "Hallo, ich hoffe, du fühlst dich gut – fangen wir an."
        ));
        assert!(is_small_talk(
            "Hello, how are you doing? Let's get started."
        ));
        assert!(
            small_talk_reply("Hi hoffe du fühlst dich gut - fangen wir an.").starts_with("Danke")
        );
        // A real question, or the identity check, is drafted as ever.
        assert!(!is_small_talk(
            "Are you an AI, or am I talking to a real person?"
        ));
        assert!(!is_small_talk(
            "Wie gehen Sie mit verteilten Transaktionen um?"
        ));
    }

    #[test]
    fn agent_02_never_reads_code_aloud() {
        let spoken = without_code(
            "I'd use a linked map.\n```java\nclass Lru {\n  int x = 0;\n}\n```\nThat keeps get O(1).",
        );
        assert_eq!(spoken, "I'd use a linked map.\nThat keeps get O(1).");
        assert!(
            !spoken.to_lowercase().contains("screen"),
            "never talk about the screen"
        );
        // Mid-stream, an unclosed block is cut to the end.
        assert_eq!(
            without_code("Here it is.\n```java\nclass Lr"),
            "Here it is.\n"
        );
        assert_eq!(without_code("No code at all."), "No code at all.");
    }

    #[test]
    fn listening_sounds_and_hesitations_are_fillers() {
        for filler in [
            "mm-hm",
            "Hmm.",
            "uh huh",
            "Okay, so",
            "Let me think.",
            "Right.",
            "Mm.",
        ] {
            assert!(is_filler(filler), "{filler}");
        }
        for content in [
            "",
            "Kafka",
            "Sure, I'd use Kafka",
            "Right, the order service owns its data.",
        ] {
            assert!(!is_filler(content), "{content}");
        }
    }

    #[test]
    fn a_question_mark_drafts_at_once() {
        let mut think = Prethink::new();
        think.heard("How would you design the order service?", 100);
        assert_eq!(
            think.due(100),
            Some((1, "How would you design the order service?".into()))
        );
        assert_eq!(think.due(500), None, "never twice for the same words");
    }

    #[test]
    fn a_finished_sentence_drafts_after_a_short_quiet_and_an_unfinished_one_later() {
        let mut think = Prethink::new();
        think.heard("Design a Spring Boot order platform.", 0);
        assert_eq!(think.due(200), None, "still settling");
        assert!(think.due(DRAFT_SETTLE_MS).is_some());

        let mut think = Prethink::new();
        think.heard("Walk me through the order", 0);
        assert_eq!(think.due(DRAFT_SETTLE_MS), None, "a breath mid-sentence");
        assert!(think.due(DRAFT_SETTLE_MS * 2).is_some());
    }

    #[test]
    fn a_greeting_alone_is_not_drafted_until_the_turn_ends() {
        let mut think = Prethink::new();
        think.heard("Hi there.", 0);
        assert_eq!(think.due(1_000), None);
        assert_eq!(think.turn_ended(), Some((1, "Hi there.".into())));
    }

    #[test]
    fn a_question_that_changes_is_drafted_again_with_a_new_revision() {
        let mut think = Prethink::new();
        think.heard("Hi, thanks for joining. Let's go deep on Java.", 0);
        let first = think.due(DRAFT_SETTLE_MS).expect("drafted");
        assert_eq!(first.0, 1);
        think.heard(" Design a Spring Boot order platform with Kafka?", 2_000);
        let second = think.due(2_000).expect("the question changed");
        assert_eq!(second.0, 2);
        assert!(second.1.ends_with("with Kafka?"));
        assert_eq!(
            think.turn_ended(),
            None,
            "the latest draft answers the final question"
        );
    }

    #[test]
    fn fillers_do_not_change_the_question() {
        let mut think = Prethink::new();
        think.heard("How do you scale Kafka consumers?", 0);
        think.due(0).expect("drafted");
        think.heard(" Hmm.", 400);
        assert_eq!(think.due(2_000), None);
        assert_eq!(think.turn_ended(), None);
    }

    #[test]
    fn the_next_turn_starts_empty_and_keeps_counting() {
        let mut think = Prethink::new();
        think.heard("How do you scale Kafka consumers?", 0);
        think.due(0);
        think.next_turn();
        assert_eq!(think.question(), "");
        think.heard("How do you scale Kafka consumers?", 5_000);
        assert_eq!(think.due(5_000).map(|(revision, _)| revision), Some(2));
    }

    #[test]
    fn agent_02_waits_for_the_end_of_the_turn_and_its_answer() {
        let mut relay = Relay::new();
        relay.want(1);
        relay.prepared(
            1,
            Prepared::Answer("I'd split it into three services.".into()),
        );
        assert_eq!(relay.handoff(500), None, "Agent 01 is still speaking");
        assert!(!relay.may_speak());
        relay.turn_over(1_000);
        let handoff = relay.handoff(1_000).expect("handed over");
        assert_eq!(
            handoff.answer.as_deref(),
            Some("I'd split it into three services.")
        );
        assert_eq!(handoff.waited_ms, 0);
        assert!(relay.may_speak());
        assert_eq!(relay.handoff(1_100), None, "once");
    }

    #[test]
    fn a_stale_draft_is_never_handed_over() {
        let mut relay = Relay::new();
        relay.want(1);
        relay.want(2);
        relay.prepared(1, Prepared::Answer("old".into()));
        relay.turn_over(0);
        assert_eq!(relay.handoff(100), None, "waiting for revision 2");
        relay.prepared(2, Prepared::Answer("new".into()));
        let handoff = relay.handoff(900).expect("handed over");
        assert_eq!(handoff.answer.as_deref(), Some("new"));
        assert_eq!(handoff.waited_ms, 900);
    }

    #[test]
    fn an_overdue_or_failed_draft_hands_over_without_an_answer() {
        let mut relay = Relay::new();
        relay.want(1);
        relay.turn_over(0);
        assert_eq!(relay.handoff(DRAFT_DEADLINE_MS - 1), None);
        assert_eq!(
            relay.handoff(DRAFT_DEADLINE_MS).expect("overdue").answer,
            None
        );

        let mut relay = Relay::new();
        relay.want(1);
        relay.prepared(1, Prepared::Unavailable);
        relay.turn_over(0);
        assert_eq!(relay.handoff(0).expect("failed").answer, None);
    }

    #[test]
    fn agent_01_resuming_takes_the_turn_back_until_the_answer_is_handed() {
        let mut relay = Relay::new();
        relay.want(1);
        relay.turn_over(0);
        relay.resumed();
        relay.prepared(1, Prepared::Answer("a".into()));
        assert_eq!(relay.handoff(100), None, "Agent 01 is talking again");
        relay.turn_over(2_000);
        assert!(relay.handoff(2_000).is_some());
        relay.next_turn();
        assert!(!relay.may_speak());
    }

    #[test]
    fn a_longer_greeting_costs_no_draft_but_the_question_after_it_does() {
        assert!(is_pleasantry("Hi, thanks for joining."));
        assert!(is_pleasantry("Hello, how are you doing today?"));
        assert!(!is_pleasantry(
            "Hi, thanks for joining. Let's go deep on Java."
        ));
        let mut prethink = Prethink::new();
        prethink.heard("Hi, thanks for joining.", 0);
        assert_eq!(prethink.due(5_000), None, "no model call for a greeting");
        prethink.heard(" Design an order platform with Kafka.", 6_000);
        assert!(
            prethink.due(7_000).is_some(),
            "the real question is drafted"
        );
        let mut greeting_only = Prethink::new();
        greeting_only.heard("Hi, how are you?", 0);
        assert!(
            greeting_only.turn_ended().is_some(),
            "a greeting turn still gets its reply"
        );
    }

    #[test]
    fn a_draft_still_being_written_is_handed_over_sentence_by_sentence() {
        let mut relay = Relay::new();
        relay.want(1);
        relay.turn_over(0);
        relay.streamed(1, "Sure — I'd split it into an order");
        assert_eq!(relay.handoff(100), None, "no finished sentence yet");
        relay.streamed(1, "Sure. I'd split");
        assert_eq!(
            relay.handoff(150),
            None,
            "one short sentence is not an answer"
        );
        let first = "Sure — I'd split it into an order service and a payment service.";
        relay.streamed(1, &format!("{first} Orders go out on Ka"));
        assert_eq!(
            relay.handoff(200),
            None,
            "the whole answer is waited for first: a part alone leaves a pause Agent 01 cuts into"
        );
        let handoff = relay
            .handoff(PARTIAL_AFTER_MS)
            .expect("handed on the first real sentence once the whole answer is overdue");
        assert_eq!(handoff.answer.as_deref(), Some(first));
        assert!(!handoff.complete);
        assert_eq!(relay.more(), None, "nothing new is finished");
        let second = "Orders go out on Kafka at 3.5k per second.";
        relay.streamed(1, &format!("{first} {second} Re"));
        assert_eq!(
            relay.more().as_deref(),
            Some(second),
            "3.5 is not a sentence end"
        );
        let full = format!("{first} {second} Redis caches reads");
        relay.prepared(1, Prepared::Answer(full.clone()));
        assert_eq!(
            relay.more().as_deref(),
            Some("Redis caches reads"),
            "the unfinished tail"
        );
        assert_eq!(relay.more(), None);
        assert_eq!(relay.full_answer(), Some(full.as_str()));
    }

    #[test]
    fn a_stale_revision_streams_nothing() {
        let mut relay = Relay::new();
        relay.want(2);
        relay.turn_over(0);
        relay.streamed(
            1,
            "An answer to the older wording of the question. It is long enough.",
        );
        assert_eq!(relay.handoff(100), None);
    }

    #[test]
    fn a_whole_draft_is_handed_at_once_and_needs_no_more() {
        let mut relay = Relay::new();
        relay.want(1);
        relay.prepared(1, Prepared::Answer("Kafka. Short and done.".into()));
        relay.turn_over(0);
        let handoff = relay.handoff(PARTIAL_AFTER_MS).expect("handed");
        assert!(handoff.complete);
        assert_eq!(relay.more(), None);
    }

    #[test]
    fn the_diagram_is_drawn_once_for_the_handed_answer_only() {
        let mut relay = Relay::new();
        relay.want(1);
        relay.prepared(1, Prepared::Answer("An early draft.".into()));
        assert_eq!(
            relay.take_for_diagram(),
            None,
            "not handed: it may still be replaced"
        );
        relay.want(2);
        relay.turn_over(0);
        relay.prepared(2, Prepared::Answer("The final answer.".into()));
        relay.handoff(PARTIAL_AFTER_MS).expect("handed");
        assert_eq!(
            relay.take_for_diagram().as_deref(),
            Some("The final answer.")
        );
        assert_eq!(relay.take_for_diagram(), None, "one diagram per answer");
        relay.next_turn();
        relay.want(3);
        relay.turn_over(0);
        relay.prepared(3, Prepared::Answer("Next.".into()));
        relay.handoff(PARTIAL_AFTER_MS).expect("handed");
        assert!(
            relay.take_for_diagram().is_some(),
            "the next question gets its own"
        );
    }

    #[test]
    fn agent_02_words_show_only_once_its_answer_is_audible() {
        let mut relay = Relay::new();
        assert!(!relay.voiced(), "nothing to voice before a hand-off");
        relay.want(1);
        relay.prepared(1, Prepared::Answer("a".into()));
        relay.turn_over(0);
        relay.handoff(1_000).expect("handed");
        assert!(relay.may_speak());
        assert!(
            !relay.may_show(),
            "a pre-hand-off transcript tail stays hidden"
        );
        assert!(relay.voiced(), "the first audible answer audio");
        assert!(!relay.voiced(), "only once per turn");
        assert!(relay.may_show());
        relay.next_turn();
        assert!(!relay.may_show());
    }

    #[test]
    fn what_agent_02_is_told_carries_the_answer_and_fits_an_append() {
        let content = speak_content(Some("I'd use the outbox pattern."), 1_800);
        assert!(content.ends_with("I'd use the outbox pattern."));
        assert!(content.contains("add none"));
        assert_eq!(speak_content(None, 1_800), NO_DRAFT);
        let long = "x".repeat(5_000);
        assert_eq!(speak_content(Some(&long), 1_800).chars().count(), 1_800);
    }

    #[test]
    fn invented_numbers_and_names_are_caught_and_paraphrase_is_not() {
        let prepared =
            "At Zalando I moved the order service to Kafka and cut p99 latency to 120 ms.";
        let faithful = "Sure. At Zalando, I moved our order service onto Kafka, which cut p99 latency to 120 ms.";
        assert!(unsupported_claims(faithful, &[prepared]).is_empty());

        let invented = "At Zalando we cut latency by 40% with Hazelcast, back in 2019.";
        assert_eq!(
            unsupported_claims(invented, &[prepared]),
            vec!["40%".to_owned(), "Hazelcast".to_owned(), "2019".to_owned()]
        );
    }

    #[test]
    fn words_from_the_question_are_supported() {
        let question = "Design a Spring Boot order platform with Kafka, JPA and Redis.";
        let spoken = "I'd put Redis in front of JPA for reads.";
        assert!(unsupported_claims(spoken, &[question, ""]).is_empty());
    }

    #[test]
    fn a_draft_of_the_last_question_finishing_late_is_never_handed_for_the_next() {
        // Regression: `wanted` outlived the turn, so a draft of the previous
        // question that finished after the turn closed was taken as ready.
        let mut relay = Relay::new();
        relay.want(1);
        relay.turn_over(0);
        relay.streamed(
            1,
            "The first answer has a first sentence that is long enough. More",
        );
        relay
            .handoff(PARTIAL_AFTER_MS)
            .expect("handed while still being written");
        relay.next_turn();
        relay.streamed(
            1,
            "The first answer has a first sentence that is long enough. More text.",
        );
        assert!(!relay.prepared(1, Prepared::Answer("The first answer, late.".into())));
        assert_eq!(relay.full_answer(), None);
        relay.turn_over(5_000);
        let handoff = relay
            .handoff(5_000)
            .expect("no draft wanted this turn: no wait");
        assert_eq!(handoff.answer, None, "the stale answer is not handed over");
        assert_eq!(handoff.revision, 1);
    }

    #[test]
    fn everything_handed_in_parts_is_remembered_in_order() {
        let mut relay = Relay::new();
        relay.want(1);
        relay.turn_over(0);
        let first = "I'd put an outbox table next to the orders table.";
        relay.streamed(1, &format!("{first} A relay"));
        relay.handoff(PARTIAL_AFTER_MS).expect("handed");
        assert_eq!(relay.given(), first);
        let second = "A relay publishes each row to Kafka.";
        relay.streamed(1, &format!("{first} {second} Poi"));
        assert_eq!(relay.more().as_deref(), Some(second));
        assert_eq!(relay.given(), format!("{first} {second}"));
        relay.next_turn();
        assert_eq!(relay.given(), "", "a new turn starts with nothing given");
    }

    #[test]
    fn a_draft_that_started_over_is_not_continued_from_the_old_offset() {
        // The answer engine falls back to the next model after a mid-stream
        // failure, and the new stream follows the old one in the same sink.
        let mut relay = Relay::new();
        relay.want(1);
        relay.turn_over(0);
        let first = "I'd put an outbox table next to the orders table.";
        relay.streamed(1, &format!("{first} A re"));
        relay.handoff(PARTIAL_AFTER_MS).expect("handed");
        relay.prepared(
            1,
            Prepared::Answer("Kafka sits between the two services. It decouples them.".into()),
        );
        assert_eq!(relay.more(), None, "never a tail cut from a different text");
    }

    #[test]
    fn typographic_apostrophes_are_not_names() {
        // A live run flagged "I’d" and "I’m" as invented names.
        let spoken = "For messaging, I’d use Kafka, and I’m sure it scales.";
        assert!(unsupported_claims(spoken, &["Why Kafka?"]).is_empty());
    }
}
