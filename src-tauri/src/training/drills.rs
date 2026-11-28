//! The three drills, and what each one measures.
//!
//! Specification §9.4–§9.6. A drill is an ordinary [`TrainingSession`] working
//! through one question several times over, and the variable is not the
//! subject — it is the constraint the candidate is answering under.
//!
//! ```text
//!   concision  same question, 20s ─► 45s ─► 90s      how this person sounds at three lengths
//!   depth      same question, recruiter ─► senior ─► architect
//!                                                    density moved, voice unchanged
//!   challenge  the question, then pressure applied to what they said
//! ```
//!
//! **Codes and numbers, not sentences.** A step carries the limit in seconds,
//! the audience, and the pressure, and the renderer turns those into the words
//! the candidate reads — the same division every phase since the first has
//! kept. The one string here is [`DrillStep::question`], which is content
//! rather than instruction.
//!
//! **The challenge question comes from a model.** A challenge is a question
//! put to a candidate, and standing rule 11 does not have an exception for a
//! hard one: [`super::followup::challenge`] writes it, given the answer it is
//! pushing on and the pressure to apply. The other two drills ask the same
//! question three times, so there is nothing to generate after the first.
//!
//! **Nothing here scores anybody.** [`DrillResult`] is a duration, a word
//! count, a rate and a density, plus whether a stated limit was met. §9.4 says
//! in as many words that the purpose is not psychological scoring, and §4.1
//! forbids telling somebody they are a poor communicator — so a drill reports
//! what happened and never what it was worth.

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager as _};

use crate::error::{AppError, Result};
use crate::macros::string_enum;
use crate::state::AppState;

use super::followup::{self, FollowUpRequest};
use super::pairing::PairCandidate;
use super::questions::{SelectionReason, TrainingQuestion};
use super::readiness::fingerprint;
use super::session::TrainingSession;

/// The three lengths of specification §9.5.
///
/// Short enough to force the conclusion first, long enough to leave room for
/// an example, and long enough again for the whole shape of an explanation.
/// Not configurable: they are the specification's own numbers, and a profile
/// learned at 25/50/100 seconds would not be comparable with anybody else's.
const CONCISION_SECONDS: [u32; 3] = [20, 45, 90];

/// How many challenges follow the opening answer of a challenge drill.
///
/// Three is a drill; six would be an interrogation, and §9.4 is about learning
/// how somebody communicates rather than about how long they last.
const CHALLENGES: usize = 3;

string_enum! {
    /// Which drill this is.
    DrillKind {
        /// The same question at three lengths. Specification §9.5.
        Concision => "concision",
        /// The same question for three audiences. Specification §9.6.
        Depth => "depth",
        /// Realistic pressure applied to what was said. Specification §9.4.
        Challenge => "challenge",
    }
}

string_enum! {
    /// Who the answer is being explained to.
    ///
    /// Specification §9.6's own three, in its own order. The point of the
    /// ladder is control over technical density *without changing the voice* —
    /// the same person, explaining the same thing, to rooms that need
    /// different amounts of the mechanism.
    DrillAudience {
        Recruiter => "recruiter",
        SeniorEngineer => "senior_engineer",
        Architect => "architect",
    }
}

string_enum! {
    /// What makes the next question harder to answer.
    ///
    /// Specification §9.4's own six. A code the renderer explains and the
    /// question generator applies; nothing here is a judgement about the
    /// person answering.
    DrillPressure {
        /// Cut in part-way and take the question elsewhere.
        Interruption => "interruption",
        /// Say plainly that one claim did not land.
        Skepticism => "skepticism",
        /// Add a requirement that contradicts what they just described.
        ConflictingRequirement => "conflicting_requirement",
        /// Ask for the step they skipped.
        MoreDetail => "more_detail",
        /// Ask for the same thing again, much shorter.
        Shorter => "shorter",
        /// Ask for something that actually happened, with the specifics.
        ConcreteExample => "concrete_example",
    }
}

/// What one finished drill step produced.
///
/// Measurements, and not a verdict — the same discipline
/// [`super::calibration::CalibrationResult`] keeps. `within_limit` is the
/// closest this comes to a judgement and it is still a fact: the step named a
/// number of seconds, and the answer either finished inside it or did not.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DrillResult {
    /// Which step of the drill this measured, from zero.
    pub step: usize,
    pub duration_ms: u64,
    pub words: usize,
    /// Whether the answer finished inside the step's limit. `None` when the
    /// step set none, which is every depth and challenge step.
    pub within_limit: Option<bool>,
    pub words_per_minute: f32,
    /// Terminology as a share of the vocabulary, `0..=1`, measured by the same
    /// extractor the voice profile is built with. The number specification
    /// §9.6 exists to move.
    pub technical_density: f32,
}

/// Where the candidate is in the drill.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DrillStep {
    /// Position in the drill, from zero.
    pub index: usize,
    pub total: usize,
    pub kind: DrillKind,
    /// The wording to put in front of the candidate. The subject for a
    /// concision or depth drill, and the challenge itself for a challenge one.
    pub question: String,
    /// The limit in seconds. Concision only.
    pub seconds: Option<u32>,
    /// Who to explain it to. Depth only.
    pub audience: Option<DrillAudience>,
    /// What is being applied. Challenge only, and absent on its opening step:
    /// there is nothing to push on until something has been said.
    pub pressure: Option<DrillPressure>,
    /// What the step before this one measured, when there was one and it
    /// produced anything.
    pub previous: Option<DrillResult>,
}

/// One step of a drill, as it was set up.
///
/// The plan without the bookkeeping: what was asked, under what constraint,
/// and where in the drill it came. Paired with a [`DrillResult`] by
/// [`DrillResult::step`], so a step somebody skipped has a plan and no result
/// rather than a result full of zeroes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DrillStepPlan {
    pub index: usize,
    /// The wording that was put in front of the candidate. Empty for a
    /// challenge step nobody reached, which has no wording until a model
    /// writes it.
    pub question: String,
    pub seconds: Option<u32>,
    pub audience: Option<DrillAudience>,
    pub pressure: Option<DrillPressure>,
}

/// What a whole drill came to.
///
/// The reason this exists is the reason
/// [`super::calibration::CalibrationSummary`] does, and it is the same hole:
/// [`DrillStep`] carries the measurement of the step *before* it, so the
/// answer that finishes a drill is measured, filed, and never shown. A
/// concision drill is *about* comparing three lengths — losing the third
/// measurement takes the exercise apart.
///
/// Read back from the session file rather than from memory, so it survives the
/// panel unmounting, the session stopping, and the application restarting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DrillSummary {
    pub session_id: String,
    pub kind: DrillKind,
    /// The subject the drill was worked through on.
    pub question: String,
    /// Every step, in order, whether or not it was answered.
    pub steps: Vec<DrillStepPlan>,
    /// One entry per step that produced anything, in the order they were
    /// given. [`DrillResult::step`] says which plan each belongs to.
    pub results: Vec<DrillResult>,
}

/// The most recent drill, whatever became of it.
///
/// The newest drill session on disk rather than the newest *finished* one: a
/// drill somebody abandoned halfway is still the last thing they did, and the
/// steps they did answer are still measured. `None` when they have never
/// drilled.
pub fn latest_summary(store: &super::store::TrainingStore) -> Option<DrillSummary> {
    let reference = store
        .sessions()
        .into_iter()
        .find(|session| session.mode == super::session::TrainingMode::Drill)?;
    store
        .read(&reference.id)
        .inspect_err(|error| {
            tracing::warn!(
                target: "training",
                %error,
                id = %reference.id,
                "the last drill session could not be read"
            );
        })
        .ok()?
        .drill
}

/// One step, as planned before it is put in front of anybody.
#[derive(Debug, Clone)]
struct Planned {
    seconds: Option<u32>,
    audience: Option<DrillAudience>,
    pressure: Option<DrillPressure>,
    /// The wording. Known up front for a concision or depth drill — it is the
    /// same question three times — and `None` for a challenge, which cannot
    /// exist before there is an answer to push on.
    question: Option<TrainingQuestion>,
}

/// One drill being worked through.
///
/// Pure bookkeeping, like [`super::calibration::CalibrationRun`] and
/// [`super::guided::GuidedRun`]: what is armed, what the last step measured,
/// and what is left. Driving it — arming the pairing machine, closing a
/// capture, generating the next challenge — is [`TrainingSession`]'s.
///
/// [`TrainingSession`]: super::session::TrainingSession
#[derive(Debug, Clone)]
pub struct DrillRun {
    kind: DrillKind,
    /// The subject. Every step of a concision or depth drill is this question;
    /// every challenge is about the answer somebody gave to it.
    base: TrainingQuestion,
    plan: Vec<Planned>,
    index: usize,
    /// The step just finished, which the next step carries.
    previous: Option<DrillResult>,
    /// Every result so far, oldest first.
    results: Vec<DrillResult>,
}

impl DrillRun {
    /// Lay out a drill on one question.
    pub fn new(kind: DrillKind, base: TrainingQuestion) -> Self {
        let plan = match kind {
            DrillKind::Concision => CONCISION_SECONDS
                .iter()
                .map(|seconds| Planned {
                    seconds: Some(*seconds),
                    audience: None,
                    pressure: None,
                    question: Some(base.clone()),
                })
                .collect(),
            DrillKind::Depth => DrillAudience::ALL
                .iter()
                .map(|audience| Planned {
                    seconds: None,
                    audience: Some(*audience),
                    pressure: None,
                    question: Some(base.clone()),
                })
                .collect(),
            DrillKind::Challenge => {
                // The question first, because a challenge is applied to an
                // answer and there is not one yet.
                let mut plan = vec![Planned {
                    seconds: None,
                    audience: None,
                    pressure: None,
                    question: Some(base.clone()),
                }];
                plan.extend(pressures(&base).into_iter().map(|pressure| Planned {
                    seconds: None,
                    audience: None,
                    pressure: Some(pressure),
                    question: None,
                }));
                plan
            }
        };

        Self {
            kind,
            base,
            plan,
            index: 0,
            previous: None,
            results: Vec::new(),
        }
    }

    pub const fn kind(&self) -> DrillKind {
        self.kind
    }

    /// The subject of the drill.
    pub const fn base(&self) -> &TrainingQuestion {
        &self.base
    }

    /// The step the candidate is on, for a panel that has just been
    /// re-attached. `None` once the drill is finished, and while a challenge
    /// step is still waiting for its wording.
    pub fn step(&self) -> Option<DrillStep> {
        let planned = self.plan.get(self.index)?;
        Some(DrillStep {
            index: self.index,
            total: self.plan.len(),
            kind: self.kind,
            question: planned.question.as_ref()?.question.clone(),
            seconds: planned.seconds,
            audience: planned.audience,
            pressure: planned.pressure,
            previous: self.previous,
        })
    }

    /// The limit the current step set, when it set one.
    pub fn seconds(&self) -> Option<u32> {
        self.plan
            .get(self.index)
            .and_then(|planned| planned.seconds)
    }

    /// What the current step is applying, when it applies anything.
    pub fn pressure(&self) -> Option<DrillPressure> {
        self.plan
            .get(self.index)
            .and_then(|planned| planned.pressure)
    }

    /// The question in front of the candidate.
    pub fn armed(&self) -> Option<&TrainingQuestion> {
        self.plan.get(self.index)?.question.as_ref()
    }

    /// A question this drill put to the candidate, found by its wording.
    ///
    /// The wording comes back on the captured pair normalised by the
    /// transcript rather than verbatim, so this compares fingerprints — the
    /// same way [`super::guided::GuidedRun`] finds its own.
    pub fn find(&self, question: &str) -> Option<&TrainingQuestion> {
        let wanted = fingerprint(question);
        self.plan
            .iter()
            .filter_map(|planned| planned.question.as_ref())
            .find(|asked| asked.fingerprint() == wanted)
    }

    /// Everything measured so far.
    pub fn results(&self) -> &[DrillResult] {
        &self.results
    }

    /// The whole drill, as it stands, for the session file and the panel.
    ///
    /// Written on every advance rather than at the end, for the reason a
    /// calibration's results are: a session that ended badly still happened,
    /// and the two lengths somebody did answer are still two lengths they
    /// answered.
    pub fn summary(&self, session_id: &str) -> DrillSummary {
        DrillSummary {
            session_id: session_id.to_owned(),
            kind: self.kind,
            question: self.base.question.clone(),
            steps: self
                .plan
                .iter()
                .enumerate()
                .map(|(index, planned)| DrillStepPlan {
                    index,
                    question: planned
                        .question
                        .as_ref()
                        .map(|question| question.question.clone())
                        .unwrap_or_default(),
                    seconds: planned.seconds,
                    audience: planned.audience,
                    pressure: planned.pressure,
                })
                .collect(),
            results: self.results.clone(),
        }
    }

    /// Give the current step the wording a model just wrote for it.
    pub fn resolve(&mut self, question: TrainingQuestion) {
        if let Some(planned) = self.plan.get_mut(self.index) {
            planned.question = Some(question);
        }
    }

    /// Record what the current step produced, and move on.
    ///
    /// Returns whether there is another step. `result` is `None` when nothing
    /// was said, which is allowed — and the next step then carries no previous
    /// result rather than the one before it, which would be a measurement of
    /// the wrong step.
    pub fn advance(&mut self, result: Option<DrillResult>) -> bool {
        if let Some(result) = result {
            self.results.push(result);
        }
        self.previous = result;
        self.index += 1;
        self.index < self.plan.len()
    }
}

/// Which pressures a challenge drill applies, and in which order.
///
/// Three of specification §9.4's six, rotated by the question's own
/// identifier. Two drills on different subjects therefore apply different
/// pressures, and the same subject drilled twice applies the same three —
/// which is what makes a repeat comparable with the first attempt.
///
/// Selecting *which* pressure is arithmetic over a fixed list and not a
/// semantic decision, so it is not a model call. What to actually say in order
/// to apply it is a judgement about what the candidate said, and that is.
fn pressures(question: &TrainingQuestion) -> Vec<DrillPressure> {
    let all = DrillPressure::ALL;
    let start = question
        .id
        .bytes()
        .fold(0usize, |total, byte| total.wrapping_add(byte as usize))
        % all.len();
    (0..CHALLENGES)
        .map(|step| all[(start + step) % all.len()])
        .collect()
}

/// Measure one closed drill capture.
///
/// Deterministic, and pure over the candidate the pairing machine handed back,
/// so every number here can be checked without an application running.
///
/// Pace comes from [`super::pace`], which is the application's one speaking-rate
/// measurement and reads the transcript's own timestamps rather than any
/// audio. A capture with nothing usable in it falls back to the plain rate over
/// the whole turn: a drill step that produced a word count and a duration has
/// measured a rate, even when the per-line timings were too thin for the pause
/// analysis.
pub fn measure(step: usize, seconds: Option<u32>, candidate: &PairCandidate) -> DrillResult {
    let duration_ms = candidate
        .ended_at_ms
        .saturating_sub(candidate.started_at_ms);
    let text = crate::voice::measure_text(&candidate.answer);
    let words_per_minute = super::pace::measure(
        &candidate.transcript,
        candidate.started_at_ms,
        candidate.ended_at_ms,
    )
    .map_or_else(
        || rate(text.words, duration_ms),
        |measured| measured.pace.words_per_minute,
    );

    DrillResult {
        step,
        duration_ms,
        words: text.words,
        // A fact about the answer and the limit, never a remark about the
        // person: the step said twenty seconds, and this either happened
        // inside them or it did not.
        within_limit: seconds.map(|limit| duration_ms <= u64::from(limit) * 1_000),
        words_per_minute,
        technical_density: text.technical_density,
    }
}

/// Words a minute over a whole turn, silences included.
fn rate(words: usize, duration_ms: u64) -> f32 {
    if duration_ms == 0 {
        return 0.0;
    }
    words as f32 * 60_000.0 / duration_ms as f32
}

impl TrainingSession {
    /// Begin a drill and put its first step in front of the candidate.
    ///
    /// Called once the stream is up, for the reason a calibration and a guided
    /// session are: the microphone has to already be transcribing when the
    /// question appears, or the first sentence of the first answer is the one
    /// that is always lost.
    ///
    /// `question` absent means "one you would have asked anyway", and it is
    /// chosen by the guided selector rather than by a second one written here.
    /// The model call is inside this: a drill with nothing in front of the
    /// candidate is worse than none, so a provider that cannot be reached
    /// fails the start.
    pub async fn start_drill(
        &self,
        app: &AppHandle,
        kind: DrillKind,
        question: Option<String>,
    ) -> Result<()> {
        let options = self.options();
        let base = match question
            .map(|question| question.trim().to_owned())
            .filter(|question| !question.is_empty())
        {
            // The trainer named the subject, so nothing is generated. This is
            // the one question a drill can have that a model did not write a
            // moment ago, and it was written by the person running the session
            // rather than shipped in the binary.
            Some(wording) => TrainingQuestion::new(
                &wording,
                options
                    .category
                    .as_deref()
                    .map(str::trim)
                    .filter(|category| !category.is_empty())
                    .map_or(crate::voice::VoiceCategory::General, |category| {
                        crate::voice::category_from_label(category)
                    }),
                options.difficulty.unwrap_or(3),
                SelectionReason::RequestedCategory,
            ),
            None => self
                .generate_questions(app, options.role.as_deref(), false, &[])
                .await?
                .into_iter()
                .next()
                .ok_or_else(|| {
                    AppError::internal("the interviewer model returned no question to drill")
                })?,
        };

        let run = DrillRun::new(kind, base);
        let step = run
            .step()
            .ok_or_else(|| AppError::internal("a drill with no first step"))?;

        let config = app.state::<AppState>().config().await;
        // The run is published before the question is armed, for the reason a
        // calibration publishes its own first: the moment it exists the ticker
        // stops closing captures on its own, and arming first would leave a
        // window in which the settle timer owned the opening step.
        *self
            .drill
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(run);
        self.arm(&config, &step.question, 1).await;
        // The plan goes into the session file before anything is answered, so
        // a drill abandoned after one step still says what it was.
        self.record_drill(&self.drill_summary_now());

        tracing::info!(
            target: "training",
            kind = kind.as_str(),
            steps = step.total,
            "drill started"
        );
        self.publish_status(app).await;
        Ok(())
    }

    /// Where the candidate is, without moving them.
    ///
    /// Exists for the reason [`TrainingSession::calibration_state`] and
    /// [`TrainingSession::guided_state`] do: the Training panel unmounts when
    /// somebody changes tab, and a running drill has to be re-attachable
    /// mid-answer.
    pub fn drill_state(&self) -> Option<DrillStep> {
        self.drill
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(DrillRun::step)
    }

    /// The drill in progress, as it stands right now.
    ///
    /// From memory, so it is current mid-drill. What a panel re-attaching
    /// after the session has ended asks for is
    /// [`crate::ipc::drill_summary`], which reads the session file.
    fn drill_summary_now(&self) -> DrillSummary {
        let session_id = self.stored_session_id().unwrap_or_default();
        self.drill
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map_or_else(
                || DrillSummary {
                    session_id: session_id.clone(),
                    kind: DrillKind::Concision,
                    question: String::new(),
                    steps: Vec::new(),
                    results: Vec::new(),
                },
                |run| run.summary(&session_id),
            )
    }

    /// Close the current step, measure it, and arm the next one.
    ///
    /// `None` when the drill is finished. The caller stops the session then —
    /// that is [`crate::ipc::drill_step`], because stopping also closes the
    /// stream this opened and detaches the billing clock, and neither of those
    /// is this type's business.
    ///
    /// The capture is filed through the ordinary path, detached, exactly as a
    /// guided answer is: a drill answer is
    /// [`super::kinds::CaptureKind::Drill`], which is evidence-eligible and
    /// voice-eligible like any other, and a second filing path written here
    /// would be a second place to get the gates wrong.
    pub async fn drill_step(&self, app: &AppHandle) -> Result<Option<DrillStep>> {
        let (kind, index, seconds, previous_question) = {
            let run = self
                .drill
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let run = run
                .as_ref()
                .ok_or_else(|| AppError::validation("no drill is running"))?;
            (run.kind(), run.index, run.seconds(), run.armed().cloned())
        };

        let state = app.state::<AppState>();
        let config = state.config().await;

        // Closed here rather than by the ticker, which has been standing off
        // since the run began: somebody answering in twenty seconds pauses to
        // think, and the settle timer would call that the end of the answer.
        let closed = {
            let mut pairing = self
                .pairing
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pairing.finish(&config.training)
        };

        let result = closed
            .as_ref()
            .map(|candidate| measure(index, seconds, candidate));
        let spoken = closed
            .as_ref()
            .map(|candidate| (candidate.question.clone(), candidate.answer.clone()));

        if let Some(candidate) = closed {
            let session = self.session_name().await;
            let handle = app.clone();
            tauri::async_runtime::spawn(async move {
                let state = handle.state::<AppState>();
                state.training.accept(&handle, candidate, &session).await;
            });
        } else {
            // The step was put and went nowhere. The record already has a name
            // for that, and it is the one `skip_training_question` writes: the
            // question was asked, and the candidate moved on.
            tracing::info!(
                target: "training",
                kind = kind.as_str(),
                step = index,
                "nothing was said for this drill step"
            );
            self.skip_question(index as u64 + 1);
        }

        let session_id = self.stored_session_id().unwrap_or_default();
        let (next, summary) = {
            let mut run = self
                .drill
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(run) = run.as_mut() else {
                return Err(AppError::validation("no drill is running"));
            };
            let more = run.advance(result);
            let summary = run.summary(&session_id);
            let next = if more {
                Some((run.pressure(), run.armed().cloned()))
            } else {
                None
            };
            (next, summary)
        };
        // Before the early return below, because the step that ends a drill is
        // the one whose measurement would otherwise be lost: `drill_step`
        // returns `None` and the panel never sees it.
        self.record_drill(&summary);

        let Some((pressure, armed)) = next else {
            tracing::info!(target: "training", kind = kind.as_str(), "drill finished");
            return Ok(None);
        };

        // A concision or depth step already has its wording: it is the same
        // question again, under a different constraint. A challenge step has
        // none until there is an answer to push on — and specification §9.4
        // and standing rule 11 agree on where it comes from, because it is a
        // question put to a candidate.
        let question = if let Some(question) = armed {
            question
        } else {
            let pressure =
                pressure.ok_or_else(|| AppError::internal("a challenge step with no pressure"))?;
            let (asked, answer) = spoken.ok_or_else(|| {
                AppError::validation(
                    "there is nothing to challenge yet: answer the question first.",
                )
            })?;
            let parent = previous_question
                .ok_or_else(|| AppError::internal("a challenge with no question before it"))?;
            let challenge = followup::challenge(
                &state.llm,
                &config,
                &state.secrets,
                &FollowUpRequest {
                    asked: &asked,
                    answer: &answer,
                    category: parent.category,
                    difficulty: parent.difficulty,
                    role: self.options().role.as_deref(),
                    job_brief: self.options().job_brief.as_deref(),
                    follow_up_to: &parent.id,
                },
                pressure,
            )
            .await?;
            // Resolved before it is armed, so the record of what was asked
            // already knows its category and what it follows.
            self.drill
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_mut()
                .ok_or_else(|| AppError::validation("no drill is running"))?
                .resolve(challenge.clone());
            challenge
        };

        // Its position in the drill, counting from one, so the pairing machine
        // reads each step as a new question: a concision drill asks the same
        // wording three times, and a repeated revision would make the second
        // and third readings refinements of the first.
        self.arm(&config, &question.question, index as u64 + 2)
            .await;
        self.publish_status(app).await;
        Ok(self.drill_state())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::TranscriptLine;
    use crate::training::pairing::{CloseReason, ConfidenceBreakdown};
    use crate::training::questions::SelectionReason;
    use crate::voice::VoiceCategory;

    fn question(text: &str) -> TrainingQuestion {
        TrainingQuestion::new(
            text,
            VoiceCategory::SystemDesign,
            3,
            SelectionReason::WeakestCategory,
        )
    }

    fn candidate(answer: &str, started_at_ms: u64, ended_at_ms: u64) -> PairCandidate {
        PairCandidate {
            question_revision: 1,
            question: "How would you shard the write path?".to_owned(),
            answer: answer.to_owned(),
            asked_by: None,
            started_at_ms,
            ended_at_ms,
            confidence: 1.0,
            confidence_breakdown: ConfidenceBreakdown {
                total: 1.0,
                reading: ConfidenceBreakdown::READING,
                completeness: ConfidenceBreakdown::COMPLETENESS,
                length: ConfidenceBreakdown::LENGTH,
                uninterrupted: ConfidenceBreakdown::UNINTERRUPTED,
            },
            transcript: vec![TranscriptLine {
                source: crate::audio::AudioSource::Microphone,
                text: answer.to_owned(),
                at_ms: started_at_ms + 200,
            }],
            close_reason: CloseReason::Settled,
            requires_review: false,
            review_reasons: Vec::new(),
            interrupted: false,
        }
    }

    #[test]
    fn a_concision_drill_is_the_same_question_at_three_lengths() {
        // Specification §9.5, at the only place that decides it.
        let run = DrillRun::new(
            DrillKind::Concision,
            question("Explain your caching layer."),
        );
        let mut limits = Vec::new();
        let mut run = run;
        for expected in [0usize, 1, 2] {
            let step = run.step().expect("a step");
            assert_eq!(step.index, expected);
            assert_eq!(step.total, 3);
            assert_eq!(step.kind, DrillKind::Concision);
            assert_eq!(
                step.question, "Explain your caching layer.",
                "the subject does not change; the length does"
            );
            assert!(step.audience.is_none());
            assert!(step.pressure.is_none());
            limits.push(step.seconds.expect("a concision step has a limit"));
            run.advance(None);
        }
        assert_eq!(limits, vec![20, 45, 90]);
        assert!(run.step().is_none(), "and then the drill is over");
    }

    #[test]
    fn a_concision_step_records_whether_it_was_within_the_limit() {
        // Both directions, and neither is a remark about the candidate.
        let inside = measure(0, Some(20), &candidate("Short and finished.", 0, 12_000));
        assert_eq!(inside.within_limit, Some(true));
        assert_eq!(inside.duration_ms, 12_000);
        assert_eq!(inside.words, 3);

        let outside = measure(0, Some(20), &candidate("Still going.", 0, 31_000));
        assert_eq!(outside.within_limit, Some(false));

        let unlimited = measure(1, None, &candidate("No limit was set.", 0, 31_000));
        assert_eq!(
            unlimited.within_limit, None,
            "a step with no limit has nothing to be within"
        );
    }

    #[test]
    fn a_depth_drill_explains_the_same_thing_to_three_rooms() {
        // Specification §9.6, and the reason it is a drill rather than three
        // unrelated questions: the density is supposed to move and the person
        // is not.
        let mut run = DrillRun::new(DrillKind::Depth, question("Explain your caching layer."));
        let mut audiences = Vec::new();
        while let Some(step) = run.step() {
            assert!(step.seconds.is_none());
            assert_eq!(step.question, "Explain your caching layer.");
            audiences.push(step.audience.expect("a depth step names its room"));
            run.advance(None);
        }
        assert_eq!(
            audiences,
            vec![
                DrillAudience::Recruiter,
                DrillAudience::SeniorEngineer,
                DrillAudience::Architect
            ]
        );
    }

    #[test]
    fn a_depth_drill_records_a_density_for_each_room() {
        // The measurement §9.6 asks for. The recruiter answer and the
        // architect answer say the same thing at different densities, and the
        // drill has worked when those two numbers differ — not when anything
        // about the person has changed.
        let recruiter = measure(
            0,
            None,
            &candidate(
                "We keep recent results close to the service so the same request does not have \
                 to be worked out twice.",
                0,
                18_000,
            ),
        );
        let architect = measure(
            2,
            None,
            &candidate(
                "A Redis read-through cache in front of Postgres, keyed by tenant, with a TTL \
                 tuned against the p99 of the origin query and an explicit invalidation on \
                 write through Kafka.",
                0,
                18_000,
            ),
        );

        assert!(
            architect.technical_density > recruiter.technical_density,
            "the architect answer is denser: {} vs {}",
            architect.technical_density,
            recruiter.technical_density
        );
        for result in [recruiter, architect] {
            assert!(result.technical_density >= 0.0 && result.technical_density <= 1.0);
            assert!(result.words_per_minute > 0.0);
            assert_eq!(result.within_limit, None);
        }
    }

    #[test]
    fn a_challenge_drill_opens_with_the_question_and_then_applies_pressure() {
        // Specification §9.4. The first step carries no pressure because there
        // is nothing to push on until something has been said, and every step
        // after it names one.
        let mut run = DrillRun::new(
            DrillKind::Challenge,
            question("Explain your caching layer."),
        );
        let opening = run.step().expect("an opening step");
        assert_eq!(opening.total, 1 + CHALLENGES);
        assert!(opening.pressure.is_none());
        assert_eq!(opening.question, "Explain your caching layer.");

        run.advance(None);
        assert!(
            run.step().is_none(),
            "a challenge step has no wording until a model writes it"
        );
        assert!(
            run.pressure().is_some(),
            "but it already knows its pressure"
        );

        run.resolve(question("You said the TTL was tuned. Tuned against what?"));
        let challenge = run.step().expect("a resolved challenge");
        assert_eq!(challenge.index, 1);
        assert!(challenge.pressure.is_some());
        assert_eq!(
            challenge.question,
            "You said the TTL was tuned. Tuned against what?"
        );
    }

    #[test]
    fn the_pressures_are_stable_for_a_question_and_vary_between_questions() {
        let one = pressures(&question("Explain your caching layer."));
        let again = pressures(&question("Explain your caching layer."));
        let other = pressures(&question("How would you split the write path?"));

        assert_eq!(one.len(), CHALLENGES);
        assert_eq!(one, again, "the same drill twice is comparable with itself");
        assert_eq!(
            one.iter().collect::<std::collections::BTreeSet<_>>().len(),
            CHALLENGES,
            "no pressure is applied twice in one drill"
        );
        assert!(
            one != other || DrillPressure::ALL.len() == CHALLENGES,
            "different subjects should not always draw the same three"
        );
    }

    #[test]
    fn a_step_carries_what_the_step_before_it_measured() {
        let mut run = DrillRun::new(
            DrillKind::Concision,
            question("Explain your caching layer."),
        );
        assert!(run.step().expect("first").previous.is_none());

        let measured = measure(0, Some(20), &candidate("Finished inside it.", 0, 9_000));
        run.advance(Some(measured));
        assert_eq!(run.step().expect("second").previous, Some(measured));
        assert_eq!(run.results().len(), 1);

        // Nothing said: the next step carries nothing rather than the last
        // step's measurement of a different answer.
        run.advance(None);
        assert!(run.step().expect("third").previous.is_none());
        assert_eq!(run.results().len(), 1);
    }

    #[test]
    fn a_drill_question_can_be_found_again_by_its_wording() {
        let run = DrillRun::new(DrillKind::Depth, question("Explain your caching layer."));
        assert_eq!(
            run.find("  explain your caching layer  ")
                .map(|found| found.category),
            Some(VoiceCategory::SystemDesign)
        );
        assert!(run.find("Something nobody asked").is_none());
        assert_eq!(run.base().difficulty, 3);
    }

    #[test]
    fn nothing_in_a_drill_result_is_a_mark_out_of_ten() {
        // Specification §9.4 and §4.1: the purpose is not psychological
        // scoring, and a product must never tell somebody they communicate
        // badly. The vocabulary a system that graded people would need is not
        // in the half of this module that ships.
        //
        // Code rather than prose, because the documentation above quotes the
        // rule it is keeping — and by whole words rather than by substring,
        // because `saturating_sub` is not a rating and `generating` is not
        // either.
        let code = include_str!("drills.rs")
            .split("#[cfg(test)]")
            .next()
            .expect("the module has a body")
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
            .to_lowercase();

        let words: std::collections::BTreeSet<&str> = code
            .split(|character: char| !character.is_ascii_alphabetic())
            .filter(|word| !word.is_empty())
            .collect();
        for verdict in [
            "slow", "rambling", "waffle", "grade", "graded", "rating", "score", "scored", "poor",
            "weak", "bad", "worse", "worst",
        ] {
            assert!(
                !words.contains(verdict),
                "a drill measures; it does not say `{verdict}`"
            );
        }
        for verdict in ["too long", "too short", "out of ten", "should have"] {
            assert!(
                !code.contains(verdict),
                "a drill measures; it does not say `{verdict}`"
            );
        }
    }

    #[test]
    fn every_drill_code_round_trips_through_its_wire_name() {
        for kind in DrillKind::ALL {
            assert_eq!(
                kind.as_str().parse::<DrillKind>().expect("round trips"),
                *kind
            );
        }
        for audience in DrillAudience::ALL {
            assert_eq!(
                audience
                    .as_str()
                    .parse::<DrillAudience>()
                    .expect("round trips"),
                *audience
            );
        }
        for pressure in DrillPressure::ALL {
            assert_eq!(
                pressure
                    .as_str()
                    .parse::<DrillPressure>()
                    .expect("round trips"),
                *pressure
            );
        }
        assert_eq!(DrillAudience::SeniorEngineer.as_str(), "senior_engineer");
        assert_eq!(
            DrillPressure::ConflictingRequirement.as_str(),
            "conflicting_requirement"
        );
        assert_eq!(
            DrillPressure::ALL.len(),
            6,
            "specification §9.4 lists six pressures"
        );
    }
}
