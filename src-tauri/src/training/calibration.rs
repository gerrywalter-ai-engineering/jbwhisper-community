//! Working through a set of scripts, one capture at a time.
//!
//! A calibration session is an ordinary [`TrainingSession`] with the questions
//! coming from [`super::scripts`] instead of from an interviewer. That is the
//! whole of the difference, and it is deliberate: the same pairing machine
//! collects the answer, the same queue holds it, the same measurements are
//! taken from it, and the same voice store learns from it. A second capture
//! path would be a second place for the rules about what a capture may become
//! to be got wrong.
//!
//! ```text
//!   start_calibration ─► arm script 1 ─┐
//!                                      │  microphone ─► pairing machine
//!   calibration_advance ◄──────────────┘
//!         │ close the capture, measure it, keep it for voice only
//!         └─► arm the next script … or stop the session
//! ```
//!
//! Three things differ from a live session, and each is here because the
//! candidate is reading rather than conversing.
//!
//! **The step ends by hand.** Somebody reading a passage aloud stops at every
//! full stop; the settle timer would close the capture three sentences in.
//! [`TrainingSession::closes_by_hand`] holds it open until Next is pressed.
//!
//! **The capture is never evidence and is kept anyway.** It goes to the voice
//! profile through [`SaveDestination::VoiceOnly`] — the candidate is not asked
//! to review a passage they were handed and read out, and without that
//! destination a calibration would capture and then teach nothing at all.
//!
//! **The category is known rather than asked.** We wrote the passage, so a
//! model call to discover what it is about would be a call spent on nothing.
//! That is not a semantic decision taken by a table; it is a property of
//! shipped content, declared where the content is.

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager as _};

use crate::config::AppConfig;
use crate::error::{AppError, Result};
use crate::ingest::training::{self, ReviewStatus};
use crate::state::AppState;
use crate::training::kinds::Speaker;
use crate::training::pairing::PairCandidate;
use crate::training::scripts::{self, CalibrationKind, CalibrationScript};
use crate::training::session::{PairCapture, SaveDestination, TrainingSession};
use crate::training::store::TrainingStore;
use crate::training::{comparison, pace};
use crate::voice::{SpeechPace, VoiceSampleSource, VoiceStore};

/// What one finished script produced.
///
/// Measurements, and not a verdict. Specification §4.1 is explicit that a
/// product must not tell somebody they are a poor communicator, and every
/// number here is descriptive: this is how quickly you read it, this is how
/// much of it arrived, this is what you did to it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CalibrationResult {
    pub script_id: String,
    /// Verbatim. Nothing in the training path improves what somebody said.
    pub spoken: String,
    pub duration_ms: u64,
    pub words_per_minute: f32,
    pub pause_count: usize,
    pub mean_pause_ms: u64,
    /// Reading: how much of the source was actually spoken, 0..=1.
    pub coverage: f32,
    pub omissions: usize,
    pub additions: usize,
    /// Paraphrase: spoken words ÷ source words. Below one is compression.
    pub compression: f32,
    /// Named transformations, from a model. Empty when the call failed, which
    /// costs the naming and never the capture.
    pub patterns: Vec<String>,
}

/// What a whole calibration came to.
///
/// The reason this exists at all: [`CalibrationStep`] carries the measurement of
/// the step *before* it, and the last passage of a set has no step after it — so
/// the reading that finishes a run would be measured, saved, and never shown.
///
/// It is also what specification §4.1 and §13 phase B ask for at the end of a
/// first calibration: this is what your voice profile now knows, and how much of
/// it came from what you just did. Read from the session file rather than from
/// memory, so somebody who switches tabs, or comes back a week later, sees the
/// same thing.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CalibrationSummary {
    pub session_id: String,
    pub kind: CalibrationKind,
    /// One entry per passage that was actually spoken, in the order they were
    /// read.
    pub results: Vec<CalibrationResult>,
    /// The profile's pace as it now stands. `None` when nothing measurable came
    /// through — four zeroes are not a measurement.
    pub pace: Option<SpeechPace>,
    /// How much of the voice profile is believed, 0..=1.
    pub profile_confidence: f32,
    /// Samples this session actually put in the profile.
    ///
    /// Counted from the profile rather than from `results`, because a passage
    /// too short to show a shape is measured and then refused by
    /// [`crate::voice::store::admit`] — and telling somebody five samples were
    /// added when four were is the kind of small lie that makes a readout
    /// worthless.
    pub voice_samples_added: usize,
}

/// The most recent calibration, whatever became of it.
///
/// The newest calibration session on disk rather than the newest *finished*
/// one: a run somebody abandoned halfway is still the last thing they did, and
/// the passages they did read are still in their profile. `None` when they have
/// never calibrated.
pub fn latest_summary(store: &TrainingStore, voice: &VoiceStore) -> Option<CalibrationSummary> {
    let reference = store
        .sessions()
        .into_iter()
        .find(|session| session.mode.calibration_kind().is_some())?;
    let stored = store
        .read(&reference.id)
        .inspect_err(|error| {
            tracing::warn!(
                target: "training",
                %error,
                id = %reference.id,
                "the last calibration session could not be read"
            );
        })
        .ok()?;
    let kind = stored.mode.calibration_kind()?;

    let profile = voice.profile();
    let source = match kind {
        CalibrationKind::Reading => VoiceSampleSource::ReadingCalibration,
        CalibrationKind::Paraphrase => VoiceSampleSource::ParaphraseCalibration,
    };
    // Samples of this calibration's own source, created no earlier than the
    // session was. Wall clock on both sides — the stored session's start and the
    // sample's creation are both epoch milliseconds.
    let voice_samples_added = profile
        .examples
        .iter()
        .filter(|example| example.source == source && example.created_at_ms >= stored.started_at_ms)
        .count();

    Some(CalibrationSummary {
        session_id: stored.id,
        kind,
        results: stored.calibration,
        pace: profile.pace,
        profile_confidence: profile.confidence,
        voice_samples_added,
    })
}

/// Where the candidate is in the set.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CalibrationStep {
    /// Position in the set, from zero.
    pub index: usize,
    pub total: usize,
    pub script: CalibrationScript,
    /// What the step before this one measured, when there was one and it
    /// produced anything.
    pub previous: Option<CalibrationResult>,
}

/// One calibration set being worked through.
///
/// Pure bookkeeping: which script is armed, what the last one measured, and
/// everything measured so far. Driving it — arming the pairing machine, closing
/// a capture, saving it — is [`TrainingSession`]'s, below.
#[derive(Debug, Clone)]
pub struct CalibrationRun {
    kind: CalibrationKind,
    scripts: Vec<CalibrationScript>,
    index: usize,
    /// The step just finished, which the next step carries.
    previous: Option<CalibrationResult>,
    /// Every result so far, oldest first, for the session file.
    results: Vec<CalibrationResult>,
}

impl CalibrationRun {
    /// Open a set. `None` when the kind ships no scripts, which a unit test
    /// makes sure never happens.
    pub fn new(kind: CalibrationKind) -> Option<Self> {
        let scripts = scripts::scripts(kind);
        if scripts.is_empty() {
            return None;
        }
        Some(Self {
            kind,
            scripts,
            index: 0,
            previous: None,
            results: Vec::new(),
        })
    }

    pub const fn kind(&self) -> CalibrationKind {
        self.kind
    }

    /// The script the candidate is on.
    pub fn current(&self) -> Option<&CalibrationScript> {
        self.scripts.get(self.index)
    }

    /// Where they are, for a panel that has just been re-attached.
    pub fn step(&self) -> Option<CalibrationStep> {
        Some(CalibrationStep {
            index: self.index,
            total: self.scripts.len(),
            script: self.current()?.clone(),
            previous: self.previous.clone(),
        })
    }

    /// Everything measured so far.
    pub fn results(&self) -> &[CalibrationResult] {
        &self.results
    }

    /// Record what the current script produced, and move on.
    ///
    /// Returns whether there is another script. `result` is `None` when the
    /// candidate advanced without saying anything, which is allowed — skipping
    /// a passage is their decision — and the next step then carries no previous
    /// result rather than the one before it, which would be a measurement of
    /// the wrong passage.
    pub fn advance(&mut self, result: Option<CalibrationResult>) -> bool {
        if let Some(result) = result.clone() {
            self.results.push(result);
        }
        self.previous = result;
        self.index += 1;
        self.index < self.scripts.len()
    }
}

impl TrainingSession {
    /// Begin a calibration set and put the first script in front of the
    /// candidate.
    ///
    /// Called once the stream is up, so the microphone is already being
    /// transcribed when the passage appears — otherwise the first sentence of
    /// the first passage is the one that is always lost.
    pub async fn start_calibration(&self, app: &AppHandle, kind: CalibrationKind) -> Result<()> {
        let run = CalibrationRun::new(kind).ok_or_else(|| {
            AppError::internal(format!("no {kind} calibration scripts are shipped"))
        })?;
        let script = run
            .current()
            .ok_or_else(|| AppError::internal("a calibration set with no first script"))?
            .clone();

        let config = app.state::<AppState>().config().await;
        // The run is published before the script is armed: the moment it exists
        // the ticker stops closing captures on its own, and arming first would
        // leave a window in which the settle timer owns the first passage.
        *self
            .calibration
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(run);
        // The script's own text as the question, because every reading passage
        // shares one instruction and the pairing machine refuses a second pair
        // for a question it has already captured — arming with the instruction
        // would silently drop passages two through five.
        self.arm(&config, script.prompt(), 1).await;

        tracing::info!(
            target: "training",
            kind = kind.as_str(),
            script = %script.id,
            "calibration started"
        );
        self.publish_status(app).await;
        Ok(())
    }

    /// Where the candidate is, without moving them.
    ///
    /// The renderer's tab panels unmount, so a session has to be re-attachable
    /// mid-passage: this is the same step [`Self::calibration_advance`] last
    /// returned, and asking for it changes nothing.
    pub fn calibration_state(&self) -> Option<CalibrationStep> {
        self.calibration
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(CalibrationRun::step)
    }

    /// Close the current capture, measure it, and arm the next script.
    ///
    /// `None` when the set is finished. The caller stops the session then —
    /// that is [`crate::ipc::calibration_advance`], because stopping training
    /// also closes the stream it opened and detaches the billing clock, and
    /// neither of those is this type's business.
    pub async fn calibration_advance(&self, app: &AppHandle) -> Result<Option<CalibrationStep>> {
        let (kind, script) = {
            let run = self
                .calibration
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let run = run
                .as_ref()
                .ok_or_else(|| AppError::validation("no calibration is running"))?;
            (
                run.kind(),
                run.current()
                    .ok_or_else(|| AppError::validation("this calibration has finished"))?
                    .clone(),
            )
        };

        let state = app.state::<AppState>();
        let config = state.config().await;

        // Closed here rather than by the ticker, which has been standing off
        // since the run began.
        let closed = {
            let mut pairing = self
                .pairing
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pairing.finish(&config.training)
        };

        let result = if let Some(candidate) = closed {
            self.keep(app, candidate, &script, kind, &config).await
        } else {
            // Nothing was said. A skipped passage, or a microphone that heard
            // nothing — either way there is no measurement, and the next step
            // must not carry the last one's.
            tracing::info!(
                target: "training",
                script = %script.id,
                "nothing was said for this passage"
            );
            None
        };

        let next = {
            let mut run = self
                .calibration
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(run) = run.as_mut() else {
                return Err(AppError::validation("no calibration is running"));
            };
            let more = run.advance(result);
            self.record_results(run.results());
            if more {
                run.step()
            } else {
                None
            }
        };

        let Some(step) = next else {
            tracing::info!(target: "training", kind = kind.as_str(), "calibration finished");
            return Ok(None);
        };
        self.arm(&config, step.script.prompt(), step.index as u64 + 1)
            .await;
        self.publish_status(app).await;
        Ok(Some(step))
    }

    /// Turn a closed calibration capture into a kept sample and a measurement.
    async fn keep(
        &self,
        app: &AppHandle,
        candidate: PairCandidate,
        script: &CalibrationScript,
        kind: CalibrationKind,
        config: &AppConfig,
    ) -> Option<CalibrationResult> {
        let session = self.session_name().await;
        let training_config = self.effective_config(&config.training);
        let spoken = candidate.answer.clone();

        let capture = PairCapture {
            id: training::entry_id(&session, candidate.question_revision, &candidate.question),
            revision: candidate.question_revision,
            question: candidate.question,
            answer: candidate.answer,
            // Known, because we wrote the passage. Only ever used to shelve the
            // voice example: a calibration never reaches the vault, so it never
            // needs a folder.
            category: script.category().to_owned(),
            tags: Vec::new(),
            asked_by: None,
            started_at_ms: candidate.started_at_ms,
            ended_at_ms: candidate.ended_at_ms,
            confidence: candidate.confidence,
            confidence_breakdown: Some(candidate.confidence_breakdown),
            close_reason: candidate.close_reason,
            transcript: candidate.transcript,
            mode: self.mode(),
            capture_kind: self.capture_kind(),
            // The microphone channel, as in every live mode.
            speaker: Speaker::Candidate,
            speaker_confidence: 1.0,
            interrupted: candidate.interrupted,
            // A passage read aloud raises none of the questions an analysis
            // asks. Whether it contains this person's own facts is answered by
            // the fact that we wrote it, and a model call to say so would be
            // one paid for on every passage of every calibration set.
            analysis: None,
        };

        let (pair, _) = self.queue_capture(capture, &training_config)?;

        // Kept before anything is asked of a model, so a failed naming call
        // cannot cost the recording. The vault is not involved and cannot be:
        // `evidence_eligible` refuses this capture kind whatever is asked for.
        if let Err(error) = self
            .save(
                app,
                &pair.id,
                ReviewStatus::Approved,
                SaveDestination::VoiceOnly,
            )
            .await
        {
            tracing::warn!(
                target: "training",
                %error,
                script = %script.id,
                "could not keep that passage for the voice profile"
            );
        }
        self.publish_pair(app, &pair.id);

        let measured = pace::measure(&pair.transcript, pair.started_at_ms, pair.ended_at_ms);
        let reading = comparison::compare_reading(&script.text, &spoken);
        let patterns = match kind {
            // A reading is a string measurement and a model would only be
            // guessing at what the alignment already says.
            CalibrationKind::Reading => Vec::new(),
            // Specification §4.6: naming a transformation is a judgement about
            // meaning, so it comes from a model. After the write, never before.
            CalibrationKind::Paraphrase => {
                comparison::transformation_patterns(
                    &app.state::<AppState>().llm,
                    config,
                    &app.state::<AppState>().secrets,
                    &script.text,
                    &spoken,
                )
                .await
            }
        };

        Some(CalibrationResult {
            script_id: script.id.clone(),
            spoken: spoken.clone(),
            duration_ms: pair.duration_ms,
            words_per_minute: measured.map_or(0.0, |measured| measured.pace.words_per_minute),
            pause_count: measured.map_or(0, |measured| measured.pause_count),
            mean_pause_ms: measured.map_or(0, |measured| measured.pace.mean_pause_ms),
            coverage: reading.coverage,
            omissions: reading.omissions,
            additions: reading.additions,
            compression: comparison::compression(script.words, &spoken),
            patterns,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(script_id: &str) -> CalibrationResult {
        CalibrationResult {
            script_id: script_id.to_owned(),
            spoken: "A reliable system is not only one that works.".to_owned(),
            duration_ms: 8_000,
            words_per_minute: 140.0,
            pause_count: 1,
            mean_pause_ms: 600,
            coverage: 0.9,
            omissions: 2,
            additions: 0,
            compression: 0.8,
            patterns: Vec::new(),
        }
    }

    #[test]
    fn a_run_starts_on_the_first_script_and_knows_how_many_there_are() {
        let run = CalibrationRun::new(CalibrationKind::Reading).expect("scripts ship");
        let step = run.step().expect("a first step");

        assert_eq!(step.index, 0);
        assert_eq!(step.total, scripts::scripts(CalibrationKind::Reading).len());
        assert_eq!(step.script.id, "read_neutral");
        assert!(step.previous.is_none(), "nothing has been measured yet");
    }

    #[test]
    fn every_shipped_kind_can_actually_be_run() {
        for kind in CalibrationKind::ALL {
            let run = CalibrationRun::new(*kind).expect("a set for every kind");
            assert_eq!(run.kind(), *kind);
            assert!(run.current().is_some());
        }
    }

    #[test]
    fn advancing_carries_the_last_measurement_and_stops_at_the_end() {
        let mut run = CalibrationRun::new(CalibrationKind::Paraphrase).expect("scripts ship");
        let total = run.step().expect("a step").total;
        assert_eq!(total, 2);

        assert!(run.advance(Some(result("para_cache"))), "one more to go");
        let step = run.step().expect("a second step");
        assert_eq!(step.index, 1);
        assert_eq!(
            step.previous
                .as_ref()
                .map(|result| result.script_id.as_str()),
            Some("para_cache"),
            "the step carries what the one before it measured"
        );

        assert!(
            !run.advance(Some(result("para_experience"))),
            "the set is finished"
        );
        assert!(run.step().is_none(), "and there is nothing to show");
        assert_eq!(run.results().len(), 2, "both are kept for the session file");
    }

    /// A finished calibration session on disk, with what it measured.
    fn stored_session(
        store: &TrainingStore,
        id: &str,
        mode: crate::training::session::TrainingMode,
        started_at_ms: u64,
        results: Vec<CalibrationResult>,
    ) {
        let writer = store
            .begin(&crate::training::store::StoredSession {
                version: crate::training::store::SESSION_VERSION,
                id: id.to_owned(),
                name: id.to_owned(),
                mode,
                capture_kind: mode.default_capture_kind(),
                started_at_ms,
                ended_at_ms: None,
                captured: 0,
                saved: 0,
                pending: 0,
                rejected: 0,
                language: Some("en".to_owned()),
                config: crate::config::TrainingConfig::default(),
                options: crate::training::session::TrainingOptions::default(),
                calibration: Vec::new(),
                profile_before: None,
                profile_after: None,
                improvements: Vec::new(),
                drill: None,
            })
            .expect("opened");
        writer
            .update(|session| {
                session.calibration = results;
                session.ended_at_ms = Some(started_at_ms + 60_000);
            })
            .expect("updated");
    }

    #[test]
    fn the_summary_carries_the_last_passage_that_a_step_could_not() {
        // The whole reason `CalibrationSummary` exists: a step carries the
        // measurement of the one before it, so the reading that finishes a set
        // is measured, saved, and otherwise never shown to anybody.
        let temporary = tempfile::tempdir().expect("temp dir");
        let store = TrainingStore::new(temporary.path().join("training"), "sessions");
        let voice = VoiceStore::open(temporary.path().join("voice"));
        let config = crate::config::VoiceConfig::default();

        assert!(
            latest_summary(&store, &voice).is_none(),
            "nothing is claimed before anybody has calibrated"
        );

        // An ordinary training session, and then a calibration after it.
        stored_session(
            &store,
            "monday",
            crate::training::session::TrainingMode::Live,
            2_000,
            Vec::new(),
        );
        stored_session(
            &store,
            "tuesday",
            crate::training::session::TrainingMode::ReadingCalibration,
            1_000,
            vec![result("read_neutral"), result("read_leadership")],
        );

        voice
            .add_sample(
                crate::voice::sample(
                    crate::voice::VoiceCategory::General,
                    "A reliable system is not only one that works under normal conditions.",
                    "A reliable system is not only one that works under normal conditions, it \
                     should also fail predictably and recover without creating a second problem.",
                    VoiceSampleSource::ReadingCalibration,
                    0.9,
                ),
                &config,
            )
            .expect("admitted");
        voice
            .record_pace(SpeechPace {
                words_per_minute: 138.0,
                pause_frequency_per_minute: 5.0,
                mean_pause_ms: 700,
                typical_answer_ms: 41_000,
                turn_taking_delay_ms: 800,
                samples: 2,
            })
            .expect("measured");

        let summary = latest_summary(&store, &voice).expect("a calibration was run");
        assert_eq!(
            summary.session_id, "tuesday",
            "the calibration, not the interview"
        );
        assert_eq!(summary.kind, CalibrationKind::Reading);
        assert_eq!(summary.results.len(), 2);
        assert_eq!(
            summary.results[1].script_id, "read_leadership",
            "including the one no step could carry"
        );
        assert_eq!(summary.pace.map(|pace| pace.samples), Some(2));
        assert_eq!(
            summary.voice_samples_added, 1,
            "counted from the profile, because a passage too short to show a shape is refused"
        );
    }

    #[test]
    fn a_passage_nobody_read_leaves_the_next_step_carrying_nothing() {
        // The alternative is worse than showing nothing: the next step would
        // carry the measurement of a different passage, under a heading that
        // says it is this one's.
        let mut run = CalibrationRun::new(CalibrationKind::Reading).expect("scripts ship");
        assert!(run.advance(Some(result("read_neutral"))));
        assert!(run.advance(None), "skipped");

        let step = run.step().expect("a third step");
        assert_eq!(step.index, 2);
        assert!(step.previous.is_none());
        assert_eq!(run.results().len(), 1, "only what was actually measured");
    }
}
