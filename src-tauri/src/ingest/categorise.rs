//! Which shelf an answered question belongs on.
//!
//! Answers used to land in one flat folder, so a vault built over a few
//! interviews became a list nobody could navigate and a search that had to read
//! everything. A category is one word about subject matter — `GenAI`,
//! `Java`, `System Design` — and it is worth a model call because the question's
//! own wording is a poor guide: "how would you stop it hallucinating" is a GenAI
//! question that says neither word.
//!
//! Two constraints shape this.
//!
//! It must never be on the answer's critical path. It runs while the vault note
//! is being written, which happens after the answer is already on screen, so a
//! slow categoriser delays a file write and nothing a person is waiting for.
//!
//! It must never fail the write. A category is filing, and a note filed under
//! the fallback is still a note; losing the record because a model call timed
//! out would be the worse trade. Every failure path here returns
//! [`UNCATEGORISED`] rather than an error.

use serde::Deserialize;
use serde_json::json;

use crate::config::{AppConfig, ModelRole};
use crate::llm::{ChatMessage, ChatRequest, JsonSchema, LlmClient};
use crate::secrets::SecretStore;

/// Where a question goes when nothing better is known.
pub const UNCATEGORISED: &str = "General";

/// The instruction. Short on purpose: this is a labelling job, and the latency
/// budget for filing is small.
const SYSTEM_PROMPT: &str = "\
You file interview questions by subject.

Give the subject area of the question in one to three words, as a person would \
name a folder: 'GenAI', 'Java', 'System Design', 'Databases', 'Leadership', \
'Testing', 'Security', 'Career'. Prefer an existing name from the list of \
folders already in use when the question fits one — a vault with 'GenAI' and \
'Generative AI' as separate folders is worse than one with either.

Judge the subject, not the wording. 'How would you stop it making things up' is \
GenAI. Answer with the category only.";

#[derive(Debug, Deserialize)]
struct Categorised {
    category: String,
}

/// Ask which folder this question belongs in.
///
/// `existing` are the categories already in the vault, offered so the model
/// reuses a name rather than inventing a synonym for it.
pub async fn categorise(
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    question: &str,
    existing: &[String],
) -> String {
    let question = question.trim();
    if question.is_empty() {
        return UNCATEGORISED.to_owned();
    }

    let user = if existing.is_empty() {
        format!("Question: {question}")
    } else {
        format!(
            "Folders already in use: {}\n\nQuestion: {question}",
            existing.join(", ")
        )
    };

    let request = ChatRequest::new(
        // The same role understanding uses: a small fast model, already routed
        // and already warm on this provider.
        ModelRole::ConversationIntelligence,
        vec![ChatMessage::system(SYSTEM_PROMPT), ChatMessage::user(user)],
    )
    .with_max_output_tokens(600)
    .with_schema(JsonSchema {
        name: "category".to_owned(),
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["category"],
            "properties": {
                "category": {
                    "type": "string",
                    "description": "One to three words naming the subject area."
                }
            }
        }),
    });

    match client
        .complete::<Categorised>(config, secrets, &request)
        .await
    {
        Ok(outcome) => sanitise(&outcome.value.category),
        Err(error) => {
            tracing::warn!(target: "ingest", %error, "could not categorise the question; filing it under the fallback");
            UNCATEGORISED.to_owned()
        }
    }
}

/// Make a model's answer safe to use as a directory name.
///
/// A category becomes a path segment, so anything that would escape the folder
/// or fail to create must not survive this. A name that is left with nothing is
/// the fallback rather than an empty segment, which would silently write the
/// note one level up.
pub fn sanitise(category: &str) -> String {
    let cleaned: String = category
        .trim()
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || character == ' ' || character == '-' {
                character
            } else {
                ' '
            }
        })
        .collect();

    let mut words: Vec<&str> = cleaned.split_whitespace().collect();
    // Three words is a folder name; a sentence is a model that ignored the
    // instruction, and truncating is kinder than filing under a paragraph.
    words.truncate(3);
    let name = words.join(" ");

    if name.is_empty() {
        UNCATEGORISED.to_owned()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_category_becomes_a_directory_name_that_cannot_escape_the_folder() {
        // The category is concatenated into a path. None of these may survive
        // as written.
        assert_eq!(sanitise("../../etc"), "etc");
        assert_eq!(sanitise("GenAI/../secrets"), "GenAI secrets");
        assert_eq!(sanitise("Java:Spring"), "Java Spring");
        assert_eq!(sanitise("C:\\Windows"), "C Windows");
    }

    #[test]
    fn ordinary_categories_are_left_alone() {
        assert_eq!(sanitise("GenAI"), "GenAI");
        assert_eq!(sanitise("System Design"), "System Design");
        assert_eq!(sanitise("  Databases  "), "Databases");
        assert_eq!(sanitise("Machine-Learning"), "Machine-Learning");
    }

    #[test]
    fn a_model_that_wrote_a_sentence_still_yields_a_folder() {
        assert_eq!(
            sanitise("This question is about generative AI and prompting"),
            "This question is"
        );
    }

    #[test]
    fn nothing_usable_falls_back_rather_than_writing_to_the_parent() {
        // An empty segment would put the note one directory up, outside the
        // folder that marks it as machine-written.
        assert_eq!(sanitise(""), UNCATEGORISED);
        assert_eq!(sanitise("///"), UNCATEGORISED);
        assert_eq!(sanitise("   "), UNCATEGORISED);
    }
}
