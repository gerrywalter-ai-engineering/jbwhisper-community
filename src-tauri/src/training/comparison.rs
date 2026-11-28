//! What the candidate did with the text they were given.
//!
//! Two different questions, answered two different ways, and the difference is
//! the whole design of this module.
//!
//! **A reading is a string measurement.** The candidate was asked to say these
//! exact words; either a word came out or it did not. Coverage, omissions and
//! additions are an alignment of the spoken content words against the source's,
//! and there is nothing for a model to judge — asking one whether a passage was
//! read faithfully would be slower, less consistent, and wrong more often than
//! counting.
//!
//! **A paraphrase is a semantic judgement.** "Starts with the conclusion",
//! "adds an example", "drops the formal wording" — specification §4.6's
//! transformation patterns — are statements about meaning, and standing rule 11
//! forbids a keyword table standing in for one. So the named patterns come from
//! a model, one call per paraphrase, and the deterministic half (how much
//! shorter the spoken version is) is measured here beside it.
//!
//! A failed call is an empty list of patterns. The capture is still kept, the
//! measurement is still taken, and the sample still teaches the voice profile:
//! the reason a paraphrase is worth capturing is the recording, and a naming
//! exercise that failed must not be able to lose it.

use serde::Deserialize;
use serde_json::json;

use crate::config::{AppConfig, ModelRole};
use crate::llm::{ChatMessage, ChatRequest, JsonSchema, LlmClient};
use crate::secrets::SecretStore;

/// How faithfully a passage was read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReadingComparison {
    /// The share of the source's content words that were actually spoken,
    /// 0..=1.
    pub coverage: f32,
    /// Source content words that never arrived.
    pub omissions: usize,
    /// Spoken content words that were not in the source.
    pub additions: usize,
}

/// Compare what was said with what was in front of them.
///
/// Aligned rather than counted: the longest common subsequence of the two
/// content-word sequences, so a clause skipped in the middle costs exactly the
/// words in that clause, and a word said twice is one match and one addition.
/// Order matters, which is what makes "they skipped a clause" and "they read it
/// in a different order" different results.
pub fn compare_reading(source: &str, spoken: &str) -> ReadingComparison {
    let source_words = content_words(source);
    let spoken_words = content_words(spoken);
    let matched = common_subsequence(&source_words, &spoken_words);

    ReadingComparison {
        coverage: if source_words.is_empty() {
            // Nothing to cover. Zero rather than one: a script with no content
            // words is a broken script, and reporting perfect coverage of it
            // would hide that.
            0.0
        } else {
            matched as f32 / source_words.len() as f32
        },
        omissions: source_words.len().saturating_sub(matched),
        additions: spoken_words.len().saturating_sub(matched),
    }
}

/// Spoken words divided by written words.
///
/// Below one is compression, which is what a paraphrase usually is; above one
/// is expansion, which is what an open prompt usually gets. Plain words rather
/// than content words, because this is about how much somebody says, and the
/// function words are part of how much somebody says.
///
/// `written` is [`crate::training::scripts::CalibrationScript::words`] rather
/// than a count taken here, so the denominator the renderer shows beside the
/// ratio is the one the ratio was computed from.
pub fn compression(written: usize, spoken: &str) -> f32 {
    if written == 0 {
        return 0.0;
    }
    spoken.split_whitespace().count() as f32 / written as f32
}

/// The most patterns one paraphrase is asked to yield.
///
/// Six is already more than a person reads. Past that a model is padding, and a
/// padded list is one where the two real observations are hard to find.
const MAX_PATTERNS: usize = 6;

/// The longest a named pattern may be.
///
/// These are labels — "starts with the conclusion" — and a model that answered
/// with a sentence has answered the wrong question. Truncated rather than
/// dropped, so the observation survives its own wording.
const MAX_PATTERN_CHARS: usize = 60;

const SYSTEM_PROMPT: &str = "\
You are given a short written paragraph and a transcript of somebody explaining \
the same thing out loud, in their own words. Name what they changed.

Return short lowercase labels for the transformations you can actually see in \
these two texts, at most six of them. Useful ones look like: 'starts with the \
conclusion', 'drops the formal wording', 'adds an example', 'reduces detail', \
'introduces a trade-off', 'prefers verbs over nouns', 'uses shorter clauses', \
'uses first person'. Those are examples of the kind of label wanted, not a list \
to choose from — name what these two texts show, in the same style, even when \
that is something else.

Rules:

Name only what both texts support. A label you cannot point at in the spoken \
version is one this person will be told is how they talk, and it will shape \
answers written in their name for months.

Describe, never grade. 'reduces detail' is an observation; 'too vague' is a \
verdict, and nothing here is a verdict on the person.

Say nothing about the speaker themselves — not their level, their confidence, \
their state of mind, their background, or any other personal characteristic. \
The subject is the difference between two texts.

Return an empty list when the spoken version is too short or too close to the \
source to show anything.";

#[derive(Debug, Deserialize)]
struct Patterns {
    patterns: Vec<String>,
}

fn schema() -> JsonSchema {
    JsonSchema {
        name: "transformation_patterns".to_owned(),
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["patterns"],
            "properties": {
                "patterns": {
                    "type": "array",
                    "items": {
                        "type": "string",
                        "description": "A short lowercase label for one transformation."
                    }
                }
            }
        }),
    }
}

/// Name what the candidate did to the written paragraph.
///
/// Never fails. Every failure — no credential, a rejected reply, a provider
/// outage — is an empty list and a warning in the log, because the capture this
/// belongs to has already been kept and nothing about it depends on the answer.
pub async fn transformation_patterns(
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    source: &str,
    spoken: &str,
) -> Vec<String> {
    if source.trim().is_empty() || spoken.trim().is_empty() {
        return Vec::new();
    }

    let request = ChatRequest::new(
        // The same role every other reading-comprehension job in training uses.
        // No new role, and no model named outside `config.rs`.
        ModelRole::ConversationIntelligence,
        vec![
            ChatMessage::system(SYSTEM_PROMPT),
            ChatMessage::user(format!(
                "Written paragraph:\n{}\n\nSpoken version:\n{}",
                source.trim(),
                spoken.trim()
            )),
        ],
    )
    .with_schema(schema())
    .with_temperature(0.1)
    .with_max_output_tokens(600);

    match client.complete::<Patterns>(config, secrets, &request).await {
        Ok(outcome) => tidy(outcome.value.patterns),
        Err(error) => {
            tracing::warn!(
                target: "training",
                %error,
                "could not name what changed in that paraphrase; keeping the capture without it"
            );
            Vec::new()
        }
    }
}

/// Make a model's list safe to show: trimmed, lowercase, deduplicated, capped.
fn tidy(patterns: Vec<String>) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    for pattern in patterns {
        let cleaned = pattern.trim().trim_end_matches('.').trim().to_lowercase();
        if cleaned.is_empty() {
            continue;
        }
        let cleaned: String = cleaned.chars().take(MAX_PATTERN_CHARS).collect();
        if !kept.contains(&cleaned) {
            kept.push(cleaned);
        }
        if kept.len() == MAX_PATTERNS {
            break;
        }
    }
    kept
}

/// The words that carry the content, lowercased and stripped of punctuation.
///
/// [`FUNCTION_WORDS`] is not a classifier and decides nothing semantic — it is
/// there so that saying "the system" instead of "a system" does not read as
/// skipping a clause. The judgement about what a difference *means* is not made
/// here at all; it is made by a model, in [`transformation_patterns`].
fn content_words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|word| {
            word.chars()
                .filter(|character| character.is_alphanumeric() || *character == '-')
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|word| !word.is_empty() && !FUNCTION_WORDS.contains(&word.as_str()))
        .collect()
}

/// English words that carry grammar rather than content.
///
/// Deliberately short. Every word here is one whose absence from a reading is
/// not worth reporting; anything a person would notice missing belongs in the
/// comparison.
const FUNCTION_WORDS: &[&str] = &[
    "a", "an", "the", "and", "or", "but", "so", "if", "then", "than", "that", "this", "these",
    "those", "is", "are", "was", "were", "be", "been", "being", "am", "do", "does", "did", "have",
    "has", "had", "will", "would", "can", "could", "should", "may", "might", "must", "to", "of",
    "in", "on", "at", "by", "for", "with", "from", "as", "it", "its", "i", "you", "we", "they",
    "he", "she", "them", "us", "me", "my", "our", "your", "their", "not", "no", "also", "very",
    "just", "into", "over", "there", "here",
];

/// How many of `source`'s words appear in `spoken`, in order.
///
/// The classic two-row dynamic program: a full table over two long answers
/// would be megabytes, and only the previous row is ever read.
fn common_subsequence(source: &[String], spoken: &[String]) -> usize {
    if source.is_empty() || spoken.is_empty() {
        return 0;
    }

    let mut previous = vec![0usize; spoken.len() + 1];
    let mut current = vec![0usize; spoken.len() + 1];

    for word in source {
        for (index, said) in spoken.iter().enumerate() {
            current[index + 1] = if word == said {
                previous[index] + 1
            } else {
                current[index].max(previous[index + 1])
            };
        }
        std::mem::swap(&mut previous, &mut current);
        current.fill(0);
    }

    previous[spoken.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASSAGE: &str = "A reliable system is not only one that works under normal conditions. \
                           It should also fail predictably, expose useful signals, and recover \
                           without creating a second problem.";

    #[test]
    fn a_passage_read_exactly_is_covered_completely() {
        let compared = compare_reading(PASSAGE, PASSAGE);
        assert!((compared.coverage - 1.0).abs() < f32::EPSILON);
        assert_eq!(compared.omissions, 0);
        assert_eq!(compared.additions, 0);
    }

    #[test]
    fn punctuation_and_case_are_not_differences() {
        let compared = compare_reading(
            PASSAGE,
            "a reliable system is not only one that works under normal conditions it should also \
             fail predictably expose useful signals and recover without creating a second problem",
        );
        assert!((compared.coverage - 1.0).abs() < f32::EPSILON);
        assert_eq!(compared.omissions, 0);
    }

    #[test]
    fn a_skipped_clause_is_counted_word_for_word() {
        // The candidate dropped "expose useful signals, and" — three content
        // words, since "and" carries grammar rather than content.
        let spoken = "A reliable system is not only one that works under normal conditions. It \
                      should also fail predictably, and recover without creating a second problem.";
        let compared = compare_reading(PASSAGE, spoken);

        assert_eq!(compared.omissions, 3, "expose, useful, signals");
        assert_eq!(compared.additions, 0);
        let source_words = content_words(PASSAGE).len();
        assert!(
            (compared.coverage - (source_words - 3) as f32 / source_words as f32).abs() < 0.001,
            "coverage was {}",
            compared.coverage
        );
        assert!(compared.coverage > 0.8, "one clause, not the passage");
    }

    #[test]
    fn a_word_the_candidate_added_is_an_addition_and_not_an_omission() {
        let spoken = format!("{PASSAGE} Obviously.");
        let compared = compare_reading(PASSAGE, &spoken);

        assert_eq!(compared.omissions, 0);
        assert_eq!(compared.additions, 1);
        assert!((compared.coverage - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn a_passage_nobody_read_is_covered_by_nothing() {
        let compared = compare_reading(PASSAGE, "");
        assert!((compared.coverage - 0.0).abs() < f32::EPSILON);
        assert_eq!(compared.omissions, content_words(PASSAGE).len());
        assert_eq!(compared.additions, 0);

        // And a script with nothing in it reports no coverage rather than
        // perfect coverage of nothing.
        let empty = compare_reading("", "anything at all");
        assert!((empty.coverage - 0.0).abs() < f32::EPSILON);
        assert_eq!(empty.omissions, 0);
        assert_eq!(empty.additions, 2, "anything, all — 'at' carries grammar");
    }

    #[test]
    fn the_order_words_were_said_in_is_part_of_the_alignment() {
        // Same words, opposite order: only one of them can be part of a common
        // subsequence with the source.
        let compared = compare_reading("first second third", "third second first");
        assert_eq!(compared.omissions, 2);
        assert_eq!(compared.additions, 2);
    }

    #[test]
    fn compression_is_what_was_said_over_what_was_written() {
        // Below one is a paraphrase that is shorter than its source, which is
        // what a paraphrase usually is.
        assert!((compression(4, "one two") - 0.5).abs() < f32::EPSILON);
        assert!((compression(2, "one two three four") - 2.0).abs() < f32::EPSILON);
        assert!((compression(0, "one two") - 0.0).abs() < f32::EPSILON);

        // Measured against the script's own count, which is the number the
        // panel shows beside it.
        let script = &crate::training::scripts::scripts(
            crate::training::scripts::CalibrationKind::Paraphrase,
        )[0];
        assert_eq!(script.words, script.text.split_whitespace().count());
        assert!((compression(script.words, &script.text) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn a_models_list_is_tidied_before_anybody_sees_it() {
        let tidied = tidy(vec![
            "  Starts With The Conclusion.  ".to_owned(),
            "starts with the conclusion".to_owned(),
            String::new(),
            "adds an example".to_owned(),
            "x".repeat(200),
            "one".to_owned(),
            "two".to_owned(),
            "three".to_owned(),
            "four".to_owned(),
        ]);

        assert_eq!(tidied[0], "starts with the conclusion");
        assert_eq!(
            tidied.iter().filter(|p| p.starts_with("starts")).count(),
            1,
            "the same observation twice is one observation"
        );
        assert!(tidied.len() <= MAX_PATTERNS);
        assert!(tidied
            .iter()
            .all(|p| p.chars().count() <= MAX_PATTERN_CHARS));
    }

    #[test]
    fn the_prompt_asks_for_a_description_and_forbids_a_verdict() {
        // Specification §10: never infer a personal characteristic from how
        // somebody speaks. The rule is in the prompt because this is the one
        // call in the calibration path that is free to write prose.
        assert!(SYSTEM_PROMPT.contains("Describe, never grade"));
        assert!(SYSTEM_PROMPT.contains("Say nothing about the speaker themselves"));
        assert!(SYSTEM_PROMPT.contains("Name only what both texts support"));
        assert!(SYSTEM_PROMPT.contains("Return an empty list"));
    }
}
