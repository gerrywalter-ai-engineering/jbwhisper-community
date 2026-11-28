//! Taking it out, putting it back, and throwing it away.
//!
//! Specification §11.3 and §14, and acceptance criteria 12 and 17. Everything a
//! person can do to the training data *as data* lives here:
//!
//! ```text
//!   export ──► one JSON document, everything on disk, nothing derived
//!   import ──► the inverse, refusing a document a newer build wrote
//!   delete ──► one session, whole, and the answers it contributed
//!   reset  ──► every session, and the coverage record with them
//!   sweep  ──► whatever `session_retention_days` says may go
//! ```
//!
//! **The export is what is on disk, not a summary of it.** Round-tripping is
//! the whole test: `improvements`, `drill`, `follow_up_to`, coverage,
//! questions, analyses, reports and transcripts all survive an export and an
//! import, because the point of an export is moving to a new machine and the
//! point of a machine is that everything still works on it. Fields that were
//! added late and read with `serde(default)` are the ones an export quietly
//! drops if it is written as a projection instead of as the documents, which is
//! why it is the documents.
//!
//! **Nothing here may delete anything outside `<data_dir>/training/`.** The
//! boundary is [`TrainingStore::directory`] and it is walked rather than
//! trusted: reset removes the entries it finds under that directory and does
//! not take a path from anywhere else. The vault is not touched — the notes
//! training wrote are evidence in somebody's own Obsidian vault, deleted one at
//! a time by `delete_training_entry` — and neither is the voice profile.
//!
//! **A reset keeps the voice profile.** Deliberately, and it is the one
//! decision in this module somebody could reasonably want the other way round.
//! The profile is not an index into the training directory: every sample is a
//! whole copy of the words, keyed by a hash of them, so deleting the sessions
//! leaves nothing in it dangling. And "clear my session history" is not "forget
//! how I speak" — the second is `reset_voice_profile`, which already exists,
//! says so, and deletes the samples for real. Doing both from one button would
//! make the destructive half invisible.
//!
//! **Retention and deletion are different acts.** The sweep is a storage bound:
//! it removes old session directories and never touches `coverage.json`,
//! because coverage is deliberately the record that outlives the sessions and a
//! readiness ladder that quietly emptied itself thirty days after a training
//! sitting would be worse than the disk it saved. Deleting a session by hand is
//! a person saying *this did not happen*, so it takes that session's answers
//! out of coverage too.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::config::TrainingConfig;
use crate::error::{AppError, Result};
use crate::ingest::TranscriptLine;
use crate::training::improvement::StyleDelta;
use crate::training::report::TrainingReport;
use crate::training::session::PairAnalysis;
use crate::training::store::{
    AskedQuestion, CoverageRecord, StoredSession, TrainingStore, SESSION_VERSION,
};

/// The schema this build writes for an exported archive.
///
/// Its own version, separate from every document inside it, because the archive
/// changes when the *set* of documents changes and a session's own shape
/// changes for its own reasons.
pub const EXPORT_VERSION: u32 = 1;

/// Everything training has on disk, in one document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrainingExport {
    pub version: u32,
    /// Milliseconds since the Unix epoch. Wall clock: this document outlives
    /// the process that wrote it and usually the machine as well.
    pub exported_at_ms: u64,
    /// Everything that has ever been asked.
    pub coverage: CoverageRecord,
    pub sessions: Vec<ExportedSession>,
}

impl TrainingExport {
    /// Refuse an archive this build cannot honestly read.
    ///
    /// The rule the configuration loader and every store in this application
    /// follow: a document from a newer build may mean something else by the
    /// fields this one recognises, and importing it half-understood is how a
    /// downgrade silently loses somebody's training.
    pub fn validate(&self) -> Result<()> {
        if self.version == 0 || self.version > EXPORT_VERSION {
            return Err(AppError::validation(format!(
                "that training archive was written by a newer build (version {}, this build \
                 understands {EXPORT_VERSION})",
                self.version
            )));
        }
        self.coverage.validate()
    }
}

/// One session and every document beside it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedSession {
    pub session: StoredSession,
    /// Read with `serde(default)` throughout: a session that asked nothing, was
    /// never analysed, or ended before a report was written is ordinary, and an
    /// archive that could not represent one would refuse to import a
    /// calibration set.
    #[serde(default)]
    pub questions: Vec<AskedQuestion>,
    #[serde(default)]
    pub analysis: BTreeMap<String, PairAnalysis>,
    #[serde(default)]
    pub report: Option<TrainingReport>,
    #[serde(default)]
    pub transcript: Vec<TranscriptLine>,
}

/// What an import actually did.
///
/// Counts rather than a sentence, for the reason every other result on this
/// contract is data: the renderer writes the sentence, and specification §14's
/// trainer needs to know an import that skipped four sessions skipped them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrainingImport {
    /// Sessions written, including the ones that replaced an existing session.
    pub sessions: usize,
    /// Of those, how many were already on disk under the same identifier.
    pub sessions_replaced: usize,
    /// Sessions the archive held that this build refused to read.
    pub sessions_skipped: usize,
    /// Coverage entries added. An entry already present is not added twice.
    pub coverage_entries: usize,
}

/// Everything on disk, as JSON.
///
/// Sessions newest first, matching the order the panel lists them in, so a
/// person reading the file finds the sitting they just did at the top.
pub fn export(store: &TrainingStore, now_ms: u64) -> Result<String> {
    let sessions: Vec<ExportedSession> = store
        .sessions()
        .into_iter()
        .filter_map(|reference| {
            let session = store
                .read(&reference.id)
                .inspect_err(|error| {
                    tracing::warn!(
                        target: "training",
                        %error,
                        session = %reference.id,
                        "a training session could not be read for export"
                    );
                })
                .ok()?;
            Some(ExportedSession {
                questions: store.questions(&reference.id).questions,
                analysis: store.analysis(&reference.id),
                report: store.report(&reference.id),
                transcript: store.transcript(&reference.id),
                session,
            })
        })
        .collect();

    let archive = TrainingExport {
        version: EXPORT_VERSION,
        exported_at_ms: now_ms,
        coverage: store.coverage(),
        sessions,
    };
    serde_json::to_string_pretty(&archive)
        .map_err(|error| AppError::internal(format!("training export: {error}")))
}

/// Put an exported archive back.
///
/// Merged rather than replacing what is there: a session already on disk under
/// the same identifier is overwritten by the imported one, and everything else
/// is left alone. Somebody restoring last month's archive onto a machine they
/// have since trained on should not lose this month's work to it.
///
/// Coverage entries are added unless the same answer is already recorded — the
/// same question, at the same moment, for the same pair. The same question
/// asked twice is deliberately two entries, so the timestamp is part of the
/// identity rather than the question alone.
pub fn import(store: &TrainingStore, json: &str) -> Result<TrainingImport> {
    let archive: TrainingExport = serde_json::from_str(json).map_err(|error| {
        AppError::validation(format!("that is not a training archive: {error}"))
    })?;
    archive.validate()?;

    let existing: BTreeSet<String> = store
        .sessions()
        .into_iter()
        .map(|session| session.id)
        .collect();

    let mut summary = TrainingImport::default();
    for entry in &archive.sessions {
        // Refused one session at a time rather than refusing the archive. An
        // archive with one session from a newer build in it still holds
        // everything else, and a person restoring a backup wants the part that
        // can be read.
        if entry.session.version > SESSION_VERSION || entry.session.validate().is_err() {
            tracing::warn!(
                target: "training",
                session = %entry.session.id,
                version = entry.session.version,
                "skipping a session in the archive that this build cannot read"
            );
            summary.sessions_skipped += 1;
            continue;
        }

        store.restore_session(
            &entry.session,
            &entry.questions,
            &entry.analysis,
            entry.report.as_ref(),
            &entry.transcript,
        )?;
        summary.sessions += 1;
        if existing.contains(&entry.session.id) {
            summary.sessions_replaced += 1;
        }
    }

    let mut coverage = store.coverage();
    let mut known: BTreeSet<(String, u64, Option<String>)> = coverage
        .entries
        .iter()
        .map(|entry| {
            (
                entry.question_fingerprint.clone(),
                entry.at_ms,
                entry.pair_id.clone(),
            )
        })
        .collect();
    for entry in archive.coverage.entries {
        let key = (
            entry.question_fingerprint.clone(),
            entry.at_ms,
            entry.pair_id.clone(),
        );
        if known.insert(key) {
            coverage.entries.push(entry);
            summary.coverage_entries += 1;
        }
    }
    if summary.coverage_entries > 0 {
        store.write_coverage_record(&coverage)?;
    }

    tracing::info!(
        target: "training",
        sessions = summary.sessions,
        replaced = summary.sessions_replaced,
        skipped = summary.sessions_skipped,
        coverage = summary.coverage_entries,
        "training archive imported"
    );
    Ok(summary)
}

/// Delete one session, and the answers it put into the coverage record.
///
/// Both, because a person deleting a session is saying it did not happen, and a
/// readiness ladder still counting six system-design answers whose session is
/// gone is the machine disagreeing with them about their own history.
///
/// Entries recorded before pairs were linked to coverage cannot be found, and
/// are left. The count returned says how many *were* removed, so the panel can
/// be honest about the difference rather than claiming a clean sweep.
pub fn delete_session(store: &TrainingStore, id: &str) -> Result<usize> {
    let pairs: BTreeSet<String> = store
        .questions(id)
        .questions
        .into_iter()
        .filter_map(|question| question.pair_id)
        .collect();

    store.delete_session(id)?;

    if pairs.is_empty() {
        return Ok(0);
    }
    let mut coverage = store.coverage();
    let before = coverage.entries.len();
    coverage.entries.retain(|entry| {
        entry
            .pair_id
            .as_ref()
            .is_none_or(|pair| !pairs.contains(pair))
    });
    let removed = before - coverage.entries.len();
    if removed > 0 {
        store.write_coverage_record(&coverage)?;
    }
    Ok(removed)
}

/// Delete every training session and the coverage record with them.
///
/// Bounded to the training directory, by construction rather than by promise:
/// the entries removed are the ones found under [`TrainingStore::directory`],
/// and no path reaches this function from anywhere else. The voice profile
/// lives under `<data_dir>/voice` and is not touched; the vault is not touched;
/// the interview log under `<data_dir>/sessions` is not touched.
///
/// Returns how many session directories went, so that "nothing to delete" and
/// "deleted" are different outcomes on screen.
pub fn reset(store: &TrainingStore) -> Result<usize> {
    let directory = store.directory();
    let deleted = store.sessions().len();

    let Ok(entries) = std::fs::read_dir(directory) else {
        // No training directory is no training data, which is the state a new
        // installation is in. Nothing to do and nothing wrong.
        return Ok(0);
    };
    for entry in entries.filter_map(std::result::Result::ok) {
        let path = entry.path();
        let outcome = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        outcome.map_err(|error| AppError::io(&path, error))?;
    }

    tracing::info!(
        target: "training",
        sessions = deleted,
        path = %directory.display(),
        "training data reset; the voice profile and the vault are untouched"
    );
    Ok(deleted)
}

/// Remove sessions older than the configured retention.
///
/// `session_retention_days` has been stored since phase 1 and swept by nobody;
/// this is the sweep. Zero keeps everything, which is the default and is
/// deliberate — this is somebody's own speech, and an upgrade must never be the
/// reason it disappeared.
///
/// A session is aged from when it ended, or from when it started if it never
/// closed: a session that crashed still happened, and dating it from `None`
/// would either keep it for ever or delete it immediately depending on which
/// way the arithmetic fell.
///
/// `running` names the session in progress, which is never swept however old
/// its identifier makes it look — a session re-opened under a name used months
/// ago continues that directory, and deleting the files out from under an open
/// transcript handle is the one way this could lose something somebody is
/// saying right now.
pub fn sweep(
    store: &TrainingStore,
    config: &TrainingConfig,
    running: Option<&str>,
    now_ms: u64,
) -> Result<Vec<String>> {
    if config.session_retention_days == 0 {
        return Ok(Vec::new());
    }
    let window_ms = u64::from(config.session_retention_days).saturating_mul(86_400_000);
    let cutoff = now_ms.saturating_sub(window_ms);

    let mut removed = Vec::new();
    for session in store.sessions() {
        if running == Some(session.id.as_str()) {
            continue;
        }
        let at_ms = session.ended_at_ms.unwrap_or(session.started_at_ms);
        // Sessions dated in the future are left alone. A clock that moved
        // backwards is not a reason to delete somebody's training.
        if at_ms >= cutoff {
            continue;
        }
        // The coverage record is not touched: retention is a bound on storage,
        // not an instruction to forget what somebody has been asked. See the
        // module documentation.
        if store.delete_session(&session.id)? {
            removed.push(session.id);
        }
    }

    if !removed.is_empty() {
        tracing::info!(
            target: "training",
            sessions = removed.len(),
            days = config.session_retention_days,
            "training sessions removed by the retention sweep"
        );
    }
    Ok(removed)
}

/// The style deltas from the most recent sessions.
///
/// The supervised half of [`crate::voice::drift`]: what people actually changed
/// about the wording this application proposed. Read from the stored sessions
/// rather than from the review queue, which holds only the sitting in progress
/// — a correction made last week is exactly the one drift wants and is exactly
/// the one the queue has forgotten.
///
/// `since_ms` is where the drift window opens; a session that started before it
/// is outside the period being read and its corrections describe a different
/// month. `max_sessions` bounds the walk, so the cost of asking does not grow
/// with how much somebody has trained.
pub fn recent_corrections(
    store: &TrainingStore,
    since_ms: Option<u64>,
    max_sessions: usize,
) -> Vec<StyleDelta> {
    store
        .sessions()
        .into_iter()
        .take(max_sessions)
        .filter(|session| since_ms.is_none_or(|since| session.started_at_ms >= since))
        .filter_map(|reference| store.read(&reference.id).ok())
        .flat_map(|session| session.improvements)
        .collect()
}

/// The pace the profile had when the drift window opened.
///
/// Taken from the opening snapshot of the oldest session still inside the
/// window, because nothing else records what the pace used to be: the profile
/// holds one merged figure, and a merge keeps no history. `None` when no
/// session in the window has a snapshot, which is every session written before
/// phase 5 and every one whose voice store could not be read.
pub fn pace_before(store: &TrainingStore, since_ms: u64) -> Option<crate::voice::SpeechPace> {
    store
        .sessions()
        .into_iter()
        // Sessions come back newest first, so the oldest one still inside the
        // window is the last of them.
        .rfind(|session| session.started_at_ms >= since_ms)
        .and_then(|session| store.read(&session.id).ok())
        .and_then(|session| session.profile_before)
        .and_then(|snapshot| snapshot.pace)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioSource;
    use crate::training::kinds::CaptureKind;
    use crate::training::readiness::fingerprint;
    use crate::training::session::{TrainingMode, TrainingOptions};
    use crate::training::store::{CoverageEntry, QuestionOutcome};
    use crate::voice::VoiceCategory;

    const NOW: u64 = 1_800_000_000_000;
    const DAY_MS: u64 = 86_400_000;

    fn store() -> (tempfile::TempDir, TrainingStore) {
        let temporary = tempfile::tempdir().expect("temp dir");
        let store = TrainingStore::new(temporary.path().join("training"), "sessions");
        (temporary, store)
    }

    fn stored(id: &str, started_at_ms: u64) -> StoredSession {
        StoredSession {
            version: SESSION_VERSION,
            id: id.to_owned(),
            name: id.to_owned(),
            mode: TrainingMode::Guided,
            capture_kind: CaptureKind::Interview,
            started_at_ms,
            ended_at_ms: Some(started_at_ms + 60_000),
            captured: 2,
            saved: 1,
            pending: 1,
            rejected: 0,
            language: Some("en".to_owned()),
            config: TrainingConfig::default(),
            options: TrainingOptions::default(),
            calibration: Vec::new(),
            profile_before: None,
            profile_after: None,
            improvements: Vec::new(),
            drill: None,
        }
    }

    fn asked(pair_id: &str, follow_up_to: Option<&str>) -> AskedQuestion {
        AskedQuestion {
            revision: 1,
            question: "How did you shard the write path?".to_owned(),
            question_fingerprint: fingerprint("How did you shard the write path?"),
            follow_up_to: follow_up_to.map(str::to_owned),
            revisit_of: None,
            category: VoiceCategory::SystemDesign,
            difficulty: 3,
            capture_kind: CaptureKind::Interview,
            at_ms: NOW,
            outcome: QuestionOutcome::Answered,
            pair_id: Some(pair_id.to_owned()),
            words: 90,
            duration_ms: 45_000,
            confidence: 0.9,
            usable: true,
            needs_review: false,
            evidence_saved: true,
        }
    }

    fn coverage(pair_id: &str) -> CoverageEntry {
        CoverageEntry {
            question_fingerprint: fingerprint("How did you shard the write path?"),
            question: "How did you shard the write path?".to_owned(),
            category: VoiceCategory::SystemDesign,
            pair_id: Some(pair_id.to_owned()),
            difficulty: 3,
            at_ms: NOW,
            words: 90,
            confidence: 0.9,
            usable: true,
            capture_kind: CaptureKind::Interview,
        }
    }

    fn delta(pair_id: &str) -> StyleDelta {
        crate::training::improvement::compare(
            pair_id,
            "Well, I think it generally depends on the constraints that were in play.",
            "We sharded on tenant. The hot tenant got its own partition.",
        )
    }

    /// Write one finished session with every late-added field populated.
    fn populated(store: &TrainingStore, id: &str, started_at_ms: u64) {
        let mut session = stored(id, started_at_ms);
        session.improvements = vec![delta("tp_1")];
        session.drill = None;

        let writer = store.begin(&session).expect("session opened");
        writer
            .append_transcript(&TranscriptLine {
                source: AudioSource::Microphone,
                text: "We sharded on tenant.".to_owned(),
                at_ms: 1_000,
            })
            .expect("transcript appended");
        writer
            .record_questions(&[asked("tp_1", None), asked("tp_2", Some("tq_first"))])
            .expect("questions written");
        writer
            .update(|stored| *stored = session.clone())
            .expect("session written");
        store.record_coverage(coverage("tp_1")).expect("coverage");
    }

    #[test]
    fn an_export_round_trips_the_fields_that_were_added_late() {
        // `improvements`, `drill` and `follow_up_to` were all added behind
        // `serde(default)`, which is exactly what an export written as a
        // projection rather than as the documents would silently drop.
        let (_temporary, store) = store();
        populated(&store, "monday", NOW - DAY_MS);

        let archive = export(&store, NOW).expect("exported");
        assert_eq!(reset(&store).expect("reset"), 1);
        assert!(store.sessions().is_empty());

        let summary = import(&store, &archive).expect("imported");
        assert_eq!(summary.sessions, 1);
        assert_eq!(summary.sessions_replaced, 0);
        assert_eq!(summary.coverage_entries, 1);

        let restored = store.read("monday").expect("session back");
        assert_eq!(restored.improvements.len(), 1, "the correction survived");
        assert_eq!(restored.improvements[0].pair_id, "tp_1");
        assert_eq!(restored.mode, TrainingMode::Guided);

        let questions = store.questions("monday").questions;
        assert_eq!(questions.len(), 2);
        assert_eq!(
            questions[1].follow_up_to.as_deref(),
            Some("tq_first"),
            "the follow-up relation survived"
        );

        assert_eq!(store.transcript("monday").len(), 1);
        assert_eq!(store.coverage().entries.len(), 1);
    }

    #[test]
    fn an_archive_from_a_newer_build_is_refused_rather_than_half_understood() {
        let (_temporary, store) = store();
        populated(&store, "monday", NOW - DAY_MS);
        let archive = export(&store, NOW).expect("exported");
        let raised = archive.replace(
            &format!("\"version\": {EXPORT_VERSION}"),
            &format!("\"version\": {}", EXPORT_VERSION + 1),
        );

        let error = import(&store, &raised).expect_err("refused");
        assert!(
            error.to_string().contains("newer build"),
            "the refusal names why: {error}"
        );
    }

    #[test]
    fn deleting_a_session_takes_its_files_and_its_answers() {
        let (_temporary, store) = store();
        populated(&store, "monday", NOW - DAY_MS);
        let directory = store.session_directory("monday");
        assert!(directory.join("session.json").is_file());

        let removed = delete_session(&store, "monday").expect("deleted");

        assert_eq!(removed, 1, "the coverage entry went with it");
        assert!(!directory.exists(), "the whole directory, or none of it");
        assert!(store.coverage().entries.is_empty());
        // Deleting it twice is not a second outcome.
        assert_eq!(delete_session(&store, "monday").expect("idempotent"), 0);
    }

    #[test]
    fn a_reset_deletes_nothing_outside_the_training_directory() {
        let (temporary, store) = store();
        populated(&store, "monday", NOW - DAY_MS);

        // Neighbours under the same data directory: the voice profile, the
        // interview log, and a file at the top level.
        let data = temporary.path();
        std::fs::create_dir_all(data.join("voice")).expect("voice dir");
        std::fs::write(data.join("voice/profile.json"), "{}").expect("profile");
        std::fs::create_dir_all(data.join("sessions/monday")).expect("interview dir");
        std::fs::write(data.join("sessions/monday/session.json"), "{}").expect("interview");
        std::fs::write(data.join("config.toml"), "").expect("config");

        assert_eq!(reset(&store).expect("reset"), 1);

        assert!(store.sessions().is_empty());
        assert!(!store.coverage_path().exists(), "and the coverage with it");
        assert!(data.join("voice/profile.json").is_file());
        assert!(data.join("sessions/monday/session.json").is_file());
        assert!(data.join("config.toml").is_file());
    }

    #[test]
    fn retention_removes_the_old_and_keeps_the_coverage_record() {
        let (_temporary, store) = store();
        populated(&store, "old", NOW - 40 * DAY_MS);
        populated(&store, "recent", NOW - DAY_MS);
        let config = TrainingConfig {
            session_retention_days: 30,
            ..TrainingConfig::default()
        };

        let removed = sweep(&store, &config, None, NOW).expect("swept");

        assert_eq!(removed, vec!["old".to_owned()]);
        assert!(store.read("recent").is_ok());
        assert!(store.read("old").is_err());
        assert_eq!(
            store.coverage().entries.len(),
            2,
            "retention is a storage bound, not an instruction to forget"
        );
    }

    #[test]
    fn retention_of_zero_keeps_everything() {
        let (_temporary, store) = store();
        populated(&store, "ancient", 0);

        let removed = sweep(&store, &TrainingConfig::default(), None, NOW).expect("swept");

        assert!(removed.is_empty());
        assert!(store.read("ancient").is_ok());
    }

    #[test]
    fn the_session_in_progress_is_never_swept() {
        let (_temporary, store) = store();
        populated(&store, "old", NOW - 40 * DAY_MS);
        let config = TrainingConfig {
            session_retention_days: 30,
            ..TrainingConfig::default()
        };

        let removed = sweep(&store, &config, Some("old"), NOW).expect("swept");

        assert!(removed.is_empty());
        assert!(store.read("old").is_ok());
    }

    #[test]
    fn an_import_leaves_work_done_since_the_archive_alone() {
        let (_temporary, store) = store();
        populated(&store, "monday", NOW - 3 * DAY_MS);
        let archive = export(&store, NOW).expect("exported");

        populated(&store, "tuesday", NOW - DAY_MS);
        let summary = import(&store, &archive).expect("imported");

        assert_eq!(summary.sessions, 1);
        assert_eq!(summary.sessions_replaced, 1, "monday was already there");
        assert_eq!(
            summary.coverage_entries, 0,
            "and its answer already counted"
        );
        assert!(store.read("tuesday").is_ok(), "tuesday survived the import");
        assert_eq!(store.sessions().len(), 2);
    }

    #[test]
    fn corrections_are_read_back_from_the_sessions_that_recorded_them() {
        let (_temporary, store) = store();
        populated(&store, "monday", NOW - DAY_MS);
        populated(&store, "tuesday", NOW);

        let corrections = recent_corrections(&store, None, 8);

        assert_eq!(corrections.len(), 2);
        assert!(corrections.iter().all(|delta| delta.spoken_words > 0));

        // And a window that opens after monday reads only tuesday's.
        let inside = recent_corrections(&store, Some(NOW), 8);
        assert_eq!(inside.len(), 1);
    }
}
