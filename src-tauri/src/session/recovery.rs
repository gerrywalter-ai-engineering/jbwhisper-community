//! Recovering an interrupted session.
//!
//! A session log is append-only JSONL, so a crash costs the line that was being
//! written and nothing before it. What is missing after a crash is not the
//! data — it is anybody knowing the data is there.
//!
//! So recovery is a listing: which sessions on disk were never closed, what is
//! in them, and how much of the interview they hold. The decision about what to
//! do with one stays with the person; nothing here deletes, merges or resumes on
//! its own.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::error::Result;
use crate::session::store::{SessionEvent, SessionStore};

/// What an unfinished session contains.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recoverable {
    pub path: String,
    /// The name the session was started under.
    pub name: String,
    pub events: usize,
    pub transcript_lines: usize,
    pub questions: usize,
    pub answers: usize,
    /// Milliseconds from the first event to the last.
    pub duration_ms: u64,
    /// True when the last line was cut off mid-write — the crash itself.
    pub truncated_tail: bool,
}

impl Recoverable {
    /// Whether there is enough here to be worth offering.
    ///
    /// A session with nothing but its `Started` line is a session somebody
    /// opened and closed; listing it as recoverable would bury the real ones.
    pub const fn is_worth_recovering(&self) -> bool {
        self.transcript_lines > 0 || self.answers > 0
    }
}

/// Sessions on disk, newest first, with what each holds.
///
/// Every session is listed rather than only "unfinished" ones: a session log has
/// no closing marker, because writing one would mean a crash is indistinguishable
/// from a session that is still running. The counts are what tell somebody which
/// is which.
pub fn recoverable(sessions_dir: &Path) -> Result<Vec<Recoverable>> {
    let mut found = Vec::new();

    for path in SessionStore::list(sessions_dir)? {
        match describe(&path) {
            Ok(session) if session.is_worth_recovering() => found.push(session),
            Ok(_) => {}
            Err(error) => {
                // One unreadable session must not hide the others.
                tracing::warn!(target: "session", path = %path.display(), %error, "could not read session");
            }
        }
    }

    Ok(found)
}

/// Read one session back and summarise it.
pub fn describe(path: &Path) -> Result<Recoverable> {
    let events = SessionStore::read(path)?;

    let mut transcript_lines = 0;
    let mut questions = 0;
    let mut answers = 0;

    for event in &events {
        match event {
            SessionEvent::Transcript { .. } => transcript_lines += 1,
            SessionEvent::Question { .. } => questions += 1,
            SessionEvent::Answer { .. } => answers += 1,
            _ => {}
        }
    }

    let duration_ms = events
        .last()
        .map(SessionEvent::at_ms)
        .unwrap_or_default()
        .saturating_sub(events.first().map(SessionEvent::at_ms).unwrap_or_default());

    Ok(Recoverable {
        path: path.display().to_string(),
        name: path
            .file_stem()
            .map_or_else(String::new, |stem| stem.to_string_lossy().into_owned()),
        events: events.len(),
        transcript_lines,
        questions,
        answers,
        duration_ms,
        truncated_tail: has_truncated_tail(path),
    })
}

/// Whether the file ends mid-line.
///
/// The signature of the crash itself: every complete event ends in a newline,
/// so a final line without one is the write that did not finish. Worth showing,
/// because it tells somebody the session ended abruptly rather than being
/// closed.
fn has_truncated_tail(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|text| !text.is_empty() && !text.ends_with('\n'))
}

/// The transcript of a recovered session, oldest first.
///
/// What somebody actually wants back: what was said. Returned rather than
/// written anywhere, because where it should go is their decision.
pub fn transcript(path: &Path) -> Result<Vec<String>> {
    Ok(SessionStore::read(path)?
        .into_iter()
        .filter_map(|event| match event {
            SessionEvent::Transcript {
                source,
                text,
                speaker,
                ..
            } => {
                let label = crate::speaker::attributed_recovery_label(source, speaker.as_ref());
                Some(format!("[{label}] {}", text.trim()))
            }
            SessionEvent::Answer { question, text, .. } => {
                Some(format!("[question] {question}\n[answer] {}", text.trim()))
            }
            _ => None,
        })
        .collect())
}

/// Where a session log lives.
///
/// Sanitised the same way [`SessionStore::create`] sanitises, because the two
/// have to agree: a name that becomes `interview-2026-08-08.jsonl` on the way in
/// must resolve to that same file on the way back out. Joining the raw name also
/// meant `../../elsewhere` produced a path outside the sessions directory, which
/// is not something a function that only builds a filename should be able to do.
pub fn path_of(sessions_dir: &Path, name: &str) -> PathBuf {
    sessions_dir.join(format!("{}.jsonl", crate::session::store::sanitise(name)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioSource;

    fn session(directory: &Path, name: &str) -> SessionStore {
        SessionStore::create(directory, name).expect("created")
    }

    fn interview(directory: &Path, name: &str) -> PathBuf {
        let store = session(directory, name);

        store
            .append(SessionEvent::Transcript {
                at_ms: 1_000,
                source: AudioSource::System,
                text: "How did you cut the latency?".into(),
                speaker: None,
                overlap_group: None,
                attribution_pending: false,
                attribution_revision: crate::speaker::AttributionRevision::default(),
            })
            .expect("appended");
        store
            .append(SessionEvent::Question {
                at_ms: 1_100,
                text: "How did you cut the latency?".into(),
                topics: Vec::new(),
            })
            .expect("appended");
        store
            .append(SessionEvent::Answer {
                at_ms: 2_400,
                question: "How did you cut the latency?".into(),
                text: "We replaced the allocator.".into(),
                grounded: true,
                evidence_ids: vec!["vc_1".into()],
            })
            .expect("appended");

        store.path().to_path_buf()
    }

    #[test]
    fn an_interrupted_interview_is_listed_with_what_it_holds() {
        let directory = tempfile::tempdir().expect("temp dir");
        interview(directory.path(), "monday");

        let found = recoverable(directory.path()).expect("listed");
        assert_eq!(found.len(), 1);

        let session = &found[0];
        assert_eq!(session.name, "monday");
        assert_eq!(session.transcript_lines, 1);
        assert_eq!(session.questions, 1);
        assert_eq!(session.answers, 1);
        assert_eq!(session.duration_ms, 2_400);
    }

    #[test]
    fn a_session_somebody_opened_and_closed_is_not_offered() {
        // Listing it would bury the ones that hold an actual interview.
        let directory = tempfile::tempdir().expect("temp dir");
        session(directory.path(), "empty");

        assert!(recoverable(directory.path()).expect("listed").is_empty());
    }

    #[test]
    fn a_crash_mid_write_is_visible_as_one() {
        // Every complete event ends in a newline; a final line without one is
        // the write that did not finish.
        let directory = tempfile::tempdir().expect("temp dir");
        let path = interview(directory.path(), "crashed");

        let mut raw = std::fs::read_to_string(&path).expect("read");
        raw.push_str("{\"kind\":\"answer\",\"at_ms\":9999,\"ques");
        std::fs::write(&path, raw).expect("write");

        let session = describe(&path).expect("described");
        assert!(session.truncated_tail);
        assert_eq!(
            session.transcript_lines, 1,
            "everything before the crash survives"
        );
    }

    #[test]
    fn a_cleanly_ended_session_does_not_look_like_a_crash() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = interview(directory.path(), "clean");

        assert!(!describe(&path).expect("described").truncated_tail);
    }

    #[test]
    fn the_transcript_comes_back_in_the_order_it_was_said() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = interview(directory.path(), "monday");

        let lines = transcript(&path).expect("transcript");
        assert_eq!(lines.len(), 2, "the spoken line and the answered question");
        assert!(lines[0].contains("How did you cut the latency?"));
        assert!(lines[1].contains("We replaced the allocator."));
    }

    #[test]
    fn several_sessions_are_listed_newest_first() {
        let directory = tempfile::tempdir().expect("temp dir");
        for name in ["2026-08-01", "2026-08-09", "2026-08-05"] {
            interview(directory.path(), name);
        }

        let found = recoverable(directory.path()).expect("listed");
        assert_eq!(found.len(), 3);
        assert_eq!(found[0].name, "2026-08-09");
    }

    #[test]
    fn an_unreadable_session_does_not_hide_the_others() {
        let directory = tempfile::tempdir().expect("temp dir");
        interview(directory.path(), "good");
        std::fs::write(directory.path().join("broken.jsonl"), "{not json").expect("written");

        // The broken one parses to zero events and is simply not worth
        // recovering; the real one still comes back.
        let found = recoverable(directory.path()).expect("listed");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "good");
    }

    #[test]
    fn a_sessions_directory_that_does_not_exist_is_empty_rather_than_an_error() {
        assert!(recoverable(Path::new("Z:/no/such/dir"))
            .expect("listed")
            .is_empty());
    }

    #[test]
    fn a_session_path_is_built_from_its_name() {
        let path = path_of(Path::new("C:/data/sessions"), "monday");
        assert!(path.to_string_lossy().ends_with("monday.jsonl"));
    }

    #[test]
    fn a_session_path_agrees_with_the_name_the_log_was_created_under() {
        // `SessionStore::create` sanitises, so this has to sanitise the same
        // way or the two disagree about where a session lives.
        let directory = tempfile::tempdir().expect("temp dir");
        let store =
            SessionStore::create(directory.path(), "interview 2026/08/08").expect("created");

        assert_eq!(
            path_of(directory.path(), "interview 2026/08/08"),
            store.path()
        );
    }

    #[test]
    fn a_name_cannot_walk_out_of_the_sessions_directory() {
        let path = path_of(Path::new("C:/data/sessions"), "../../elsewhere");
        assert!(path.starts_with("C:/data/sessions"));
        assert!(path.to_string_lossy().ends_with("elsewhere.jsonl"));
    }
}
