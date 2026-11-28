//! Learning how somebody speaks, and forgetting what they said.
//!
//! Two jobs that only look unrelated.
//!
//! The first is extraction: read a pile of the candidate's own answers and
//! derive properties that are stable *across* them — how long an answer runs,
//! whether the conclusion arrives first, how much of the vocabulary is domain
//! terminology, how a complex question gets split up. Stable across samples is
//! the whole requirement. Copying a memorable phrase out of one answer produces
//! a profile that makes every future answer sound like that one answer, which
//! is a more specific way of sounding generic.
//!
//! The second is [`defactualize`], and it is the safety half. A style example
//! that still says "at Deutsche Bahn we handled twenty million requests" is a
//! second evidence channel wearing a different hat: nothing in the prompt
//! machinery stops a model from reading a fact out of a section it was told was
//! about rhythm. So the facts are taken out before the example is ever
//! rendered — employers, projects, people, figures, money, dates and places
//! become neutral phrases — and what is left is the shape of the sentence,
//! which is the only part this module was ever entitled to.
//!
//! The original answer is untouched in the vault, where it is evidence and may
//! ground a claim. This produces the copy that may not.

use std::collections::BTreeMap;

use crate::config::VoiceConfig;

use super::profile::{
    now_ms, CandidateVoiceProfile, RangePreference, VoiceCategory, VoiceExample, VoiceSampleSource,
    VoiceTone, PROFILE_VERSION,
};

/// Technology and general vocabulary that is capitalised but is not a fact
/// about the candidate.
///
/// The de-factualiser generalises capitalised words it does not recognise, and
/// without this list "we moved the queue to Kafka" would lose the only word in
/// it that carries the technical register the example exists to demonstrate.
/// Naming a technology says nothing about where somebody worked; naming an
/// employer does, which is the line this list draws.
const KNOWN_TECHNICAL_NOUNS: &[&str] = &[
    "kafka",
    "rabbitmq",
    "postgres",
    "postgresql",
    "mysql",
    "mongodb",
    "redis",
    "elasticsearch",
    "opensearch",
    "cassandra",
    "dynamodb",
    "sqlite",
    "kubernetes",
    "docker",
    "terraform",
    "ansible",
    "linux",
    "windows",
    "macos",
    "java",
    "kotlin",
    "scala",
    "python",
    "rust",
    "go",
    "golang",
    "typescript",
    "javascript",
    "node",
    "react",
    "angular",
    "vue",
    "spring",
    "hibernate",
    "django",
    "flask",
    "rails",
    "grpc",
    "graphql",
    "rest",
    "json",
    "yaml",
    "sql",
    "nosql",
    "http",
    "https",
    "tcp",
    "tls",
    "api",
    "apis",
    "sdk",
    "cli",
    "ci",
    "cd",
    "aws",
    "gcp",
    "azure",
    "s3",
    "sns",
    "sqs",
    "lambda",
    "ec2",
    "eks",
    "gke",
    "prometheus",
    "grafana",
    "datadog",
    "opentelemetry",
    "jaeger",
    "kibana",
    "spark",
    "flink",
    "airflow",
    "hadoop",
    "snowflake",
    "databricks",
    "git",
    "github",
    "gitlab",
    "jira",
    "jenkins",
    "maven",
    "gradle",
    "npm",
    "cargo",
    "llm",
    "llms",
    "rag",
    "gpu",
    "cpu",
    "ram",
    "ssd",
    "dns",
    "cdn",
    "jwt",
    "oauth",
    "oidc",
    "saml",
    "ldap",
    "gdpr",
    "sla",
    "slo",
    "sre",
    "qa",
    "ui",
    "ux",
    "mvp",
    "crud",
    "orm",
    "acid",
    "cap",
    "tdd",
    "ddd",
    "agile",
    "scrum",
    "kanban",
];

/// Openings and connectives worth counting.
///
/// Not a list of good phrases — a list of *distinguishing* ones. Which of these
/// a person actually reaches for is most of what makes their explanations
/// recognisable, and which they never touch is worth knowing too.
const CANDIDATE_PHRASES: &[&str] = &[
    "the short answer is",
    "in practice",
    "in production",
    "the trade-off is",
    "the tradeoff is",
    "what i would do",
    "what i'd do",
    "the way i think about it",
    "it depends on",
    "the main thing is",
    "the real problem is",
    "the honest answer is",
    "at that point",
    "what actually happened",
    "the reason is",
    "so the first thing",
    "the second thing",
    "for example",
    "for instance",
    "in my experience",
    "the way we handled it",
    "that said",
    "the catch is",
    "worth saying",
    "the short version",
    "what mattered was",
    "the interesting part",
    "in the end",
];

/// Wording that reads as a language model rather than as a person.
///
/// Always avoided, whatever the samples say. The base answer prompt already
/// fights most of these; repeating them inside the voice section costs nothing
/// and covers the case where a voice example accidentally demonstrates one.
const MODEL_TELLS: &[&str] = &[
    "certainly",
    "great question",
    "that's a great question",
    "it's important to note",
    "it is important to note",
    "in today's fast-paced",
    "let's dive in",
    "delve into",
    "as an ai",
    "i hope this helps",
    "in conclusion",
    "to summarise",
    "to summarize",
    "overall, ",
    "firstly, ",
];

/// Formal connectives. Their presence raises formality; their total absence is
/// itself worth recording as something to avoid.
const FORMAL_CONNECTIVES: &[&str] = &[
    "furthermore",
    "moreover",
    "additionally",
    "consequently",
    "therefore",
    "thus",
    "nevertheless",
    "notwithstanding",
    "hence",
];

/// Informal markers. Their presence lowers formality.
const INFORMAL_MARKERS: &[&str] = &[
    "yeah",
    "kind of",
    "sort of",
    "pretty much",
    "a bit",
    "stuff",
    "basically",
    "honestly",
    "loads of",
    "a ton of",
];

/// Openings that delay the answer rather than giving it.
const HEDGED_OPENINGS: &[&str] = &[
    "well",
    "so",
    "i think",
    "i guess",
    "it depends",
    "that's a good",
    "that is a good",
    "great question",
    "basically",
    "um",
    "uh",
    "maybe",
    "possibly",
    "i suppose",
];

/// Words that qualify a claim rather than making it.
const QUALIFIERS: &[&str] = &[
    "usually",
    "generally",
    "typically",
    "tends to",
    "in most cases",
    "roughly",
    "about",
    "more or less",
    "probably",
];

/// Month names, so a date is recognised as a date rather than as a proper noun.
const MONTHS: &[&str] = &[
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

/// Prepositions that make the capitalised thing after them an organisation.
const EMPLOYER_PREPOSITIONS: &[&str] = &["at", "for", "with", "from", "joined", "left", "to"];

/// Verbs that follow a person rather than a thing.
///
/// The discriminator for a name at the start of a sentence, where capitalisation
/// says nothing on its own: "Sarah asked why we picked Kafka" and "Splitting the
/// write path helped" both begin with a capital, and only one of them begins
/// with somebody's name. A thing does not ask, insist or disagree.
const PERSON_VERBS: &[&str] = &[
    "asked",
    "said",
    "told",
    "wanted",
    "thought",
    "pushed",
    "argued",
    "insisted",
    "suggested",
    "disagreed",
    "agreed",
    "replied",
    "decided",
    "reviewed",
    "owned",
    "ran",
    "led",
    "joined",
    "left",
    "called",
    "wrote",
    "built",
    "objected",
    "escalated",
    "signed",
];

/// Words that already supply the article, so the replacement must not bring
/// another one.
///
/// Without this, "on the Atlas migration" becomes "on the that project
/// migration" — safe, and no longer a sentence anybody said.
const DETERMINERS: &[&str] = &[
    "the", "a", "an", "our", "their", "my", "its", "his", "her", "this", "that", "these", "those",
];

/// Words that are capitalised only because a sentence started.
///
/// Without this, "At Deutsche Bahn we…" reads as one three-word proper noun
/// beginning at "At" — which loses the preposition that says the name after it
/// is an employer, and replaces the whole phrase with the wrong generalisation.
const FUNCTION_WORDS: &[&str] = &[
    "a",
    "an",
    "the",
    "and",
    "but",
    "or",
    "so",
    "if",
    "as",
    "at",
    "by",
    "for",
    "from",
    "in",
    "into",
    "of",
    "on",
    "to",
    "with",
    "we",
    "i",
    "it",
    "they",
    "he",
    "she",
    "you",
    "this",
    "that",
    "these",
    "those",
    "there",
    "then",
    "when",
    "where",
    "what",
    "how",
    "why",
    "who",
    "which",
    "my",
    "our",
    "their",
    "his",
    "her",
    "its",
    "after",
    "before",
    "during",
    "while",
    "because",
    "since",
    "once",
    "every",
    "most",
    "some",
    "no",
    "not",
    "both",
    "each",
    "either",
    "neither",
    "our",
    "us",
    "me",
    "them",
    "was",
    "were",
    "is",
    "are",
    "be",
    "been",
    "had",
    "have",
    "has",
    "did",
    "do",
    "does",
    "will",
    "would",
    "should",
    "could",
    "can",
    "may",
    "might",
    "must",
    // The first-person contractions, which are capitalised wherever they
    // appear rather than only at the start of a sentence. Without them
    // "In production I'd split the write path" loses the "I'd" to the
    // proper-noun rule, and a style example about how somebody speaks stops
    // containing the pronoun they speak in.
    "i'd",
    "i've",
    "i'm",
    "i'll",
    "we'd",
    "we've",
    "we'll",
    "we're",
    "it's",
    "that's",
    "there's",
    "they're",
    "you're",
    "don't",
    "didn't",
    "doesn't",
    "isn't",
    "aren't",
    "wasn't",
    "weren't",
    "won't",
    "can't",
    "couldn't",
    "wouldn't",
    "shouldn't",
    "haven't",
    "hasn't",
    "hadn't",
];

/// Rebuild the profile from the samples it already holds.
///
/// Preserves the parts a person chose — whether voice is on, which language
/// this profile is for — and recomputes everything that is measured. The
/// examples themselves are carried through untouched: they are the record this
/// was derived from, and a rebuild that also edited them could not be checked
/// against anything.
pub fn rebuild(existing: &CandidateVoiceProfile, config: &VoiceConfig) -> CandidateVoiceProfile {
    let usable: Vec<&VoiceExample> = existing
        .usable_examples(config.min_example_words)
        .collect::<Vec<_>>();

    let mut profile = CandidateVoiceProfile {
        version: PROFILE_VERSION,
        enabled: existing.enabled,
        language: existing.language.clone(),
        examples: existing.examples.clone(),
        sample_count: existing.examples.len(),
        approved_sample_count: usable.len(),
        // Carried across rather than derived. Pace is measured from captures as
        // they close, not from the stored examples — an example keeps the words
        // and not the milliseconds — so a rebuild that took the default here
        // would silently forget every timing the profile had.
        pace: existing.pace,
        last_updated_at_ms: now_ms(),
        ..CandidateVoiceProfile::default()
    };

    if usable.is_empty() {
        // Nothing learned rather than a confident guess from nothing. An empty
        // profile renders no voice section at all, which is the same behaviour
        // the answer path had before this module existed.
        profile.confidence = 0.0;
        return profile;
    }

    let measured = measure(&usable);

    profile.preferred_answer_sentences =
        RangePreference::around(measured.sentences_per_answer.round() as usize, 1, 1, 8);
    profile.preferred_sentence_words =
        RangePreference::around(measured.words_per_sentence.round() as usize, 5, 4, 40);
    profile.directness = clamp_unit(measured.directness);
    profile.formality = clamp_unit(measured.formality);
    profile.technical_density = clamp_unit(measured.technical_density);
    profile.tone = tone_for(&measured, profile.preferred_answer_sentences.preferred);
    profile.explanation_patterns = patterns_for(&measured, profile.preferred_answer_sentences);
    profile
        .preferred_phrases
        .clone_from(&measured.preferred_phrases);
    profile.avoided_phrases = avoided_for(&measured);
    profile.confidence = confidence_for(&usable, &measured, config);

    profile
}

/// How alike the shape of these samples is, `0..=1`.
///
/// The same measure [`confidence_for`] uses for the profile as a whole, exposed
/// so that [`crate::training::readiness`] can ask it of one category's samples
/// rather than deriving a second, differently-behaved notion of consistency.
/// One person's answers agreeing with each other has to mean one thing.
///
/// Fewer than two samples is `1.0`: a single answer has nothing to disagree
/// with, and holding a category down for that would be counting its thinness
/// twice — coverage already does.
pub fn style_consistency(examples: &[&VoiceExample]) -> f32 {
    if examples.len() < 2 {
        return 1.0;
    }
    let sentences: Vec<f32> = examples
        .iter()
        .map(|example| split_sentences(example.answer.trim()).len() as f32)
        .collect();
    clamp_unit(1.0 - spread(&sentences))
}

/// One piece of text, on the axes a profile is built from.
///
/// The same measurer asked about a single answer rather than about a corpus.
/// It exists so that [`crate::training::improvement`] can say what somebody
/// changed about a proposed answer without a second, differently-behaved
/// notion of "formality" appearing in the training half of the application.
/// Specification §8's delta has to be measured on the axes the voice profile
/// actually learns from, or it would describe a difference nothing downstream
/// could act on.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TextMeasurement {
    pub words: usize,
    pub sentences: usize,
    pub words_per_sentence: f32,
    pub directness: f32,
    pub formality: f32,
    pub technical_density: f32,
    /// Hedges per sentence, `0..=1`: an opening that delays the answer, or a
    /// word that qualifies a claim rather than making it. Specification §10
    /// lists hedging among the linguistic axes, and a single answer is too
    /// short for the profile's own per-answer qualifier rate — which is either
    /// zero or one — to say anything.
    pub hedging: f32,
    /// Whether the first sentence answers rather than delaying.
    pub direct_opening: bool,
}

/// Measure one piece of text.
///
/// Empty text measures as nothing rather than as zero directness: an answer
/// nobody gave has no shape, and reporting one would put a fabricated
/// measurement into a delta.
pub fn measure_text(text: &str) -> TextMeasurement {
    let text = text.trim();
    if text.is_empty() {
        return TextMeasurement::default();
    }

    // The corpus measurer, given a corpus of one. Building a throwaway example
    // rather than duplicating the arithmetic is the whole point: a change to
    // how technical density is counted has to move both the profile and the
    // delta, or the two stop describing the same person.
    let example = VoiceExample {
        id: String::new(),
        category: VoiceCategory::General,
        question: String::new(),
        answer: text.to_owned(),
        source: VoiceSampleSource::SpokenTraining,
        approved: true,
        confidence: 1.0,
        created_at_ms: 0,
    };
    let measured = measure(&[&example]);
    let sentences = split_sentences(text);
    let lowered = text.to_lowercase();

    let hedged_openings = sentences
        .iter()
        .filter(|sentence| starts_hedged(sentence))
        .count();
    let qualifiers = QUALIFIERS
        .iter()
        .filter(|qualifier| lowered.contains(*qualifier))
        .count();

    TextMeasurement {
        words: text.split_whitespace().count(),
        sentences: sentences.len(),
        words_per_sentence: measured.words_per_sentence,
        directness: measured.directness,
        formality: measured.formality,
        technical_density: measured.technical_density,
        hedging: clamp_unit((hedged_openings + qualifiers) as f32 / sentences.len().max(1) as f32),
        direct_opening: sentences
            .first()
            .is_some_and(|first| is_direct_opening(first)),
    }
}

/// Which of the phrases the profile tracks this text actually uses.
///
/// [`CANDIDATE_PHRASES`]' own order, so two texts compared against each other
/// produce lists that line up. Exposed because specification §4.7 asks which
/// of a proposed answer's phrases survived into the candidate's own wording,
/// and the phrases worth asking that about are exactly the ones the profile
/// already counts.
pub fn phrases_in(text: &str) -> Vec<String> {
    let lowered = text.to_lowercase();
    CANDIDATE_PHRASES
        .iter()
        .filter(|phrase| lowered.contains(*phrase))
        .map(|phrase| (*phrase).to_owned())
        .collect()
}

/// Take the facts out of one answer, leaving its shape.
///
/// Deterministic and local. Section 12 of the specification allows a bounded
/// model-assisted pass during offline training, and deliberately forbids one on
/// the live path — so this is what runs, and it runs before an example is ever
/// put in a prompt rather than being trusted to a rule in the prompt text.
///
/// The replacements are ordinary English rather than redaction markers. If a
/// model echoes "a previous employer" the answer is vague; if it echoed
/// "\[REDACTED\]" the answer is unusable, and this text is read aloud.
pub fn defactualize(text: &str) -> String {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let mut out: Vec<String> = Vec::with_capacity(tokens.len());
    let mut index = 0usize;
    // A token is sentence-initial when the previous one ended a sentence. The
    // first capitalised word of a sentence carries no information about whether
    // it is a proper noun, so it is treated differently below.
    let mut sentence_start = true;

    while index < tokens.len() {
        let token = tokens[index];
        let (core, _) = split_trailing_punctuation(token);

        if core.is_empty() {
            out.push(token.to_owned());
            index += 1;
            continue;
        }

        if let Some((replacement, consumed)) = date_at(&tokens, index) {
            out.push(
                with_case(&replacement, sentence_start) + trailing_of(&tokens, index, consumed),
            );
            index += consumed;
            sentence_start = ends_sentence(tokens[index - 1]);
            continue;
        }

        if let Some((replacement, consumed)) = quantity_at(&tokens, index) {
            out.push(
                with_case(&replacement, sentence_start) + trailing_of(&tokens, index, consumed),
            );
            index += consumed;
            sentence_start = ends_sentence(tokens[index - 1]);
            continue;
        }

        if let Some((replacement, consumed)) = proper_noun_at(&tokens, index, sentence_start) {
            out.push(
                with_case(&replacement, sentence_start) + trailing_of(&tokens, index, consumed),
            );
            index += consumed;
            sentence_start = ends_sentence(tokens[index - 1]);
            continue;
        }

        out.push(token.to_owned());
        sentence_start = ends_sentence(token);
        index += 1;
    }

    out.join(" ")
}

/// Punctuation that came after the last token of a run, so the sentence still
/// ends where it did.
fn trailing_of<'a>(tokens: &[&'a str], start: usize, consumed: usize) -> &'a str {
    let last = tokens[start + consumed - 1];
    let (_, trailing) = split_trailing_punctuation(last);
    trailing
}

fn split_trailing_punctuation(token: &str) -> (&str, &str) {
    let end = token
        .rfind(|character: char| character.is_alphanumeric() || character == '%')
        .map_or(0, |position| {
            position + token[position..].chars().next().map_or(1, char::len_utf8)
        });
    token.split_at(end)
}

fn ends_sentence(token: &str) -> bool {
    token.ends_with('.') || token.ends_with('!') || token.ends_with('?')
}

fn with_case(replacement: &str, sentence_start: bool) -> String {
    if !sentence_start {
        return replacement.to_owned();
    }
    let mut characters = replacement.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + characters.as_str()
    })
}

/// A date, if one starts here. Returns the replacement and how many tokens it
/// covers.
fn date_at(tokens: &[&str], index: usize) -> Option<(String, usize)> {
    let (core, _) = split_trailing_punctuation(tokens[index]);
    let lowered = core.to_lowercase();

    if MONTHS.contains(&lowered.as_str()) {
        // "March 2019" and "March 3rd" are both one date.
        let consumed = if tokens
            .get(index + 1)
            .map(|next| split_trailing_punctuation(next).0)
            .is_some_and(|next| next.chars().any(|character| character.is_ascii_digit()))
        {
            2
        } else {
            1
        };
        return Some(("that period".to_owned(), consumed));
    }

    // A bare four-digit year. Anything else numeric is a quantity, not a date.
    if core.len() == 4 && core.chars().all(|character| character.is_ascii_digit()) {
        if let Ok(year) = core.parse::<u32>() {
            if (1900..=2099).contains(&year) {
                return Some(("that period".to_owned(), 1));
            }
        }
    }
    None
}

/// A figure, if one starts here.
fn quantity_at(tokens: &[&str], index: usize) -> Option<(String, usize)> {
    let (core, _) = split_trailing_punctuation(tokens[index]);
    let has_digit = core.chars().any(|character| character.is_ascii_digit());
    let money = core.starts_with('$') || core.starts_with('£') || core.starts_with('€');

    if !has_digit {
        return None;
    }
    // Identifiers that happen to contain a digit — p99, h2, s3 — are technical
    // vocabulary, not facts about the candidate. A quantity begins with its
    // number.
    if !core
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_digit() || first == '$' || first == '£' || first == '€')
    {
        return None;
    }

    if money {
        return Some(("a significant amount".to_owned(), 1));
    }
    if core.ends_with('%') {
        return Some(("a noticeable percentage".to_owned(), 1));
    }

    // A scale word belongs to the number in front of it.
    let scale = tokens
        .get(index + 1)
        .map(|next| split_trailing_punctuation(next).0.to_lowercase())
        .filter(|next| {
            matches!(
                next.as_str(),
                "million" | "billion" | "thousand" | "trillion" | "percent"
            )
        });

    match scale.as_deref() {
        Some("percent") => Some(("a noticeable percentage".to_owned(), 2)),
        Some(_) => {
            // "twenty million requests" reads as a count of something, so the
            // replacement takes the "of" the phrase now needs.
            let followed_by_noun = tokens.get(index + 2).is_some_and(|next| {
                let (core, _) = split_trailing_punctuation(next);
                !core.is_empty()
                    && core.chars().all(char::is_alphabetic)
                    && !core.eq_ignore_ascii_case("of")
            });
            let replacement = if followed_by_noun {
                "a large number of"
            } else {
                "a large number"
            };
            Some((replacement.to_owned(), 2))
        }
        None => Some(("a specific figure".to_owned(), 1)),
    }
}

/// A proper noun run, if one starts here.
///
/// Everything capitalised that is not a recognised technology is generalised.
/// That is deliberately blunt in the safe direction: losing a product name from
/// a style example costs nothing, and keeping an employer name in one is the
/// failure this whole function exists to prevent.
fn proper_noun_at(tokens: &[&str], index: usize, sentence_start: bool) -> Option<(String, usize)> {
    let mut length = 0usize;
    while let Some(token) = tokens.get(index + length) {
        let (core, _) = split_trailing_punctuation(token);
        if !is_proper_noun_token(core) {
            break;
        }
        length += 1;
        if ends_sentence(token) {
            break;
        }
    }

    if length == 0 {
        return None;
    }

    let word_after = tokens
        .get(index + length)
        .map(|token| split_trailing_punctuation(token).0.to_lowercase());
    let is_person = word_after
        .as_deref()
        .is_some_and(|word| PERSON_VERBS.contains(&word));

    // A single capitalised word at the start of a sentence is usually just the
    // sentence starting: "Splitting the write path helped" is not a name. Two
    // or more is a name, and so is one that goes on to ask, insist or disagree.
    if sentence_start && length < 2 && !is_person {
        return None;
    }

    let previous = index
        .checked_sub(1)
        .and_then(|before| tokens.get(before))
        .map(|token| split_trailing_punctuation(token).0.to_lowercase());
    let is_employer = previous
        .as_deref()
        .is_some_and(|word| EMPLOYER_PREPOSITIONS.contains(&word));
    // "on the Atlas migration" already has its article; a replacement that
    // brings a second one produces "on the that project migration".
    let determined = previous
        .as_deref()
        .is_some_and(|word| DETERMINERS.contains(&word));

    let replacement = match (is_person, is_employer, determined) {
        (true, _, true) => "colleague",
        (true, _, false) => "a colleague",
        (_, true, _) => "a previous employer",
        (_, false, true) => "project",
        (_, false, false) => "that project",
    };
    Some((replacement.to_owned(), length))
}

fn is_proper_noun_token(core: &str) -> bool {
    let mut characters = core.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    if !first.is_uppercase() {
        return false;
    }
    if core.len() == 1 {
        // "I", and initials.
        return false;
    }
    let bare = core.to_lowercase();
    let bare = bare.trim_end_matches("'s");
    if FUNCTION_WORDS.contains(&bare) {
        return false;
    }
    if KNOWN_TECHNICAL_NOUNS.contains(&bare) {
        return false;
    }
    core.chars()
        .all(|character| character.is_alphanumeric() || character == '\'' || character == '-')
}

/// Everything measured across the sample set.
#[derive(Debug, Default)]
struct Measurements {
    sentences_per_answer: f32,
    words_per_sentence: f32,
    short_sentence_rate: f32,
    contraction_rate: f32,
    first_person_rate: f32,
    directness: f32,
    formality: f32,
    technical_density: f32,
    qualifier_rate: f32,
    example_rate: f32,
    tradeoff_rate: f32,
    production_rate: f32,
    enumeration_rate: f32,
    sentence_count_spread: f32,
    preferred_phrases: Vec<String>,
    unused_formal_connectives: Vec<String>,
}

fn measure(examples: &[&VoiceExample]) -> Measurements {
    let mut measured = Measurements::default();
    let count = examples.len() as f32;

    let mut total_sentences = 0f32;
    let mut total_words = 0usize;
    let mut total_sentence_units = 0usize;
    let mut short_sentences = 0usize;
    let mut contractions = 0usize;
    let mut first_person = 0usize;
    let mut technical_tokens = 0usize;
    let mut direct_openings = 0usize;
    let mut formal_hits = 0usize;
    let mut informal_hits = 0usize;
    let mut qualifier_answers = 0usize;
    let mut example_answers = 0usize;
    let mut tradeoff_answers = 0usize;
    let mut production_answers = 0usize;
    let mut enumerating_answers = 0usize;
    let mut sentence_counts: Vec<f32> = Vec::with_capacity(examples.len());
    let mut phrase_hits: BTreeMap<&str, usize> = BTreeMap::new();

    for example in examples {
        let answer = example.answer.trim();
        let lowered = answer.to_lowercase();
        let sentences = split_sentences(answer);
        let words: Vec<&str> = answer.split_whitespace().collect();

        sentence_counts.push(sentences.len() as f32);
        total_sentences += sentences.len() as f32;
        total_words += words.len();
        total_sentence_units += sentences.len().max(1);
        short_sentences += sentences
            .iter()
            .filter(|sentence| sentence.split_whitespace().count() <= 8)
            .count();

        for word in &words {
            let bare = word.trim_matches(|character: char| !character.is_alphanumeric());
            let lowered_word = bare.to_lowercase();
            if is_contraction(&lowered_word) {
                contractions += 1;
            }
            if matches!(
                lowered_word.as_str(),
                "i" | "we" | "my" | "our" | "me" | "us" | "i'd" | "i've" | "we've" | "i'm"
            ) {
                first_person += 1;
            }
            if is_technical_token(bare) {
                technical_tokens += 1;
            }
        }

        if let Some(first) = sentences.first() {
            if is_direct_opening(first) {
                direct_openings += 1;
            }
        }

        for phrase in CANDIDATE_PHRASES {
            if lowered.contains(phrase) {
                *phrase_hits.entry(phrase).or_default() += 1;
            }
        }
        formal_hits += FORMAL_CONNECTIVES
            .iter()
            .filter(|connective| lowered.contains(*connective))
            .count();
        informal_hits += INFORMAL_MARKERS
            .iter()
            .filter(|marker| lowered.contains(*marker))
            .count();
        if QUALIFIERS.iter().any(|word| lowered.contains(word)) {
            qualifier_answers += 1;
        }
        if lowered.contains("for example") || lowered.contains("for instance") {
            example_answers += 1;
        }
        if lowered.contains("trade-off")
            || lowered.contains("tradeoff")
            || lowered.contains("versus")
        {
            tradeoff_answers += 1;
        }
        if lowered.contains("in production") || lowered.contains("in practice") {
            production_answers += 1;
        }
        if lowered.contains("two things")
            || lowered.contains("first")
            || lowered.contains("the second")
        {
            enumerating_answers += 1;
        }
    }

    let sentence_units = total_sentence_units as f32;
    measured.sentences_per_answer = total_sentences / count;
    measured.words_per_sentence = total_words as f32 / sentence_units;
    measured.short_sentence_rate = short_sentences as f32 / sentence_units;
    measured.contraction_rate = contractions as f32 / total_words.max(1) as f32;
    measured.first_person_rate = first_person as f32 / total_words.max(1) as f32;
    measured.directness = direct_openings as f32 / count;
    measured.technical_density =
        clamp_unit((technical_tokens as f32 / total_words.max(1) as f32) / 0.18);
    measured.qualifier_rate = qualifier_answers as f32 / count;
    measured.example_rate = example_answers as f32 / count;
    measured.tradeoff_rate = tradeoff_answers as f32 / count;
    measured.production_rate = production_answers as f32 / count;
    measured.enumeration_rate = enumerating_answers as f32 / count;
    measured.sentence_count_spread = spread(&sentence_counts);

    // Formality: contractions and colloquialisms pull it down, formal
    // connectives push it up. Centred at 0.5 so a sample set with neither reads
    // as ordinary professional speech rather than as either extreme.
    let informal_pressure = clamp_unit(measured.contraction_rate / 0.05) * 0.35
        + clamp_unit(informal_hits as f32 / count) * 0.2;
    let formal_pressure = clamp_unit(formal_hits as f32 / count) * 0.3;
    measured.formality = clamp_unit(0.55 - informal_pressure + formal_pressure);

    let mut ranked: Vec<(&str, usize)> = phrase_hits.into_iter().collect();
    // Frequency first, then alphabetical, so a rebuild over the same samples
    // produces the same profile rather than a differently ordered one.
    ranked.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(right.0)));
    measured.preferred_phrases = ranked
        .into_iter()
        .filter(|(_, hits)| *hits > 0)
        .take(8)
        .map(|(phrase, _)| (*phrase).to_owned())
        .collect();

    let corpus = examples
        .iter()
        .map(|example| example.answer.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ");
    measured.unused_formal_connectives = FORMAL_CONNECTIVES
        .iter()
        .filter(|connective| !corpus.contains(*connective))
        .map(|connective| (*connective).to_owned())
        .collect();

    measured
}

/// Standard deviation over the mean, or zero for a single sample.
///
/// Relative rather than absolute, because a two-sentence spread means something
/// different for somebody who answers in three sentences than for somebody who
/// answers in twelve.
fn spread(values: &[f32]) -> f32 {
    if values.len() < 2 {
        return 0.0;
    }
    let mean = values.iter().sum::<f32>() / values.len() as f32;
    if mean <= f32::EPSILON {
        return 0.0;
    }
    let variance = values
        .iter()
        .map(|value| (value - mean).powi(2))
        .sum::<f32>()
        / values.len() as f32;
    variance.sqrt() / mean
}

fn split_sentences(text: &str) -> Vec<&str> {
    text.split(['.', '!', '?'])
        .map(str::trim)
        .filter(|sentence| !sentence.is_empty())
        .collect()
}

fn is_contraction(word: &str) -> bool {
    // The apostrophe is stripped by the caller's trim, so this matches the
    // joined forms as they arrive.
    const ENDINGS: &[&str] = &["nt", "ve", "ll", "re", "dont", "cant", "wont", "im", "id"];
    matches!(
        word,
        "dont" | "cant" | "wont" | "im" | "id" | "ive" | "youre" | "thats" | "its"
    ) || ENDINGS
        .iter()
        .any(|ending| word.len() > ending.len() + 1 && word.ends_with(ending))
}

fn is_technical_token(word: &str) -> bool {
    if word.len() < 2 {
        return false;
    }
    let lowered = word.to_lowercase();
    if KNOWN_TECHNICAL_NOUNS.contains(&lowered.as_str()) {
        return true;
    }
    // p99, h2, gpt4: a letter run followed by digits is nearly always a
    // technical identifier rather than a quantity.
    let has_letter = word.chars().any(char::is_alphabetic);
    let has_digit = word.chars().any(|character| character.is_ascii_digit());
    if has_letter && has_digit {
        return true;
    }
    // An acronym, in the length band where acronyms actually live.
    if word.len() <= 5 && word.chars().all(|character| character.is_ascii_uppercase()) {
        return true;
    }
    // snake_case or a dotted path.
    word.contains('_') || (word.contains('.') && has_letter && !word.ends_with('.'))
}

/// Whether a sentence opens with wording that delays rather than answers.
fn starts_hedged(sentence: &str) -> bool {
    let lowered = sentence.trim().to_lowercase();
    HEDGED_OPENINGS
        .iter()
        .any(|hedge| lowered.starts_with(hedge))
}

/// Whether an answer starts by answering.
fn is_direct_opening(sentence: &str) -> bool {
    if sentence.split_whitespace().count() > 26 {
        return false;
    }
    !starts_hedged(sentence)
}

fn tone_for(measured: &Measurements, preferred_sentences: usize) -> VoiceTone {
    if measured.directness >= 0.65 && preferred_sentences <= 3 {
        return VoiceTone::ExecutiveConcise;
    }
    if measured.technical_density >= 0.6 && preferred_sentences >= 4 {
        return VoiceTone::TechnicalDetailed;
    }
    if measured.formality >= 0.55 && measured.directness >= 0.5 {
        return VoiceTone::DirectProfessional;
    }
    VoiceTone::ConversationalProfessional
}

/// The derived observations, as short lines a person and a model can both read.
///
/// Behaviour only. Nothing here says what kind of person the candidate is; it
/// says what their sentences do, which is the only thing a sample of speech
/// actually evidences.
fn patterns_for(measured: &Measurements, sentences: RangePreference) -> Vec<String> {
    let mut patterns = Vec::new();

    if measured.directness >= 0.6 {
        patterns.push("answers directly in the first sentence".to_owned());
    } else if measured.directness <= 0.35 {
        patterns.push("sets up the problem briefly before answering it".to_owned());
    }
    if measured.enumeration_rate >= 0.4 {
        patterns.push("splits a complex question into separate concerns".to_owned());
    }
    if measured.production_rate >= 0.3 {
        patterns.push("names the production implication before naming tools".to_owned());
    }
    if measured.tradeoff_rate >= 0.3 {
        patterns.push("gives one concrete trade-off rather than listing alternatives".to_owned());
    }
    if measured.example_rate >= 0.3 {
        patterns.push("reaches for a concrete example rather than an abstraction".to_owned());
    }
    if measured.qualifier_rate >= 0.5 {
        patterns.push("qualifies a claim rather than overstating it".to_owned());
    }
    if measured.short_sentence_rate >= 0.3 {
        patterns.push("uses short emphatic sentences".to_owned());
    }
    if measured.first_person_rate >= 0.03 {
        patterns
            .push("speaks in the first person about work rather than in the abstract".to_owned());
    }
    patterns.push(format!(
        "normally stops after {} sentences",
        sentences.preferred
    ));
    patterns
}

fn avoided_for(measured: &Measurements) -> Vec<String> {
    let mut avoided: Vec<String> = MODEL_TELLS
        .iter()
        .map(|tell| (*tell).trim().to_owned())
        .collect();
    // A connective this person has never once used reads as somebody else
    // talking, so it is worth naming alongside the model tells.
    avoided.extend(measured.unused_formal_connectives.iter().cloned());
    avoided.sort();
    avoided.dedup();
    avoided
}

/// How much of this profile is actually believed.
///
/// Three things, and they fail independently. Volume is weighted by source, so
/// a profile built from approved generated answers cannot reach the same
/// confidence as one built from recorded speech. Coverage asks whether more
/// than one kind of question is represented, because a profile that has only
/// ever seen behavioural answers knows nothing about how this person explains a
/// system. Consistency asks whether the samples agree with each other at all.
fn confidence_for(
    examples: &[&VoiceExample],
    measured: &Measurements,
    config: &VoiceConfig,
) -> f32 {
    let weighted: f32 = examples
        .iter()
        .map(|example| example.source.weight() * clamp_unit(example.confidence))
        .sum();
    let target = (config.min_samples.max(1) * 2) as f32;
    let volume = clamp_unit(weighted / target);

    let distinct = VoiceCategory::ALL
        .iter()
        .filter(|category| {
            examples
                .iter()
                .any(|example| example.category == **category)
        })
        .count();
    let coverage = clamp_unit(distinct as f32 / 4.0);

    let consistency = clamp_unit(1.0 - measured.sentence_count_spread);

    clamp_unit(0.55 * volume + 0.25 * coverage + 0.20 * consistency)
}

fn clamp_unit(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice::profile::VoiceSampleSource;

    fn example(category: VoiceCategory, answer: &str) -> VoiceExample {
        VoiceExample {
            id: format!("vx_{}", answer.len()),
            category,
            question: "How did you handle it?".to_owned(),
            answer: answer.to_owned(),
            source: VoiceSampleSource::SpokenTraining,
            approved: true,
            confidence: 0.9,
            created_at_ms: 1,
        }
    }

    #[test]
    fn an_employer_and_a_metric_do_not_survive_de_factualisation() {
        // The example from section 12 of the specification, which is the whole
        // reason this function exists.
        let styled = defactualize(
            "At Deutsche Bahn we handled around 20 million requests per day, so I first \
             separated the hot path from the reporting path.",
        );

        assert!(!styled.contains("Deutsche"), "{styled}");
        assert!(!styled.contains("Bahn"), "{styled}");
        assert!(!styled.contains("20"), "{styled}");
        assert!(!styled.contains("million"), "{styled}");
        // And the shape survives, which is the only reason to keep the example.
        assert!(styled.contains("separated the hot path from the reporting path"));
        assert!(styled.contains("a previous employer"));
    }

    #[test]
    fn technology_names_survive_because_they_are_not_personal_facts() {
        let styled = defactualize("We moved the queue from RabbitMQ to Kafka and kept Postgres.");
        assert!(styled.contains("RabbitMQ"), "{styled}");
        assert!(styled.contains("Kafka"), "{styled}");
        assert!(styled.contains("Postgres"), "{styled}");
    }

    #[test]
    fn figures_money_percentages_and_dates_all_go() {
        let styled = defactualize(
            "In 2019 we cut p99 from 410ms to 74ms, saved $2m, and improved conversion by 12%.",
        );
        for fact in ["2019", "410", "74", "$2m", "12%"] {
            assert!(!styled.contains(fact), "{fact} survived in: {styled}");
        }
        // p99 is an identifier rather than a quantity, and it is the kind of
        // word that makes the example read as this person's technical register.
        assert!(styled.contains("p99"), "{styled}");
    }

    #[test]
    fn a_sentence_starting_with_a_name_still_loses_the_name() {
        let styled = defactualize("Deutsche Bahn was the first place I ran this.");
        assert!(!styled.contains("Deutsche"), "{styled}");
        assert!(
            styled.starts_with("That project") || styled.starts_with("A previous employer"),
            "the replacement must be capitalised at the start of a sentence: {styled}"
        );
    }

    #[test]
    fn a_first_person_contraction_is_not_mistaken_for_a_name() {
        // "I'd" is capitalised wherever it appears, so the proper-noun rule
        // would take it — and a style example that has lost the pronoun the
        // candidate speaks in is no longer an example of how they speak.
        for original in [
            "In production I'd split the write path first.",
            "We ran it for a year and I've never regretted the rollback.",
            "I'm not sure that is the trade-off you actually have.",
        ] {
            assert_eq!(
                defactualize(original),
                original,
                "a contraction must survive redaction"
            );
        }
    }

    /// Prints what the redactor does to realistic answers.
    ///
    /// Not an assertion — a way to look at the output, because the failure mode
    /// this function has is producing something technically safe and unreadable,
    /// and no assertion catches that.
    #[test]
    #[ignore = "prints redactions for inspection"]
    fn show_redactions() {
        for original in [
            "At Deutsche Bahn we handled around 20 million requests per day, so I first separated the hot path from the reporting path.",
            "I led a team of six on the Atlas migration and we shipped it in March 2021.",
            "In production I'd put the version in the Redis key rather than invalidating anything.",
            "We cut p99 from 410ms to 74ms after moving the reporting queries off the primary.",
            "Sarah asked why we picked Kafka over RabbitMQ, and the honest answer is ordering.",
        ] {
            println!("--
{original}
{}", defactualize(original));
        }
    }

    #[test]
    fn a_replacement_does_not_bring_a_second_article() {
        // "on the Atlas migration" becoming "on the that project migration" is
        // safe and is no longer a sentence anybody said, which defeats the
        // point of keeping the example.
        let styled = defactualize("I led a team of six on the Atlas migration.");

        assert!(!styled.contains("Atlas"), "{styled}");
        assert!(!styled.contains("the that"), "{styled}");
        assert!(styled.contains("the project migration"), "{styled}");
    }

    #[test]
    fn a_name_at_the_start_of_a_sentence_is_still_a_name() {
        // Capitalisation says nothing at the start of a sentence, so the
        // discriminator is what the word goes on to do. A thing does not ask.
        let named = defactualize("Sarah asked why we picked Kafka over RabbitMQ.");
        assert!(!named.contains("Sarah"), "{named}");
        assert!(named.starts_with("A colleague asked"), "{named}");

        // And an ordinary sentence that happens to start with a capital is left
        // exactly alone, which is the reason the rule is this narrow.
        for ordinary in [
            "Splitting the write path helped more than any query tuning did.",
            "Caching the rendered page removed most of the load.",
            "Testing the failure path is what actually found it.",
        ] {
            assert_eq!(defactualize(ordinary), ordinary);
        }
    }

    #[test]
    fn an_ordinary_sentence_is_left_alone() {
        let original = "I would keep the hot path off the reporting database.";
        assert_eq!(defactualize(original), original);
    }

    #[test]
    fn a_profile_with_no_usable_samples_learns_nothing_and_says_so() {
        let config = VoiceConfig::default();
        let empty = CandidateVoiceProfile::default();
        let built = rebuild(&empty, &config);

        assert!(built.confidence.abs() < f32::EPSILON);
        assert!(built.explanation_patterns.is_empty());
        assert_eq!(built.approved_sample_count, 0);
    }

    #[test]
    fn short_direct_answers_produce_a_direct_concise_profile() {
        let profile = CandidateVoiceProfile {
            examples: vec![
                example(
                    VoiceCategory::Tradeoff,
                    "Kafka, because the ordering guarantee is the thing we actually needed. The \
                     trade-off is operational weight, and we could carry it.",
                ),
                example(
                    VoiceCategory::SystemDesign,
                    "Split the write path from the read path first. In production the reporting \
                     queries are what fall over, and they do not need to be consistent.",
                ),
                example(
                    VoiceCategory::TechnicalExplanation,
                    "Cache invalidation is the hard part. In practice we made the key carry the \
                     version so a stale read was impossible.",
                ),
            ],
            ..CandidateVoiceProfile::default()
        };

        let built = rebuild(&profile, &VoiceConfig::default());

        built.validate().expect("a derived profile must be valid");
        assert!(built.directness >= 0.6, "{}", built.directness);
        assert!(built.preferred_answer_sentences.preferred <= 3);
        assert!(built.confidence > 0.0);
        assert!(built
            .explanation_patterns
            .iter()
            .any(|pattern| pattern.contains("answers directly")));
        assert!(built
            .preferred_phrases
            .iter()
            .any(|phrase| phrase == "in practice"));
    }

    #[test]
    fn approved_generated_answers_reach_less_confidence_than_recorded_speech() {
        // The feedback loop, measured. Identical text, different source: the
        // profile built from generated answers must be less sure of itself.
        let answers = [
            (
                VoiceCategory::Tradeoff,
                "Kafka, because ordering mattered more than throughput here. The trade-off is \
                 operational weight and we could carry it.",
            ),
            (
                VoiceCategory::SystemDesign,
                "Separate the write path from the read path. In production the reporting queries \
                 are what fall over.",
            ),
            (
                VoiceCategory::Behavioral,
                "I asked what they were optimising for. Once that was on the table the \
                 disagreement mostly evaporated.",
            ),
        ];

        let build = |source: VoiceSampleSource| {
            let profile = CandidateVoiceProfile {
                examples: answers
                    .iter()
                    .map(|(category, answer)| VoiceExample {
                        source,
                        ..example(*category, answer)
                    })
                    .collect(),
                ..CandidateVoiceProfile::default()
            };
            rebuild(&profile, &VoiceConfig::default()).confidence
        };

        assert!(
            build(VoiceSampleSource::SpokenTraining)
                > build(VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer)
        );
    }

    #[test]
    fn model_tells_are_always_avoided_whatever_the_samples_say() {
        let profile = CandidateVoiceProfile {
            examples: vec![example(
                VoiceCategory::General,
                "Certainly, that's a great question. It's important to note that caching helps.",
            )],
            ..CandidateVoiceProfile::default()
        };
        let built = rebuild(&profile, &VoiceConfig::default());

        assert!(built
            .avoided_phrases
            .iter()
            .any(|phrase| phrase == "certainly"));
        assert!(built
            .avoided_phrases
            .iter()
            .any(|phrase| phrase.contains("important to note")));
    }

    #[test]
    fn rebuilding_the_same_samples_twice_produces_the_same_profile() {
        // Ordering that depends on hash iteration would make the panel's numbers
        // move for no reason, and make every test of this file flaky.
        let profile = CandidateVoiceProfile {
            examples: vec![
                example(
                    VoiceCategory::Career,
                    "I moved because the interesting problem had been solved. In practice the \
                     next two years would have been maintenance.",
                ),
                example(
                    VoiceCategory::Leadership,
                    "I asked the architect what they were optimising for. The trade-off was \
                     never actually about the framework.",
                ),
            ],
            ..CandidateVoiceProfile::default()
        };

        let first = rebuild(&profile, &VoiceConfig::default());
        let second = rebuild(&profile, &VoiceConfig::default());

        assert_eq!(first.preferred_phrases, second.preferred_phrases);
        assert_eq!(first.avoided_phrases, second.avoided_phrases);
        assert_eq!(first.explanation_patterns, second.explanation_patterns);
        assert!((first.confidence - second.confidence).abs() < f32::EPSILON);
    }
}
