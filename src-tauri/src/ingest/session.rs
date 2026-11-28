//! Putting a finished interview into the Second Brain.
//!
//! When capture stops, everything that happened is in the session log: what was
//! said, what was asked, what was answered, what evidence grounded it. That is
//! the most valuable thing this application produces about its user, and until
//! now it sat in a JSONL file nothing ever read again.
//!
//! Offering it to the vault closes the loop. The questions asked in one
//! interview are the questions asked in the next, and the answers given become
//! evidence for them — so the second interview is grounded in the first.
//!
//! It is offered, never assumed. An interview may have gone badly, or been
//! about something the candidate does not want in their notes, and writing it
//! anyway would make the vault something to be wary of.

use serde::Serialize;

#[cfg(test)]
use crate::audio::AudioSource;
use crate::config::{AppConfig, ModelRole};
use crate::error::{AppError, Result};
use crate::ingest::extract::SourceKind;
use crate::ingest::note::{self, Note};
use crate::ingest::{write_and_index, Ingested};
use crate::llm::{ChatMessage, ChatRequest, JsonSchema, LlmClient};
use crate::secrets::SecretStore;
use crate::session::{SessionEvent, SessionStore};
use crate::vault::VaultIndex;

/// What a session holds, so the dialog can say what is about to be saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub path: String,
    pub transcript_lines: usize,
    pub questions: usize,
    pub answers: usize,
    pub screenshots: usize,
    pub duration_ms: u64,
    /// True when there is enough here to be worth keeping.
    pub worth_saving: bool,
}

const SYSTEM_PROMPT: &str = "\
You are writing up a job interview that just finished, as one note in the \
candidate's personal knowledge vault. It will be searched during their *next* \
interview to ground answers about their own experience.

Write markdown:
- Title it for the role and company if the transcript names them, otherwise for \
what the interview was about.
- A `## Questions asked` section listing the questions, as asked.
- A `## What I said` section recording the answers actually given, with any \
numbers, technologies and examples that came up.
- A `## Worth remembering` section for anything that would help next time: a \
question that was hard, a detail that was missing, a claim to be ready to back \
up.

Record only what the transcript shows. Do not improve the answers, do not \
resolve questions that were left hanging, and do not add detail that was not \
said — this becomes evidence the candidate will be told they gave, and a \
polished version of what they wish they had said is the worst possible thing to \
hand them in the next interview.

`folder` is always Interviews.";

fn schema() -> JsonSchema {
    JsonSchema {
        name: "interview_note".to_owned(),
        schema: serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["title", "folder", "markdown", "summary", "topics"],
            "properties": {
                "title": { "type": "string" },
                "folder": { "type": "string" },
                "markdown": { "type": "string" },
                "summary": { "type": "string" },
                "topics": { "type": "array", "items": { "type": "string" } }
            }
        }),
    }
}

/// Read a session log and describe what is in it.
pub fn summarise(path: &std::path::Path) -> Result<SessionSummary> {
    let events = SessionStore::read(path)?;

    let mut transcript_lines = 0;
    let mut questions = 0;
    let mut answers = 0;
    let mut screenshots = 0;

    for event in &events {
        match event {
            SessionEvent::Transcript { .. } => transcript_lines += 1,
            SessionEvent::Question { .. } => questions += 1,
            SessionEvent::Answer { .. } => answers += 1,
            SessionEvent::Screenshot { .. } => screenshots += 1,
            _ => {}
        }
    }

    let duration_ms = events
        .last()
        .map(SessionEvent::at_ms)
        .unwrap_or_default()
        .saturating_sub(events.first().map(SessionEvent::at_ms).unwrap_or_default());

    Ok(SessionSummary {
        path: path.display().to_string(),
        transcript_lines,
        questions,
        answers,
        screenshots,
        duration_ms,
        // A session with nothing said is somebody pressing start and stop.
        worth_saving: transcript_lines > 0 || answers > 0,
    })
}

/// Everything that happened, as the model is shown it.
///
/// Deliberately the whole session rather than a window of it: this runs once,
/// after the interview, so there is no latency budget to protect and no reason
/// to make the model guess at what it cannot see.
pub fn render_session(events: &[SessionEvent]) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    for event in events {
        match event {
            SessionEvent::Transcript {
                source,
                text,
                speaker,
                ..
            } => {
                let label = crate::speaker::attributed_session_label(*source, speaker.as_ref());
                let _ = writeln!(out, "[{label}] {}", text.trim());
            }
            SessionEvent::Question { text, .. } => {
                let _ = writeln!(out, "\n[question detected] {}", text.trim());
            }
            SessionEvent::Answer {
                question,
                text,
                grounded,
                ..
            } => {
                let _ = writeln!(
                    out,
                    "\n[question] {}\n[answer{}] {}\n",
                    question.trim(),
                    if *grounded { ", grounded in notes" } else { "" },
                    text.trim()
                );
            }
            SessionEvent::Screenshot { display, .. } => {
                let _ = writeln!(out, "[screen shown: {display}]");
            }
            SessionEvent::Summary { text, .. } => {
                let _ = writeln!(out, "[summary] {}", text.trim());
            }
            // The retrieval trace is diagnostics about how an answer was found,
            // not something anybody wants to read back in a note.
            SessionEvent::Started { .. }
            | SessionEvent::Retrieval { .. }
            | SessionEvent::Workspace { .. } => {}
        }
    }

    out
}

/// Write a finished session into the vault.
pub async fn ingest_session(
    client: &LlmClient,
    vault: &VaultIndex,
    config: &AppConfig,
    secrets: &SecretStore,
    path: &std::path::Path,
) -> Result<Ingested> {
    let root = vault.root()?;
    let events = SessionStore::read(path)?;

    let transcript = render_session(&events);
    if transcript.trim().is_empty() {
        return Err(AppError::validation(
            "that session has nothing in it — nothing was said while it was running",
        ));
    }

    let request = ChatRequest::new(
        ModelRole::InterviewAnswer,
        vec![
            ChatMessage::system(SYSTEM_PROMPT),
            ChatMessage::user(transcript),
        ],
    )
    .with_schema(schema())
    .with_temperature(0.2)
    .with_max_output_tokens(4_000);

    let mut note: Note = client
        .complete::<Note>(config, secrets, &request)
        .await?
        .value;
    // The prompt asks for it, but the folder decides where this lands and an
    // interview belongs with the other interviews.
    "Interviews".clone_into(&mut note.folder);

    let filename = path
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let markdown = note::render(&note, &filename, SourceKind::PlainText);

    write_and_index(vault, &root, config, &note, &markdown).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events() -> Vec<SessionEvent> {
        vec![
            SessionEvent::Started { at_ms: 0 },
            SessionEvent::Transcript {
                at_ms: 1_000,
                source: AudioSource::System,
                text: "How did you cut the tail latency?".into(),
                speaker: None,
                overlap_group: None,
                attribution_pending: false,
                attribution_revision: crate::speaker::AttributionRevision::default(),
            },
            SessionEvent::Answer {
                at_ms: 3_000,
                question: "How did you cut the tail latency?".into(),
                text: "We replaced the allocator; p99 went 410ms to 74ms.".into(),
                grounded: true,
                evidence_ids: vec!["vc_1".into()],
            },
        ]
    }

    fn written(events: &[SessionEvent]) -> (tempfile::TempDir, std::path::PathBuf) {
        let directory = tempfile::tempdir().expect("temp dir");
        let store = SessionStore::create(directory.path(), "monday").expect("created");
        for event in events.iter().skip(1) {
            store.append(event.clone()).expect("appended");
        }
        let path = store.path().to_path_buf();
        (directory, path)
    }

    #[test]
    fn a_session_is_described_by_what_it_holds() {
        let (_directory, path) = written(&events());
        let summary = summarise(&path).expect("summarised");

        assert_eq!(summary.transcript_lines, 1);
        assert_eq!(summary.answers, 1);
        assert!(summary.worth_saving);
    }

    #[test]
    fn a_session_where_nobody_spoke_is_not_worth_saving() {
        // Somebody pressed start and stop. Offering to file that would train
        // people to dismiss the dialog.
        let (_directory, path) = written(&[SessionEvent::Started { at_ms: 0 }]);

        assert!(!summarise(&path).expect("summarised").worth_saving);
    }

    #[test]
    fn the_rendered_session_keeps_who_said_what() {
        // The interviewer and the candidate are different people, and a note
        // that merges them records the wrong person's claims.
        let rendered = render_session(&events());

        assert!(rendered.contains("[interviewer] How did you cut the tail latency?"));
        assert!(rendered.contains("[answer, grounded in notes]"));
        assert!(rendered.contains("410ms to 74ms"));
    }

    #[test]
    fn an_ungrounded_answer_is_not_labelled_as_grounded() {
        let rendered = render_session(&[SessionEvent::Answer {
            at_ms: 1,
            question: "Tell me about a migration".into(),
            text: "Generally I would…".into(),
            grounded: false,
            evidence_ids: Vec::new(),
        }]);

        assert!(rendered.contains("[answer]"));
        assert!(!rendered.contains("grounded"));
    }

    #[test]
    fn a_screen_that_was_shown_is_recorded_without_the_pixels() {
        let rendered = render_session(&[SessionEvent::Screenshot {
            at_ms: 1,
            display: "DISPLAY1".into(),
            width: 1_920,
            height: 1_080,
        }]);

        assert!(rendered.contains("[screen shown: DISPLAY1]"));
        assert!(!rendered.contains("base64"));
    }

    #[test]
    fn the_prompt_forbids_improving_the_answers() {
        // A polished version of what they wish they had said is the worst
        // possible thing to hand somebody in their next interview.
        assert!(SYSTEM_PROMPT.contains("Do not improve the answers"));
        assert!(SYSTEM_PROMPT.contains("Record only what the transcript shows"));
    }

    #[test]
    fn the_prompt_asks_for_the_sections_a_next_interview_needs() {
        assert!(SYSTEM_PROMPT.contains("## Questions asked"));
        assert!(SYSTEM_PROMPT.contains("## What I said"));
        assert!(SYSTEM_PROMPT.contains("## Worth remembering"));
    }
}
