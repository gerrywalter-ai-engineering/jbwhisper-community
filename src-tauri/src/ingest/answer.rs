//! Writing an answer back into the vault.
//!
//! A question and the answer that was given to it, as an ordinary markdown
//! note, through the same sandbox and the same indexer as every other write.
//! There is no second store: a follow-up two minutes later finds it through
//! retrieval exactly as it finds anything else.
//!
//! **What makes this safe is where it goes.** The vault is otherwise the record
//! of what the candidate actually did, and that record is what licenses the
//! answer model to say "I built" or "we measured". An answer this application
//! generated is not that. Left indistinguishable, a plausible invention becomes
//! retrievable evidence for the next question, the overlay says `grounded`, and
//! somebody reads a fabrication aloud believing they once wrote it down.
//!
//! So these notes live in one known folder, and the context builder classifies
//! anything from that folder as [`EvidenceSource::GeneratedAnswer`] — useful
//! context, never personal history. The folder is the carrier because a path is
//! the only thing that survives chunking and retrieval intact.
//!
//! [`EvidenceSource::GeneratedAnswer`]: crate::context::EvidenceSource::GeneratedAnswer

use std::fmt::Write as _;

use crate::config::AppConfig;
use crate::context::GENERATED_ANSWERS_FOLDER;
use crate::error::Result;
use crate::ingest::{write_and_index, Ingested, Note};
use crate::vault::{VaultIndex, VaultRoot};

/// The answer as it will be stored, before it is written.
#[derive(Debug, Clone)]
pub struct AnsweredQuestion {
    pub question: String,
    /// The rest of the turn, when the interviewer asked more than one thing.
    ///
    /// The note is titled and filed by the first ask, because a note needs one
    /// identity. Recording the others is what stops the vault inheriting the
    /// hole the answer used to have: an answer that covered three questions
    /// filed under one of them reads, months later, as an answer that wandered.
    pub also_asked: Vec<String>,
    pub answer: String,
    /// Whether the candidate's own notes backed a personal claim in it.
    pub grounded: bool,
    /// Who asked, when the interviewers could be told apart.
    pub asker: Option<String>,
    /// The subject folder this belongs under, already sanitised.
    ///
    /// Filing rather than meaning: it decides where the note lands, never
    /// whether the note counts as the candidate's own history. That is still
    /// the parent folder's job, and a category cannot move a note out of it.
    pub category: String,
}

/// Compose the note. No model call: the question and the answer are already
/// written, and asking a model to summarise them would spend interview seconds
/// to produce a worse record of what was actually said.
pub fn compose(answered: &AnsweredQuestion) -> Note {
    let question = answered.question.trim();
    let answer = answered.answer.trim();

    let mut markdown = String::new();
    markdown.push_str("## Question\n\n");
    if let Some(asker) = answered
        .asker
        .as_deref()
        .map(str::trim)
        .filter(|asker| !asker.is_empty())
    {
        let _ = writeln!(markdown, "Asked by {asker}.\n");
    }
    markdown.push_str(question);
    let also_asked: Vec<&str> = answered
        .also_asked
        .iter()
        .map(|ask| ask.trim())
        .filter(|ask| !ask.is_empty())
        .collect();
    if !also_asked.is_empty() {
        markdown.push_str("\n\n## Also asked in the same turn\n");
        for ask in also_asked {
            let _ = writeln!(markdown, "\n- {ask}");
        }
        markdown.push_str(
            "\nThe answer below covers these as well; they were asked together and answered \
             together.\n",
        );
    }
    markdown.push_str("\n\n## Answer given\n\n");
    markdown.push_str(answer);
    markdown.push_str(
        "\n\n---\n\nThis answer was generated during a live interview. It is a record of what \
         was said, not of what the candidate did.\n",
    );

    // `Interview Questions/GenAI` rather than one flat folder: a vault built
    // over a few interviews is otherwise a list nobody can navigate. The parent
    // segment is unchanged, so the note is still classified as machine-written
    // however it is filed beneath it.
    let category = crate::ingest::categorise::sanitise(&answered.category);

    Note {
        title: title_for(question),
        folder: format!("{GENERATED_ANSWERS_FOLDER}/{category}"),
        markdown,
        summary: summarise(question),
        topics: Vec::new(),
    }
}

/// Write it and reindex, so the next question can find it.
pub async fn store(
    vault: &VaultIndex,
    root: &VaultRoot,
    config: &AppConfig,
    answered: &AnsweredQuestion,
) -> Result<Ingested> {
    let note = compose(answered);
    let markdown = render(&note, answered);
    write_and_index(vault, root, config, &note, &markdown).await
}

/// Frontmatter that says plainly what this is.
///
/// Belt and braces alongside the folder: somebody reading the vault directly
/// should not have to infer that a note is machine-written from its path.
fn render(note: &Note, answered: &AnsweredQuestion) -> String {
    use std::fmt::Write as _;

    let mut out = String::from("---\n");
    let _ = writeln!(out, "title: {}", yaml(&note.title));
    let _ = writeln!(out, "source: live interview");
    let _ = writeln!(out, "source_kind: generated_answer");
    let _ = writeln!(out, "generated: true");
    let _ = writeln!(out, "grounded: {}", answered.grounded);
    if let Some(asker) = answered.asker.as_deref() {
        let _ = writeln!(out, "asked_by: {}", yaml(asker));
    }
    let _ = writeln!(out, "summary: {}", yaml(&note.summary));
    out.push_str("---\n\n");
    let _ = writeln!(out, "# {}\n", note.title);
    out.push_str(note.markdown.trim());
    out.push('\n');
    out
}

/// A filename that reads as what it is, bounded so a rambling question does not
/// become a path nobody can open.
fn title_for(question: &str) -> String {
    let cleaned = question
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || character == ' ' || character == '-' {
                character
            } else {
                ' '
            }
        })
        .collect::<String>();

    let mut title = String::from("Answer — ");
    for word in cleaned.split_whitespace() {
        if title.chars().count() + word.chars().count() + 1 > 70 {
            break;
        }
        title.push_str(word);
        title.push(' ');
    }
    let trimmed = title.trim_end().to_owned();
    if trimmed == "Answer —" {
        "Answer".to_owned()
    } else {
        trimmed
    }
}

fn summarise(question: &str) -> String {
    let single_line = question.split_whitespace().collect::<Vec<_>>().join(" ");
    if single_line.chars().count() <= 160 {
        return single_line;
    }
    single_line.chars().take(157).collect::<String>() + "…"
}

/// Quote anything that would otherwise end a YAML value early.
fn yaml(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answered() -> AnsweredQuestion {
        AnsweredQuestion {
            also_asked: Vec::new(),
            question: "How did you work out where the batches were being dropped?".to_owned(),
            answer: "I instrumented each stage and compared the counts.".to_owned(),
            grounded: false,
            asker: Some("Tom".to_owned()),
            category: "Data Engineering".to_owned(),
        }
    }

    #[test]
    fn it_lands_in_the_folder_that_keeps_it_out_of_personal_evidence() {
        // The folder is the whole safety mechanism: the context builder reads
        // the path to decide whether a chunk is the candidate's history or
        // something this application wrote. A note filed anywhere else would be
        // retrieved as their own notes.
        // Categorised, but still beneath the folder that marks it as
        // machine-written — a category files a note, it never promotes one out
        // of the folder that keeps it out of personal evidence.
        let folder = compose(&answered()).folder;
        assert_eq!(
            folder,
            format!("{GENERATED_ANSWERS_FOLDER}/Data Engineering")
        );
        assert!(crate::context::is_generated_answer(&format!(
            "{folder}/note.md"
        )));
        assert!(crate::context::is_generated_answer(&format!(
            "{GENERATED_ANSWERS_FOLDER}/Answer — how did you.md"
        )));
    }

    #[test]
    fn the_note_says_what_it_is_to_somebody_reading_the_vault() {
        let note = compose(&answered());
        let rendered = render(&note, &answered());

        assert!(rendered.contains("generated: true"));
        assert!(rendered.contains("source_kind: generated_answer"));
        assert!(rendered.contains("not of what the candidate did"));
        assert!(rendered.contains("asked_by: \"Tom\""));
    }

    #[test]
    fn both_halves_of_the_exchange_are_kept() {
        // A stored answer without its question is unusable later: retrieval
        // would surface a reply to something nobody can identify.
        let rendered = render(&compose(&answered()), &answered());

        assert!(rendered.contains("How did you work out where the batches were being dropped?"));
        assert!(rendered.contains("I instrumented each stage and compared the counts."));
        assert!(rendered.contains("Asked by Tom."));
    }

    #[test]
    fn a_rambling_question_still_produces_an_openable_filename() {
        let long = "so ".repeat(200);
        let title = title_for(&long);

        assert!(title.chars().count() <= 70, "{title:?}");
        assert!(!title.is_empty());
    }

    #[test]
    fn a_question_of_pure_punctuation_still_has_a_title() {
        assert_eq!(title_for("?!..."), "Answer");
    }

    #[test]
    fn quotes_in_a_question_cannot_break_the_frontmatter() {
        let mut awkward = answered();
        awkward.question = "What did \"the team\" do?".to_owned();
        let rendered = render(&compose(&awkward), &awkward);

        let summary = rendered
            .lines()
            .find(|line| line.starts_with("summary:"))
            .expect("summary line");
        assert!(summary.contains("\\\""), "{summary:?}");
    }
}
