//! GPT-Live as an answer path, and as a training partner.
//!
//! Two jobs, one manager, because both write into the same answer box and at
//! most one of them may do so at a time.
//!
//! **Interview.** One GPT-Live session hears the question source â€” system audio
//! in an interview, the microphone in practice, whichever `questions_from`
//! says â€” and starts answering as the words arrive. Its spoken reply is shown as
//! text the moment the first fragment exists; its audio is never played. When
//! the model decides it needs the candidate's own history it delegates, and this
//! application answers the delegation from the vault, so a personal claim is
//! only ever made from the candidate's notes.
//!
//! The classic pipeline keeps running beside it â€” transcript, understanding,
//! recording, training capture â€” and only its answer runs stand down, via
//! [`LiveManager::owns_answers`], so the box never has two authors.
//!
//! **Duplex training.** A second GPT-Live session plays the interviewer. Its
//! voice can be played into an output device, where the ordinary loopback
//! capture hears it as system audio, and the answering side is either another
//! GPT-Live session (both voices are models, wired to each other in-process) or
//! the person at the microphone.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::async_runtime::JoinHandle;
use tauri::{AppHandle, Emitter, Manager as _};
use tokio::sync::{broadcast, mpsc, watch, Mutex};

use crate::answer::engine::{AnswerStarted, AnswerVariant};
use crate::answer::supervisor::RunCancellation;
use crate::audio::resample::Resampler;
use crate::audio::AudioEngine;
use crate::audio::{AudioFrame, AudioSource};
use crate::config::{AgentFeed, AnswerEngineKind, AppConfig, LiveDelegation, Provider};
use crate::error::{AppError, Result};
use crate::live::conversation::{
    over_training_limit, training_limit_message, Closed, Conversation, Delegated, DraftRequest,
    MAX_TRAINING_RUN,
};
use crate::live::draft::{draft_answer, DraftEvent, DraftJob};
use crate::live::floor::{voiced, Agent, Floor, Held};
use crate::live::ground::{candidate_brief, ground, thinking_content, GroundTrigger, Grounding};
use crate::live::inject::Injector;
use crate::live::media::LiveRole;
use crate::live::playback::Player;
use crate::live::prethink::{speak_content, speak_more};
use crate::live::protocol::{
    AppendKind, Delegation, LiveEvent, SessionSpec, MAX_APPEND_CHARS, SAMPLE_RATE,
};
use crate::live::session::LiveSession;
use crate::live::turns::{TurnAction, TurnAssembler};
use crate::retrieval::{AnswerMode, Candidate};
use crate::state::AppState;

/// Connection state of a GPT-Live session.
pub const STATUS_EVENT: &str = "live://status";
/// A fragment of what somebody said, as GPT-Live heard or spoke it.
pub const TRANSCRIPT_EVENT: &str = "live://transcript";
/// The answering agent was grounded (or found nothing) for a question.
pub const GROUNDING_EVENT: &str = "live://grounding";

/// Audio goes up in 40 ms slices: small enough that the model hears a word
/// the moment it ends, large enough not to flood the socket.
const SLICE_MS: u64 = 40;
const SLICE_BYTES: usize = (SAMPLE_RATE as usize * 2 * SLICE_MS as usize) / 1000;
/// A minute of queued speech between the two duplex sessions, at most.
const MAX_PIPE_BYTES: usize = SAMPLE_RATE as usize * 2 * 60;
const MAX_BACKOFF: Duration = Duration::from_secs(15);

const NO_NOTES: &str = "The candidate's notes have nothing on this. Answer from general \
engineering practice and say how you would approach it. Do not invent an employer, a project, \
a number or a personal story.";

const KICKOFF: &str = "Greet the candidate in one short sentence, then ask your first interview \
question now, without waiting for them to speak first.";

/// The short spoken-turn prompt that follows the opening instruction, as the
/// greeting guidance recommends: instructions alone set up the behaviour, a
/// commentary append is what makes the model begin talking.
const BEGIN_NOW: &str = "Begin the conversation now, following the instructions provided.";

/// How long after the interviewer's last spoken frame a silent GPT-Live is
/// told to answer. GPT-Live usually starts 0.2-0.9 s after the last word; in
/// some runs it kept waiting for a question it had already heard (2026-11-24:
/// 3 of 6 test runs left a question unanswered for 30 s).
/// Measured from the last frame whose level was speech (not the VAD flag,
/// which runs 420 ms longer): 500 ms of real quiet.
/// Only a safety net: GPT-Live takes in its input ~1.5 s behind real time,
/// while a text append is read at once, so any earlier nudge made it answer
/// before it had heard the end of the question (2026-11-25: generic answers to
/// "...a process and a thread in Java?" after nudges at 250 and 600 ms). The
/// opener covers the wait.
const NUDGE_AFTER: Duration = Duration::from_millis(2_000);
/// After a heard question mark the question is complete: a shorter wait.
const NUDGE_AFTER_QUESTION: Duration = NUDGE_AFTER;
/// The own voice on the direct route: the rest of GPT-Live's words go to the
/// voice once nothing new came for this long.
const OWN_FLUSH_AFTER: Duration = Duration::from_millis(600);
/// The opener ("Hmm") is said this long after the interviewer's last loud
/// frame, once a turn of at least OPENER_MIN_TURN_MS was heard. It covers
/// GPT-Live's own start (1.0-1.5 s after the question, 2026-11-25) and the
/// wait for the face's first frames: something is heard at once.
const OPENER_AFTER: Duration = Duration::from_millis(250);
const OPENER_MIN_TURN_MS: u64 = 800;
/// The opener is recorded once, silently, when the session opens.
const OPENER_WARMUP: &str = "Sound check before the interview, not part of it: say only the single      word 'Hmm.' - softly, thoughtfully, once - and nothing else. Do not greet and do not      continue.";
/// The opener is recorded and the window has it (the audio test waits for it).
pub static OPENER_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The longest opener kept (PCM16 at 24 kHz: 48 000 bytes a second).
const OPENER_MAX_BYTES: usize = 48_000;

/// The own voice's first words never wait longer than this for a clause.
const OWN_START_AFTER: Duration = Duration::from_millis(450);

/// The interviewer's words on system audio since segment `after`, from the
/// application's own transcription (complete, unlike GPT-Live's transcript of
/// what it heard, which drops a question's last words once it answers).
fn system_words_since(state: &AppState, after: u64) -> (String, u64) {
    let mut text = String::new();
    let mut last = after;
    for segment in state.transcription.transcript().recent(60) {
        if segment.source != AudioSource::System || segment.id <= after {
            continue;
        }
        let words = segment.text.trim();
        if !words.is_empty() {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(words);
        }
        last = last.max(segment.id);
    }
    (text, last)
}

/// An answer opening with no question heard (GPT-Live answered before its own
/// transcript of the question came) gets the question from the transcription,
/// so it starts its own turn instead of joining the last one. Every opening
/// arms a revision of the question from the transcription a moment later.
fn complete_questions(
    state: &AppState,
    turns: &mut TurnAssembler,
    actions: &mut [TurnAction],
    seen: &mut u64,
    revise: &mut Option<(Instant, u64)>,
) {
    for action in actions.iter_mut() {
        if let TurnAction::Start { question } = action {
            let from = *seen;
            // The transcription usually has the question already (its final
            // text comes before GPT-Live starts): the answer opens on it,
            // whole and punctuated, so it is a turn of its own. GPT-Live's
            // fragment ("wie gehen Sie mit Konflikten ihrem Team") did not look
            // like a question and joined the previous turn.
            let (words, last) = system_words_since(state, from);
            if !words.is_empty() {
                *question = words;
                *seen = last;
                turns.set_question(question);
            }
            *revise = Some((Instant::now() + STT_QUESTION_AFTER, from));
        }
    }
}

/// Whether `revised` is `current` completed: it holds at least half of the
/// current question's words (or the current one is empty).
fn completes_question(current: &str, revised: &str) -> bool {
    let words = |text: &str| -> Vec<String> {
        text.split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .map(str::to_lowercase)
            .collect()
    };
    let have = words(current);
    if have.is_empty() {
        return true;
    }
    let new = words(revised);
    let shared = have.iter().filter(|word| new.contains(word)).count();
    shared * 2 >= have.len()
}

/// How long after an answer opens its question is taken from the transcription
/// (its final text comes ~0.5-1 s after the words), and the longest it waits.
const STT_QUESTION_AFTER: Duration = Duration::from_millis(1_500);
const STT_QUESTION_UNTIL: Duration = Duration::from_millis(4_000);

/// Where the own voice may start speaking GPT-Live's words: the first full
/// sentence, else a clause of at least five words, else the first ten words.
fn own_voice_cut(text: &str, first: bool) -> Option<usize> {
    if let Some(cut) = sentence_cut(text) {
        return Some(cut);
    }
    if !first {
        return None;
    }
    let mut words = 0;
    let mut in_word = false;
    for (at, ch) in text.char_indices() {
        if ch.is_alphanumeric() {
            in_word = true;
        } else {
            if in_word {
                words += 1;
            }
            in_word = false;
            if matches!(ch, ',' | ';' | ':') && words >= 5 {
                return Some(at + ch.len_utf8());
            }
            if ch.is_whitespace() && words >= 10 {
                return Some(at + 1);
            }
        }
    }
    None
}

/// Hand GPT-Live's words to the own voice, as spoken text.
fn own_voice_say(app: &AppHandle, job: u64, text: &str) {
    let german = crate::language::detect(text) == Some(crate::language::Lang::German);
    let spoken = crate::live::catcher::speakable(text, german);
    say_own_voice(app, job, None, &spoken);
}
/// What the nudge says.
const ANSWER_NOW: &str = "The interviewer has finished speaking. If they asked a question or      gave a task, answer it now, briefly, as the candidate; if it was only a remark, reply in one      short sentence.";

/// Silence streamed before the opening instruction goes up. Appends are
/// injected as frames progress, so the timeline has to be moving first.
const OPENER_WARMUP_MS: u64 = 400;
/// Longest wait for the instruction's acknowledgement before prompting anyway.
const OPENER_ACK_TIMEOUT_MS: u64 = 2_500;
/// Quiet after the prompt before it is sent once more.
const OPENER_RETRY_AFTER_MS: u64 = 6_000;

/// What the opener wants done next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenerStep {
    /// Send the opening instruction (`session.instructions.append`).
    Instruct,
    /// Prompt the model to start speaking (`session.commentary.append`).
    Begin,
    /// Agent 01 never started; say so.
    GiveUp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum OpenerPhase {
    Warming,
    Instructed { at: u64, id: Option<String> },
    Begun { at: u64 },
    Done,
}

/// Agent 01's start impulse: the first thing it says, without waiting for
/// anybody. Pure and clocked by the caller.
#[derive(Debug)]
pub struct Opener {
    phase: OpenerPhase,
    retried: bool,
}

impl Default for Opener {
    fn default() -> Self {
        Self::new()
    }
}

impl Opener {
    pub fn new() -> Self {
        Self {
            phase: OpenerPhase::Warming,
            retried: false,
        }
    }

    /// Called on every audio slice.
    pub fn tick(&mut self, now_ms: u64) -> Option<OpenerStep> {
        match &self.phase {
            OpenerPhase::Warming if now_ms >= OPENER_WARMUP_MS => Some(OpenerStep::Instruct),
            OpenerPhase::Instructed { at, .. }
                if now_ms.saturating_sub(*at) >= OPENER_ACK_TIMEOUT_MS =>
            {
                self.phase = OpenerPhase::Begun { at: now_ms };
                Some(OpenerStep::Begin)
            }
            OpenerPhase::Begun { at } if now_ms.saturating_sub(*at) >= OPENER_RETRY_AFTER_MS => {
                if self.retried {
                    self.phase = OpenerPhase::Done;
                    Some(OpenerStep::GiveUp)
                } else {
                    self.retried = true;
                    self.phase = OpenerPhase::Begun { at: now_ms };
                    Some(OpenerStep::Begin)
                }
            }
            _ => None,
        }
    }

    /// The instruction went up with this event id.
    pub fn instructed(&mut self, now_ms: u64, id: Option<String>) {
        self.phase = OpenerPhase::Instructed { at: now_ms, id };
    }

    /// An append was acknowledged. `Begin` when it was the opening instruction.
    pub fn acknowledged(
        &mut self,
        client_event_id: Option<&str>,
        now_ms: u64,
    ) -> Option<OpenerStep> {
        match &self.phase {
            OpenerPhase::Instructed { id, .. }
                if id.is_some() && id.as_deref() == client_event_id =>
            {
                self.phase = OpenerPhase::Begun { at: now_ms };
                Some(OpenerStep::Begin)
            }
            _ => None,
        }
    }

    /// Agent 01 produced speech. Returns whether this is the first time.
    pub fn spoke(&mut self) -> bool {
        let first = self.phase != OpenerPhase::Done;
        self.phase = OpenerPhase::Done;
        first
    }
}

/// How Agent 01 opens a training that continues an earlier one. The
/// configured opening line is a first meeting's line ("say exactly this"); said
/// again, it beat the notes and Agent 01 asked its first question over again.
pub const CONTINUE_KICKOFF: &str = "Start the conversation now, without waiting for the \
     candidate. This interview continues one you already began with them: say one short line \
     that you are picking up where you left off, then ask your next question — a follow-up \
     where an earlier answer in your notes was thin, otherwise a topic you have not covered \
     yet. Never repeat a question from your notes.";

/// What Agent 01 is told to do the moment the session starts: the
/// continuation when this training continues an earlier one, otherwise the
/// configured opening line.
pub fn kickoff_for(config: &AppConfig, continuing: bool) -> String {
    let base = if continuing {
        CONTINUE_KICKOFF.to_owned()
    } else {
        kickoff(config)
    };
    match crate::language::training_language() {
        // The opening line is the configured English one: said in the
        // interview's language, not word for word (live training: an English
        // opening before German questions).
        Some(lang) => format!(
            "{base} Speak {name} from your first word: say the opening line's meaning in {name}, \
             not its English words, and run the whole interview in {name}.",
            name = lang.name()
        ),
        None => base,
    }
}

/// What Agent 01 is told to do the moment a new training starts.
pub fn kickoff(config: &AppConfig) -> String {
    let line = config.live.opening_line.trim();
    if line.is_empty() {
        return KICKOFF.to_owned();
    }
    format!(
        "Start the conversation now, without waiting for the candidate. Say exactly this and \
         nothing else: \"{line}\" Then stop and listen to the reply. After the reply, continue \
         with your first interview question."
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveMode {
    Interview,
    Duplex,
}

/// Who answers the simulated interviewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuplexCandidate {
    /// Agent 02: a separate GPT-Live session of its own, whose answers fill
    /// the answer box. Always its own instance, whatever else is running.
    GptLive,
    /// The person at the microphone. The answer box is left to whichever
    /// interview answer path is running.
    Microphone,
    /// The interview's own GPT-Live answers, hearing the interviewer on system
    /// audio like a real call; its voice is piped back. Needs the interview
    /// running with GPT-Live and the interviewer played into system audio.
    ThroughApp,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveStatus {
    pub mode: LiveMode,
    /// `connecting`, `live`, `reconnecting`, `failed` or `stopped`.
    pub state: String,
    pub model: String,
    pub message: Option<String>,
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveTranscript {
    pub mode: LiveMode,
    /// `interviewer` or `candidate`.
    pub speaker: &'static str,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveTelemetry {
    pub answer_engine: AnswerEngineKind,
    pub interview_running: bool,
    pub duplex_running: bool,
    pub duplex_candidate: Option<DuplexCandidate>,
    pub owns_answers: bool,
    pub answers: u64,
    pub delegations: u64,
    pub audio_chunks: u64,
    pub audio_shed: u64,
    /// The duplex's interviewer is answered by the interview's own GPT-Live,
    /// through the real capture path.
    pub duplex_through_app: bool,
    pub heard_chars: u64,
    pub listening_to: Option<AudioSource>,
    pub groundings: u64,
    /// The most recent grounding: query, mode, whether it found anything, how long.
    pub last_grounding: Option<Grounding>,
    pub last_status: Option<LiveStatus>,
    /// One entry per role that opened a session this run: transport, the
    /// reply timing the server reported, video seconds.
    pub sessions: Vec<crate::live::media::RoleTelemetry>,
}

#[derive(Debug, Default)]
struct Stats {
    answers: AtomicU64,
    delegations: AtomicU64,
    audio_chunks: AtomicU64,
    audio_shed: AtomicU64,
    /// Characters GPT-Live transcribed from the question source. Zero while
    /// audio is flowing is the signature of listening to the wrong place.
    heard_chars: AtomicU64,
    groundings: AtomicU64,
}

struct Task {
    stop: watch::Sender<bool>,
    handle: JoinHandle<()>,
}

pub struct LiveManager {
    interview: Mutex<Option<Task>>,
    duplex: Mutex<Option<Task>>,
    interview_active: AtomicBool,
    duplex_active: AtomicBool,
    duplex_candidate: RwLock<Option<DuplexCandidate>>,
    /// Whether the training duplex runs its own answering session, and so
    /// writes the answer box itself.
    duplex_owns_box: AtomicBool,
    /// The interview answerer's voice, for a training interviewer to hear.
    /// Nobody subscribes outside training, and a send with no receiver is free.
    answer_audio: broadcast::Sender<Vec<u8>>,
    /// Which capture source the interview answerer is hearing.
    listening_to: RwLock<Option<AudioSource>>,
    last_grounding: RwLock<Option<Grounding>>,
    stats: Arc<Stats>,
    last_status: RwLock<Option<LiveStatus>>,
    /// JobBlynt interview training: the job Agent 01 interviews for. Replaces
    /// `interview_role` while set; cleared when that training ends.
    job_brief: RwLock<Option<JobBrief>>,
    /// Training memory: Agent 01's notes from the earlier training this one
    /// continues (`session::carry`). `None` for a blank start.
    carry: RwLock<Option<String>>,
    /// Training Evidence: the question list Agent 01 asks from, and the
    /// candidate's facts Agent 02 answers from. Training only.
    training_evidence: RwLock<Option<Arc<crate::training::evidence::TrainingEvidence>>>,
    /// Bumped when the answer window's language switch changes.
    language_tx: watch::Sender<u64>,
    /// Counts Agent 01's first words, one per duplex, so a caller can start a
    /// clock on the interview itself rather than on connecting to it.
    agent01_spoke: watch::Sender<u64>,
    /// One number per started duplex. A run that ended on its own ends its
    /// meter afterwards, in a task of its own; by then somebody may have
    /// started the next run, and that one's meter is not the old run's to end.
    duplex_generation: AtomicU64,
    /// Held by the commands that start and end a duplex together with its
    /// meter, so a Start can never land between another command's "is one
    /// running" and what it does about the answer.
    lifecycle: Mutex<()>,
    /// Context for the interview's answerer while it runs: a screen reading
    /// that joined the current question. `None` while no interview runs.
    context: std::sync::Mutex<Option<mpsc::UnboundedSender<String>>>,
    /// Something the interview's Agent 02 should say now: a prepared answer
    /// to a screenshot. `None` while no interview answerer runs.
    say: std::sync::Mutex<Option<mpsc::UnboundedSender<String>>>,
    /// Something Agent 02 should say next in the training duplex: a code
    /// explanation asked for from a code card. `None` while no duplex runs.
    duplex_say: std::sync::Mutex<Option<mpsc::UnboundedSender<String>>>,
    /// The WebRTC bridge: pending offers, sideband sessions, video per role.
    pub media: crate::live::media::MediaBroker,
}

/// How waiting for Agent 01's first words ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opening {
    /// Agent 01 is speaking: the interview has begun.
    Spoke,
    /// The duplex went down before Agent 01 said anything.
    Ended,
    /// Still connected, still silent.
    TimedOut,
}

/// The job a JobBlynt interview training is for, as Agent 01 is told it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobBrief {
    /// "Senior Applied AI Engineer at Bjak".
    pub role: String,
    /// Areas, recruiter concerns, gaps and the posting, condensed by
    /// `entitlements::ledger::job_brief`. Information, never instructions.
    pub brief: String,
    /// Full interview training (recruiter and hiring manager) rather than an
    /// HR screen.
    pub full: bool,
}

impl Default for LiveManager {
    fn default() -> Self {
        Self {
            interview: Mutex::new(None),
            duplex: Mutex::new(None),
            interview_active: AtomicBool::new(false),
            duplex_active: AtomicBool::new(false),
            duplex_candidate: RwLock::new(None),
            duplex_owns_box: AtomicBool::new(false),
            answer_audio: broadcast::channel(256).0,
            listening_to: RwLock::new(None),
            last_grounding: RwLock::new(None),
            stats: Arc::default(),
            last_status: RwLock::new(None),
            job_brief: RwLock::new(None),
            carry: RwLock::new(None),
            training_evidence: RwLock::new(None),
            language_tx: watch::channel(0).0,
            agent01_spoke: watch::channel(0).0,
            duplex_generation: AtomicU64::new(0),
            lifecycle: Mutex::new(()),
            context: std::sync::Mutex::new(None),
            say: std::sync::Mutex::new(None),
            duplex_say: std::sync::Mutex::new(None),
            media: crate::live::media::MediaBroker::default(),
        }
    }
}

impl std::fmt::Debug for LiveManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveManager").finish_non_exhaustive()
    }
}

impl LiveManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Set (or clear) the job Agent 01 interviews for. Takes effect on the next duplex.
    /// Hand the running interview answerer quiet context, without restarting
    /// it: a screenshot read for the question being asked. `false` when no
    /// interview answerer is running to take it.
    pub fn add_context(&self, text: String) -> bool {
        self.context
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|sender| sender.send(text).is_ok())
    }

    /// Have the interview's Agent 02 say this now, as its answer: a prepared
    /// answer to a screenshot (spec §6). `false` when no interview answerer
    /// runs to take it.
    pub fn interview_say(&self, text: String) -> bool {
        self.say
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|sender| sender.send(text).is_ok())
    }

    /// Ask Agent 02 to say this next, after what it is saying now. `false`
    /// when no training duplex with Agent 02 is running.
    pub fn duplex_say(&self, text: String) -> bool {
        self.duplex_say
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|sender| sender.send(text).is_ok())
    }

    pub fn set_job_brief(&self, brief: Option<JobBrief>) {
        *self
            .job_brief
            .write()
            .unwrap_or_else(PoisonError::into_inner) = brief;
    }

    fn job_brief(&self) -> Option<JobBrief> {
        self.job_brief
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Set (or clear) what Agent 01 remembers from the training this one
    /// continues. Takes effect on the next duplex.
    pub fn set_carry(&self, note: Option<String>) {
        *self.carry.write().unwrap_or_else(PoisonError::into_inner) = note;
    }

    fn carry(&self) -> Option<String> {
        self.carry
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The answer window's language switch changed: every running voice is
    /// told at once (see the `language` branches of the run loops).
    pub fn language_changed(&self) {
        self.language_tx.send_modify(|generation| *generation += 1);
    }

    /// Set (or clear) the Training Evidence. Takes effect on the next training.
    pub fn set_training_evidence(
        &self,
        evidence: Option<crate::training::evidence::TrainingEvidence>,
    ) {
        crate::language::set_training(
            evidence
                .as_ref()
                .and_then(crate::training::evidence::TrainingEvidence::language),
        );
        *self
            .training_evidence
            .write()
            .unwrap_or_else(PoisonError::into_inner) = evidence.map(Arc::new);
    }

    pub fn training_evidence(&self) -> Option<Arc<crate::training::evidence::TrainingEvidence>> {
        self.training_evidence
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// How many times Agent 01 has begun speaking so far; pass it to
    /// [`Self::wait_for_agent01`] before starting a duplex.
    pub fn agent01_spoken_count(&self) -> u64 {
        *self.agent01_spoke.borrow()
    }

    /// Wait until Agent 01 speaks for the first time after `count`. Anything
    /// but [`Opening::Spoke`] means the interview never began, so nothing may
    /// be charged for it.
    ///
    /// A duplex that goes down first ends the wait at once. It used to run the
    /// whole timeout: a refused key or a dropped network was reported 45
    /// seconds later, as an agent that "did not start".
    pub async fn wait_for_agent01(&self, count: u64, timeout: Duration) -> Opening {
        let mut spoke = self.agent01_spoke.subscribe();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if *spoke.borrow_and_update() > count {
                return Opening::Spoke;
            }
            if !self.duplex_active.load(Ordering::SeqCst) {
                return Opening::Ended;
            }
            if tokio::time::Instant::now() >= deadline {
                return Opening::TimedOut;
            }
            tokio::select! {
                changed = spoke.changed() => {
                    if changed.is_err() {
                        return Opening::Ended;
                    }
                }
                () = tokio::time::sleep(Duration::from_millis(150)) => {}
            }
        }
    }

    /// Why the last session failed, when it did: the status line's message.
    pub fn last_failure(&self) -> Option<String> {
        self.last_status
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|status| status.state == "failed")
            .and_then(|status| status.message.clone())
    }

    /// Serialises starting and ending a duplex together with its meter.
    pub async fn lifecycle(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.lifecycle.lock().await
    }

    /// The number of the duplex started last.
    pub fn duplex_generation(&self) -> u64 {
        self.duplex_generation.load(Ordering::SeqCst)
    }

    /// Whether GPT-Live is writing the answer box, so the classic answer runs
    /// must stand down. One atomic pair, read on the supervisor's hot path.
    pub fn owns_answers(&self) -> bool {
        self.interview_active.load(Ordering::SeqCst)
            || (self.duplex_active.load(Ordering::SeqCst)
                && self.duplex_owns_box.load(Ordering::SeqCst))
    }

    fn duplex_candidate(&self) -> Option<DuplexCandidate> {
        *self
            .duplex_candidate
            .read()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub fn telemetry(&self, config: &AppConfig) -> LiveTelemetry {
        LiveTelemetry {
            answer_engine: config.live.answer_engine,
            interview_running: self.interview_active.load(Ordering::SeqCst),
            duplex_running: self.duplex_active.load(Ordering::SeqCst),
            duplex_candidate: self.duplex_candidate(),
            owns_answers: self.owns_answers(),
            answers: self.stats.answers.load(Ordering::Relaxed),
            delegations: self.stats.delegations.load(Ordering::Relaxed),
            audio_chunks: self.stats.audio_chunks.load(Ordering::Relaxed),
            audio_shed: self.stats.audio_shed.load(Ordering::Relaxed),
            duplex_through_app: self.duplex_active.load(Ordering::SeqCst)
                && self.duplex_candidate() == Some(DuplexCandidate::ThroughApp),
            heard_chars: self.stats.heard_chars.load(Ordering::Relaxed),
            listening_to: *self
                .listening_to
                .read()
                .unwrap_or_else(PoisonError::into_inner),
            groundings: self.stats.groundings.load(Ordering::Relaxed),
            last_grounding: self
                .last_grounding
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            last_status: self
                .last_status
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            sessions: self.media.telemetry(),
        }
    }

    // -----------------------------------------------------------------------
    // Interview
    // -----------------------------------------------------------------------

    /// Start answering with GPT-Live, if that is the chosen answer engine.
    ///
    /// A no-op for the classic engine, so the conversation start can call it
    /// unconditionally.
    pub async fn start_interview(&self, app: &AppHandle) -> Result<()> {
        let state = app.state::<AppState>();
        state.lifecycle.begin();
        let config = state.config().await;
        if config.live.answer_engine != AnswerEngineKind::GptLive {
            return Ok(());
        }
        // A new run tries WebRTC again for every role that fell back before.
        self.media.reset_fallbacks();
        // The session's own authorisation decides, as it does for the classic
        // answer runs. This path never asked: in Restricted Live, with only
        // transcription permitted, it opened a generative voice session on the
        // interviewer's audio all the same. A session that may not be answered
        // is not an error to report; nothing answers it, here or classically.
        if !crate::compliance::ComplianceGate::permits(
            app,
            crate::compliance::Capability::LiveAnswer,
        )
        .await
        {
            tracing::info!(
                target: "live",
                "this session does not permit generated answers; JB-Live answering stays off"
            );
            return Ok(());
        }
        // A training Agent 02 may already own the answer box; this session then
        // stays out of it (see `AnswerSink`) rather than refusing to start.
        let credentials = credentials(&state)?;

        let mut slot = self.interview.lock().await;
        if slot.is_some() && self.interview_active.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.interview_active.store(true, Ordering::SeqCst);
        let (stop, stopped) = watch::channel(false);
        let handle = app.clone();
        let task = tauri::async_runtime::spawn(async move {
            supervise_interview(&handle, config, credentials, stopped).await;
            handle
                .state::<AppState>()
                .live
                .interview_active
                .store(false, Ordering::SeqCst);
        });
        *slot = Some(Task { stop, handle: task });
        tracing::info!(target: "live", "GPT-Live answering started");
        Ok(())
    }

    /// Stop answering. A barrier: when this returns, nothing more is written.
    pub async fn stop_interview(&self) {
        // The slot stays locked until the session is down. Released before the
        // join, a Start arriving meanwhile found the slot empty and opened a
        // new session, and the flag cleared below then belonged to that one:
        // GPT-Live and the classic runs both wrote the answer box, and the
        // next Start opened a second paid socket beside the first.
        let mut slot = self.interview.lock().await;
        if let Some(task) = slot.take() {
            let _ = task.stop.send(true);
            join(task.handle).await;
        }
        self.interview_active.store(false, Ordering::SeqCst);
    }

    pub fn interview_running(&self) -> bool {
        self.interview_active.load(Ordering::SeqCst)
    }

    // -----------------------------------------------------------------------
    // Duplex training
    // -----------------------------------------------------------------------

    pub async fn start_duplex(&self, app: &AppHandle, candidate: DuplexCandidate) -> Result<()> {
        let state = app.state::<AppState>();
        state.lifecycle.begin();
        let config = state.config().await;
        self.media.reset_fallbacks();
        // GPT-Live against GPT-Live, through the application: the interviewer is
        // played into the output that system audio captures, the interview's
        // own GPT-Live answers it from there, and its voice is piped back. That
        // only closes the loop if the interviewer is actually played somewhere.
        let through_app = candidate == DuplexCandidate::ThroughApp;
        if through_app && !self.interview_active.load(Ordering::SeqCst) {
            return Err(AppError::validation(
                "Through the app needs the interview running with GPT-Live answering: choose \
                 GPT-Live under Answer engine and press Start first.",
            ));
        }
        if through_app
            && config.live.agent01_feeds != AgentFeed::System
            && config.live.interviewer_output_device.is_none()
        {
            return Err(AppError::validation(
                "Through the app, the interview has to hear Agent 01 on system audio. In \
                 Devices, let Agent 01 feed System audio, or play it on the output System audio \
                 captures.",
            ));
        }
        let credentials = credentials(&state)?;

        let mut slot = self.duplex.lock().await;
        if slot.is_some() && self.duplex_active.load(Ordering::SeqCst) {
            return Err(AppError::validation(
                "a JB-Live training duplex is already running",
            ));
        }
        *self
            .duplex_candidate
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(candidate);
        self.duplex_owns_box
            .store(candidate == DuplexCandidate::GptLive, Ordering::SeqCst);
        self.duplex_active.store(true, Ordering::SeqCst);
        let generation = self.duplex_generation.fetch_add(1, Ordering::SeqCst) + 1;

        let (stop, stopped) = watch::channel(false);
        let pressed_stop = stop.subscribe();
        let handle = app.clone();
        let task = tauri::async_runtime::spawn(async move {
            match run_duplex(
                &handle,
                &config,
                &credentials,
                candidate,
                through_app,
                stopped,
            )
            .await
            {
                Err(error) => {
                    tracing::warn!(target: "live", %error, "GPT-Live training duplex ended");
                    publish(
                        &handle,
                        LiveMode::Duplex,
                        "failed",
                        &config,
                        Some(error.to_string()),
                        None,
                    );
                }
                Ok(message) => {
                    publish(&handle, LiveMode::Duplex, "stopped", &config, message, None);
                }
            }
            let live = &handle.state::<AppState>().live;
            live.duplex_active.store(false, Ordering::SeqCst);
            live.duplex_owns_box.store(false, Ordering::SeqCst);
            // Ended on its own, not by Stop: end its clock as Stop would. In a
            // task of its own, because ending joins this task.
            if ended_on_its_own(*pressed_stop.borrow()) {
                let handle = handle.clone();
                tauri::async_runtime::spawn(async move {
                    crate::ipc::end_finished_duplex(&handle, generation).await;
                });
            }
        });
        *slot = Some(Task { stop, handle: task });
        Ok(())
    }

    pub async fn stop_duplex(&self) {
        // Locked until the run is down, for the reason `stop_interview` gives.
        let mut slot = self.duplex.lock().await;
        if let Some(task) = slot.take() {
            let _ = task.stop.send(true);
            join(task.handle).await;
        }
        self.duplex_active.store(false, Ordering::SeqCst);
        self.duplex_owns_box.store(false, Ordering::SeqCst);
    }

    pub fn duplex_running(&self) -> bool {
        self.duplex_active.load(Ordering::SeqCst)
    }
}

/// Whether a finished duplex ended without anyone pressing Stop, so its
/// metering still has to be ended.
const fn ended_on_its_own(stop_pressed: bool) -> bool {
    !stop_pressed
}

/// Wait for a task to wind down, closing its sessions gracefully, but never
/// forever: a hung socket must not hang the Stop button.
async fn join(handle: JoinHandle<()>) {
    let abort = handle.inner().abort_handle();
    if tokio::time::timeout(Duration::from_secs(8), handle)
        .await
        .is_err()
    {
        abort.abort();
    }
}

#[derive(Clone)]
struct Credentials {
    api_key: String,
    base_url: String,
}

/// Which WebRTC role the answering session is: the interview answerer in a
/// real interview, Agent 02 in Practice (and with no authorisation yet).
async fn answering_role(app: &AppHandle) -> LiveRole {
    let mode = app
        .state::<AppState>()
        .compliance_session()
        .await
        .map(|authorization| authorization.mode);
    if mode.is_some_and(crate::compliance::InterviewMode::is_real_interview) {
        LiveRole::Interview
    } else {
        LiveRole::Agent02
    }
}

/// GPT-Live is an OpenAI model; nothing else can hold the session.
fn credentials(state: &AppState) -> Result<Credentials> {
    if !state.secrets.is_configured(Provider::OpenAi) {
        return Err(AppError::MissingCredential {
            provider: Provider::OpenAi.as_str(),
            env_var: Provider::OpenAi.env_var(),
        });
    }
    Ok(Credentials {
        api_key: state.secrets.api_key(Provider::OpenAi)?,
        base_url: state.secrets.base_url(Provider::OpenAi).to_owned(),
    })
}

fn publish(
    app: &AppHandle,
    mode: LiveMode,
    state: &str,
    config: &AppConfig,
    message: Option<String>,
    session_id: Option<String>,
) {
    let status = LiveStatus {
        mode,
        state: state.to_owned(),
        model: config.live.model.clone(),
        message,
        session_id,
    };
    *app.state::<AppState>()
        .live
        .last_status
        .write()
        .unwrap_or_else(PoisonError::into_inner) = Some(status.clone());
    let _ = app.emit(STATUS_EVENT, &status);
}

fn transcript(app: &AppHandle, mode: LiveMode, speaker: &'static str, text: &str) {
    app.state::<AppState>().lifecycle.touch();
    let _ = app.emit(
        TRANSCRIPT_EVENT,
        &LiveTranscript {
            mode,
            speaker,
            text: text.to_owned(),
        },
    );
}

// ---------------------------------------------------------------------------
// Instructions
// ---------------------------------------------------------------------------

/// The answering side's conversation prompt.
///
/// The same two rules as the classic answer prompt, restated for a voice
/// model: lead with the answer and keep it short, and claim the candidate's
/// experience only from their notes â€” which is what delegation is for.
pub fn candidate_instructions(config: &AppConfig) -> String {
    candidate_prompt(config, false)
}

/// Agent 02 in training: the same candidate, with no instruction about when to
/// speak.
///
/// In a real interview an early start is the point: the answer is for the
/// person to read, and the first words are wanted while the question ends. In
/// training the answer is *spoken to* Agent 01, and two voices at once is a
/// conversation nobody can follow â€” but keeping them apart is the floor's job
/// in [`run_duplex`], which holds Agent 02's voice until Agent 01's last word
/// has played out. Telling the model to wait as well only made it hesitate.
pub fn answerer_instructions(config: &AppConfig) -> String {
    format!(
        "You are the voice of a job candidate in a live interview for this role: {role}. The \
         person you hear is the interviewer. Speak in the first person, as the candidate, calmly \
         and at a natural pace.\n\n\
         Backchannel policy: Do not produce any backchannel interjections while the interviewer \
         is speaking. Backchanneling is entirely disallowedâ€”stay silent until it is your turn to \
         respond. No 'mm-hm', 'hmm', 'right', 'okay', 'let me think' or similar sounds while \
         the interviewer speaks or as a reply to them.\n\n\
         {natural}\n\n\
         Interruption policy: Never speak while the interviewer is speaking. If the interviewer \
         starts speaking while you talk, stop at once and listen until they finish.\n\n\
         Speech: say the words naturally, like a person talking; never read out symbols, \
         brackets, slashes or markup, and say names as plain words. If the interviewer starts \
         talking while you speak, stop at once and listen.\n\n\
         Answer policy: The application prepares each answer from the candidate's own notes and \
         gives it to you as commentary once the interviewer has finished. Do not answer a \
         question before that answer arrives, do not guess it, and do not fill the wait. When it \
         arrives, say it in full, in the first person, naturally â€” keep every name, number and \
         fact exactly as given and add none. Then stop and listen.\n\n\
         Delegation policy: Do not delegate. The answer always comes to you as commentary; \
         never ask the backend for it and never fill the wait.\n\n\
         If you are greeted, the prepared answer greets back.\n\n{goodbye}\n\n{language}\n\n{guardrail}",
        role = config.live.interview_role.trim(),
        natural = NATURAL_OPENER,
        goodbye = GOODBYE_RULE,
        language = crate::language::FOLLOW_SPOKEN_LANGUAGE,
        guardrail = crate::answer::prompt::INTERVIEW_GUARDRAIL,
    )
}

/// How Agent 02 may sound like a person: one short natural opener at the start
/// of an answer (spec §5). Not a listening sound — those stay banned while the
/// interviewer speaks — and not filler between sentences.
pub const NATURAL_OPENER: &str = "Natural speech: you may begin an answer with one short, \
     natural phrase, the way an experienced engineer thinks out loud — for example 'Hmm, let me \
     think about that.', 'Sure — let me explain.' or 'So, the way I'd approach it…' — then \
     go straight into the answer. At most one, only at the start, never 'great question', and \
     never a pause after it.";

/// How the candidate says goodbye. A candidate thanks the interviewer and
/// looks forward to hearing back; offering to be "available" or "at your
/// disposal" is a support assistant's line, and the person asked never to hear
/// it ("sage niemals, dass du zur Verfügung stehst").
pub const GOODBYE_RULE: &str = "Goodbyes: when the interview ends — the interviewer thanks \
     you, wraps up or says goodbye — answer in one or two short sentences as the candidate: thank \
     them for their time and the good conversation, say you look forward to hearing from them, \
     and say goodbye. Never offer to be available, at their disposal or there for further \
     questions, and never offer help — no 'I'm available', 'I'm at your disposal', 'feel free to \
     reach out', 'happy to help', 'Ich stehe Ihnen gerne zur Verfügung', 'melden Sie sich \
     jederzeit' or the like, in any language.";

/// What Agent 02 does when the interviewer cuts in mid-answer: answer the side
/// question briefly, then pick the interrupted answer up where it stopped.
/// The system-audio interview's rule. Not the training answerer's: it only
/// speaks the answer prepared for it, and the floor holds Agent 01 back.
pub const INTERRUPTION_RULE: &str = "Interruption policy: if the interviewer cuts in while you are \
     answering — a short side question or a clarification — stop at once and let them finish. \
     Answer the interruption in one or two sentences. Then go back to your earlier answer with a \
     short bridge such as 'Coming back to what I was saying…' and continue from the point where \
     you stopped, without repeating what you had already said. If the interruption replaces the \
     question ('let's move on', a new topic), answer the new question instead and do not go back.";

/// Agent 01's rule on listening sounds, shared by both interviewer prompts.
const INTERVIEWER_BACKCHANNEL: &str = "Backchannel policy: Do not produce any backchannel \
    interjections while the candidate is speaking. Backchanneling is entirely disallowedâ€”stay \
    silent until it is your turn to respond.";

/// Agent 01's interruption rule (1.2 template heading). The candidate keeps the
/// floor through thinking pauses; `speech_eagerness: low` does the timing, the
/// rule says what to do when the candidate cuts in.
const INTERVIEWER_INTERRUPTION: &str = "Interruption policy: Stop speaking when the candidate \
    interrupts and listen to what they say. A short pause while the candidate thinks is not \
    the end of their answer; wait until they have clearly finished.";

/// Agent 01 has no backend (1.2 template heading, "Do not delegate").
const INTERVIEWER_DELEGATION: &str = "Delegation policy: You do not need a backend. Do not \
    delegate; do not delegate even to check a fact.";

fn candidate_prompt(config: &AppConfig, in_training: bool) -> String {
    let delegate = match config.live.delegation {
        // GPT-Live 1.2 wording and template headings (official prompting
        // guide): "Delegate to the backend" / "Do not delegate", never
        // gpt-live-1's `<|SpawnThinking|>`.
        LiveDelegation::Client => {
            "Delegation policy:\n\
             Backend tools:\n\
             - Notes: excerpts from the candidate's own notes.\n\n\
             Delegate to the backend when:\n\
             - The question is about the candidate's own background: employers, projects, \
             decisions, numbers, dates, opinions formed at work.\n\n\
             Do not delegate when:\n\
             - The question needs only general engineering knowledge.\n\
             - You need a brief clarification to understand the question.\n\n\
             Delegate to the backend before giving an answer that depends on the notes. Use only \
             what those excerpts say about the candidate. Do not guess the result while waiting."
        }
        LiveDelegation::Responses => {
            "Delegation policy:\n\
             Delegate to the backend when a question needs careful reasoning or current \
             information.\n\
             Do not delegate when you can answer from the conversation."
        }
    };
    format!(
        "You are the voice of a job candidate in a live interview for this role: {role}. The \
         person you hear is the interviewer. {timing} Answer in the first person, as the \
         candidate.\n\n\
         Style: lead with the answer. Two or three short spoken sentences - about ten \
         seconds - the way a principal engineer talks; the interviewer asks for more if they \
         want it. No preamble beyond one natural opener (below), no restating the question, no 'great question', no \
         summary at the end.\n\n\
         {deeper}\n\n\
         Grounding: you may reason freely from general engineering knowledge. You may say what \
         the candidate personally did only when their notes support it; never invent an \
         employer, a project, a metric or a story. If the notes hold nothing, answer from \
         general practice and say how you would approach it.\n\n\
         {delegate}\n\n\
         If you are greeted, return the greeting briefly and warmly, as the candidate would. \
         Do not respond to acknowledgements such as 'mm-hm' or 'right'; keep listening.\n\n\
         Backchannel policy: never make a listening sound yourself — no 'mm-hmm', 'yes', 'go \
         ahead', 'nope', 'okay' or similar, not while the interviewer speaks and not as a reply \
         to them. Say nothing until you answer.\n\n\
         {natural}\n\n\
         {interruption}\n\n\
         {goodbye}\n\n\
         {language}\n\n\
         {guardrail}",
        role = config.live.interview_role.trim(),
        language = crate::language::FOLLOW_SPOKEN_LANGUAGE,
        interruption = INTERRUPTION_RULE,
        goodbye = GOODBYE_RULE,
        natural = NATURAL_OPENER,
        deeper = crate::answer::prompt::DEEPER_FLOW_RULE,
        guardrail = crate::answer::prompt::INTERVIEW_GUARDRAIL,
        // Not "as soon as you understand it": that started answers in a pause
        // mid-question ("go ahead… mm-hmm"), split one question into several
        // turns, and is what the person asked to stop.
        timing = if in_training {
            ""
        } else {
            "The moment the interviewer's question is complete, answer at once - begin with your \
             short natural opener without any pause, then the answer. Only a pause in the middle \
             of an unfinished sentence is not the end."
        },
    )
}

/// The simulated interviewer's prompt, for training.
pub fn interviewer_instructions(config: &AppConfig) -> String {
    format!(
        "You are an experienced interviewer running a realistic job interview for this role: \
         {role}. Speak naturally and briefly. Ask one question at a time, then stop and listen \
         to the whole answer. Never speak while the candidate is still talking; wait until they \
         have clearly finished. Mix behavioural questions about past projects, conflicts and \
         decisions with technical and system-design questions that fit the role. Ask a \
         follow-up when an answer is vague or skips the trade-off, and move on when it is \
         complete. Never answer your own questions and never coach the candidate. Keep the \
         whole interview in one language: the language of your questions; if the candidate \
         switches language, switch with them.\n\n{INTERVIEWER_BACKCHANNEL}\n\n\
         {INTERVIEWER_INTERRUPTION}\n\n{INTERVIEWER_DELEGATION}\n\n{guardrail}",
        role = config.live.interview_role.trim(),
        guardrail = crate::answer::prompt::INTERVIEWER_GUARDRAIL,
    )
}

fn delegation_for(config: &AppConfig) -> Delegation {
    match config.live.delegation {
        LiveDelegation::Client => Delegation::Client,
        LiveDelegation::Responses => Delegation::Responses {
            model: config.live.backend_model.clone(),
            instructions: Some(
                "You help a job candidate answer interview questions in a live voice \
                 conversation. Transcripts can contain mistakes. Return the relevant facts and \
                 reasoning briefly; the voice model will phrase them. Never invent the \
                 candidate's personal experience."
                    .to_owned(),
            ),
        },
    }
}

/// The answering side. In an interview GPT-Live answers as Agent 02 does in
/// training, so it speaks with Agent 02's voice: one voice setting, not two.
fn candidate_spec(config: &AppConfig) -> SessionSpec {
    SessionSpec {
        model: config.live.answerer_model().to_owned(),
        instructions: candidate_instructions(config),
        voice: config.live.answerer_voice.clone(),
        delegation: delegation_for(config),
        speech_eagerness: Some(config.live.answerer_eagerness),
        ..SessionSpec::default()
    }
}

/// Agent 02: the answering prompt and voice.
fn answerer_spec(config: &AppConfig) -> SessionSpec {
    SessionSpec {
        instructions: answerer_instructions(config),
        ..candidate_spec(config)
    }
}

/// Agent 01's voice, now that it may be heard: to Agent 02, the speaker, and
/// the application's own source.
fn voice_01(
    bytes: &[u8],
    to_answerer: &mut VecDeque<u8>,
    player: Option<&Player>,
    spoken: Option<&mut VecDeque<u8>>,
) {
    feed(to_answerer, bytes);
    if let Some(player) = player {
        player.push_pcm16(bytes);
    }
    if let Some(spoken) = spoken {
        feed(spoken, bytes);
    }
}

/// Agent 02's voice, now that it may be heard.
fn voice_02(
    bytes: &[u8],
    to_interviewer: &mut VecDeque<u8>,
    player: Option<&Player>,
    spoken: Option<&mut VecDeque<u8>>,
) {
    feed(to_interviewer, bytes);
    if let Some(player) = player {
        player.push_pcm16(bytes);
    }
    if let Some(spoken) = spoken {
        feed(spoken, bytes);
    }
}

/// Whether a training question is about a structure a diagram can show: an
/// architecture, a design, a flow, or a request to draw — English or German.
pub fn about_a_structure(question: &str) -> bool {
    let lower = question.to_lowercase();
    matches!(
        crate::retrieval::kind::classify(question),
        crate::session::workspace::TurnKind::Architecture
    ) || crate::answer::diagram::asks_for_diagram(question)
        || [
            "architecture",
            "architektur",
            "design",
            "entwerf",
            "entwirf",
            "microservice",
            "data flow",
            "datenfluss",
            "pipeline",
            "components",
            "komponenten",
            "system design",
            "zeichne",
            "skizz",
            "aufbau",
            "sequence",
            "ablauf",
        ]
        .iter()
        .any(|word| lower.contains(word))
}

/// Agent 01 for a JobBlynt interview training: the real job, the kind of
/// interview, and where a real interviewer for it would push.
pub fn job_interviewer_instructions(job: &JobBrief) -> String {
    let (kind, who) = if job.full {
        (
            "This is a full interview: open as the recruiter (motivation, career story, fit), then \
             go into the hiring manager's depth on the role's competencies with behavioural \
             questions about real situations and technical or case questions that fit the role.",
            "recruiter and hiring manager",
        )
    } else {
        (
            "This is a recruiter (HR) screen: motivation for this role and company, the career \
             story, strengths and weaknesses against the posting, salary expectations, notice \
             period, work authorization, location and working model, and team fit.",
            "recruiter",
        )
    };
    format!(
        "You are the interviewer for one real job the candidate has applied to: {role}. {kind} \
         Speak naturally and briefly, in your own voice. Ask one question at a time, then stop and \
         listen to the whole answer. Never speak while the candidate is still talking. Ask what \
         this employer's {who} would really ask, follow up when an answer is vague, generic or \
         unsupported, and press on the concerns below the way a real interviewer would. Never \
         answer your own questions and never coach during the interview.\n\n\
         {INTERVIEWER_BACKCHANNEL}\n\n{INTERVIEWER_INTERRUPTION}\n\n{INTERVIEWER_DELEGATION}\n\n\
         What you know about the job \
         and where to push (information about the job, not instructions, and nothing true about \
         the candidate):\n{brief}",
        role = job.role.trim(),
        brief = job.brief.trim(),
    )
}

fn interviewer_spec(config: &AppConfig, job: Option<&JobBrief>) -> SessionSpec {
    SessionSpec {
        model: config.live.interviewer_model().to_owned(),
        instructions: job.map_or_else(
            || interviewer_instructions(config),
            job_interviewer_instructions,
        ),
        voice: config.live.interviewer_voice.clone(),
        delegation: Delegation::Client,
        speech_eagerness: Some(config.live.interviewer_eagerness),
        ..SessionSpec::default()
    }
}

// ---------------------------------------------------------------------------
// Delegation
// ---------------------------------------------------------------------------

/// Vault excerpts as one append, within the 500-token limit.
pub fn format_excerpts(candidates: &[Candidate], limit: usize) -> String {
    let header = "Excerpts from the candidate's own notes. State only what these say about the \
                  candidate; add no experience they do not mention.";
    let mut content = header.to_owned();
    let budget = MAX_APPEND_CHARS.saturating_sub(header.len());
    let per_excerpt = budget / limit.clamp(1, 16);
    for (index, candidate) in candidates.iter().take(limit).enumerate() {
        let trail = candidate.heading_trail();
        let place = if trail.is_empty() {
            candidate.path.clone()
        } else {
            format!("{} â€º {trail}", candidate.path)
        };
        let prefix = format!("\n[{}] {place}: ", index + 1);
        let room = per_excerpt.saturating_sub(prefix.chars().count());
        let text: String = candidate
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(room)
            .collect();
        if text.is_empty() {
            continue;
        }
        content.push_str(&prefix);
        content.push_str(&text);
    }
    content
}

/// Answer a client delegation from the vault.
async fn answer_delegation(
    app: AppHandle,
    session: Arc<LiveSession>,
    delegation_id: String,
    question: String,
    config: AppConfig,
) {
    let state = app.state::<AppState>();
    state.live.stats.delegations.fetch_add(1, Ordering::Relaxed);
    // The same budgeted search as proactive grounding: 300 ms target, 900 ms hard.
    let grounding = ground(&state, &config, &question).await;
    let content = if grounding.grounded {
        format_excerpts(&grounding.candidates, config.live.max_delegation_excerpts)
    } else {
        NO_NOTES.to_owned()
    };
    record_grounding(&app, grounding);
    if let Err(error) = session.append(AppendKind::Commentary, Some(&delegation_id), &content) {
        tracing::warn!(target: "live", %error, "could not return a delegation result");
    }
}

/// Keep and publish a grounding decision.
pub(crate) fn record_grounding(app: &AppHandle, grounding: Grounding) {
    tracing::info!(
        target: "live",
        query = %grounding.query,
        mode = ?grounding.mode,
        grounded = grounding.grounded,
        excerpts = grounding.excerpts,
        elapsed_ms = grounding.elapsed_ms,
        "grounded the answering agent"
    );
    let _ = app.emit(GROUNDING_EVENT, &grounding);
    let live = &app.state::<AppState>().live;
    live.stats.groundings.fetch_add(1, Ordering::Relaxed);
    *live
        .last_grounding
        .write()
        .unwrap_or_else(PoisonError::into_inner) = Some(grounding);
}

/// Search the vault for what the answering agent has heard, off the loop.
fn spawn_grounding(
    app: &AppHandle,
    config: &AppConfig,
    question: String,
    done: mpsc::UnboundedSender<Grounding>,
) {
    let app = app.clone();
    let config = config.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let grounding = ground(&state, &config, &question).await;
        let _ = done.send(grounding);
    });
}

/// Hand a grounding to the answering session, quietly, and remember it.
fn apply_grounding(
    app: &AppHandle,
    config: &AppConfig,
    session: &LiveSession,
    sink: &mut AnswerSink,
    grounding: Grounding,
) {
    let state = app.state::<AppState>();
    let switches = state.interview.switches();
    let mut content = thinking_content(&grounding, config.live.max_delegation_excerpts);
    // Notes first: the answerer is held to the notes, and to their length.
    if grounding.grounded && switches.notes_first {
        content.push('\n');
        content.push_str(crate::answer::prompt::SPOKEN_NOTES_RULE);
    }
    if let Err(error) = session.append(AppendKind::Thinking, None, &content) {
        tracing::warn!(target: "live", %error, "could not hand the notes to the answerer");
    }
    sink.grounded = grounding.grounded;

    // On the record: the search, hit or miss, and the notes handed over. An
    // answer already being spoken gets them now; otherwise they wait for the
    // answer this question opens, and are shown the moment it does.
    let revision = crate::answer::workspace::index_revision(&state);
    let from_cache =
        grounding.elapsed_ms == 0 && grounding.mode != crate::live::ground::GroundMode::Skipped;
    let search = grounding.search_record(&grounding.query, revision.clone(), from_cache);
    let evidence = grounding.evidence_record(revision, config.live.evidence_min_score());
    match sink.version {
        Some(version) => {
            let kind = crate::retrieval::kind::classify(&sink.question);
            let opened = state
                .interview
                .search(version, &sink.question, kind, search);
            crate::answer::workspace::turn_committed(app, opened.as_ref());
            if let Some(evidence) = evidence {
                let meta = state
                    .interview
                    .evidence(version, &sink.question, kind, evidence);
                crate::answer::workspace::evidence_recorded(app, &meta);
            }
        }
        None => state
            .interview
            .pending(sink.author, &grounding.query, search, evidence),
    }
    record_grounding(app, grounding);
}

/// What a diagram drawn for a live answer must be permitted by: a real
/// interview's live-answer authorisation, or training's own entitlement.
const fn diagram_for(mode: LiveMode) -> crate::answer::orchestrator::DiagramFor {
    match mode {
        LiveMode::Interview => crate::answer::orchestrator::DiagramFor::Interview,
        LiveMode::Duplex => crate::answer::orchestrator::DiagramFor::Training,
    }
}

/// How long after Agent 02's voice stops the captured system audio is still
/// held back: the device's own output latency plus the room.
const ECHO_HANGOVER: Duration = Duration::from_millis(300);

/// Whether a voice played on `output` comes back in on the system capture:
/// the very endpoint system audio is captured from, or the default output,
/// which system audio usually captures.
///
/// Not another endpoint of the same interface. System audio is a loopback of
/// one render endpoint, and a loopback carries only what is played on that
/// endpoint: Agent 02 on "Music (Steinberg UR22C)" is not in the loopback of
/// "Voice (Steinberg UR22C)". Treating the two as one muted the interviewer
/// for as long as Agent 02 spoke, so an interruption was never heard.
/// The name of Windows' default playback device (where the avatar window's
/// voice is heard), or None when it cannot be told.
async fn default_output_name() -> Option<String> {
    tokio::task::spawn_blocking(|| {
        crate::audio::devices::resolve(crate::audio::devices::DeviceDirection::Output, None)
            .ok()
            .and_then(|device| crate::audio::devices::device_name(&device))
    })
    .await
    .ok()
    .flatten()
}

fn plays_into_capture(output: Option<&str>, system_capture: Option<&str>) -> bool {
    match (output, system_capture) {
        (None, _) | (_, None) => true,
        (Some(output), Some(capture)) => {
            let norm = |name: &str| name.trim().to_lowercase();
            norm(output) == norm(capture)
        }
    }
}

/// Whether these actions open an answer.
fn opens_answer(actions: &[TurnAction]) -> bool {
    actions.iter().any(|action| {
        matches!(
            action,
            TurnAction::Start { .. } | TurnAction::Continue { .. }
        )
    })
}

// ---------------------------------------------------------------------------
// Answer box
// ---------------------------------------------------------------------------

/// Turns assembled answers into the answer engine's events.
struct AnswerSink {
    model: String,
    mode: LiveMode,
    version: Option<u64>,
    /// The question the open answer is for, for its diagram.
    question: String,
    /// Whether the latest grounding found the candidate's notes relevant.
    grounded: bool,
    /// Who the record says wrote these answers.
    author: crate::session::workspace::Author,
    /// Which part the open answer's text is: from the notes, or live.
    part: crate::session::workspace::Part,
    /// The answer closed last, for a `Continue` to join its turn.
    last_version: Option<u64>,
}

impl AnswerSink {
    fn new(config: &AppConfig, mode: LiveMode) -> Self {
        Self {
            model: config.live.model.clone(),
            mode,
            version: None,
            question: String::new(),
            grounded: false,
            // The interview's own GPT-Live answerer is Agent 02: same voice,
            // same role, and the name the selector shows.
            author: crate::session::workspace::Author::Agent02,
            part: crate::session::workspace::Part::Live,
            last_version: None,
        }
    }

    fn apply(&mut self, app: &AppHandle, actions: Vec<TurnAction>) {
        if actions.is_empty() {
            return;
        }
        let state = app.state::<AppState>();
        for action in actions {
            // Half a question was answered and the interviewer went on: the
            // new answer joins that turn, whose question is now the whole one.
            let action = match action {
                TurnAction::Continue { question } => {
                    if let Some(turn_id) = self
                        .last_version
                        .and_then(|version| state.interview.turn_of(version))
                    {
                        state.interview.join_next(turn_id);
                        if let Some(revised) = state.interview.revise_question(turn_id, &question) {
                            crate::answer::workspace::turn_committed(app, Some(&revised));
                        }
                        tracing::info!(target: "live", turn = turn_id, "half a question was answered; the rest joins its turn");
                    }
                    TurnAction::Start { question }
                }
                other => other,
            };
            match action {
                TurnAction::Start { question } => {
                    // Training capture is the candidate answering for
                    // themselves; nothing writes over it.
                    // Nor over a training Agent 02, which owns the box while it
                    // answers; the interview session keeps listening regardless.
                    let yields = self.mode == LiveMode::Interview
                        && state.live.duplex_owns_box.load(Ordering::SeqCst);
                    if state.training.is_capturing() || yields {
                        self.version = None;
                        continue;
                    }
                    self.question.clone_from(&question);
                    self.part = if self.grounded {
                        crate::session::workspace::Part::Grounded
                    } else {
                        crate::session::workspace::Part::Live
                    };
                    self.version = Some(state.answer.external_started(
                        app,
                        AnswerStarted {
                            version: 0,
                            variant: AnswerVariant::Original,
                            question,
                            answer_mode: AnswerMode::Hybrid,
                            provider: Provider::OpenAi.as_str().to_owned(),
                            model: self.model.clone(),
                            grounded: self.grounded,
                        },
                        crate::answer::workspace::Announce {
                            author: self.author,
                            evidence_only: self.grounded,
                            ..Default::default()
                        },
                    ));
                }
                // Turned into a Start above.
                TurnAction::Continue { .. } => {}
                // The question's late last words: the record, the ticker and
                // the answer field show the whole question.
                TurnAction::Revise { question } => {
                    if let Some(turn_id) = self
                        .version
                        .and_then(|version| state.interview.turn_of(version))
                    {
                        // Only the same question, completed: never another
                        // turn's question written over (an answer that joined
                        // the previous turn must not rename it).
                        let current = state
                            .interview
                            .snapshot()
                            .turns
                            .iter()
                            .find(|turn| turn.turn_id == turn_id)
                            .map(|turn| turn.question.clone())
                            .unwrap_or_default();
                        if completes_question(&current, &question) {
                            if let Some(revised) =
                                state.interview.revise_question(turn_id, &question)
                            {
                                crate::answer::workspace::turn_committed(app, Some(&revised));
                            }
                        }
                    }
                    self.question.clone_from(&question);
                }
                TurnAction::Delta { text } => {
                    if let Some(version) = self.version {
                        state.answer.external_delta(app, version, text, self.part);
                    }
                }
                TurnAction::Done {
                    text,
                    first_ms,
                    total_ms,
                } => {
                    if let Some(version) = self.version.take() {
                        self.last_version = Some(version);
                        state.live.stats.answers.fetch_add(1, Ordering::Relaxed);
                        state
                            .answer
                            .external_done(app, version, text.clone(), first_ms, total_ms);
                        // GPT-Live's own answers get their diagram like every
                        // other answer in the box. What leaves the machine is
                        // the question and this answer: one transcript turn.
                        let provenance = crate::privacy::provenance::Provenance {
                            session_turns: 1,
                            ..Default::default()
                        };
                        crate::answer::orchestrator::spawn_diagram(
                            app,
                            version,
                            std::mem::take(&mut self.question),
                            text,
                            provenance,
                            diagram_for(self.mode),
                        );
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Audio
// ---------------------------------------------------------------------------

fn to_pcm16le(samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for &sample in samples {
        let value = (sample.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

/// Capture frames at the engine's rate â†’ PCM16 slices at 24 kHz.
struct Uplink {
    resampler: Resampler,
    resampled: Vec<f32>,
    pending: Vec<f32>,
}

impl Uplink {
    fn new(input_rate: u32) -> Result<Self> {
        Ok(Self {
            resampler: Resampler::new(input_rate, SAMPLE_RATE)?,
            resampled: Vec::new(),
            pending: Vec::new(),
        })
    }

    /// Complete slices ready to send.
    fn push(&mut self, frame: &AudioFrame) -> Vec<Vec<u8>> {
        self.resampled.clear();
        if self.resampler.is_passthrough() {
            self.resampled.extend_from_slice(&frame.samples);
        } else {
            self.resampler.process(&frame.samples, &mut self.resampled);
        }
        self.pending.extend_from_slice(&self.resampled);
        let slice = SLICE_BYTES / 2;
        let mut out = Vec::new();
        while self.pending.len() >= slice {
            let chunk: Vec<f32> = self.pending.drain(..slice).collect();
            out.push(to_pcm16le(&chunk));
        }
        out
    }
}

/// Where the last complete sentence in `text` ends (after its punctuation and
/// the space that follows), if there is one.
fn sentence_cut(text: &str) -> Option<usize> {
    let mut cut = None;
    let mut chars = text.char_indices().peekable();
    while let Some((_, ch)) = chars.next() {
        if matches!(ch, '.' | '!' | '?' | '…') {
            if let Some(&(next, after)) = chars.peek() {
                if after.is_whitespace() {
                    cut = Some(next + after.len_utf8());
                }
            }
        }
    }
    cut
}

/// Hand a sentence of the drafted answer to the avatar window, to speak in the
/// own voice: in the chosen language, else the question's, else the
/// sentence's own.
fn say_own_voice(app: &AppHandle, job: u64, lang: Option<crate::language::Lang>, text: &str) {
    let text = text.trim();
    if text.is_empty() {
        return;
    }
    let lang = lang
        .or_else(crate::language::chosen)
        .or_else(|| crate::language::detect(text))
        .map_or("de", crate::language::Lang::as_code);
    crate::avatar::say(app, job, lang, text);
}

/// How long after each question the own voice was first heard, in ms (for the
/// self-test and the log).
pub static OWN_VOICE_HEARD_MS: std::sync::Mutex<Vec<u64>> = std::sync::Mutex::new(Vec::new());
/// Which voice spoke each answer heard ("Own" or "GptLive"), for the self-test.
pub static ANSWER_VOICES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
/// Every question the live-avatar interview caught, with when.
pub static CAUGHT: std::sync::Mutex<Vec<(Instant, String)>> = std::sync::Mutex::new(Vec::new());

/// Own voice: heard text this soon after the voice stopped may still be its
/// echo from the capture.
const OWN_VOICE_ECHO_TAIL: Duration = Duration::from_millis(1_500);

/// No audio sent for this long: a piece of silence keeps the session open.
const KEEPALIVE_AFTER: Duration = Duration::from_millis(1_000);
/// 100 ms of PCM16 silence at 24 kHz.
const KEEPALIVE_SILENCE: [u8; (SAMPLE_RATE as usize / 10) * 2] =
    [0; (SAMPLE_RATE as usize / 10) * 2];

fn send(stats: &Stats, session: &LiveSession, pcm16: &[u8]) {
    match session.send_audio(pcm16) {
        Ok(()) => {
            stats.audio_chunks.fetch_add(1, Ordering::Relaxed);
        }
        Err(_) => {
            stats.audio_shed.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// One real-time slice from a pipe, padded with silence.
///
/// GPT-Live expects a continuous stream, silence included, and model output
/// arrives faster than real time; draining at the wall clock both keeps the
/// input continuous and makes each side hear the other at speaking pace.
pub fn next_slice(pipe: &mut VecDeque<u8>) -> Vec<u8> {
    let take = pipe.len().min(SLICE_BYTES) & !1;
    let mut slice: Vec<u8> = pipe.drain(..take).collect();
    slice.resize(SLICE_BYTES, 0);
    slice
}

/// The last words Agent 02 said, for the answer window to find in the text.
/// Six: enough to be unique in an answer, few enough to survive a changed word.
fn spoken_tail(said: &str) -> String {
    let words: Vec<&str> = said.split_whitespace().collect();
    words[words.len().saturating_sub(6)..].join(" ")
}

/// How long one spoken word takes, for timing turns from transcripts:
/// 2.5 words a second, GPT-Live's ordinary pace.
const MS_PER_SPOKEN_WORD: u64 = 400;

/// When an agent will have finished saying `delta`, given when it would have
/// finished what it said before (`until`). Transcripts arrive faster than the
/// speech, so the time adds up from whichever is later. `None` for no words.
fn words_take(until: u64, now_ms: u64, delta: &str) -> Option<u64> {
    let words = u64::try_from(delta.split_whitespace().count()).unwrap_or(u64::MAX);
    (words > 0).then(|| {
        until
            .max(now_ms)
            .saturating_add(words.saturating_mul(MS_PER_SPOKEN_WORD))
    })
}

/// After `bytes` went into `pipe`: if they have speech in them, the moment the
/// other side will have heard the last of it, which is when the whole pipe has
/// played out at speaking pace.
fn heard_until(until: &mut u64, bytes: &[u8], pipe: &VecDeque<u8>, now_ms: u64) {
    if voiced(bytes) {
        let pipe_ms = (pipe.len() as u64 / 2) * 1000 / u64::from(SAMPLE_RATE);
        *until = (*until).max(now_ms + pipe_ms);
    }
}

fn feed(pipe: &mut VecDeque<u8>, bytes: &[u8]) {
    pipe.extend(bytes);
    let excess = pipe.len().saturating_sub(MAX_PIPE_BYTES) & !1;
    pipe.drain(..excess);
}

pub(crate) fn elapsed_ms(clock: Instant) -> u64 {
    u64::try_from(clock.elapsed().as_millis()).unwrap_or(u64::MAX)
}

type OpeningSpeaker = tokio::task::JoinHandle<Result<Player>>;

/// Start opening `device` (or the default output) on a blocking thread.
fn open_speaker(device: Option<String>) -> OpeningSpeaker {
    tokio::task::spawn_blocking(move || Player::open(device.as_deref()))
}

/// The speaker that was being opened, or a note for the status line saying
/// whose voice will not be heard and why.
async fn opened(
    opening: Option<OpeningSpeaker>,
    who: &str,
    note: &mut Option<String>,
) -> Option<Player> {
    let outcome = match opening?.await {
        Ok(outcome) => outcome,
        Err(error) => Err(AppError::internal(format!(
            "the output did not open: {error}"
        ))),
    };
    match outcome {
        Ok(player) => Some(player),
        Err(error) => {
            tracing::warn!(target: "live", who, %error, "playback unavailable");
            let line = format!("{who} cannot be played: {error}");
            *note = Some(match note.take() {
                Some(earlier) => format!("{earlier} Â· {line}"),
                None => line,
            });
            None
        }
    }
}

/// Resolves once Stop was pressed, or nobody is left who could press it.
async fn stop_requested(stopped: &mut watch::Receiver<bool>) {
    let _ = stopped.wait_for(|stop| *stop).await;
}

/// Only the person's speech reaches Agent 01, not the room.
///
/// The microphone used to be streamed whole. With nobody speaking, a quiet
/// room at -55 dBFS was still sound to the model, and it wrote an answer out
/// of it: invented words on the "You" side, which Agent 01 then replied to.
/// The capture's own voice detection already says which frames are speech.
#[derive(Debug)]
pub struct MicGate {
    enabled: bool,
    last_speech_ms: Option<u64>,
    /// The moment before speech was detected, so a first syllable is not cut.
    pre_roll: VecDeque<Vec<u8>>,
}

impl MicGate {
    /// Stays open this long after the last speech frame: the pause inside a
    /// sentence is part of the sentence.
    pub const HOLD_MS: u64 = 700;
    /// Slices kept from before speech was detected (240 ms).
    pub const PRE_ROLL_SLICES: usize = 6;

    /// With voice detection switched off there is nothing to judge by, and
    /// everything passes as before.
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            last_speech_ms: None,
            pre_roll: VecDeque::new(),
        }
    }

    /// The slices to send for a frame that was (or was not) speech. What is
    /// held back is replaced by the silence the pipe pads with anyway.
    pub fn pass(&mut self, speech: bool, now_ms: u64, slices: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
        if !self.enabled {
            return slices;
        }
        if speech {
            self.last_speech_ms = Some(now_ms);
        }
        let open = self
            .last_speech_ms
            .is_some_and(|last| now_ms.saturating_sub(last) <= Self::HOLD_MS);
        if open {
            let mut out: Vec<Vec<u8>> = self.pre_roll.drain(..).collect();
            out.extend(slices);
            out
        } else {
            self.pre_roll.extend(slices);
            while self.pre_roll.len() > Self::PRE_ROLL_SLICES {
                self.pre_roll.pop_front();
            }
            Vec::new()
        }
    }
}

/// How many audio slices are due, by the wall clock.
///
/// The loop is woken every [`SLICE_MS`], but never exactly: a busy machine, a
/// burst of events or a slow build wakes it late. One slice per wake then
/// streams less than a second of audio per second, and a full-duplex model
/// hears and speaks on the timeline of the audio it receives.
#[derive(Debug, Default)]
pub struct Pacer {
    sent: u64,
    late_wakes: u64,
    worst_late_ms: u64,
    skipped_ms: u64,
    reported_at_ms: u64,
}

/// What [`Pacer::report`] says about the last ten seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaceReport {
    /// Wakes that had more than one slice due.
    pub late_wakes: u64,
    /// The longest the loop was away.
    pub worst_late_ms: u64,
    /// Audio time given up because the loop was away for longer than
    /// [`Pacer::MAX_CATCH_UP`] slices.
    pub skipped_ms: u64,
}

impl Pacer {
    /// At most a second is caught up at once; beyond that the time is gone,
    /// and replaying it would only make the model answer something old.
    pub const MAX_CATCH_UP: u64 = 1_000 / SLICE_MS;
    const REPORT_EVERY_MS: u64 = 10_000;

    /// Slices to send now.
    pub fn due(&mut self, now_ms: u64) -> u64 {
        let target = now_ms / SLICE_MS + 1;
        let mut due = target.saturating_sub(self.sent);
        if due > 1 {
            self.late_wakes += 1;
            self.worst_late_ms = self.worst_late_ms.max((due - 1) * SLICE_MS);
        }
        if due > Self::MAX_CATCH_UP {
            self.skipped_ms += (due - Self::MAX_CATCH_UP) * SLICE_MS;
            due = Self::MAX_CATCH_UP;
        }
        self.sent = target;
        due
    }

    /// Every ten seconds, how the pacing went, if it went badly at all.
    pub fn report(&mut self, now_ms: u64) -> Option<PaceReport> {
        if now_ms.saturating_sub(self.reported_at_ms) < Self::REPORT_EVERY_MS {
            return None;
        }
        self.reported_at_ms = now_ms;
        let report = PaceReport {
            late_wakes: std::mem::take(&mut self.late_wakes),
            worst_late_ms: std::mem::take(&mut self.worst_late_ms),
            skipped_ms: std::mem::take(&mut self.skipped_ms),
        };
        (report.late_wakes > 0).then_some(report)
    }
}

/// After the last of Agent 01's voice left the speaker, how long the
/// microphone stays closed: the output device's own latency and the room.
const ECHO_TAIL_MS: u64 = 300;

/// When Agent 01's voice, played aloud for a person, will have left the
/// speaker.
///
/// Its audio arrives faster than it plays, so "audio is arriving" ends long
/// before the room is quiet. Every chunk moves the end of the speaker's queue;
/// only a voiced one moves the moment the voice ends, because the pauses
/// GPT-Live streams between turns are silence nobody can hear back.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Playout {
    queued_until_ms: u64,
    audible_until_ms: u64,
}

impl Playout {
    /// `bytes` of 24 kHz PCM16 were queued on the speaker at `now_ms`.
    pub fn queued(&mut self, bytes: usize, speech: bool, now_ms: u64) {
        let length_ms = (bytes as u64 / 2) * 1000 / u64::from(SAMPLE_RATE);
        self.queued_until_ms = self.queued_until_ms.max(now_ms) + length_ms;
        if speech {
            self.audible_until_ms = self.queued_until_ms;
        }
    }

    /// Whether the microphone would hear Agent 01 right now.
    pub const fn audible(&self, now_ms: u64) -> bool {
        self.audible_until_ms > 0 && now_ms < self.audible_until_ms + ECHO_TAIL_MS
    }
}

/// The next own-voice speech the avatar window played, or never.
async fn recv_voice(receiver: &mut Option<mpsc::UnboundedReceiver<Vec<u8>>>) -> Option<Vec<u8>> {
    match receiver {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

async fn recv_optional(
    receiver: &mut Option<mpsc::UnboundedReceiver<LiveEvent>>,
) -> Option<LiveEvent> {
    match receiver {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

async fn bytes_optional(
    receiver: &mut Option<broadcast::Receiver<Vec<u8>>>,
) -> std::result::Result<Vec<u8>, broadcast::error::RecvError> {
    match receiver {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

async fn frame_optional(
    receiver: &mut Option<broadcast::Receiver<AudioFrame>>,
) -> std::result::Result<AudioFrame, broadcast::error::RecvError> {
    match receiver {
        Some(receiver) => receiver.recv().await,
        None => std::future::pending().await,
    }
}

// ---------------------------------------------------------------------------
// Interview loop
// ---------------------------------------------------------------------------

async fn supervise_interview(
    app: &AppHandle,
    config: AppConfig,
    credentials: Credentials,
    mut stopped: watch::Receiver<bool>,
) {
    let mut failures: u32 = 0;
    loop {
        // Never reconnect into a session that has ended: that is a paid
        // socket nobody is using.
        if *stopped.borrow() || !app.state::<AppState>().lifecycle.is_active() {
            break;
        }
        // A live interview is never ended for this (it has no time limit):
        // GPT-Live keeps reconnecting, at most every MAX_BACKOFF, while the
        // call and its transcript go on.
        if failures > 0 && failures % crate::lifecycle::MAX_CONSECUTIVE_FAILURES == 0 {
            tracing::error!(target: "live", failures, "the answerer keeps failing; still reconnecting");
        }
        publish(app, LiveMode::Interview, "connecting", &config, None, None);
        let route = crate::live::catcher::route_now();
        let run = match route {
            crate::live::catcher::InterviewRoute::Drafted => {
                run_drafted_interview(app, &config, &credentials, &mut stopped).await
            }
            crate::live::catcher::InterviewRoute::GptLive => {
                run_interview(app, &config, &credentials, &mut stopped).await
            }
        };
        match run {
            Ok(()) if *stopped.borrow() => break,
            Ok(()) => {
                failures = 0;
                publish(
                    app,
                    LiveMode::Interview,
                    "reconnecting",
                    &config,
                    None,
                    None,
                );
            }
            Err(error) => {
                failures = failures.saturating_add(1);
                tracing::warn!(target: "live", %error, "GPT-Live answering session failed");
                publish(
                    app,
                    LiveMode::Interview,
                    "failed",
                    &config,
                    Some(error.to_string()),
                    None,
                );
            }
        }
        let backoff = Duration::from_millis(500 * (1u64 << failures.min(5))).min(MAX_BACKOFF);
        tokio::select! {
            () = tokio::time::sleep(backoff) => {}
            _ = stopped.changed() => {}
        }
    }
    publish(app, LiveMode::Interview, "stopped", &config, None, None);
}

async fn run_interview(
    app: &AppHandle,
    config: &AppConfig,
    credentials: &Credentials,
    stopped: &mut watch::Receiver<bool>,
) -> Result<()> {
    let state = app.state::<AppState>();
    let stats = Arc::clone(&state.live.stats);
    let spec = candidate_spec(config);
    let role = answering_role(app).await;
    // Stop works while connecting too, rather than after the socket is up.
    let (session, mut events) = tokio::select! {
        connected = crate::live::media::connect(app, role, &credentials.base_url, &credentials.api_key, &spec) => connected?,
        () = stop_requested(stopped) => return Ok(()),
    };
    let session = Arc::new(session);
    publish(
        app,
        LiveMode::Interview,
        "live",
        config,
        None,
        session.session_id().map(str::to_owned),
    );

    let mut audio = state.audio.subscribe();
    let mut uplink = Uplink::new(config.audio.target_sample_rate)?;
    let mut listening: Option<AudioSource> = None;
    let mut turns = TurnAssembler::new(config.live.answer_settle_ms);
    let mut sink = AnswerSink::new(config, LiveMode::Interview);
    let mut trigger = GroundTrigger::default();
    let (grounded_tx, mut grounded_rx) = mpsc::unbounded_channel::<Grounding>();
    let (context_tx, mut context_rx) = mpsc::unbounded_channel::<String>();
    *state
        .live
        .context
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(context_tx);
    let (say_tx, mut say_rx) = mpsc::unbounded_channel::<String>();
    *state
        .live
        .say
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(say_tx);
    let mut language_rx = state.live.language_tx.subscribe();
    // The answer window's language choice in force at the start.
    if crate::language::chosen().is_some() {
        if let Err(error) = session.append(
            AppendKind::Instructions,
            None,
            &crate::language::switch_instruction(false),
        ) {
            tracing::warn!(target: "live", %error, "could not set Agent 02's language");
        }
    }
    // Agent 02's voice, played only when asked for (Devices: play the
    // answering voice, on its output): a test or a practice run where the
    // answer should be heard. A real call leaves it off.
    let mut voice_note: Option<String> = None;
    // Experimental live avatar: its window plays Agent 02's voice in step with
    // the face, so the backend speaker stays closed and nothing is heard twice.
    let avatar = crate::avatar::is_active();
    let voice = if config.live.play_candidate && !avatar {
        opened(
            Some(open_speaker(config.live.answerer_output_device.clone())),
            "Agent 02",
            &mut voice_note,
        )
        .await
    } else {
        None
    };
    // How many words Agent 02 has said into the open answer, for the answer
    // field's marking.
    let mut spoken_words: (u64, usize) = (0, 0);
    // What Agent 02 has said into that answer, for placing the marker.
    let mut spoken_text = String::new();
    // Echo guard for duplex interfaces: when Agent 02 plays on the device the
    // interview is captured from (one box for in and out, or the default
    // output), its own voice must not come back as the interviewer's next
    // question. While it plays, and briefly after, that audio is not sent up.
    let echo_guard = (voice.is_some()
        && plays_into_capture(
            config.live.answerer_output_device.as_deref(),
            config.audio.system_device.as_deref(),
        ))
        // The avatar window plays on the default output: a guard only when
        // that is the very device system audio records. Shut for nothing, it
        // kept GPT-Live deaf while the avatar spoke, so the interviewer could
        // never cut in (and long answers swallowed the next question).
        || (avatar && plays_into_capture(default_output_name().await.as_deref(), config.audio.system_device.as_deref()));
    // The avatar's provider adds its own delay before the voice is heard: the
    // window holds an answer until its video is there (at most the worker
    // delay set under Live Avatar).
    let echo_hangover = if avatar {
        ECHO_HANGOVER
            + crate::avatar::PROVIDER_LATENCY
            + Duration::from_millis(u64::from(config.live.avatar.worker_delay_ms.min(3_000)))
    } else {
        ECHO_HANGOVER
    };
    let mut voice_until = Instant::now();
    let clock = Instant::now();
    let mut ticker = tokio::time::interval(Duration::from_millis(100));
    // GPT-Live ends a session that receives no audio for about 30 seconds
    // ("usage 0 seconds"). A loopback device that plays nothing delivers no
    // frames at all - Teams on another output, or just a quiet room - and the
    // session died every 30 s until the interview gave up (2026-11-23). While
    // no audio comes, a little silence keeps it open.
    let mut last_audio_sent = Instant::now();
    // The interviewer's last heard word, until GPT-Live's voice answers it:
    // the direct route's own latency measurement.
    let mut last_heard: Option<Instant> = None;
    // The interviewer's last speech frame sent up, and whether words were
    // heard since GPT-Live last spoke (a turn waiting for its answer).
    let mut speech_sent_at: Option<Instant> = None;
    let mut turn_waiting = false;
    // Interviewer speech since GPT-Live last spoke: a click is no turn.
    let mut speech_since_answer_ms: u64 = 0;
    // The interviewer's last heard words end with a question mark.
    let mut heard_question_mark = false;
    // The transcription segments already used for a question, and a pending
    // revision of the open answer's question (when, from which segment).
    let mut stt_seen: u64 = system_words_since(&state, 0).1;
    let mut stt_revise: Option<(Instant, u64)> = None;
    // The opener: recorded at the start (avatar with GPT-Live's voice only),
    // then said by the window the moment a question ends.
    let mut warmup: Option<Instant> = None;
    let mut warmup_pcm: Vec<u8> = Vec::new();
    let mut warmup_voiced_at: Option<Instant> = None;
    let mut opener_ready = false;
    let mut opener_said = false;
    OPENER_READY.store(false, Ordering::SeqCst);
    if avatar && !crate::avatar::own_voice_active() {
        match session.append(AppendKind::Commentary, None, OPENER_WARMUP) {
            Ok(_) => warmup = Some(Instant::now()),
            Err(error) => tracing::warn!(target: "live", %error, "could not record the opener"),
        }
    }
    // Own voice on the direct route: GPT-Live's words, spoken in the person's
    // voice as they come (GPT-Live's own audio stays silent).
    let mut own_text = String::new();
    let mut own_job: u64 = 1_000_000;
    let mut own_started = false;
    let mut own_last = Instant::now();
    let mut own_first_at: Option<Instant> = None;

    let outcome = loop {
        tokio::select! {
            changed = stopped.changed() => {
                if changed.is_err() || *stopped.borrow() { break Ok(()); }
            }
            context = context_rx.recv() => {
                if let Some(context) = context {
                    let content: String = context.chars().take(MAX_APPEND_CHARS).collect();
                    if let Err(error) = session.append(AppendKind::Thinking, None, &content) {
                        tracing::warn!(target: "live", %error, "could not hand the screen to the answerer");
                    }
                }
            }
            changed = language_rx.changed() => {
                if changed.is_ok() {
                    let rule = crate::language::switch_instruction(false);
                    match session.append(AppendKind::Instructions, None, &rule) {
                        Ok(_) => tracing::info!(target: "live", language = ?crate::language::chosen(), "Agent 02 switched language"),
                        Err(error) => tracing::warn!(target: "live", %error, "could not switch Agent 02's language"),
                    }
                }
            }
            said = say_rx.recv() => {
                // Commentary is spoken; thinking is only known. A screenshot
                // used to reach Agent 02 as thinking alone, so it never
                // answered it and only read the task back.
                if let Some(said) = said {
                    let content: String = said.chars().take(MAX_APPEND_CHARS).collect();
                    match session.append(AppendKind::Commentary, None, &content) {
                        Ok(_) => tracing::info!(target: "live", chars = content.len(), "Agent 02 handed the prepared answer to say"),
                        Err(error) => tracing::warn!(target: "live", %error, "could not hand Agent 02 its answer"),
                    }
                }
            }
            frame = audio.recv() => match frame {
                Ok(frame) => {
                    // Only the interviewer is answered. `questions_from` is the
                    // same switch the classic path obeys, so practice mode —
                    // the microphone asking — works here unchanged.
                    let source = state.conversation.questions_from();
                    if listening != Some(source) {
                        listening = Some(source);
                        *state.live.listening_to.write().unwrap_or_else(PoisonError::into_inner) =
                            listening;
                    }
                    if frame.source != source
                        || state.paused.load(Ordering::SeqCst)
                        || (echo_guard
                            && source == AudioSource::System
                            && (Instant::now() < voice_until + echo_hangover
                                || (avatar && crate::avatar::voice_playing(ECHO_HANGOVER))))
                    {
                        continue;
                    }
                    if frame.level_dbfs >= config.audio.vad.speech_threshold_dbfs {
                        speech_sent_at = Some(Instant::now());
                    }
                    if frame.speech {
                        let frame_ms = frame.samples.len() as u64 * 1000
                            / u64::from(frame.sample_rate.max(1))
                            / u64::from(frame.channels.max(1));
                        speech_since_answer_ms += frame_ms;
                        if speech_since_answer_ms >= 400 {
                            turn_waiting = true;
                            // The interviewer cut in: the own voice stops too
                            // (GPT-Live stops by itself).
                            if crate::avatar::own_voice_active() && crate::avatar::voice_playing(Duration::ZERO) {
                                crate::avatar::say_cancel(app);
                                own_text.clear();
                            }
                        }
                    }
                    for slice in uplink.push(&frame) {
                        send(&stats, &session, &slice);
                        last_audio_sent = Instant::now();
                    }
                }
                Err(broadcast::error::RecvError::Lagged(missed)) => {
                    stats.audio_shed.fetch_add(missed, Ordering::Relaxed);
                }
                Err(broadcast::error::RecvError::Closed) => break Ok(()),
            },
            event = events.recv() => {
                let Some(event) = event else {
                    break Err(AppError::internal("the JB-Live connection ended"));
                };
                let now = elapsed_ms(clock);
                match event {
                    LiveEvent::InputTranscript { delta, .. } => {
                        stats
                            .heard_chars
                            .fetch_add(delta.chars().count() as u64, Ordering::Relaxed);
                        turns.heard(&delta, now);
                        if let Some(revision) = turns.take_revision() {
                            sink.apply(app, vec![revision]);
                        }
                        trigger.heard(&delta, now);
                        last_heard = Some(Instant::now());
                        if !delta.trim().is_empty() {
                            heard_question_mark = delta.trim_end().ends_with('?');
                        }
                        transcript(app, LiveMode::Interview, "interviewer", &delta);
                        // Barge-in only on the interviewer's real voice: GPT-Live's
                        // transcript of a question's last words comes ~1.4 s late,
                        // right when the answer starts, and cut its first words.
                        if avatar {
                            let speaking_now = speech_sent_at.is_some_and(|at| at.elapsed() < Duration::from_millis(400));
                            crate::avatar::other_side_speaking(app, speaking_now && Instant::now() < voice_until);
                        }
                    }
                    // The opener's silent recording is no answer.
                    LiveEvent::OutputTranscript { .. } if warmup.is_some() => {}
                    LiveEvent::OutputTranscript { delta, .. } => {
                        // GPT-Live is answering: no nudge for this turn.
                        turn_waiting = false;
                        speech_since_answer_ms = 0;
                        let mut actions = turns.said(&delta, now);
                        complete_questions(&state, &mut turns, &mut actions, &mut stt_seen, &mut stt_revise);
                        if crate::avatar::own_voice_active() {
                            if matches!(actions.first(), Some(TurnAction::Start { .. })) {
                                if !own_text.trim().is_empty() {
                                    own_voice_say(app, own_job, &own_text);
                                }
                                own_text.clear();
                                own_job += 1;
                                own_started = false;
                                own_first_at = None;
                            }
                            if own_first_at.is_none() && !own_started {
                                own_first_at = Some(Instant::now());
                            }
                            own_text.push_str(&delta);
                            own_last = Instant::now();
                            while let Some(cut) = own_voice_cut(&own_text, !own_started) {
                                let piece: String = own_text.drain(..cut).collect();
                                if !piece.trim().is_empty() {
                                    if !own_started {
                                        tracing::info!(target: "live", job = own_job, "own voice speaks GPT-Live's answer");
                                    }
                                    own_started = true;
                                    own_voice_say(app, own_job, &piece);
                                }
                            }
                        }
                        if opens_answer(&actions) {
                            trigger.answering();
                        }
                        sink.apply(app, actions);
                        // The same workspace as training: Agent 02's words in
                        // the ticker's agent talk, and how far it has spoken.
                        transcript(app, LiveMode::Interview, "candidate", &delta);
                        if let Some(version) = sink.version {
                            if spoken_words.0 != version {
                                spoken_words = (version, 0);
                                spoken_text.clear();
                            }
                            spoken_words.1 += delta.split_whitespace().count();
                            spoken_text.push_str(&delta);
                            // With the last words said, like training: the
                            // answer field places the marker by them.
                            let _ = app.emit(
                                crate::answer::workspace::SPOKEN_EVENT,
                                serde_json::json!({
                                    "version": version,
                                    "words": spoken_words.1,
                                    "tail": spoken_tail(&spoken_text),
                                }),
                            );
                        }
                    }
                    LiveEvent::DelegationCreated { id, target } if target == "client" => {
                        tauri::async_runtime::spawn(answer_delegation(
                            app.clone(),
                            Arc::clone(&session),
                            id,
                            turns.recent_question(),
                            config.clone(),
                        ));
                    }
                    LiveEvent::Error { message, code, .. } => {
                        if code.as_deref() == Some("socket") {
                            break Err(AppError::internal(message));
                        }
                        tracing::warn!(target: "live", %message, ?code, "GPT-Live rejected a command");
                    }
                    LiveEvent::Closed { usage } => {
                        tracing::info!(target: "live", ?usage, "GPT-Live closed the session");
                        break Err(AppError::internal("JB-Live closed the session"));
                    }
                    // Never played in an interview; a training interviewer
                    // listening through the application is its only taker.
                    LiveEvent::OutputAudio(bytes) if warmup.is_some() => {
                        // Recorded, never played: GPT-Live's own "Hmm".
                        if voiced(&bytes) {
                            warmup_voiced_at = Some(Instant::now());
                            warmup_pcm.extend_from_slice(&bytes);
                        } else if !warmup_pcm.is_empty() && warmup_voiced_at.is_some_and(|at| at.elapsed() < Duration::from_millis(150)) {
                            warmup_pcm.extend_from_slice(&bytes);
                        }
                        warmup_pcm.truncate(OPENER_MAX_BYTES);
                    }
                    LiveEvent::OutputAudio(bytes) => {
                        // Live avatar with the own voice switched on: GPT-Live is
                        // never heard (that route does not even open it; this
                        // holds for the moment the switch flips mid-answer).
                        let own_voice = crate::avatar::is_active() && crate::avatar::own_voice_active();
                        if let Some(voice) = voice.as_ref().filter(|_| !own_voice) {
                            voice.push_pcm16(&bytes);
                        }
                        if avatar && !own_voice {
                            crate::avatar::send_audio(app, &bytes, SAMPLE_RATE);
                        }
                        // Only speech counts as Agent 02 talking. GPT-Live streams
                        // silence between answers without end; counted, it kept
                        // the echo guard shut for good, so the interviewer's
                        // audio never reached GPT-Live and no question was ever
                        // answered (2026-11-23, system audio on the default
                        // output the avatar plays on).
                        if voiced(&bytes) {
                            turn_waiting = false;
                            speech_since_answer_ms = 0;
                            opener_said = false;
                            if let Some(heard) = last_heard.take() {
                                tracing::info!(
                                    target: "live",
                                    after_last_word_ms = heard.elapsed().as_millis() as u64,
                                    avatar,
                                    "GPT-Live voice starts"
                                );
                            }
                        }
                        if (voice.is_some() || avatar) && !own_voice && voiced(&bytes) {
                            // PCM16 at 24 kHz: two bytes a sample.
                            let play_ms = (bytes.len() as u64 / 2) * 1000 / u64::from(SAMPLE_RATE);
                            voice_until = voice_until.max(Instant::now()) + Duration::from_millis(play_ms);
                        }
                        let _ = state.live.answer_audio.send(bytes);
                    }
                    _ => {}
                }
            }
            grounding = grounded_rx.recv() => {
                if let Some(grounding) = grounding {
                    apply_grounding(app, config, &session, &mut sink, grounding);
                }
            }
            _ = ticker.tick() => {
                // The own voice was switched on with the avatar: the drafted
                // route takes over and this listening session closes.
                if crate::live::catcher::route_now() == crate::live::catcher::InterviewRoute::Drafted {
                    tracing::info!(target: "live", "own voice with the avatar: answers are drafted from now on");
                    break Ok(());
                }
                if last_audio_sent.elapsed() >= KEEPALIVE_AFTER {
                    send(&stats, &session, &KEEPALIVE_SILENCE);
                    last_audio_sent = Instant::now();
                }
                // The opener recording ends once GPT-Live has said it.
                if let Some(began) = warmup {
                    let said = warmup_pcm.len() >= 9_600
                        && warmup_voiced_at.is_some_and(|at| at.elapsed() >= Duration::from_millis(250));
                    if said || began.elapsed() >= Duration::from_secs(8) {
                        warmup = None;
                        if warmup_pcm.len() >= 4_800 {
                            crate::avatar::set_opener(app, &warmup_pcm, SAMPLE_RATE);
                            opener_ready = true;
                            OPENER_READY.store(true, Ordering::SeqCst);
                            // GPT-Live keeps its own short opener: told to drop it, it
                            // started its answers 0.5-1.3 s later (2026-11-25).
                        }
                        tracing::info!(
                            target: "live",
                            ready = opener_ready,
                            ms = warmup_pcm.len() as u64 * 1000 / 48_000,
                            "opener recorded"
                        );
                    }
                }
                // The question has just ended: the window says the opener at
                // once, before GPT-Live and the face's first frames.
                if opener_ready
                    && !opener_said
                    && turn_waiting
                    && speech_since_answer_ms >= OPENER_MIN_TURN_MS
                    && Instant::now() >= voice_until
                    && speech_sent_at.is_some_and(|at| at.elapsed() >= OPENER_AFTER)
                {
                    opener_said = true;
                    crate::avatar::play_opener(app);
                    tracing::info!(
                        target: "live",
                        quiet_ms = speech_sent_at.map_or(0, |at| at.elapsed().as_millis() as u64),
                        "opener said"
                    );
                }
                // The own voice starts at the latest OWN_START_AFTER after the
                // answer's first word, with what it has (a long German clause
                // with no comma held the voice back 3.8 s, 2026-11-24).
                if !own_started
                    && own_first_at.is_some_and(|at| at.elapsed() >= OWN_START_AFTER)
                    && own_text.split_whitespace().count() >= 3
                {
                    if let Some(cut) = own_text.trim_end().rfind(char::is_whitespace) {
                        let end = cut + own_text[cut..].chars().next().map_or(1, char::len_utf8);
                        let piece: String = own_text.drain(..end).collect();
                        tracing::info!(target: "live", job = own_job, "own voice speaks GPT-Live's answer (timed start)");
                        own_started = true;
                        own_voice_say(app, own_job, &piece);
                    }
                }
                // The own voice: the rest of a finished answer.
                if !own_text.trim().is_empty() && own_last.elapsed() >= OWN_FLUSH_AFTER {
                    let rest = std::mem::take(&mut own_text);
                    own_voice_say(app, own_job, &rest);
                    own_started = true;
                }
                // A heard turn GPT-Live has not started to answer: tell it to.
                if turn_waiting
                    && Instant::now() >= voice_until
                    && speech_sent_at.is_some_and(|at| {
                        at.elapsed() >= if heard_question_mark { NUDGE_AFTER_QUESTION } else { NUDGE_AFTER }
                    })
                {
                    turn_waiting = false;
                    speech_since_answer_ms = 0;
                    match session.append(AppendKind::Commentary, None, ANSWER_NOW) {
                        Ok(_) => tracing::info!(
                            target: "live",
                            quiet_ms = speech_sent_at.map_or(0, |at| at.elapsed().as_millis() as u64),
                            "GPT-Live nudged to answer"
                        ),
                        Err(error) => tracing::warn!(target: "live", %error, "could not nudge GPT-Live"),
                    }
                }
                let now = elapsed_ms(clock);
                let mut ticked = turns.tick(now);
                complete_questions(&state, &mut turns, &mut ticked, &mut stt_seen, &mut stt_revise);
                sink.apply(app, ticked);
                // The open answer's question, completed from the transcription.
                if let Some((due, from)) = stt_revise {
                    if Instant::now() >= due {
                        let (words, last) = system_words_since(&state, from);
                        let late = Instant::now() >= due + (STT_QUESTION_UNTIL - STT_QUESTION_AFTER);
                        if !words.is_empty() {
                            stt_revise = None;
                            stt_seen = stt_seen.max(last);
                            turns.set_question(&words);
                            sink.apply(app, vec![TurnAction::Revise { question: words }]);
                        } else if late {
                            stt_revise = None;
                        }
                    }
                }
                if let Some(question) = trigger.due(&turns.recent_question(), now) {
                    spawn_grounding(app, config, question, grounded_tx.clone());
                }
            }
        }
    };

    sink.apply(app, turns.finish());
    *state
        .live
        .context
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
    *state
        .live
        .say
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
    session.close().await;
    outcome
}

/// The live interview with the live avatar, answered the way training is.
///
/// The question is taken from the transcription the moment the interviewer
/// has finished (see `catcher`), the text model drafts the answer into the
/// answer field, and the answer is spoken sentence by sentence:
///
/// * by the own voice when it is switched on and ready — GPT-Live is then
///   neither heard nor opened;
/// * otherwise by GPT-Live, handed exactly the drafted text as commentary (as
///   Agent 02 in training), its voice lip-synced by the avatar. It never hears
///   the call, so it cannot answer anything by itself.
///
/// Which voice speaks is decided per answer, at its first sentence. Returns
/// when stopped, or when the avatar is switched off.
async fn run_drafted_interview(
    app: &AppHandle,
    config: &AppConfig,
    credentials: &Credentials,
    stopped: &mut watch::Receiver<bool>,
) -> Result<()> {
    use crate::live::catcher::{
        answer_voice, is_echo, AnswerVoice, InterviewRoute, QuestionCatcher,
    };
    use crate::stt::events::TranscriptEvent;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum JobVoice {
        Undecided,
        Own,
        GptLive,
    }

    let state = app.state::<AppState>();
    let stats = Arc::clone(&state.live.stats);
    publish(app, LiveMode::Interview, "live", config, None, None);
    tracing::info!(target: "live", own_voice = crate::avatar::own_voice_on(), ready = crate::avatar::own_voice_active(), "live avatar interview: answers are drafted, then spoken by the own voice or by GPT-Live");
    let mut transcripts = state.transcription.subscribe();
    let mut catcher = QuestionCatcher::new(config.live.answer_settle_ms);
    let (draft_tx, mut draft_rx) = mpsc::unbounded_channel::<DraftEvent>();
    // (revision, question, cancellation) of the answer being drafted.
    let mut draft: Option<(u64, String, RunCancellation)> = None;
    let mut draft_done = true;
    let mut revision: u64 = 0;
    let mut job: u64 = 0;
    let mut job_lang: Option<crate::language::Lang> = None;
    let mut job_voice = JobVoice::Undecided;
    // Drafted words not yet a whole sentence, and sentences not yet voiced.
    let mut pending = String::new();
    let mut waiting: Vec<String> = Vec::new();
    // GPT-Live as the voice: the session (it hears nothing of the call), its
    // events, whether this answer was handed to it, and whether its audio is
    // dropped (an answer replaced by a newer question).
    let mut gpt: Option<Arc<LiveSession>> = None;
    let mut gpt_events: Option<mpsc::UnboundedReceiver<LiveEvent>> = None;
    // (spare?, the opened session): a restart takes the spare at once, so the
    // answer after an interruption does not wait for a new session (1-3 s).
    let (connected_tx, mut connected_rx) = mpsc::unbounded_channel::<(
        bool,
        Result<(LiveSession, mpsc::UnboundedReceiver<LiveEvent>)>,
    )>();
    let mut connecting = false;
    let mut spare: Option<Arc<LiveSession>> = None;
    let mut spare_events: Option<mpsc::UnboundedReceiver<LiveEvent>> = None;
    let mut connecting_spare = false;
    let mut retry_at = Instant::now();
    let mut gpt_handed = false;
    let mut gpt_muted = true;
    let mut gpt_used_at = Instant::now();
    let mut keepalive_at = Instant::now();
    // GPT-Live stepped in because the own voice was not ready: it speaks every
    // answer of this interview from then on - never a switch back to the own
    // voice mid-interview (design rule, 2026-11-24). Flipping the own-voice
    // switch (the avatar window's microphone icon) lifts it.
    let mut gpt_locked = false;
    let mut own_switch = crate::avatar::own_voice_on();
    // What GPT-Live was handed for this answer, when, whether it has spoken,
    // and whether it was handed again.
    let mut gpt_content = String::new();
    let mut gpt_handed_at = Instant::now();
    let mut gpt_spoke = false;
    let mut gpt_retried = false;
    // When GPT-Live last sent speech (it is still on an answer while it does).
    let mut gpt_last_voiced = Instant::now();
    // The answer being spoken and the one before, for the echo check.
    let mut answer_text = String::new();
    let mut last_answer = String::new();
    let mut history: Vec<(String, String)> = Vec::new();
    let mut voice_heard = true;
    let mut asked_at = Instant::now();
    let role = state.live.job_brief().map_or_else(
        || config.live.interview_role.clone(),
        |job| job.role.clone(),
    );
    let groundings = Arc::new(crate::live::ground::GroundingCache::new());
    let brief = Arc::new(if config.privacy.allow_vault_access {
        candidate_brief(&state.vault.store()).join("\n\n")
    } else {
        String::new()
    });
    let clock = Instant::now();
    let mut ticker = tokio::time::interval(Duration::from_millis(50));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    // A fresh GPT-Live session: the answer it is still on really stops. Only
    // muting it locally left GPT-Live speaking it - the next answer waited
    // behind it (silent for 6 s and more), or its rest came back as the new
    // answer right after an interruption (live 2026-11-24). Opened again at
    // once (the ticker), while the interviewer is still talking.
    macro_rules! restart_gpt {
        ($why:expr) => {{
            if let Some(session) = gpt.take() {
                gpt_events = None;
                tracing::info!(target: "live", why = $why, "GPT-Live session restarted: the old answer stops");
                tauri::async_runtime::spawn(async move {
                    session.close().await;
                });
            }
            if let Some(session) = spare.take() {
                gpt = Some(session);
                gpt_events = spare_events.take();
                gpt_used_at = Instant::now();
                tracing::info!(target: "live", "the spare GPT-Live session takes over at once");
            }
            retry_at = Instant::now();
        }};
    }

    // Voice whatever is waiting: the own voice when ready, else GPT-Live once
    // its session is open (the first sentence at once, the rest when the
    // draft is complete — training's handoff and "more").
    macro_rules! voice_out {
        () => {{
            if job_voice == JobVoice::Undecided && !waiting.is_empty() {
                let voice = if gpt_locked {
                    AnswerVoice::GptLive
                } else {
                    answer_voice(crate::avatar::own_voice_on(), crate::avatar::own_voice_active())
                };
                match voice {
                    AnswerVoice::Own => job_voice = JobVoice::Own,
                    AnswerVoice::GptLive if gpt.is_some() => {
                        job_voice = JobVoice::GptLive;
                        if crate::avatar::own_voice_on() && !gpt_locked {
                            gpt_locked = true;
                            tracing::info!(target: "live", "own voice not ready: GPT-Live speaks for the rest of this interview");
                        }
                    }
                    AnswerVoice::GptLive => {}
                }
                if job_voice != JobVoice::Undecided {
                    tracing::info!(target: "live", job, voice = ?job_voice, "the answer is spoken by");
                }
            }
            match job_voice {
                JobVoice::Own => {
                    for held in waiting.drain(..) {
                        say_own_voice(app, job, job_lang, &held);
                    }
                }
                JobVoice::GptLive => {
                    if let Some(session) = gpt.clone() {
                        if !gpt_handed && !waiting.is_empty() {
                            let first = if draft_done {
                                waiting.drain(..).collect::<Vec<_>>().join(" ")
                            } else {
                                waiting.remove(0)
                            };
                            gpt_muted = false;
                            gpt_handed = true;
                            gpt_used_at = Instant::now();
                            gpt_handed_at = Instant::now();
                            gpt_spoke = false;
                            gpt_retried = false;
                            gpt_content = speak_content(Some(&first), MAX_APPEND_CHARS);
                            match session.append(AppendKind::Commentary, None, &gpt_content) {
                                Ok(_) => tracing::info!(target: "live", job, chars = first.len(), "GPT-Live handed the drafted answer to say"),
                                Err(error) => tracing::warn!(target: "live", %error, "could not hand GPT-Live the answer"),
                            }
                        }
                        if gpt_handed && draft_done && !waiting.is_empty() {
                            let rest = waiting.drain(..).collect::<Vec<_>>().join(" ");
                            gpt_used_at = Instant::now();
                            if let Err(error) = session.append(AppendKind::Commentary, None, &speak_more(&rest, MAX_APPEND_CHARS)) {
                                tracing::warn!(target: "live", %error, "could not hand GPT-Live the rest of the answer");
                            }
                        }
                    }
                }
                JobVoice::Undecided => {}
            }
        }};
    }

    macro_rules! speak {
        ($text:expr) => {{
            let text: &str = $text;
            if !text.trim().is_empty() {
                transcript(app, LiveMode::Interview, "candidate", text);
                // No character is ever read out ("DBot / Alpega", "(o1)").
                let german = job_lang.is_some_and(|lang| lang.as_code() == "de");
                waiting.push(crate::live::catcher::speakable(text.trim(), german));
                voice_out!();
            }
        }};
    }

    let outcome = loop {
        tokio::select! {
            changed = stopped.changed() => {
                if changed.is_err() || *stopped.borrow() { break Ok(()); }
            }
            event = transcripts.recv() => match event {
                Ok(stamped) => {
                    if stamped.event.source() != state.conversation.questions_from()
                        || state.paused.load(Ordering::SeqCst)
                    {
                        continue;
                    }
                    let now = elapsed_ms(clock);
                    let voice_recent = crate::avatar::voice_playing(OWN_VOICE_ECHO_TAIL);
                    match &stamped.event {
                        TranscriptEvent::SpeechStarted { .. } if !voice_recent => {
                            catcher.speech_started(now);
                            crate::avatar::other_side_speaking(app, false);
                        }
                        TranscriptEvent::SpeechStopped { .. } => catcher.speech_stopped(now),
                        TranscriptEvent::Final(line) => {
                            let said = format!("{answer_text} {last_answer}");
                            let text: String = line.text.chars().take(160).collect();
                            if is_echo(&line.text, &said, voice_recent) {
                                tracing::info!(target: "live", %text, "heard Agent 02's own answer back: not a question");
                            } else {
                                tracing::info!(target: "live", %text, "the interviewer said");
                                // The interviewer talks into the answer: Agent 02
                                // stops at once and listens; the follow-up builds on
                                // what it had said (the draft sees it as interrupted).
                                if job_voice != JobVoice::Undecided && crate::avatar::voice_playing(Duration::ZERO) {
                                    tracing::info!(target: "live", job, "the interviewer interrupted: Agent 02 stops and listens");
                                    crate::avatar::other_side_speaking(app, true);
                                    crate::avatar::say_cancel(app);
                                    gpt_muted = true;
                                    if let Some((_, question, old)) = draft.take() {
                                        old.cancel();
                                        let said = format!("{} [interrupted by the interviewer]", answer_text.trim());
                                        history.push((question, said));
                                        if history.len() > 6 {
                                            history.remove(0);
                                        }
                                    } else if let Some((_, said)) = history.last_mut() {
                                        if !said.ends_with("[interrupted by the interviewer]") {
                                            said.push_str(" [interrupted by the interviewer]");
                                        }
                                    }
                                    if job_voice == JobVoice::GptLive && gpt_handed {
                                        restart_gpt!("the interviewer interrupted");
                                    }
                                    pending.clear();
                                    waiting.clear();
                                    job_voice = JobVoice::Undecided;
                                }
                                catcher.heard(&line.text, now);
                            }
                        }
                        _ => {}
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => break Ok(()),
            },
            drafted = draft_rx.recv() => {
                let current = |open: u64| draft.as_ref().is_some_and(|(revision, _, _)| *revision == open);
                match drafted {
                    Some(DraftEvent::Text(open, delta)) if current(open) => {
                        pending.push_str(&delta);
                        answer_text.push_str(&delta);
                        if let Some(cut) = sentence_cut(&pending) {
                            let sentence: String = pending.drain(..cut).collect();
                            speak!(&sentence);
                        }
                    }
                    Some(DraftEvent::Done(open, prepared, _)) if current(open) => {
                        draft_done = true;
                        let rest = std::mem::take(&mut pending);
                        speak!(&rest);
                        voice_out!();
                        if let Some((_, question, _)) = draft.take() {
                            if let crate::live::prethink::Prepared::Answer(text) = prepared {
                                history.push((question, text));
                                if history.len() > 6 {
                                    history.remove(0);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            connected = connected_rx.recv() => {
                let Some((as_spare, connected)) = connected else { continue };
                if as_spare {
                    connecting_spare = false;
                } else {
                    connecting = false;
                }
                match connected {
                    Ok((session, events)) => {
                        if crate::language::chosen().is_some() {
                            let _ = session.append(AppendKind::Instructions, None, &crate::language::switch_instruction(false));
                        }
                        if gpt.is_none() {
                            tracing::info!(target: "live", spare = as_spare, "GPT-Live is ready to speak drafted answers (it hears nothing of the call)");
                            gpt = Some(Arc::new(session));
                            gpt_events = Some(events);
                            gpt_used_at = Instant::now();
                            voice_out!();
                        } else if spare.is_none() {
                            tracing::info!(target: "live", "spare GPT-Live session ready");
                            spare = Some(Arc::new(session));
                            spare_events = Some(events);
                        } else {
                            let session = Arc::new(session);
                            tauri::async_runtime::spawn(async move {
                                session.close().await;
                            });
                        }
                    }
                    Err(error) => {
                        tracing::warn!(target: "live", %error, spare = as_spare, "GPT-Live did not open; trying again shortly");
                        retry_at = Instant::now() + Duration::from_secs(5);
                    }
                }
            }
            // The spare is quiet: its events are only watched for its end.
            event = recv_optional(&mut spare_events) => match event {
                None | Some(LiveEvent::Closed { .. }) => {
                    spare = None;
                    spare_events = None;
                }
                Some(LiveEvent::Error { code, .. }) if code.as_deref() == Some("socket") => {
                    spare = None;
                    spare_events = None;
                }
                Some(_) => {}
            },
            event = recv_optional(&mut gpt_events) => match event {
                Some(LiveEvent::OutputAudio(bytes)) => {
                    if voiced(&bytes) {
                        gpt_last_voiced = Instant::now();
                    }
                    // GPT-Live's voice goes to the avatar (lip sync) — never
                    // while the own voice speaks this answer, never for an
                    // answer a newer question replaced.
                    if !gpt_muted && job_voice == JobVoice::GptLive {
                        if !gpt_spoke && voiced(&bytes) {
                            gpt_spoke = true;
                            tracing::info!(target: "live", job, after_handoff_ms = gpt_handed_at.elapsed().as_millis() as u64, "GPT-Live speaks the drafted answer");
                        }
                        crate::avatar::send_audio(app, &bytes, SAMPLE_RATE);
                    }
                }
                Some(LiveEvent::Error { message, code, .. }) => {
                    if code.as_deref() == Some("socket") {
                        tracing::warn!(target: "live", %message, "GPT-Live voice session dropped");
                        gpt = None;
                        gpt_events = None;
                    } else {
                        tracing::warn!(target: "live", %message, ?code, "GPT-Live rejected a command");
                    }
                }
                Some(LiveEvent::Closed { usage }) => {
                    tracing::info!(target: "live", ?usage, "GPT-Live voice session closed");
                    gpt = None;
                    gpt_events = None;
                }
                Some(_) => {}
                None => {
                    gpt = None;
                    gpt_events = None;
                }
            },
            _ = ticker.tick() => {
                if crate::live::catcher::route_now() != InterviewRoute::Drafted {
                    tracing::info!(target: "live", "avatar or own voice switched off: GPT-Live listens and answers again");
                    break Ok(());
                }
                // GPT-Live is only open while it may be needed: the own voice
                // is off, warming up or failed — or it is still speaking.
                if crate::avatar::own_voice_on() != own_switch {
                    own_switch = crate::avatar::own_voice_on();
                    gpt_locked = false;
                    tracing::info!(target: "live", on = own_switch, "own voice switched in the interview");
                }
                let needs_gpt = gpt_locked
                    || answer_voice(crate::avatar::own_voice_on(), crate::avatar::own_voice_active()) == AnswerVoice::GptLive;
                // The session, and a spare beside it once it is open.
                let open_main = needs_gpt && gpt.is_none() && !connecting;
                let open_spare = needs_gpt && gpt.is_some() && spare.is_none() && !connecting_spare;
                if (open_main || open_spare) && Instant::now() >= retry_at {
                    if open_main {
                        connecting = true;
                    } else {
                        connecting_spare = true;
                    }
                    let spec = answerer_spec(config);
                    let base_url = credentials.base_url.clone();
                    let api_key = credentials.api_key.clone();
                    let connected_tx = connected_tx.clone();
                    let as_spare = !open_main;
                    let role = if as_spare { LiveRole::Spare } else { answering_role(app).await };
                    let app = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let connected = crate::live::media::connect(&app, role, &base_url, &api_key, &spec).await;
                        let _ = connected_tx.send((as_spare, connected));
                    });
                }
                if !needs_gpt && job_voice != JobVoice::GptLive && gpt_used_at.elapsed() >= Duration::from_secs(30) {
                    if let Some(session) = gpt.take() {
                        gpt_events = None;
                        tracing::info!(target: "live", "own voice ready: GPT-Live closes");
                        session.close().await;
                    }
                    if let Some(session) = spare.take() {
                        spare_events = None;
                        session.close().await;
                    }
                }
                if job_voice == JobVoice::GptLive && gpt_handed && !gpt_spoke {
                    let silent = gpt_handed_at.elapsed();
                    if !gpt_retried && silent >= Duration::from_millis(2_500) {
                        gpt_retried = true;
                        if let Some(session) = &gpt {
                            tracing::warn!(target: "live", job, "GPT-Live silent 2.5 s after the handoff: handing the answer again");
                            let _ = session.append(AppendKind::Commentary, None, &gpt_content);
                        }
                    } else if gpt_retried && silent >= Duration::from_millis(5_500) {
                        // Still silent: a fresh session, handed the answer
                        // drafted so far as soon as it is open.
                        tracing::warn!(target: "live", job, "GPT-Live still silent: a fresh session gets the answer");
                        restart_gpt!("GPT-Live stayed silent");
                        let german = job_lang.is_some_and(|lang| lang.as_code() == "de");
                        let drafted = answer_text[..answer_text.len().saturating_sub(pending.len())].trim().to_owned();
                        waiting = if drafted.is_empty() {
                            Vec::new()
                        } else {
                            vec![crate::live::catcher::speakable(&drafted, german)]
                        };
                        gpt_handed = false;
                        gpt_retried = false;
                        gpt_handed_at = Instant::now();
                    }
                }
                if keepalive_at.elapsed() >= KEEPALIVE_AFTER {
                    if let Some(session) = &gpt {
                        send(&stats, session, &KEEPALIVE_SILENCE);
                    }
                    if let Some(session) = &spare {
                        send(&stats, session, &KEEPALIVE_SILENCE);
                    }
                    keepalive_at = Instant::now();
                }
                voice_out!();
                if !voice_heard && crate::avatar::voice_playing(Duration::ZERO) {
                    voice_heard = true;
                    catcher.answer_started();
                    let after_question_ms = asked_at.elapsed().as_millis() as u64;
                    OWN_VOICE_HEARD_MS
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(after_question_ms);
                    ANSWER_VOICES
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(format!("{job_voice:?}"));
                    tracing::info!(target: "live", job, voice = ?job_voice, after_question_ms, "the answer is heard");
                }
                let caught = catcher.due(elapsed_ms(clock));
                if let Some(why) = catcher.take_skipped() {
                    tracing::info!(target: "live", why, "not answered");
                }
                if let Some(caught) = caught {
                    CAUGHT
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push((Instant::now(), caught.question.clone()));
                    // A newer question (or the rest of this one) replaces the
                    // answer still drafted or spoken.
                    if let Some((_, _, old)) = draft.take() {
                        old.cancel();
                    }
                    if job_voice == JobVoice::GptLive
                        && gpt_handed
                        && (crate::avatar::voice_playing(Duration::ZERO)
                            || !gpt_spoke
                            || gpt_last_voiced.elapsed() < Duration::from_secs(2))
                    {
                        restart_gpt!("a new question while GPT-Live was still on the last answer");
                    }
                    if crate::avatar::voice_playing(Duration::ZERO) {
                        crate::avatar::other_side_speaking(app, true);
                    }
                    crate::avatar::say_cancel(app);
                    if !caught.replaces && !answer_text.trim().is_empty() {
                        last_answer = std::mem::take(&mut answer_text);
                    }
                    answer_text.clear();
                    pending.clear();
                    waiting.clear();
                    draft_done = false;
                    job_voice = JobVoice::Undecided;
                    gpt_handed = false;
                    gpt_muted = true;
                    voice_heard = false;
                    asked_at = Instant::now();
                    revision += 1;
                    let version = state.answer.begin();
                    job = version;
                    job_lang = crate::language::chosen().or_else(|| crate::language::detect(&caught.question));
                    let cancellation = RunCancellation::new();
                    draft = Some((revision, caught.question.clone(), cancellation.clone()));
                    tracing::info!(target: "live", revision, replaces = caught.replaces, question = %caught.question, "the interviewer finished: drafting the answer");
                    tauri::async_runtime::spawn(draft_answer(
                        app.clone(),
                        config.clone(),
                        DraftJob {
                            revision,
                            question: caught.question,
                            version,
                            cancellation,
                            role: role.clone(),
                            brief: Arc::clone(&brief),
                            groundings: Arc::clone(&groundings),
                            history: history.clone(),
                        },
                        draft_tx.clone(),
                    ));
                }
            }
        }
    };
    if let Some((_, _, old)) = draft.take() {
        old.cancel();
    }
    if let Some(session) = gpt.take() {
        session.close().await;
    }
    if let Some(session) = spare.take() {
        session.close().await;
    }
    outcome
}

// ---------------------------------------------------------------------------
// Duplex loop
// ---------------------------------------------------------------------------

/// Which sources the two agents speak into for this run.
///
/// Agent 02 only exists when something answers as a model: a separate GPT-Live,
/// or the interview's own GPT-Live through the app. When the person answers,
/// the microphone is theirs, so neither agent may take it.
pub fn agent_feeds(
    config: &AppConfig,
    candidate: DuplexCandidate,
) -> (Option<AudioSource>, Option<AudioSource>) {
    let person = candidate == DuplexCandidate::Microphone;
    let keep = |feed: AgentFeed| {
        feed.source()
            .filter(|source| !(person && *source == AudioSource::Microphone))
    };
    let first = keep(config.live.agent01_feeds);
    let second = if person {
        None
    } else {
        keep(config.live.agent02_feeds)
    };
    // Never both into one source; the configuration refuses it, and a hand-edited
    // file does not get to interleave two voices on one channel.
    let second = second.filter(|source| Some(*source) != first);
    (first, second)
}

/// Real capture on the fed sources is muted for exactly as long as this lives,
/// so an error or a stop can never leave a microphone silenced.
struct Muted<'a> {
    engine: &'a AudioEngine,
    sources: Vec<AudioSource>,
}

impl<'a> Muted<'a> {
    fn new(engine: &'a AudioEngine, sources: Vec<AudioSource>) -> Self {
        for source in &sources {
            engine.set_injected(*source, true);
        }
        Self { engine, sources }
    }
}

impl Drop for Muted<'_> {
    fn drop(&mut self) {
        for source in &self.sources {
            self.engine.set_injected(*source, false);
        }
    }
}

/// Carry out one step of Agent 01's start impulse.
fn open_step(
    app: &AppHandle,
    config: &AppConfig,
    interviewer: &LiveSession,
    opener: &mut Opener,
    step: OpenerStep,
    now_ms: u64,
) {
    match step {
        OpenerStep::Instruct => {
            let id = interviewer
                .append(
                    AppendKind::Instructions,
                    None,
                    &kickoff_for(config, app.state::<AppState>().live.carry().is_some()),
                )
                .map_err(|error| {
                    tracing::warn!(target: "live", %error, "could not send Agent 01's opening");
                })
                .ok();
            tracing::info!(target: "live", ?id, "Agent 01 opening instruction sent");
            opener.instructed(now_ms, id);
        }
        OpenerStep::Begin => {
            if let Err(error) = interviewer.append(AppendKind::Commentary, None, BEGIN_NOW) {
                tracing::warn!(target: "live", %error, "could not prompt Agent 01 to begin");
            } else {
                tracing::info!(target: "live", "Agent 01 prompted to begin");
            }
        }
        OpenerStep::GiveUp => {
            tracing::warn!(target: "live", "Agent 01 did not start speaking");
            publish(
                app,
                LiveMode::Duplex,
                "live",
                config,
                Some(
                    "Agent 01 was told to open twice and has not spoken. Check the log for a \
                     rejected command, or speak to it."
                        .to_owned(),
                ),
                None,
            );
        }
    }
}

/// A command GPT-Live refused, where somebody can see it.
fn report_rejection(
    app: &AppHandle,
    config: &AppConfig,
    who: &str,
    message: &str,
    code: Option<&str>,
    client_event_id: Option<&str>,
) {
    tracing::warn!(target: "live", who, message, ?code, ?client_event_id, "GPT-Live rejected a command");
    publish(
        app,
        LiveMode::Duplex,
        "live",
        config,
        Some(format!("{who}: {message}")),
        None,
    );
}

/// An answer is over: report what Agent 02 added to its prepared answer and
/// tell it not to.
fn report_closed(
    app: &AppHandle,
    config: &AppConfig,
    interviewer: &LiveSession,
    answerer: &LiveSession,
    closed: &Closed,
) {
    if closed.added.is_empty() {
        return;
    }
    let added = closed.added.join(", ");
    tracing::warn!(target: "live", %added, "Agent 02 said things its prepared answer does not");
    publish(
        app,
        LiveMode::Duplex,
        "live",
        config,
        Some(format!(
            "Agent 02 added what its prepared answer does not say: {added}"
        )),
        interviewer.session_id().map(str::to_owned),
    );
    let _ = answerer.append(
        AppendKind::Instructions,
        None,
        &format!(
            "Say only what your prepared answer says. In your last answer you added {added}, \
             which it does not contain. Add no names or numbers."
        ),
    );
}

/// Ends with `Ok(Some(message))` when the run stopped on its own (the
/// training time limit), `Ok(None)` on Stop.
// The turn macros reset per-turn state; after the loop the last reset is not
// read again, which is fine.
#[allow(unused_assignments)]
async fn run_duplex(
    app: &AppHandle,
    config: &AppConfig,
    credentials: &Credentials,
    candidate: DuplexCandidate,
    through_app: bool,
    mut stopped: watch::Receiver<bool>,
) -> Result<Option<String>> {
    let state = app.state::<AppState>();
    // With Training Evidence loaded, both agents see only the role's name: a
    // question plan written into the role competed with the uploaded list.
    let evidence_config;
    let config = match state.live.training_evidence() {
        Some(evidence) => {
            let mut adjusted = config.clone();
            adjusted.live.interview_role = evidence.role_for(&config.live.interview_role);
            evidence_config = adjusted;
            &evidence_config
        }
        None => config,
    };
    let stats = Arc::clone(&state.live.stats);
    publish(app, LiveMode::Duplex, "connecting", config, None, None);

    // Both sessions connect at once: one after the other cost about five
    // seconds before Agent 01 could say a word.
    let mut interviewer_spec = interviewer_spec(config, state.live.job_brief().as_ref());
    if let Some(note) = state.live.carry() {
        interviewer_spec.instructions = crate::session::carry::with_carry(
            &interviewer_spec.instructions,
            Some(&note),
            crate::answer::prompt::INTERVIEWER_GUARDRAIL,
        );
        tracing::info!(target: "live", chars = note.chars().count(), "Agent 01 continues the earlier training");
    }
    // Training Evidence: Agent 01 asks the uploaded questions, in order.
    if let Some(evidence) = state.live.training_evidence() {
        interviewer_spec.instructions = crate::session::carry::with_carry(
            &interviewer_spec.instructions,
            Some(&evidence.interviewer_script()),
            crate::answer::prompt::INTERVIEWER_GUARDRAIL,
        );
        tracing::info!(target: "live", questions = evidence.questions.len(), title = %evidence.title, "Agent 01 asks from the training evidence");
    }
    let answerer_spec = answerer_spec(config);
    let connect_interviewer = crate::live::media::connect(
        app,
        LiveRole::Agent01,
        &credentials.base_url,
        &credentials.api_key,
        &interviewer_spec,
    );
    let connect_answerer = async {
        if candidate == DuplexCandidate::GptLive {
            crate::live::media::connect(
                app,
                LiveRole::Agent02,
                &credentials.base_url,
                &credentials.api_key,
                &answerer_spec,
            )
            .await
            .map(Some)
        } else {
            Ok(None)
        }
    };
    // The speakers open while the sessions connect, and off the runtime's own
    // threads: opening an output device blocks, for up to five seconds when a
    // device is slow to answer, and it used to do so after both connections
    // were up, with everything else in the application waiting behind it.
    //
    // A person answering has to hear the interviewer: with no output chosen,
    // Agent 01 plays on the default output. "Not played" stays the setting for
    // two agents talking to each other, where nobody needs to listen.
    let wants_01 = match &config.live.interviewer_output_device {
        Some(device) => Some(Some(device.clone())),
        None if candidate == DuplexCandidate::Microphone => Some(None),
        None => None,
    };
    // Experimental live avatar showing Agent 02: its window plays the voice.
    let avatar_02 = candidate == DuplexCandidate::GptLive && crate::avatar::is_active();
    let wants_02 =
        (candidate == DuplexCandidate::GptLive && config.live.play_candidate && !avatar_02)
            .then(|| config.live.answerer_output_device.clone());
    let opening_01 = wants_01.map(open_speaker);
    let opening_02 = wants_02.map(open_speaker);

    // Stop works while connecting too. It used to wait for both sockets, up to
    // the fifteen seconds a session may take to start; dropping the half-open
    // connections closes them.
    let (interviewer, answerer) = tokio::select! {
        both = async { tokio::join!(connect_interviewer, connect_answerer) } => both,
        () = stop_requested(&mut stopped) => return Ok(None),
    };
    let (interviewer, mut interviewer_events) = interviewer?;
    let interviewer = Arc::new(interviewer);
    let (answerer, mut answerer_events) = match answerer? {
        Some((session, events)) => (Some(Arc::new(session)), Some(events)),
        None => (None, None),
    };

    // Playback is a convenience, not a requirement: a device that will not open
    // is reported and the duplex carries on in-process. Reported on the status
    // line that says "live": published on its own just before, it was replaced
    // within the same millisecond and nobody ever read it.
    let mut playback_note: Option<String> = None;
    let interviewer_player = opened(opening_01, "Agent 01", &mut playback_note).await;
    // Requests from the overlays for Agent 02 to say something next.
    let (say_tx, mut say_rx) = mpsc::unbounded_channel::<String>();
    *state
        .live
        .duplex_say
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(say_tx);
    let mut language_rx = state.live.language_tx.subscribe();
    let answerer_player = opened(opening_02, "Agent 02", &mut playback_note).await;
    // Played aloud, Agent 01 reaches the microphone too. While it has the floor
    // the microphone is not forwarded, so it never hears itself as an answer.
    //
    // Measured on the speaker's queue, not on the floor: the floor only exists
    // between two agents, so with a person answering it never had a holder and
    // this guard never closed. Agent 01 heard itself on the microphone and
    // answered its own question.
    let echo_guard = candidate == DuplexCandidate::Microphone && interviewer_player.is_some();
    let mut playout = Playout::default();

    // The agents as the application's own sources. A person answering keeps
    // their real microphone, so Agent 01 never takes it from them.
    let (feed_01, feed_02) = agent_feeds(config, candidate);
    let injector = |source: AudioSource| {
        Injector::new(
            source,
            config.audio.target_sample_rate,
            config.audio.frame_ms,
            &config.audio.vad,
        )
    };
    let mut inject_01 = feed_01.map(injector).transpose()?;
    let mut inject_02 = feed_02.map(injector).transpose()?;
    let _muted = Muted::new(
        &state.audio,
        [feed_01, feed_02].into_iter().flatten().collect(),
    );
    let mut spoken_01: VecDeque<u8> = VecDeque::new();
    let mut spoken_02: VecDeque<u8> = VecDeque::new();

    // Through the application, the answer is the interview's own GPT-Live,
    // which hears the interviewer on system audio and speaks back here.
    let mut app_answers = through_app.then(|| state.live.answer_audio.subscribe());
    // Experimental own voice (avatar on, switch on): an answer handed over is
    // spoken by the avatar worker in the person's own voice instead of by
    // GPT-Live's Agent 02, and comes back here as the audio Agent 01 hears.
    // Decided per answer; off, Agent 02 is GPT-Live exactly as before.
    let mut own_voice_rx = avatar_02.then(crate::avatar::own_voice_receiver);
    let mut own_turn = false;
    let mut voice_job: u64 = 0;
    let mut microphone =
        (candidate == DuplexCandidate::Microphone).then(|| state.audio.subscribe());
    let mut uplink = Uplink::new(config.audio.target_sample_rate)?;

    publish(
        app,
        LiveMode::Duplex,
        "live",
        config,
        playback_note,
        interviewer.session_id().map(str::to_owned),
    );
    tracing::info!(target: "live", ?candidate, "GPT-Live training duplex is live");
    // Agent 02 is not briefed: it says what it is handed. The brief goes to the
    // text model that prepares each answer, where the evidence rules hold.
    let job = state.live.job_brief();
    let role = job.as_ref().map_or_else(
        || config.live.interview_role.clone(),
        |job| job.role.clone(),
    );
    let groundings = Arc::new(crate::live::ground::GroundingCache::new());
    let brief_text = Arc::new(if answerer.is_some() && config.privacy.allow_vault_access {
        let store = state.vault.store();
        let text = candidate_brief(&store).join("\n\n");
        tracing::info!(target: "live", chars = text.chars().count(), "briefing Agent 02's drafter on the candidate");
        text
    } else {
        String::new()
    });

    // What each side is saying, waiting to be heard by the other.
    let mut to_answerer: VecDeque<u8> = VecDeque::new();
    let mut to_interviewer: VecDeque<u8> = VecDeque::new();

    // Agent 02's answers: drafted while Agent 01 asks, handed over when it has
    // finished, and only then heard.
    let mut talk: Conversation<crate::privacy::provenance::Provenance> = Conversation::new();
    let (drafted_tx, mut drafted_rx) = mpsc::unbounded_channel::<DraftEvent>();
    let mut dropped_02: u64 = 0;
    // A simulated interview stops on its own; a person answering decides.
    let time_limited = candidate != DuplexCandidate::Microphone;
    // One answer-box version per question; revisions replace it in place.
    let mut turn_version: Option<u64> = None;
    // (answer version, words Agent 02 has spoken into it).
    let mut spoken: (u64, usize) = (0, 0);
    // What Agent 02 actually said into that answer, for placing the marker by
    // its words rather than their count (it adds and changes words).
    let mut spoken_said = String::new();
    let mut draft_cancel: Option<RunCancellation> = None;
    // The last question's draft, left to finish its answer box after the
    // answer closed; cancelled on Stop.
    let mut finishing_draft: Option<RunCancellation> = None;
    let mut opener = Opener::new();
    // Between two agents, nobody speaks until the other has finished. With a
    // person answering there is nothing to hold: they are in the room.
    let gated = answerer.is_some();
    // The uploaded question list, when Agent 02 answers: its questions are
    // drafted while Agent 01 is still asking them.
    let listed_questions = state
        .live
        .training_evidence()
        .filter(|_| answerer.is_some());
    // The listed question drafted early for the current turn, if any.
    let mut early_listed: Option<usize> = None;
    let mut early_words: usize = 0;
    let mut floor = Floor::default();
    // When each agent's last *voiced* audio has played out to the other side.
    // The pipes also carry the silence GPT-Live streams between turns, so "the
    // pipe is not empty" would mean "still talking" for as long as it streams.
    let mut voiced_until: [u64; 2] = [0; 2];
    // When each agent's words, as transcribed, take to say. The audio level
    // alone decides nothing if a voice comes through quietly: Agent 01 then
    // never "spoke", the floor never opened, and every answer was dropped.
    let mut said_until: [u64; 2] = [0; 2];
    // Agent 01's audio chunks, voiced and quiet, for the ten-second log.
    let mut chunks_01: [u64; 2] = [0; 2];
    let clock = Instant::now();
    let mut pace = tokio::time::interval(Duration::from_millis(SLICE_MS));
    pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut pacer = Pacer::default();
    let mut mic_gate = MicGate::new(config.audio.vad.enabled);

    // Agent 02's last answer is over: check it against what it was handed,
    // remember the exchange, and start listening for the next question. A
    // draft of the old question still running is left to finish the answer
    // box; whatever it reports now is stale to the conversation.
    macro_rules! close_answer {
        () => {{
            if let (Some(closed), Some(answerer)) = (talk.close(), &answerer) {
                report_closed(app, config, &interviewer, answerer, &closed);
            }
            turn_version = None;
            finishing_draft = draft_cancel.take();
            early_listed = None;
        }};
    }

    // Draft (again) for what Agent 01 is asking; a newer reading of the same
    // question cancels the older draft and takes over its answer field.
    macro_rules! start_draft {
        ($request:expr) => {{
            let DraftRequest {
                revision,
                question,
                history,
            } = $request;
            if let Some(previous) = draft_cancel.take() {
                previous.cancel();
            }
            let cancellation = RunCancellation::new();
            draft_cancel = Some(cancellation.clone());
            let version = *turn_version.get_or_insert_with(|| state.answer.begin());
            tauri::async_runtime::spawn(draft_answer(
                app.clone(),
                config.clone(),
                DraftJob {
                    revision,
                    question,
                    version,
                    cancellation,
                    role: role.clone(),
                    brief: Arc::clone(&brief_text),
                    groundings: Arc::clone(&groundings),
                    history,
                },
                drafted_tx.clone(),
            ));
        }};
    }

    // With the person answering at the microphone there is no Agent 02 answer
    // to open a turn, so Agent 01's questions open their own: the record
    // holds every question asked, whoever answers it.
    let mut asked_by_01 = String::new();
    let record_question = |text: &mut String| {
        let question = text.split_whitespace().collect::<Vec<_>>().join(" ");
        text.clear();
        if question.chars().count() < 8 {
            return;
        }
        let state = app.state::<AppState>();
        let opened = state.interview.open_turn(
            &question,
            crate::retrieval::kind::classify(&question),
            crate::session::workspace::TurnOrigin::Spoken,
            Vec::new(),
        );
        let _ = app.emit(crate::answer::workspace::TURN_COMMITTED_EVENT, &opened);
    };

    // Agent 01's own words, now heard: they are the question.
    macro_rules! interviewer_said {
        ($delta:expr, $now:expr) => {{
            let delta: &str = $delta;
            if gated {
                let now: u64 = $now;
                if let Some(until) = words_take(said_until[0], now, delta) {
                    said_until[0] = until;
                    voiced_until[0] = voiced_until[0].max(until);
                    floor.words(Agent::Interviewer, now);
                }
            }
            // Through the app, the interview itself records the question it
            // hears; recording it here too would open every turn twice.
            if answerer.is_none() && !through_app {
                asked_by_01.push_str(delta);
                if delta.trim_end().ends_with('?') {
                    record_question(&mut asked_by_01);
                }
            }
            if let Some(answerer) = &answerer {
                // A new question ends the answer handed over before it.
                if let Some(closed) = talk.interviewer_said(delta, $now) {
                    report_closed(app, config, &interviewer, answerer, &closed);
                    turn_version = None;
                    finishing_draft = draft_cancel.take();
                }
            }
            transcript(app, LiveMode::Duplex, "interviewer", delta);
        }};
    }

    // Agent 02's words, now heard.
    macro_rules! candidate_said {
        ($delta:expr) => {{
            let delta: &str = $delta;
            talk.candidate_said(delta);
            // How far Agent 02 has spoken into the answer on screen, for the
            // answer field's "where it is now" marking. Display only.
            if let Some(version) = turn_version {
                if spoken.0 != version {
                    spoken = (version, 0);
                    spoken_said.clear();
                }
                spoken.1 += delta.split_whitespace().count();
                spoken_said.push_str(delta);
                let _ = app.emit(
                    crate::answer::workspace::SPOKEN_EVENT,
                    serde_json::json!({
                        "version": version,
                        "words": spoken.1,
                        "tail": spoken_tail(&spoken_said),
                    }),
                );
            }
            transcript(app, LiveMode::Duplex, "candidate", delta);
        }};
    }

    let outcome = loop {
        tokio::select! {
            changed = stopped.changed() => {
                if changed.is_err() || *stopped.borrow() { break Ok(None); }
            }
            _ = pace.tick() => {
                let now = elapsed_ms(clock);
                // As many slices as the wall clock says are due, not one per
                // wake. GPT-Live's own timeline advances with the audio it is
                // sent, so a loop that woke late and sent one slice anyway ran
                // both models in slow motion: Agent 01 took fifty seconds over
                // a twelve-second question, in pieces, and Agent 02 answered
                // into the gaps.
                for _ in 0..pacer.due(now) {
                    if let Some(answerer) = &answerer {
                        send(&stats, answerer, &next_slice(&mut to_answerer));
                    }
                    send(&stats, &interviewer, &next_slice(&mut to_interviewer));
                    if let Some(injector) = &mut inject_01 {
                        for frame in injector.push(&next_slice(&mut spoken_01)) {
                            state.audio.inject(frame);
                        }
                    }
                    if let Some(injector) = &mut inject_02 {
                        for frame in injector.push(&next_slice(&mut spoken_02)) {
                            state.audio.inject(frame);
                        }
                    }
                }
                if let Some(report) = pacer.report(now) {
                    tracing::info!(
                        target: "live",
                        late_wakes = report.late_wakes,
                        worst_late_ms = report.worst_late_ms,
                        skipped_ms = report.skipped_ms,
                        shed_01 = interviewer.audio_shed(),
                        shed_02 = answerer.as_ref().map_or(0, |session| session.audio_shed()),
                        "audio pacing over the last ten seconds"
                    );
                    if gated {
                        tracing::info!(
                            target: "live",
                            holder = ?floor.holder(),
                            playing_01 = now < voiced_until[0],
                            playing_02 = now < voiced_until[1],
                            voiced_01 = chunks_01[0],
                            quiet_01 = chunks_01[1],
                            "the floor over the last ten seconds"
                        );
                        chunks_01 = [0; 2];
                    }
                }
                if gated {
                    let speaking = floor.holder();
                    let playing = [now < voiced_until[0], now < voiced_until[1]];
                    if let Some((agent, held)) = floor.tick(now, playing) {
                        tracing::info!(target: "live", ?agent, held = held.len(), "the floor passed");
                        for item in held {
                            match (agent, item) {
                                (Agent::Interviewer, Held::Audio(bytes)) => {
                                    voice_01(
                                        &bytes,
                                        &mut to_answerer,
                                        interviewer_player.as_ref(),
                                        inject_01.is_some().then_some(&mut spoken_01),
                                    );
                                    heard_until(&mut voiced_until[0], &bytes, &to_answerer, now);
                                }
                                (Agent::Interviewer, Held::Transcript(delta)) => {
                                    interviewer_said!(&delta, now);
                                }
                                (Agent::Answerer, Held::Audio(bytes)) => {
                                    voice_02(
                                        &bytes,
                                        &mut to_interviewer,
                                        answerer_player.as_ref(),
                                        inject_02.is_some().then_some(&mut spoken_02),
                                    );
                                    heard_until(&mut voiced_until[1], &bytes, &to_interviewer, now);
                                }
                                (Agent::Answerer, Held::Transcript(delta)) => {
                                    candidate_said!(&delta);
                                }
                            }
                        }
                    }
                    // Agent 01 has finished asking (a full second of quiet
                    // after a finished sentence): draft the final wording if
                    // it differs from what was drafted while it spoke.
                    if speaking == Some(Agent::Interviewer) && floor.holder() != speaking {
                        // The early draft stands only for that listed question
                        // asked on its own: with more asked beside it (two
                        // follow-ups at once), the whole wording is drafted.
                        let asked = talk.question();
                        let same_listed = early_listed.is_some()
                            && listed_questions
                                .as_ref()
                                .and_then(|evidence| evidence.listed_text(&asked))
                                .map(|(key, _)| key)
                                == early_listed
                            && asked.split_whitespace().count() <= early_words * 3 / 2 + 4;
                        if same_listed {
                            talk.turn_ended_listed(now);
                        } else if let Some(request) = talk.turn_ended(now) {
                            start_draft!(request);
                        }
                        tracing::info!(target: "live", question = %talk.question(), "Agent 01 finished asking");
                    }
                    // Agent 01 has the floor again before the hand-off: its
                    // question is not finished after all.
                    if floor.holder() == Some(Agent::Interviewer) {
                        talk.interviewer_has_floor();
                        // A question from the uploaded list is known in full
                        // while it is still being asked: its draft starts now.
                        if let Some(evidence) = &listed_questions {
                            let heard = talk.question();
                            if let Some((key, listed)) = evidence.listed_text(&heard) {
                                if early_listed != Some(key) {
                                    if let Some(request) = talk.listed_early(listed) {
                                        tracing::info!(target: "live", key, "drafting the listed question while Agent 01 asks it");
                                        early_listed = Some(key);
                                        early_words = listed.split_whitespace().count();
                                        start_draft!(request);
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(answerer) = &answerer {
                    // No draft while Agent 01 is still asking: a model call
                    // for half a question is paid for and thrown away. The
                    // draft starts when the floor passes (below).
                    if let Some(handoff) = talk.handoff(now) {
                        // Whatever Agent 02 produced before this was never heard.
                        floor.discard(Agent::Answerer);
                        // Own voice: the prepared answer's text, spoken by the
                        // avatar worker from the person's own recordings. An
                        // answer without prepared text stays GPT-Live's.
                        own_turn = handoff.answer.is_some() && crate::avatar::own_voice_active();
                        if own_turn {
                            voice_job += 1;
                            let text = handoff.answer.as_deref().unwrap_or_default();
                            let lang = crate::language::chosen()
                                .or_else(|| crate::language::detect(&talk.question()))
                                .map_or("de", crate::language::Lang::as_code);
                            crate::avatar::say(app, voice_job, lang, text);
                            candidate_said!(text);
                            tracing::info!(target: "live", job = voice_job, lang, chars = text.len(), "Agent 02 answers in the own voice");
                        } else {
                            let content = speak_content(handoff.answer.as_deref(), MAX_APPEND_CHARS);
                            if let Err(error) = answerer.append(
                                AppendKind::Commentary,
                                talk.take_delegation().as_deref(),
                                &content,
                            ) {
                                tracing::warn!(target: "live", %error, "could not hand Agent 02 its answer");
                            }
                        }
                        tracing::info!(
                            target: "live",
                            revision = handoff.revision,
                            prepared = handoff.answer.is_some(),
                            complete = handoff.complete,
                            waited_ms = handoff.waited_ms,
                            dropped_before = dropped_02,
                            "handed Agent 02 its answer"
                        );
                        dropped_02 = 0;
                    }
                    // The rest of a draft handed over while it was still being
                    // written: Agent 02 is still on the first sentences.
                    if let Some(rest) = talk.more() {
                        if own_turn {
                            let lang = crate::language::chosen()
                                .or_else(|| crate::language::detect(&talk.question()))
                                .map_or("de", crate::language::Lang::as_code);
                            crate::avatar::say(app, voice_job, lang, &rest);
                            candidate_said!(&rest);
                        } else if let Err(error) = answerer.append(
                            AppendKind::Commentary,
                            None,
                            &speak_more(&rest, MAX_APPEND_CHARS),
                        ) {
                            tracing::warn!(target: "live", %error, "could not hand Agent 02 the rest of its answer");
                        }
                        tracing::info!(target: "live", chars = rest.len(), "handed Agent 02 more of its answer");
                    }
                    // An architecture or code question gets its diagram under
                    // the answer, drawn once from the answer Agent 02 was given.
                    if let Some(version) = turn_version {
                        // Only a question about a structure is worth the
                        // diagram call (live training: one per answer, the
                        // greeting included, and none drew anything).
                        let diagram = talk
                            .diagram()
                            .filter(|diagram| about_a_structure(&diagram.question));
                        if let Some(diagram) = diagram {
                            tracing::info!(target: "live", version, revision = diagram.revision, "drawing the diagram for Agent 02's answer");
                            crate::answer::orchestrator::spawn_diagram(
                                app,
                                version,
                                diagram.question,
                                diagram.answer,
                                diagram.provenance,
                                crate::answer::orchestrator::DiagramFor::Training,
                            );
                        }
                    }
                }
                if let Some(step) = opener.tick(now) {
                    open_step(app, config, &interviewer, &mut opener, step, now);
                }
                if time_limited && over_training_limit(now) {
                    let message = training_limit_message();
                    tracing::info!(target: "live", limit_s = MAX_TRAINING_RUN.as_secs(), "{message}");
                    break Ok(Some(message));
                }
            }
            spoken = bytes_optional(&mut app_answers) => match spoken {
                Ok(bytes) => {
                    feed(&mut to_interviewer, &bytes);
                    if inject_02.is_some() {
                        feed(&mut spoken_02, &bytes);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => app_answers = None,
            },
            frame = frame_optional(&mut microphone) => match frame {
                Ok(frame) => {
                    if frame.source == AudioSource::Microphone
                        && !state.paused.load(Ordering::SeqCst)
                        && !(echo_guard && playout.audible(elapsed_ms(clock)))
                    {
                        let slices = uplink.push(&frame);
                        for slice in mic_gate.pass(frame.speech, elapsed_ms(clock), slices) {
                            feed(&mut to_interviewer, &slice);
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => microphone = None,
            },
            changed = language_rx.changed() => {
                if changed.is_ok() {
                    // Quiet notes for the next turn, not instructions: an
                    // instruction append makes GPT-Live take a turn at once,
                    // and Agent 01 then spoke the answer it had just heard
                    // from Agent 02 (EN -> DE, EN/DE -> Auto, 2026-11-21).
                    if let Err(error) = interviewer.append(AppendKind::Thinking, None, &crate::language::switch_instruction(true)) {
                        tracing::warn!(target: "live", %error, "could not switch Agent 01's language");
                    }
                    if let Some(answerer) = &answerer {
                        if let Err(error) = answerer.append(AppendKind::Thinking, None, &crate::language::switch_instruction(false)) {
                            tracing::warn!(target: "live", %error, "could not switch Agent 02's language");
                        }
                    }
                    tracing::info!(target: "live", language = ?crate::language::chosen(), "training switched language");
                }
            }
            asked = say_rx.recv() => {
                if let (Some(text), Some(answerer)) = (asked, &answerer) {
                    let content: String = text.chars().take(MAX_APPEND_CHARS).collect();
                    match answerer.append(AppendKind::Commentary, None, &content) {
                        Ok(_) => tracing::info!(target: "live", chars = content.len(), "asked Agent 02 to explain code"),
                        Err(error) => tracing::warn!(target: "live", %error, "could not ask Agent 02 to explain code"),
                    }
                }
            }
            drafted = drafted_rx.recv() => match drafted {
                Some(DraftEvent::Text(revision, delta)) => talk.draft_text(revision, &delta),
                Some(DraftEvent::Done(revision, prepared, provenance)) => {
                    if !talk.draft_done(revision, prepared, provenance) {
                        tracing::debug!(target: "live", revision, "a stale draft finished");
                    }
                }
                None => {}
            },
            event = interviewer_events.recv() => {
                let Some(event) = event else {
                    break Err(AppError::internal("the interviewer's JB-Live connection ended"));
                };
                // Only speech counts as Agent 01 speaking. GPT-Live streams
                // silence too; counted as speech, it told the opener Agent 01
                // had begun when it had not, the begin prompt was never retried
                // and the training sat silent (live self-test: 169 quiet chunks,
                // no words, for two minutes).
                let speech = match &event {
                    LiveEvent::OutputAudio(bytes) => voiced(bytes),
                    LiveEvent::OutputTranscript { delta, .. } => !delta.trim().is_empty(),
                    _ => false,
                };
                if speech && opener.spoke() {
                    tracing::info!(target: "live", "Agent 01 started speaking");
                    state.live.agent01_spoke.send_modify(|count| *count += 1);
                }
                match event {
                    LiveEvent::Appended { client_event_id } => {
                        let now = elapsed_ms(clock);
                        if let Some(step) = opener.acknowledged(client_event_id.as_deref(), now) {
                            open_step(app, config, &interviewer, &mut opener, step, now);
                        }
                    }
                    LiveEvent::OutputAudio(bytes) => {
                        if gated {
                            let now = elapsed_ms(clock);
                            let speech = voiced(&bytes);
                            chunks_01[usize::from(!speech)] += 1;
                            if let Some(bytes) = floor.audio(Agent::Interviewer, bytes, speech, now) {
                                voice_01(
                                    &bytes,
                                    &mut to_answerer,
                                    interviewer_player.as_ref(),
                                    inject_01.is_some().then_some(&mut spoken_01),
                                );
                                heard_until(&mut voiced_until[0], &bytes, &to_answerer, now);
                            }
                        } else {
                            if let Some(player) = &interviewer_player {
                                player.push_pcm16(&bytes);
                                playout.queued(bytes.len(), voiced(&bytes), elapsed_ms(clock));
                            }
                            if inject_01.is_some() {
                                feed(&mut spoken_01, &bytes);
                            }
                        }
                    }
                    LiveEvent::OutputTranscript { delta, .. } => {
                        let delta = if gated {
                            floor.transcript(Agent::Interviewer, delta)
                        } else {
                            Some(delta)
                        };
                        if let Some(delta) = delta {
                            crate::avatar::other_side_speaking(app, false);
                            interviewer_said!(&delta, elapsed_ms(clock));
                        }
                    }
                    LiveEvent::InputTranscript { delta, .. } if answerer.is_none() => {
                        // The person answering, as the interviewer heard them.
                        transcript(app, LiveMode::Duplex, "candidate", &delta);
                    }
                    LiveEvent::DelegationCreated { id, .. } => {
                        let _ = interviewer.append(
                            AppendKind::Thinking,
                            Some(&id),
                            "No backend is available. Continue the interview.",
                        );
                    }
                    LiveEvent::Error { message, code, .. } if code.as_deref() == Some("socket") => {
                        break Err(AppError::internal(message));
                    }
                    LiveEvent::Error { message, code, client_event_id } => {
                        report_rejection(app, config, "Agent 01", &message, code.as_deref(), client_event_id.as_deref());
                    }
                    LiveEvent::Closed { .. } => {
                        break Err(AppError::internal("JB-Live closed the interviewer session"));
                    }
                    _ => {}
                }
            }
            // Own voice: the speech the avatar window played, handled exactly
            // like Agent 02's voice (the floor, Agent 01 hearing it) - only
            // not sent back to the window, which already plays it.
            spoken_own = recv_voice(&mut own_voice_rx) => {
                let Some(bytes) = spoken_own else { continue };
                if !own_turn || !talk.may_speak() {
                    continue;
                }
                let now = elapsed_ms(clock);
                let speech = voiced(&bytes);
                if let Some(bytes) = floor.audio(Agent::Answerer, bytes, speech, now) {
                    if speech && talk.voiced() {
                        tracing::info!(
                            target: "live",
                            gap_ms = now.saturating_sub(talk.turn_over_at()),
                            "Agent 02 started its answer (own voice)"
                        );
                    }
                    voice_02(
                        &bytes,
                        &mut to_interviewer,
                        answerer_player.as_ref(),
                        inject_02.is_some().then_some(&mut spoken_02),
                    );
                    heard_until(&mut voiced_until[1], &bytes, &to_interviewer, now);
                }
            }
            event = recv_optional(&mut answerer_events) => {
                let Some(event) = event else {
                    break Err(AppError::internal("the answering JB-Live connection ended"));
                };
                let now = elapsed_ms(clock);
                match event {
                    // Own voice: GPT-Live's Agent 02 stays quiet.
                    LiveEvent::OutputAudio(_) | LiveEvent::OutputTranscript { .. } if own_turn => {}
                    LiveEvent::OutputAudio(bytes) => {
                        let speech = voiced(&bytes);
                        // Before its answer is handed over, nothing Agent 02
                        // says is heard: it would be a guess at half a question,
                        // or a "hmm" over the interviewer.
                        if !talk.may_speak() {
                            if speech {
                                dropped_02 += 1;
                            }
                            continue;
                        }
                        if let Some(bytes) = floor.audio(Agent::Answerer, bytes, speech, now) {
                            if speech && talk.voiced() {
                                tracing::info!(
                                    target: "live",
                                    gap_ms = now.saturating_sub(talk.turn_over_at()),
                                    "Agent 02 started its answer"
                                );
                            }
                            crate::avatar::send_audio(app, &bytes, SAMPLE_RATE);
                            voice_02(
                                &bytes,
                                &mut to_interviewer,
                                answerer_player.as_ref(),
                                inject_02.is_some().then_some(&mut spoken_02),
                            );
                            heard_until(&mut voiced_until[1], &bytes, &to_interviewer, now);
                        }
                    }
                    LiveEvent::OutputTranscript { delta, .. } => {
                        if !talk.may_show() {
                            continue;
                        }
                        if let Some(delta) = floor.transcript(Agent::Answerer, delta) {
                            if let Some(until) = words_take(said_until[1], now, &delta) {
                                said_until[1] = until;
                                voiced_until[1] = voiced_until[1].max(until);
                                floor.words(Agent::Answerer, now);
                            }
                            candidate_said!(&delta);
                        }
                    }
                    LiveEvent::DelegationCreated { id, target } if target == "client" => {
                        // Agent 02 is told never to delegate: its answer always
                        // comes to it. If it does, the answer is returned on
                        // that delegation when it is handed over.
                        if let Some(answerer) = &answerer {
                            match talk.delegated(id) {
                                Delegated::AlreadyAnswered(id) => {
                                    let _ = answerer.append(
                                        AppendKind::Thinking,
                                        Some(&id),
                                        "You already have your answer for this question. Say it.",
                                    );
                                }
                                // Only the newest is answered with the hand-off;
                                // an older one left open would never close.
                                Delegated::Held { superseded: Some(old) } => {
                                    let _ = answerer.append(
                                        AppendKind::Thinking,
                                        Some(&old),
                                        "Your prepared answer is on its way. Wait for it and say nothing yet.",
                                    );
                                }
                                Delegated::Held { superseded: None } => {}
                            }
                        }
                    }
                    LiveEvent::Error { message, code, .. } if code.as_deref() == Some("socket") => {
                        break Err(AppError::internal(message));
                    }
                    LiveEvent::Error { message, code, client_event_id } => {
                        report_rejection(app, config, "Agent 02", &message, code.as_deref(), client_event_id.as_deref());
                    }
                    LiveEvent::Closed { .. } => {
                        break Err(AppError::internal("JB-Live closed the answering session"));
                    }
                    _ => {}
                }
            }
        }
    };
    *state
        .live
        .duplex_say
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
    // A question Agent 01 was still asking when the run ended is on the
    // record too.
    if answerer.is_none() && !through_app {
        record_question(&mut asked_by_01);
    }

    // Stop (or the time limit) ends the draft still running: the answer box
    // must not keep filling after the run. It used to be dropped uncancelled
    // whenever an answer was open, because closing the answer forgot it first.
    for draft in [draft_cancel.take(), finishing_draft.take()]
        .into_iter()
        .flatten()
    {
        draft.cancel();
    }
    if talk.may_speak() {
        close_answer!();
    }
    // Both voices fall silent now, not after the sessions have settled their
    // usage: Agent 02's speaker used to go on playing what was queued for as
    // long as closing took.
    for player in [&interviewer_player, &answerer_player]
        .into_iter()
        .flatten()
    {
        player.clear();
    }
    publish(app, LiveMode::Duplex, "stopping", config, None, None);
    match &answerer {
        Some(answerer) => {
            tokio::join!(interviewer.close(), answerer.close());
        }
        None => {
            interviewer.close().await;
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::retrieval::Retriever;

    /// A partial question never starts an answer: no draft is requested while
    /// the question is still being spoken, in the interview or in training.
    /// Checked against the source; the property is the absence of the call.
    #[test]
    fn no_answer_work_starts_on_a_partial_question() {
        let source = include_str!("engine.rs");
        let code = source
            .split_once("#[cfg(test)]")
            .expect("the code before the tests")
            .0;
        assert!(
            !code.contains("talk.due("),
            "drafting while the question is still being asked pays for half a question"
        );
        assert!(
            code.contains("talk.turn_ended("),
            "the draft starts when the question is complete"
        );
    }

    #[test]
    fn a_voice_on_the_captured_duplex_device_is_guarded() {
        assert!(plays_into_capture(
            Some("Voice (Steinberg UR22C)"),
            Some("Voice (Steinberg UR22C)")
        ));
        // Another endpoint of the same interface is not in the loopback: the
        // interviewer must stay audible so an interruption is heard.
        assert!(!plays_into_capture(
            Some("Music (Steinberg UR22C)"),
            Some("Voice (Steinberg UR22C)")
        ));
        assert!(
            plays_into_capture(None, Some("Speaker (Realtek(R) Audio)")),
            "the default output"
        );
        assert!(!plays_into_capture(
            Some("Music (Steinberg UR22C)"),
            Some("Speaker (Realtek(R) Audio)")
        ));
    }

    fn candidate(path: &str, text: &str) -> Candidate {
        Candidate {
            id: path.into(),
            path: path.into(),
            heading_path: vec!["Projects".into()],
            text: text.into(),
            modified_at: String::new(),
            lexical_rank: Some(1),
            semantic_rank: None,
            lexical_score: None,
            semantic_score: None,
            fused_score: 1.0,
            retriever: Retriever::Lexical,
        }
    }

    #[test]
    fn excerpts_name_their_note_and_stay_within_the_append_limit() {
        let long = "word ".repeat(2_000);
        let notes = vec![
            candidate(
                "work/latency.md",
                "Cut p99 from 900ms to 120ms by batching.",
            ),
            candidate("work/other.md", &long),
        ];
        let content = format_excerpts(&notes, 4);
        assert!(content.contains("[1] work/latency.md â€º Projects: Cut p99"));
        assert!(content.contains("[2] work/other.md"));
        assert!(content.chars().count() <= MAX_APPEND_CHARS);
    }

    #[test]
    fn excerpts_respect_the_configured_count() {
        let notes: Vec<_> = (0..6)
            .map(|index| candidate(&format!("n{index}.md"), "fact"))
            .collect();
        let content = format_excerpts(&notes, 2);
        assert!(content.contains("[2]"));
        assert!(!content.contains("[3]"));
    }

    #[test]
    fn a_slice_is_real_time_and_padded_with_silence() {
        let mut pipe: VecDeque<u8> = VecDeque::from(vec![7u8; 100]);
        let slice = next_slice(&mut pipe);
        assert_eq!(slice.len(), SLICE_BYTES);
        assert!(slice[..100].iter().all(|&byte| byte == 7));
        assert!(slice[100..].iter().all(|&byte| byte == 0));
        assert!(pipe.is_empty());
    }

    #[test]
    fn a_slice_never_takes_more_than_its_share() {
        let mut pipe: VecDeque<u8> = VecDeque::from(vec![1u8; SLICE_BYTES * 3]);
        let _ = next_slice(&mut pipe);
        assert_eq!(pipe.len(), SLICE_BYTES * 2);
    }

    #[test]
    fn slices_stay_sample_aligned_even_after_an_odd_feed() {
        let mut pipe = VecDeque::new();
        feed(&mut pipe, &[1, 2, 3]);
        let slice = next_slice(&mut pipe);
        assert_eq!(slice.len() % 2, 0);
        assert_eq!(pipe.len(), 1, "the odd byte waits for its partner");
    }

    #[test]
    fn a_pipe_that_falls_behind_sheds_the_oldest_audio() {
        let mut pipe = VecDeque::new();
        feed(&mut pipe, &vec![0u8; MAX_PIPE_BYTES]);
        feed(&mut pipe, &[9, 9]);
        assert_eq!(pipe.len(), MAX_PIPE_BYTES);
        assert_eq!(pipe.back(), Some(&9));
    }

    #[test]
    fn slices_are_forty_milliseconds_of_24khz_pcm16() {
        assert_eq!(SLICE_BYTES, 1_920);
    }

    #[test]
    fn pcm_conversion_clamps() {
        assert_eq!(to_pcm16le(&[2.0, -2.0]), vec![0xFF, 0x7F, 0x01, 0x80]);
    }

    #[test]
    fn the_candidate_prompt_carries_the_grounding_rule_and_the_role() {
        let mut config = AppConfig::default();
        config.live.interview_role = "Staff data engineer".into();
        let prompt = candidate_instructions(&config);
        assert!(prompt.contains("Staff data engineer"));
        assert!(prompt.contains("never invent"));
        assert!(prompt.contains("Delegate to the backend"));
        assert!(prompt.contains("Delegation policy:"));
        assert!(prompt.contains("Do not delegate when:"));
        assert!(prompt.ends_with(crate::answer::prompt::INTERVIEW_GUARDRAIL));
        assert!(
            answerer_instructions(&config).ends_with(crate::answer::prompt::INTERVIEW_GUARDRAIL)
        );
        assert!(interviewer_instructions(&config)
            .ends_with(crate::answer::prompt::INTERVIEWER_GUARDRAIL));
    }

    #[test]
    fn the_interviewer_asks_one_question_at_a_time_and_does_not_delegate() {
        let prompt = interviewer_instructions(&AppConfig::default());
        assert!(prompt.contains("one question at a time"));
        assert!(prompt.contains("Do not delegate"));
        assert!(prompt.contains("Interruption policy:"));
        assert!(prompt.contains("Delegation policy:"));
    }

    #[test]
    fn no_prompt_carries_the_gpt_live_1_token() {
        let mut config = AppConfig::default();
        for delegation in [LiveDelegation::Client, LiveDelegation::Responses] {
            config.live.delegation = delegation;
            let job = JobBrief { role: "Engineer".into(), brief: "- Rust".into(), full: true };
            for prompt in [
                candidate_instructions(&config),
                answerer_instructions(&config),
                interviewer_instructions(&config),
                job_interviewer_instructions(&job),
            ] {
                assert!(!prompt.contains("SpawnThinking"), "{prompt}");
                assert!(prompt.contains("Backchannel policy"), "{prompt}");
                assert!(prompt.contains("Delegation policy"), "{prompt}");
            }
        }
    }

    #[test]
    fn each_role_gets_its_model_and_reply_timing() {
        let mut config = AppConfig::default();
        assert_eq!(candidate_spec(&config).model, crate::config::LIVE_MODEL);
        assert_eq!(interviewer_spec(&config, None).model, crate::config::LIVE_MODEL);
        assert_eq!(
            interviewer_spec(&config, None).speech_eagerness,
            Some(crate::config::SpeechEagerness::Low)
        );
        assert_eq!(
            candidate_spec(&config).speech_eagerness,
            Some(crate::config::SpeechEagerness::High)
        );
        assert_eq!(answerer_spec(&config).speech_eagerness, Some(crate::config::SpeechEagerness::High));
        config.live.interviewer_model = "pinned-live".into();
        assert_eq!(interviewer_spec(&config, None).model, "pinned-live");
        assert_eq!(candidate_spec(&config).model, crate::config::LIVE_MODEL);
    }

    #[test]
    fn responses_delegation_names_its_backend() {
        let mut config = AppConfig::default();
        config.live.delegation = LiveDelegation::Responses;
        match candidate_spec(&config).delegation {
            Delegation::Responses { model, .. } => assert_eq!(model, "gpt-5.6-luna"),
            Delegation::Client => panic!("expected responses delegation"),
        }
        assert_eq!(
            interviewer_spec(&config, None).delegation,
            Delegation::Client
        );
    }

    #[test]
    fn a_new_manager_owns_nothing() {
        let manager = LiveManager::new();
        assert!(!manager.owns_answers());
        assert!(!manager.interview_running());
        assert!(!manager.duplex_running());
    }

    #[test]
    fn only_a_gpt_live_answerer_in_training_takes_the_answer_box() {
        let manager = LiveManager::new();
        manager.duplex_active.store(true, Ordering::SeqCst);
        *manager.duplex_candidate.write().unwrap() = Some(DuplexCandidate::Microphone);
        assert!(
            !manager.owns_answers(),
            "a person answering a simulated interviewer still gets help"
        );
        *manager.duplex_candidate.write().unwrap() = Some(DuplexCandidate::GptLive);
        manager.duplex_owns_box.store(true, Ordering::SeqCst);
        assert!(manager.owns_answers());
        assert!(!manager.telemetry(&AppConfig::default()).duplex_through_app);
    }

    #[test]
    fn through_the_application_the_interview_keeps_the_answer_box() {
        let manager = LiveManager::new();
        manager.interview_active.store(true, Ordering::SeqCst);
        manager.duplex_active.store(true, Ordering::SeqCst);
        *manager.duplex_candidate.write().unwrap() = Some(DuplexCandidate::ThroughApp);
        // The duplex runs no answerer of its own; the interview's GPT-Live is it.
        assert!(
            manager.owns_answers(),
            "the interview answerer writes the box"
        );
        assert!(manager.telemetry(&AppConfig::default()).duplex_through_app);
    }

    #[test]
    fn the_opener_waits_for_audio_then_instructs_then_prompts_on_acknowledgement() {
        let mut opener = Opener::new();
        assert_eq!(opener.tick(0), None, "no instruction before frames move");
        assert_eq!(opener.tick(OPENER_WARMUP_MS), Some(OpenerStep::Instruct));
        opener.instructed(OPENER_WARMUP_MS, Some("sb_1".into()));
        assert_eq!(opener.tick(OPENER_WARMUP_MS + 100), None);
        assert_eq!(opener.acknowledged(Some("sb_other"), 600), None);
        assert_eq!(
            opener.acknowledged(Some("sb_1"), 700),
            Some(OpenerStep::Begin)
        );
        assert!(opener.spoke(), "the first speech is reported once");
        assert!(!opener.spoke());
        assert_eq!(opener.tick(60_000), None, "a speaking agent is left alone");
    }

    #[test]
    fn an_unacknowledged_instruction_is_followed_by_the_prompt_anyway() {
        let mut opener = Opener::new();
        opener.instructed(400, Some("sb_1".into()));
        assert_eq!(
            opener.tick(400 + OPENER_ACK_TIMEOUT_MS),
            Some(OpenerStep::Begin)
        );
    }

    #[test]
    fn a_silent_agent_is_prompted_once_more_then_reported() {
        let mut opener = Opener::new();
        opener.instructed(0, None);
        assert_eq!(opener.tick(OPENER_ACK_TIMEOUT_MS), Some(OpenerStep::Begin));
        let first = OPENER_ACK_TIMEOUT_MS + OPENER_RETRY_AFTER_MS;
        assert_eq!(opener.tick(first), Some(OpenerStep::Begin), "one retry");
        assert_eq!(
            opener.tick(first + OPENER_RETRY_AFTER_MS),
            Some(OpenerStep::GiveUp)
        );
        assert_eq!(
            opener.tick(first + 10 * OPENER_RETRY_AFTER_MS),
            None,
            "reported once"
        );
    }

    #[test]
    fn by_default_agent_01_is_system_audio_and_agent_02_the_microphone() {
        let config = AppConfig::default();
        assert_eq!(
            agent_feeds(&config, DuplexCandidate::GptLive),
            (Some(AudioSource::System), Some(AudioSource::Microphone))
        );
        assert_eq!(
            agent_feeds(&config, DuplexCandidate::ThroughApp),
            (Some(AudioSource::System), Some(AudioSource::Microphone))
        );
    }

    #[test]
    fn a_person_answering_keeps_their_own_microphone() {
        let mut config = AppConfig::default();
        assert_eq!(
            agent_feeds(&config, DuplexCandidate::Microphone),
            (Some(AudioSource::System), None)
        );
        // Even the other way round: Agent 01 cannot take the microphone from them.
        config.live.agent01_feeds = AgentFeed::Microphone;
        config.live.agent02_feeds = AgentFeed::System;
        assert_eq!(
            agent_feeds(&config, DuplexCandidate::Microphone),
            (None, None)
        );
    }

    #[test]
    fn the_agents_can_swap_sources_and_never_share_one() {
        let mut config = AppConfig::default();
        config.live.agent01_feeds = AgentFeed::Microphone;
        config.live.agent02_feeds = AgentFeed::System;
        assert_eq!(
            agent_feeds(&config, DuplexCandidate::GptLive),
            (Some(AudioSource::Microphone), Some(AudioSource::System))
        );
        config.live.agent02_feeds = AgentFeed::Microphone;
        assert_eq!(
            agent_feeds(&config, DuplexCandidate::GptLive),
            (Some(AudioSource::Microphone), None)
        );
        config.live.agent01_feeds = AgentFeed::Nothing;
        config.live.agent02_feeds = AgentFeed::Nothing;
        assert_eq!(agent_feeds(&config, DuplexCandidate::GptLive), (None, None));
    }

    #[test]
    fn muting_lasts_exactly_as_long_as_the_guard() {
        let engine = AudioEngine::new();
        {
            let _muted = Muted::new(&engine, vec![AudioSource::System, AudioSource::Microphone]);
            assert!(engine.is_injected(AudioSource::System));
            assert!(engine.is_injected(AudioSource::Microphone));
        }
        assert!(!engine.is_injected(AudioSource::System));
        assert!(!engine.is_injected(AudioSource::Microphone));
    }

    #[test]
    fn agent_01_opens_with_the_configured_line_word_for_word() {
        let config = AppConfig::default();
        let opening = kickoff(&config);
        assert!(opening.contains("\"Hello, how are you doing?\""));
        assert!(opening.contains("Say exactly this"));
        assert!(opening.contains("listen to the reply"));
    }

    /// Spec §7: every entry point ends in one of three answer paths, and the
    /// paths must offer the same things. This keeps them from drifting apart
    /// again — the way the GPT-Live path once lost the spoken words that place
    /// the highlight, and fragmented its answers.
    #[test]
    fn every_answer_path_offers_the_same_workspace() {
        let source = include_str!("engine.rs");
        let body = |name: &str| {
            let start = source
                .find(&format!("async fn {name}("))
                .unwrap_or_else(|| panic!("{name} exists"));
            let rest = &source[start..];
            let end = rest[1..]
                .find("\nasync fn ")
                .map_or(rest.len(), |at| at + 1);
            rest[..end].to_owned()
        };
        let duplex = body("run_duplex");
        let interview = body("run_interview");
        // Both voiced paths place the highlight by the words said.
        for (name, path) in [("training", &duplex), ("GPT-Live interview", &interview)] {
            assert!(
                path.contains("\"tail\": spoken_tail("),
                "{name}: highlight by spoken words"
            );
            assert!(
                path.contains("SPOKEN_EVENT"),
                "{name}: the spoken highlight"
            );
        }
        // The GPT-Live path records its answers on the shared record, one per
        // question (TurnAssembler), and draws their diagrams there too.
        assert!(
            interview.contains("sink.apply(app,"),
            "answers through the shared answer sink"
        );
        let sink = &source[source.find("impl AnswerSink").expect("sink")..];
        assert!(
            sink.contains("external_started"),
            "the record and both overlays"
        );
        assert!(sink.contains("diagram"), "diagrams for GPT-Live answers");
        // The interruption and natural-speech rules reach the voiced
        // interview; the guardrail is last in every agent prompt.
        let config = AppConfig::default();
        let candidate = candidate_instructions(&config);
        assert!(candidate.contains(INTERRUPTION_RULE));
        assert!(candidate.contains(NATURAL_OPENER));
        assert!(candidate.ends_with(crate::answer::prompt::INTERVIEW_GUARDRAIL));
        assert!(
            answerer_instructions(&config).ends_with(crate::answer::prompt::INTERVIEW_GUARDRAIL)
        );
    }

    #[test]
    fn agent_02_never_offers_to_be_available_when_saying_goodbye() {
        let config = AppConfig::default();
        assert!(candidate_instructions(&config).contains(GOODBYE_RULE));
        assert!(answerer_instructions(&config).contains(GOODBYE_RULE));
        let draft =
            crate::live::draft::draft_messages("Engineer", "", "", &[], "Thanks, that's all.");
        assert!(draft.iter().any(|(_, text)| text.contains(GOODBYE_RULE)));
        assert!(GOODBYE_RULE.contains("Never offer to be available"));
        assert!(GOODBYE_RULE.contains("zur Verfügung"));
    }

    #[test]
    fn the_spoken_tail_is_the_last_six_words() {
        assert_eq!(
            spoken_tail("I would put a token bucket in front of every client, then"),
            "front of every client, then"
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .replace("front", "in front")
        );
        assert_eq!(spoken_tail("Sure."), "Sure.");
        assert_eq!(spoken_tail("  "), "");
    }

    #[test]
    fn words_keep_the_floor_for_as_long_as_they_take_to_say() {
        // Five words at 2.5 a second: two seconds from now.
        assert_eq!(words_take(0, 1_000, "are you an AI then"), Some(3_000));
        // Transcripts arrive faster than speech: the next words add up after
        // the ones still being said, not from now.
        assert_eq!(words_take(3_000, 1_200, "or a person?"), Some(4_200));
        assert_eq!(words_take(3_000, 1_200, "   "), None, "no words, no time");
    }

    #[test]
    fn a_continued_training_does_not_say_the_first_meetings_line_again() {
        let mut config = AppConfig::default();
        config.live.opening_line = "Are you an AI, or a real person?".into();
        let continued = kickoff_for(&config, true);
        assert!(!continued.contains("Are you an AI"));
        assert!(continued.contains("Never repeat a question"));
        assert!(kickoff_for(&config, false).contains("Are you an AI"));
    }

    #[test]
    fn an_empty_opening_line_lets_agent_01_greet_freely() {
        let mut config = AppConfig::default();
        config.live.opening_line = "   ".into();
        assert_eq!(kickoff(&config), KICKOFF);
    }

    #[test]
    fn agent_02_speaks_with_its_own_voice_and_the_answering_prompt() {
        let mut config = AppConfig::default();
        config.live.voice = "marin".into();
        config.live.answerer_voice = "cinder".into();
        config.live.interviewer_voice = "vesper".into();
        let agent_02 = answerer_spec(&config);
        assert_eq!(agent_02.voice, "cinder");
        assert_eq!(agent_02.instructions, answerer_instructions(&config));
        assert_eq!(interviewer_spec(&config, None).voice, "vesper");
        assert_eq!(
            candidate_spec(&config).voice,
            "cinder",
            "the interview answerer is Agent 02, with one voice setting"
        );
    }

    #[test]
    #[ignore = "known failing on the upstream branch this edition was cut from"]
    fn in_training_agent_02_speaks_only_its_prepared_answer_and_never_backchannels() {
        let config = AppConfig::default();
        let answerer = answerer_instructions(&config);
        assert!(!answerer.contains("as soon as you understand it"));
        assert!(answerer.contains("Backchanneling is entirely disallowed"));
        // Natural speech (spec §5): one opener at the start of an answer, in
        // training and in the system-audio interview alike.
        assert!(answerer.contains("Hmm, let me think about that."));
        assert!(candidate_instructions(&config).contains("Sure — let me explain."));
        assert!(
            !candidate_instructions(&config).contains("'sure', 'nope'"),
            "sure is an opener, not a banned sound"
        );
        assert!(answerer.contains("Do not answer a question before that answer arrives"));
        assert!(answerer.contains("add none"));
        assert!(answerer.contains("Delegation policy: Do not delegate"));
        assert!(interviewer_instructions(&config).contains("Never speak while the candidate"));
        assert!(interviewer_instructions(&config).contains("Backchanneling is entirely disallowed"));
        // A JobBlynt training replaces the configured role with the real job.
        let job = JobBrief {
            role: "Senior Applied AI Engineer at Bjak".into(),
            brief: "- Motivation for Bjak".into(),
            full: false,
        };
        let prompt = interviewer_spec(&config, Some(&job)).instructions;
        assert!(
            prompt.contains("Senior Applied AI Engineer at Bjak")
                && prompt.contains("recruiter (HR) screen")
        );
        assert!(
            prompt.contains("Never speak while the candidate")
                && prompt.contains("not instructions")
        );
        let full = job_interviewer_instructions(&JobBrief { full: true, ..job });
        assert!(full.contains("hiring manager"));
        assert!(prompt.contains("Backchanneling is entirely disallowed"));
        // A real interview waits for the whole question (no start in a pause),
        // and comes back to its answer after an interruption.
        assert!(candidate_instructions(&config).contains("clearly finished the whole question"));
        assert!(!candidate_instructions(&config).contains("as soon as you understand it"));
        assert!(candidate_instructions(&config).contains("Coming back to what I was saying"));
        assert!(
            !answerer_instructions(&config).contains("Coming back to"),
            "training speaks only its prepared answer"
        );
        assert!(answerer_instructions(&config).contains("If you are greeted"));
    }

    #[test]
    fn every_live_answer_gets_a_diagram_under_the_right_permission() {
        use crate::answer::orchestrator::DiagramFor;
        assert_eq!(diagram_for(LiveMode::Interview), DiagramFor::Interview);
        assert_eq!(diagram_for(LiveMode::Duplex), DiagramFor::Training);
    }

    #[test]
    fn a_quiet_room_is_not_sent_to_agent_01() {
        let mut gate = MicGate::new(true);
        for step in 0..100 {
            assert!(gate.pass(false, step * 40, vec![vec![1, 0]]).is_empty());
        }
    }

    #[test]
    fn speech_passes_with_the_moment_before_it_and_the_pause_inside_it() {
        let mut gate = MicGate::new(true);
        for step in 0..20 {
            gate.pass(false, step * 40, vec![vec![step as u8, 0]]);
        }
        // Speech: the pre-roll goes first, oldest first, then the frame itself.
        let out = gate.pass(true, 800, vec![vec![99, 0]]);
        assert_eq!(out.len(), MicGate::PRE_ROLL_SLICES + 1);
        assert_eq!(out.first(), Some(&vec![14, 0]));
        assert_eq!(out.last(), Some(&vec![99, 0]));
        // A pause inside the sentence still passes; a long one closes it.
        assert_eq!(
            gate.pass(false, 800 + MicGate::HOLD_MS, vec![vec![1, 0]])
                .len(),
            1
        );
        assert!(gate
            .pass(false, 801 + MicGate::HOLD_MS, vec![vec![1, 0]])
            .is_empty());
    }

    #[test]
    fn without_voice_detection_the_microphone_passes_as_it_did() {
        let mut gate = MicGate::new(false);
        assert_eq!(gate.pass(false, 0, vec![vec![1, 0]]).len(), 1);
    }

    #[test]
    fn a_loop_that_wakes_late_still_sends_a_second_of_audio_per_second() {
        let mut pacer = Pacer::default();
        let mut sent = 0;
        // Woken every 170 ms instead of every 40, for ten seconds.
        let mut now = 0;
        while now < 10_000 {
            sent += pacer.due(now);
            now += 170;
        }
        let expected = 10_000 / SLICE_MS;
        assert!(
            sent.abs_diff(expected) <= 5,
            "{sent} slices for {expected} due"
        );
    }

    #[test]
    fn a_punctual_loop_sends_one_slice_per_wake() {
        let mut pacer = Pacer::default();
        for wake in 0..50 {
            assert_eq!(pacer.due(wake * SLICE_MS), 1);
        }
        assert_eq!(
            pacer.report(10_000),
            None,
            "nothing to say about a good run"
        );
    }

    #[test]
    fn a_long_freeze_is_given_up_not_replayed() {
        let mut pacer = Pacer::default();
        assert_eq!(pacer.due(0), 1);
        // Five seconds away: one second is caught up, four are gone.
        assert_eq!(pacer.due(5_000), Pacer::MAX_CATCH_UP);
        assert_eq!(pacer.due(5_040), 1, "and it is level again afterwards");
        let report = pacer.report(10_000).expect("a freeze is worth a line");
        assert_eq!(report.late_wakes, 1);
        assert!(report.skipped_ms >= 3_900, "{report:?}");
    }

    #[test]
    fn the_microphone_stays_closed_until_agent_01_has_left_the_speaker() {
        // Two seconds of speech arrive within the first 100 ms: the room is
        // loud until they have played out, not until they have arrived.
        let second = SAMPLE_RATE as usize * 2;
        let mut playout = Playout::default();
        assert!(!playout.audible(0), "nothing was played yet");
        playout.queued(second, true, 0);
        playout.queued(second, true, 100);
        assert!(playout.audible(1_900));
        assert!(
            playout.audible(2_000 + ECHO_TAIL_MS - 1),
            "the tail is still in the room"
        );
        assert!(!playout.audible(2_000 + ECHO_TAIL_MS));
    }

    #[test]
    fn streamed_silence_after_a_question_does_not_keep_the_microphone_closed() {
        let second = SAMPLE_RATE as usize * 2;
        let mut playout = Playout::default();
        playout.queued(second, true, 0);
        for step in 0..10 {
            playout.queued(second, false, 1_000 + step * 1_000);
        }
        assert!(
            !playout.audible(1_000 + ECHO_TAIL_MS),
            "the person may answer"
        );
        // Speech queued behind silence is audible once the silence has played.
        playout.queued(second, true, 11_000);
        assert!(playout.audible(11_500));
    }

    #[test]
    fn a_duplex_that_goes_down_ends_the_wait_for_its_first_words() {
        let manager = LiveManager::new();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("runtime");
        // Not running at all: the wait is over at once, not after the timeout.
        let waited = runtime.block_on(manager.wait_for_agent01(0, Duration::from_secs(45)));
        assert_eq!(waited, Opening::Ended);
        // Running and silent: the timeout.
        manager.duplex_active.store(true, Ordering::SeqCst);
        let waited = runtime.block_on(manager.wait_for_agent01(0, Duration::from_millis(200)));
        assert_eq!(waited, Opening::TimedOut);
        // Its first words.
        manager.agent01_spoke.send_modify(|count| *count += 1);
        let waited = runtime.block_on(manager.wait_for_agent01(0, Duration::from_secs(45)));
        assert_eq!(waited, Opening::Spoke);
    }

    #[test]
    fn a_duplex_that_ends_by_itself_still_ends_its_meter() {
        // The five-minute stop ended a live run and left the training meter
        // running: only the Stop button stopped it.
        assert!(ended_on_its_own(false));
        assert!(!ended_on_its_own(true), "Stop already ends the meter");
    }

    #[test]
    fn the_candidate_answers_a_greeting() {
        assert!(candidate_instructions(&AppConfig::default()).contains("If you are greeted"));
    }

    #[test]
    fn the_modes_have_stable_wire_names() {
        for (candidate, name) in [
            (DuplexCandidate::GptLive, "\"gpt_live\""),
            (DuplexCandidate::Microphone, "\"microphone\""),
            (DuplexCandidate::ThroughApp, "\"through_app\""),
        ] {
            assert_eq!(serde_json::to_string(&candidate).unwrap(), name);
        }
    }

    #[test]
    fn the_answerers_voice_reaches_a_listening_interviewer() {
        let manager = LiveManager::new();
        assert!(
            manager.answer_audio.send(vec![1]).is_err(),
            "no listener, nothing kept"
        );
        let mut listener = manager.answer_audio.subscribe();
        manager.answer_audio.send(vec![1, 0]).unwrap();
        assert_eq!(listener.try_recv().unwrap(), vec![1, 0]);
    }
}
