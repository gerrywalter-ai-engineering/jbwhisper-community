//! Turning a document into a note worth retrieving.
//!
//! Not a dump. Pasting a CV into a markdown file and indexing it produces
//! chunks that begin mid-bullet and headings that say "Experience", which is
//! exactly the retrieval quality you would expect from that.
//!
//! So a model rewrites it: headings that name the thing they are about, facts
//! kept with their numbers, and one section per topic so a chunk is a complete
//! answer to something. The rule it works under is the same one the answer
//! engine has — it may reorganise and summarise, and it may not invent. A note
//! in this vault becomes evidence the candidate will be told they said.

use serde::{Deserialize, Serialize};

use crate::config::{AppConfig, ModelRole};
use crate::error::{AppError, Result};
use crate::ingest::extract::{Extracted, SourceKind};
use crate::llm::{ChatMessage, ChatRequest, JsonSchema, LlmClient};
use crate::secrets::SecretStore;

/// What the model is asked to produce.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Note {
    /// A short human title. Becomes the filename and the first heading.
    pub title: String,
    /// Where it belongs, e.g. `Work`, `Projects`, `Personal`.
    pub folder: String,
    /// The body, in markdown, with headings.
    pub markdown: String,
    /// A one-line summary for the note's frontmatter.
    pub summary: String,
    /// Topics, for finding it later.
    pub topics: Vec<String>,
}

const SYSTEM_PROMPT: &str = "\
You turn a document into one note in somebody's personal knowledge vault. The \
vault is searched during live job interviews to ground answers about this \
person's own work, so the note has to be findable and factual.

Rewrite the content as markdown:
- Give it a title naming the specific thing it is about. `Inference runtime \
tail latency`, not `Notes` or `Document`.
- Use `##` headings that name their subject, because the search indexes \
headings and a heading called `Experience` matches nothing useful.
- Keep every number, name, date, technology and measurement exactly as given. \
Those are the details an interview answer is built from.
- Put one topic under one heading, so a section read on its own is a complete \
answer to something.
- Drop layout noise: page numbers, headers, repeated footers, contact blocks.

You may reorganise, merge and condense. You may not invent. If the document \
does not say how something turned out, the note does not say either — a \
plausible detail added here becomes something this person is told they claimed, \
in an interview, with no way to check it.

`folder` is one word: Work, Projects, Personal, Education, or Reference.";

fn schema() -> JsonSchema {
    JsonSchema {
        name: "vault_note".to_owned(),
        schema: serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["title", "folder", "markdown", "summary", "topics"],
            "properties": {
                "title": { "type": "string" },
                "folder": {
                    "type": "string",
                    "enum": ["Work", "Projects", "Personal", "Education", "Reference"]
                },
                "markdown": { "type": "string" },
                "summary": { "type": "string" },
                "topics": { "type": "array", "items": { "type": "string" } }
            }
        }),
    }
}

/// Ask a model to turn extracted content into a note.
pub async fn compose(
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    extracted: &Extracted,
    filename: &str,
) -> Result<Note> {
    let request = match extracted {
        Extracted::Text { text, kind } => text_request(text, *kind, filename),
        Extracted::Image { jpeg, .. } => image_request(jpeg, filename),
    };

    let note = client.complete::<Note>(config, secrets, &request).await?;
    validate(note.value)
}

fn text_request(text: &str, kind: SourceKind, filename: &str) -> ChatRequest {
    // Long documents are truncated rather than refused: the first part of a CV
    // or a project write-up carries most of what an interview would ask about,
    // and half a note beats none.
    let body = truncate(text, 60_000);

    ChatRequest::new(
        ModelRole::Coding,
        vec![
            ChatMessage::system(SYSTEM_PROMPT),
            ChatMessage::user(format!(
                "Source file: {filename} ({})\n\n---\n\n{body}",
                kind.as_str()
            )),
        ],
    )
    .with_schema(schema())
    .with_temperature(0.2)
    .with_max_output_tokens(4_000)
}

/// The same job, for an image, through the vision role.
fn image_request(jpeg: &[u8], filename: &str) -> ChatRequest {
    use base64::Engine as _;

    let uri = format!(
        "data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(jpeg)
    );

    let mut request = ChatRequest::new(ModelRole::Vision, vec![ChatMessage::system(SYSTEM_PROMPT)])
        .with_schema(schema())
        .with_temperature(0.2)
        .with_max_output_tokens(3_000);

    request.multimodal_user_content = Some(serde_json::json!([
        {
            "type": "text",
            "text": format!(
                "Source file: {filename} (image). Read everything legible in it \
                 and write the note from what it says. If it is a diagram, \
                 describe its structure and the labels. Do not guess at text \
                 you cannot read."
            )
        },
        { "type": "image_url", "image_url": { "url": uri, "detail": "high" } }
    ]));

    request
}

/// The folders the prompt offers. Anything else lands in `Reference`.
const FOLDERS: &[&str] = &["Work", "Projects", "Personal", "Education", "Reference"];

/// Reject a note that would be useless or unsafe to write.
fn validate(mut note: Note) -> Result<Note> {
    note.title = note.title.trim().to_owned();
    note.folder = note.folder.trim().to_owned();
    note.summary = note.summary.trim().to_owned();

    if note.title.is_empty() {
        return Err(AppError::validation(
            "the model produced a note with no title",
        ));
    }
    if note.markdown.trim().is_empty() {
        return Err(AppError::validation(
            "the model produced an empty note; the source may hold nothing worth keeping",
        ));
    }

    // A folder the prompt did not offer would put notes somewhere nobody looks.
    if !FOLDERS.iter().any(|allowed| *allowed == note.folder) {
        "Reference".clone_into(&mut note.folder);
    }

    Ok(note)
}

/// The note as it is written to disk, with frontmatter.
///
/// Frontmatter rather than prose for the metadata: Obsidian reads it, and the
/// indexer's heading trail stays about the content.
pub fn render(note: &Note, source: &str, kind: SourceKind) -> String {
    use std::fmt::Write as _;

    let mut out = String::from("---\n");
    let _ = writeln!(out, "title: {}", yaml(&note.title));
    let _ = writeln!(out, "source: {}", yaml(source));
    let _ = writeln!(out, "source_kind: {}", kind.as_str());
    let _ = writeln!(out, "added: {}", stamp());
    if !note.summary.is_empty() {
        let _ = writeln!(out, "summary: {}", yaml(&note.summary));
    }
    if !note.topics.is_empty() {
        let _ = writeln!(out, "topics: [{}]", note.topics.join(", "));
    }
    out.push_str("---\n\n");

    // The title as an H1: the indexer's heading trail starts here, so a chunk
    // from deep in the note still carries what it is about.
    let _ = writeln!(out, "# {}\n", note.title);
    out.push_str(strip_leading_heading(note.markdown.trim(), &note.title));
    out.push('\n');

    out
}

/// Drop the body's own opening `#` heading when it repeats the title.
///
/// The prompt asks for a title *and* for markdown, and models reasonably supply
/// both — so notes came out with the title twice, once from this renderer and
/// once from the body. Two identical H1s is a heading trail that says the same
/// thing twice and a note that looks wrong to read.
fn strip_leading_heading<'a>(markdown: &'a str, title: &str) -> &'a str {
    let Some(rest) = markdown.strip_prefix("# ") else {
        return markdown;
    };

    let (heading, remainder) = rest.split_once('\n').unwrap_or((rest, ""));
    if heading.trim().eq_ignore_ascii_case(title.trim()) {
        remainder.trim_start_matches('\n')
    } else {
        // A different opening heading is a real first section, not a repeat.
        markdown
    }
}

/// Quote a YAML scalar only when it needs it.
fn yaml(value: &str) -> String {
    let cleaned = value.replace(['\n', '\r'], " ");
    if cleaned.contains(':') || cleaned.contains('#') || cleaned.starts_with(['[', '{', '-', '*']) {
        format!("\"{}\"", cleaned.replace('"', "'"))
    } else {
        cleaned
    }
}

fn stamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};

    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    format!("{seconds}")
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }

    let kept: String = text.chars().take(limit).collect();
    format!("{kept}\n\n[truncated: the source is longer than one note]")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note() -> Note {
        Note {
            title: "Inference runtime tail latency".to_owned(),
            folder: "Work".to_owned(),
            markdown: "## Tail latency\n\np99 was 410ms, now 74ms.".to_owned(),
            summary: "Cut p99 from 410ms to 74ms".to_owned(),
            topics: vec!["latency".to_owned(), "allocator".to_owned()],
        }
    }

    #[test]
    fn a_rendered_note_carries_its_provenance() {
        let rendered = render(&note(), "cv.pdf", SourceKind::Pdf);

        assert!(rendered.starts_with("---\n"));
        assert!(rendered.contains("source: cv.pdf"));
        assert!(rendered.contains("source_kind: pdf"));
        assert!(rendered.contains("topics: [latency, allocator]"));
    }

    #[test]
    fn the_title_is_a_heading_as_well_as_frontmatter() {
        // The indexer builds a heading trail; a chunk from deep in the note
        // still needs to carry what the note is about.
        let rendered = render(&note(), "cv.pdf", SourceKind::Pdf);
        assert!(rendered.contains("\n# Inference runtime tail latency\n"));
    }

    #[test]
    fn a_body_that_repeats_the_title_does_not_produce_two_headings() {
        // The prompt asks for a title and for markdown, and models supply both.
        let mut note = note();
        note.markdown = format!(
            "# {}

## Tail latency

Body.",
            note.title
        );

        let rendered = render(&note, "cv.pdf", SourceKind::Pdf);
        let headings = rendered
            .matches(
                "
# ",
            )
            .count();

        assert_eq!(
            headings, 1,
            "the title appears twice:
{rendered}"
        );
        assert!(rendered.contains("## Tail latency"), "the body was lost");
    }

    #[test]
    fn a_body_opening_with_a_different_heading_keeps_it() {
        // Only a repeat of the title is redundant; a real first section is not.
        let mut note = note();
        note.markdown = "# Something else

Body."
            .to_owned();

        let rendered = render(&note, "cv.pdf", SourceKind::Pdf);
        assert!(rendered.contains("# Something else"));
    }

    #[test]
    fn the_body_survives_rendering_unchanged() {
        let rendered = render(&note(), "a.txt", SourceKind::PlainText);
        assert!(rendered.contains("p99 was 410ms, now 74ms."));
    }

    #[test]
    fn a_title_with_a_colon_is_quoted_so_the_frontmatter_stays_valid() {
        let mut note = note();
        note.title = "Runtime: the latency work".to_owned();

        let rendered = render(&note, "a.txt", SourceKind::PlainText);
        assert!(rendered.contains("title: \"Runtime: the latency work\""));
    }

    #[test]
    fn a_newline_in_a_summary_does_not_break_the_frontmatter() {
        let mut note = note();
        note.summary = "First line\nsecond line".to_owned();

        let rendered = render(&note, "a.txt", SourceKind::PlainText);
        let frontmatter = rendered.split("---").nth(1).expect("frontmatter");

        // The whole summary must sit on one line. A bare continuation line
        // would be parsed as a new key, or as nothing at all.
        assert!(frontmatter.contains("summary: First line second line"));
        assert!(
            !frontmatter.lines().any(|line| line.trim() == "second line"),
            "the summary wrapped onto its own line:\n{frontmatter}"
        );
    }

    #[test]
    fn a_note_with_no_title_is_refused() {
        let mut broken = note();
        broken.title = "   ".to_owned();

        assert!(validate(broken).is_err());
    }

    #[test]
    fn an_empty_note_is_refused_rather_than_written() {
        let mut broken = note();
        broken.markdown = "\n\n".to_owned();

        let error = validate(broken).expect_err("refused");
        assert!(error.to_string().contains("empty"));
    }

    #[test]
    fn a_folder_nobody_offered_becomes_reference() {
        // Otherwise notes land somewhere nobody looks.
        let mut odd = note();
        odd.folder = "MiscellaneousStuff".to_owned();

        assert_eq!(validate(odd).expect("kept").folder, "Reference");
    }

    #[test]
    fn a_very_long_source_is_truncated_rather_than_refused() {
        // Half a note beats none: the first part of a CV carries most of what
        // an interview asks about.
        let long = "x".repeat(70_000);
        let truncated = truncate(&long, 60_000);

        assert!(truncated.chars().count() < long.chars().count());
        assert!(truncated.contains("[truncated"));
    }

    #[test]
    fn a_short_source_is_left_exactly_alone() {
        assert_eq!(truncate("short", 60_000), "short");
    }

    #[test]
    fn the_prompt_forbids_inventing_detail() {
        // The rule that matters: a note here becomes something the candidate is
        // told they said, in an interview, with no way to check it.
        assert!(SYSTEM_PROMPT.contains("You may not invent"));
        assert!(SYSTEM_PROMPT.contains("Keep every number"));
    }

    #[test]
    fn the_prompt_asks_for_headings_that_name_their_subject() {
        // The search indexes headings; `Experience` matches nothing useful.
        assert!(
            SYSTEM_PROMPT.contains("indexes \\\nheadings")
                || SYSTEM_PROMPT.contains("indexes headings")
        );
    }

    #[test]
    fn the_schema_requires_every_field() {
        let schema = schema();
        let required = schema.schema["required"].as_array().expect("required");

        assert_eq!(required.len(), 5, "strict mode needs every field required");
        assert_eq!(
            schema.schema["additionalProperties"],
            serde_json::json!(false)
        );
    }
}
