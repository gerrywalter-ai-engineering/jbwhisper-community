//! Asking one question at a time, chosen by category.
//!
//! Specification §7 steps 2–4 and §13 phases B and C. A guided session is an
//! ordinary [`TrainingSession`] with the question coming from a model instead
//! of from an interviewer — the same pairing machine collects the answer, the
//! same queue holds it, the same gates decide what it may become, and the same
//! voice store learns from it. [`super::calibration`] is the same shape with
//! the question coming from a shipped passage, and the two share the arming
//! path for exactly that reason.
//!
//! ```text
//!   start ─► plan ─► ask ─┐
//!                         │  microphone ─► pairing machine ─► settles
//!   next_training_question ◄┘
//!         │ close whatever is open, file it the ordinary way
//!         └─► hand out the next question … or ask a model for four more
//! ```
//!
//! **The answer settles on its own.** Specification §7 step 4 is "ask, capture,
//! settle, next": somebody answering a question stops when they have finished,
//! and the settle timer is a better judge of that than a button. `next` closes
//! whatever is still open, which is usually nothing.
//!
//! **The first question is a warm-up.** Specification §7 step 2: it exists to
//! settle the microphone, the speaking rate and the transcript confidence, not
//! to learn anything, so it is captured as [`CaptureKind::WarmUp`] — which
//! phase 1 already keeps out of the vault by default while still letting it
//! teach style.
//!
//! **The very first one is the shipped question.** Before anything has ever
//! been asked there is no coverage to choose against, so the opening question
//! is [`super::scripts::onboarding_question`] — specification §16.5, the one
//! fixed interview question in the application, documented where it lives.
//! Everything after it comes from [`super::questions`], and a provider that
//! cannot be reached is an error the candidate sees rather than a stored
//! question standing in for one.

use tauri::{AppHandle, Manager as _};

use crate::config::AppConfig;
use crate::error::{AppError, Result};
use crate::state::AppState;
use crate::voice::{drift, now_ms, DriftReport, DriftState, VoiceCategory};

use super::data;
use super::kinds::CaptureKind;
use super::plan::{self, TrainingPlan};
use super::questions::{self, QuestionRequest, SelectionReason, TrainingQuestion};
use super::readiness::{self, CategoryProgress, CategoryReadiness, ReadinessLevel};
use super::revisit;
use super::scripts;
use super::session::TrainingSession;
use super::simulation::Exchange;
use super::store::TrainingStore;

/// How many recent sessions are read for the corrections drift weighs.
///
/// A bound rather than a period, so the cost of asking does not grow with how
/// much somebody has trained. Eight is comfortably more sittings than the drift
/// window itself spans; the corrections are filtered to the window afterwards,
/// and this only says how far back to look for them.
const DRIFT_SESSIONS: usize = 8;

/// The question in front of the candidate, and what its answer will be.
///
/// The capture kind travels with the armed question rather than with the
/// session, because one guided session produces both: a warm-up first, and
/// interview answers after it.
#[derive(Debug, Clone)]
struct Armed {
    question: TrainingQuestion,
    capture_kind: CaptureKind,
}

/// One guided session being worked through.
///
/// Pure bookkeeping: what is armed, what has been asked, and what is left of
/// the batch the last model call produced. Driving it — arming the pairing
/// machine, closing a capture, generating more — is [`TrainingSession`]'s,
/// below.
#[derive(Debug, Clone)]
pub struct GuidedRun {
    role: Option<String>,
    /// How many of this session's questions are warm-ups.
    warm_ups: usize,
    /// Everything put to the candidate this session, in order. Skipped
    /// questions are here too: they were asked, and asking them again in the
    /// same sitting would be the repetition §7 step 3 warns about.
    asked: Vec<TrainingQuestion>,
    armed: Option<Armed>,
    /// The rest of the last batch, handed out one at a time.
    queued: Vec<TrainingQuestion>,
    /// The last question and the answer it actually got.
    ///
    /// What a follow-up is about. Kept here rather than looked up in the
    /// review queue because filing a pair is detached: by the time the next
    /// question is chosen the pair may not have been analysed or queued yet,
    /// and a follow-up that waited for that would make the candidate wait too.
    /// `None` in every mode that never follows up on anything.
    pub(super) last_exchange: Option<Exchange>,
}

impl GuidedRun {
    pub fn new(role: Option<String>, warm_ups: usize) -> Self {
        Self {
            role: role
                .map(|role| role.trim().to_owned())
                .filter(|role| !role.is_empty()),
            warm_ups,
            asked: Vec::new(),
            armed: None,
            queued: Vec::new(),
            last_exchange: None,
        }
    }

    pub fn role(&self) -> Option<&str> {
        self.role.as_deref()
    }

    /// The question in front of the candidate, for a panel that has just been
    /// re-attached.
    pub fn armed(&self) -> Option<TrainingQuestion> {
        self.armed.as_ref().map(|armed| armed.question.clone())
    }

    /// What an answer to the armed question would be captured as.
    pub fn armed_capture_kind(&self) -> Option<CaptureKind> {
        self.armed.as_ref().map(|armed| armed.capture_kind)
    }

    /// Whether the next question is still a warm-up.
    pub fn opening(&self) -> bool {
        self.asked.len() < self.warm_ups
    }

    /// Every question asked this session, in order.
    ///
    /// What [`super::simulation::choose_turn`] counts to decide whether the
    /// next turn is a follow-up, a challenge or a change of subject.
    pub fn asked(&self) -> &[TrainingQuestion] {
        &self.asked
    }

    /// Every question asked this session, as wording a model can be shown.
    pub fn asked_questions(&self) -> Vec<String> {
        self.asked
            .iter()
            .map(|question| question.question.clone())
            .collect()
    }

    /// The fingerprints of everything asked this session.
    ///
    /// What [`super::revisit::candidates`] excludes by. The wording is what a
    /// model is shown; the fingerprint is what a string comparison uses, and
    /// putting the same question twice in one sitting is a bug rather than a
    /// comparison.
    pub fn asked_fingerprints(&self) -> Vec<String> {
        self.asked
            .iter()
            .map(TrainingQuestion::fingerprint)
            .collect()
    }

    /// How many of this session's questions were ones already answered.
    ///
    /// Counted from the reasons rather than tallied in a field of its own. A
    /// counter beside a list that already holds the answer is a second version
    /// of the same fact, and the two would disagree the first time a question
    /// was dropped from one and not the other.
    pub fn revisited(&self) -> usize {
        self.asked
            .iter()
            .filter(|question| question.reason == SelectionReason::Revisit)
            .count()
    }

    /// The earlier answer a revisit is being compared against.
    ///
    /// The mirror of [`Self::follow_up_to_of`], and it exists for the same
    /// reason: the pairing machine hands back the wording, and the run is what
    /// knows why that question was put.
    pub fn revisit_of_of(&self, question: &str) -> Option<String> {
        self.find(question)
            .and_then(|asked| asked.revisit_of.clone())
    }

    /// Which category this session put this question under.
    ///
    /// Matched on the wording, because that is what comes back on the captured
    /// pair: the pairing machine is armed with the question and returns it
    /// alongside the answer.
    pub fn category_of(&self, question: &str) -> Option<VoiceCategory> {
        self.find(question).map(|asked| asked.category)
    }

    /// What level this session put this question at.
    pub fn difficulty_of(&self, question: &str) -> Option<u8> {
        self.find(question).map(|asked| asked.difficulty)
    }

    /// Which question this one followed on from, when it followed one.
    ///
    /// Specification §4.3 lists the follow-up relation among the things a
    /// simulation must capture, and this is how it reaches the record of what
    /// was asked: the pairing machine hands back the wording, and the run is
    /// what knows why that question existed.
    pub fn follow_up_to_of(&self, question: &str) -> Option<String> {
        self.find(question)
            .and_then(|asked| asked.follow_up_to.clone())
    }

    /// Keep the answer the last question actually got.
    ///
    /// Recorded when a capture closes, so the next turn can be about it. A
    /// question nobody answered records nothing, which is what stops a
    /// follow-up being generated from silence.
    pub fn record_answer(&mut self, question: &str, answer: String) {
        if answer.trim().is_empty() {
            self.last_exchange = None;
            return;
        }
        let Some(asked) = self.find(question).cloned() else {
            return;
        };
        self.last_exchange = Some(Exchange {
            question: asked,
            answer,
        });
    }

    /// A question this session put to the candidate, found by its wording.
    ///
    /// The owned form, for [`super::session::TrainingSession`], which reads it
    /// while writing the record of what was asked and cannot hold this run's
    /// lock across that.
    pub fn find_asked(&self, question: &str) -> Option<TrainingQuestion> {
        self.find(question).cloned()
    }

    fn find(&self, question: &str) -> Option<&TrainingQuestion> {
        let wanted = readiness::fingerprint(question);
        self.asked
            .iter()
            .rev()
            .find(|asked| asked.fingerprint() == wanted)
    }

    /// Put a question in front of the candidate.
    fn arm(&mut self, mut question: TrainingQuestion, capture_kind: CaptureKind) {
        question.asked_at_ms = now_ms();
        self.asked.push(question.clone());
        self.armed = Some(Armed {
            question,
            capture_kind,
        });
    }

    /// The next question of the batch already generated, if any.
    fn take_queued(&mut self) -> Option<TrainingQuestion> {
        if self.queued.is_empty() {
            return None;
        }
        Some(self.queued.remove(0))
    }
}

impl TrainingSession {
    /// Begin a guided session and put the first question in front of the
    /// candidate.
    ///
    /// Called once the stream is up, so the microphone is already being
    /// transcribed when the question appears — otherwise the first sentence of
    /// the first answer is the one that is always lost.
    ///
    /// The model call is inside this: a guided session with nothing in front of
    /// the candidate is worse than none, so a provider that cannot be reached
    /// fails the start rather than opening an empty session.
    pub async fn start_guided(&self, app: &AppHandle) -> Result<TrainingQuestion> {
        let options = self.options();
        let config = app.state::<AppState>().config().await;
        *self
            .guided
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(GuidedRun::new(
            options.role.clone(),
            config.training.warm_up_questions,
        ));

        let question = self.arm_next_question(app).await.inspect_err(|_| {
            // Nothing was armed, so nothing should look like a guided run.
            *self
                .guided
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        })?;

        tracing::info!(
            target: "training",
            category = question.category.as_str(),
            difficulty = question.difficulty,
            reason = question.reason.as_str(),
            "guided training started"
        );
        self.publish_status(app).await;
        Ok(question)
    }

    /// The question in front of the candidate, without moving them on.
    ///
    /// The renderer's tab panels unmount, so a running session has to be
    /// re-attachable mid-answer: this returns the same question the last
    /// advance did, and asking for it changes nothing.
    pub fn guided_state(&self) -> Option<TrainingQuestion> {
        self.guided
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(GuidedRun::armed)
    }

    /// Close the current capture and ask the next question.
    pub async fn next_training_question(&self, app: &AppHandle) -> Result<TrainingQuestion> {
        self.close_guided_capture(app, true).await;
        let question = self.arm_next_question(app).await?;
        self.publish_status(app).await;
        Ok(question)
    }

    /// Ask the next question without keeping what was said to this one.
    ///
    /// Somebody who does not want to answer a question should not have to
    /// answer it badly to move on, and a discarded answer is a decision they
    /// made rather than a failure: nothing is queued, nothing is filed, and
    /// nothing is recorded against the category.
    pub async fn skip_training_question(&self, app: &AppHandle) -> Result<TrainingQuestion> {
        // Recorded before the next question is armed, and recorded at all: the
        // question was put to them, so it belongs in "questions attempted" —
        // and it was waved away rather than met with silence, which is a
        // decision they made and worth telling apart from one.
        if let Some(revision) = self.armed_revision() {
            self.skip_question(revision);
        }
        self.close_guided_capture(app, false).await;
        let question = self.arm_next_question(app).await?;
        self.publish_status(app).await;
        Ok(question)
    }

    /// Which question of the session is in front of the candidate.
    fn armed_revision(&self) -> Option<u64> {
        self.pairing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .awaiting_revision()
    }

    /// Close whatever answer is open, and file it or drop it.
    ///
    /// Usually there is nothing: an answer settles on its own, and by the time
    /// the candidate presses Next the pairing machine has normally handed the
    /// pair over already. This catches the case where they press it while still
    /// nominally speaking.
    ///
    /// Filing is detached, exactly as it is on the settle path, because
    /// accepting a pair makes a model call for its category and the candidate
    /// should not be waiting on it to see their next question.
    async fn close_guided_capture(&self, app: &AppHandle, keep: bool) {
        let state = app.state::<AppState>();
        let config = state.config().await.training;
        let closed = {
            let mut pairing = self
                .pairing
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pairing.finish(&config)
        };
        let Some(candidate) = closed else {
            // Nothing was said. Whatever the last turn was about, this one
            // cannot be about it — a follow-up generated from silence would be
            // a question about an answer nobody gave.
            self.forget_last_exchange();
            return;
        };
        if !keep {
            self.forget_last_exchange();
            tracing::info!(
                target: "training",
                question = %candidate.question,
                "the candidate skipped this question; nothing kept"
            );
            return;
        }
        // Before the pair is handed to the detached filing task, because that
        // task takes the answer with it and a follow-up is chosen a moment
        // later. Specification §9.3: the next question is about this.
        self.remember_exchange(&candidate.question, candidate.answer.clone());

        let session = self.session_name().await;
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            let state = handle.state::<AppState>();
            state.training.accept(&handle, candidate, &session).await;
        });
    }

    /// Keep what was just said, so the next turn can be about it.
    fn remember_exchange(&self, question: &str, answer: String) {
        if let Some(run) = self
            .guided
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
        {
            run.record_answer(question, answer);
        }
    }

    /// There is nothing to follow up on any more.
    fn forget_last_exchange(&self) {
        if let Some(run) = self
            .guided
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
        {
            run.last_exchange = None;
        }
    }

    /// Work out what to ask next, and arm it.
    async fn arm_next_question(&self, app: &AppHandle) -> Result<TrainingQuestion> {
        let state = app.state::<AppState>();
        let config = state.config().await;

        let (role, opening, asked, queued, already_asked) = {
            let run = self
                .guided
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let run = run
                .as_ref()
                .ok_or_else(|| AppError::validation("no guided session is running"))?;
            (
                run.role().map(str::to_owned),
                run.opening(),
                run.asked.len(),
                !run.queued.is_empty(),
                run.asked_questions(),
            )
        };

        // Specification §4.3 and §9.3: before anything else, the turn may be
        // about what was just said. Ahead of the queued batch, because a
        // follow-up is a reply and a queued question is a change of subject —
        // and the batch keeps until the subject does change.
        if !opening {
            if let Some(question) = self.conversational_question(app).await? {
                return self
                    .arm_guided(&config, question, CaptureKind::Interview)
                    .await;
            }
        }

        // Not in specification §9.2; this comes from what the readiness numbers
        // cannot say. Every figure on this tab rises with volume, so "am I
        // getting better at this" has never had an answer — there has never
        // been a second answer to the same question to hold the first up
        // against. At most one question in five is now one already answered.
        //
        // After the follow-up, because a follow-up is a reply to what was just
        // said and interrupting one to re-ask something from March would be the
        // session talking over the candidate. Before the queued batch, because
        // both are a change of subject and the batch keeps: nothing is wasted
        // by letting the capped one go first.
        if !opening {
            if let Some(question) = self.revisit_question(app, &config) {
                return self
                    .arm_guided(&config, question, CaptureKind::Interview)
                    .await;
            }
        }

        // The batch the last call produced, before spending another one.
        if queued && !opening {
            if let Some(question) = self.take_queued_question() {
                return self
                    .arm_guided(&config, question, CaptureKind::Interview)
                    .await;
            }
        }

        let coverage =
            TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder)
                .coverage();

        // Specification §16.5 and §13 phase B: before anything has ever been
        // asked there is nothing to choose against, so the session opens with
        // the one question this application ships. An interview capture rather
        // than a warm-up capture, because it asks for something that actually
        // happened and that answer is the candidate's own history.
        let untouched = coverage
            .counted()
            .all(|entry| entry.category != VoiceCategory::Experience);
        if asked == 0 && untouched {
            let question = TrainingQuestion::new(
                scripts::onboarding_question(),
                VoiceCategory::Experience,
                1,
                SelectionReason::WarmUp,
            );
            return self
                .arm_guided(&config, question, CaptureKind::Interview)
                .await;
        }

        let mut generated = self
            .generate_questions(app, role.as_deref(), opening, &already_asked)
            .await?;

        let question = generated.remove(0);
        if opening {
            // A warm-up is one question at level one, and the rest of its batch
            // is dropped. They would be handed out after the warm-up is over,
            // when they are no longer warm-ups — and a question carrying the
            // reason it was not chosen for is worse than a second call.
            return self
                .arm_guided(&config, question, CaptureKind::WarmUp)
                .await;
        }
        self.queue_questions(generated);
        self.arm_guided(&config, question, CaptureKind::Interview)
            .await
    }

    /// One question already answered, when this slot may be one.
    ///
    /// `None` is the ordinary answer and never an error: the cap says no for
    /// four questions in five, a fresh install has nothing to put again, and
    /// neither is a failure worth a banner over somebody's session. The only
    /// thing this could do wrong is hand back a question with no earlier answer
    /// behind it, which is what [`revisit::candidates`] refuses.
    fn revisit_question(&self, app: &AppHandle, config: &AppConfig) -> Option<TrainingQuestion> {
        let (asked, revisited, already_asked) = {
            let run = self
                .guided
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let run = run.as_ref()?;
            (run.asked.len(), run.revisited(), run.asked_fingerprints())
        };

        if !revisit::may_revisit(asked, revisited, revisit::DEFAULT_SHARE_PERCENT) {
            return None;
        }

        let state = app.state::<AppState>();
        let coverage =
            TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder)
                .coverage();
        let pool = revisit::candidates(&coverage.entries, &already_asked);

        // The seed: which session, and how far into it. So the draw differs per
        // slot and per session while staying a function of its input, which is
        // what lets a test say which question a given seed picks. The session
        // is named by the question it opened with — content-derived, so two
        // sessions that opened differently seed differently — because the
        // lifecycle's own identifier is behind a lock this path has no reason
        // to take.
        let opened_with = {
            let run = self
                .guided
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            run.as_ref()
                .and_then(|run| run.asked.first())
                .map_or_else(String::new, |first| first.id.clone())
        };
        let chosen = revisit::draw(&pool, &format!("{opened_with}:{asked}"))?;

        // Put again at the level it was asked at. A question made easier the
        // second time would compare two different things and call the
        // difference progress.
        let mut question = TrainingQuestion::new(
            &chosen.question,
            chosen.category,
            chosen.difficulty.max(1),
            SelectionReason::Revisit,
        );
        question.revisit_of = Some(chosen.pair_id.clone());

        tracing::info!(
            question = %question.id,
            earlier_pair = %chosen.pair_id,
            asked,
            revisited,
            "asking something again, to compare the answer with the last one"
        );
        Some(question)
    }

    /// A batch of questions, chosen the way a guided session chooses them.
    ///
    /// Broken out of [`Self::arm_next_question`] so that a drill can open on a
    /// question picked the same way: `start_drill` with no question means "one
    /// you would have asked anyway", and a second selector written beside this
    /// one would eventually choose differently.
    pub(super) async fn generate_questions(
        &self,
        app: &AppHandle,
        role: Option<&str>,
        opening: bool,
        asked_this_session: &[String],
    ) -> Result<Vec<TrainingQuestion>> {
        let state = app.state::<AppState>();
        let config = state.config().await;
        let progress = progress(&state, &config);
        let coverage =
            TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder)
                .coverage();

        let (category, difficulty, reason) =
            target(&progress, self.options(), role, &config, opening);
        let covered: Vec<String> = coverage
            .counted()
            .filter(|entry| entry.category == category)
            .map(|entry| entry.question.clone())
            .collect();
        let fingerprints: Vec<String> = coverage
            .counted()
            .filter(|entry| entry.category == category)
            .map(|entry| entry.question_fingerprint.clone())
            .collect();

        questions::generate(
            &state.llm,
            &config,
            &state.secrets,
            &QuestionRequest {
                category,
                difficulty,
                reason,
                role,
                job_brief: self.options().job_brief.as_deref(),
                asked_this_session,
                covered: &covered,
                covered_fingerprints: &fingerprints,
            },
        )
        .await
    }

    /// Put a question in front of the candidate, through the same path
    /// calibration arms a passage with.
    async fn arm_guided(
        &self,
        config: &AppConfig,
        question: TrainingQuestion,
        capture_kind: CaptureKind,
    ) -> Result<TrainingQuestion> {
        // Recorded before it is armed, so the capture kind is already the
        // armed question's by the time anything can be captured against it.
        let (armed, revision) = {
            let mut run = self
                .guided
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let run = run
                .as_mut()
                .ok_or_else(|| AppError::validation("no guided session is running"))?;
            run.arm(question, capture_kind);
            (
                run.armed()
                    .ok_or_else(|| AppError::internal("a guided run armed nothing"))?,
                // Its position in the session, counting from one. The pairing
                // machine reads a repeated revision as the same question being
                // re-read, and this never repeats: a skipped question still
                // took its place in the list.
                run.asked.len() as u64,
            )
        };

        self.arm(config, &armed.question, revision).await;
        tracing::info!(
            target: "training",
            question = %armed.question,
            category = armed.category.as_str(),
            difficulty = armed.difficulty,
            kind = capture_kind.as_str(),
            "asked a training question"
        );
        Ok(armed)
    }

    fn take_queued_question(&self) -> Option<TrainingQuestion> {
        self.guided
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
            .and_then(GuidedRun::take_queued)
    }

    fn queue_questions(&self, questions: Vec<TrainingQuestion>) {
        if let Some(run) = self
            .guided
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
        {
            run.queued = questions;
        }
    }
}

/// Where every category stands right now.
///
/// Reads the coverage record and the voice profile and does arithmetic over
/// them. No model call, nothing cached: it is cheap enough to answer on every
/// request, and a cached readiness that disagreed with the answers somebody
/// just gave would be worse than none.
pub fn progress(state: &AppState, config: &AppConfig) -> Vec<CategoryProgress> {
    let store = TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder);
    readiness::assess(
        &store.coverage().entries,
        &state.voice.profile(),
        &config.voice,
        &config.training.readiness,
        now_ms(),
    )
}

/// Whether the voice profile still describes how this person speaks.
///
/// Specification §9.8. Arithmetic, off the answer path, and no model call — the
/// whole of the work is [`crate::voice::drift::assess`], and this is the
/// adapter that finds the two things it needs from disk.
///
/// Measured twice, deliberately. The first pass is unsupervised and its only
/// job is to say where the recent window opens; the corrections and the earlier
/// pace are then selected over exactly that period rather than over some other
/// definition of "recently", and the second pass is the reading. When the first
/// pass has nothing to compare, that is the answer and there is nothing to
/// select — corrections cannot make a window that never filled into a reading.
pub fn voice_drift(state: &AppState, config: &AppConfig) -> DriftReport {
    let profile = state.voice.profile();
    let unsupervised = drift::assess(&profile, &[], None, &config.voice);
    let Some(since_ms) = unsupervised.since_ms else {
        return unsupervised;
    };
    if unsupervised.state == DriftState::InsufficientRecentData {
        return unsupervised;
    }

    let store = TrainingStore::new(&state.paths.training_dir, &config.training.sessions_folder);
    let corrections = data::recent_corrections(&store, Some(since_ms), DRIFT_SESSIONS);
    let pace_before = data::pace_before(&store, since_ms);
    drift::assess(&profile, &corrections, pace_before, &config.voice)
}

/// What the panel shows about every category.
pub fn category_readiness(state: &AppState, config: &AppConfig) -> Vec<CategoryReadiness> {
    progress(state, config)
        .into_iter()
        .map(|entry| entry.readiness)
        .collect()
}

/// The session to run next.
pub fn training_plan(state: &AppState, config: &AppConfig, role: Option<&str>) -> TrainingPlan {
    plan::build(
        &progress(state, config),
        role,
        state.voice.profile().pace,
        Some(voice_drift(state, config).state),
        &config.training.readiness,
        now_ms(),
    )
}

/// Which category to train next, at what level, and why.
///
/// The trainer's own choice wins — somebody who opened the session on Leadership
/// is training leadership — and otherwise the plan decides, which is the
/// weakest category with staleness and the role folded in. A plan with nothing
/// left in it means every category is at least usable, and the session carries
/// on with the weakest of them rather than stopping: there is always something
/// worth another answer.
fn target(
    progress: &[CategoryProgress],
    options: super::session::TrainingOptions,
    role: Option<&str>,
    config: &AppConfig,
    opening: bool,
) -> (VoiceCategory, u8, SelectionReason) {
    let requested = options
        .category
        .as_deref()
        .map(str::trim)
        .filter(|category| !category.is_empty())
        .map(crate::voice::category_from_label);

    let (category, reason) = requested.map_or_else(
        || planned(progress, role, config),
        |category| (category, SelectionReason::RequestedCategory),
    );

    let level = progress
        .iter()
        .find(|entry| entry.category() == category)
        .map_or(ReadinessLevel::NotTrained, |entry| entry.readiness.level);
    let difficulty = options.difficulty.map_or_else(
        || {
            if opening {
                1
            } else {
                difficulty_for(level)
            }
        },
        |difficulty| difficulty.clamp(1, 5),
    );

    (category, difficulty, reason)
}

/// The category the plan would open with, and its reason.
///
/// A plan with nothing left in it means every category is at least usable, and
/// the session carries on with the weakest of them rather than stopping: there
/// is always one more answer worth having, and "you are finished" is not
/// something a training system should say.
fn planned(
    progress: &[CategoryProgress],
    role: Option<&str>,
    config: &AppConfig,
) -> (VoiceCategory, SelectionReason) {
    // Drift is deliberately not consulted here. This chooses the *subject* of
    // the next question, and drift says nothing about subjects — it says the
    // profile as a whole is out of date, which is a reason to run a session
    // rather than a reason to ask about leadership.
    let plan = plan::build(
        progress,
        role,
        None,
        None,
        &config.training.readiness,
        now_ms(),
    );
    if let Some(item) = plan.items.first() {
        return (item.category, item.reason);
    }
    let weakest = progress
        .iter()
        .min_by(|left, right| {
            left.readiness
                .readiness
                .total_cmp(&right.readiness.readiness)
        })
        .map_or(VoiceCategory::General, CategoryProgress::category);
    (weakest, SelectionReason::WeakestCategory)
}

/// What level to ask a category at, given how well it is already trained.
///
/// Specification §7 step 3's ladder, tied to the readiness ladder rather than
/// walked blindly: asking a trade-off question of a category with two answers
/// in it produces a worse answer than the same person would give after four
/// easier ones, and a level-one question put to somebody who is already strong
/// teaches the profile nothing it does not have.
const fn difficulty_for(level: ReadinessLevel) -> u8 {
    match level {
        ReadinessLevel::NotTrained | ReadinessLevel::Starting => 1,
        ReadinessLevel::Basic => 2,
        ReadinessLevel::Usable => 3,
        ReadinessLevel::Strong => 4,
        ReadinessLevel::WellCalibrated => 5,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AppConfig, ReadinessConfig, VoiceConfig};
    use crate::training::kinds::CaptureKind;
    use crate::training::readiness::assess;
    use crate::training::session::TrainingOptions;
    use crate::training::store::CoverageEntry;
    use crate::voice::CandidateVoiceProfile;

    const NOW: u64 = 1_800_000_000_000;

    fn question(text: &str, category: VoiceCategory) -> TrainingQuestion {
        TrainingQuestion::new(text, category, 2, SelectionReason::WeakestCategory)
    }

    fn entry(category: VoiceCategory, question: &str) -> CoverageEntry {
        CoverageEntry {
            question_fingerprint: readiness::fingerprint(question),
            question: question.to_owned(),
            category,
            pair_id: None,
            difficulty: 2,
            at_ms: NOW,
            words: 80,
            confidence: 1.0,
            usable: true,
            capture_kind: CaptureKind::Interview,
        }
    }

    fn progress_over(coverage: &[CoverageEntry]) -> Vec<CategoryProgress> {
        assess(
            coverage,
            &CandidateVoiceProfile::default(),
            &VoiceConfig::default(),
            &ReadinessConfig::default(),
            NOW,
        )
    }

    #[test]
    fn the_first_question_of_a_session_is_a_warm_up_and_the_rest_are_not() {
        // Specification §7 step 2, at the only place that decides it.
        let mut run = GuidedRun::new(None, 1);
        assert!(run.opening(), "nothing asked yet");

        run.arm(
            question(
                "Tell me about something you fixed.",
                VoiceCategory::Experience,
            ),
            CaptureKind::WarmUp,
        );
        assert_eq!(run.armed_capture_kind(), Some(CaptureKind::WarmUp));
        assert!(!run.opening(), "the warm-up is over");

        run.arm(
            question(
                "How would you shard the write path?",
                VoiceCategory::SystemDesign,
            ),
            CaptureKind::Interview,
        );
        assert_eq!(run.armed_capture_kind(), Some(CaptureKind::Interview));
    }

    #[test]
    fn a_warm_up_is_not_evidence_and_still_teaches_style() {
        // The point of capturing it as a warm-up at all: phase 1 decides what
        // that means, and this is the session driver relying on it.
        let config = crate::config::TrainingConfig::default();
        assert!(!crate::training::kinds::evidence_eligible(
            CaptureKind::WarmUp,
            &config
        ));
        assert!(crate::training::kinds::voice_eligible(CaptureKind::WarmUp));
    }

    #[test]
    fn two_warm_ups_are_configurable() {
        let mut run = GuidedRun::new(None, 2);
        run.arm(
            question("First.", VoiceCategory::General),
            CaptureKind::WarmUp,
        );
        assert!(run.opening(), "specification §7 step 2 allows two");
        run.arm(
            question("Second.", VoiceCategory::General),
            CaptureKind::WarmUp,
        );
        assert!(!run.opening());
    }

    #[test]
    fn an_armed_question_can_be_found_again_by_its_wording() {
        // How a captured pair gets its category and its level: the pairing
        // machine returns the question it was armed with, and the run is what
        // knows why that question was asked.
        let mut run = GuidedRun::new(None, 1);
        let asked = TrainingQuestion::new(
            "How would you design multi-region failover?",
            VoiceCategory::SystemDesign,
            4,
            SelectionReason::WeakestCategory,
        );
        run.arm(asked, CaptureKind::Interview);

        assert_eq!(
            run.category_of("  how would you design multi-region failover  "),
            Some(VoiceCategory::SystemDesign),
            "the wording comes back normalised by the transcript, not verbatim"
        );
        assert_eq!(
            run.difficulty_of("How would you design multi-region failover?"),
            Some(4)
        );
        assert_eq!(run.category_of("Something nobody asked"), None);
        assert!(run.armed().is_some_and(|armed| armed.asked_at_ms > 0));
    }

    #[test]
    fn a_batch_is_handed_out_one_at_a_time() {
        let mut run = GuidedRun::new(None, 1);
        run.queued = vec![
            question("First of the batch.", VoiceCategory::Tradeoff),
            question("Second of the batch.", VoiceCategory::Tradeoff),
        ];

        assert_eq!(
            run.take_queued().map(|question| question.question),
            Some("First of the batch.".to_owned())
        );
        assert_eq!(
            run.take_queued().map(|question| question.question),
            Some("Second of the batch.".to_owned())
        );
        assert!(run.take_queued().is_none(), "and then another call is due");
    }

    #[test]
    fn the_trainers_own_category_wins_over_the_plan() {
        let coverage = vec![entry(VoiceCategory::Leadership, "How do you mentor?")];
        let progress = progress_over(&coverage);
        let options = TrainingOptions {
            category: Some("System design".to_owned()),
            ..TrainingOptions::default()
        };

        let (category, _, reason) = target(&progress, options, None, &AppConfig::default(), false);
        assert_eq!(category, VoiceCategory::SystemDesign);
        assert_eq!(reason, SelectionReason::RequestedCategory);
    }

    #[test]
    fn without_a_choice_the_plan_decides_and_says_why() {
        let mut coverage = Vec::new();
        for category in VoiceCategory::ALL {
            if *category == VoiceCategory::Behavioral {
                continue;
            }
            for index in 0..ReadinessConfig::default().target_samples {
                coverage.push(entry(*category, &format!("{category} {index}")));
            }
        }
        let progress = progress_over(&coverage);

        let (category, difficulty, reason) = target(
            &progress,
            TrainingOptions::default(),
            None,
            &AppConfig::default(),
            false,
        );
        assert_eq!(category, VoiceCategory::Behavioral);
        assert_eq!(reason, SelectionReason::WeakestCategory);
        assert_eq!(difficulty, 1, "an untrained category starts at level one");
    }

    #[test]
    fn the_difficulty_follows_the_ladder_unless_the_trainer_set_one() {
        assert_eq!(difficulty_for(ReadinessLevel::NotTrained), 1);
        assert_eq!(difficulty_for(ReadinessLevel::Basic), 2);
        assert_eq!(difficulty_for(ReadinessLevel::Usable), 3);
        assert_eq!(difficulty_for(ReadinessLevel::Strong), 4);
        assert_eq!(difficulty_for(ReadinessLevel::WellCalibrated), 5);

        let progress = progress_over(&[]);
        let (_, difficulty, _) = target(
            &progress,
            TrainingOptions {
                difficulty: Some(9),
                ..TrainingOptions::default()
            },
            None,
            &AppConfig::default(),
            false,
        );
        assert_eq!(difficulty, 5, "a level off the ladder is pulled onto it");
    }

    #[test]
    fn a_warm_up_is_always_asked_at_level_one() {
        let mut coverage = Vec::new();
        for index in 0..12 {
            coverage.push(entry(
                VoiceCategory::SystemDesign,
                &format!("design {index}"),
            ));
        }
        let progress = progress_over(&coverage);

        let (_, difficulty, _) = target(
            &progress,
            TrainingOptions::default(),
            None,
            &AppConfig::default(),
            true,
        );
        assert_eq!(
            difficulty, 1,
            "a warm-up is for the microphone, not for the candidate"
        );
    }
}
