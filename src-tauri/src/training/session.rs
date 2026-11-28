//! The live training session.
//!
//! Owns one [`Pairing`] state machine, feeds it the two streams it needs —
//! understanding readings and committed transcript segments — and turns the
//! pairs that fall out into reviewable entries.
//!
//! Lifecycle follows the discipline the rest of the application already uses:
//! the lifecycle lock is held across the drain, so "stop returned" means the
//! worker has actually exited and nothing can still be appending to the queue.
//! [`crate::conversation::ConversationEngine::stop`] is the model.
//!
//! Nothing reaches the vault without an approval. A pair either clears the
//! confidence threshold and is filed automatically, or it waits in the queue for
//! somebody to press Save. A pair whose answer never arrived is never filed at
//! all — the pairing state machine drops it rather than recording a question
//! with nothing after it.

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Emitter, Manager as _};
use tokio::sync::{watch, Mutex};

use crate::audio::AudioSource;
use crate::config::{AppConfig, TrainingConfig};
use crate::error::{AppError, Result};
use crate::ingest::training::{self, ReviewStatus, TrainingEntry};
use crate::ingest::TranscriptLine;
use crate::state::AppState;
use crate::stt::TranscriptEvent;
use crate::training::calibration::CalibrationRun;
use crate::training::drills::DrillRun;
use crate::training::guided::GuidedRun;
use crate::training::harvest;
use crate::training::improvement::StyleDelta;
use crate::training::kinds::{self, CaptureKind, Speaker};
use crate::training::pairing::{CloseReason, PairCandidate, Pairing, QuestionReading};
use crate::training::questions::TrainingQuestion;
use crate::training::readiness::fingerprint;
use crate::training::report::{self, ProfileSnapshot};
use crate::training::scripts::CalibrationKind;
use crate::training::store::{
    AskedQuestion, CoverageEntry, QuestionOutcome, SessionWriter, StoredSession, TrainingStore,
};
use crate::voice::{now_ms, VoiceCategory, VoiceSampleSource};

/// A pair was captured, or one already in the queue changed.
pub const PAIR_EVENT: &str = "training://pair";
/// Training started, stopped, paused or resumed.
pub const STATUS_EVENT: &str = "training://status";

/// How often the pairing machine is asked whether an answer has settled.
///
/// Silence produces no transcript events, and the commonest way an answer ends
/// is that the candidate stops talking — so the close has to come from a timer
/// rather than from the next thing that happens.
const TICK: Duration = Duration::from_millis(250);

/// Where a captured pair stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairStatus {
    /// Waiting for somebody to look at it.
    Pending,
    /// Written to the vault.
    Saved,
    /// Discarded by hand.
    Rejected,
}

crate::macros::string_enum! {
    /// Where a saved capture is allowed to go.
    ///
    /// Two destinations that have nothing to do with each other: the vault,
    /// which is what the candidate may truthfully claim, and the voice profile,
    /// which is how they say things. Until this existed, `save` meant both at
    /// once — so a capture that may never be evidence taught nothing at all,
    /// because the only route to [`TrainingSession::learn_voice`] ran through
    /// the vault write that refuses it.
    ///
    /// **A destination can only ever narrow what a capture may become.** Asking
    /// for [`Self::EvidenceOnly`] on a reading calibration is refused by
    /// [`crate::training::kinds::evidence_eligible`], exactly as
    /// [`Self::Auto`] is, and is never quietly downgraded to voice: a request
    /// that cannot be honoured is answered, not reinterpreted.
    SaveDestination {
        /// Whatever the capture is eligible for. What `save` has always done,
        /// and what an omitted argument means.
        Auto => "auto",
        /// The vault, and not the voice profile.
        EvidenceOnly => "evidence_only",
        /// The voice profile, and nothing written to the vault.
        ///
        /// How a calibration is kept: the candidate is not asked to review a
        /// passage they were handed and read out.
        VoiceOnly => "voice_only",
        /// Both, asked for rather than inferred.
        Both => "both",
    }
}

// Written out rather than derived, for the reason `CaptureKind` gives.
#[allow(clippy::derivable_impls)]
impl Default for SaveDestination {
    fn default() -> Self {
        Self::Auto
    }
}

impl SaveDestination {
    /// Whether this asks for the vault.
    pub const fn writes_evidence(self) -> bool {
        matches!(self, Self::Auto | Self::EvidenceOnly | Self::Both)
    }

    /// Whether this asks the voice profile to learn from it.
    pub const fn teaches_voice(self) -> bool {
        matches!(self, Self::Auto | Self::VoiceOnly | Self::Both)
    }
}

/// One captured exchange, as the review panel sees it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewedPair {
    pub id: String,
    pub question: String,
    pub answer: String,
    /// The vault folder this is filed under, in the vault's own vocabulary —
    /// `GenAI`, `System Design`, `Leadership`.
    pub category: String,
    /// The same subject in the coarser taxonomy voice and readiness count in.
    ///
    /// Carried rather than re-derived from [`Self::category`] because a
    /// reviewer correcting the category picks from *this* list — nine
    /// categories a person can choose between — and putting their choice
    /// through a folder-name keyword table on the way back out would let a
    /// correction land somewhere they did not choose.
    pub voice_category: crate::voice::VoiceCategory,
    pub tags: Vec<String>,
    pub asked_by: Option<String>,
    pub started_at_ms: u64,
    pub ended_at_ms: u64,
    pub confidence: f64,
    /// What [`Self::confidence`] was made of, when it came from the live
    /// pairing machine.
    ///
    /// `None` for a pair whose number came from somewhere else: a harvested
    /// exchange carries the model's own confidence in its reading, and a
    /// calibration passage carries a fixed one. A breakdown invented for those
    /// would be four numbers that never measured anything.
    #[serde(default)]
    pub confidence_breakdown: Option<crate::training::pairing::ConfidenceBreakdown>,
    pub close_reason: CloseReason,
    pub status: PairStatus,
    pub review_status: ReviewStatus,
    /// Where it landed, once it has been saved.
    pub vault_path: Option<String>,
    /// Whether the vault index has actually taken it.
    pub indexed: bool,
    pub transcript: Vec<TranscriptLine>,
    /// True when this was edited before being saved.
    pub edited: bool,
    /// Whether the person being interviewed gave this answer.
    ///
    /// Always true for a live pair — the answer was collected from the
    /// microphone channel, which is the whole basis on which live training
    /// attributes anything. For a harvested pair it is the model's reading of a
    /// single-channel transcript, and it is carried here rather than checked
    /// once and forgotten because it gates two different things: whether this
    /// becomes the candidate's own knowledge in the vault, and whether it may
    /// teach the candidate's voice. An interviewer explaining their own
    /// question is neither.
    #[serde(default = "answered_by_candidate_default")]
    pub answered_by_candidate: bool,

    /// Why this was captured, and therefore what it may become.
    ///
    /// [`crate::training::kinds`] holds the table; this is which row.
    pub capture_kind: CaptureKind,
    /// Who spoke the answer.
    ///
    /// In every live mode this is certain and it is certain **because of the
    /// channel**: the answer was collected from the microphone, and only
    /// microphone text can become an answer at all. Nothing here analyses a
    /// waveform, and there is no diariser — the attribution is a property of
    /// where the audio came from. In transcript mode both voices arrive on one
    /// channel, so it is a model's reading of the words instead, carried with
    /// the confidence that reading had.
    pub speaker: Speaker,
    /// How sure we are of [`Self::speaker`], 0..=1. Exactly 1.0 when the
    /// channel decided it.
    pub speaker_confidence: f64,
    /// Whether this may be written to the vault as the candidate's own
    /// knowledge, decided by [`crate::training::kinds::evidence_eligible`].
    pub evidence_eligible: bool,
    /// Whether this may teach the candidate's voice: the kind's answer,
    /// narrowed by who actually spoke it. [`voice_sample_for`] is still the
    /// gate that produces the sample; this is what the review panel shows.
    pub voice_eligible: bool,
    /// What this would weigh as a voice sample, from the source its kind and
    /// mode imply. Zero when it teaches no voice at all. An edit re-attributes
    /// the wording to the candidate at save time, so this is what it weighs
    /// as captured.
    pub voice_weight: f32,
    /// What a reviewer said about teaching the voice profile from this pair.
    ///
    /// `None` until somebody says either way, which is the ordinary case: a
    /// candidate-authored answer is approved on arrival and does not need a
    /// second yes. Specification §7 step 6 asks for "approve for voice" and
    /// "exclude from voice" *at the pair*, and until this existed the only
    /// approval lived on the voice sample — a different card, listing rows
    /// with no visible link back to the exchange somebody is looking at.
    ///
    /// It narrows [`Self::voice_eligible`] and can never widen it: saying yes
    /// to a reading calibration's *speaker* does not make it evidence, and
    /// saying yes to an interviewer's words does not make them the candidate's.
    #[serde(default)]
    pub voice_approved: Option<bool>,
    /// How long the answer ran, in milliseconds.
    pub duration_ms: u64,
    /// Words in the verbatim answer.
    ///
    /// Counted the way [`candidate_may_save`] and [`crate::voice`] count, on
    /// the answer as spoken rather than on the normalised form, so the number
    /// shown to a person is the number the gates used.
    pub word_count: usize,
    /// The interviewer spoke while the answer was being given.
    ///
    /// Already folded into [`Self::confidence`] by the pairing machine, and
    /// carried separately because "the pairing may be wrong" and "you were
    /// interrupted" are different things to tell somebody, and because a
    /// simulation deliberately interrupts.
    pub interrupted: bool,
    /// The answer with its whitespace, case and punctuation normalised, for
    /// comparison. Never a replacement for [`Self::answer`], which stays
    /// exactly what was said.
    pub normalized_answer: String,
    /// The question as first captured, before any correction.
    pub original_question: String,
    /// The answer as first captured, before any correction.
    ///
    /// Design decision D8: specification §9.7 learns from the difference
    /// between what was captured and what the candidate preferred, and §8 needs
    /// the same delta between a generated answer and a real one. Overwriting
    /// the wording and keeping only a boolean destroyed exactly that signal.
    pub original_answer: String,
    /// Every correction, oldest first. Append-only.
    pub edit_history: Vec<PairEditRecord>,
    /// What a model made of this pair.
    ///
    /// `None` until phase 4 runs the analysis. The shape is defined now so that
    /// everything downstream — the review panel, the report, the stored
    /// session — is written against the final one rather than against a
    /// placeholder.
    pub analysis: Option<PairAnalysis>,
}

/// One correction somebody made to a captured pair.
///
/// Only what changed: an edit that touched the category alone says nothing
/// about the answer, and recording the unchanged fields would make the history
/// unreadable at exactly the moment it matters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairEditRecord {
    /// Milliseconds since the Unix epoch. Wall clock rather than session time,
    /// because a correction is usually made after the session it belongs to.
    pub at_ms: u64,
    pub question: Option<String>,
    pub answer: Option<String>,
    pub category: Option<String>,
    pub tags: Option<Vec<String>>,
    /// Who a reviewer said actually spoke this.
    ///
    /// A correction like any other, and kept for the same reason the wording
    /// is: specification §9.7 learns from what a person changed, and "the
    /// system thought this was the candidate and it was the interviewer" is
    /// the correction most worth learning from.
    #[serde(default)]
    pub speaker: Option<Speaker>,
}

/// What a model made of one captured pair.
///
/// The single analysis call of design decision D6 and specification §7 step 5,
/// answered in one place: does the answer address the question, is it complete,
/// does it contain the candidate's own facts, is it suitable as evidence, is it
/// suitable for voice, who spoke it, was anything ambiguous, which category,
/// and a sentence a trainer can read.
///
/// Defined in phase 1 and produced in phase 4. Nothing here rewrites the
/// sample: an analysis that improved an answer would replace the record with a
/// paraphrase, which is the one thing a record of what was said must not be.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairAnalysis {
    pub addresses_question: bool,
    pub complete: bool,
    pub contains_candidate_facts: bool,
    pub evidence_suitable: bool,
    pub voice_suitable: bool,
    pub speaker: Speaker,
    pub speaker_confidence: f64,
    /// What the model could not decide, when anything. Shown to the reviewer
    /// rather than resolved by guessing.
    pub ambiguity: Option<String>,
    /// One sentence saying why, for the trainer.
    pub rationale: String,
    /// The vault folder this belongs in, replacing the separate categorise
    /// call for training pairs.
    pub category: String,
    pub confidence: f64,
}

/// What the capture path observed about one closed exchange.
///
/// The input to [`ReviewedPair::from_capture`], and the reason it is a struct
/// rather than a dozen arguments: the derived fields — eligibility, weight,
/// word count, the normalised answer, the immutable original wording — are
/// computed in one place, so a capture path added later cannot forget one.
#[derive(Debug, Clone)]
pub struct PairCapture {
    pub id: String,
    /// Which question of the session this answers.
    ///
    /// The pairing machine's own revision, and the key the record of what was
    /// *asked* is kept under — see
    /// [`crate::training::store::AskedQuestion::revision`]. Carried rather than
    /// re-derived from the identifier, which is a hash and cannot be taken
    /// apart again.
    pub revision: u64,
    pub question: String,
    pub answer: String,
    pub category: String,
    pub tags: Vec<String>,
    pub asked_by: Option<String>,
    pub started_at_ms: u64,
    pub ended_at_ms: u64,
    pub confidence: f64,
    /// The terms behind `confidence`, when a live pairing produced it.
    pub confidence_breakdown: Option<crate::training::pairing::ConfidenceBreakdown>,
    pub close_reason: CloseReason,
    pub transcript: Vec<TranscriptLine>,
    /// The mode that produced it, which decides what it would weigh as voice.
    pub mode: TrainingMode,
    pub capture_kind: CaptureKind,
    pub speaker: Speaker,
    pub speaker_confidence: f64,
    pub interrupted: bool,
    /// What a model made of the exchange, when one has read it.
    ///
    /// Arrives with the capture rather than being attached afterwards, because
    /// it decides two things at the moment the pair is queued: which folder it
    /// is filed under, and whether it may be filed at all without somebody
    /// looking. `None` on the paths that have no analysis — a harvest, whose
    /// own model call already answered the same questions, and a calibration,
    /// which is a passage being read aloud.
    pub analysis: Option<PairAnalysis>,
}

/// Pairs written before this field existed were all candidate answers: nothing
/// else was ever put in the queue.
const fn answered_by_candidate_default() -> bool {
    true
}

impl ReviewedPair {
    /// Turn what was captured into a pair somebody can review.
    ///
    /// Every derived field is derived here. In particular the two eligibility
    /// answers come from [`crate::training::kinds`] rather than from a
    /// condition written out again at each capture path, which is what makes
    /// "a calibration is never evidence" a property of the type rather than a
    /// rule two call sites happen to agree on.
    ///
    /// `config` is the effective training configuration for the session, so a
    /// session started with evidence capture switched off produces pairs that
    /// say so.
    pub fn from_capture(capture: PairCapture, config: &TrainingConfig) -> Self {
        let answered_by_candidate = capture.speaker == Speaker::Candidate;
        let voice_eligible = kinds::voice_eligible(capture.capture_kind) && answered_by_candidate;
        let voice_weight = if voice_eligible {
            // As captured. A later edit re-attributes the wording to whoever
            // rewrote it, and `voice_sample_for` recomputes the source then.
            voice_source(capture.capture_kind, capture.mode, ReviewStatus::Approved).weight()
        } else {
            0.0
        };

        Self {
            question: capture.question.clone(),
            answer: capture.answer.clone(),
            // Verbatim, and never overwritten. `update` appends to the history
            // instead, so `captured != preferred` stays reconstructable.
            original_question: capture.question,
            original_answer: capture.answer.clone(),
            normalized_answer: normalize(&capture.answer),
            word_count: word_count(&capture.answer),
            duration_ms: capture.ended_at_ms.saturating_sub(capture.started_at_ms),
            id: capture.id,
            voice_category: crate::voice::category_from_label(&capture.category),
            category: capture.category,
            tags: capture.tags,
            asked_by: capture.asked_by,
            started_at_ms: capture.started_at_ms,
            ended_at_ms: capture.ended_at_ms,
            confidence: capture.confidence,
            confidence_breakdown: capture.confidence_breakdown,
            close_reason: capture.close_reason,
            status: PairStatus::Pending,
            review_status: ReviewStatus::Approved,
            vault_path: None,
            indexed: false,
            transcript: capture.transcript,
            edited: false,
            answered_by_candidate,
            capture_kind: capture.capture_kind,
            speaker: capture.speaker,
            speaker_confidence: capture.speaker_confidence.clamp(0.0, 1.0),
            // The kind's answer, narrowed by who spoke it — the same shape
            // `voice_eligible` has. An answer the interviewer gave is not the
            // candidate's knowledge whatever kind of session it was captured
            // in, and `admits` refuses it at the vault for the same reason.
            evidence_eligible: kinds::evidence_eligible(capture.capture_kind, config)
                && answered_by_candidate,
            voice_eligible,
            voice_weight,
            voice_approved: None,
            interrupted: capture.interrupted,
            edit_history: Vec::new(),
            analysis: capture.analysis,
        }
    }

    /// Work out again what this pair may become.
    ///
    /// Called after a review correction rather than at capture, and it asks the
    /// same two authorities [`Self::from_capture`] asked — so a pair corrected
    /// to `Interviewer` and back is exactly the pair it was, rather than
    /// whatever a second copy of the rule happened to compute.
    fn settle_eligibility(&mut self, mode: TrainingMode, config: &TrainingConfig) {
        self.answered_by_candidate = self.speaker == Speaker::Candidate;
        self.evidence_eligible =
            kinds::evidence_eligible(self.capture_kind, config) && self.answered_by_candidate;
        self.voice_eligible = kinds::voice_eligible(self.capture_kind)
            && self.answered_by_candidate
            // A reviewer's "no" narrows; their "yes" restores what the rules
            // above already allow and never reaches past them.
            && self.voice_approved.unwrap_or(true);
        self.voice_weight = if self.voice_eligible {
            voice_source(self.capture_kind, mode, ReviewStatus::Approved).weight()
        } else {
            0.0
        };
    }

    /// Record a correction without losing what was captured.
    fn record_edit(&mut self, record: PairEditRecord) {
        self.edited = true;
        self.normalized_answer = normalize(&self.answer);
        self.word_count = word_count(&self.answer);
        self.edit_history.push(record);
    }

    /// Record a review decision that changed no wording.
    ///
    /// Deliberately not [`Self::record_edit`]. `edited` means somebody rewrote
    /// what was said, and it has a consequence: [`voice_source`] re-attributes
    /// an edited sample to the person who rewrote it, and the vault note is
    /// filed as `Edited` rather than `Approved`. Saying "that was the
    /// interviewer, not me" or "file this under Leadership" changes neither the
    /// words nor who wrote them, and marking it as a rewrite would quietly
    /// downgrade every corrected sample's provenance.
    fn record_correction(&mut self, record: PairEditRecord) {
        self.edit_history.push(record);
    }

    fn entry(&self, session: &str, review_status: ReviewStatus) -> TrainingEntry {
        TrainingEntry {
            id: self.id.clone(),
            question: self.question.clone(),
            answer: self.answer.clone(),
            category: self.category.clone(),
            tags: self.tags.clone(),
            session: session.to_owned(),
            asked_by: self.asked_by.clone(),
            started_at_ms: self.started_at_ms,
            ended_at_ms: self.ended_at_ms,
            recorded_at: training::now_rfc3339(),
            confidence: self.confidence,
            review_status,
            transcript: self.transcript.clone(),
        }
    }
}

/// What the panel shows about the session itself.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrainingStatus {
    pub active: bool,
    pub paused: bool,
    pub mode: TrainingMode,
    /// A model is reading the finished transcript. Only transcript mode does
    /// this, and only after stopping.
    pub harvesting: bool,
    /// The session name, which is also the session log's name.
    pub session: Option<String>,
    pub elapsed_ms: u64,
    pub captured: u64,
    pub saved: u64,
    pub pending: usize,
    pub rejected: u64,
    /// The question currently being answered, if any.
    pub awaiting: Option<String>,
    /// Words of answer collected so far for it.
    pub answer_words: usize,
    /// Transcribed lines this session has produced.
    ///
    /// The number that answers "is anything actually being heard". Transcript
    /// mode shows nothing else until it stops, so without this a session that
    /// is hearing silence looks exactly like one that is working.
    pub transcript_lines: usize,
    pub last_error: Option<String>,
}

/// The ways to train, and they suit different rooms.
///
/// Two of them have a driver today. The rest are the shapes the later phases
/// fill in — guided questioning, a full simulation, the two calibrations and
/// the drills — and they are declared now because everything downstream of a
/// capture (its kind, its eligibility, its weight, where it is stored) is
/// decided by which of these produced it. A mode with no driver is refused by
/// name at [`crate::ipc::start_training`] rather than starting a session that
/// would sit there collecting nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrainingMode {
    /// Pair as you speak.
    ///
    /// The interviewer's question arrives on one channel and your answer on
    /// another, so an exchange can be attributed as it happens and reviewed
    /// while the session is still running. Needs your microphone: an answer is
    /// only yours if it came from it.
    #[default]
    Live,
    /// Transcribe the stream, and read it when it stops.
    ///
    /// For an interview playing through the machine — both voices in one
    /// stream, nothing attributable by channel, nothing pairable until it is
    /// over. Nothing is captured while it runs beyond the transcript that
    /// transcription already produces; on stop a model reads the whole thing
    /// and takes the exchanges out of it.
    Transcript,
    /// The system asks one question at a time, chosen by category. Phase 3.
    Guided,
    /// A free interview with follow-ups, challenges and interruptions. Phase 6.
    Simulation,
    /// The candidate reads shipped passages aloud. Phase 2.
    ReadingCalibration,
    /// The candidate reads silently and explains it in their own words. Phase 2.
    ParaphraseCalibration,
    /// A concision, depth or challenge exercise on one question. Phase 6.
    Drill,
}

impl TrainingMode {
    /// Every mode, in the order the panel offers them.
    ///
    /// Position is also the stored index — see [`Self::from_index`] — so this
    /// order is load-bearing and a unit test walks both directions of it.
    pub const ALL: &'static [Self] = &[
        Self::Live,
        Self::Transcript,
        Self::Guided,
        Self::Simulation,
        Self::ReadingCalibration,
        Self::ParaphraseCalibration,
        Self::Drill,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Transcript => "transcript",
            Self::Guided => "guided",
            Self::Simulation => "simulation",
            Self::ReadingCalibration => "reading_calibration",
            Self::ParaphraseCalibration => "paraphrase_calibration",
            Self::Drill => "drill",
        }
    }

    /// What this mode is still waiting on, or `None` when it can be started.
    ///
    /// One sentence a candidate reads. A mode offered in the panel and then
    /// refused with "not implemented" is worse than one that says what it is
    /// waiting for, and a session that starts and collects nothing is worse
    /// than both.
    pub const fn requires(self) -> Option<&'static str> {
        match self {
            // Phase 2: the calibrations have their passages, their driver and
            // their pace measurements, so they are as startable as the two
            // modes that always were. `start_calibration` is the door — it arms
            // the first script — and `start_training` in one of these modes
            // goes through the same one rather than starting a session with
            // nothing in front of the candidate.
            //
            // Phase 3: guided training has its readiness model, its plan, its
            // question generator and its driver, so it is startable too. What
            // it needs beyond a stream is a reachable model — there is no
            // question bank — and `start_training` says so by name when there
            // is not one.
            //
            // Phase 6: a simulation is the guided driver with follow-ups and
            // challenges, and both come from a model — so, like guided
            // training, what it needs beyond a stream is a reachable provider,
            // and `start_training` says so by name when there is not one.
            //
            // A drill is startable too, but only through `start_drill`, which
            // is the command that says *which* drill. `begin_training` refuses
            // this mode without one rather than opening a session that would
            // sit there with nothing in front of the candidate.
            Self::Live
            | Self::Transcript
            | Self::Guided
            | Self::Simulation
            | Self::Drill
            | Self::ReadingCalibration
            | Self::ParaphraseCalibration => None,
        }
    }

    /// Whether a session can be started in this mode today.
    pub const fn is_available(self) -> bool {
        self.requires().is_none()
    }

    /// Whether this mode drives the live pairing engine.
    ///
    /// The answer path stands down for every mode — training never answers —
    /// but `Transcript` is the one that consumes no understanding readings as
    /// they arrive, because in a single-channel recording there is nothing to
    /// attribute until it is over. Everything else is somebody speaking into
    /// the microphone, which is exactly what the pairing engine is for.
    pub const fn pairs_live(self) -> bool {
        match self {
            Self::Transcript => false,
            Self::Live
            | Self::Guided
            | Self::Simulation
            | Self::ReadingCalibration
            | Self::ParaphraseCalibration
            | Self::Drill => true,
        }
    }

    /// The capture kind a session in this mode produces unless told otherwise.
    ///
    /// A default rather than a rule: a guided session opens with a warm-up and
    /// a calibration session may end with a real answer, so the kind travels
    /// with the pair and this only says where it starts.
    pub const fn default_capture_kind(self) -> CaptureKind {
        match self {
            Self::Live | Self::Transcript | Self::Guided | Self::Simulation => {
                CaptureKind::Interview
            }
            Self::ReadingCalibration => CaptureKind::ReadingCalibration,
            Self::ParaphraseCalibration => CaptureKind::ParaphraseCalibration,
            Self::Drill => CaptureKind::Drill,
        }
    }

    /// Which calibration set this mode runs, when it runs one.
    pub const fn calibration_kind(self) -> Option<CalibrationKind> {
        match self {
            Self::ReadingCalibration => Some(CalibrationKind::Reading),
            Self::ParaphraseCalibration => Some(CalibrationKind::Paraphrase),
            // Enumerated rather than caught, so a mode added later has to say
            // whether it is driven by a script.
            Self::Live | Self::Transcript | Self::Guided | Self::Simulation | Self::Drill => None,
        }
    }

    /// Its position in [`Self::ALL`], for the atomic the supervisor reads.
    const fn as_index(self) -> u8 {
        match self {
            Self::Live => 0,
            Self::Transcript => 1,
            Self::Guided => 2,
            Self::Simulation => 3,
            Self::ReadingCalibration => 4,
            Self::ParaphraseCalibration => 5,
            Self::Drill => 6,
        }
    }

    /// The inverse of [`Self::as_index`]. `None` for a value nothing wrote.
    fn from_index(index: u8) -> Option<Self> {
        Self::ALL.get(index as usize).copied()
    }
}

/// One mode as the panel offers it.
///
/// Carries availability rather than copy. Which modes exist and which of them
/// have a driver is something only the core knows, so it says that; what a mode
/// is called and what it does to the candidate is rendered text, and lives in
/// the renderer's one table where it can be read as product copy. Saying it in
/// both places is how the two come to disagree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrainingModeInfo {
    pub mode: TrainingMode,
    /// Whether Start would work right now.
    pub available: bool,
    /// One sentence saying what it is waiting for, when it is not available.
    pub requires: Option<String>,
}

impl TrainingModeInfo {
    fn of(mode: TrainingMode) -> Self {
        Self {
            mode,
            available: mode.is_available(),
            requires: mode.requires().map(str::to_owned),
        }
    }
}

/// Every mode, in the order the panel offers them.
pub fn training_modes() -> Vec<TrainingModeInfo> {
    TrainingMode::ALL
        .iter()
        .copied()
        .map(TrainingModeInfo::of)
        .collect()
}

/// What a session was started with, beyond its mode.
///
/// Every field is optional and every one crosses IPC as `null` when absent, so
/// an omitted `options` behaves exactly as this command did before it existed.
/// Phase 1 honours `capture_kind` and `capture_evidence`; the rest are recorded
/// on the session — and written into `session.json` — because a report written
/// in a later phase has to be able to say what the session was set up to do.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrainingOptions {
    /// What the pairs this session captures are. Defaults to the kind the mode
    /// implies.
    pub capture_kind: Option<CaptureKind>,
    /// The category being trained, when the trainer chose one.
    pub category: Option<String>,
    /// 1–5, the difficulty ladder of specification §7 step 3.
    pub difficulty: Option<u8>,
    /// The role being trained for, which shapes the questions a later phase
    /// generates.
    pub role: Option<String>,
    pub allow_follow_ups: Option<bool>,
    pub allow_interruptions: Option<bool>,
    /// Overrides `training.capture_evidence` for this session only.
    pub capture_evidence: Option<bool>,
    /// JobBlynt Interview Training: the job this session trains for, condensed from its Interview Session
    /// Package (areas, recruiter concerns, gaps, the posting). Shapes the questions and follow-ups; it is
    /// information about the job, never a source of facts about the candidate.
    pub job_brief: Option<String>,
    /// The JobBlynt training session metering this one on JobBlynt's time ledger. Set only by
    /// `jobblynt_training_start`; the plan's own training lease is not taken for such a session.
    pub jobblynt_session: Option<String>,
}

#[derive(Debug, Default)]
struct Lifecycle {
    worker: Option<JoinHandle<()>>,
    cancel: Option<watch::Sender<bool>>,
    session: Option<String>,
    started_at: Option<std::time::Instant>,
}

/// The training session owned by `AppState`.
pub struct TrainingSession {
    lifecycle: Mutex<Lifecycle>,
    /// The pairing machine. A std mutex because every hold is a few field
    /// updates with no await inside.
    ///
    /// Visible to [`crate::training::calibration`], which arms it with a script
    /// instead of a question and closes it when the candidate presses Next.
    pub(super) pairing: Arc<std::sync::Mutex<Pairing>>,
    queue: RwLock<Vec<ReviewedPair>>,
    /// Fast path for the answer supervisor's mode guard, which runs on every
    /// understanding reading and must not take a lock to find out training is
    /// off.
    capturing: AtomicBool,
    paused: AtomicBool,
    /// Which mode this session is running in, as its index in
    /// [`TrainingMode::ALL`]. Read on the supervisor's hot path alongside
    /// `capturing`, so it is an atomic rather than a lock.
    mode: AtomicU8,
    /// What the session was started with. Read on review and on stop, never on
    /// the hot path, so an ordinary lock is right.
    options: RwLock<TrainingOptions>,
    /// The calibration set being worked through, when one is.
    ///
    /// `None` in every other mode, which is also what makes
    /// [`Self::closes_by_hand`] cheap: the presence of a run *is* the statement
    /// that the open capture ends when somebody says so rather than when the
    /// settle timer fires.
    pub(super) calibration: RwLock<Option<CalibrationRun>>,
    /// The guided run in progress, when one is.
    ///
    /// Holds the question in front of the candidate and the rest of the batch
    /// it came from. Its presence says the session's questions are armed rather
    /// than heard — see [`Self::arms_its_own_questions`] — but *not* that the
    /// capture is closed by hand: a guided answer settles the way a live one
    /// does, and specification §7 step 4 wants it to.
    pub(super) guided: RwLock<Option<GuidedRun>>,
    /// The drill in progress, when one is.
    ///
    /// Holds the plan, where the candidate is in it, and what each finished
    /// step measured. Like a calibration and unlike a guided session, its
    /// presence means the open capture is closed by hand: somebody answering
    /// under a twenty-second limit pauses to think, and the settle timer would
    /// call that the end of the answer.
    pub(super) drill: RwLock<Option<DrillRun>>,
    /// Where this session's own files are being written, while it is running.
    ///
    /// `None` outside a session, which is what makes "nothing is written under
    /// `sessions/` outside a training session" true by construction rather
    /// than by everybody remembering.
    writer: RwLock<Option<Arc<SessionWriter>>>,
    /// The training directory this session is writing into.
    ///
    /// Held alongside the writer because the coverage record outlives the
    /// session — it is what has ever been asked, not what this session asked —
    /// and so lives beside `sessions/` rather than inside one of them. `None`
    /// outside a session, for the same reason the writer is.
    store: RwLock<Option<Arc<TrainingStore>>>,
    /// Every question this session has put to the candidate, in order.
    ///
    /// Mirrored to `questions.json` on every change. Held in memory as well
    /// because a record is *completed* when its answer closes — which is a
    /// read-modify-write of the whole list, and re-reading the file for each
    /// one would make the cost grow with the length of the session.
    ///
    /// This is the record specification §18's "questions attempted" needs and
    /// `coverage.json` cannot give: coverage gains an entry when an *answer*
    /// arrives, so a question asked into silence is invisible to it — and
    /// readiness, which counts answers, must go on being able to say so.
    asked: RwLock<Vec<AskedQuestion>>,
    /// The voice profile as it stood when this session started.
    ///
    /// Taken at Start rather than reconstructed at stop. By the time the report
    /// is written the profile has already moved and there is no record of what
    /// it used to be, so the only honest way to say what a session changed is
    /// to have looked before it began.
    profile_before: RwLock<Option<ProfileSnapshot>>,
    /// A model is reading the finished transcript right now.
    harvesting: AtomicBool,
    /// Where in the transcript this session began.
    ///
    /// The transcript store is never cleared between sessions — it is the
    /// interview's memory and the tools search back through it — so without a
    /// mark, a second training session would read the first one's words again
    /// and file everything twice. Every session starts from where it actually
    /// started.
    transcript_watermark: AtomicU64,
    /// Whether starting training is what brought capture up.
    ///
    /// Transcript mode opens the stream itself, so stopping should close it
    /// again — otherwise the machine carries on transcribing, and paying to
    /// transcribe, after the session it was opened for has ended. Training
    /// started partway through an interview somebody else began leaves that
    /// interview exactly as it found it.
    owns_capture: AtomicBool,
    captured: AtomicU64,
    saved: AtomicU64,
    rejected: AtomicU64,
    last_error: RwLock<Option<String>>,
}

impl std::fmt::Debug for TrainingSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrainingSession").finish_non_exhaustive()
    }
}

impl Default for TrainingSession {
    fn default() -> Self {
        Self::new()
    }
}

impl TrainingSession {
    pub fn new() -> Self {
        Self {
            lifecycle: Mutex::new(Lifecycle::default()),
            pairing: Arc::new(std::sync::Mutex::new(Pairing::new())),
            queue: RwLock::new(Vec::new()),
            capturing: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            mode: AtomicU8::new(TrainingMode::Live.as_index()),
            options: RwLock::new(TrainingOptions::default()),
            calibration: RwLock::new(None),
            guided: RwLock::new(None),
            drill: RwLock::new(None),
            writer: RwLock::new(None),
            store: RwLock::new(None),
            asked: RwLock::new(Vec::new()),
            profile_before: RwLock::new(None),
            harvesting: AtomicBool::new(false),
            transcript_watermark: AtomicU64::new(0),
            owns_capture: AtomicBool::new(false),
            captured: AtomicU64::new(0),
            saved: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
            last_error: RwLock::new(None),
        }
    }

    /// Whether training is capturing right now.
    ///
    /// The answer supervisor asks this on every understanding reading to decide
    /// whether to answer the question or hand it to training, so it is an atomic
    /// read and never a lock.
    ///
    /// True in **both** modes. Transcript mode collects nothing while it runs,
    /// but the answer path must still stand down: somebody recording an
    /// interview to learn from does not want an overlay writing answers over
    /// the top of it, and every question in that stream would otherwise be
    /// answered.
    pub fn is_capturing(&self) -> bool {
        self.capturing.load(Ordering::SeqCst) && !self.paused.load(Ordering::SeqCst)
    }

    /// Whether a training session exists, paused or not.
    pub fn is_active(&self) -> bool {
        self.capturing.load(Ordering::SeqCst)
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    /// Record that starting training is what opened the stream.
    pub fn claim_capture(&self, owned: bool) {
        self.owns_capture.store(owned, Ordering::SeqCst);
    }

    /// Whether stopping training should close the stream it opened.
    pub fn owns_capture(&self) -> bool {
        self.owns_capture.load(Ordering::SeqCst)
    }

    pub fn mode(&self) -> TrainingMode {
        // The inverse of `as_index`, and a unit test walks every variant
        // through both directions — so a mode added without an index fails
        // there rather than quietly reading as Live here.
        TrainingMode::from_index(self.mode.load(Ordering::SeqCst)).unwrap_or_default()
    }

    /// What this session was started with.
    pub fn options(&self) -> TrainingOptions {
        self.options
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// What the pairs this session captures are, unless a later phase says
    /// otherwise for a particular pair.
    ///
    /// A guided run answers first, because it is the only thing that knows: it
    /// armed the question, and the first one or two of a session are warm-ups —
    /// specification §7 step 2 — while everything after them is an interview
    /// answer. A session-wide setting cannot express that, so it does not get
    /// to overrule the driver that can.
    pub fn capture_kind(&self) -> CaptureKind {
        if let Some(kind) = self
            .guided
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(GuidedRun::armed_capture_kind)
        {
            return kind;
        }
        self.options()
            .capture_kind
            .unwrap_or_else(|| self.mode().default_capture_kind())
    }

    /// The training configuration as this session sees it.
    ///
    /// The session's own `capture_evidence` folded into the global one, so
    /// every eligibility question is answered from a single value rather than
    /// from a global that a session-level override contradicts.
    pub fn effective_config(&self, config: &TrainingConfig) -> TrainingConfig {
        let mut effective = config.clone();
        if let Some(capture_evidence) = self.options().capture_evidence {
            effective.capture_evidence = capture_evidence;
        }
        effective
    }

    /// Whether the live pairing engine should be fed.
    ///
    /// Narrower than [`Self::is_capturing`]: transcript mode captures in the
    /// sense that it holds the answer path back, and does not pair.
    fn pairs_live(&self) -> bool {
        self.is_capturing() && self.mode().pairs_live()
    }

    /// Whether the open capture is closed by hand rather than by the clock.
    ///
    /// True while a calibration set is running. Somebody reading a passage
    /// aloud stops at every full stop, and the settle timer would close the
    /// capture three sentences in and file the rest as a second answer — so a
    /// calibration step ends when the candidate presses Next, and nothing else
    /// closes it.
    pub fn closes_by_hand(&self) -> bool {
        self.calibration
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
            // A drill step is the same case for the same reason: it is answered
            // against a limit or for a named audience, and the pause somebody
            // leaves while working out how to put it is not the end of the
            // answer. The step ends when they say it has.
            || self
                .drill
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some()
    }

    /// Whether this session's questions are put there rather than heard.
    ///
    /// True for a calibration and for a guided session. Both arm the pairing
    /// machine themselves, so a question understanding happened to read
    /// somewhere else must not displace the one in front of the candidate.
    ///
    /// Wider than [`Self::closes_by_hand`], deliberately: a guided answer still
    /// settles on the clock the way a live one does — specification §7 step 4
    /// is "ask, capture, settle, next" — while a passage being read aloud has
    /// to be held open until the candidate says they have finished it.
    pub fn arms_its_own_questions(&self) -> bool {
        self.closes_by_hand()
            || self
                .guided
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some()
    }

    /// The question a driver armed, whichever driver armed it.
    ///
    /// One lookup rather than three at each call site: a guided session, a
    /// simulation and a drill all put questions in front of the candidate, and
    /// the record of what was asked has to be able to say which category, which
    /// level and what it followed on from whichever of them it came from.
    fn armed_question(&self, question: &str) -> Option<TrainingQuestion> {
        if let Some(found) = self
            .guided
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(|run| run.find_asked(question))
        {
            return Some(found);
        }
        self.drill
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(|run| run.find(question).cloned())
    }

    /// Put a question in front of the pairing machine.
    ///
    /// The one way a driver-supplied question reaches the machine, used by both
    /// [`crate::training::calibration`] and [`crate::training::guided`]: a
    /// second arming path would be a second place to get the revision, the
    /// confidence or the clock wrong.
    ///
    /// `revision` distinguishes one question from the next — the machine treats
    /// a repeated revision as the same question being re-read — so it counts up
    /// through the session and never repeats.
    pub(super) async fn arm(&self, config: &AppConfig, question: &str, revision: u64) {
        let at_ms = self.elapsed_ms().await;
        let displaced = {
            let mut pairing = self.pairing.lock().unwrap_or_else(PoisonError::into_inner);
            pairing.observe_question(
                &config.training,
                QuestionReading {
                    question_revision: revision,
                    question: Some(question),
                    // Neither is a reading of anything: this is exactly what was
                    // put in front of them, so there is no question about what
                    // was asked or how sure we are of it.
                    complete: true,
                    confidence: 1.0,
                    asked_by: None,
                    at_ms,
                },
            )
        };
        // Written down as asked before anything can answer it. A driver-armed
        // question is the certain case — we put it there — and the live path
        // records its own in the watcher, where the pairing machine decides
        // whether a reading is a new question or the same one refined.
        self.record_question_asked(revision, question);
        if displaced.is_some() {
            // Only reachable if something closed a capture between the driver
            // taking one and this line. Worth a line in the log rather than a
            // silent drop.
            tracing::warn!(
                target: "training",
                %question,
                "a capture was still open when the next question was armed"
            );
        }
    }

    /// The session's name, or the fallback every capture path uses.
    pub(super) async fn session_name(&self) -> String {
        self.lifecycle
            .lock()
            .await
            .session
            .clone()
            .unwrap_or_else(|| "training".to_owned())
    }

    /// Milliseconds since Start.
    ///
    /// The same clock the pairing machine is fed from — the worker's own timer
    /// begins a moment later, and both begin at Start — so a script armed here
    /// and a transcript line stamped there are on the same scale.
    pub(super) async fn elapsed_ms(&self) -> u64 {
        self.lifecycle
            .lock()
            .await
            .started_at
            .map_or(0, |started| started.elapsed().as_millis() as u64)
    }

    /// Whether a model is reading a finished transcript right now.
    pub fn is_harvesting(&self) -> bool {
        self.harvesting.load(Ordering::SeqCst)
    }

    pub async fn status(&self, app: &AppHandle) -> TrainingStatus {
        let transcript_lines = app
            .state::<AppState>()
            .transcription
            .transcript()
            .since(self.transcript_watermark.load(Ordering::SeqCst))
            .iter()
            .filter(|segment| !segment.text.trim().is_empty())
            .count();
        let lifecycle = self.lifecycle.lock().await;
        let queue = self.queue.read().unwrap_or_else(PoisonError::into_inner);
        let (awaiting, answer_words) = {
            let pairing = self.pairing.lock().unwrap_or_else(PoisonError::into_inner);
            (
                pairing.awaiting_question().map(str::to_owned),
                pairing.answer_words_so_far(),
            )
        };

        TrainingStatus {
            active: self.is_active(),
            paused: self.is_paused(),
            mode: self.mode(),
            harvesting: self.is_harvesting(),
            session: lifecycle.session.clone(),
            elapsed_ms: lifecycle
                .started_at
                .map_or(0, |started| started.elapsed().as_millis() as u64),
            captured: self.captured.load(Ordering::Relaxed),
            saved: self.saved.load(Ordering::Relaxed),
            pending: queue
                .iter()
                .filter(|pair| pair.status == PairStatus::Pending)
                .count(),
            rejected: self.rejected.load(Ordering::Relaxed),
            awaiting,
            answer_words,
            transcript_lines,
            last_error: self
                .last_error
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        }
    }

    pub fn pairs(&self) -> Vec<ReviewedPair> {
        self.queue
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Begin capturing. The caller has already started the live session beneath.
    pub async fn start(
        &self,
        app: &AppHandle,
        session: String,
        mode: TrainingMode,
        options: TrainingOptions,
    ) -> Result<()> {
        app.state::<AppState>().lifecycle.begin();
        let mut lifecycle = self.lifecycle.lock().await;
        if lifecycle.worker.is_some() {
            return Ok(());
        }

        {
            let mut pairing = self.pairing.lock().unwrap_or_else(PoisonError::into_inner);
            *pairing = Pairing::new();
        }
        self.queue
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        // Whatever the last session was working through, this one is not.
        *self
            .calibration
            .write()
            .unwrap_or_else(PoisonError::into_inner) = None;
        *self.guided.write().unwrap_or_else(PoisonError::into_inner) = None;
        *self.drill.write().unwrap_or_else(PoisonError::into_inner) = None;
        // Whatever the last session asked, this one has asked nothing.
        self.asked
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.captured.store(0, Ordering::SeqCst);
        self.saved.store(0, Ordering::SeqCst);
        self.rejected.store(0, Ordering::SeqCst);
        *self
            .last_error
            .write()
            .unwrap_or_else(PoisonError::into_inner) = None;

        let (cancel, cancel_rx) = watch::channel(false);
        lifecycle.cancel = Some(cancel);
        lifecycle.session = Some(session.clone());
        lifecycle.started_at = Some(std::time::Instant::now());
        self.paused.store(false, Ordering::SeqCst);
        self.harvesting.store(false, Ordering::SeqCst);
        *self.options.write().unwrap_or_else(PoisonError::into_inner) = options.clone();
        // Where this session starts reading from. Taken before anything is
        // capturing, so the first thing said after Start is the first thing
        // harvested — and nothing said before it is read a second time.
        self.transcript_watermark.store(
            app.state::<AppState>()
                .transcription
                .transcript()
                .segment_watermark(),
            Ordering::SeqCst,
        );
        // The mode before the flag, so a worker that starts immediately cannot
        // read `capturing` as true and the mode as the previous session's.
        self.mode.store(mode.as_index(), Ordering::SeqCst);

        // The session's own directory, opened before anything can be captured
        // so the transcript has somewhere to land from the first line.
        //
        // A store that will not open does not stop the session. Somebody
        // training with a full disk still wants the answers in their vault,
        // and the way to tell them is the visible error the panel already
        // shows — not a refusal to start.
        let config = app.state::<AppState>().config().await;
        let capture_kind = options
            .capture_kind
            .unwrap_or_else(|| mode.default_capture_kind());
        // Before anything can be captured. The report says what this session
        // changed about the voice profile, and the profile is about to start
        // moving — so this is the last moment at which "before" is a
        // measurement rather than a reconstruction.
        let profile_before = ProfileSnapshot::of(
            &app.state::<AppState>().voice.profile(),
            &config.training.readiness,
        );
        *self
            .profile_before
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(profile_before.clone());
        let stored = StoredSession {
            version: crate::training::store::SESSION_VERSION,
            id: crate::session::store::sanitise(&session),
            name: session,
            mode,
            capture_kind,
            started_at_ms: now_ms(),
            ended_at_ms: None,
            captured: 0,
            saved: 0,
            pending: 0,
            rejected: 0,
            language: config.transcription.language.clone(),
            config: config.training.clone(),
            options,
            calibration: Vec::new(),
            profile_before: Some(profile_before),
            // Written at stop, by `close_stored_session`. A closing snapshot
            // taken optimistically here would say a session that crashed
            // changed nothing, which is exactly the session where it matters.
            profile_after: None,
            // Appended as corrections are made, by `record_improvement`.
            improvements: Vec::new(),
            // Written by `record_drill`, once a drill is actually running.
            drill: None,
        };
        let store = Arc::new(TrainingStore::new(
            &app.state::<AppState>().paths.training_dir,
            &config.training.sessions_folder,
        ));
        let writer = store
            .begin(&stored)
            .inspect_err(|error| {
                tracing::warn!(target: "training", %error, "this session will not be kept on disk");
                self.record_error(format!(
                    "This session's transcript could not be written to disk: {error}. Training \
                     will still capture and save answers."
                ));
            })
            .ok()
            .map(Arc::new);
        *self.writer.write().unwrap_or_else(PoisonError::into_inner) = writer;
        // Kept whether or not the session directory opened. The coverage record
        // is a different file for a different purpose, and a session whose
        // transcript could not be written is still a session whose questions
        // were asked.
        *self.store.write().unwrap_or_else(PoisonError::into_inner) = Some(store);

        // Published before the worker exists, so the answer supervisor stops
        // answering from the first reading rather than the second.
        self.capturing.store(true, Ordering::SeqCst);

        let handle = app.clone();
        lifecycle.worker = Some(tauri::async_runtime::spawn(async move {
            watch_session(handle, cancel_rx).await;
        }));

        tracing::info!(target: "training", mode = mode.as_str(), "training mode started");
        drop(lifecycle);
        self.publish_status(app).await;
        Ok(())
    }

    /// Stop capturing and drain the worker.
    ///
    /// In transcript mode this is where the work happens: nothing was collected
    /// while the stream ran, and stopping is the point at which the transcript
    /// is finally complete enough to be read.
    pub async fn stop(&self, app: &AppHandle) -> Result<()> {
        let mode = self.mode();
        let mut lifecycle = self.lifecycle.lock().await;
        self.capturing.store(false, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);

        if let Some(cancel) = lifecycle.cancel.take() {
            let _ = cancel.send(true);
        }
        if let Some(worker) = lifecycle.worker.take() {
            let _ = worker.await;
        }
        // The set is over whether or not it was finished. Cleared before the
        // trailing capture is taken, so a half-read passage closes through the
        // ordinary path rather than looking like a step somebody advanced.
        *self
            .calibration
            .write()
            .unwrap_or_else(PoisonError::into_inner) = None;
        // The same for a guided run: whatever question was armed, nobody is
        // being asked it any more. The answer they were part-way through is
        // still taken below, through the ordinary trailing close.
        *self.guided.write().unwrap_or_else(PoisonError::into_inner) = None;
        // And the same for a drill: whatever step was armed, nobody is being
        // asked it any more.
        *self.drill.write().unwrap_or_else(PoisonError::into_inner) = None;

        // Whatever was still being answered is a pair too. Closing it here is
        // what stops the last answer of a session from being the one that is
        // always lost.
        let config = app.state::<AppState>().config().await.training;
        let trailing = {
            let mut pairing = self.pairing.lock().unwrap_or_else(PoisonError::into_inner);
            pairing.finish(&config)
        };
        lifecycle.started_at = None;
        let session = lifecycle
            .session
            .clone()
            .unwrap_or_else(|| "training".to_owned());
        drop(lifecycle);

        if let Some(candidate) = trailing {
            self.accept(app, candidate, &session).await;
        }

        tracing::info!(target: "training", mode = mode.as_str(), "training mode stopped");
        self.publish_status(app).await;

        // Reading the transcript is the last thing that can change the
        // counters, so the session file is closed after it — and closed on the
        // failing path too, because a session that ended badly still ended.
        let harvested = if mode == TrainingMode::Transcript {
            self.harvest_transcript(app, &session).await
        } else {
            Ok(())
        };
        // Nothing can add an answer now, so anything still open never got one.
        self.settle_open_questions();
        let profile_after = self.write_report(app).await;
        self.close_stored_session(profile_after);
        harvested
    }

    /// Write the end-of-session report, and take the closing voice snapshot.
    ///
    /// Specification §7 step 9. Written once, here, because this is the only
    /// moment at which everything it needs is true at the same time: the
    /// queue has drained, the harvest has run, the coverage record has every
    /// answer this session produced in it, and the voice profile has stopped
    /// moving.
    ///
    /// Never fails the stop. A report that could not be written is a report
    /// missing from a panel; refusing to stop over it would leave training
    /// marked active with its stream gone, which is the failure the whole
    /// lifecycle discipline exists to prevent.
    async fn write_report(&self, app: &AppHandle) -> Option<ProfileSnapshot> {
        let state = app.state::<AppState>();
        let config = state.config().await;
        let profile = state.voice.profile();
        let profile_after = ProfileSnapshot::of(&profile, &config.training.readiness);

        let writer = self
            .writer
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        // No directory, no report. The session still happened and its answers
        // are still in the vault; there is simply nowhere to put the note.
        let writer = writer?;
        let stored = writer.session();

        let profile_before = self
            .profile_before
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .or_else(|| stored.profile_before.clone())
            // A session whose opening snapshot was lost reports no change
            // rather than inventing one. Nothing this session did can be
            // recovered from a profile that has already moved.
            .unwrap_or_else(|| profile_after.clone());

        let progress = crate::training::guided::progress(&state, &config);
        let plan = crate::training::plan::build(
            &progress,
            self.options().role.as_deref(),
            profile.pace,
            Some(crate::training::guided::voice_drift(&state, &config).state),
            &config.training.readiness,
            now_ms(),
        );

        let report = report::build(report::ReportInput {
            session_id: &stored.id,
            mode: stored.mode,
            started_at_ms: stored.started_at_ms,
            ended_at_ms: now_ms(),
            questions: &self.asked_questions(),
            profile_before,
            profile_after: profile_after.clone(),
            progress: &progress,
            // The training plan itself, not a second opinion about it. A
            // recommender written here would disagree with the one the panel
            // shows the first time either was tuned.
            next_actions: plan.items,
        });

        if let Err(error) = writer.record_report(&report) {
            crate::training::store::record_store_failure();
            tracing::warn!(target: "training", %error, "could not write the training report");
        } else {
            tracing::info!(
                target: "training",
                session = %report.session_id,
                questions = report.questions,
                usable = report.usable,
                voice_samples_added = report.voice_samples_added,
                "training report written"
            );
        }
        Some(profile_after)
    }

    /// Write the session's final counters and let go of its files.
    ///
    /// Never fails the stop. A session whose last write did not land is still a
    /// session whose answers are in the vault, and the alternative — refusing
    /// to stop — leaves training marked active with its stream gone.
    fn close_stored_session(&self, profile_after: Option<ProfileSnapshot>) {
        // Let go of the store first, and unconditionally: nothing is written
        // outside a running session, and that has to stay true even for a
        // session whose directory never opened.
        *self.store.write().unwrap_or_else(PoisonError::into_inner) = None;
        let Some(writer) = self
            .writer
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return;
        };
        let pending = self
            .queue
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|pair| pair.status == PairStatus::Pending)
            .count() as u64;

        if let Err(error) = writer.update(|session| {
            session.ended_at_ms = Some(now_ms());
            session.captured = self.captured.load(Ordering::Relaxed);
            session.saved = self.saved.load(Ordering::Relaxed);
            session.rejected = self.rejected.load(Ordering::Relaxed);
            session.pending = pending;
            // Kept beside the opening snapshot so that "what did this session
            // teach" stays answerable next month, when the profile has moved
            // on again.
            session.profile_after = profile_after;
        }) {
            crate::training::store::record_store_failure();
            tracing::warn!(target: "training", %error, "could not close the session file");
        }
    }

    /// Keep what a calibration has measured so far in the session file.
    ///
    /// Written on every advance rather than at the end, for the reason the
    /// transcript is flushed per line: a session that ended badly still
    /// happened, and the passage somebody read before the machine went down is
    /// still a passage they read. Never fails a step — the measurement's
    /// purpose is the voice profile, which already has it.
    pub(super) fn record_results(&self, results: &[crate::training::CalibrationResult]) {
        let writer = self
            .writer
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(writer) = writer else {
            return;
        };
        if let Err(error) = writer.update(|session| {
            session.calibration = results.to_vec();
        }) {
            crate::training::store::record_store_failure();
            tracing::warn!(target: "training", %error, "could not record what the calibration measured");
        }
    }

    /// Record one transcribed line in this session's own transcript.
    ///
    /// Both modes: transcript mode collects nothing else while it runs, and in
    /// live mode the file is the evidence trail behind every pair the session
    /// produced. A failure is logged and swallowed — the session's purpose is
    /// the vault and the voice profile, and neither depends on this file.
    fn record_transcript_line(&self, source: AudioSource, text: &str, at_ms: u64) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let writer = self
            .writer
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(writer) = writer else {
            return;
        };
        if let Err(error) = writer.append_transcript(&TranscriptLine {
            source,
            text: text.to_owned(),
            at_ms,
        }) {
            crate::training::store::record_store_failure();
            tracing::warn!(target: "training", %error, "could not record a transcript line");
        }
    }

    /// Read the finished transcript and take the exchanges out of it.
    ///
    /// Everything here is the real pipeline: the transcript transcription
    /// produced, a model reading it, the same vault writer every other note goes
    /// through, and the same embedder. Nothing is fabricated and nothing is
    /// stubbed.
    async fn harvest_transcript(&self, app: &AppHandle, session: &str) -> Result<()> {
        let state = app.state::<AppState>();
        let config = state.config().await;

        // This session's words only. The transcript store holds everything said
        // since the application started, and reading all of it would harvest
        // the previous session again on every stop.
        let watermark = self.transcript_watermark.load(Ordering::SeqCst);
        let lines: Vec<String> = state
            .transcription
            .transcript()
            .since(watermark)
            .into_iter()
            .filter(|segment| !segment.text.trim().is_empty())
            .map(|segment| format!("[{}] {}", speaker(segment.source), segment.text.trim()))
            .collect();

        if lines.is_empty() {
            // Said out loud rather than logged. This is the commonest way the
            // whole feature appears to do nothing, and the cause is almost
            // always upstream of it — no capture source enabled, nothing
            // playing, or transcription never reaching `ready` — none of which
            // somebody can guess from an empty panel.
            let message = "Nothing was transcribed during that session, so there was nothing \
                           to read. Check that a capture source is switched on and that \
                           Transcribe is lit in the strip above."
                .to_owned();
            tracing::warn!(target: "training", "nothing was transcribed; there is nothing to read");
            self.record_error(message);
            self.publish_status(app).await;
            return Ok(());
        }

        self.harvesting.store(true, Ordering::SeqCst);
        self.publish_status(app).await;
        tracing::info!(
            target: "training",
            lines = lines.len(),
            "reading the transcript for questions and answers"
        );

        let existing = existing_categories(&state, &config.training.folder);
        // The one training gap somebody genuinely sits and waits through.
        // Around the read itself rather than around the whole function, so a
        // session that transcribed nothing does not record a harvest that took
        // no time — there was no harvest.
        let timing = state
            .benchmarks
            .start(crate::benchmark::Stage::TrainingHarvest);
        let harvested = harvest::harvest(&state.llm, &config, &state.secrets, &lines, &existing)
            .await
            .inspect_err(|error| {
                self.record_error(format!("could not read the transcript: {error}"));
            });
        if harvested.is_ok() {
            timing.finish();
        }

        self.harvesting.store(false, Ordering::SeqCst);

        let harvested = match harvested {
            Ok(harvested) => harvested,
            Err(error) => {
                self.publish_status(app).await;
                return Err(error);
            }
        };

        tracing::info!(
            target: "training",
            lines = lines.len(),
            exchanges = harvested.len(),
            "the transcript held these exchanges"
        );

        if harvested.is_empty() {
            // A model read it and found nothing. That is a real answer, and a
            // different one from "it could not be read" — which now returns an
            // error above — so it says which it was.
            let message = format!(
                "Read {} transcribed lines and found no complete question and answer in them. \
                 A question needs an answer that was actually given for it to be worth keeping.",
                lines.len()
            );
            tracing::info!(target: "training", lines = lines.len(), "no exchanges in the transcript");
            self.record_error(message);
            self.publish_status(app).await;
            return Ok(());
        }

        let mut filed = 0usize;
        let mut queued = 0usize;
        let mut skipped = 0usize;
        let capture_kind = self.capture_kind();
        let training_config = self.effective_config(&config.training);

        for (index, found) in harvested.into_iter().enumerate() {
            // Only what the interviewee said. An interviewer explaining their
            // own question is not the candidate's knowledge, and filing it as
            // such is the same laundering the folders exist to prevent.
            if !found.answered_by_interviewee {
                tracing::debug!(
                    target: "training",
                    question = %found.question,
                    "skipping an exchange the interviewer answered themselves"
                );
                skipped += 1;
                continue;
            }

            // The revision is the position in the harvest rather than a semantic
            // revision, because there is no live understanding stream here. It
            // is still stable across a re-read of the same transcript, which is
            // what the identifier needs to be.
            let id = training::entry_id(session, index as u64 + 1, &found.question);
            let confidence = found.confidence.clamp(0.0, 1.0);
            let capture = PairCapture {
                id,
                // The position in the harvest, matching the identifier above:
                // a transcript read after the fact has no live revision, and
                // this is still stable across a re-read of the same recording.
                revision: index as u64 + 1,
                question: found.question.trim().to_owned(),
                answer: found.answer.trim().to_owned(),
                category: found.category,
                tags: found.tags,
                asked_by: None,
                started_at_ms: 0,
                ended_at_ms: 0,
                confidence,
                // Nothing broke this number down: it is the model's own
                // confidence in its reading of the transcript, not four terms
                // the pairing machine measured.
                confidence_breakdown: None,
                close_reason: CloseReason::SessionEnded,
                transcript: Vec::new(),
                mode: TrainingMode::Transcript,
                capture_kind,
                // Both voices arrive on one channel here, so who spoke is the
                // model's reading of the words rather than a property of the
                // audio — and it is only this sure of it.
                speaker: Speaker::Candidate,
                speaker_confidence: confidence,
                // A transcript read after the fact cannot see who talked over
                // whom; the live path can, and does.
                interrupted: false,
                // The harvest's own model call already answered the questions
                // an analysis asks — the category, who was speaking, and how
                // clearly the transcript supports the pairing — for every
                // exchange in one read. Asking again, once per pair, would be
                // the same reading bought twice.
                analysis: None,
            };

            let Some((pair, automatic)) = self.queue_capture(capture, &training_config) else {
                continue;
            };

            if automatic {
                match self
                    .save(
                        app,
                        &pair.id,
                        ReviewStatus::Automatic,
                        SaveDestination::Auto,
                    )
                    .await
                {
                    Ok(_) => filed += 1,
                    Err(error) => {
                        tracing::warn!(target: "training", %error, "could not file a harvested exchange");
                        self.record_error(format!("could not file a captured answer: {error}"));
                    }
                }
            } else {
                queued += 1;
            }
            self.publish_pair(app, &pair.id);
        }

        tracing::info!(
            target: "training",
            filed,
            queued,
            skipped,
            "finished reading the transcript"
        );

        // The one case that still looks like nothing happened: exchanges were
        // found, but every one of them is waiting for review rather than in the
        // vault. The panel is showing them; the vault is not, and without this
        // the difference reads as a failure.
        if filed == 0 && queued > 0 {
            self.record_error(format!(
                "Found {queued} exchange{} but none was confident enough to file on its own. \
                 They are below, waiting for you to save them.",
                if queued == 1 { "" } else { "s" }
            ));
        } else if filed == 0 && skipped > 0 {
            self.record_error(format!(
                "Found {skipped} exchange{} the interviewer answered themselves, and none \
                 the interviewee did. Only what the person being interviewed said is kept.",
                if skipped == 1 { "" } else { "s" }
            ));
        }

        self.publish_status(app).await;
        Ok(())
    }

    /// Stop collecting without ending the session.
    pub async fn pause(&self, app: &AppHandle) -> Result<()> {
        if !self.is_active() {
            return Err(AppError::validation("training is not running"));
        }
        // Close what is open first: resuming should not attach words said after
        // the pause to a question asked before it.
        let config = app.state::<AppState>().config().await.training;
        let trailing = {
            let mut pairing = self.pairing.lock().unwrap_or_else(PoisonError::into_inner);
            pairing.finish(&config)
        };
        self.paused.store(true, Ordering::SeqCst);

        if let Some(candidate) = trailing {
            let session = self.lifecycle.lock().await.session.clone();
            self.accept(app, candidate, session.as_deref().unwrap_or("training"))
                .await;
        }
        self.publish_status(app).await;
        Ok(())
    }

    pub async fn resume(&self, app: &AppHandle) -> Result<()> {
        if !self.is_active() {
            return Err(AppError::validation("training is not running"));
        }
        self.paused.store(false, Ordering::SeqCst);
        self.publish_status(app).await;
        Ok(())
    }

    /// Put a captured pair in the review queue.
    ///
    /// The one place a capture becomes a reviewable pair, whatever produced
    /// it: the live pairing machine, a transcript read after the fact, or a
    /// calibration step. `None` when this exchange is already in the queue —
    /// a session stopped and restarted re-files what it already had, and the
    /// identifier is content-derived precisely so that produces one pair.
    ///
    /// The boolean is whether it may be filed without anybody looking at it.
    /// Publishing is the caller's, because each path has a different moment at
    /// which the pair is worth showing.
    pub(super) fn queue_capture(
        &self,
        capture: PairCapture,
        config: &TrainingConfig,
    ) -> Option<(ReviewedPair, bool)> {
        let revision = capture.revision;
        let pair = ReviewedPair::from_capture(capture, config);
        let automatic = {
            let mut queue = self.queue.write().unwrap_or_else(PoisonError::into_inner);
            if queue.iter().any(|existing| existing.id == pair.id) {
                return None;
            }
            let automatic = candidate_may_save(&pair, config);
            queue.push(pair.clone());
            automatic
        };
        self.captured.fetch_add(1, Ordering::Relaxed);
        self.record_coverage(&pair, config);
        // And the other record: the question this answered was asked, and now
        // it has been answered. Beside `record_coverage` rather than folded
        // into it, because the two answer different questions and only one of
        // them is what readiness counts.
        self.complete_question(&pair, revision, automatic, config);
        Some((pair, automatic))
    }

    /// Record that this question was actually put to the candidate.
    ///
    /// Here rather than at each capture path, for the reason this function is
    /// the single door into the review queue: live pairing, a transcript read
    /// afterwards, a calibration passage and a guided question all arrive
    /// through it, and a fifth path added later must not be able to skip the
    /// record readiness is computed from. The duplicate check above is also
    /// what stops a session stopped and restarted from counting its answers
    /// twice — the identifier is content-derived precisely so that it can.
    ///
    /// Silent about failure, like every other write off the answer path. A
    /// coverage record that could not be appended costs one entry in a
    /// readiness figure; refusing the capture over it would cost the answer.
    fn record_coverage(&self, pair: &ReviewedPair, config: &TrainingConfig) {
        let store = self
            .store
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(store) = store else {
            return;
        };

        let entry = CoverageEntry {
            question_fingerprint: fingerprint(&pair.question),
            question: pair.question.clone(),
            // The pair this entry belongs to, so a reviewer correcting the
            // category can move the entry readiness counts as well as the
            // label on the panel.
            pair_id: Some(pair.id.clone()),
            // The driver's own answer when it armed this question, because it
            // knows which category it asked about; otherwise the subject the
            // analysis chose, in the taxonomy readiness counts in.
            category: self
                .armed_category(&pair.question)
                .unwrap_or(pair.voice_category),
            difficulty: self.difficulty_of(&pair.question),
            at_ms: now_ms(),
            words: pair.word_count,
            confidence: pair.confidence,
            usable: coverage_usable(pair, config),
            capture_kind: pair.capture_kind,
        };
        if let Err(error) = store.record_coverage(entry) {
            crate::training::store::record_store_failure();
            tracing::warn!(
                target: "training",
                %error,
                pair = %pair.id,
                "could not record that this question was asked"
            );
        }
    }

    /// Record that a question has been put to the candidate.
    ///
    /// The other half of the record `coverage.json` keeps, and the half it
    /// structurally cannot: coverage gains an entry when an *answer* arrives,
    /// so a question asked into silence, or one the candidate waved away, is
    /// invisible to it. Specification §18 asks for questions attempted, and
    /// that number has to come from somewhere the asking is written down.
    ///
    /// Keyed on the pairing machine's revision, which is what tells one
    /// question from the next while it is still being refined — understanding
    /// tidies the wording as it hears more, and every reading of the same
    /// revision is the same question. So this is an upsert: a re-read replaces
    /// the wording and never adds a row.
    ///
    /// Readiness is untouched by any of this. It counts the coverage record,
    /// which still gains an entry only when an answer lands.
    pub(super) fn record_question_asked(&self, revision: u64, question: &str) {
        let question = question.trim();
        if question.is_empty() || revision == 0 {
            return;
        }
        let armed = self.armed_question(question);
        let category = armed.as_ref().map(|armed| armed.category);
        let difficulty = self.difficulty_of(question);
        let capture_kind = self.capture_kind();
        // Specification §4.3 lists the follow-up relation among the things a
        // simulation must capture. This is where it stops being a value on a
        // question in memory and becomes part of the record of what was asked.
        let follow_up_to = armed.as_ref().and_then(|armed| armed.follow_up_to.clone());
        // And the same for a revisit. Without this the record of a second
        // attempt does not say what the first one was, which makes it a record
        // of the same question twice rather than of somebody's progress.
        let revisit_of = armed.and_then(|armed| armed.revisit_of);

        {
            let mut asked = self.asked.write().unwrap_or_else(PoisonError::into_inner);
            if let Some(existing) = asked.iter_mut().find(|entry| entry.revision == revision) {
                // The same question, read again. The later wording is the
                // better one, and the fingerprint has to follow it or a
                // half-heard question would count as a different one.
                question.clone_into(&mut existing.question);
                existing.question_fingerprint = fingerprint(question);
                if let Some(category) = category {
                    existing.category = category;
                }
                if follow_up_to.is_some() {
                    existing.follow_up_to = follow_up_to;
                }
                if revisit_of.is_some() {
                    existing.revisit_of = revisit_of;
                }
            } else {
                asked.push(AskedQuestion {
                    revision,
                    question: question.to_owned(),
                    question_fingerprint: fingerprint(question),
                    follow_up_to,
                    revisit_of,
                    // The guided run's own answer when it armed this question.
                    // Otherwise nothing has read it yet — the subject is decided
                    // by the analysis when the answer closes, and a keyword
                    // guess here would be a guess this file carried as a fact.
                    category: category.unwrap_or(VoiceCategory::General),
                    difficulty,
                    capture_kind,
                    at_ms: now_ms(),
                    outcome: QuestionOutcome::Asked,
                    pair_id: None,
                    words: 0,
                    duration_ms: 0,
                    confidence: 0.0,
                    usable: false,
                    needs_review: false,
                    evidence_saved: false,
                });
            }
        }
        self.write_questions();
    }

    /// The category a driver armed this question for, when one did.
    fn armed_category(&self, question: &str) -> Option<VoiceCategory> {
        self.armed_question(question).map(|armed| armed.category)
    }

    /// Complete the record for a question whose answer has closed.
    ///
    /// Creates one when there is none. A harvested transcript has no moment at
    /// which a question was observed being asked — the exchange arrives whole,
    /// read out of a recording — and a path added later that queues a pair
    /// without arming one must not be able to produce an answer to a question
    /// nothing says was asked.
    fn complete_question(
        &self,
        pair: &ReviewedPair,
        revision: u64,
        automatic: bool,
        config: &TrainingConfig,
    ) {
        let usable = coverage_usable(pair, config);
        {
            let mut asked = self.asked.write().unwrap_or_else(PoisonError::into_inner);
            if !asked.iter().any(|entry| entry.revision == revision) {
                asked.push(AskedQuestion {
                    revision,
                    question: pair.question.clone(),
                    question_fingerprint: fingerprint(&pair.question),
                    // Nothing said this was a follow-up or a revisit: it
                    // arrived whole, out of a harvested transcript or a path
                    // that armed nothing.
                    follow_up_to: None,
                    revisit_of: None,
                    category: pair.voice_category,
                    difficulty: 0,
                    capture_kind: pair.capture_kind,
                    at_ms: now_ms(),
                    outcome: QuestionOutcome::Asked,
                    pair_id: None,
                    words: 0,
                    duration_ms: 0,
                    confidence: 0.0,
                    usable: false,
                    needs_review: false,
                    evidence_saved: false,
                });
            }
            let Some(entry) = asked.iter_mut().find(|entry| entry.revision == revision) else {
                return;
            };
            entry.outcome = QuestionOutcome::Answered;
            entry.pair_id = Some(pair.id.clone());
            entry.words = pair.word_count;
            entry.duration_ms = pair.duration_ms;
            entry.confidence = pair.confidence;
            entry.usable = usable;
            // Two different facts, and deliberately allowed to be true at once:
            // one says the answer taught something, the other that the machine
            // was not sure enough to file it on its own.
            entry.needs_review = !automatic;
        }
        self.write_questions();
    }

    /// The candidate moved on without answering.
    pub(super) fn skip_question(&self, revision: u64) {
        self.settle_question(|entry| entry.revision == revision, QuestionOutcome::Skipped);
    }

    /// A pair somebody threw away.
    fn reject_question(&self, pair_id: &str) {
        self.settle_question(
            |entry| entry.pair_id.as_deref() == Some(pair_id),
            QuestionOutcome::Rejected,
        );
    }

    fn settle_question(&self, matches: impl Fn(&AskedQuestion) -> bool, outcome: QuestionOutcome) {
        {
            let mut asked = self.asked.write().unwrap_or_else(PoisonError::into_inner);
            let Some(entry) = asked.iter_mut().find(|entry| matches(entry)) else {
                return;
            };
            entry.outcome = outcome;
        }
        self.write_questions();
    }

    /// Record that a vault entry was written for this pair.
    fn record_evidence_saved(&self, pair_id: &str) {
        {
            let mut asked = self.asked.write().unwrap_or_else(PoisonError::into_inner);
            let Some(entry) = asked
                .iter_mut()
                .find(|entry| entry.pair_id.as_deref() == Some(pair_id))
            else {
                return;
            };
            if entry.evidence_saved {
                return;
            }
            entry.evidence_saved = true;
        }
        self.write_questions();
    }

    /// Settle every question still open, because the session has ended.
    ///
    /// A record left saying `asked` means "we are still waiting", which stops
    /// being true the moment the session stops. What it becomes is
    /// `unanswered`: the question was put, and nothing came back.
    fn settle_open_questions(&self) {
        {
            let mut asked = self.asked.write().unwrap_or_else(PoisonError::into_inner);
            for entry in asked.iter_mut() {
                if entry.outcome == QuestionOutcome::Asked {
                    entry.outcome = QuestionOutcome::Unanswered;
                }
            }
        }
        self.write_questions();
    }

    /// The identifier of the session directory currently open, if any.
    ///
    /// The directory name rather than the session's own name: they differ the
    /// moment somebody names a session something that is not a filename, and
    /// everything that reads a session back addresses it by the directory.
    pub fn stored_session_id(&self) -> Option<String> {
        self.writer
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|writer| writer.session().id)
    }

    /// Every question this session has put to the candidate.
    pub fn asked_questions(&self) -> Vec<AskedQuestion> {
        self.asked
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Mirror the list to the session's own directory.
    ///
    /// Silent about failure, like every other write off the answer path — and
    /// counted, because "training-store failures" is a metric specification
    /// §18 asks for and a warning in a log is not a number anybody can total.
    fn write_questions(&self) {
        let writer = self
            .writer
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(writer) = writer else {
            return;
        };
        let asked = self.asked.read().unwrap_or_else(PoisonError::into_inner);
        if let Err(error) = writer.record_questions(&asked) {
            crate::training::store::record_store_failure();
            tracing::warn!(
                target: "training",
                %error,
                "could not record what this session asked"
            );
        }
    }

    /// What level this question was put at, or `0` for one nobody graded.
    fn difficulty_of(&self, question: &str) -> u8 {
        self.armed_question(question)
            .map(|armed| armed.difficulty)
            .or(self.options().difficulty)
            .unwrap_or(0)
    }

    /// Take a closed pair, read it, and either file it or queue it.
    pub(super) async fn accept(&self, app: &AppHandle, candidate: PairCandidate, session: &str) {
        let state = app.state::<AppState>();
        let config = state.config().await;
        let capture_kind = self.capture_kind();

        // One model call for the whole reading of this pair: which folder it
        // belongs in, whether it answers the question, whether it says anything
        // this person can claim, who said it, and what was unclear. Design
        // decision D6 — it used to be a `categorise` call that answered the
        // first of those and nothing else.
        //
        // Off the answer path entirely: `accept` is already spawned detached,
        // so nobody is waiting on this and a slow provider costs a pair its
        // place in the queue for a second rather than costing anybody an
        // answer.
        // What somebody actually waits through after they stop talking: the
        // whole of this function, with the reading below broken out inside it.
        // Specification §18's pairing latency, recorded through the same
        // recorder every other stage in the application uses.
        let pairing_timing = state
            .benchmarks
            .start(crate::benchmark::Stage::TrainingPairing);

        let existing = existing_categories(&state, &config.training.folder);
        let analysis_timing = state
            .benchmarks
            .start(crate::benchmark::Stage::TrainingPairAnalysis);
        let analysis = crate::training::analysis::analyse(
            &state.llm,
            &config,
            &state.secrets,
            &crate::training::analysis::AnalysisRequest {
                question: &candidate.question,
                answer: &candidate.answer,
                kind: capture_kind,
                // Live pairing only ever collects the microphone channel, so
                // who spoke is already known and the model is confirming it.
                attributed_by_channel: true,
                existing: &existing,
            },
        )
        .await;
        if analysis.is_ok() {
            // Only a reading that happened. A provider that could not be
            // reached did not take any time worth calling an analysis, and
            // letting the failure in would fill the percentile with timeouts.
            analysis_timing.finish();
        }

        let analysis = match analysis {
            Ok(analysis) => Some(analysis),
            Err(error) => {
                // Swallowed, deliberately, and this is the whole failure rule:
                // the pair keeps every word it captured, is queued for a person
                // to look at, and is not filed on its own. An analysis that
                // could not be made is a reason to ask somebody — never a
                // reason to drop what they said, and never a reason to fail the
                // write that keeps it.
                tracing::warn!(
                    target: "training",
                    %error,
                    "could not read a captured pair; sending it to review"
                );
                None
            }
        };
        let category = analysis.as_ref().map_or_else(
            || crate::ingest::UNCATEGORISED.to_owned(),
            |analysis| analysis.category.clone(),
        );

        let id = training::entry_id(session, candidate.question_revision, &candidate.question);
        let training_config = self.effective_config(&config.training);
        let capture = PairCapture {
            id,
            revision: candidate.question_revision,
            question: candidate.question,
            answer: candidate.answer,
            category,
            tags: Vec::new(),
            asked_by: candidate.asked_by,
            started_at_ms: candidate.started_at_ms,
            ended_at_ms: candidate.ended_at_ms,
            confidence: candidate.confidence,
            confidence_breakdown: Some(candidate.confidence_breakdown),
            close_reason: candidate.close_reason,
            transcript: candidate.transcript,
            mode: self.mode(),
            capture_kind,
            // The answer was collected from the microphone channel. That is
            // the invariant live pairing is built on, and it is why this is
            // certain: the certainty comes from *which channel the audio
            // arrived on*, not from any analysis of the waveform. There is no
            // diariser here and there is not meant to be one.
            speaker: Speaker::Candidate,
            speaker_confidence: 1.0,
            interrupted: candidate.interrupted,
            analysis,
        };

        let Some((pair, automatic)) = self.queue_capture(capture, &training_config) else {
            // The same exchange, already captured. Nothing to add.
            return;
        };
        pairing_timing.finish();
        self.record_analysis(&pair);

        // Design decision D6's failure rule, applied where the failure is
        // known: a pair no model could read waits for a person, however sure
        // the pairing machine was about the *pairing*. The two say different
        // things — one is "these words go with that question", the other is
        // "this is what the words are" — and only the first survived a
        // provider being unreachable.
        let automatic = automatic && pair.analysis.is_some();

        tracing::info!(
            target: "training",
            id = %pair.id,
            confidence = pair.confidence,
            automatic,
            analysed = pair.analysis.is_some(),
            reason = candidate.close_reason.as_str(),
            "captured a question and the answer given to it"
        );

        if automatic {
            if let Err(error) = self
                .save(
                    app,
                    &pair.id,
                    ReviewStatus::Automatic,
                    SaveDestination::Auto,
                )
                .await
            {
                // Visible rather than swallowed. A confident pair that could not
                // be filed is still in the queue and can be saved by hand, but
                // only if somebody is told the automatic attempt failed.
                tracing::warn!(target: "training", %error, "could not file a confident pair");
                self.record_error(format!("could not file a captured answer: {error}"));
            }
        }
        self.publish_pair(app, &pair.id);
        self.publish_status(app).await;
    }

    /// Keep a captured pair: in the vault, in the voice profile, or in both.
    ///
    /// `destination` says which, and it can only ever ask for *less* than the
    /// capture is eligible for. The evidence gate below is asked of
    /// [`crate::training::kinds`] rather than of the flag stored on the pair,
    /// so a configuration changed since the capture is honoured — and so the
    /// one rule no configuration can change is enforced at the last moment
    /// before the vault as well as at the first.
    ///
    /// Acceptance criterion 3 lives on that gate: reading and paraphrase
    /// calibration cannot reach `ingest::training::store` from here, at any
    /// confidence, through any review action, under any destination. Asking
    /// for [`SaveDestination::EvidenceOnly`] on one is refused rather than
    /// quietly turned into a voice-only save, because a request that cannot be
    /// honoured is worth an answer.
    pub async fn save(
        &self,
        app: &AppHandle,
        id: &str,
        review_status: ReviewStatus,
        destination: SaveDestination,
    ) -> Result<ReviewedPair> {
        let state = app.state::<AppState>();
        let config = state.config().await;
        let session = self.session_name().await;

        let pair = self
            .find(id)
            .ok_or_else(|| AppError::validation(format!("no captured pair `{id}`")))?;
        if pair.status == PairStatus::Saved {
            return Ok(pair);
        }

        admits(destination, &pair, &self.effective_config(&config.training))?;

        let status = if pair.edited {
            ReviewStatus::Edited
        } else {
            review_status
        };

        let updated = if destination.writes_evidence() {
            let root = state.vault.root()?;
            let entry = pair.entry(&session, status);
            let ingested = training::store(&state.vault, &root, &config, &entry).await?;

            // Lexically searchable the moment the scan lands; semantically as
            // soon as the vector does. Detached, because nobody is waiting.
            let handle = app.clone();
            tauri::async_runtime::spawn(async move {
                let state = handle.state::<AppState>();
                let config = state.config().await;
                crate::vault::catchup::embed_outstanding(&state.vault, &config, &state.secrets)
                    .await;
            });

            tracing::info!(
                target: "training",
                id,
                path = %ingested.path,
                "trained answer written to the vault and indexed"
            );
            // Against the question that produced it, so the report can say how
            // many entries this session actually put in the vault without
            // re-deriving it from a queue that will not survive a restart.
            self.record_evidence_saved(id);
            self.mutate(id, |pair| {
                pair.status = PairStatus::Saved;
                pair.review_status = status;
                pair.vault_path = Some(ingested.path.clone());
                pair.indexed = true;
            })
        } else {
            // Nothing is written to the vault and the pair still leaves the
            // queue. It has been dealt with — this is how a calibration is
            // kept — and leaving it pending would ask the candidate to review a
            // passage they were handed and read out.
            tracing::info!(
                target: "training",
                id,
                kind = pair.capture_kind.as_str(),
                "capture kept for the voice profile only; nothing written to the vault"
            );
            self.mutate(id, |pair| {
                pair.status = PairStatus::Saved;
                pair.review_status = status;
            })
        };
        self.saved.fetch_add(1, Ordering::Relaxed);

        // The same exchange, learned from twice, for two unrelated purposes.
        //
        // The vault took the answer as *evidence*: proof of what this person
        // did, which a later interview may quote. The voice profile takes the
        // same sentences as *shape*: how they build an explanation, with the
        // employers and figures stripped out before anything reaches a prompt.
        // The two never merge, and this is the only place training touches the
        // voice store at all.
        if destination.teaches_voice() {
            self.learn_voice(&state, &pair, status, &config);
        }

        self.publish_pair(app, id);
        self.publish_status(app).await;

        updated.ok_or_else(|| AppError::validation(format!("no captured pair `{id}`")))
    }

    /// Learn the candidate's speaking style from an exchange that was saved.
    ///
    /// Deliberately silent about failure. A pair too short to show a shape, or
    /// a harvested pairing the model was unsure about, is still a perfectly
    /// good vault entry — refusing to file it because it cannot teach a voice
    /// would be the style layer overruling the evidence layer, which is the
    /// exact inversion this whole feature is written to avoid.
    pub(super) fn learn_voice(
        &self,
        state: &AppState,
        pair: &ReviewedPair,
        status: ReviewStatus,
        config: &crate::config::AppConfig,
    ) {
        // Timing first, and separately. How fast somebody speaks is measurable
        // from a capture too short to teach phrasing, and tying the two
        // together would mean the profile only ever learned the pace of long
        // answers.
        learn_pace(state, pair, &config.voice);

        let Some(sample) = voice_sample_for(pair, self.mode(), status, &config.voice) else {
            return;
        };
        let id = sample.id.clone();
        match state.voice.add_sample(sample, &config.voice) {
            Ok(true) => tracing::info!(
                target: "voice",
                %id,
                pair = %pair.id,
                "learned how the candidate said this"
            ),
            Ok(false) => {}
            Err(error) => tracing::debug!(
                target: "voice",
                %error,
                pair = %pair.id,
                "this exchange does not teach anything about voice"
            ),
        }
    }

    /// Keep what a model made of a pair beside the session it came from.
    ///
    /// Design decision D5. Silent about failure, like every other write off the
    /// answer path: an analysis that could not be written to disk is still on
    /// the pair in front of the reviewer, and refusing the capture over a file
    /// write would cost the answer to save the note about it.
    fn record_analysis(&self, pair: &ReviewedPair) {
        let Some(analysis) = pair.analysis.as_ref() else {
            return;
        };
        let writer = self
            .writer
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(writer) = writer else {
            return;
        };
        if let Err(error) = writer.record_analysis(&pair.id, analysis) {
            crate::training::store::record_store_failure();
            tracing::warn!(
                target: "training",
                %error,
                pair = %pair.id,
                "could not record what the model made of this pair"
            );
        }
    }

    /// What a model made of one pair, for the review panel.
    pub fn analysis_of(&self, id: &str) -> Option<PairAnalysis> {
        self.find(id).and_then(|pair| pair.analysis)
    }

    /// Say who actually spoke a captured answer.
    ///
    /// Specification §7 step 6 and §15. The correction a reviewer is *asked*
    /// for when the system says "We are not sure who said this" — and the one
    /// that decides everything downstream: an answer the interviewer gave is
    /// neither the candidate's knowledge nor their voice, and one corrected
    /// back to the candidate is both again.
    ///
    /// A person saying so is the best evidence there is, so the confidence
    /// goes to certain. That is what lifts the speaker gate in [`admits`],
    /// which is the whole point of asking.
    pub async fn set_speaker(
        &self,
        app: &AppHandle,
        id: &str,
        speaker: Speaker,
    ) -> Result<ReviewedPair> {
        let config = app.state::<AppState>().config().await;
        let training = self.effective_config(&config.training);
        let mode = self.mode();

        let updated = self
            .mutate(id, |pair| {
                pair.speaker = speaker;
                // A person looked at it and said so. Nothing this application
                // can measure beats that, including the channel the audio
                // arrived on — which is how a pair gets corrected at all.
                pair.speaker_confidence = 1.0;
                pair.settle_eligibility(mode, &training);
                pair.record_correction(PairEditRecord {
                    at_ms: now_ms(),
                    question: None,
                    answer: None,
                    category: None,
                    tags: None,
                    speaker: Some(speaker),
                });
            })
            .ok_or_else(|| AppError::validation(format!("no captured pair `{id}`")))?;

        tracing::info!(
            target: "training",
            id,
            speaker = speaker.as_str(),
            evidence = updated.evidence_eligible,
            voice = updated.voice_eligible,
            "a reviewer said who spoke this"
        );
        self.publish_pair(app, id);
        Ok(updated)
    }

    /// File a captured answer under a different subject.
    ///
    /// A [`crate::voice::VoiceCategory`] rather than a free string, because
    /// this is the taxonomy readiness and the voice store count in, and a typed
    /// folder name would land in whichever of them a keyword table guessed.
    /// The vault folder is named from it, through the same `sanitise` every
    /// other category goes through — so a correction can file a note and can
    /// never promote one out of the folder that marks it as captured speech.
    ///
    /// The coverage entry moves with it. Phase 3 records one when the pair is
    /// queued, and a correction that stopped at the panel would leave readiness
    /// counting this answer under a subject nobody answered.
    pub async fn set_category(
        &self,
        app: &AppHandle,
        id: &str,
        category: crate::voice::VoiceCategory,
    ) -> Result<ReviewedPair> {
        let state = app.state::<AppState>();
        let config = state.config().await;
        let folder = crate::ingest::categorise::sanitise(category.label());

        let updated = self
            .mutate(id, |pair| {
                pair.voice_category = category;
                folder.clone_into(&mut pair.category);
                pair.record_correction(PairEditRecord {
                    at_ms: now_ms(),
                    question: None,
                    answer: None,
                    category: Some(folder.clone()),
                    tags: None,
                    speaker: None,
                });
            })
            .ok_or_else(|| AppError::validation(format!("no captured pair `{id}`")))?;

        // Read from the paths rather than from the running session's handle:
        // a pair is usually reviewed after the session that captured it has
        // stopped, and the coverage record outlives every session by design.
        let store = TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder);
        match store.recategorise(id, category) {
            Ok(moved) => tracing::info!(
                target: "training",
                id,
                category = category.as_str(),
                moved,
                "a reviewer filed this answer under a different subject"
            ),
            Err(error) => {
                // Logged, not returned. The correction the reviewer made is
                // applied; what failed is a bookkeeping file that readiness
                // rebuilds from the next answer.
                tracing::warn!(
                    target: "training",
                    %error,
                    id,
                    "could not move the coverage entry with the corrected category"
                );
            }
        }

        self.publish_pair(app, id);
        Ok(updated)
    }

    /// Approve, or refuse, this exchange as a lesson in how the candidate
    /// speaks.
    ///
    /// Specification §7 step 6 lists "approve for voice" and "exclude from
    /// voice" among the review actions, and until now neither existed at the
    /// pair: voice approval lived on the stored sample, in a different card,
    /// with no visible link back to the exchange somebody was reading.
    ///
    /// It reaches both places. The pair records the decision, so a save that
    /// has not happened yet honours it; and if this pair already produced a
    /// stored sample, that sample's own approval is set too — which is what
    /// makes the button mean the same thing before and after a save.
    pub async fn set_voice_approved(
        &self,
        app: &AppHandle,
        id: &str,
        approved: bool,
    ) -> Result<ReviewedPair> {
        let state = app.state::<AppState>();
        let config = state.config().await;
        let training = self.effective_config(&config.training);
        let mode = self.mode();

        // The sample this pair produced, if it produced one — named from the
        // pair as it stood *before* this decision, because the identifier is
        // derived from the source, the question and the answer, and a refusal
        // that first made the pair ineligible would have nothing left to name.
        let existing = self
            .find(id)
            .and_then(|pair| voice_sample_for(&pair, mode, pair.review_status, &config.voice))
            .map(|sample| sample.id);

        let updated = self
            .mutate(id, |pair| {
                pair.voice_approved = Some(approved);
                pair.settle_eligibility(mode, &training);
            })
            .ok_or_else(|| AppError::validation(format!("no captured pair `{id}`")))?;

        // Absent is ordinary: nothing has been saved from this pair yet, and
        // the decision waits on the pair until something is.
        if let Some(sample) = existing {
            if let Err(error) = state.voice.set_approved(&sample, approved, &config.voice) {
                tracing::debug!(
                    target: "voice",
                    %error,
                    pair = %id,
                    "no stored voice sample for this pair yet; the decision is kept on the pair"
                );
            }
        }

        // Approving a pair that is already filed is a request to learn from it
        // now. Without this, "approve for voice" on a saved evidence-only
        // capture would set a flag and teach nothing.
        if approved && updated.status == PairStatus::Saved {
            self.learn_voice(&state, &updated, updated.review_status, &config);
        }

        self.publish_pair(app, id);
        Ok(updated)
    }

    /// Correct a pair before it is saved.
    ///
    /// The correction is applied and the wording it replaced is kept. Design
    /// decision D8: specification §9.7 learns from the difference between what
    /// was captured and what the candidate would rather have said, so the
    /// captured wording has to survive the correction that improves on it.
    pub fn update(&self, app: &AppHandle, id: &str, edit: PairEdit) -> Result<ReviewedPair> {
        let updated = self
            .mutate(id, |pair| apply_edit(pair, &edit))
            .ok_or_else(|| AppError::validation(format!("no captured pair `{id}`")))?;

        self.publish_pair(app, id);
        Ok(updated)
    }

    /// Discard a pair.
    pub async fn reject(&self, app: &AppHandle, id: &str) -> Result<()> {
        self.mutate(id, |pair| pair.status = PairStatus::Rejected)
            .ok_or_else(|| AppError::validation(format!("no captured pair `{id}`")))?;
        self.rejected.fetch_add(1, Ordering::Relaxed);
        self.reject_question(id);
        self.publish_pair(app, id);
        self.publish_status(app).await;
        Ok(())
    }

    /// Fold one pair's answer into another, and discard the source.
    ///
    /// The case this exists for: an answer that arrived in two halves either
    /// side of a clarification the pairing machine treated as a new question.
    pub async fn merge(&self, app: &AppHandle, into: &str, from: &str) -> Result<ReviewedPair> {
        if into == from {
            return Err(AppError::validation("a pair cannot be merged into itself"));
        }
        let source = self
            .find(from)
            .ok_or_else(|| AppError::validation(format!("no captured pair `{from}`")))?;
        if source.status == PairStatus::Saved {
            return Err(AppError::validation(
                "that pair has already been written to the vault; delete the entry instead",
            ));
        }

        let merged = self
            .mutate(into, |pair| {
                if !source.answer.trim().is_empty() {
                    if !pair.answer.trim().is_empty() {
                        pair.answer.push(' ');
                    }
                    pair.answer.push_str(source.answer.trim());
                }
                pair.transcript.extend(source.transcript.iter().cloned());
                pair.transcript.sort_by_key(|line| line.at_ms);
                pair.ended_at_ms = pair.ended_at_ms.max(source.ended_at_ms);
                pair.duration_ms = pair.ended_at_ms.saturating_sub(pair.started_at_ms);
                // A merge is an edit like any other: the halves as captured
                // are what `original_answer` still holds.
                let answer = pair.answer.clone();
                pair.record_edit(PairEditRecord {
                    at_ms: now_ms(),
                    question: None,
                    answer: Some(answer),
                    category: None,
                    tags: None,
                    speaker: None,
                });
            })
            .ok_or_else(|| AppError::validation(format!("no captured pair `{into}`")))?;

        self.mutate(from, |pair| pair.status = PairStatus::Rejected);
        self.publish_pair(app, into);
        self.publish_pair(app, from);
        self.publish_status(app).await;
        Ok(merged)
    }

    /// Move an answer onto a different question.
    pub fn reassign(&self, app: &AppHandle, id: &str, question: &str) -> Result<ReviewedPair> {
        let question = question.trim();
        if question.is_empty() {
            return Err(AppError::validation("a question cannot be empty"));
        }
        let updated = self
            .mutate(id, |pair| {
                question.clone_into(&mut pair.question);
                pair.record_edit(PairEditRecord {
                    at_ms: now_ms(),
                    question: Some(question.to_owned()),
                    answer: None,
                    category: None,
                    tags: None,
                    speaker: None,
                });
            })
            .ok_or_else(|| AppError::validation(format!("no captured pair `{id}`")))?;

        self.publish_pair(app, id);
        Ok(updated)
    }

    /// One pair in the review queue, by identifier.
    ///
    /// The same lookup [`Self::find`] does, opened to the rest of the
    /// subsystem for [`crate::training::improvement`], which needs the wording
    /// a pair was captured with before anybody corrected it.
    pub(super) fn find_pair(&self, id: &str) -> Option<ReviewedPair> {
        self.find(id)
    }

    /// Keep the difference between two versions of one answer.
    ///
    /// Specification §9.7 needs `captured != preferred` to stay reconstructable
    /// after the session that produced it has ended, so the delta goes into the
    /// session's own file beside everything else it measured. Silent about
    /// failure, like every other write off the answer path: a delta that could
    /// not be written costs a line in a report, and refusing the correction
    /// over it would cost the wording somebody preferred.
    pub(super) fn record_drill(&self, summary: &crate::training::drills::DrillSummary) {
        let writer = self
            .writer
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(writer) = writer else {
            return;
        };
        if let Err(error) = writer.update(|session| {
            session.drill = Some(summary.clone());
        }) {
            crate::training::store::record_store_failure();
            tracing::warn!(target: "training", %error, "could not record what the drill measured");
        }
    }

    pub(super) fn record_improvement(&self, delta: &StyleDelta) {
        let writer = self
            .writer
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(writer) = writer else {
            return;
        };
        if let Err(error) = writer.update(|session| {
            session
                .improvements
                .retain(|kept| kept.pair_id != delta.pair_id);
            session.improvements.push(delta.clone());
        }) {
            crate::training::store::record_store_failure();
            tracing::warn!(
                target: "training",
                %error,
                pair = %delta.pair_id,
                "could not record what the candidate changed about this answer"
            );
        }
    }

    fn find(&self, id: &str) -> Option<ReviewedPair> {
        self.queue
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|pair| pair.id == id)
            .cloned()
    }

    fn mutate(&self, id: &str, change: impl FnOnce(&mut ReviewedPair)) -> Option<ReviewedPair> {
        let mut queue = self.queue.write().unwrap_or_else(PoisonError::into_inner);
        let pair = queue.iter_mut().find(|pair| pair.id == id)?;
        change(pair);
        Some(pair.clone())
    }

    fn record_error(&self, message: String) {
        *self
            .last_error
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(message);
    }

    pub(super) fn publish_pair(&self, app: &AppHandle, id: &str) {
        if let Some(pair) = self.find(id) {
            let _ = app.emit(PAIR_EVENT, &pair);
        }
    }

    pub(super) async fn publish_status(&self, app: &AppHandle) {
        let _ = app.emit(STATUS_EVENT, &self.status(app).await);
    }
}

/// What a correction may change.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairEdit {
    pub question: Option<String>,
    pub answer: Option<String>,
    pub category: Option<String>,
    pub tags: Option<Vec<String>>,
}

/// Apply a correction to a pair, keeping what it replaced.
///
/// Pure, so the property that matters can be checked without a running
/// application: the captured wording is still there afterwards, and the history
/// says what was changed and when.
fn apply_edit(pair: &mut ReviewedPair, edit: &PairEdit) {
    let mut record = PairEditRecord {
        at_ms: now_ms(),
        question: None,
        answer: None,
        category: None,
        tags: None,
        speaker: None,
    };
    if let Some(question) = edit.question.as_deref().map(str::trim) {
        question.clone_into(&mut pair.question);
        record.question = Some(question.to_owned());
    }
    if let Some(answer) = edit.answer.as_deref().map(str::trim) {
        answer.clone_into(&mut pair.answer);
        record.answer = Some(answer.to_owned());
    }
    if let Some(category) = edit.category.as_deref().map(str::trim) {
        category.clone_into(&mut pair.category);
        record.category = Some(category.to_owned());
    }
    if let Some(tags) = edit.tags.clone() {
        pair.tags.clone_from(&tags);
        record.tags = Some(tags);
    }
    pair.record_edit(record);
}

/// Whether who spoke this is settled well enough to act on without asking.
///
/// Specification §17's first gate — "speaker identity is sufficiently
/// reliable" — which had nowhere to live until a pair carried who spoke it,
/// how sure of that we were, and what a model made of the same question.
///
/// Three things have to agree, and each can veto:
///
/// * it has to be the candidate; an interviewer explaining their own question
///   is neither this person's knowledge nor their voice,
/// * the attribution has to clear the configured floor — certain when the
///   microphone channel decided it, a model's reading when a transcript was
///   harvested, and certain again once a reviewer has said so, which is what
///   makes the correction of §15 the thing that unblocks a save,
/// * and the analysis, when there is one, must not disagree with it. A model
///   that read the words and concluded somebody else was talking is exactly
///   the case the specification asks to be reviewed rather than saved.
fn speaker_is_settled(pair: &ReviewedPair, config: &TrainingConfig) -> bool {
    if pair.speaker != Speaker::Candidate || pair.speaker_confidence < config.min_speaker_confidence
    {
        return false;
    }
    pair.analysis.as_ref().is_none_or(|analysis| {
        analysis.speaker == Speaker::Candidate
            && analysis.speaker_confidence >= config.min_speaker_confidence
    })
}

/// Whether there is a usable transcript here at all.
///
/// Specification §17's second gate. The answer is what will be filed as
/// somebody's own words and what will be shown back to them in an interview, so
/// an answer that survives normalisation as nothing — punctuation, a stray
/// bracket, whitespace, the residue of a transcription that failed — is not a
/// short answer. It is no answer, and filing it puts an empty note in a vault
/// under a real question.
fn transcript_usable(pair: &ReviewedPair) -> bool {
    !pair.normalized_answer.trim().is_empty()
}

/// The voice sample one saved exchange yields, if any.
///
/// Pure, and public, because it is where the specification's training-source
/// rules actually live and they are worth being able to check without an
/// application running:
///
/// * an answer the interviewer gave is never the candidate's voice, whatever
///   else is true of it (section 10.2),
/// * an answer the candidate rewrote is attributed to them rather than to
///   wherever the draft came from (section 10.3),
/// * a live pair is recorded speech and a harvested pair is a model's reading
///   of a transcript, and the two are not equally trusted (section 11),
/// * a calibration is the candidate speaking words that are not theirs, or
///   theirs on a subject somebody else chose, and each has its own source below
///   the ones an interview produces (design decision D2).
///
/// Nothing here can produce [`VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer`].
/// A generated answer reaches the profile through one command that a person has
/// to press, and through no other route.
pub fn voice_sample_for(
    pair: &ReviewedPair,
    mode: TrainingMode,
    status: ReviewStatus,
    config: &crate::config::VoiceConfig,
) -> Option<crate::voice::VoiceExample> {
    if !config.enabled || !pair.answered_by_candidate || !pair.voice_eligible {
        return None;
    }

    Some(crate::voice::sample(
        // The pair's own subject, which is a reviewer's correction when there
        // has been one rather than a keyword reading of the folder name.
        pair.voice_category,
        &pair.question,
        &pair.answer,
        voice_source(pair.capture_kind, mode, status),
        pair.confidence as f32,
    ))
}

/// Which source a capture counts as, once it is known who wrote the words.
///
/// The kind decides first, because it is the strongest statement available: a
/// reading calibration is the candidate performing sentences this application
/// supplied, and no amount of editing or harvesting changes that. Only when the
/// words are the candidate's own does how they were collected matter.
fn voice_source(kind: CaptureKind, mode: TrainingMode, status: ReviewStatus) -> VoiceSampleSource {
    match kind {
        CaptureKind::ReadingCalibration => VoiceSampleSource::ReadingCalibration,
        CaptureKind::ParaphraseCalibration => VoiceSampleSource::ParaphraseCalibration,
        CaptureKind::Interview | CaptureKind::WarmUp | CaptureKind::Drill => match status {
            // The candidate changed the wording, so the wording is theirs —
            // whether the draft came from the pairing engine or from a harvest.
            ReviewStatus::Edited => VoiceSampleSource::UserEditedAnswer,
            ReviewStatus::Automatic | ReviewStatus::Approved => match mode {
                // A model's reading of a single-channel transcript.
                TrainingMode::Transcript => VoiceSampleSource::HarvestedInterview,
                // Everything else is the microphone: recorded speech, captured
                // as it was said. Enumerated rather than caught, so a mode
                // added later has to say which of the two it is.
                TrainingMode::Live
                | TrainingMode::Guided
                | TrainingMode::Simulation
                | TrainingMode::Drill
                | TrainingMode::ReadingCalibration
                | TrainingMode::ParaphraseCalibration => VoiceSampleSource::SpokenTraining,
            },
        },
    }
}

/// Record how long one exchange took to say.
///
/// Specification §4.1 and §10: rate, pauses, duration and turn-taking delay,
/// measured by [`crate::training::pace`] from the transcript's own timestamps.
/// No audio is opened and nothing about the speaker is inferred beyond those
/// four timings.
///
/// Fed from every capture the candidate spoke, not only from a calibration: a
/// calibration is where the first measurement usually comes from, and an
/// ordinary training answer is a better one because nobody was reading. Silent
/// about failure, for the same reason [`TrainingSession::learn_voice`] is —
/// a capture with no usable timings is still a perfectly good answer.
fn learn_pace(state: &AppState, pair: &ReviewedPair, config: &crate::config::VoiceConfig) {
    if !config.enabled || !pair.voice_eligible {
        return;
    }
    let Some(measured) =
        crate::training::pace::measure(&pair.transcript, pair.started_at_ms, pair.ended_at_ms)
    else {
        return;
    };
    if let Err(error) = state.voice.record_pace(measured.pace) {
        tracing::debug!(
            target: "voice",
            %error,
            pair = %pair.id,
            "this capture says nothing about how fast the candidate speaks"
        );
    }
}

/// Whether this destination may be honoured for this pair.
///
/// Pure, and the whole of the rule, so it can be checked against every
/// destination and every capture kind without an application running.
///
/// The evidence question is asked of [`crate::training::kinds`] rather than of
/// the flag stored on the pair, so a configuration changed since the capture is
/// honoured — and so the one rule no configuration can change is enforced at
/// the last moment before the vault as well as at the first.
///
/// Nothing here can *widen* what a capture may become. Asking for
/// [`SaveDestination::EvidenceOnly`] on a reading calibration is refused
/// exactly as [`SaveDestination::Auto`] is, and is never quietly turned into a
/// voice-only save: a request that cannot be honoured is answered rather than
/// reinterpreted, because a Save button that silently did something else is how
/// somebody comes to believe a passage they read aloud is in their vault.
fn admits(
    destination: SaveDestination,
    pair: &ReviewedPair,
    config: &TrainingConfig,
) -> Result<()> {
    if destination.writes_evidence() && !kinds::evidence_eligible(pair.capture_kind, config) {
        return Err(AppError::validation(
            pair.capture_kind.never_evidence().map_or_else(
                || {
                    "Saving answers to your vault is switched off for this session. Turn \
                     factual-evidence capture back on to keep this one."
                        .to_owned()
                },
                str::to_owned,
            ),
        ));
    }
    // The same courtesy in the other direction. This narrows nothing —
    // `voice_eligible` was decided when the pair was captured — it refuses to
    // pretend a request was honoured.
    if destination == SaveDestination::VoiceOnly && !pair.voice_eligible {
        return Err(AppError::validation(
            "that capture cannot teach the voice profile: it is not the candidate speaking.",
        ));
    }
    // Specification §17's two remaining gates, here rather than at the call
    // sites, because this is the one function every save already asks. They
    // apply to both destinations: neither store has any use for words nobody
    // can attribute, and filing them is how somebody ends up being told they
    // said something they did not.
    if !speaker_is_settled(pair, config) {
        // Specification §15's own wording. A refusal a candidate meets is a
        // sentence, not a code, and this one names the action that clears it.
        return Err(AppError::validation(
            "We are not sure who said this. Please review the speaker before saving it.",
        ));
    }
    if !transcript_usable(pair) {
        return Err(AppError::validation(
            "There are no words in this answer to keep. Record it again, or reject it.",
        ));
    }
    Ok(())
}

/// Whether a pair may be filed without anybody looking at it.
///
/// Eligibility first: a capture that may never be evidence is never filed
/// automatically, so the review panel is where a calibration ends up rather
/// than the vault — and the automatic path never has to be told "no" by
/// [`TrainingSession::save`].
///
/// Pure, and public for the reason [`voice_sample_for`] is: this is where
/// specification §17's admission gate actually lives, and acceptance criterion
/// 9 — an uncertain speaker or pairing is reviewed before it becomes evidence —
/// is worth being able to check without an application running.
pub fn candidate_may_save(pair: &ReviewedPair, config: &TrainingConfig) -> bool {
    pair.evidence_eligible
        // Specification §17 and §7 step 6: an uncertain speaker is the review
        // case, not the automatic one. A model that read the answer and was
        // unsure who gave it stops the file here rather than at the vault,
        // where the failure would be a logged warning nobody reads.
        && speaker_is_settled(pair, config)
        && transcript_usable(pair)
        && pair.confidence >= config.auto_save_confidence
        && pair.word_count >= config.min_answer_words
}

/// Whether this capture cleared the gates it was eligible for.
///
/// What [`crate::training::store::CoverageEntry::usable`] records, and a
/// deliberately different question from [`candidate_may_save`]: that one asks
/// whether a pair may be filed with nobody looking at it, which is a question
/// about *automation*. This asks whether the capture taught anything at all —
/// the candidate said it, there were enough words in it to show something, and
/// it was allowed to become one of the two things a capture can become.
///
/// A pair a reviewer later saves by hand was already usable when it was
/// captured, which is why the confidence threshold is not here: a category is
/// not less trained because the pairing machine was unsure who was talking.
fn coverage_usable(pair: &ReviewedPair, config: &TrainingConfig) -> bool {
    pair.answered_by_candidate
        && pair.word_count >= config.min_answer_words
        && (pair.evidence_eligible || pair.voice_eligible)
}

/// Words in a spoken answer.
///
/// On the answer as said rather than on its normalised form, because this is
/// the number the auto-save gate and [`crate::voice`]'s admission rules both
/// use, and a person reading "42 words" beside a threshold of eight should be
/// reading the number that was compared.
fn word_count(text: &str) -> usize {
    text.split_whitespace().count()
}

/// The answer reduced to what it can be compared by.
///
/// The application's one normaliser, reused rather than reinvented: the pairing
/// machine and the harvester already tell one question from another with it, so
/// "the same words" means one thing everywhere.
fn normalize(text: &str) -> String {
    crate::answer::supervisor::normalize_question(text)
}

/// How a channel reads in a harvested transcript.
///
/// Deliberately the channel, not a person. In transcript mode both voices
/// usually arrive on the system stream, so this labels where the audio came
/// from and the model works out who was speaking from the words — which is what
/// the harvest prompt is written to do.
const fn speaker(source: AudioSource) -> &'static str {
    match source {
        AudioSource::System => "stream",
        AudioSource::Microphone => "microphone",
        AudioSource::Aux => "other",
    }
}

/// Category folders already in use under the training folder.
///
/// Offered to the categoriser so a vault ends up with `GenAI` rather than
/// `GenAI` and `Generative AI` side by side.
fn existing_categories(state: &AppState, folder: &str) -> Vec<String> {
    let Ok(root) = state.vault.root() else {
        return Vec::new();
    };
    let Ok(parent) = root.resolve(folder) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };

    let mut categories: Vec<String> = entries
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    categories.sort();
    categories
}

/// Follow understanding and the transcript, and drive the pairing machine.
async fn watch_session(app: AppHandle, mut cancel: watch::Receiver<bool>) {
    let state = app.state::<AppState>();
    let mut readings = state.conversation.subscribe();
    let mut transcripts = state.transcription.subscribe();
    let mut ticker = tokio::time::interval(TICK);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let started = std::time::Instant::now();
    let elapsed_ms = move || started.elapsed().as_millis() as u64;

    loop {
        let closed = tokio::select! {
            changed = cancel.changed() => {
                if changed.is_err() || *cancel.borrow() {
                    break;
                }
                continue;
            }

            reading = readings.recv() => match reading {
                Ok(reading) => {
                    let training = app.state::<AppState>();
                    if !training.training.pairs_live() {
                        continue;
                    }
                    // A calibration's question is the script and a guided
                    // session's came from a model; either way the driver armed
                    // it. A question understanding found somewhere else must
                    // not displace it mid-answer.
                    if training.training.arms_its_own_questions() {
                        continue;
                    }
                    let config = training.config().await.training;
                    let (displaced, open) = {
                        let mut pairing = training
                            .training
                            .pairing
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        let displaced = pairing.observe_question(
                            &config,
                            QuestionReading {
                                question_revision: reading.question_revision,
                                question: reading.state.active_question.as_deref(),
                                complete: reading.state.question_status
                                    == crate::conversation::QuestionStatus::Complete,
                                confidence: reading.state.confidence,
                                asked_by: reading.state.current_speaker.as_deref(),
                                at_ms: elapsed_ms(),
                            },
                        );
                        let open = pairing
                            .awaiting_revision()
                            .zip(pairing.awaiting_question().map(str::to_owned));
                        (displaced, open)
                    };
                    // The question the machine is now waiting on, whether this
                    // reading opened it or refined it. The record is an upsert
                    // on the revision, so a question read five times as it is
                    // spoken is one question that was asked once.
                    if let Some((revision, question)) = open {
                        training
                            .training
                            .record_question_asked(revision, &question);
                    }
                    displaced
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },

            event = transcripts.recv() => match event {
                Ok(stamped) => {
                    let training = app.state::<AppState>();
                    if !training.training.is_capturing() {
                        continue;
                    }
                    // Committed text only. A partial is still being revised, and
                    // recording a half-recognised word as what somebody said is
                    // the opposite of what a verbatim record is for.
                    let TranscriptEvent::Final(final_) = &stamped.event else {
                        continue;
                    };
                    // The session's own transcript, in every mode. Transcript
                    // mode collects nothing else while it runs, and in live
                    // mode this is the evidence trail behind the pairs.
                    training.training.record_transcript_line(
                        final_.source,
                        &final_.text,
                        elapsed_ms(),
                    );
                    if !training.training.pairs_live() {
                        continue;
                    }
                    let mut pairing = training
                        .training
                        .pairing
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    pairing.observe_attributed_segment(
                        final_.source,
                        final_.speaker.as_ref(),
                        &final_.text,
                        elapsed_ms(),
                    );
                    None
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },

            _ = ticker.tick() => {
                let training = app.state::<AppState>();
                if !training.training.pairs_live() {
                    continue;
                }
                // A passage is finished when the candidate says it is. The
                // settle timer would close it at the first full stop they
                // paused on.
                if training.training.closes_by_hand() {
                    continue;
                }
                let config = training.config().await.training;
                let mut pairing = training
                    .training
                    .pairing
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                pairing.tick(&config, elapsed_ms())
            }
        };

        if let Some(candidate) = closed {
            let session = {
                let state = app.state::<AppState>();
                let name = state.training.lifecycle.lock().await.session.clone();
                name.unwrap_or_else(|| "training".to_owned())
            };
            let handle = app.clone();
            // Accepting makes a model call for the category. Detached, so a slow
            // categoriser cannot stall the machine that is still listening.
            tauri::async_runtime::spawn(async move {
                let state = handle.state::<AppState>();
                state.training.accept(&handle, candidate, &session).await;
            });
        }
    }

    tracing::debug!(target: "training", "training watcher finished");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A full answer, long enough to clear every length gate.
    const FULL_ANSWER: &str =
        "We replaced the allocator and pooled the request buffers, and p99 fell sharply.";

    fn capture(id: &str, confidence: f64, answer: &str) -> PairCapture {
        PairCapture {
            id: id.to_owned(),
            revision: 1,
            question: "How did you cut the tail latency?".to_owned(),
            answer: answer.to_owned(),
            category: "Performance".to_owned(),
            tags: Vec::new(),
            asked_by: Some("Tom".to_owned()),
            started_at_ms: 1_000,
            ended_at_ms: 4_000,
            confidence,
            confidence_breakdown: None,
            close_reason: CloseReason::Settled,
            transcript: Vec::new(),
            mode: TrainingMode::Live,
            capture_kind: CaptureKind::Interview,
            speaker: Speaker::Candidate,
            speaker_confidence: 1.0,
            interrupted: false,
            analysis: None,
        }
    }

    fn pair(id: &str, confidence: f64, answer: &str) -> ReviewedPair {
        ReviewedPair::from_capture(capture(id, confidence, answer), &TrainingConfig::default())
    }

    /// One captured pair of a given kind, as confident and as full as it gets.
    fn pair_of(kind: CaptureKind, confidence: f64, config: &TrainingConfig) -> ReviewedPair {
        ReviewedPair::from_capture(
            PairCapture {
                capture_kind: kind,
                ..capture("tq_1", confidence, FULL_ANSWER)
            },
            config,
        )
    }

    #[test]
    fn a_confident_full_answer_may_be_filed_without_review() {
        let config = TrainingConfig::default();
        let confident = pair(
            "tq_1",
            0.9,
            "We replaced the allocator and pooled the request buffers, and p99 fell sharply.",
        );
        assert!(candidate_may_save(&confident, &config));

        // And with a model's reading attached that agrees about who spoke,
        // which is what an analysed live pair looks like.
        assert!(candidate_may_save(
            &analysed(0.9, analysis(Speaker::Candidate, 0.95)),
            &config
        ));
    }

    #[test]
    fn an_uncertain_pair_waits_for_a_person() {
        let config = TrainingConfig::default();
        let uncertain = pair(
            "tq_1",
            0.4,
            "We replaced the allocator and pooled the request buffers, and p99 fell sharply.",
        );
        assert!(!candidate_may_save(&uncertain, &config));
    }

    #[test]
    fn a_confident_but_empty_answer_still_waits() {
        let config = TrainingConfig::default();
        assert!(!candidate_may_save(&pair("tq_1", 0.99, "Yes."), &config));
    }

    #[test]
    fn the_same_exchange_queued_twice_is_one_pair_and_one_coverage_entry() {
        // What makes "one coverage entry per accepted pair" true: coverage is
        // recorded inside `queue_capture`, and `queue_capture` refuses an
        // identifier it already holds. A session stopped and restarted re-files
        // what it had, and the identifier is content-derived precisely so that
        // produces one pair rather than two.
        let training = TrainingSession::new();
        let config = TrainingConfig::default();

        let (pair, _) = training
            .queue_capture(capture("tq_1", 0.9, FULL_ANSWER), &config)
            .expect("the first is queued");
        assert!(
            training
                .queue_capture(capture("tq_1", 0.9, FULL_ANSWER), &config)
                .is_none(),
            "the same exchange again adds nothing"
        );

        assert_eq!(training.pairs().len(), 1);
        assert_eq!(training.pairs()[0].id, pair.id);
        assert_eq!(training.captured.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_capture_counts_towards_a_category_when_it_cleared_the_gates_it_had() {
        // What `CoverageEntry::usable` records, and why it is not the auto-save
        // gate: a pair the pairing machine was unsure about is still an answer
        // somebody gave, and a reviewer saving it by hand does not make the
        // category more trained than it was.
        let config = TrainingConfig::default();

        assert!(coverage_usable(&pair("tq_1", 0.99, FULL_ANSWER), &config));
        assert!(
            coverage_usable(&pair("tq_2", 0.20, FULL_ANSWER), &config),
            "an uncertain pairing is not a shorter answer"
        );
        assert!(
            !coverage_usable(&pair("tq_3", 0.99, "Yes."), &config),
            "two words teach nothing about how somebody answers"
        );

        // Spoken by the interviewer: not this candidate's category at all.
        let theirs = ReviewedPair::from_capture(
            PairCapture {
                speaker: Speaker::Interviewer,
                ..capture("tq_4", 0.99, FULL_ANSWER)
            },
            &config,
        );
        assert!(!coverage_usable(&theirs, &config));

        // A calibration cleared the only gate it had — voice — so it is usable
        // as a capture. What keeps it out of a category's arithmetic is its
        // kind, in the coverage record, and never this.
        assert!(coverage_usable(
            &pair_of(CaptureKind::ReadingCalibration, 0.99, &config),
            &config
        ));
    }

    #[test]
    fn a_guided_session_arms_its_own_questions_and_a_calibration_also_closes_by_hand() {
        // The two guards are deliberately different widths. Both modes put the
        // question there themselves, so neither may have it displaced by
        // something understanding read; only a passage being read aloud has to
        // be held open past the settle timer.
        let training = TrainingSession::new();
        assert!(!training.arms_its_own_questions());
        assert!(!training.closes_by_hand());

        *training
            .guided
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(GuidedRun::new(None, 1));
        assert!(training.arms_its_own_questions());
        assert!(
            !training.closes_by_hand(),
            "a guided answer settles the way a live one does"
        );

        // A drill is the other case. It arms its own question too, and it is
        // held open past the settle timer: somebody answering in twenty
        // seconds pauses to think, and that pause is not the end of the
        // answer.
        *training
            .guided
            .write()
            .unwrap_or_else(PoisonError::into_inner) = None;
        *training
            .drill
            .write()
            .unwrap_or_else(PoisonError::into_inner) =
            Some(crate::training::drills::DrillRun::new(
                crate::training::drills::DrillKind::Concision,
                TrainingQuestion::new(
                    "Explain your caching layer.",
                    VoiceCategory::SystemDesign,
                    3,
                    crate::training::questions::SelectionReason::WeakestCategory,
                ),
            ));
        assert!(training.arms_its_own_questions());
        assert!(training.closes_by_hand());
    }

    #[test]
    fn an_entry_carries_the_session_and_the_review_decision() {
        let entry = pair("tq_1", 0.8, "We replaced the allocator.")
            .entry("monday", ReviewStatus::Automatic);

        assert_eq!(entry.session, "monday");
        assert_eq!(entry.review_status, ReviewStatus::Automatic);
        assert_eq!(entry.id, "tq_1");
        assert!(entry.recorded_at.ends_with('Z'));
    }

    #[tokio::test]
    async fn a_new_session_is_idle_and_capturing_nothing() {
        let training = TrainingSession::new();

        assert!(!training.is_active());
        assert!(!training.is_capturing());
        assert!(training.pairs().is_empty());
    }

    #[tokio::test]
    async fn transcript_mode_holds_the_answer_path_back_without_pairing() {
        // The distinction between the two modes, and it is not "one captures and
        // one does not". Both stand the answer path down — somebody recording an
        // interview to learn from does not want an overlay answering every
        // question in it — but only live mode consumes readings as they arrive.
        let training = TrainingSession::new();
        training.capturing.store(true, Ordering::SeqCst);
        training
            .mode
            .store(TrainingMode::Transcript.as_index(), Ordering::SeqCst);

        assert_eq!(training.mode(), TrainingMode::Transcript);
        assert!(
            training.is_capturing(),
            "the answer path must still stand down"
        );
        assert!(
            !training.pairs_live(),
            "but nothing is paired while the stream runs"
        );
    }

    #[tokio::test]
    async fn live_mode_both_holds_the_answer_path_back_and_pairs() {
        let training = TrainingSession::new();
        training.capturing.store(true, Ordering::SeqCst);

        assert_eq!(training.mode(), TrainingMode::Live);
        assert!(training.is_capturing());
        assert!(training.pairs_live());
    }

    #[tokio::test]
    async fn a_paused_session_pairs_nothing_in_either_mode() {
        for mode in TrainingMode::ALL {
            let training = TrainingSession::new();
            training.capturing.store(true, Ordering::SeqCst);
            training.mode.store(mode.as_index(), Ordering::SeqCst);
            training.paused.store(true, Ordering::SeqCst);

            assert!(!training.pairs_live());
            assert!(!training.is_capturing());
            assert!(training.is_active(), "still the same session");
        }
    }

    #[test]
    fn a_session_only_reads_what_was_said_after_it_started() {
        // The bug: the transcript store is never cleared between sessions, so a
        // second training session read the first one's words again and filed
        // everything twice. Every session marks where it began.
        let transcript = crate::stt::TranscriptStore::new();
        transcript.commit(AudioSource::System, "the first session".into(), 1);

        let training = TrainingSession::new();
        training
            .transcript_watermark
            .store(transcript.segment_watermark(), Ordering::SeqCst);

        transcript.commit(AudioSource::System, "the second session".into(), 2);

        let fresh = transcript.since(training.transcript_watermark.load(Ordering::SeqCst));
        assert_eq!(fresh.len(), 1, "only this session's words");
        assert_eq!(fresh[0].text, "the second session");
    }

    #[test]
    fn stopping_the_interview_finishes_training_before_it_tears_the_stream_down() {
        // The bug this pins. There are two Stop buttons: the Training panel's,
        // and the big one in the strip above the tabs that somebody naturally
        // reaches for when a session ends. The second one used to stop the
        // interview without telling training, so transcript mode lost the whole
        // session — the words were still in the store, nothing ever read them,
        // and training sat there marked active with its stream gone.
        let source = include_str!("../ipc.rs");
        let body = source
            .split_once("pub async fn stop_conversation(")
            .expect("the stop command")
            .1;
        let end = body.find("\n}").expect("end of the command");
        let body = &body[..end];

        let finishes_training = body.find("stop_training").expect("training is stopped");
        let takes_the_lock = body
            .find("lock_config_mutation")
            .expect("the configuration lock");
        let stops_runs = body.find("runs.shutdown").expect("runs are drained");

        assert!(
            finishes_training < stops_runs,
            "training must finish before the session is torn down"
        );
        assert!(
            finishes_training < takes_the_lock,
            "reading a transcript is several model calls; it must not hold the \
             configuration lock for them"
        );
    }

    #[test]
    fn a_session_that_opened_the_stream_is_the_one_that_closes_it() {
        // Training started partway through somebody's interview must leave that
        // interview running; training that opened the stream itself must not
        // leave the machine transcribing after it has stopped.
        let training = TrainingSession::new();
        assert!(!training.owns_capture(), "nothing is owned by default");

        training.claim_capture(true);
        assert!(training.owns_capture());

        training.claim_capture(false);
        assert!(!training.owns_capture());
    }

    #[test]
    fn the_modes_are_distinguishable_and_live_is_the_default() {
        // The default matters: a session started without a mode is the one that
        // needs the microphone, which is the safest to assume.
        assert_eq!(TrainingMode::default(), TrainingMode::Live);
        assert!(TrainingMode::Live.pairs_live());
        assert!(!TrainingMode::Transcript.pairs_live());
        assert_eq!(TrainingMode::Live.as_str(), "live");
        assert_eq!(TrainingMode::Transcript.as_str(), "transcript");
        // Transcript mode is the only one that pairs nothing while it runs.
        // Everything else is somebody speaking into the microphone.
        for mode in TrainingMode::ALL {
            assert_eq!(
                mode.pairs_live(),
                *mode != TrainingMode::Transcript,
                "{mode:?}"
            );
        }
    }

    #[test]
    fn every_mode_is_offered_with_its_own_copy_and_says_whether_it_can_be_started() {
        // Written out rather than iterated, so a mode added to the enum has to
        // be added here too — which is the moment somebody decides what it is
        // called, what it does, and whether Start would work.
        let expected = [
            TrainingMode::Live,
            TrainingMode::Transcript,
            TrainingMode::Guided,
            TrainingMode::Simulation,
            TrainingMode::ReadingCalibration,
            TrainingMode::ParaphraseCalibration,
            TrainingMode::Drill,
        ];
        assert_eq!(TrainingMode::ALL, expected);

        let offered = training_modes();
        let modes: Vec<TrainingMode> = offered.iter().map(|info| info.mode).collect();
        assert_eq!(modes, expected, "every mode must be offered, in order");

        for info in &offered {
            assert_eq!(
                info.available,
                info.requires.is_none(),
                "{:?} must say what it is waiting for, or that it is ready",
                info.mode
            );
        }

        // What actually ships. Phase 2 added the two calibrations, phase 3
        // guided training, and phase 6 the last two: a simulation is the
        // guided driver with follow-ups and challenges, and a drill is the
        // same machinery working one question at three lengths, for three
        // audiences, or under pressure. Every mode this application offers now
        // has a driver behind it, which is what `requires` returning `None`
        // everywhere says.
        let available: Vec<TrainingMode> = offered
            .iter()
            .filter(|info| info.available)
            .map(|info| info.mode)
            .collect();
        assert_eq!(available, expected, "every mode now has a driver");
        for mode in TrainingMode::ALL {
            assert!(mode.requires().is_none(), "{mode:?} is waiting for nothing");
        }
    }

    #[test]
    fn every_mode_round_trips_through_its_stored_index() {
        // The session holds its mode as one atomic, because the answer
        // supervisor reads it on every understanding reading. This is what
        // stops a mode added without an index from reading back as Live.
        for (index, mode) in TrainingMode::ALL.iter().enumerate() {
            assert_eq!(mode.as_index() as usize, index, "{mode:?}");
            assert_eq!(TrainingMode::from_index(mode.as_index()), Some(*mode));
        }
        assert_eq!(
            TrainingMode::from_index(TrainingMode::ALL.len() as u8),
            None,
            "a value nothing wrote is not a mode"
        );
    }

    #[test]
    fn a_calibration_session_captures_calibration_pairs_by_default() {
        assert_eq!(
            TrainingMode::ReadingCalibration.default_capture_kind(),
            CaptureKind::ReadingCalibration
        );
        assert_eq!(
            TrainingMode::ParaphraseCalibration.default_capture_kind(),
            CaptureKind::ParaphraseCalibration
        );
        assert_eq!(
            TrainingMode::Live.default_capture_kind(),
            CaptureKind::Interview
        );
        assert_eq!(
            TrainingMode::Drill.default_capture_kind(),
            CaptureKind::Drill
        );
    }

    #[test]
    fn the_stream_channel_is_labelled_by_where_it_came_from() {
        // Not "interviewer". In transcript mode both voices usually arrive on
        // the system stream, and labelling it with a role would tell the model
        // something untrue before it starts reading.
        assert_eq!(speaker(AudioSource::System), "stream");
        assert_eq!(speaker(AudioSource::Microphone), "microphone");
    }

    #[tokio::test]
    async fn pausing_stops_capture_without_ending_the_session() {
        let training = TrainingSession::new();
        training.capturing.store(true, Ordering::SeqCst);

        assert!(training.is_capturing());
        training.paused.store(true, Ordering::SeqCst);
        assert!(
            !training.is_capturing(),
            "a paused session collects nothing"
        );
        assert!(training.is_active(), "but it is still the same session");
    }

    #[test]
    fn editing_a_pair_marks_it_so_the_note_records_that_a_person_changed_it() {
        let training = TrainingSession::new();
        training
            .queue
            .write()
            .unwrap()
            .push(pair("tq_1", 0.5, "short"));

        let updated = training
            .mutate("tq_1", |pair| {
                apply_edit(
                    pair,
                    &PairEdit {
                        answer: Some("A much fuller answer that somebody typed in.".to_owned()),
                        ..PairEdit::default()
                    },
                );
            })
            .expect("mutated");

        assert!(updated.edited);
        assert!(updated.answer.contains("typed in"));
    }

    #[test]
    fn the_wording_that_was_captured_survives_the_correction_that_improves_it() {
        // Design decision D8. Overwriting the answer and keeping only
        // `edited: bool` destroyed the one comparison specification §9.7 needs:
        // what was said, against what the candidate would rather have said.
        let mut pair = pair("tq_1", 0.5, "We, um, we swapped the allocator I think.");
        let captured_question = pair.question.clone();

        apply_edit(
            &mut pair,
            &PairEdit {
                question: Some("How did you cut the tail latency?".to_owned()),
                answer: Some(
                    "We replaced the allocator and pooled the request buffers, and p99 fell."
                        .to_owned(),
                ),
                category: Some("Performance".to_owned()),
                tags: Some(vec!["latency".to_owned()]),
            },
        );

        assert!(pair.answer.contains("pooled the request buffers"));
        assert_eq!(
            pair.original_answer, "We, um, we swapped the allocator I think.",
            "the captured wording must still be there"
        );
        assert_eq!(pair.original_question, captured_question);
        assert!(pair.edited);

        assert_eq!(pair.edit_history.len(), 1);
        let record = &pair.edit_history[0];
        assert_eq!(
            record.answer.as_deref(),
            Some("We replaced the allocator and pooled the request buffers, and p99 fell.")
        );
        assert_eq!(record.category.as_deref(), Some("Performance"));
        assert_eq!(
            record.tags.as_deref(),
            Some(["latency".to_owned()].as_slice())
        );

        // The derived measurements follow the wording that is now current;
        // only the record of what was captured stays behind.
        assert_eq!(pair.word_count, word_count(&pair.answer));
        assert!(pair
            .normalized_answer
            .contains("pooled the request buffers"));

        // A second correction appends rather than replacing.
        apply_edit(
            &mut pair,
            &PairEdit {
                category: Some("Latency".to_owned()),
                ..PairEdit::default()
            },
        );
        assert_eq!(pair.edit_history.len(), 2);
        assert_eq!(
            pair.original_answer,
            "We, um, we swapped the allocator I think."
        );
    }

    #[test]
    fn a_calibration_never_reaches_the_evidence_path_at_any_confidence() {
        // Acceptance criterion 3, and the reason it is checked here rather than
        // in the panel: the configuration below is more permissive than any
        // real one, so if a calibration could ever be filed, it would be.
        let permissive = TrainingConfig {
            capture_evidence: true,
            warm_up_is_evidence: true,
            auto_save_confidence: 0.0,
            min_answer_words: 1,
            ..TrainingConfig::default()
        };

        for kind in [
            CaptureKind::ReadingCalibration,
            CaptureKind::ParaphraseCalibration,
        ] {
            for confidence in [0.0, 0.5, 0.9, 1.0] {
                let pair = pair_of(kind, confidence, &permissive);
                assert!(!pair.evidence_eligible, "{kind} at {confidence}");
                assert!(
                    !candidate_may_save(&pair, &permissive),
                    "{kind} at {confidence} must never be filed without being asked about"
                );
                assert_eq!(
                    kinds::evidence_eligible(kind, &permissive),
                    pair.evidence_eligible,
                    "the pair and the rule must not disagree"
                );
            }
            // And it is still worth capturing: this is how somebody sounds.
            let pair = pair_of(kind, 0.9, &permissive);
            assert!(pair.voice_eligible, "{kind} must still teach voice");
            assert!(pair.voice_weight > 0.0);
            assert!(
                voice_sample_for(
                    &pair,
                    TrainingMode::Live,
                    ReviewStatus::Approved,
                    &crate::config::VoiceConfig::default()
                )
                .is_some_and(|sample| sample.source.is_candidate_authored()),
                "{kind} is the candidate speaking, whoever wrote the words"
            );
        }
    }

    #[test]
    fn saving_asks_the_eligibility_rule_before_it_reaches_the_vault() {
        // A structural test, for the reason `tests/provider_boundary.rs` gives:
        // this kind of rule decays quietly when somebody adds one convenient
        // line. The property is that `save` cannot reach the vault writer
        // without having asked whether this capture may be evidence at all.
        let source = include_str!("session.rs");
        let body = source
            .split_once("pub async fn save(")
            .expect("the save method")
            .1;
        let end = body.find("\n    }").expect("end of the method");
        let body = &body[..end];

        let asks = body.find("admits(").expect("save must ask the gate");
        let writes = body
            .find("training::store(")
            .expect("save must be the thing that writes to the vault");
        assert!(
            asks < writes,
            "the eligibility rule must be consulted before the vault is written"
        );

        // And the gate it asks is the one that consults `kinds`, rather than a
        // second opinion that has drifted from it.
        let gate = source.split_once("fn admits(").expect("the gate").1;
        let gate = &gate[..gate.find("\n}").expect("end of the gate")];
        assert!(
            gate.contains("kinds::evidence_eligible"),
            "the gate must ask the one authority rather than re-deriving it"
        );
    }

    #[test]
    fn no_destination_can_carry_a_calibration_into_the_vault() {
        // A destination is a *narrowing*, and the failure worth pinning is
        // somebody adding one that widens. `EvidenceOnly` on a calibration is
        // refused rather than downgraded to voice: silently doing something
        // else is how a person comes to believe a passage they read aloud is
        // filed as their own experience.
        let permissive = TrainingConfig {
            capture_evidence: true,
            warm_up_is_evidence: true,
            auto_save_confidence: 0.0,
            min_answer_words: 1,
            ..TrainingConfig::default()
        };

        for kind in [
            CaptureKind::ReadingCalibration,
            CaptureKind::ParaphraseCalibration,
        ] {
            for confidence in [0.0, 0.5, 0.9, 1.0] {
                let pair = pair_of(kind, confidence, &permissive);
                for destination in SaveDestination::ALL {
                    let admitted = admits(*destination, &pair, &permissive);
                    if destination.writes_evidence() {
                        let refusal = admitted
                            .expect_err("a calibration must never be admitted to the vault");
                        assert_eq!(refusal.kind(), "validation", "{kind} at {confidence}");
                        assert!(
                            refusal
                                .to_string()
                                .ends_with(kind.never_evidence().expect("a reason")),
                            "and it must say why, in the words the kind gives: {refusal}"
                        );
                    } else {
                        assert!(admitted.is_ok(), "{kind} must still be able to teach voice");
                    }
                }
            }
        }
    }

    #[test]
    fn a_destination_narrows_an_ordinary_answer_and_never_widens_one() {
        let config = TrainingConfig::default();
        let interview = pair_of(CaptureKind::Interview, 0.9, &config);
        for destination in SaveDestination::ALL {
            assert!(
                admits(*destination, &interview, &config).is_ok(),
                "{destination} is allowed on an ordinary answer"
            );
        }

        // An answer the interviewer gave teaches no voice, so asking for one is
        // refused rather than quietly filed as evidence instead.
        let theirs = ReviewedPair::from_capture(
            PairCapture {
                speaker: Speaker::Interviewer,
                speaker_confidence: 0.8,
                ..capture("tq_1", 0.9, FULL_ANSWER)
            },
            &config,
        );
        assert!(admits(SaveDestination::VoiceOnly, &theirs, &config).is_err());

        // And with evidence capture switched off, nothing reaches the vault
        // through any destination that asks for it.
        let off = TrainingConfig {
            capture_evidence: false,
            ..TrainingConfig::default()
        };
        let pair = pair_of(CaptureKind::Interview, 0.9, &off);
        assert!(admits(SaveDestination::Auto, &pair, &off).is_err());
        assert!(admits(SaveDestination::EvidenceOnly, &pair, &off).is_err());
        assert!(admits(SaveDestination::Both, &pair, &off).is_err());
        assert!(
            admits(SaveDestination::VoiceOnly, &pair, &off).is_ok(),
            "switching evidence capture off is not switching voice off"
        );
    }

    #[test]
    fn a_destination_says_which_of_the_two_stores_it_means() {
        assert_eq!(SaveDestination::default(), SaveDestination::Auto);
        assert!(SaveDestination::Auto.writes_evidence() && SaveDestination::Auto.teaches_voice());
        assert!(
            SaveDestination::EvidenceOnly.writes_evidence()
                && !SaveDestination::EvidenceOnly.teaches_voice()
        );
        assert!(
            !SaveDestination::VoiceOnly.writes_evidence()
                && SaveDestination::VoiceOnly.teaches_voice()
        );
        assert!(SaveDestination::Both.writes_evidence() && SaveDestination::Both.teaches_voice());
        assert_eq!(SaveDestination::VoiceOnly.as_str(), "voice_only");
        for destination in SaveDestination::ALL {
            assert_eq!(
                destination
                    .as_str()
                    .parse::<SaveDestination>()
                    .expect("round trips"),
                *destination
            );
        }
    }

    #[test]
    fn a_warm_up_teaches_voice_but_is_not_evidence_until_somebody_says_so() {
        // Specification §7 step 2.
        let default = TrainingConfig::default();
        let warm_up = pair_of(CaptureKind::WarmUp, 0.95, &default);
        assert!(!warm_up.evidence_eligible);
        assert!(!candidate_may_save(&warm_up, &default));
        assert!(warm_up.voice_eligible);

        let counted = TrainingConfig {
            warm_up_is_evidence: true,
            ..TrainingConfig::default()
        };
        let warm_up = pair_of(CaptureKind::WarmUp, 0.95, &counted);
        assert!(warm_up.evidence_eligible);
        assert!(candidate_may_save(&warm_up, &counted));
    }

    #[test]
    fn a_pair_carries_the_eligibility_the_rule_gives_it_and_never_its_own() {
        // The admission rules are one function rather than a condition written
        // out at each capture path — the same property
        // `tests/candidate_voice.rs` pins for the voice store.
        for kind in CaptureKind::ALL {
            for config in [
                TrainingConfig::default(),
                TrainingConfig {
                    warm_up_is_evidence: true,
                    ..TrainingConfig::default()
                },
                TrainingConfig {
                    capture_evidence: false,
                    ..TrainingConfig::default()
                },
            ] {
                let pair = pair_of(*kind, 0.9, &config);
                assert_eq!(
                    pair.evidence_eligible,
                    kinds::evidence_eligible(*kind, &config),
                    "{kind} disagreed with the rule"
                );
                assert_eq!(
                    pair.voice_eligible,
                    kinds::voice_eligible(*kind),
                    "{kind} disagreed with the rule"
                );
            }
        }
    }

    #[test]
    fn a_captured_pair_measures_itself_the_way_the_gates_measure_it() {
        let pair = pair("tq_1", 0.8, FULL_ANSWER);

        assert_eq!(pair.word_count, word_count(FULL_ANSWER));
        assert_eq!(pair.duration_ms, 3_000);
        assert_eq!(pair.speaker, Speaker::Candidate);
        // Certain, and certain because of the channel the audio arrived on.
        assert!((pair.speaker_confidence - 1.0).abs() < f64::EPSILON);
        assert!(pair.answered_by_candidate);
        assert!(!pair.interrupted);
        // A capture arrives unanalysed. The reading is attached by `accept`,
        // one model call after the pair closed, and a pair that never got one
        // waits for a person rather than being filed.
        assert!(pair.analysis.is_none());
        assert!(pair.edit_history.is_empty());
        // Normalised for comparison, never in place of what was said.
        assert_eq!(pair.answer, FULL_ANSWER);
        assert_eq!(pair.normalized_answer, normalize(FULL_ANSWER));
        assert!(!pair.normalized_answer.contains(','));
    }

    #[test]
    fn an_answer_the_interviewer_gave_is_neither_evidence_nor_voice() {
        let pair = ReviewedPair::from_capture(
            PairCapture {
                speaker: Speaker::Interviewer,
                speaker_confidence: 0.8,
                ..capture("tq_1", 0.9, FULL_ANSWER)
            },
            &TrainingConfig::default(),
        );

        assert!(!pair.answered_by_candidate);
        assert!(!pair.voice_eligible);
        assert!((pair.voice_weight - 0.0).abs() < f32::EPSILON);
        assert!(voice_sample_for(
            &pair,
            TrainingMode::Live,
            ReviewStatus::Approved,
            &crate::config::VoiceConfig::default()
        )
        .is_none());
    }

    #[test]
    fn a_session_option_can_switch_evidence_capture_off_without_touching_the_settings() {
        let training = TrainingSession::new();
        let config = TrainingConfig::default();
        assert!(training.effective_config(&config).capture_evidence);

        *training.options.write().unwrap() = TrainingOptions {
            capture_evidence: Some(false),
            ..TrainingOptions::default()
        };
        assert!(!training.effective_config(&config).capture_evidence);
        assert!(!kinds::evidence_eligible(
            CaptureKind::Interview,
            &training.effective_config(&config)
        ));
    }

    #[test]
    fn the_capture_kind_follows_the_mode_unless_the_session_names_one() {
        let training = TrainingSession::new();
        assert_eq!(training.capture_kind(), CaptureKind::Interview);

        training.mode.store(
            TrainingMode::ReadingCalibration.as_index(),
            Ordering::SeqCst,
        );
        assert_eq!(training.capture_kind(), CaptureKind::ReadingCalibration);

        *training.options.write().unwrap() = TrainingOptions {
            capture_kind: Some(CaptureKind::WarmUp),
            ..TrainingOptions::default()
        };
        assert_eq!(training.capture_kind(), CaptureKind::WarmUp);
    }

    #[test]
    fn a_pair_that_is_not_there_cannot_be_mutated() {
        let training = TrainingSession::new();
        assert!(training.mutate("tq_missing", |_| {}).is_none());
    }

    /// A model's reading of a pair, as confident as it comes.
    fn analysis(speaker: Speaker, speaker_confidence: f64) -> PairAnalysis {
        PairAnalysis {
            addresses_question: true,
            complete: true,
            contains_candidate_facts: true,
            evidence_suitable: true,
            voice_suitable: true,
            speaker,
            speaker_confidence,
            ambiguity: None,
            rationale: "The answer names the change and what it measured.".to_owned(),
            category: "Performance".to_owned(),
            confidence: 0.9,
        }
    }

    /// One captured pair, with a model's reading attached.
    fn analysed(confidence: f64, analysis: PairAnalysis) -> ReviewedPair {
        ReviewedPair::from_capture(
            PairCapture {
                analysis: Some(analysis),
                ..capture("tq_1", confidence, FULL_ANSWER)
            },
            &TrainingConfig::default(),
        )
    }

    #[test]
    fn a_pair_costs_one_model_call_for_its_category_and_its_reading() {
        // Design decision D6. Two calls per pair was the shape before this
        // phase: `categorise` for the folder, and nothing at all for the nine
        // other questions specification §7 step 5 asks. A structural test
        // because the failure mode is somebody adding the old call back for
        // convenience, and nothing would break.
        let source = include_str!("session.rs");
        let body = source
            .split_once("pub(super) async fn accept(")
            .expect("the accept method")
            .1;
        let body = &body[..body.find("\n    }").expect("end of the method")];

        assert!(
            body.contains("analysis::analyse("),
            "accepting a pair must read it"
        );
        assert!(
            !body.contains("ingest::categorise("),
            "the analysis returns the folder too; a second call for it is the \
             thing this phase removed"
        );
        assert_eq!(
            body.matches("analysis::analyse(").count(),
            1,
            "one call per pair, not one per question asked of it"
        );
    }

    #[test]
    fn a_pair_no_model_could_read_waits_for_a_person_and_keeps_every_word() {
        // The failure rule, in three parts: never dropped, never filed on its
        // own, never a reason the words are lost.
        let config = TrainingConfig::default();
        let training = TrainingSession::new();

        // What `accept` builds when the analysis call failed: the capture
        // exactly as it was, with nothing attached.
        let (pair, automatic) = training
            .queue_capture(capture("tq_1", 0.99, FULL_ANSWER), &config)
            .expect("an unanalysed pair is still queued");

        assert!(pair.analysis.is_none());
        assert_eq!(training.pairs().len(), 1, "never dropped");
        assert_eq!(pair.answer, FULL_ANSWER, "and never rewritten");

        // `accept` narrows the automatic file by whether an analysis exists, so
        // a confident pairing nobody could read still waits.
        let source = include_str!("session.rs");
        let body = source
            .split_once("pub(super) async fn accept(")
            .expect("the accept method")
            .1;
        let body = &body[..body.find("\n    }").expect("end of the method")];
        assert!(
            body.contains("automatic && pair.analysis.is_some()"),
            "a pair no model could read must not be filed without a person"
        );
        assert!(
            automatic,
            "and the pairing machine's own judgement is unchanged: this is a \
             narrowing at the moment the failure is known, not a rescored pair"
        );

        // And it can still be saved by hand. A failed analysis must never be a
        // reason somebody cannot keep what they said.
        for destination in SaveDestination::ALL {
            assert!(
                admits(*destination, &pair, &config).is_ok(),
                "{destination} must still be available to a reviewer"
            );
        }
    }

    #[test]
    fn a_pair_whose_speaker_is_unclear_is_never_filed_on_its_own() {
        // Specification §17: speaker identity has to be reliable before
        // anything is kept, and §7 step 6 says an ambiguous one is the review
        // case. Confidence in the *pairing* cannot buy past it — a perfectly
        // paired exchange spoken by somebody else is still somebody else's.
        let config = TrainingConfig::default();

        let unclear = [
            analysis(Speaker::Unknown, 0.99),
            analysis(Speaker::Interviewer, 0.99),
            analysis(Speaker::Candidate, config.min_speaker_confidence - 0.01),
        ];

        for reading in unclear {
            for confidence in [0.0, 0.5, 0.9, 1.0] {
                let pair = analysed(confidence, reading.clone());
                assert!(
                    !candidate_may_save(&pair, &config),
                    "{:?} at {confidence} must wait for a person",
                    reading.speaker
                );
                let refusal = admits(SaveDestination::Auto, &pair, &config)
                    .expect_err("and it must be refused at the vault too");
                assert!(
                    refusal
                        .to_string()
                        .ends_with("Please review the speaker before saving it."),
                    "in the words specification §15 asks for: {refusal}"
                );
                assert!(refusal
                    .to_string()
                    .contains("We are not sure who said this."));
            }
        }

        // The same pair, read as the candidate's, files itself as it always did.
        let clear = analysed(0.9, analysis(Speaker::Candidate, 0.95));
        assert!(candidate_may_save(&clear, &config));
        assert!(admits(SaveDestination::Auto, &clear, &config).is_ok());
    }

    #[test]
    fn correcting_the_speaker_takes_a_pair_out_of_both_stores_and_back() {
        // Specification §7 step 6. The correction a reviewer is asked for, and
        // the whole of what it decides: an answer the interviewer gave is
        // neither this candidate's knowledge nor their voice, and one corrected
        // back is both again — with exactly the weight it had.
        let config = TrainingConfig::default();
        let mut pair = pair("tq_1", 0.9, FULL_ANSWER);
        let weight = pair.voice_weight;
        assert!(pair.evidence_eligible && pair.voice_eligible && weight > 0.0);

        pair.speaker = Speaker::Interviewer;
        pair.speaker_confidence = 1.0;
        pair.settle_eligibility(TrainingMode::Live, &config);

        assert!(!pair.evidence_eligible, "not this candidate's knowledge");
        assert!(!pair.voice_eligible, "and not their voice");
        assert!((pair.voice_weight - 0.0).abs() < f32::EPSILON);
        assert!(!candidate_may_save(&pair, &config));
        assert!(voice_sample_for(
            &pair,
            TrainingMode::Live,
            ReviewStatus::Approved,
            &crate::config::VoiceConfig::default()
        )
        .is_none());
        for destination in SaveDestination::ALL {
            assert!(
                admits(*destination, &pair, &config).is_err(),
                "{destination} must be refused for an answer the interviewer gave"
            );
        }

        pair.speaker = Speaker::Candidate;
        pair.settle_eligibility(TrainingMode::Live, &config);

        assert!(pair.evidence_eligible && pair.voice_eligible);
        assert!(
            (pair.voice_weight - weight).abs() < f32::EPSILON,
            "restored to what it weighed, not to some floor"
        );
        assert!(candidate_may_save(&pair, &config));
        for destination in SaveDestination::ALL {
            assert!(
                admits(*destination, &pair, &config).is_ok(),
                "{destination}"
            );
        }
    }

    #[test]
    fn a_reviewer_can_refuse_a_pair_as_a_voice_lesson_and_change_their_mind() {
        // Specification §7 step 6's "exclude from voice", at the pair. It
        // narrows and never widens: saying yes to a capture that may not teach
        // voice at all leaves it exactly as ineligible as it was.
        let config = TrainingConfig::default();
        let mut pair = pair("tq_1", 0.9, FULL_ANSWER);

        pair.voice_approved = Some(false);
        pair.settle_eligibility(TrainingMode::Live, &config);
        assert!(!pair.voice_eligible);
        assert!(
            pair.evidence_eligible,
            "refusing to teach a voice is not refusing the knowledge"
        );
        assert!(admits(SaveDestination::VoiceOnly, &pair, &config).is_err());
        assert!(admits(SaveDestination::EvidenceOnly, &pair, &config).is_ok());

        pair.voice_approved = Some(true);
        pair.settle_eligibility(TrainingMode::Live, &config);
        assert!(pair.voice_eligible && pair.voice_weight > 0.0);

        // And a yes cannot reach past the rules above it.
        let mut theirs = ReviewedPair::from_capture(
            PairCapture {
                speaker: Speaker::Interviewer,
                ..capture("tq_2", 0.9, FULL_ANSWER)
            },
            &config,
        );
        theirs.voice_approved = Some(true);
        theirs.settle_eligibility(TrainingMode::Live, &config);
        assert!(
            !theirs.voice_eligible,
            "approving somebody else's words does not make them the candidate's"
        );
    }

    #[test]
    fn a_correction_is_recorded_without_being_called_a_rewrite() {
        // `edited` means the wording was changed, and it has consequences:
        // `voice_source` re-attributes an edited sample, and the vault note is
        // filed as `Edited`. Saying who spoke, or which folder it belongs in,
        // changes neither the words nor whose they are.
        let mut pair = pair("tq_1", 0.9, FULL_ANSWER);
        pair.record_correction(PairEditRecord {
            at_ms: 1,
            question: None,
            answer: None,
            category: Some("Leadership".to_owned()),
            tags: None,
            speaker: Some(Speaker::Candidate),
        });

        assert!(!pair.edited, "a review decision is not a rewrite");
        assert_eq!(pair.edit_history.len(), 1, "and it is still recorded");
        assert_eq!(pair.answer, FULL_ANSWER);
        assert_eq!(pair.original_answer, FULL_ANSWER);
    }

    #[test]
    fn there_is_nothing_to_save_when_the_transcript_left_no_words() {
        // Specification §17's second gate. An answer that normalises to nothing
        // is not a short answer, it is a transcription that failed — and filing
        // it puts an empty note in somebody's vault under a real question.
        let config = TrainingConfig::default();
        let empty = pair("tq_1", 0.99, " -- ... -- ");

        assert!(!transcript_usable(&empty));
        assert!(!candidate_may_save(&empty, &config));
        for destination in SaveDestination::ALL {
            let refusal = admits(*destination, &empty, &config).expect_err("{destination}");
            assert_eq!(refusal.kind(), "validation");
        }
        assert!(transcript_usable(&pair("tq_2", 0.99, FULL_ANSWER)));
    }

    #[test]
    fn a_saved_pair_carries_the_reasons_the_score_was_what_it_was() {
        // What makes a decision reviewable: the terms, not the total. A pair
        // that did not come from the live pairing machine says so with `None`
        // rather than with four numbers that measured nothing.
        let breakdown = crate::training::pairing::ConfidenceBreakdown {
            total: 0.85,
            reading: 0.60,
            completeness: 0.15,
            length: 0.0,
            uninterrupted: 0.10,
        };
        let scored = ReviewedPair::from_capture(
            PairCapture {
                confidence_breakdown: Some(breakdown),
                ..capture("tq_1", 0.85, FULL_ANSWER)
            },
            &TrainingConfig::default(),
        );

        assert_eq!(scored.confidence_breakdown, Some(breakdown));
        assert!(
            pair("tq_2", 0.9, FULL_ANSWER)
                .confidence_breakdown
                .is_none(),
            "a number that did not come from the scorer has no breakdown"
        );
    }

    #[test]
    fn a_reviewers_choice_of_subject_is_the_one_that_is_used() {
        // The vault names folders in its own vocabulary and voice counts in a
        // coarser one, so the pair carries both. Deriving the second from the
        // first would put a reviewer's choice back through a keyword table.
        let pair = pair("tq_1", 0.9, FULL_ANSWER);
        assert_eq!(
            pair.voice_category,
            crate::voice::category_from_label("Performance")
        );

        // And the folder a correction writes can file a note but never promote
        // one out of the folder that marks it as captured speech.
        for category in crate::voice::VoiceCategory::ALL {
            let folder = crate::ingest::categorise::sanitise(category.label());
            assert!(!folder.is_empty(), "{category}");
            assert!(
                !folder.contains(['/', '\\', ':']) && !folder.contains(".."),
                "{category} produced {folder}"
            );
        }
    }
}
