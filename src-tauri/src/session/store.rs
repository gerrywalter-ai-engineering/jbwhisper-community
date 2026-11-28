//! Session memory.
//!
//! Everything that happened in this interview, written to disk as it happens so
//! a crash ninety minutes in does not take the transcript with it.
//!
//! JSONL rather than a database: an append-only line per event survives a
//! half-written tail, can be read by anything, and never needs a migration. The
//! model reaches into it through the tools in phase 6 rather than having the
//! whole session pasted into every prompt.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::audio::AudioSource;
use crate::error::{AppError, Result};
use crate::speaker::{AttributionRevision, SpeakerAttribution};

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// One thing that happened, as written to the log.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionEvent {
    Started {
        at_ms: u64,
    },
    Transcript {
        at_ms: u64,
        source: AudioSource,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speaker: Option<SpeakerAttribution>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        overlap_group: Option<u64>,
        #[serde(default, skip_serializing_if = "is_false")]
        attribution_pending: bool,
        #[serde(default, skip_serializing_if = "AttributionRevision::is_zero")]
        attribution_revision: AttributionRevision,
    },
    Question {
        at_ms: u64,
        text: String,
        topics: Vec<String>,
    },
    Retrieval {
        at_ms: u64,
        queries: Vec<String>,
        candidates: usize,
        selected: usize,
        sufficient: bool,
    },
    Answer {
        at_ms: u64,
        question: String,
        text: String,
        /// Whether anything grounded a personal claim. Recorded because it is
        /// the one property worth auditing after the fact.
        grounded: bool,
        evidence_ids: Vec<String>,
    },
    Screenshot {
        at_ms: u64,
        display: String,
        /// Metadata only. The image itself is never written here.
        width: u32,
        height: u32,
    },
    Summary {
        at_ms: u64,
        text: String,
    },
    /// Something the live workspace did: a turn, a search, evidence, an answer
    /// version, a diagram, a switch. See [`crate::session::workspace`].
    Workspace {
        at_ms: u64,
        event: crate::session::workspace::WorkspaceEvent,
    },
}

impl SessionEvent {
    pub const fn at_ms(&self) -> u64 {
        match self {
            Self::Started { at_ms }
            | Self::Transcript { at_ms, .. }
            | Self::Question { at_ms, .. }
            | Self::Retrieval { at_ms, .. }
            | Self::Answer { at_ms, .. }
            | Self::Screenshot { at_ms, .. }
            | Self::Summary { at_ms, .. }
            | Self::Workspace { at_ms, .. } => *at_ms,
        }
    }
}

/// An append-only session log.
pub struct SessionStore {
    path: PathBuf,
    file: Mutex<std::fs::File>,
    started: std::time::Instant,
    /// Where this log's clock starts: zero for a new session, just after the
    /// last event for one that continues an earlier log.
    offset_ms: u64,
}

impl std::fmt::Debug for SessionStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl SessionStore {
    /// Open a new session log under the sessions directory.
    pub fn create(sessions_dir: &Path, name: &str) -> Result<Self> {
        std::fs::create_dir_all(sessions_dir)
            .map_err(|source| AppError::io(sessions_dir, source))?;

        let path = sessions_dir.join(format!("{}.jsonl", sanitise(name)));
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|source| AppError::io(&path, source))?;

        let store = Self {
            path,
            file: Mutex::new(file),
            started: std::time::Instant::now(),
            offset_ms: 0,
        };
        store.append(SessionEvent::Started { at_ms: 0 })?;
        Ok(store)
    }

    /// Open a new log that continues an earlier session: the earlier events
    /// are written first, verbatim, and this log's clock carries on after the
    /// last of them. The earlier file is never touched, and the new one alone
    /// is the whole record of the training so far.
    pub fn continuing(sessions_dir: &Path, name: &str, earlier: &[SessionEvent]) -> Result<Self> {
        let mut store = Self::create(sessions_dir, name)?;
        let last = earlier.iter().map(SessionEvent::at_ms).max().unwrap_or(0);
        for event in earlier {
            if matches!(event, SessionEvent::Started { .. }) {
                continue;
            }
            store.append(event.clone())?;
        }
        store.offset_ms = last.saturating_add(1_000);
        store.started = std::time::Instant::now();
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Milliseconds since the session began.
    pub fn elapsed_ms(&self) -> u64 {
        self.offset_ms + self.started.elapsed().as_millis() as u64
    }

    /// Append one event and flush it.
    ///
    /// Flushed per line on purpose: an interview is long and a crash is
    /// exactly when the log matters most. One line per event means a truncated
    /// tail costs one event, not the session.
    pub fn append(&self, event: SessionEvent) -> Result<()> {
        let line = serde_json::to_string(&event)
            .map_err(|error| AppError::internal(format!("could not encode event: {error}")))?;

        let mut file = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        writeln!(file, "{line}").map_err(|source| AppError::io(&self.path, source))?;
        file.flush()
            .map_err(|source| AppError::io(&self.path, source))
    }

    /// Read a session back.
    ///
    /// A malformed line is skipped rather than aborting the read: recovering
    /// eighty-nine minutes of a ninety-minute interview beats recovering none.
    pub fn read(path: &Path) -> Result<Vec<SessionEvent>> {
        let text = std::fs::read_to_string(path).map_err(|source| AppError::io(path, source))?;

        Ok(text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| match serde_json::from_str(line) {
                Ok(event) => Some(event),
                Err(error) => {
                    tracing::warn!(target: "session", %error, "skipping unreadable event");
                    None
                }
            })
            .collect())
    }

    /// Sessions on disk, newest first.
    pub fn list(sessions_dir: &Path) -> Result<Vec<PathBuf>> {
        if !sessions_dir.is_dir() {
            return Ok(Vec::new());
        }

        let mut sessions: Vec<PathBuf> = std::fs::read_dir(sessions_dir)
            .map_err(|source| AppError::io(sessions_dir, source))?
            .filter_map(std::result::Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "jsonl")
            })
            .collect();

        sessions.sort();
        sessions.reverse();
        Ok(sessions)
    }
}

/// Make a name safe to use as a filename.
pub(crate) fn sanitise(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '-'
            }
        })
        .collect();

    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "session".to_owned()
    } else {
        trimmed.chars().take(80).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, SessionStore) {
        let directory = tempfile::tempdir().expect("temp dir");
        let store = SessionStore::create(directory.path(), "test-session").expect("created");
        (directory, store)
    }

    #[test]
    fn a_new_session_records_that_it_started() {
        let (_directory, store) = store();
        let events = SessionStore::read(store.path()).expect("read");

        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SessionEvent::Started { .. }));
    }

    #[test]
    fn events_round_trip_through_the_log() {
        let (_directory, store) = store();

        store
            .append(SessionEvent::Transcript {
                at_ms: 100,
                source: AudioSource::System,
                text: "How did you cut latency?".into(),
                speaker: None,
                overlap_group: None,
                attribution_pending: false,
                attribution_revision: AttributionRevision::default(),
            })
            .expect("appended");
        store
            .append(SessionEvent::Answer {
                at_ms: 900,
                question: "How did you cut latency?".into(),
                text: "We replaced the allocator.".into(),
                grounded: true,
                evidence_ids: vec!["vc_1".into()],
            })
            .expect("appended");

        let events = SessionStore::read(store.path()).expect("read");
        assert_eq!(events.len(), 3);

        match &events[2] {
            SessionEvent::Answer {
                text,
                grounded,
                evidence_ids,
                ..
            } => {
                assert_eq!(text, "We replaced the allocator.");
                assert!(grounded);
                assert_eq!(evidence_ids, &vec!["vc_1".to_owned()]);
            }
            other => panic!("expected an answer, got {other:?}"),
        }
    }

    #[test]
    fn a_truncated_tail_costs_one_event_not_the_session() {
        // The crash case: the last write did not finish.
        let (_directory, store) = store();
        store
            .append(SessionEvent::Question {
                at_ms: 10,
                text: "Real question".into(),
                topics: Vec::new(),
            })
            .expect("appended");

        let mut raw = std::fs::read_to_string(store.path()).expect("read");
        raw.push_str("{\"kind\":\"answer\",\"at_ms\":20,\"ques");
        std::fs::write(store.path(), raw).expect("write");

        let events = SessionStore::read(store.path()).expect("read");
        assert_eq!(events.len(), 2, "the complete lines are recovered");
    }

    #[test]
    fn a_screenshot_event_records_metadata_and_never_the_image() {
        let (_directory, store) = store();
        store
            .append(SessionEvent::Screenshot {
                at_ms: 50,
                display: "DISPLAY1".into(),
                width: 1_280,
                height: 720,
            })
            .expect("appended");

        let raw = std::fs::read_to_string(store.path()).expect("read");
        assert!(raw.contains("DISPLAY1"));
        assert!(!raw.contains("base64"), "pixels never reach the log");
    }

    #[test]
    fn every_event_reports_when_it_happened() {
        let events = [
            SessionEvent::Started { at_ms: 0 },
            SessionEvent::Transcript {
                at_ms: 1,
                source: AudioSource::System,
                text: String::new(),
                speaker: None,
                overlap_group: None,
                attribution_pending: false,
                attribution_revision: AttributionRevision::default(),
            },
            SessionEvent::Summary {
                at_ms: 2,
                text: String::new(),
            },
        ];

        assert_eq!(events[0].at_ms(), 0);
        assert_eq!(events[1].at_ms(), 1);
        assert_eq!(events[2].at_ms(), 2);
    }

    #[test]
    fn a_session_name_becomes_a_safe_filename() {
        assert_eq!(sanitise("interview 2026/08/08"), "interview-2026-08-08");
        assert_eq!(sanitise("../../escape"), "escape");
        assert_eq!(sanitise(""), "session");
        assert_eq!(sanitise("///"), "session");
    }

    #[test]
    fn a_very_long_name_is_bounded() {
        assert!(sanitise(&"x".repeat(500)).chars().count() <= 80);
    }

    #[test]
    fn sessions_are_listed_newest_first() {
        let directory = tempfile::tempdir().expect("temp dir");
        for name in ["2026-08-01", "2026-08-09", "2026-08-05"] {
            SessionStore::create(directory.path(), name).expect("created");
        }

        let sessions = SessionStore::list(directory.path()).expect("listed");
        assert_eq!(sessions.len(), 3);
        assert!(sessions[0].to_string_lossy().contains("2026-08-09"));
    }

    #[test]
    fn listing_a_directory_that_does_not_exist_is_empty_rather_than_an_error() {
        assert!(SessionStore::list(Path::new("Z:/no/such/dir"))
            .expect("no error")
            .is_empty());
    }

    #[test]
    fn reopening_a_session_appends_rather_than_truncating() {
        let directory = tempfile::tempdir().expect("temp dir");

        let first = SessionStore::create(directory.path(), "same").expect("created");
        first
            .append(SessionEvent::Summary {
                at_ms: 1,
                text: "before".into(),
            })
            .expect("appended");
        let path = first.path().to_path_buf();
        drop(first);

        let second = SessionStore::create(directory.path(), "same").expect("reopened");
        second
            .append(SessionEvent::Summary {
                at_ms: 2,
                text: "after".into(),
            })
            .expect("appended");

        let events = SessionStore::read(&path).expect("read");
        assert_eq!(events.len(), 4, "nothing from the first run was lost");
    }
}
