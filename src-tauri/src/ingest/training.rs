//! Writing a captured question and answer into the vault.
//!
//! The sibling of [`super::answer`], and the difference between them is the
//! whole point of both.
//!
//! `super::answer` stores what *this application* said. It files under
//! [`GENERATED_ANSWERS_FOLDER`] so the context builder can classify it as
//! [`EvidenceSource::GeneratedAnswer`] — useful follow-up context, never
//! evidence of what the candidate did.
//!
//! This module stores what the *candidate* said, captured from their own
//! microphone during a training session. That is their history in exactly the
//! way a note they typed is their history, so it is filed under
//! [`TRAINED_ANSWERS_FOLDER`] and packs as ordinary [`Vault`] evidence, and the
//! answer model may ground a personal claim on it.
//!
//! The two folders must never overlap. Filing training output under the
//! generated folder would discount something the candidate genuinely said;
//! filing generated output under this one would launder an invention into
//! personal history, which is the failure this application exists to prevent.
//! [`crate::config::AppConfig::validate`] refuses a configuration that would let
//! them collide, and `context::package` tests the predicates in both directions.
//!
//! [`GENERATED_ANSWERS_FOLDER`]: crate::context::GENERATED_ANSWERS_FOLDER
//! [`TRAINED_ANSWERS_FOLDER`]: crate::context::TRAINED_ANSWERS_FOLDER
//! [`EvidenceSource::GeneratedAnswer`]: crate::context::EvidenceSource::GeneratedAnswer
//! [`Vault`]: crate::context::EvidenceSource::Vault

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::audio::AudioSource;
use crate::config::AppConfig;
use crate::error::Result;
use crate::ingest::{write_and_index, Ingested, Note};
use crate::vault::{VaultIndex, VaultRoot};

/// Where a training entry stands with the person reviewing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    /// Confidence cleared the threshold; filed without being asked about.
    Automatic,
    /// A person read it and said yes.
    Approved,
    /// A person changed the question, the answer or the category, then said yes.
    Edited,
}

impl ReviewStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::Approved => "approved",
            Self::Edited => "edited",
        }
    }
}

/// One line of the transcript that produced an entry.
///
/// Kept because the brief asks for the original transcript and timestamps as
/// evidence, and because a trained answer is a claim about what somebody said —
/// which is worth being able to check against the words themselves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptLine {
    pub source: AudioSource,
    pub text: String,
    pub at_ms: u64,
}

/// A captured question and answer, ready to be written.
// `confidence` is an f64, so this is `PartialEq` rather than `Eq`. Comparing two
// entries is a test convenience, never a correctness decision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrainingEntry {
    /// Stable across re-processing the same session. See [`entry_id`].
    pub id: String,
    pub question: String,
    pub answer: String,
    pub category: String,
    pub tags: Vec<String>,
    /// The session log this came from, so an entry can be traced back.
    pub session: String,
    /// Which interviewer asked, when they can be told apart.
    pub asked_by: Option<String>,
    /// Milliseconds from the start of the session.
    pub started_at_ms: u64,
    pub ended_at_ms: u64,
    /// RFC 3339, in UTC. When the entry was captured rather than when the
    /// interview happened.
    pub recorded_at: String,
    pub confidence: f64,
    pub review_status: ReviewStatus,
    /// The lines this was built from, oldest first.
    pub transcript: Vec<TranscriptLine>,
}

/// A stable identifier for one captured exchange.
///
/// Derived rather than random, so re-processing a session log produces the same
/// identifiers and therefore the same filenames — which is what stops a reprocess
/// from filling the vault with duplicates of what it already holds.
pub fn entry_id(session: &str, question_revision: u64, question: &str) -> String {
    let normalised = crate::answer::supervisor::normalize_question(question);
    let key = format!("{session}#{question_revision}#{normalised}");
    format!("tq_{}", &blake3::hash(key.as_bytes()).to_hex()[..16])
}

/// Compose the note.
///
/// No model call. The question and the answer are already words somebody said,
/// and asking a model to rewrite them would replace the record with a paraphrase
/// — which is the one thing a record of what was said must not be.
pub fn compose(entry: &TrainingEntry, folder: &str) -> Note {
    let question = entry.question.trim();
    let answer = entry.answer.trim();

    let mut markdown = String::new();
    markdown.push_str("## Question\n\n");
    if let Some(asker) = entry
        .asked_by
        .as_deref()
        .map(str::trim)
        .filter(|asker| !asker.is_empty())
    {
        let _ = writeln!(markdown, "Asked by {asker}.\n");
    }
    markdown.push_str(question);
    markdown.push_str("\n\n## Answer\n\n");
    markdown.push_str(answer);

    if !entry.transcript.is_empty() {
        markdown.push_str("\n\n## Transcript\n\n");
        for line in &entry.transcript {
            let _ = writeln!(
                markdown,
                "- `{}` **{}** — {}",
                timestamp(line.at_ms),
                speaker(line.source),
                line.text.trim()
            );
        }
    }

    markdown.push_str(
        "\n---\n\nRecorded in Training Mode from what the candidate said. Verbatim, \
         not generated.\n",
    );

    let category = crate::ingest::categorise::sanitise(&entry.category);

    Note {
        title: title_for(question),
        folder: format!("{}/{category}", folder.trim_end_matches('/')),
        markdown,
        summary: summarise(question),
        topics: entry.tags.clone(),
    }
}

/// Write it and reindex, so the next question can find it.
pub async fn store(
    vault: &VaultIndex,
    root: &VaultRoot,
    config: &AppConfig,
    entry: &TrainingEntry,
) -> Result<Ingested> {
    let note = compose(entry, &config.training.folder);
    let markdown = render(&note, entry);
    write_and_index(vault, root, config, &note, &markdown).await
}

/// Frontmatter carrying every field the brief asks an entry to keep.
///
/// Obsidian reads this as properties, and a person reading the file reads it as
/// a header. Both matter: the vault is theirs, and a note they cannot understand
/// is a note they will not trust.
fn render(note: &Note, entry: &TrainingEntry) -> String {
    let mut out = String::from("---\n");
    let _ = writeln!(out, "title: {}", yaml(&note.title));
    let _ = writeln!(out, "source: training");
    let _ = writeln!(out, "source_kind: trained_answer");
    let _ = writeln!(out, "trained: true");
    let _ = writeln!(out, "id: {}", yaml(&entry.id));
    let _ = writeln!(out, "category: {}", yaml(&entry.category));
    let _ = writeln!(out, "tags: [{}]", yaml_list(&entry.tags));
    let _ = writeln!(out, "session: {}", yaml(&entry.session));
    if let Some(asker) = entry.asked_by.as_deref() {
        let _ = writeln!(out, "asked_by: {}", yaml(asker));
    }
    let _ = writeln!(out, "answered_by: candidate");
    let _ = writeln!(out, "started_at_ms: {}", entry.started_at_ms);
    let _ = writeln!(out, "ended_at_ms: {}", entry.ended_at_ms);
    let _ = writeln!(out, "recorded_at: {}", yaml(&entry.recorded_at));
    let _ = writeln!(out, "confidence: {:.2}", entry.confidence);
    let _ = writeln!(out, "review_status: {}", entry.review_status.as_str());
    let _ = writeln!(out, "summary: {}", yaml(&note.summary));
    out.push_str("---\n\n");
    let _ = writeln!(out, "# {}\n", note.title);
    out.push_str(note.markdown.trim());
    out.push('\n');
    out
}

const fn speaker(source: AudioSource) -> &'static str {
    match source {
        AudioSource::System => "interviewer",
        AudioSource::Microphone => "candidate",
        AudioSource::Aux => "other",
    }
}

/// `hh:mm:ss` from the start of the session.
fn timestamp(at_ms: u64) -> String {
    let total = at_ms / 1_000;
    format!(
        "{:02}:{:02}:{:02}",
        total / 3_600,
        (total % 3_600) / 60,
        total % 60
    )
}

/// A filename that reads as the question it answers.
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

    let mut title = String::new();
    for word in cleaned.split_whitespace() {
        if title.chars().count() + word.chars().count() + 1 > 70 {
            break;
        }
        title.push_str(word);
        title.push(' ');
    }
    let trimmed = title.trim_end().to_owned();
    if trimmed.is_empty() {
        "Trained answer".to_owned()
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

fn yaml_list(values: &[String]) -> String {
    values
        .iter()
        .map(|value| yaml(value))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The moment an entry was captured, as RFC 3339 in UTC.
///
/// Hand-rolled because the application has no date dependency and this is the
/// only place one would be needed. Civil-from-days is Howard Hinnant's
/// algorithm, which is exact for every date this will ever see.
pub fn now_rfc3339() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    rfc3339_from_unix(seconds)
}

fn rfc3339_from_unix(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let time = seconds % 86_400;

    // Days since 1970-01-01 to a civil date.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!(
        "{year:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        time / 3_600,
        (time % 3_600) / 60,
        time % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{is_generated_answer, is_trained_answer, TRAINED_ANSWERS_FOLDER};

    fn entry() -> TrainingEntry {
        TrainingEntry {
            id: entry_id("monday", 3, "How did you cut the tail latency?"),
            question: "How did you cut the tail latency?".to_owned(),
            answer: "We replaced the allocator and pooled the request buffers; p99 went from \
                     410ms to 74ms."
                .to_owned(),
            category: "Performance".to_owned(),
            tags: vec!["latency".to_owned(), "profiling".to_owned()],
            session: "monday".to_owned(),
            asked_by: Some("Tom".to_owned()),
            started_at_ms: 412_300,
            ended_at_ms: 448_900,
            recorded_at: "2026-08-14T09:31:22Z".to_owned(),
            confidence: 0.82,
            review_status: ReviewStatus::Approved,
            transcript: vec![
                TranscriptLine {
                    source: AudioSource::System,
                    text: "How did you cut the tail latency?".to_owned(),
                    at_ms: 412_300,
                },
                TranscriptLine {
                    source: AudioSource::Microphone,
                    text: "We replaced the allocator and pooled the request buffers.".to_owned(),
                    at_ms: 418_000,
                },
            ],
        }
    }

    #[test]
    fn a_trained_entry_lands_where_it_counts_as_the_candidates_own_evidence() {
        // The distinction the two folders exist for. A note filed under the
        // generated folder would be discounted as machine-written, which is
        // exactly wrong for words the candidate said out loud.
        let note = compose(&entry(), TRAINED_ANSWERS_FOLDER);

        assert_eq!(note.folder, format!("{TRAINED_ANSWERS_FOLDER}/Performance"));
        assert!(is_trained_answer(&format!("{}/note.md", note.folder)));
        assert!(!is_generated_answer(&format!("{}/note.md", note.folder)));
    }

    #[test]
    fn a_category_cannot_move_an_entry_out_of_the_trained_folder() {
        // The category is a model's word and becomes a path segment. It files a
        // note; it must never promote one out of the folder that classifies it.
        let mut escaping = entry();
        escaping.category = "../../Projects".to_owned();
        let note = compose(&escaping, TRAINED_ANSWERS_FOLDER);

        assert!(!note.folder.contains(".."), "{}", note.folder);
        assert!(note.folder.starts_with(TRAINED_ANSWERS_FOLDER));
        assert!(is_trained_answer(&format!("{}/note.md", note.folder)));
    }

    #[test]
    fn every_field_the_brief_requires_is_in_the_frontmatter() {
        let entry = entry();
        let rendered = render(&compose(&entry, TRAINED_ANSWERS_FOLDER), &entry);

        for expected in [
            "source_kind: trained_answer",
            "trained: true",
            "id: \"tq_",
            "category: \"Performance\"",
            "tags: [\"latency\", \"profiling\"]",
            "session: \"monday\"",
            "asked_by: \"Tom\"",
            "answered_by: candidate",
            "started_at_ms: 412300",
            "ended_at_ms: 448900",
            "recorded_at: \"2026-08-14T09:31:22Z\"",
            "confidence: 0.82",
            "review_status: approved",
        ] {
            assert!(
                rendered.contains(expected),
                "missing {expected}:\n{rendered}"
            );
        }
    }

    #[test]
    fn both_halves_of_the_exchange_and_the_evidence_are_kept() {
        // An answer without its question is unusable later, and an entry without
        // its transcript is a claim about what somebody said with nothing behind
        // it.
        let entry = entry();
        let rendered = render(&compose(&entry, TRAINED_ANSWERS_FOLDER), &entry);

        assert!(rendered.contains("## Question"));
        assert!(rendered.contains("## Answer"));
        assert!(rendered.contains("## Transcript"));
        assert!(rendered.contains("How did you cut the tail latency?"));
        assert!(rendered.contains("410ms to 74ms"));
        assert!(rendered.contains("`00:06:52` **interviewer**"));
        assert!(rendered.contains("`00:06:58` **candidate**"));
        assert!(rendered.contains("Verbatim, not generated"));
    }

    #[test]
    fn the_identifier_is_stable_for_one_exchange_and_distinct_between_two() {
        // Stability is what makes reprocessing a session safe: the same exchange
        // resolves to the same filename rather than a second copy of itself.
        let first = entry_id("monday", 3, "How did you cut the tail latency?");
        assert_eq!(
            first,
            entry_id("monday", 3, "How did you cut the tail latency?")
        );
        // Normalised, so a tidied rewording is still the same exchange.
        assert_eq!(
            first,
            entry_id("monday", 3, "  How did you CUT the tail latency?! ")
        );

        assert_ne!(
            first,
            entry_id("monday", 4, "How did you cut the tail latency?")
        );
        assert_ne!(
            first,
            entry_id("tuesday", 3, "How did you cut the tail latency?")
        );
        assert_ne!(first, entry_id("monday", 3, "How did you cut memory?"));
        assert!(first.starts_with("tq_"));
    }

    #[test]
    fn quotes_in_a_question_cannot_break_the_frontmatter() {
        let mut awkward = entry();
        awkward.question = "What did \"the team\" do?".to_owned();
        let rendered = render(&compose(&awkward, TRAINED_ANSWERS_FOLDER), &awkward);

        let summary = rendered
            .lines()
            .find(|line| line.starts_with("summary:"))
            .expect("summary line");
        assert!(summary.contains("\\\""), "{summary:?}");
    }

    #[test]
    fn a_rambling_question_still_produces_an_openable_filename() {
        let mut long = entry();
        long.question = "so ".repeat(200);
        let title = compose(&long, TRAINED_ANSWERS_FOLDER).title;

        assert!(title.chars().count() <= 70, "{title:?}");
        assert!(!title.is_empty());
    }

    #[test]
    fn a_question_of_pure_punctuation_still_has_a_title() {
        let mut punctuation = entry();
        punctuation.question = "?!...".to_owned();
        assert_eq!(
            compose(&punctuation, TRAINED_ANSWERS_FOLDER).title,
            "Trained answer"
        );
    }

    #[test]
    fn timestamps_read_as_a_position_in_the_interview() {
        assert_eq!(timestamp(0), "00:00:00");
        assert_eq!(timestamp(412_300), "00:06:52");
        assert_eq!(timestamp(3_723_000), "01:02:03");
    }

    #[test]
    fn the_recorded_date_is_a_real_rfc3339_instant() {
        // Hand-rolled civil-from-days, so it is worth pinning against dates
        // whose answers are known.
        assert_eq!(rfc3339_from_unix(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339_from_unix(1_000_000_000), "2001-09-09T01:46:40Z");
        // A leap day, which is where a wrong algorithm shows itself.
        assert_eq!(rfc3339_from_unix(1_709_164_800), "2024-02-29T00:00:00Z");
        assert!(now_rfc3339().ends_with('Z'));
    }
}
