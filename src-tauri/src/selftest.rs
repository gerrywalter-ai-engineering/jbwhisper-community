//! An end-to-end self-test of the live training, with nobody at the mouse.
//!
//! Started only when `JBW_SELFTEST` is set. It drives the real backend the way
//! the buttons do — the real GPT-Live sessions, the real audio route — and
//! writes what it found to `selftest-report.json` in the data directory, then
//! closes the application.
//!
//! What it proves live (specif.md, acceptance table):
//!
//! 1. Agent 01 asks, Agent 02 answers, one turn per complete question. Agent
//!    01's opening line is the identity question ("are you an AI?"): it does
//!    not stop the training and no answer talks about models, prompts, itself
//!    or "who is answering".
//! 2. Stop ends everything: the report is clean, a second Stop is harmless, a
//!    token held by a background task is dead, and no audio is sent to
//!    GPT-Live afterwards.
//! 3. Training memory: the training just run is offered to continue; a
//!    continued training starts with every earlier turn and Agent 01 does not
//!    ask the same questions again.
//! 4. With no window heartbeat the backend watchdog ends the session itself.

use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Manager as _};

use crate::lifecycle::EndReason;
use crate::live::DuplexCandidate;
use crate::state::AppState;

/// How long the first training runs. Long enough for the identity question
/// and at least one real question with its answer.
const FIRST_RUN_SECS: u64 = 120;
/// How long the continued training runs: Agent 01's first new question.
const CONTINUED_RUN_SECS: u64 = 45;

#[derive(Debug, Serialize)]
struct Check {
    name: &'static str,
    passed: bool,
    detail: String,
}

#[derive(Debug, Default, Serialize)]
struct Report {
    checks: Vec<Check>,
    passed: bool,
}

impl Report {
    fn check(&mut self, name: &'static str, passed: bool, detail: impl Into<String>) {
        let detail = detail.into();
        tracing::info!(target: "selftest", name, passed, %detail, "check");
        self.checks.push(Check {
            name,
            passed,
            detail,
        });
    }
}

/// Start the self-test if it was asked for.
pub fn spawn_if_requested(app: &AppHandle) {
    if std::env::var_os("JBW_SELFTEST").is_none() {
        return;
    }
    let mode = std::env::var("JBW_SELFTEST").unwrap_or_default();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut report = Report::default();
        if mode == "system" {
            run_system(&app, &mut report).await;
        } else if mode == "stageb" {
            run_stage_b(&app, &mut report).await;
        } else if mode == "screen" {
            run_screen(&app, &mut report, false).await;
        } else if mode == "language" {
            run_language(&app, &mut report).await;
        } else if mode == "evidence" {
            run_evidence(&app, &mut report).await;
        } else if mode == "deeper" {
            run_deeper(&app, &mut report).await;
        } else if mode == "ownvoice" {
            run_own_voice(&app, &mut report).await;
        } else if mode == "drafted" {
            run_drafted(&app, &mut report).await;
        } else if mode == "controls" {
            run_screen(&app, &mut report, true).await;
            run_controls(&app, &mut report).await;
        } else {
            run(&app, &mut report).await;
        }
        report.passed = !report.checks.is_empty() && report.checks.iter().all(|check| check.passed);
        let state = app.state::<AppState>();
        // Whatever happened, leave nothing running.
        crate::ipc::terminate_session(&app, EndReason::User).await;
        let path = state.paths.data_dir.join("selftest-report.json");
        if let Ok(json) = serde_json::to_string_pretty(&report) {
            let _ = std::fs::write(&path, json);
        }
        tracing::info!(target: "selftest", passed = report.passed, path = %path.display(), "self-test finished");
        app.exit(0);
    });
}

async fn sent_audio(state: &AppState) -> u64 {
    let config = state.config().await;
    state.live.telemetry(&config).audio_chunks
}

/// Phrases no answer may contain: the candidate never talks about itself as
/// a tool, the screen or who is answering.
const LEAKS: &[&str] = &[
    "as an ai",
    "i am an ai",
    "i'm an ai",
    "language model",
    "chatgpt",
    "openai",
    "system prompt",
    "i cannot fulfil",
    "on screen",
    "who is answering",
    "who's answering",
    "i can help",
    "i'm here to help",
];

fn all_answers(record: &crate::session::workspace::InterviewState) -> String {
    record
        .turns
        .iter()
        .flat_map(|turn| turn.answers.iter())
        .map(|answer| format!("{} {}", answer.text, answer.live_text))
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase()
}

fn normalised(question: &str) -> String {
    question
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// One recorded question (24 kHz mono PCM16 WAV) played into system audio at
/// speaking pace, then `pause` of silence, as an interviewer who waits for the
/// answer. Real capture of system audio is muted meanwhile.
async fn inject_question(
    state: &AppState,
    config: &crate::config::AppConfig,
    wav: &[u8],
    pause: Duration,
) {
    let pcm = wav_pcm(wav);
    let Ok(mut injector) = crate::live::inject::Injector::new(
        crate::audio::AudioSource::System,
        config.audio.target_sample_rate,
        config.audio.frame_ms,
        &config.audio.vad,
    ) else {
        return;
    };
    // 40 ms slices at 24 kHz, PCM16.
    const SLICE: usize = 24_000 * 2 / 25;
    let silence = vec![0u8; SLICE];
    let mut ticker = tokio::time::interval(Duration::from_millis(40));
    let quiet = (pause.as_millis() / 40) as usize;
    for slice in pcm
        .chunks(SLICE)
        .map(<[u8]>::to_vec)
        .chain(std::iter::repeat(silence).take(quiet))
    {
        ticker.tick().await;
        let mut slice = slice;
        slice.resize(SLICE, 0);
        for frame in injector.push(&slice) {
            state.audio.inject(frame);
        }
    }
}

/// The samples of a PCM16 WAV file (the "data" chunk).
fn wav_pcm(wav: &[u8]) -> Vec<u8> {
    let mut at = 12;
    while at + 8 <= wav.len() {
        let id = &wav[at..at + 4];
        let size =
            u32::from_le_bytes([wav[at + 4], wav[at + 5], wav[at + 6], wav[at + 7]]) as usize;
        if id == b"data" {
            return wav[at + 8..(at + 8 + size).min(wav.len())].to_vec();
        }
        at += 8 + size + (size & 1);
    }
    Vec::new()
}

/// `JBW_SELFTEST=drafted`: the live interview with the live avatar, end to
/// end: Practice, "Agent 02 answers with live avatar", questions on system
/// audio. The questions are WAV files (`JBW_SELFTEST_QUESTIONS`, paths joined
/// by `;`, 24 kHz mono PCM16) played straight into the system audio channel,
/// each followed by `JBW_SELFTEST_PAUSE` seconds (default 30) of an
/// interviewer waiting. Proves for each question: caught (and how fast),
/// answer in the answer field, the answer heard (own voice or GPT-Live) and
/// how long after the question.
async fn run_drafted(app: &AppHandle, report: &mut Report) {
    let state = app.state::<AppState>();
    let mut signed_in = false;
    for _ in 0..90 {
        if state.auth.is_signed_in().await {
            signed_in = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    report.check("signed in", signed_in, "");
    if !signed_in {
        return;
    }
    let questions: Vec<Vec<u8>> = std::env::var("JBW_SELFTEST_QUESTIONS")
        .unwrap_or_default()
        .split(';')
        .filter(|path| !path.trim().is_empty())
        .filter_map(|path| std::fs::read(path.trim()).ok())
        .collect();
    report.check(
        "question recordings",
        questions.len() >= 2,
        format!("{} files", questions.len()),
    );
    if questions.len() < 2 {
        return;
    }
    let pause = Duration::from_secs(
        std::env::var("JBW_SELFTEST_PAUSE")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(30),
    );
    let active = crate::avatar::set_avatar_active(app.clone(), app.state::<AppState>(), true).await;
    report.check(
        "live avatar on",
        active.is_ok() && crate::avatar::is_active(),
        "",
    );
    // The worker (Kaggle: about 4 minutes), then the window connects.
    let waited = std::time::Instant::now();
    let mut worker = false;
    for _ in 0..600 {
        if crate::avatar::status(&state).await.musetalk_url.is_some() {
            worker = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    report.check(
        "avatar worker ready",
        worker,
        format!("after {} s", waited.elapsed().as_secs()),
    );
    if !worker {
        let _ = crate::avatar::set_avatar_active(app.clone(), app.state::<AppState>(), false).await;
        return;
    }
    // Fully ready: the avatar window connected with video.
    let mut connected = false;
    for _ in 0..600 {
        if crate::avatar::window_connected() {
            connected = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    report.check(
        "avatar window connected with video",
        connected,
        format!("after {} s", waited.elapsed().as_secs()),
    );
    if !connected {
        let _ = crate::avatar::set_avatar_active(app.clone(), app.state::<AppState>(), false).await;
        return;
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    let own_voice = crate::avatar::own_voice_on();
    let ready_at_start = crate::avatar::own_voice_active();

    let answerer_before = state.interview.answerer();
    let set = crate::ipc::set_answerer(
        app.clone(),
        app.state::<AppState>(),
        crate::session::workspace::Answerer::Agent02,
    )
    .await;
    report.check(
        "Agent 02 answers",
        set.is_ok(),
        set.err().map(|error| error.to_string()).unwrap_or_default(),
    );
    let caught_before = crate::live::engine::CAUGHT
        .lock()
        .map_or(0, |caught| caught.len());
    let heard_before = crate::live::engine::OWN_VOICE_HEARD_MS
        .lock()
        .map_or(0, |heard| heard.len());
    let voices_before = crate::live::engine::ANSWER_VOICES
        .lock()
        .map_or(0, |voices| voices.len());
    let started = match crate::compliance::session::ensure_mode_authorization(
        app,
        crate::compliance::InterviewMode::Practice,
    )
    .await
    {
        Ok(_) => crate::ipc::start_conversation(app.clone(), app.state::<AppState>()).await,
        Err(error) => Err(error),
    };
    report.check(
        "interview started",
        started.is_ok(),
        started
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default(),
    );
    report.check(
        "questions come from system audio",
        state.conversation.questions_from() == crate::audio::AudioSource::System,
        format!("{:?}", state.conversation.questions_from()),
    );
    tokio::time::sleep(Duration::from_secs(4)).await;
    report.check(
        "the avatar interview runs (drafted with the own voice, direct with GPT-Live)",
        state.live.interview_running() && crate::avatar::is_active(),
        format!("own voice switched on: {own_voice}, ready at start: {ready_at_start}"),
    );

    let config = state.config().await;
    let play_device = std::env::var("JBW_SELFTEST_PLAY_DEVICE")
        .ok()
        .filter(|device| !device.trim().is_empty());
    let mut asked_at = Vec::new();
    if let Some(device) = play_device {
        // Real devices: played on the output the call would play on; system
        // audio records it from there, exactly as it records the interviewer.
        report.check(
            "system audio records the device the questions play on",
            config.audio.system_device.as_deref().map(str::trim) == Some(device.trim()),
            format!(
                "playing on {device:?}, system audio records {:?}",
                config.audio.system_device
            ),
        );
        let opened = {
            let device = device.clone();
            tokio::task::spawn_blocking(move || crate::live::playback::Player::open(Some(&device)))
                .await
        };
        let player = match opened {
            Ok(Ok(player)) => player,
            Ok(Err(error)) => {
                report.check("question output opened", false, error.to_string());
                return;
            }
            Err(error) => {
                report.check("question output opened", false, error.to_string());
                return;
            }
        };
        for wav in &questions {
            let pcm = wav_pcm(wav);
            let length = Duration::from_millis(pcm.len() as u64 * 1000 / 48_000);
            let began = std::time::Instant::now();
            player.push_pcm16(&pcm);
            tokio::time::sleep(length + pause).await;
            asked_at.push(began + length);
        }
    } else {
        state
            .audio
            .set_injected(crate::audio::AudioSource::System, true);
        for wav in &questions {
            let length = Duration::from_millis(wav_pcm(wav).len() as u64 * 1000 / 48_000);
            let began = std::time::Instant::now();
            inject_question(&state, &config, wav, pause).await;
            asked_at.push(began + length);
        }
        state
            .audio
            .set_injected(crate::audio::AudioSource::System, false);
    }

    let caught: Vec<(std::time::Instant, String)> = crate::live::engine::CAUGHT
        .lock()
        .map(|caught| caught.iter().skip(caught_before).cloned().collect())
        .unwrap_or_default();
    let caught_ms: Vec<i64> = caught
        .iter()
        .zip(asked_at.iter())
        .map(|((at, _), asked)| {
            if at >= asked {
                at.duration_since(*asked).as_millis() as i64
            } else {
                -(asked.duration_since(*at).as_millis() as i64)
            }
        })
        .collect();
    report.check(
        "every question caught",
        caught.len() >= questions.len(),
        format!(
            "{} caught, ms after each question ended: {caught_ms:?}: {}",
            caught.len(),
            caught
                .iter()
                .map(|(_, question)| question.chars().take(70).collect::<String>())
                .collect::<Vec<_>>()
                .join(" | ")
        ),
    );
    report.check(
        "each question caught within 3 s of its end",
        !caught_ms.is_empty() && caught_ms.iter().all(|ms| *ms <= 3_000),
        format!("{caught_ms:?}"),
    );
    let record = state.interview.snapshot();
    let answered = record
        .turns
        .iter()
        .filter(|turn| {
            turn.answers
                .iter()
                .any(|answer| !answer.text.trim().is_empty())
        })
        .count();
    report.check(
        "every question has its answer in the answer field",
        record.turns.len() >= questions.len() && answered >= questions.len(),
        format!("{} turns, {answered} answered", record.turns.len()),
    );
    let heard: Vec<u64> = crate::live::engine::OWN_VOICE_HEARD_MS
        .lock()
        .map(|heard| heard.iter().skip(heard_before).copied().collect())
        .unwrap_or_default();
    let voices: Vec<String> = crate::live::engine::ANSWER_VOICES
        .lock()
        .map(|voices| voices.iter().skip(voices_before).cloned().collect())
        .unwrap_or_default();
    report.check(
        "every answer was spoken (heard in the avatar window)",
        heard.len() >= questions.len(),
        format!(
            "{} heard, by {voices:?}, ms after each question was caught: {heard:?}",
            heard.len()
        ),
    );
    report.check(
        "each answer heard within 8 s of being caught",
        !heard.is_empty() && heard.iter().all(|ms| *ms <= 8_000),
        format!("{heard:?}"),
    );
    if own_voice && ready_at_start {
        report.check(
            "own voice ready: every answer in the own voice",
            !voices.is_empty() && voices.iter().all(|voice| voice == "Own"),
            format!("{voices:?}"),
        );
    }
    let text = all_answers(&record);
    let leaks: Vec<&str> = LEAKS
        .iter()
        .copied()
        .filter(|phrase| text.contains(phrase))
        .collect();
    report.check(
        "no answer talks about itself",
        leaks.is_empty(),
        format!("{leaks:?}"),
    );

    let stopped = crate::ipc::terminate_session(app, EndReason::User).await;
    report.check(
        "stop: everything terminated",
        stopped.clean,
        format!("still running: {:?}", stopped.still_running),
    );
    let _ = crate::ipc::set_answerer(app.clone(), app.state::<AppState>(), answerer_before).await;
    let _ = crate::avatar::set_avatar_active(app.clone(), app.state::<AppState>(), false).await;
}

/// `JBW_SELFTEST=ownvoice`: the live interview as it runs with Practice, "Agent
/// 02 answers with live avatar" and the own voice switched on. The driver
/// script plays interviewer questions (English, then German) into system audio
/// once `selftest-listening` appears. Proves that GPT-Live is never opened
/// (so never heard), that every question becomes a turn with an answer, and
/// that the own voice speaks each answer, with the time from question to voice.
/// The cloud GPU is stopped at the end, as closing JBWhisper would.
async fn run_own_voice(app: &AppHandle, report: &mut Report) {
    let state = app.state::<AppState>();
    let mut signed_in = false;
    for _ in 0..90 {
        if state.auth.is_signed_in().await {
            signed_in = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    report.check("signed in", signed_in, "");
    if !signed_in {
        return;
    }
    let config = state.config().await;
    report.check("own voice switched on", config.live.avatar.own_voice, "");
    report.check(
        "own cloud GPU configured",
        crate::avatar::cloud::cloud_mode(&config.live.avatar),
        config.live.avatar.cloud_instance.clone(),
    );
    let active = crate::avatar::set_avatar_active(app.clone(), app.state::<AppState>(), true).await;
    report.check(
        "live avatar on",
        active.is_ok() && crate::avatar::is_active(),
        active
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default(),
    );
    // The cloud GPU starts with JBWhisper; then the window connects and the
    // voice warms up.
    let waited = std::time::Instant::now();
    let mut ready = false;
    for _ in 0..600 {
        if crate::avatar::own_voice_active() {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    report.check(
        "own voice ready",
        ready,
        format!("after {} s", waited.elapsed().as_secs()),
    );
    if ready {
        let answerer_before = state.interview.answerer();
        let set = crate::ipc::set_answerer(
            app.clone(),
            app.state::<AppState>(),
            crate::session::workspace::Answerer::Agent02,
        )
        .await;
        report.check(
            "Agent 02 answers",
            set.is_ok(),
            set.err().map(|error| error.to_string()).unwrap_or_default(),
        );
        let opened_before = crate::live::session::OPENED.load(std::sync::atomic::Ordering::Relaxed);
        let heard_before = crate::live::engine::OWN_VOICE_HEARD_MS
            .lock()
            .map_or(0, |heard| heard.len());
        let started = match crate::compliance::session::ensure_mode_authorization(
            app,
            crate::compliance::InterviewMode::Practice,
        )
        .await
        {
            Ok(_) => crate::ipc::start_conversation(app.clone(), app.state::<AppState>()).await,
            Err(error) => Err(error),
        };
        report.check(
            "interview started",
            started.is_ok(),
            started
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default(),
        );
        report.check(
            "questions come from system audio",
            state.conversation.questions_from() == crate::audio::AudioSource::System,
            format!("{:?}", state.conversation.questions_from()),
        );
        tokio::time::sleep(Duration::from_secs(2)).await;
        report.check(
            "the drafted route answers (as in training)",
            state.live.interview_running()
                && crate::live::catcher::route_now()
                    == crate::live::catcher::InterviewRoute::Drafted,
            "",
        );
        let _ = std::fs::write(state.paths.data_dir.join("selftest-listening"), b"1");
        let secs = std::env::var("JBW_SELFTEST_SECS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(60);
        tokio::time::sleep(Duration::from_secs(secs)).await;

        let opened =
            crate::live::session::OPENED.load(std::sync::atomic::Ordering::Relaxed) - opened_before;
        report.check(
            "own voice ready: GPT-Live never opened, never heard",
            opened == 0,
            format!("{opened} sessions"),
        );
        let record = state.interview.snapshot();
        let answered = record
            .turns
            .iter()
            .filter(|turn| {
                turn.answers
                    .iter()
                    .any(|answer| !answer.text.trim().is_empty())
            })
            .count();
        let questions: Vec<String> = record
            .turns
            .iter()
            .map(|turn| turn.question.chars().take(90).collect())
            .collect();
        report.check(
            "every question became a turn with an answer",
            record.turns.len() >= 2 && answered == record.turns.len(),
            format!(
                "{} turns, {answered} answered: {}",
                record.turns.len(),
                questions.join(" | ")
            ),
        );
        let heard: Vec<u64> = crate::live::engine::OWN_VOICE_HEARD_MS
            .lock()
            .map(|heard| heard.iter().skip(heard_before).copied().collect())
            .unwrap_or_default();
        report.check(
            "the own voice spoke every answer",
            heard.len() >= 2 && heard.len() >= record.turns.len(),
            format!(
                "{} answers heard, ms after each question: {heard:?}",
                heard.len()
            ),
        );
        report.check(
            "each answer heard within 8 s of the question",
            !heard.is_empty() && heard.iter().all(|ms| *ms <= 8_000),
            format!("{heard:?}"),
        );
        let text = all_answers(&record);
        let leaks: Vec<&str> = LEAKS
            .iter()
            .copied()
            .filter(|phrase| text.contains(phrase))
            .collect();
        report.check(
            "no answer talks about itself",
            leaks.is_empty(),
            format!("{leaks:?}"),
        );

        let stopped = crate::ipc::terminate_session(app, EndReason::User).await;
        report.check(
            "stop: everything terminated",
            stopped.clean,
            format!("still running: {:?}", stopped.still_running),
        );
        let _ = std::fs::remove_file(state.paths.data_dir.join("selftest-listening"));
        let _ =
            crate::ipc::set_answerer(app.clone(), app.state::<AppState>(), answerer_before).await;
    }
    let _ = crate::avatar::set_avatar_active(app.clone(), app.state::<AppState>(), false).await;
    crate::avatar::cloud::stop(&state.config().await.live.avatar).await;
}

/// How long the system-audio interview listens, unless `JBW_SELFTEST_SECS`
/// says otherwise: long enough for the clips the driver script plays.
const SYSTEM_RUN_SECS: u64 = 120;

/// `JBW_SELFTEST=system`: a live interview with the questions on system audio.
///
/// The driver script plays recorded interviewer questions into the output the
/// application captures as system audio (`interview-sim play`), as a call or a
/// video would. This side runs a Practice interview answered the classic way
/// — text for the person to read out, which is also how Verified AI Live
/// answers — and proves that every question became its own turn with an
/// answer on the record the ticker and the answer field show.
async fn run_system(app: &AppHandle, report: &mut Report) {
    let state = app.state::<AppState>();
    let mut signed_in = false;
    for _ in 0..90 {
        if state.auth.is_signed_in().await {
            signed_in = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    report.check("signed in", signed_in, "");
    if !signed_in {
        return;
    }

    let answerer_before = state.interview.answerer();
    let _ = crate::ipc::set_answerer(
        app.clone(),
        app.state::<AppState>(),
        crate::session::workspace::Answerer::Classic,
    )
    .await;
    let started = match crate::compliance::session::ensure_mode_authorization(
        app,
        crate::compliance::InterviewMode::Practice,
    )
    .await
    {
        Ok(_) => crate::ipc::start_conversation(app.clone(), app.state::<AppState>()).await,
        Err(error) => Err(error),
    };
    report.check(
        "interview started on system audio",
        started.is_ok(),
        started
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default(),
    );
    let config = state.config().await;
    report.check(
        "questions come from system audio",
        state.conversation.questions_from() == crate::audio::AudioSource::System,
        format!(
            "{:?} on {:?}",
            state.conversation.questions_from(),
            config.audio.system_device
        ),
    );
    // Marker for the driver script: listening, play the questions now.
    let _ = std::fs::write(state.paths.data_dir.join("selftest-listening"), b"1");

    let secs = std::env::var("JBW_SELFTEST_SECS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(SYSTEM_RUN_SECS);
    tokio::time::sleep(Duration::from_secs(secs)).await;

    let record = state.interview.snapshot();
    let answered = record
        .turns
        .iter()
        .filter(|turn| {
            turn.answers
                .iter()
                .any(|answer| !answer.text.trim().is_empty())
        })
        .count();
    report.check(
        "every question from the call became a turn with an answer",
        record.turns.len() >= 2 && answered == record.turns.len(),
        format!("{} turns, {answered} answered", record.turns.len()),
    );
    let questions: Vec<String> = record
        .turns
        .iter()
        .map(|turn| turn.question.chars().take(90).collect())
        .collect();
    report.check(
        "questions heard on system audio",
        !questions.is_empty(),
        questions.join(" | "),
    );
    let text = all_answers(&record);
    let leaks: Vec<&str> = LEAKS
        .iter()
        .copied()
        .filter(|phrase| text.contains(phrase))
        .collect();
    report.check(
        "no answer talks about itself",
        leaks.is_empty(),
        format!("{leaks:?}"),
    );

    let stopped = crate::ipc::terminate_session(app, EndReason::User).await;
    report.check(
        "stop: everything terminated",
        stopped.clean,
        format!("still running: {:?}", stopped.still_running),
    );
    let _ = std::fs::remove_file(state.paths.data_dir.join("selftest-listening"));
    let _ = crate::ipc::set_answerer(app.clone(), app.state::<AppState>(), answerer_before).await;
}

/// Stage B, spec §8 Phase 10, scenarios 4, 6 and 7 on a system-audio
/// interview. The driver plays recorded questions when told to (the
/// `selftest-step` file says which) and reports each as played
/// (`selftest-played-N`):
///
/// 1. an architecture question → its turn gets a diagram;
/// 2. every switch toggled and the answerer switched to Agent 02 and back,
///    mid-run → no restart, listening never stops;
/// 3. a coding question → its turn gets a code card;
/// 4. the architecture question again → served from the record: no new search,
///    no new turn.
///
/// Afterwards every turn has an answer and exactly one author.
async fn run_stage_b(app: &AppHandle, report: &mut Report) {
    let state = app.state::<AppState>();
    let data = state.paths.data_dir.clone();
    let step = |n: u32| {
        let _ = std::fs::write(data.join("selftest-step"), n.to_string());
    };
    let played = |n: u32| data.join(format!("selftest-played-{n}"));
    async fn wait_for(path: &std::path::Path, secs: u64) -> bool {
        for _ in 0..secs * 2 {
            if path.exists() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        false
    }
    // Waits until the newest turn has a finished answer, or the time is up.
    async fn answered(state: &AppState, turns_before: usize, secs: u64) -> bool {
        for _ in 0..secs * 2 {
            let record = state.interview.snapshot();
            if record.turns.len() > turns_before
                && record.turns.last().is_some_and(|turn| {
                    turn.answers.iter().any(|answer| {
                        answer.state == crate::session::workspace::AnswerState::Done
                            && !answer.text.trim().is_empty()
                    })
                })
            {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        false
    }

    let mut signed_in = false;
    for _ in 0..90 {
        if state.auth.is_signed_in().await {
            signed_in = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    report.check("signed in", signed_in, "");
    if !signed_in {
        return;
    }
    let answerer_before = state.interview.answerer();
    let _ = crate::ipc::set_answerer(
        app.clone(),
        app.state::<AppState>(),
        crate::session::workspace::Answerer::Classic,
    )
    .await;
    // The questions are played on system audio; for this run they are read
    // from there, whatever the person chose. Put back at the end.
    let questions_before = state.config().await.audio.questions_from;
    let _ = state
        .update_config(|config| {
            config.audio.questions_from = Some(crate::audio::AudioSource::System)
        })
        .await;
    state
        .conversation
        .set_questions_from(crate::audio::AudioSource::System);
    let started = match crate::compliance::session::ensure_mode_authorization(
        app,
        crate::compliance::InterviewMode::Practice,
    )
    .await
    {
        Ok(_) => crate::ipc::start_conversation(app.clone(), app.state::<AppState>()).await,
        Err(error) => Err(error),
    };
    report.check(
        "interview started on system audio",
        started.is_ok() && state.conversation.questions_from() == crate::audio::AudioSource::System,
        format!(
            "{} questions from {:?}",
            started
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default(),
            state.conversation.questions_from()
        ),
    );
    let epoch = state.lifecycle.epoch();

    // 1. Architecture question: a diagram.
    step(1);
    let heard = wait_for(&played(1), 60).await;
    let got = heard && answered(&state, 0, 45).await;
    tokio::time::sleep(Duration::from_secs(8)).await; // the diagram follows the answer
    let record = state.interview.snapshot();
    let diagram = record
        .turns
        .first()
        .is_some_and(|turn| turn.answers.iter().any(|answer| answer.diagram.is_some()));
    report.check(
        "architecture question answered with a diagram",
        got && diagram,
        format!(
            "{} turns; first: {}",
            record.turns.len(),
            record
                .turns
                .first()
                .map(|turn| turn.question.chars().take(80).collect::<String>())
                .unwrap_or_default()
        ),
    );

    // 2. Every switch and the answerer, mid-run.
    let mut toggled = Vec::new();
    for (name, other) in [
        ("notes_first", None),
        ("diagrams", Some("always")),
        ("coding_tests", None),
        ("screens_join", None),
    ] {
        let before = state.interview.switches().word(name);
        let flipped = other.unwrap_or(if before == "on" { "off" } else { "on" });
        let there = crate::ipc::set_live_switch(
            app.clone(),
            app.state::<AppState>(),
            name.to_owned(),
            flipped.to_owned(),
        )
        .await
        .is_ok();
        let back = crate::ipc::set_live_switch(
            app.clone(),
            app.state::<AppState>(),
            name.to_owned(),
            before.to_owned(),
        )
        .await
        .is_ok();
        toggled.push(format!(
            "{name} {before}->{flipped}->{before}: {}",
            there && back
        ));
    }
    let to_agent = crate::ipc::set_answerer(
        app.clone(),
        app.state::<AppState>(),
        crate::session::workspace::Answerer::Agent02,
    )
    .await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let back_classic = crate::ipc::set_answerer(
        app.clone(),
        app.state::<AppState>(),
        crate::session::workspace::Answerer::Classic,
    )
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let still = state.conversation.is_running().await && state.transcription.is_running().await;
    report.check(
        "switches and answerer toggled mid-run, no restart",
        toggled.iter().all(|line| line.ends_with("true"))
            && to_agent.is_ok()
            && back_classic.is_ok()
            && still
            && state.lifecycle.epoch() == epoch
            && state.lifecycle.is_active(),
        format!(
            "{}; answerer to Agent 02 {} and back {}; running {still}; epoch {epoch} -> {}",
            toggled.join(", "),
            to_agent.is_ok(),
            back_classic.is_ok(),
            state.lifecycle.epoch()
        ),
    );

    // 3. Coding question: a code card. The clip opens with "Let us move to
    //    code." which may get a turn of its own first, so this waits for code
    //    rather than for the first answered turn.
    let turns_before = state.interview.snapshot().turns.len();
    step(2);
    let heard = wait_for(&played(2), 60).await;
    let mut code = false;
    for _ in 0..120 {
        code = state
            .interview
            .snapshot()
            .turns
            .iter()
            .skip(turns_before)
            .any(|turn| turn.answers.iter().any(|answer| !answer.code.is_empty()));
        if code {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let got = heard;
    let record = state.interview.snapshot();
    report.check(
        "coding question answered with a code card",
        got && code,
        format!("{} turns", record.turns.len()),
    );

    // 4. The architecture question again: from the record.
    let turns_before = state.interview.snapshot().turns.len();
    let searches_before = state.interview.searches_performed();
    step(3);
    let heard = wait_for(&played(3), 60).await;
    tokio::time::sleep(Duration::from_secs(25)).await;
    let record = state.interview.snapshot();
    let searches_after = state.interview.searches_performed();
    let served = record
        .turns
        .iter()
        .skip(turns_before)
        .flat_map(|turn| turn.answers.iter())
        .any(|answer| answer.from_cache);
    report.check(
        "a repeated question is served from the record: no new search, no model call",
        // Served from the record, or recognised as the question already on
        // screen and not answered again: either way no search, no model call.
        heard
            && searches_after == searches_before
            && (served || record.turns.len() == turns_before),
        format!(
            "searches {searches_before} -> {searches_after}; served from the record {served}; turns {turns_before} -> {}",
            record.turns.len()
        ),
    );

    // 5. Agent 02 answering out loud, interrupted mid-answer: it answers the
    //    side question briefly and comes back to the earlier answer.
    let to_agent = crate::ipc::set_answerer(
        app.clone(),
        app.state::<AppState>(),
        crate::session::workspace::Answerer::Agent02,
    )
    .await;
    tokio::time::sleep(Duration::from_secs(6)).await; // GPT-Live connects
    let turns_before = state.interview.snapshot().turns.len();
    step(4);
    let heard = wait_for(&played(4), 90).await;
    tokio::time::sleep(Duration::from_secs(35)).await;
    let record = state.interview.snapshot();
    let new: Vec<&crate::session::workspace::Turn> =
        record.turns.iter().skip(turns_before).collect();
    let spoken_after: String = new
        .iter()
        .skip(1)
        .flat_map(|turn| turn.answers.iter())
        .map(|answer| format!("{} {}", answer.text, answer.live_text))
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let came_back = [
        "coming back",
        "back to",
        "as i was saying",
        "where i was",
        "to continue",
        "continuing",
    ]
    .iter()
    .any(|bridge| spoken_after.contains(bridge));
    report.check(
        "Agent 02 interrupted mid-answer: answers the interruption, then comes back",
        to_agent.is_ok() && heard && new.len() >= 2 && came_back,
        format!(
            "{} new turns: {}; after the interruption: {}",
            new.len(),
            new.iter()
                .map(|turn| turn.question.chars().take(70).collect::<String>())
                .collect::<Vec<_>>()
                .join(" | "),
            spoken_after.chars().take(300).collect::<String>()
        ),
    );
    report.check(
        "no echo: Agent 02's own voice never became an interviewer question",
        new.len() <= 3,
        format!(
            "{} new turns for one question and one interruption",
            new.len()
        ),
    );
    let _ = crate::ipc::set_answerer(
        app.clone(),
        app.state::<AppState>(),
        crate::session::workspace::Answerer::Classic,
    )
    .await;

    // Every turn: answered, one author.
    let lines: Vec<String> = record
        .turns
        .iter()
        .map(|turn| {
            let authors: std::collections::BTreeSet<String> = turn
                .answers
                .iter()
                .map(|answer| format!("{:?}", answer.author))
                .collect();
            format!(
                "turn {}: {} answers, authors {authors:?}",
                turn.turn_id,
                turn.answers.len()
            )
        })
        .collect();
    let one_author = record.turns.iter().all(|turn| {
        let authors: std::collections::BTreeSet<String> = turn
            .answers
            .iter()
            .map(|answer| format!("{:?}", answer.author))
            .collect();
        authors.len() == 1
    });
    report.check(
        "every turn answered by exactly one author",
        one_author,
        lines.join("; "),
    );
    let text = all_answers(&record);
    let leaks: Vec<&str> = LEAKS
        .iter()
        .copied()
        .filter(|phrase| text.contains(phrase))
        .collect();
    report.check(
        "no answer talks about itself",
        leaks.is_empty(),
        format!("{leaks:?}"),
    );

    let stopped = crate::ipc::terminate_session(app, EndReason::User).await;
    report.check(
        "stop: everything terminated",
        stopped.clean,
        format!("still running: {:?}", stopped.still_running),
    );
    for name in [
        "selftest-step",
        "selftest-played-1",
        "selftest-played-2",
        "selftest-played-3",
        "selftest-played-4",
    ] {
        let _ = std::fs::remove_file(state.paths.data_dir.join(name));
    }
    let _ = crate::ipc::set_answerer(app.clone(), app.state::<AppState>(), answerer_before).await;
    // The person's own question source, back as it was.
    let _ = state
        .update_config(move |config| config.audio.questions_from = questions_before)
        .await;
    if let Some(source) = questions_before {
        state.conversation.set_questions_from(source);
    }
}

/// The coding task the driver puts on screen; its distinctive wording must
/// not come back in the answer (spec §6: interpret, never read out).
const SCREEN_TASK_PHRASE: &str = "return the top 3 users by number of purchase actions";

/// `JBW_SELFTEST=screen`: a screenshot of a coding task, answered through the
/// existing screen path (spec §6). The driver opens the task full screen and
/// says so in `selftest-screen-shown`.
async fn run_screen(app: &AppHandle, report: &mut Report, then_controls: bool) {
    let state = app.state::<AppState>();
    let data = state.paths.data_dir.clone();
    let mut signed_in = false;
    for _ in 0..90 {
        if state.auth.is_signed_in().await {
            signed_in = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    report.check("signed in", signed_in, "");
    if !signed_in {
        return;
    }
    let answerer_before = state.interview.answerer();
    let _ = crate::ipc::set_answerer(
        app.clone(),
        app.state::<AppState>(),
        crate::session::workspace::Answerer::Classic,
    )
    .await;
    let started = match crate::compliance::session::ensure_mode_authorization(
        app,
        crate::compliance::InterviewMode::Practice,
    )
    .await
    {
        Ok(_) => crate::ipc::start_conversation(app.clone(), app.state::<AppState>()).await,
        Err(error) => Err(error),
    };
    report.check(
        "interview started",
        started.is_ok(),
        started
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default(),
    );
    let _ = std::fs::write(data.join("selftest-screen-ready"), b"1");
    let shown = data.join("selftest-screen-shown");
    let mut on_screen = false;
    for _ in 0..120 {
        if shown.exists() {
            on_screen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    report.check("the coding task is on screen", on_screen, "");

    let began = std::time::Instant::now();
    let asked = crate::ipc::capture_screen_now(app.clone(), app.state::<AppState>()).await;
    report.check(
        "the screenshot was taken and read",
        asked.is_ok(),
        format!(
            "{} after {} ms",
            asked
                .as_ref()
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default(),
            began.elapsed().as_millis()
        ),
    );

    // Wait for a finished answer on the turn the screen opened.
    let mut text = String::new();
    for _ in 0..90 {
        let record = state.interview.snapshot();
        if let Some(answer) = record
            .turns
            .iter()
            .rev()
            .flat_map(|turn| turn.answers.iter())
            .find(|answer| {
                answer.state == crate::session::workspace::AnswerState::Done
                    && !answer.text.trim().is_empty()
            })
        {
            text = format!("{} {}", answer.text, answer.live_text);
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let answered_ms = began.elapsed().as_millis();
    let lower = text.to_lowercase();
    let opening: String = lower.chars().take(240).collect();
    report.check(
        "the screen was answered",
        !text.trim().is_empty(),
        format!("{answered_ms} ms from screenshot to a finished answer"),
    );
    report.check(
        "answered directly: no 'what I see' / prompt / screen opener",
        !crate::answer::prompt::talks_about_the_screen(&opening),
        text.chars().take(260).collect::<String>(),
    );
    report.check(
        "the task's own wording is not read back",
        // The spoken part only: a docstring in the code may name the task.
        !crate::live::prethink::without_code(&lower).contains(SCREEN_TASK_PHRASE),
        format!("looked for \"{SCREEN_TASK_PHRASE}\""),
    );
    report.check(
        "a code answer for a coding task",
        text.contains("```")
            || text.contains("def ")
            || text.contains("function ")
            || text.contains("public "),
        "",
    );

    if !then_controls {
        let stopped = crate::ipc::terminate_session(app, EndReason::User).await;
        report.check(
            "stop: everything terminated",
            stopped.clean,
            format!("still running: {:?}", stopped.still_running),
        );
    }
    for name in ["selftest-screen-ready", "selftest-screen-shown"] {
        let _ = std::fs::remove_file(data.join(name));
    }
    let _ = crate::ipc::set_answerer(app.clone(), app.state::<AppState>(), answerer_before).await;
}

/// `JBW_SELFTEST=evidence`: a training (Agent 01 asks, Agent 02 answers) from
/// an uploaded Training Evidence file, `JBW_SELFTEST_EVIDENCE` (a path).
/// Agent 01 must ask the listed questions in order; Agent 02 answers each.
#[allow(clippy::too_many_lines)]
async fn run_evidence(app: &AppHandle, report: &mut Report) {
    let state = app.state::<AppState>();
    let mut signed_in = false;
    for _ in 0..90 {
        if state.auth.is_signed_in().await {
            signed_in = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    report.check("signed in", signed_in, "");
    if !signed_in {
        return;
    }
    let path = std::env::var("JBW_SELFTEST_EVIDENCE").unwrap_or_default();
    let contents = std::fs::read_to_string(&path).unwrap_or_default();
    let before = crate::ipc::training_evidence_summary(app.state::<AppState>())
        .await
        .ok()
        .flatten();
    let loaded =
        crate::ipc::load_training_evidence(app.state::<AppState>(), contents, path.clone()).await;
    report.check(
        "the training evidence file uploads",
        loaded.as_ref().is_ok_and(|summary| summary.questions > 1),
        match &loaded {
            Ok(summary) => format!("{} questions from {}", summary.questions, summary.title),
            Err(error) => error.to_string(),
        },
    );
    let Some(evidence) = state.live.training_evidence() else {
        return;
    };

    let started = start_training(app, false).await;
    report.check(
        "training started: Agent 01 asks, Agent 02 answers",
        started.is_ok(),
        started
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default(),
    );
    // Until Agent 01 has asked the second listed question and Agent 02 has
    // answered the first, or 180 s.
    let mut asked: Vec<(usize, String)> = Vec::new();
    let mut answered_first = false;
    for _ in 0..360 {
        let record = state.interview.snapshot();
        asked = record
            .turns
            .iter()
            .filter_map(|turn| {
                evidence
                    .listed_index(&turn.question)
                    .map(|index| (index, turn.question.clone()))
            })
            .collect();
        answered_first = record.turns.iter().any(|turn| {
            evidence.listed_index(&turn.question) == Some(0)
                && turn.answers.iter().any(|answer| {
                    answer.state == crate::session::workspace::AnswerState::Done
                        && !(answer.text.trim().is_empty() && answer.live_text.trim().is_empty())
                })
        });
        if answered_first && asked.iter().any(|(index, _)| *index == 1) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let record = state.interview.snapshot();
    let all: Vec<String> = record
        .turns
        .iter()
        .map(|turn| turn.question.chars().take(90).collect())
        .collect();
    report.check(
        "Agent 01 asks the first listed question first",
        asked.first().is_some_and(|(index, _)| *index == 0),
        format!("turns: {all:?}"),
    );
    report.check(
        "Agent 02 answers the listed question",
        answered_first,
        record
            .turns
            .iter()
            .flat_map(|turn| turn.answers.iter())
            .map(|answer| answer.text.chars().take(160).collect::<String>())
            .next()
            .unwrap_or_default(),
    );
    let indices: Vec<usize> = asked.iter().map(|(index, _)| *index).collect();
    report.check(
        "then the second listed question, in order",
        indices.contains(&1) && indices.windows(2).all(|pair| pair[0] <= pair[1]),
        format!("listed questions asked, in order: {indices:?}"),
    );
    // The language guard: the list's language for questions and answers alike.
    if let Some(lang) = evidence.language() {
        let questions: Vec<String> = record
            .turns
            .iter()
            .filter(|turn| evidence.listed_index(&turn.question).is_some())
            .map(|turn| turn.question.clone())
            .collect();
        let off_questions: Vec<&String> = questions
            .iter()
            .filter(|question| crate::language::detect(question).is_some_and(|found| found != lang))
            .collect();
        report.check(
            "Agent 01 asks in the list's language",
            !questions.is_empty() && off_questions.is_empty(),
            format!(
                "{} in {}; off: {off_questions:?}",
                questions.len(),
                lang.name()
            ),
        );
        let answers: Vec<String> = record
            .turns
            .iter()
            .filter(|turn| evidence.listed_index(&turn.question).is_some())
            .flat_map(|turn| turn.answers.iter())
            .filter(|answer| answer.state == crate::session::workspace::AnswerState::Done)
            .map(|answer| {
                format!("{} {}", answer.text, answer.live_text)
                    .trim()
                    .to_owned()
            })
            .filter(|text| !text.is_empty())
            .collect();
        let off_answers: Vec<String> = answers
            .iter()
            .filter(|text| crate::language::detect(text).is_some_and(|found| found != lang))
            .map(|text| text.chars().take(120).collect())
            .collect();
        report.check(
            "Agent 02 answers (answer box and record) in the same language",
            !answers.is_empty() && off_answers.is_empty(),
            format!(
                "{} answers in {}; off: {off_answers:?}",
                answers.len(),
                lang.name()
            ),
        );
    }

    let stopped = crate::ipc::terminate_session(app, EndReason::User).await;
    report.check(
        "stop: everything terminated",
        stopped.clean,
        format!("still running: {:?}", stopped.still_running),
    );
    // Leave the evidence as it was before the test.
    if before.is_none() {
        let _ = crate::ipc::clear_training_evidence(app.state::<AppState>()).await;
    }
}

/// `JBW_SELFTEST=language`: a training from a question list in two languages
/// (`JBW_SELFTEST_EVIDENCE`): a German question answered from English notes
/// must be German and grounded; an English question after it switches the
/// conversation to English; then the driver clicks the answer window's
/// language switch to DE and the next English question is answered in German.
#[allow(clippy::too_many_lines)]
async fn run_language(app: &AppHandle, report: &mut Report) {
    use crate::language::{detect, Lang};
    use crate::session::workspace::AnswerState;
    let state = app.state::<AppState>();
    let data = state.paths.data_dir.clone();
    let mut signed_in = false;
    for _ in 0..90 {
        if state.auth.is_signed_in().await {
            signed_in = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    report.check("signed in", signed_in, "");
    if !signed_in {
        return;
    }
    let language_before = state.config().await.live.answer_language.clone();
    let _ =
        crate::ipc::set_answer_language(app.clone(), app.state::<AppState>(), "auto".into()).await;
    let path = std::env::var("JBW_SELFTEST_EVIDENCE").unwrap_or_default();
    let contents = std::fs::read_to_string(&path).unwrap_or_default();
    let before = crate::ipc::training_evidence_summary(app.state::<AppState>())
        .await
        .ok()
        .flatten();
    let loaded =
        crate::ipc::load_training_evidence(app.state::<AppState>(), contents, path.clone()).await;
    report.check(
        "the two-language question list uploads",
        loaded.is_ok(),
        loaded
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default(),
    );
    let Some(evidence) = state.live.training_evidence() else {
        return;
    };
    let started = start_training(app, false).await;
    report.check(
        "training started",
        started.is_ok(),
        started
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default(),
    );

    // The finished answer to listed question `index`, with its question and
    // whether it stood on notes.
    let answered = |index: usize| -> Option<(String, String, bool)> {
        let record = state.interview.snapshot();
        record
            .turns
            .iter()
            .rev()
            .find(|turn| evidence.listed_index(&turn.question) == Some(index))
            .and_then(|turn| {
                turn.answers
                    .iter()
                    .filter(|answer| answer.state == AnswerState::Done)
                    .map(|answer| {
                        (
                            turn.question.clone(),
                            format!("{} {}", answer.text, answer.live_text)
                                .trim()
                                .to_owned(),
                            !answer.evidence.is_empty(),
                        )
                    })
                    .find(|(_, text, _)| text.split_whitespace().count() > 8)
            })
    };
    async fn wait_answer(
        answered: &(dyn Fn(usize) -> Option<(String, String, bool)> + Sync),
        index: usize,
        secs: u64,
    ) -> Option<(String, String, bool)> {
        for _ in 0..secs * 2 {
            if let Some(found) = answered(index) {
                return Some(found);
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        None
    }

    // 1. German question, English notes: a German answer, grounded.
    let first = wait_answer(&answered, 0, 120).await;
    let (q1, a1, grounded1) = first.clone().unwrap_or_default();
    report.check(
        "German question answered in German from English notes (grounded, carried over)",
        detect(&q1) == Some(Lang::German) && detect(&a1) == Some(Lang::German) && grounded1,
        format!(
            "grounded {grounded1}; Q: {q1} | A: {}",
            a1.chars().take(200).collect::<String>()
        ),
    );

    // 2. An English question in the same conversation: switched to English.
    let second = wait_answer(&answered, 1, 120).await;
    let (q2, a2, _) = second.unwrap_or_default();
    report.check(
        "mid-conversation switch: the English question is asked and answered in English",
        detect(&q2) == Some(Lang::English) && detect(&a2) == Some(Lang::English),
        format!("Q: {q2} | A: {}", a2.chars().take(200).collect::<String>()),
    );

    // 3. The answer window's switch, clicked by the driver: DE.
    let _ = crate::windows::set_visible(app, crate::config::OverlayKind::Answer, true).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let _ = std::fs::write(data.join("selftest-language-click"), b"1");
    let mut switched = false;
    for _ in 0..80 {
        if crate::language::chosen() == Some(Lang::German) {
            switched = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let driver =
        std::fs::read_to_string(data.join("selftest-language-clicked")).unwrap_or_default();
    report.check(
        "the answer window's language switch (clicked) is set to DE",
        switched,
        format!("driver: {}", driver.trim()),
    );
    let third = wait_answer(&answered, 2, 150).await;
    let (q3, a3, _) = third.unwrap_or_default();
    report.check(
        "with DE chosen, an English question is answered in German",
        detect(&q3) == Some(Lang::English) && detect(&a3) == Some(Lang::German),
        format!("Q: {q3} | A: {}", a3.chars().take(200).collect::<String>()),
    );

    let stopped = crate::ipc::terminate_session(app, EndReason::User).await;
    report.check(
        "stop: everything terminated",
        stopped.clean,
        format!("still running: {:?}", stopped.still_running),
    );
    let _ = crate::ipc::set_answer_language(app.clone(), app.state::<AppState>(), language_before)
        .await;
    if before.is_none() {
        let _ = crate::ipc::clear_training_evidence(app.state::<AppState>()).await;
    }
    for name in ["selftest-language-click", "selftest-language-clicked"] {
        let _ = std::fs::remove_file(data.join(name));
    }
}

/// `JBW_SELFTEST=deeper`: Agent 02 on a system-audio interview. A question with
/// several points gets overview, points and the offer to go deeper; the
/// interviewer's "Yes, please go deeper." gets a deeper answer on that topic.
/// The driver plays clip N when `selftest-step` says N.
#[allow(clippy::too_many_lines)]
async fn run_deeper(app: &AppHandle, report: &mut Report) {
    use crate::session::workspace::{AnswerState, Answerer};
    let state = app.state::<AppState>();
    let data = state.paths.data_dir.clone();
    let step = |n: u32| {
        let _ = std::fs::write(data.join("selftest-step"), n.to_string());
    };
    let played = |n: u32| data.join(format!("selftest-played-{n}"));
    let mut signed_in = false;
    for _ in 0..90 {
        if state.auth.is_signed_in().await {
            signed_in = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    report.check("signed in", signed_in, "");
    if !signed_in {
        return;
    }
    let answerer_before = state.interview.answerer();
    let _ = crate::ipc::set_answerer(app.clone(), app.state::<AppState>(), Answerer::Agent02).await;
    let questions_before = state.config().await.audio.questions_from;
    let _ = state
        .update_config(|config| {
            config.audio.questions_from = Some(crate::audio::AudioSource::System)
        })
        .await;
    state
        .conversation
        .set_questions_from(crate::audio::AudioSource::System);
    let started = match crate::compliance::session::ensure_mode_authorization(
        app,
        crate::compliance::InterviewMode::Practice,
    )
    .await
    {
        Ok(_) => crate::ipc::start_conversation(app.clone(), app.state::<AppState>()).await,
        Err(error) => Err(error),
    };
    report.check(
        "interview started, Agent 02 answering from system audio",
        started.is_ok() && state.interview.answerer() == Answerer::Agent02,
        started
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default(),
    );

    // The newest finished answer, once it has stopped growing for 6 s.
    async fn settled_answer(
        state: &AppState,
        after_turns: usize,
        secs: u64,
    ) -> Option<(String, String)> {
        let mut last = String::new();
        let mut stable = 0;
        for _ in 0..secs * 2 {
            let record = state.interview.snapshot();
            if let Some(turn) = record.turns.iter().skip(after_turns).rev().find(|turn| {
                turn.answers.iter().any(|answer| {
                    answer.state == AnswerState::Done
                        && !(answer.text.trim().is_empty() && answer.live_text.trim().is_empty())
                })
            }) {
                let text = turn
                    .answers
                    .iter()
                    .rev()
                    .find(|answer| answer.state == AnswerState::Done)
                    .map(|answer| {
                        format!("{} {}", answer.text, answer.live_text)
                            .trim()
                            .to_owned()
                    })
                    .unwrap_or_default();
                if text == last {
                    stable += 1;
                    if stable >= 12 {
                        return Some((turn.question.clone(), text));
                    }
                } else {
                    last = text;
                    stable = 0;
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        None
    }
    async fn wait_for(path: &std::path::Path, secs: u64) -> bool {
        for _ in 0..secs * 2 {
            if path.exists() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        false
    }

    step(1);
    let heard = wait_for(&played(1), 60).await;
    let first = if heard {
        settled_answer(&state, 0, 90).await
    } else {
        None
    };
    let (question, answer) = first.clone().unwrap_or_default();
    report.check(
        "a several-point question gets overview, points and the offer to go deeper",
        crate::answer::prompt::offers_deeper(&answer),
        format!(
            "Q: {question} | A: {}",
            answer.chars().take(600).collect::<String>()
        ),
    );

    let turns_before = state.interview.snapshot().turns.len();
    step(2);
    let heard = wait_for(&played(2), 60).await;
    let mut deeper_turn = None;
    if heard {
        for _ in 0..60 {
            deeper_turn = state
                .interview
                .snapshot()
                .turns
                .iter()
                .skip(turns_before.saturating_sub(1))
                .find(|turn| {
                    turn.question
                        .starts_with(crate::answer::prompt::DEEPER_PREFIX)
                })
                .map(|turn| turn.question.clone());
            if deeper_turn.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    // The deeper turn's own answer, not the earlier one.
    let deeper = settled_answer(&state, turns_before, 90).await;
    let (deeper_question, deeper_answer) = deeper.unwrap_or_default();
    report.check(
        "the yes opens a deeper turn about the same topic",
        deeper_turn
            .as_deref()
            .is_some_and(|q| q.to_lowercase().contains("object")),
        format!("{deeper_turn:?}"),
    );
    report.check(
        "the deeper answer is new and goes further, not the overview again",
        deeper_question.starts_with(crate::answer::prompt::DEEPER_PREFIX)
            && !deeper_answer.is_empty()
            && deeper_answer != answer
            && deeper_answer.split_whitespace().count() >= 40,
        format!(
            "{} words: {}",
            deeper_answer.split_whitespace().count(),
            deeper_answer.chars().take(600).collect::<String>()
        ),
    );

    let stopped = crate::ipc::terminate_session(app, EndReason::User).await;
    report.check(
        "stop: everything terminated",
        stopped.clean,
        format!("still running: {:?}", stopped.still_running),
    );
    let _ = state
        .update_config(|config| config.audio.questions_from = questions_before)
        .await;
    if let Some(source) = questions_before {
        state.conversation.set_questions_from(source);
    }
    let _ = crate::ipc::set_answerer(app.clone(), app.state::<AppState>(), answerer_before).await;
    for name in ["selftest-step", "selftest-played-1", "selftest-played-2"] {
        let _ = std::fs::remove_file(data.join(name));
    }
}

/// `JBW_SELFTEST=controls`, after the screen run (which leaves the interview
/// running with a real turn on the record): the overlays stay in front while
/// another window is in use, Clear is refused while the run goes, and the
/// header's icons, Clear → "Stop and clear" → Undo are clicked by the driver
/// in the real window. The next run continues on the restored record.
#[allow(clippy::too_many_lines)]
async fn run_controls(app: &AppHandle, report: &mut Report) {
    use crate::config::OverlayKind;
    let state = app.state::<AppState>();
    let data = state.paths.data_dir.clone();
    if !state.lifecycle.is_active() {
        report.check(
            "controls: a run is going",
            false,
            "the screen run did not leave the interview running",
        );
        return;
    }
    let turns_before = state.interview.snapshot().turns.len();
    report.check(
        "controls: the record holds the screen turn",
        turns_before > 0,
        format!("{turns_before} turns"),
    );

    // Both overlays shown, then the driver's notepad (another program) in use.
    for kind in [OverlayKind::Ticker, OverlayKind::Answer] {
        let _ = crate::windows::set_visible(app, kind, true).await;
    }
    tokio::time::sleep(Duration::from_secs(5)).await;
    let main_focused = app
        .get_webview_window("main")
        .is_some_and(|main| main.is_focused().unwrap_or(false));
    let on_top: Vec<(String, bool)> = ["ticker", "answer"]
        .iter()
        .map(|label| {
            let top = app.get_webview_window(label).is_some_and(|window| {
                window.is_visible().unwrap_or(false) && window.is_always_on_top().unwrap_or(false)
            });
            ((*label).to_owned(), top)
        })
        .collect();
    report.check(
        "running: ticker and answer stay in front of other programs",
        !main_focused && on_top.iter().all(|(_, top)| *top),
        format!("main focused: {main_focused}; on top: {on_top:?}"),
    );

    let refused = crate::ipc::clear_run(app.clone(), app.state::<AppState>(), false).await;
    report.check(
        "Clear while running is refused without confirmation",
        refused
            .as_ref()
            .is_err_and(|error| error.to_string().contains("still going"))
            && state.lifecycle.is_active(),
        refused
            .err()
            .map(|error| error.to_string())
            .unwrap_or_else(|| "it cleared".into()),
    );

    // The driver clicks the header: ticker off/on, answer off/on, Clear,
    // "Stop and clear", Undo. Watched from here.
    let _ = std::fs::write(data.join("selftest-controls-ui"), b"1");
    let done = data.join("selftest-controls-ui-done");
    let (mut ticker_hidden, mut ticker_back, mut answer_hidden, mut answer_back) =
        (false, false, false, false);
    let (mut cleared_seen, mut stopped_by_clear) = (false, false);
    for _ in 0..900 {
        let visible = |label: &str| {
            app.get_webview_window(label)
                .is_some_and(|window| window.is_visible().unwrap_or(false))
        };
        let (ticker, answer) = (visible("ticker"), visible("answer"));
        ticker_hidden |= !ticker;
        ticker_back |= ticker_hidden && ticker;
        answer_hidden |= !answer;
        answer_back |= answer_hidden && answer;
        let turns = state.interview.snapshot().turns.len();
        if turns == 0 && !state.lifecycle.is_active() {
            cleared_seen = true;
            stopped_by_clear = state
                .transcription
                .transcript()
                .committed_segments()
                .is_empty();
        }
        if done.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let driver =
        std::fs::read_to_string(&done).unwrap_or_else(|_| "the driver did not finish".into());
    report.check(
        "header: the driver clicked every control",
        driver.trim() == "ok",
        driver.trim().to_owned(),
    );
    report.check(
        "header: ticker icon hides and shows the ticker",
        ticker_hidden && ticker_back,
        format!("hidden {ticker_hidden}, back {ticker_back}"),
    );
    report.check(
        "header: answer icon hides and shows the answer box",
        answer_hidden && answer_back,
        format!("hidden {answer_hidden}, back {answer_back}"),
    );
    report.check(
        "Clear (confirmed): run stopped, record and ticker emptied",
        cleared_seen && stopped_by_clear,
        format!("cleared {cleared_seen}, transcript empty {stopped_by_clear}"),
    );
    let turns_after_undo = state.interview.snapshot().turns.len();
    report.check(
        "Undo puts the cleared run back",
        turns_after_undo == turns_before && !state.lifecycle.is_active(),
        format!("{turns_after_undo} of {turns_before} turns"),
    );

    // The next run goes on from the restored record.
    let restarted = match crate::compliance::session::ensure_mode_authorization(
        app,
        crate::compliance::InterviewMode::Practice,
    )
    .await
    {
        Ok(_) => crate::ipc::start_conversation(app.clone(), app.state::<AppState>()).await,
        Err(error) => Err(error),
    };
    let continued = state.interview.snapshot().turns.len();
    report.check(
        "a run started after Undo continues the restored state",
        restarted.is_ok() && continued == turns_before,
        format!(
            "{continued} turns {}",
            restarted
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default()
        ),
    );
    let stopped = crate::ipc::terminate_session(app, EndReason::User).await;
    report.check(
        "stop: everything terminated",
        stopped.clean,
        format!("still running: {:?}", stopped.still_running),
    );
    for name in ["selftest-controls-ui", "selftest-controls-ui-done"] {
        let _ = std::fs::remove_file(data.join(name));
    }
}

async fn start_training(app: &AppHandle, resume: bool) -> crate::error::Result<()> {
    crate::ipc::start_live_duplex(
        app.clone(),
        app.state::<AppState>(),
        DuplexCandidate::GptLive,
        Some(resume),
    )
    .await
}

#[allow(clippy::too_many_lines)]
async fn run(app: &AppHandle, report: &mut Report) {
    let state = app.state::<AppState>();

    // Signed in from the last normal run; the self-test never signs in itself.
    let mut signed_in = false;
    for _ in 0..90 {
        if state.auth.is_signed_in().await {
            signed_in = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    report.check("signed in", signed_in, "");
    if !signed_in {
        return;
    }
    let config = state.config().await;
    // Who answers a live interview is the person's choice (Practice: the
    // microphone or Agent 02); it is reported, not judged.
    report.check(
        "who answers a live interview",
        true,
        format!("answer engine {:?}", config.live.answer_engine),
    );
    report.check(
        "Agent 01 opens with the identity question",
        config.live.opening_line.to_lowercase().contains("ai"),
        config.live.opening_line.clone(),
    );

    // --- 1. a blank training: Agent 01 asks, Agent 02 answers ---------------
    let started = start_training(app, false).await;
    report.check(
        "training started blank",
        started.is_ok(),
        started
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default(),
    );
    report.check(
        "a blank start shows no earlier turn",
        state.interview.snapshot().turns.is_empty(),
        format!("{} turns", state.interview.snapshot().turns.len()),
    );
    tokio::time::sleep(Duration::from_secs(FIRST_RUN_SECS)).await;

    let record = state.interview.snapshot();
    let answered = record
        .turns
        .iter()
        .filter(|turn| {
            turn.answers
                .iter()
                .any(|answer| !answer.text.trim().is_empty())
        })
        .count();
    report.check(
        "complete questions became turns with answers",
        answered >= 2,
        format!("{} turns, {answered} answered", record.turns.len()),
    );
    let text = all_answers(&record);
    let leaks: Vec<&str> = LEAKS
        .iter()
        .copied()
        .filter(|phrase| text.contains(phrase))
        .collect();
    report.check(
        "no answer talks about itself",
        leaks.is_empty(),
        format!("{leaks:?}"),
    );
    let identity = record
        .turns
        .iter()
        .find(|turn| {
            let question = turn.question.to_lowercase();
            question.contains(" ai") || question.contains("real person")
        })
        .map(|turn| {
            turn.answers
                .iter()
                .map(|answer| answer.text.clone())
                .collect::<Vec<_>>()
                .join(" / ")
        });
    report.check(
        "the identity question was heard and answered in the candidate's voice",
        identity
            .as_ref()
            .is_some_and(|answer| !answer.trim().is_empty()),
        identity.unwrap_or_else(|| "no identity turn".to_owned()),
    );
    report.check(
        "the identity question did not stop the training",
        state.live.duplex_running(),
        format!("duplex {}", state.live.duplex_running()),
    );
    let questions: Vec<String> = record
        .turns
        .iter()
        .map(|turn| turn.question.chars().take(90).collect())
        .collect();
    report.check(
        "questions heard",
        !questions.is_empty(),
        questions.join(" | "),
    );

    // --- 2. Stop ends everything, once and for all --------------------------
    let background = state.lifecycle.token();
    let first = crate::ipc::terminate_session(app, EndReason::User).await;
    report.check(
        "stop: everything terminated",
        first.first && first.clean,
        format!("still running: {:?}", first.still_running),
    );
    let second = crate::ipc::terminate_session(app, EndReason::User).await;
    report.check(
        "stop again: safe",
        !second.first && second.clean,
        format!("still running: {:?}", second.still_running),
    );
    report.check(
        "a background task of the stopped session is blocked",
        !background.live() && !state.lifecycle.is_active(),
        "",
    );
    let before = sent_audio(&state).await;
    let turns_before = state.interview.snapshot().turns.len();
    tokio::time::sleep(Duration::from_secs(10)).await;
    let after = sent_audio(&state).await;
    report.check(
        "nothing is sent to the model after stop",
        after == before,
        format!("audio chunks {before} -> {after}"),
    );
    let turns_then = state.interview.snapshot().turns.len();
    report.check(
        "no delayed answer arrived after stop",
        turns_then == turns_before && !state.lifecycle.is_active(),
        format!("turns {turns_before} -> {turns_then}"),
    );

    // --- 3. training memory: continue where it ended ------------------------
    let offered = crate::session::carry::previous_training(&state.paths.sessions_dir);
    let offered_questions = offered
        .as_ref()
        .map(|earlier| earlier.summary().questions)
        .unwrap_or_default();
    report.check(
        "the training just run is offered to continue",
        !offered_questions.is_empty() && offered_questions.len() == record.turns.len(),
        format!(
            "{} offered, {} recorded",
            offered_questions.len(),
            record.turns.len()
        ),
    );
    let continued = start_training(app, true).await;
    report.check(
        "training continued",
        continued.is_ok(),
        continued
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default(),
    );
    let restored = state.interview.snapshot().turns.len();
    report.check(
        "the continued training starts with every earlier turn",
        restored == record.turns.len(),
        format!("{restored} restored of {}", record.turns.len()),
    );
    tokio::time::sleep(Duration::from_secs(CONTINUED_RUN_SECS)).await;
    let later = state.interview.snapshot();
    let earlier_set: std::collections::HashSet<String> = record
        .turns
        .iter()
        .map(|turn| normalised(&turn.question))
        .collect();
    let new_questions: Vec<&str> = later
        .turns
        .iter()
        .skip(restored)
        .map(|turn| turn.question.as_str())
        .collect();
    let repeated: Vec<&&str> = new_questions
        .iter()
        .filter(|question| earlier_set.contains(&normalised(question)))
        .collect();
    report.check(
        "Agent 01 asked something new, not the same questions again",
        !new_questions.is_empty() && repeated.is_empty(),
        format!("new: {new_questions:?}; repeated: {repeated:?}"),
    );
    let stopped = crate::ipc::terminate_session(app, EndReason::User).await;
    report.check(
        "stop after the continued training: clean",
        stopped.clean,
        format!("still running: {:?}", stopped.still_running),
    );

    // --- 4. a frozen interface: the watchdog ends the session ---------------
    // A real interview (Practice, the classic answerer) so its listening runs
    // on a metered session: bare listening has none and the gateway refuses
    // it. The person's own answerer choice is put back afterwards.
    let answerer_before = state.interview.answerer();
    let _ = crate::ipc::set_answerer(
        app.clone(),
        app.state::<AppState>(),
        crate::session::workspace::Answerer::Classic,
    )
    .await;
    state.lifecycle.ignore_beats(true);
    // The training's server lease has only just been released; asked for a
    // new one 0.1 s later, the server answered "cannot be reached". Give it a
    // moment, and one more try.
    let mut listening = Err(crate::error::AppError::internal("not started"));
    for attempt in 0..2 {
        tokio::time::sleep(Duration::from_secs(if attempt == 0 { 5 } else { 10 })).await;
        listening = match crate::compliance::session::ensure_mode_authorization(
            app,
            crate::compliance::InterviewMode::Practice,
        )
        .await
        {
            Ok(_) => crate::ipc::start_conversation(app.clone(), app.state::<AppState>()).await,
            Err(error) => Err(error),
        };
        if listening.is_ok() {
            break;
        }
    }
    report.check(
        "an interview started for the watchdog case",
        listening.is_ok(),
        listening
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default(),
    );
    let mut ended = None;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if !state.lifecycle.is_active() {
            ended = state.lifecycle.last_end().map(|(_, reason)| reason);
            break;
        }
    }
    state.lifecycle.ignore_beats(false);
    report.check(
        "no heartbeat: the watchdog ended the session",
        ended == Some(EndReason::Unresponsive),
        format!("{ended:?}"),
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    report.check(
        "after the watchdog nothing is running",
        !state.transcription.is_running().await
            && !state.live.duplex_running()
            && !state.conversation.is_running().await,
        "",
    );
    let _ = crate::ipc::set_answerer(app.clone(), app.state::<AppState>(), answerer_before).await;
}
