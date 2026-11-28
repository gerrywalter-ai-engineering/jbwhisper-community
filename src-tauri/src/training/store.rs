//! Where a training session's own files live.
//!
//! ```text
//! <data_dir>/training/coverage.json     what has actually been asked, ever
//! <data_dir>/training/sessions/<session-id>/
//!     session.json      settings, mode, counters, lifecycle
//!     transcript.jsonl  one line per transcript line, appended as it arrives
//!     analysis.json     per-pair analysis        (phase 4)
//!     report.json       written once, at stop    (phase 5)
//!     audio/            only when the user explicitly enables it
//! ```
//!
//! `coverage.json` sits beside the sessions rather than inside one because it
//! is the only record that outlives them: readiness asks what this person has
//! been asked *ever*, and answering that by reading every session directory
//! would make the answer cost grow with how much somebody has trained.
//!
//! Separate from the interview log in `<data_dir>/sessions`. A training session
//! is not an interview — nothing in it was answered — and somebody deleting
//! their interviews must not lose the training data they built up doing them.
//!
//! Three properties, and each is the same one a store elsewhere in this
//! application already holds:
//!
//! * **`session.json` is written to a sibling and renamed**, so an interrupted
//!   write leaves the previous document rather than half of a new one. A file
//!   that cannot be read at all is moved aside rather than deleted, and a file
//!   from a newer build is refused with its version named rather than guessed
//!   at. [`crate::voice::store`] is the model.
//! * **`transcript.jsonl` is append-only and flushed per line**, for the reason
//!   [`crate::session::store`] gives: a crash is exactly when the log matters,
//!   and one line per event means a truncated tail costs one line.
//! * **Nothing is written under `sessions/` outside a training session.** The
//!   directory is created by [`TrainingStore::begin`] and by nothing else, and
//!   `audio/` is created only when the configuration says raw audio is being
//!   kept — so "was anything recorded" is answerable by looking.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::config::TrainingConfig;
use crate::error::{AppError, Result};
use crate::ingest::TranscriptLine;
use crate::training::kinds::CaptureKind;
use crate::training::session::{TrainingMode, TrainingOptions};
use crate::voice::VoiceCategory;

/// The schema this build writes for `session.json`.
///
/// Bumped when a stored session stops being readable as written. A document
/// from a newer build is refused rather than partially understood, for the
/// reason the configuration loader refuses one: its known fields may mean
/// something else.
pub const SESSION_VERSION: u32 = 1;

/// The schema this build writes for `coverage.json`.
///
/// Separate from [`SESSION_VERSION`] because the two documents change for
/// different reasons, and a session-shape change must not make somebody's whole
/// training history unreadable.
pub const COVERAGE_VERSION: u32 = 1;

/// The schema this build writes for `questions.json`.
///
/// Its own version for the reason [`COVERAGE_VERSION`] has one: what was asked
/// in one session and what has ever been asked change for different reasons.
pub const QUESTIONS_VERSION: u32 = 1;

const SESSION_FILE: &str = "session.json";
const TRANSCRIPT_FILE: &str = "transcript.jsonl";
/// What a model made of each pair, keyed by pair identifier.
const ANALYSIS_FILE: &str = "analysis.json";
/// Every question this session actually put to the candidate.
const QUESTIONS_FILE: &str = "questions.json";
/// Written once, at stop. Its presence is what `has_report` reports.
const REPORT_FILE: &str = "report.json";
const AUDIO_DIR: &str = "audio";
const COVERAGE_FILE: &str = "coverage.json";

/// Training-store writes that failed, for the life of this process.
///
/// Specification §18 lists "training-store failures" as a system metric, and
/// there is nowhere else it could honestly be counted: every write in this
/// module is deliberately silent about failure — the answer matters more than
/// the note about it — so a failure leaves a line in the log and nothing a
/// person could ever total up.
///
/// Process-wide rather than per-store because [`TrainingStore`] is addressed
/// afresh at each call site: a counter on the handle would be a counter on a
/// value that lives for one function call. Reset only by restarting, which is
/// what "for the life of this process" means.
static STORE_FAILURES: AtomicUsize = AtomicUsize::new(0);

/// Count one training-store write that did not land.
pub fn record_store_failure() {
    STORE_FAILURES.fetch_add(1, Ordering::Relaxed);
}

/// How many training-store writes have failed since launch.
pub fn store_failures() -> usize {
    STORE_FAILURES.load(Ordering::Relaxed)
}

/// One training session as it is kept on disk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredSession {
    pub version: u32,
    /// Also the directory name. Derived from the session's name, so a session
    /// re-opened under the same name continues its own folder rather than
    /// starting a second one beside it.
    pub id: String,
    pub name: String,
    pub mode: TrainingMode,
    pub capture_kind: CaptureKind,
    /// Milliseconds since the Unix epoch. Wall clock, because this outlives the
    /// process that wrote it — unlike the session-relative timestamps on the
    /// transcript lines, which are positions within it.
    pub started_at_ms: u64,
    /// `None` while the session is running, and after a crash. A closing marker
    /// that was written optimistically would make the two indistinguishable.
    pub ended_at_ms: Option<u64>,
    pub captured: u64,
    pub saved: u64,
    pub pending: u64,
    pub rejected: u64,
    /// The transcription language hint in force. `None` means the provider was
    /// left to detect it, which is what a multilingual interview wants.
    pub language: Option<String>,
    /// The configuration that governed this session.
    ///
    /// A snapshot rather than a reference to the current settings: a report
    /// read next month has to be able to say what the thresholds were at the
    /// time, and the live configuration will have moved on.
    pub config: TrainingConfig,
    /// What the session was started with, for the phases that read it.
    pub options: TrainingOptions,
    /// What a calibration measured, one entry per script that was actually
    /// spoken.
    ///
    /// Empty in every other mode. Added after version 1 shipped and read with
    /// `serde(default)` rather than behind a version bump: a session from an
    /// older build has no calibration in it, which is exactly what an empty
    /// list says, and raising the version would make every one of those
    /// unreadable.
    #[serde(default)]
    pub calibration: Vec<crate::training::CalibrationResult>,
    /// The voice profile as it stood when this session started.
    ///
    /// Snapshotted rather than reconstructed. The report says what a session
    /// changed, and by the time anybody asks for it the profile has already
    /// moved — there is no record of what it used to be, and deriving one
    /// backwards from the samples it added would be a guess dressed as a
    /// measurement.
    ///
    /// `None` for a session written before this field existed, and for one
    /// whose voice store could not be read. Read with `serde(default)` rather
    /// than behind a version bump, for the reason [`Self::calibration`] gives.
    #[serde(default)]
    pub profile_before: Option<crate::training::report::ProfileSnapshot>,
    /// The voice profile as it stood when this session stopped.
    ///
    /// Kept beside the opening snapshot so that "what did this session teach"
    /// stays answerable next month, when the profile has moved on again.
    #[serde(default)]
    pub profile_after: Option<crate::training::report::ProfileSnapshot>,
    /// What the candidate changed about the wording they were given, one entry
    /// per pair somebody improved.
    ///
    /// Specification §9.7 and design decision D8: `captured != preferred` has
    /// to stay reconstructable, and the pair itself does not survive the
    /// session — the review queue is cleared when the next one starts. Read
    /// with `serde(default)` rather than behind a version bump, for the reason
    /// [`Self::calibration`] gives.
    #[serde(default)]
    pub improvements: Vec<crate::training::improvement::StyleDelta>,
    /// What a drill was, and what each of its steps measured.
    ///
    /// `None` in every other mode. Here rather than in a list beside the
    /// calibration results because a drill session runs exactly one drill —
    /// `start_drill` is what opens the session — and because the plan and the
    /// measurements only mean anything together: a duration of 41 seconds is a
    /// fact about the 45-second step and nothing on its own.
    #[serde(default)]
    pub drill: Option<crate::training::drills::DrillSummary>,
}

impl StoredSession {
    /// Refuse a document this build cannot honestly read.
    pub fn validate(&self) -> Result<()> {
        if self.version == 0 || self.version > SESSION_VERSION {
            return Err(AppError::validation(format!(
                "training session `{}` was written by a newer build (version {}, this build \
                 understands {SESSION_VERSION})",
                self.id, self.version
            )));
        }
        if self.id.trim().is_empty() {
            return Err(AppError::validation("a training session needs an id"));
        }
        Ok(())
    }
}

/// One stored session, as the panel lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrainingSessionRef {
    pub id: String,
    pub name: String,
    pub mode: TrainingMode,
    pub started_at_ms: u64,
    pub ended_at_ms: Option<u64>,
    pub captured: u64,
    pub saved: u64,
    /// Whether an end-of-session report was written for it.
    pub has_report: bool,
}

/// One question that was actually put to the candidate, and what came back.
///
/// The record readiness is computed from. Nothing else in the application knows
/// what has been *asked* — the voice profile knows which samples were kept, and
/// a sample that was refused for being three words long is invisible to it, so
/// a category could be asked about ten times and still look untouched.
///
/// One entry per accepted pair, whatever produced it: live pairing, a
/// transcript read afterwards, a guided question, a drill, or a calibration
/// passage. A calibration is recorded and then never counted towards a
/// category, which is why [`Self::capture_kind`] is here: reading a passage
/// aloud is not answering a question, and the file has to be able to say so
/// without the reader re-deriving it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverageEntry {
    /// The normalised question, hashed. The application's one normaliser —
    /// [`crate::answer::supervisor::normalize_question`] — so "the same
    /// question" means the same thing here as it does to the pairing machine
    /// and to the harvester.
    pub question_fingerprint: String,
    pub question: String,
    pub category: VoiceCategory,
    /// The pair this entry was recorded for.
    ///
    /// The link a category correction needs. A reviewer who moves a pair from
    /// Leadership to System Design has to move the coverage entry with it, or
    /// readiness carries on counting that answer under a subject nobody
    /// answered — and the fingerprint cannot identify it, because the same
    /// question asked twice is deliberately two entries.
    ///
    /// `None` for entries written before this field existed. Read with
    /// `serde(default)` rather than behind a version bump, for the reason
    /// [`StoredSession::calibration`] gives: an older record simply has no
    /// pair recorded, which is exactly what `None` says.
    #[serde(default)]
    pub pair_id: Option<String>,
    /// 1–5, the ladder of specification §7 step 3. Zero when nothing graded
    /// this question, which is every live and harvested capture: an
    /// interviewer's question has no level.
    pub difficulty: u8,
    /// Milliseconds since the Unix epoch. Wall clock, because recency is
    /// measured against today rather than against the session it came from.
    pub at_ms: u64,
    pub words: usize,
    pub confidence: f64,
    /// Whether this cleared the gates it was eligible for: spoken by the
    /// candidate, long enough to be worth learning from, and allowed to become
    /// either evidence or voice.
    pub usable: bool,
    /// Why it was captured, and therefore whether it counts towards a category
    /// at all. See [`crate::training::kinds`].
    pub capture_kind: CaptureKind,
}

impl CoverageEntry {
    /// Whether this counts towards its category's readiness.
    ///
    /// A calibration does not, at any confidence and however long it ran:
    /// reading a passage aloud teaches delivery, and a category's readiness is
    /// a statement about how well somebody answers *questions* in it.
    pub const fn counts_towards_a_category(&self) -> bool {
        match self.capture_kind {
            CaptureKind::Interview | CaptureKind::WarmUp | CaptureKind::Drill => true,
            CaptureKind::ReadingCalibration | CaptureKind::ParaphraseCalibration => false,
        }
    }
}

crate::macros::string_enum! {
    /// What became of one question that was put to the candidate.
    ///
    /// The record `coverage.json` cannot hold. Coverage gains an entry when an
    /// *answer* arrives, so a question asked into silence, or one the candidate
    /// waved away, leaves no trace there at all — and specification §18 asks for
    /// "questions attempted" and "rejected answers", neither of which is
    /// derivable from a file that only knows about answers.
    QuestionOutcome {
        /// Asked, and the answer has not closed yet. The state a record is
        /// written in, and never a state it should be read in: a session that
        /// ended settles every one of these.
        Asked => "asked",
        /// An answer came back and became a pair.
        Answered => "answered",
        /// A pair somebody threw away.
        Rejected => "rejected",
        /// The candidate moved on without answering. A decision they made,
        /// which is why it is not [`Self::Unanswered`].
        Skipped => "skipped",
        /// The session ended with nothing said to it.
        Unanswered => "unanswered",
    }
}

/// One question this session actually put to the candidate.
///
/// Written when the question is *asked* and completed when its answer closes —
/// which is the whole reason this file exists beside `coverage.json`. Readiness
/// counts answers, and must go on counting only answers; a report counts
/// questions, and a question nobody answered is exactly the one a report should
/// be able to show.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AskedQuestion {
    /// Its place in the session. The pairing machine's own revision, which is
    /// what tells one question from the next while it is still being refined —
    /// understanding tidies the wording as it hears more, and every reading of
    /// the same revision is the same question being asked.
    pub revision: u64,
    pub question: String,
    /// The normalised question, hashed, by the application's one normaliser.
    pub question_fingerprint: String,
    /// The identifier of the question this one followed on from.
    ///
    /// Specification §4.3 lists the follow-up relation among the things a
    /// simulation must capture, and this is where it survives the session: the
    /// question itself lives in memory for as long as the run does, and the
    /// relation has to outlast it. `None` for a question that changed the
    /// subject, which is most of them. Read with `serde(default)`, so a record
    /// written before follow-ups existed reads as what it is.
    #[serde(default)]
    pub follow_up_to: Option<String>,
    /// The pair holding the answer this question got the last time it was
    /// asked.
    ///
    /// `Some` only on a revisit — [`crate::training::revisit`] — and it is what
    /// makes one worth doing: the record of a second attempt that does not say
    /// what the first one was is a record of the same question twice. It
    /// outlasts the run for the same reason [`Self::follow_up_to`] does, and is
    /// read with `serde(default)` for the same reason too.
    #[serde(default)]
    pub revisit_of: Option<String>,
    pub category: VoiceCategory,
    /// 1–5, or `0` for a question nobody graded.
    pub difficulty: u8,
    pub capture_kind: CaptureKind,
    /// Milliseconds since the Unix epoch.
    pub at_ms: u64,
    pub outcome: QuestionOutcome,
    /// The pair the answer became, once one did.
    pub pair_id: Option<String>,
    pub words: usize,
    pub duration_ms: u64,
    pub confidence: f64,
    /// Whether the answer cleared the gates it was eligible for — the same
    /// question [`CoverageEntry::usable`] answers, and it is "did this teach
    /// anything".
    pub usable: bool,
    /// Whether the pair was left for a person rather than filed on its own.
    ///
    /// A different question from [`Self::usable`], and deliberately allowed to
    /// be true at the same time: one is about what the answer taught, the other
    /// about whether the machine was sure enough to act alone.
    pub needs_review: bool,
    /// Whether a vault entry was written for it.
    pub evidence_saved: bool,
}

impl AskedQuestion {
    /// Whether an answer ever arrived for this question.
    pub const fn answered(&self) -> bool {
        matches!(
            self.outcome,
            QuestionOutcome::Answered | QuestionOutcome::Rejected
        )
    }
}

/// Every question one session asked, as it is kept on disk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionRecord {
    pub version: u32,
    pub questions: Vec<AskedQuestion>,
}

impl Default for QuestionRecord {
    fn default() -> Self {
        Self {
            version: QUESTIONS_VERSION,
            questions: Vec::new(),
        }
    }
}

impl QuestionRecord {
    /// Refuse a document this build cannot honestly read.
    pub fn validate(&self) -> Result<()> {
        if self.version == 0 || self.version > QUESTIONS_VERSION {
            return Err(AppError::validation(format!(
                "a training session's question record was written by a newer build (version {}, \
                 this build understands {QUESTIONS_VERSION})",
                self.version
            )));
        }
        Ok(())
    }
}

/// Everything that has ever been asked, as it is kept on disk.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverageRecord {
    pub version: u32,
    pub entries: Vec<CoverageEntry>,
}

impl Default for CoverageRecord {
    /// Nothing asked yet, which is what a first run looks like.
    fn default() -> Self {
        Self {
            version: COVERAGE_VERSION,
            entries: Vec::new(),
        }
    }
}

impl CoverageRecord {
    /// Refuse a document this build cannot honestly read.
    pub fn validate(&self) -> Result<()> {
        if self.version == 0 || self.version > COVERAGE_VERSION {
            return Err(AppError::validation(format!(
                "the training coverage record was written by a newer build (version {}, this \
                 build understands {COVERAGE_VERSION})",
                self.version
            )));
        }
        Ok(())
    }

    /// The entries that count towards a category's readiness.
    pub fn counted(&self) -> impl Iterator<Item = &CoverageEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.counts_towards_a_category())
    }
}

/// The training directory, and the sessions folder inside it.
#[derive(Debug, Clone)]
pub struct TrainingStore {
    directory: PathBuf,
    root: PathBuf,
}

impl TrainingStore {
    /// Address the store. Creates nothing: a session directory appears when a
    /// session starts and at no other time.
    pub fn new(training_dir: impl AsRef<Path>, sessions_folder: &str) -> Self {
        let directory = training_dir.as_ref().to_path_buf();
        let root = directory.join(crate::session::store::sanitise(sessions_folder));
        Self { directory, root }
    }

    /// Where sessions are written.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The training directory itself — the boundary every data-control
    /// operation is confined to.
    ///
    /// Exposed so that [`crate::training::data`] can say, and prove, that
    /// deleting training data deletes nothing else: the reset walks this
    /// directory rather than being handed a path and trusting it.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Where one session's files live.
    pub fn session_directory(&self, id: &str) -> PathBuf {
        self.directory_for(id)
    }

    /// Where `coverage.json` lives.
    pub fn coverage_path(&self) -> PathBuf {
        self.directory.join(COVERAGE_FILE)
    }

    /// Everything that has ever been asked.
    ///
    /// Never fails: no file is nothing asked, and an unreadable one is moved
    /// aside and treated the same way. Readiness that refused to render because
    /// one document was damaged would take the whole training panel with it,
    /// and the record is rebuilt by training again.
    pub fn coverage(&self) -> CoverageRecord {
        read_coverage(&self.coverage_path()).unwrap_or_else(|error| {
            tracing::warn!(
                target: "training",
                %error,
                "the training coverage record could not be read; starting from an empty one"
            );
            CoverageRecord::default()
        })
    }

    /// Append one question that was actually asked.
    ///
    /// Read-modify-write rather than an append-only log, because readiness
    /// reads the whole record every time it is asked and a JSON array is the
    /// cheapest thing to read whole. The same fingerprint may appear more than
    /// once: asking the same question again is a real event and the second
    /// answer is a second sample — what must not happen is the *same capture*
    /// being recorded twice, which is why the caller is
    /// [`crate::training::session::TrainingSession::queue_capture`], the one
    /// door into the review queue, and why it refuses a pair it already holds.
    pub fn record_coverage(&self, entry: CoverageEntry) -> Result<()> {
        let mut record = self.coverage();
        record.entries.push(entry);
        self.write_coverage(&record)
    }

    /// Move one pair's coverage entry to the category a reviewer chose.
    ///
    /// Specification §7 step 6 lists "correct category" as a review action, and
    /// a correction that stopped at the review panel would be a correction in
    /// name only: readiness is computed from this record, so a pair filed under
    /// the wrong subject goes on making that subject look trained until
    /// somebody re-trains it by hand.
    ///
    /// Returns whether an entry was actually moved. `false` is ordinary rather
    /// than exceptional — a pair captured before this field existed has no
    /// entry to find, and a coverage record that was never written has none at
    /// all.
    pub fn recategorise(&self, pair_id: &str, category: VoiceCategory) -> Result<bool> {
        let mut record = self.coverage();
        let mut moved = false;
        for entry in &mut record.entries {
            if entry.pair_id.as_deref() == Some(pair_id) && entry.category != category {
                entry.category = category;
                moved = true;
            }
        }
        if !moved {
            return Ok(false);
        }
        self.write_coverage(&record)?;
        Ok(true)
    }

    /// Write the coverage record back whole.
    ///
    /// The one write in this module that shrinks the record, which is why it is
    /// separate from [`Self::record_coverage`]: deleting a session takes its
    /// answers out of the readiness that was computed from them, and there is
    /// no other way to do that than to rewrite the file.
    pub fn write_coverage_record(&self, record: &CoverageRecord) -> Result<()> {
        self.write_coverage(record)
    }

    fn write_coverage(&self, record: &CoverageRecord) -> Result<()> {
        std::fs::create_dir_all(&self.directory)
            .map_err(|error| AppError::io(&self.directory, error))?;
        let json = serde_json::to_string_pretty(record)
            .map_err(|error| AppError::internal(format!("training coverage: {error}")))?;

        let path = self.coverage_path();
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, json).map_err(|error| AppError::io(&temporary, error))?;
        std::fs::rename(&temporary, &path).map_err(|error| AppError::io(&path, error))
    }

    /// Open a session's directory and write its opening `session.json`.
    ///
    /// The identifier is sanitised here as well as by the caller, because this
    /// is the line that turns a name into a path.
    pub fn begin(&self, session: &StoredSession) -> Result<SessionWriter> {
        session.validate()?;
        let directory = self.directory_for(&session.id);
        std::fs::create_dir_all(&directory).map_err(|error| AppError::io(&directory, error))?;

        // Only when somebody has asked for it. Specification §11.3 and
        // acceptance criterion 16: raw audio is not persisted by default, and
        // an empty directory sitting there suggesting otherwise is its own
        // kind of wrong.
        if session.config.retain_raw_audio {
            let audio = directory.join(AUDIO_DIR);
            std::fs::create_dir_all(&audio).map_err(|error| AppError::io(&audio, error))?;
        }

        write_session(&directory, session)?;

        let path = directory.join(TRANSCRIPT_FILE);
        let transcript = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|error| AppError::io(&path, error))?;

        tracing::info!(
            target: "training",
            id = %session.id,
            path = %directory.display(),
            "training session opened on disk"
        );
        Ok(SessionWriter {
            directory,
            session: Mutex::new(session.clone()),
            transcript: Mutex::new(transcript),
        })
    }

    /// Every stored session, newest first.
    ///
    /// Never fails: a training directory that does not exist yet is no
    /// sessions, and one unreadable session is one session missing from the
    /// list rather than an empty panel. Each unreadable document is moved
    /// aside by [`Self::read`] as it is met, so the next listing is clean.
    pub fn sessions(&self) -> Vec<TrainingSessionRef> {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return Vec::new();
        };

        let mut sessions: Vec<TrainingSessionRef> = entries
            .filter_map(std::result::Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .filter_map(|directory| {
                let session = read_session(&directory)
                    .inspect_err(|error| {
                        tracing::warn!(
                            target: "training",
                            %error,
                            path = %directory.display(),
                            "skipping a training session that could not be read"
                        );
                    })
                    .ok()?;
                Some(TrainingSessionRef {
                    id: session.id,
                    name: session.name,
                    mode: session.mode,
                    started_at_ms: session.started_at_ms,
                    ended_at_ms: session.ended_at_ms,
                    captured: session.captured,
                    saved: session.saved,
                    has_report: directory.join(REPORT_FILE).is_file(),
                })
            })
            .collect();

        sessions.sort_by(|left, right| {
            right
                .started_at_ms
                .cmp(&left.started_at_ms)
                .then_with(|| left.id.cmp(&right.id))
        });
        sessions
    }

    /// Read one stored session.
    pub fn read(&self, id: &str) -> Result<StoredSession> {
        read_session(&self.directory_for(id))
    }

    /// Every question one session put to the candidate.
    ///
    /// Never fails, for the reason [`Self::coverage`] does not: a session with
    /// no question record asked nothing this build can see, and an unreadable
    /// one is moved aside and treated the same way. A report that refused to
    /// render because one document was damaged would be worse than a report
    /// that is short of one session's questions.
    pub fn questions(&self, id: &str) -> QuestionRecord {
        let path = self.directory_for(id).join(QUESTIONS_FILE);
        read_questions(&path).unwrap_or_else(|error| {
            tracing::warn!(
                target: "training",
                %error,
                session = %id,
                "a training session's question record could not be read"
            );
            QuestionRecord::default()
        })
    }

    /// What a model made of each of one session's pairs, keyed by pair.
    ///
    /// Empty when the session has no analysis file, which is ordinary: a
    /// calibration set raises none of the questions an analysis asks, and a
    /// harvest answers them in its own single read.
    pub fn analysis(
        &self,
        id: &str,
    ) -> std::collections::BTreeMap<String, crate::training::session::PairAnalysis> {
        let path = self.directory_for(id).join(ANALYSIS_FILE);
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    /// What a model made of one pair, wherever it was captured.
    ///
    /// The review panel holds the analysis on the pair itself, but only for as
    /// long as the queue does — which is until the session is restarted. A pair
    /// somebody opens next week is in a file, and this is how it is found: the
    /// identifier is content-derived and unique, so the first session directory
    /// that has it is the one it came from. Newest first, because that is where
    /// a pair somebody is still thinking about will be.
    pub fn find_analysis(&self, pair_id: &str) -> Option<crate::training::session::PairAnalysis> {
        self.sessions()
            .into_iter()
            .find_map(|session| self.analysis(&session.id).remove(pair_id))
    }

    /// The end-of-session report, for a session that has one.
    ///
    /// `None` when no report was written — a session that is still running, or
    /// one that ended badly enough that stopping never reached the write.
    pub fn report(&self, id: &str) -> Option<crate::training::report::TrainingReport> {
        let path = self.directory_for(id).join(REPORT_FILE);
        let raw = std::fs::read_to_string(&path).ok()?;
        serde_json::from_str(&raw)
            .inspect_err(|error| {
                tracing::warn!(
                    target: "training",
                    %error,
                    path = %path.display(),
                    "a training report could not be read"
                );
            })
            .ok()
    }

    /// Every transcribed line one session recorded, in the order they arrived.
    ///
    /// Never fails, for the reason [`Self::coverage`] does not. A truncated
    /// tail costs the lines it truncated and nothing else — which is the
    /// property the append-per-line write was chosen for — so a line that will
    /// not parse is dropped with a warning rather than taking the session's
    /// whole transcript with it.
    pub fn transcript(&self, id: &str) -> Vec<TranscriptLine> {
        let path = self.directory_for(id).join(TRANSCRIPT_FILE);
        let Ok(raw) = std::fs::read_to_string(&path) else {
            return Vec::new();
        };
        raw.lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| {
                serde_json::from_str::<TranscriptLine>(line)
                    .inspect_err(|error| {
                        tracing::warn!(
                            target: "training",
                            %error,
                            path = %path.display(),
                            "skipping a transcript line that could not be read"
                        );
                    })
                    .ok()
            })
            .collect()
    }

    /// Write one whole session directory back, as it was exported.
    ///
    /// The inverse of reading one, and deliberately not [`Self::begin`]: a
    /// restored session is finished rather than running, so it opens no
    /// transcript handle, and it never creates `audio/` — the export carries no
    /// audio, and an empty directory suggesting otherwise would break the one
    /// property that makes "was anything recorded" answerable by looking.
    ///
    /// A session already on disk under this identifier is replaced whole. Half
    /// of an imported session beside half of an existing one would be a
    /// document whose analysis described pairs its questions never mention.
    pub fn restore_session(
        &self,
        session: &StoredSession,
        questions: &[AskedQuestion],
        analysis: &std::collections::BTreeMap<String, crate::training::session::PairAnalysis>,
        report: Option<&crate::training::report::TrainingReport>,
        transcript: &[TranscriptLine],
    ) -> Result<()> {
        session.validate()?;
        let directory = self.directory_for(&session.id);
        if directory.exists() {
            std::fs::remove_dir_all(&directory).map_err(|error| AppError::io(&directory, error))?;
        }
        std::fs::create_dir_all(&directory).map_err(|error| AppError::io(&directory, error))?;

        write_session(&directory, session)?;
        if !questions.is_empty() {
            write_json_at(
                &directory,
                QUESTIONS_FILE,
                &QuestionRecord {
                    version: QUESTIONS_VERSION,
                    questions: questions.to_vec(),
                },
            )?;
        }
        if !analysis.is_empty() {
            write_json_at(&directory, ANALYSIS_FILE, analysis)?;
        }
        if let Some(report) = report {
            write_json_at(&directory, REPORT_FILE, report)?;
        }
        if !transcript.is_empty() {
            let path = directory.join(TRANSCRIPT_FILE);
            let mut encoded = String::new();
            for line in transcript {
                let json = serde_json::to_string(line).map_err(|error| {
                    AppError::internal(format!("could not encode a transcript line: {error}"))
                })?;
                encoded.push_str(&json);
                encoded.push('\n');
            }
            std::fs::write(&path, encoded).map_err(|error| AppError::io(&path, error))?;
        }
        Ok(())
    }

    /// Remove one session's directory, whole.
    ///
    /// Whole or not at all: `session.json` without the `questions.json` beside
    /// it is a session that claims to have asked nine questions and can name
    /// none of them, which reads as corruption rather than as deletion. So the
    /// directory goes, with every document in it, including the `audio/` a
    /// session that was recording would have.
    ///
    /// Returns whether there was anything there. `false` is ordinary: deleting
    /// a session twice is not two different outcomes.
    pub fn delete_session(&self, id: &str) -> Result<bool> {
        let directory = self.directory_for(id);
        if !directory.exists() {
            return Ok(false);
        }
        std::fs::remove_dir_all(&directory).map_err(|error| AppError::io(&directory, error))?;
        tracing::info!(
            target: "training",
            session = %id,
            path = %directory.display(),
            "training session deleted"
        );
        Ok(true)
    }

    fn directory_for(&self, id: &str) -> PathBuf {
        self.root.join(crate::session::store::sanitise(id))
    }
}

/// One session's open files, for as long as it is running.
pub struct SessionWriter {
    directory: PathBuf,
    session: Mutex<StoredSession>,
    transcript: Mutex<std::fs::File>,
}

impl std::fmt::Debug for SessionWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionWriter")
            .field("directory", &self.directory)
            .finish_non_exhaustive()
    }
}

impl SessionWriter {
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Append one transcribed line, flushed immediately.
    pub fn append_transcript(&self, line: &TranscriptLine) -> Result<()> {
        let encoded = serde_json::to_string(line).map_err(|error| {
            AppError::internal(format!("could not encode a transcript line: {error}"))
        })?;
        let path = self.directory.join(TRANSCRIPT_FILE);

        let mut file = self
            .transcript
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        writeln!(file, "{encoded}").map_err(|error| AppError::io(&path, error))?;
        file.flush().map_err(|error| AppError::io(&path, error))
    }

    /// Keep what a model made of one pair, beside the session it came from.
    ///
    /// Design decision D5. Read-modify-write of a small map rather than an
    /// append-only log: a pair is analysed once, a session holds a few dozen of
    /// them, and a document a person can open and read is worth more here than
    /// a saving that would be measured in microseconds.
    ///
    /// Written to a sibling and renamed, like `session.json`, so an interrupted
    /// write leaves the previous document rather than half of a new one.
    pub fn record_analysis(
        &self,
        pair_id: &str,
        analysis: &crate::training::session::PairAnalysis,
    ) -> Result<()> {
        let path = self.directory.join(ANALYSIS_FILE);
        let mut analysed: std::collections::BTreeMap<
            String,
            crate::training::session::PairAnalysis,
        > = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        analysed.insert(pair_id.to_owned(), analysis.clone());

        let json = serde_json::to_string_pretty(&analysed)
            .map_err(|error| AppError::internal(format!("training analysis: {error}")))?;
        std::fs::create_dir_all(&self.directory)
            .map_err(|error| AppError::io(&self.directory, error))?;
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, json).map_err(|error| AppError::io(&temporary, error))?;
        std::fs::rename(&temporary, &path).map_err(|error| AppError::io(&path, error))
    }

    /// Keep every question this session has asked so far.
    ///
    /// The whole list rather than an append, for the reason `analysis.json` is
    /// rewritten whole: a record is *completed* when its answer closes, so the
    /// document is not append-only however it is written, and a small file a
    /// person can open is worth more here than a saving measured in
    /// microseconds. Sibling then rename, like every other document in this
    /// module.
    pub fn record_questions(&self, questions: &[AskedQuestion]) -> Result<()> {
        let record = QuestionRecord {
            version: QUESTIONS_VERSION,
            questions: questions.to_vec(),
        };
        self.write_json(QUESTIONS_FILE, &record)
    }

    /// Write the end-of-session report. Once, at stop.
    pub fn record_report(&self, report: &crate::training::report::TrainingReport) -> Result<()> {
        self.write_json(REPORT_FILE, report)
    }

    fn write_json<T: Serialize>(&self, file: &str, value: &T) -> Result<()> {
        write_json_at(&self.directory, file, value)
    }

    /// Change the stored session and write it out again.
    pub fn update(&self, change: impl FnOnce(&mut StoredSession)) -> Result<()> {
        let session = {
            let mut session = self.session.lock().unwrap_or_else(PoisonError::into_inner);
            change(&mut session);
            session.clone()
        };
        write_session(&self.directory, &session)
    }

    /// What is currently recorded for this session.
    pub fn session(&self) -> StoredSession {
        self.session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Write one of a session's documents to a sibling and rename it into place.
///
/// The one place that dance is written, so a document added later cannot get it
/// subtly wrong: create the directory, encode, write beside, rename over.
fn write_json_at<T: Serialize>(directory: &Path, file: &str, value: &T) -> Result<()> {
    let json = serde_json::to_string_pretty(value)
        .map_err(|error| AppError::internal(format!("training {file}: {error}")))?;
    std::fs::create_dir_all(directory).map_err(|error| AppError::io(directory, error))?;

    let path = directory.join(file);
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, json).map_err(|error| AppError::io(&temporary, error))?;
    std::fs::rename(&temporary, &path).map_err(|error| AppError::io(&path, error))
}

/// Write `session.json` to a sibling and rename it into place.
fn write_session(directory: &Path, session: &StoredSession) -> Result<()> {
    std::fs::create_dir_all(directory).map_err(|error| AppError::io(directory, error))?;
    let json = serde_json::to_string_pretty(session)
        .map_err(|error| AppError::internal(format!("training session: {error}")))?;

    let path = directory.join(SESSION_FILE);
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, json).map_err(|error| AppError::io(&temporary, error))?;
    std::fs::rename(&temporary, &path).map_err(|error| AppError::io(&path, error))
}

/// Read `session.json`, moving an unreadable one aside.
///
/// Moved rather than deleted, and moved for a refused *version* as well as for
/// malformed JSON: a document this build cannot read may be perfectly good for
/// the build that wrote it, and the person who downgraded should still have it.
fn read_session(directory: &Path) -> Result<StoredSession> {
    let path = directory.join(SESSION_FILE);
    let raw = std::fs::read_to_string(&path).map_err(|error| AppError::io(&path, error))?;

    let parsed = serde_json::from_str::<StoredSession>(&raw)
        .map_err(|error| AppError::validation(format!("{}: {error}", path.display())))
        .and_then(|session| session.validate().map(|()| session));

    match parsed {
        Ok(session) => Ok(session),
        Err(error) => {
            let aside = path.with_extension("json.unreadable");
            let _ = std::fs::rename(&path, &aside);
            tracing::warn!(
                target: "training",
                %error,
                path = %aside.display(),
                "an unreadable training session was moved aside"
            );
            Err(error)
        }
    }
}

/// Read `coverage.json`, moving an unreadable one aside.
///
/// The same three properties `session.json` has, for the same reasons: a
/// missing file is an empty record, a malformed or newer one is moved aside
/// with its version named rather than guessed at, and the person who downgraded
/// still has the document their other build wrote.
fn read_coverage(path: &Path) -> Result<CoverageRecord> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Ok(CoverageRecord::default());
    };

    let parsed = serde_json::from_str::<CoverageRecord>(&raw)
        .map_err(|error| AppError::validation(format!("{}: {error}", path.display())))
        .and_then(|record| record.validate().map(|()| record));

    match parsed {
        Ok(record) => Ok(record),
        Err(error) => {
            let aside = path.with_extension("json.unreadable");
            let _ = std::fs::rename(path, &aside);
            tracing::warn!(
                target: "training",
                %error,
                path = %aside.display(),
                "an unreadable training coverage record was moved aside"
            );
            Err(error)
        }
    }
}

/// Read `questions.json`, moving an unreadable one aside.
///
/// The three properties `session.json` has, for the same reasons.
fn read_questions(path: &Path) -> Result<QuestionRecord> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Ok(QuestionRecord::default());
    };

    let parsed = serde_json::from_str::<QuestionRecord>(&raw)
        .map_err(|error| AppError::validation(format!("{}: {error}", path.display())))
        .and_then(|record| record.validate().map(|()| record));

    match parsed {
        Ok(record) => Ok(record),
        Err(error) => {
            let aside = path.with_extension("json.unreadable");
            let _ = std::fs::rename(path, &aside);
            tracing::warn!(
                target: "training",
                %error,
                path = %aside.display(),
                "an unreadable training question record was moved aside"
            );
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioSource;

    fn stored(id: &str) -> StoredSession {
        StoredSession {
            version: SESSION_VERSION,
            id: id.to_owned(),
            name: id.to_owned(),
            mode: TrainingMode::Live,
            capture_kind: CaptureKind::Interview,
            started_at_ms: 1_700_000_000_000,
            ended_at_ms: None,
            captured: 0,
            saved: 0,
            pending: 0,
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

    fn store() -> (tempfile::TempDir, TrainingStore) {
        let temporary = tempfile::tempdir().expect("temp dir");
        let store = TrainingStore::new(temporary.path().join("training"), "sessions");
        (temporary, store)
    }

    #[test]
    fn opening_a_store_writes_nothing() {
        // Nothing is written under `sessions/` outside a training session, and
        // the cheapest way to keep that true is for addressing the store to
        // create nothing at all.
        let (_temporary, store) = store();
        assert!(!store.root().exists());
        assert!(store.sessions().is_empty());
    }

    #[test]
    fn a_session_round_trips_through_its_own_directory() {
        let (_temporary, store) = store();
        let writer = store.begin(&stored("monday")).expect("opened");

        writer
            .append_transcript(&TranscriptLine {
                source: AudioSource::Microphone,
                text: "We replaced the allocator.".to_owned(),
                at_ms: 1_000,
            })
            .expect("appended");
        writer
            .update(|session| {
                session.captured = 3;
                session.saved = 2;
                session.ended_at_ms = Some(1_700_000_060_000);
            })
            .expect("updated");

        let read = store.read("monday").expect("read back");
        assert_eq!(read.captured, 3);
        assert_eq!(read.saved, 2);
        assert_eq!(read.ended_at_ms, Some(1_700_000_060_000));
        assert_eq!(read.mode, TrainingMode::Live);
        assert_eq!(read.capture_kind, CaptureKind::Interview);
        // The configuration that governed it, not whatever is current.
        assert!(read.config.capture_evidence);

        let transcript =
            std::fs::read_to_string(writer.directory().join(TRANSCRIPT_FILE)).expect("transcript");
        assert_eq!(transcript.lines().count(), 1);
        assert!(transcript.contains("allocator"));
        // Written to a sibling and renamed, so nothing is left half-written.
        assert!(!writer.directory().join("session.json.tmp").exists());
    }

    #[test]
    fn no_audio_directory_exists_unless_somebody_asked_for_one() {
        // Acceptance criterion 16, and the reason it is a directory rather than
        // a flag: the answer to "was anything recorded" is visible.
        let (_temporary, store) = store();
        let writer = store.begin(&stored("quiet")).expect("opened");
        assert!(!writer.directory().join(AUDIO_DIR).exists());

        let mut retaining = stored("kept");
        retaining.config.retain_raw_audio = true;
        let writer = store.begin(&retaining).expect("opened");
        assert!(writer.directory().join(AUDIO_DIR).is_dir());
    }

    #[test]
    fn a_session_from_a_newer_build_is_refused_and_moved_aside() {
        let (_temporary, store) = store();
        store.begin(&stored("future")).expect("opened");

        let directory = store.root().join("future");
        let mut future = stored("future");
        future.version = SESSION_VERSION + 1;
        std::fs::write(
            directory.join(SESSION_FILE),
            serde_json::to_string(&future).expect("json"),
        )
        .expect("written");

        let error = store
            .read("future")
            .expect_err("a newer version is refused");
        assert_eq!(error.kind(), "validation");
        assert!(error.to_string().contains("newer build"));
        assert!(directory.join("session.json.unreadable").exists());
        assert!(
            store.sessions().is_empty(),
            "and it drops out of the listing rather than emptying it"
        );
    }

    #[test]
    fn an_unreadable_session_is_quarantined_rather_than_crashing_the_listing() {
        let (_temporary, store) = store();
        store.begin(&stored("good")).expect("opened");
        store.begin(&stored("broken")).expect("opened");
        std::fs::write(
            store.root().join("broken").join(SESSION_FILE),
            "{ this is not json",
        )
        .expect("written");

        let sessions = store.sessions();

        assert_eq!(sessions.len(), 1, "the readable one still lists");
        assert_eq!(sessions[0].id, "good");
        assert!(store
            .root()
            .join("broken")
            .join("session.json.unreadable")
            .exists());
    }

    #[test]
    fn sessions_are_listed_newest_first() {
        let (_temporary, store) = store();
        for (id, started) in [("first", 1_000), ("third", 3_000), ("second", 2_000)] {
            let mut session = stored(id);
            session.started_at_ms = started;
            store.begin(&session).expect("opened");
        }

        let ids: Vec<String> = store
            .sessions()
            .into_iter()
            .map(|session| session.id)
            .collect();
        assert_eq!(ids, vec!["third", "second", "first"]);
    }

    #[test]
    fn a_report_is_noticed_when_a_later_phase_writes_one() {
        let (_temporary, store) = store();
        let writer = store.begin(&stored("reported")).expect("opened");
        assert!(!store.sessions()[0].has_report);

        std::fs::write(writer.directory().join(REPORT_FILE), "{}").expect("written");
        assert!(store.sessions()[0].has_report);
    }

    fn covered(question: &str, category: VoiceCategory, kind: CaptureKind) -> CoverageEntry {
        CoverageEntry {
            question_fingerprint: crate::training::readiness::fingerprint(question),
            question: question.to_owned(),
            category,
            pair_id: Some(format!("tq_{question}")),
            difficulty: 2,
            at_ms: 1_700_000_000_000,
            words: 40,
            confidence: 0.9,
            usable: true,
            capture_kind: kind,
        }
    }

    #[test]
    fn nothing_asked_is_an_empty_record_and_no_file() {
        let (_temporary, store) = store();
        assert!(store.coverage().entries.is_empty());
        assert!(
            !store.coverage_path().exists(),
            "reading what has been asked must not create a file saying nothing has"
        );
    }

    #[test]
    fn every_question_that_was_asked_is_appended_and_read_back() {
        let (_temporary, store) = store();
        store
            .record_coverage(covered(
                "How would you design multi-region failover?",
                VoiceCategory::SystemDesign,
                CaptureKind::Interview,
            ))
            .expect("recorded");
        store
            .record_coverage(covered(
                "Kafka or RabbitMQ?",
                VoiceCategory::Tradeoff,
                CaptureKind::Interview,
            ))
            .expect("recorded");

        let record = store.coverage();
        assert_eq!(record.entries.len(), 2);
        assert_eq!(record.version, COVERAGE_VERSION);
        assert_eq!(record.entries[0].category, VoiceCategory::SystemDesign);
        assert!(!record.entries[0].question_fingerprint.is_empty());
        // Sibling then rename, so an interrupted write leaves the record that
        // was there rather than half of a new one.
        assert!(!store.coverage_path().with_extension("json.tmp").exists());
    }

    #[test]
    fn a_passage_read_aloud_is_recorded_and_never_counted() {
        // Reading a passage is not answering a question, so it is in the file —
        // it happened — and out of every category's arithmetic.
        let (_temporary, store) = store();
        store
            .record_coverage(covered(
                "A reliable system is not only one that works under normal conditions.",
                VoiceCategory::General,
                CaptureKind::ReadingCalibration,
            ))
            .expect("recorded");
        store
            .record_coverage(covered(
                "A distributed cache can reduce database load.",
                VoiceCategory::SystemDesign,
                CaptureKind::ParaphraseCalibration,
            ))
            .expect("recorded");
        store
            .record_coverage(covered(
                "Tell me about a production incident.",
                VoiceCategory::Experience,
                CaptureKind::Interview,
            ))
            .expect("recorded");

        let record = store.coverage();
        assert_eq!(record.entries.len(), 3, "all three are kept");
        let counted: Vec<VoiceCategory> = record.counted().map(|entry| entry.category).collect();
        assert_eq!(counted, vec![VoiceCategory::Experience]);
    }

    #[test]
    fn a_coverage_record_from_a_newer_build_is_refused_and_moved_aside() {
        let (_temporary, store) = store();
        store
            .record_coverage(covered(
                "Why did you leave?",
                VoiceCategory::Career,
                CaptureKind::Interview,
            ))
            .expect("recorded");

        let future = CoverageRecord {
            version: COVERAGE_VERSION + 1,
            entries: Vec::new(),
        };
        std::fs::write(
            store.coverage_path(),
            serde_json::to_string(&future).expect("json"),
        )
        .expect("written");

        assert!(
            store.coverage().entries.is_empty(),
            "a record this build cannot read is not half-read"
        );
        assert!(store
            .coverage_path()
            .with_extension("json.unreadable")
            .exists());
    }

    #[test]
    fn an_unreadable_coverage_record_is_quarantined_rather_than_losing_the_panel() {
        let (_temporary, store) = store();
        std::fs::create_dir_all(store.coverage_path().parent().expect("a parent"))
            .expect("created");
        std::fs::write(store.coverage_path(), "{ this is not json").expect("written");

        assert!(store.coverage().entries.is_empty());
        assert!(store
            .coverage_path()
            .with_extension("json.unreadable")
            .exists());
        // And the next write starts a clean record rather than failing forever.
        store
            .record_coverage(covered(
                "Explain eventual consistency.",
                VoiceCategory::TechnicalExplanation,
                CaptureKind::Interview,
            ))
            .expect("recorded");
        assert_eq!(store.coverage().entries.len(), 1);
    }

    #[test]
    fn correcting_a_category_moves_the_entry_readiness_counts() {
        // Specification §7 step 6. A correction that stopped at the review
        // panel would leave readiness counting the answer under a subject
        // nobody answered.
        let (_temporary, store) = store();
        let entry = covered(
            "Tell me about a time you had to let somebody go.",
            VoiceCategory::TechnicalExplanation,
            CaptureKind::Interview,
        );
        let pair = entry.pair_id.clone().expect("a pair");
        store.record_coverage(entry).expect("recorded");

        assert!(store
            .recategorise(&pair, VoiceCategory::Leadership)
            .expect("rewritten"));
        assert_eq!(
            store.coverage().entries[0].category,
            VoiceCategory::Leadership
        );

        // Idempotent, and honest about having done nothing.
        assert!(!store
            .recategorise(&pair, VoiceCategory::Leadership)
            .expect("nothing to do"));
        assert!(!store
            .recategorise("tq_not_here", VoiceCategory::Career)
            .expect("no such pair"));
        assert_eq!(store.coverage().entries.len(), 1, "nothing was added");
    }

    #[test]
    fn what_a_model_made_of_a_pair_is_kept_beside_the_session() {
        use crate::training::kinds::Speaker;
        use crate::training::session::PairAnalysis;

        let (_temporary, store) = store();
        let writer = store.begin(&stored("analysed")).expect("opened");
        let analysis = PairAnalysis {
            addresses_question: true,
            complete: true,
            contains_candidate_facts: true,
            evidence_suitable: true,
            voice_suitable: true,
            speaker: Speaker::Candidate,
            speaker_confidence: 0.9,
            ambiguity: None,
            rationale: "The answer names what was changed and what it measured.".to_owned(),
            category: "Performance".to_owned(),
            confidence: 0.88,
        };

        writer.record_analysis("tq_1", &analysis).expect("written");
        writer
            .record_analysis(
                "tq_2",
                &PairAnalysis {
                    ambiguity: Some("Two people may be speaking here.".to_owned()),
                    ..analysis.clone()
                },
            )
            .expect("written");

        let raw = std::fs::read_to_string(writer.directory().join(ANALYSIS_FILE)).expect("read");
        let read: std::collections::BTreeMap<String, PairAnalysis> =
            serde_json::from_str(&raw).expect("parsed");
        assert_eq!(read.len(), 2, "a second pair does not replace the first");
        assert_eq!(read["tq_1"], analysis);
        assert!(read["tq_2"].ambiguity.is_some());
    }

    #[test]
    fn a_name_that_is_not_a_filename_still_gets_a_directory() {
        let (_temporary, store) = store();
        let writer = store
            .begin(&stored("training-2026-09-04T10:31:22Z"))
            .expect("opened");

        assert!(writer.directory().is_dir());
        let folder = writer
            .directory()
            .file_name()
            .expect("a directory name")
            .to_string_lossy()
            .into_owned();
        assert!(
            !folder.contains(':'),
            "a session name is not a filename until it is made into one: {folder}"
        );
        assert_eq!(folder, "training-2026-09-04T10-31-22Z");
    }
}
