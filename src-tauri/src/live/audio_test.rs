//! The audio-file test of the live-avatar interview, started from the Start
//! dialog ("Test with recorded questions").
//!
//! The interview runs exactly as with a call: Practice, Agent 02 answers with
//! the live avatar, questions on system audio. Once the avatar worker is fully
//! ready (its address known and the avatar window connected with video), the
//! test questions from the Live Avatar settings are spoken by the Windows
//! voices (German questions by a German voice, others by an English one),
//! played straight into the system audio channel at speaking pace, each
//! followed by the set pause, as an interviewer waiting for the answer. Real
//! system audio is muted meanwhile. Then it reports, per question: caught and
//! how fast, the answer in the answer field, and the answer heard (own voice
//! or GPT-Live) and how fast — in the avatar window and the log.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager as _};

use crate::state::AppState;

/// Progress and result, for the avatar window.
pub const EVENT: &str = "avatar://audio-test";
/// How long the test waits for the interview and the worker.
const READY_LIMIT: Duration = Duration::from_secs(12 * 60);

static RUNNING: AtomicBool = AtomicBool::new(false);

/// The questions used when the settings have none.
pub fn default_questions() -> Vec<String> {
    vec![
        "What is the difference between a process and a thread in Java?".to_owned(),
        "Wie gehen Sie mit Konflikten in Ihrem Team um?".to_owned(),
        "Tell me about a project you are proud of.".to_owned(),
    ]
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub stage: &'static str,
    pub text: String,
    pub passed: Option<bool>,
}

fn tell(app: &AppHandle, stage: &'static str, text: impl Into<String>, passed: Option<bool>) {
    let text = text.into();
    tracing::info!(target: "live", stage, %text, "audio test");
    let _ = app.emit(
        EVENT,
        Progress {
            stage,
            text,
            passed,
        },
    );
}

/// Start the test in the background (once at a time).
pub fn start(app: &AppHandle) {
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        run(&app).await;
        RUNNING.store(false, Ordering::SeqCst);
    });
}

async fn run(app: &AppHandle) {
    let state = app.state::<AppState>();
    let config = state.config().await;
    let questions: Vec<String> = {
        let set: Vec<String> = config
            .live
            .avatar
            .test_questions
            .iter()
            .map(|question| question.trim().to_owned())
            .filter(|question| !question.is_empty())
            .collect();
        if set.is_empty() {
            default_questions()
        } else {
            set
        }
    };
    let pause = Duration::from_secs(u64::from(config.live.avatar.test_pause_secs.clamp(5, 120)));

    // The recordings first (seconds), so nothing waits for them later.
    tell(
        app,
        "preparing",
        format!(
            "recording {} test questions with the Windows voices",
            questions.len()
        ),
        None,
    );
    let folder = state.paths.data_dir.join("avatar").join("test-questions");
    let mut recordings = Vec::new();
    for question in &questions {
        match record(&folder, question).await {
            Ok(path) => recordings.push((question.clone(), path)),
            Err(error) => {
                tell(
                    app,
                    "failed",
                    format!("could not record \"{question}\": {error}"),
                    Some(false),
                );
                return;
            }
        }
    }

    // The interview, then the worker fully ready: its address, and the avatar
    // window connected with video.
    tell(
        app,
        "waiting",
        "waiting for the interview and the avatar worker to be fully ready",
        None,
    );
    let waited = Instant::now();
    loop {
        let interview = state.live.interview_running() && crate::avatar::is_active();
        let worker = crate::avatar::status(&state).await.musetalk_url.is_some();
        if interview && worker && crate::avatar::window_connected() {
            break;
        }
        if waited.elapsed() > READY_LIMIT {
            tell(
                app,
                "failed",
                format!(
                    "not ready after {} min (interview running: {interview}, worker: {worker}, avatar window connected: {})",
                    READY_LIMIT.as_secs() / 60,
                    crate::avatar::window_connected()
                ),
                Some(false),
            );
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    // A moment for the window's stream to settle and GPT-Live to open, and
    // the opener recorded (avatar with GPT-Live's voice), at most 20 s.
    tokio::time::sleep(Duration::from_secs(3)).await;
    if !crate::avatar::own_voice_active() {
        let waited = Instant::now();
        while !crate::live::engine::OPENER_READY.load(Ordering::SeqCst)
            && waited.elapsed() < Duration::from_secs(20)
        {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    tell(
        app,
        "running",
        format!(
            "worker ready after {} s - playing {} questions into system audio, {} s pause each (voice: {})",
            waited.elapsed().as_secs(),
            recordings.len(),
            pause.as_secs(),
            if crate::avatar::own_voice_active() { "own voice" } else { "GPT-Live" }
        ),
        None,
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
    let turns_before = state.interview.snapshot().turns.len();
    let live_answers_before = state.live.telemetry(&config).answers;

    state
        .audio
        .set_injected(crate::audio::AudioSource::System, true);
    let mut asked_at = Vec::new();
    for (index, (question, path)) in recordings.iter().enumerate() {
        if !state.live.interview_running() {
            break;
        }
        let Ok(wav) = std::fs::read(path) else {
            continue;
        };
        let length = Duration::from_millis(wav_pcm(&wav).len() as u64 * 1000 / 48_000);
        // The length lets a measurement put the question's end on the clock.
        tracing::info!(target: "live", index = index + 1, length_ms = length.as_millis() as u64, "audio test question length");
        tell(
            app,
            "running",
            format!("question {}/{}: {question}", index + 1, recordings.len()),
            None,
        );
        let began = Instant::now();
        inject_question(&state, &config, &wav, pause).await;
        asked_at.push(began + length);
    }
    state
        .audio
        .set_injected(crate::audio::AudioSource::System, false);

    // The result.
    let caught: Vec<(Instant, String)> = crate::live::engine::CAUGHT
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
    let record = state.interview.snapshot();
    let answered = record
        .turns
        .iter()
        .skip(turns_before)
        .filter(|turn| {
            turn.answers
                .iter()
                .any(|answer| !answer.text.trim().is_empty())
        })
        .count();
    let heard: Vec<u64> = crate::live::engine::OWN_VOICE_HEARD_MS
        .lock()
        .map(|heard| heard.iter().skip(heard_before).copied().collect())
        .unwrap_or_default();
    let voices: Vec<String> = crate::live::engine::ANSWER_VOICES
        .lock()
        .map(|voices| voices.iter().skip(voices_before).cloned().collect())
        .unwrap_or_default();
    let asked = asked_at.len();
    // The direct route (avatar with GPT-Live's voice): GPT-Live hears the
    // question itself, so there is no catch and no drafted answer to count -
    // every question must end up as a turn with GPT-Live's spoken answer.
    let direct = crate::live::catcher::route_now() == crate::live::catcher::InterviewRoute::GptLive;
    if direct {
        // GPT-Live's own answers (the record's turns can lag behind them).
        let spoken = state
            .live
            .telemetry(&config)
            .answers
            .saturating_sub(live_answers_before);
        let answered = answered.max(usize::try_from(spoken).unwrap_or(usize::MAX));
        let passed = asked > 0 && answered >= asked;
        let summary = format!(
            "{}: {asked} asked · {answered} answered by GPT-Live directly (avatar, direct route; timings in the log and the avatar window)",
            if passed { "PASSED" } else { "FAILED" },
        );
        tell(app, "done", summary, Some(passed));
        return;
    }
    let passed = asked > 0
        && caught.len() >= asked
        && answered >= asked
        && heard.len() >= asked
        && caught_ms.iter().all(|ms| *ms <= 3_000)
        && heard.iter().all(|ms| *ms <= 8_000);
    let summary = format!(
        "{}: {asked} asked · {} caught (ms after each question: {caught_ms:?}) · {answered} answered in the answer field · {} spoken by {voices:?} (ms after caught: {heard:?})",
        if passed { "PASSED" } else { "FAILED" },
        caught.len(),
        heard.len(),
    );
    let report = serde_json::json!({
        "passed": passed,
        "asked": asked,
        "questions": questions,
        "caught": caught.iter().map(|(_, question)| question.clone()).collect::<Vec<_>>(),
        "caughtMsAfterQuestion": caught_ms,
        "answered": answered,
        "heardMsAfterCaught": heard,
        "voices": voices,
    });
    let _ = std::fs::write(
        state
            .paths
            .data_dir
            .join("avatar")
            .join("audio-test-report.json"),
        serde_json::to_string_pretty(&report).unwrap_or_default(),
    );
    tell(app, "done", summary, Some(passed));
}

/// The question as a 24 kHz mono PCM16 WAV, spoken by a Windows voice (German
/// questions by a German voice, others by an English one). Kept per text.
async fn record(folder: &Path, question: &str) -> Result<PathBuf, String> {
    std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in question.bytes() {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    let path = folder.join(format!("{hash:016x}.wav"));
    if path.exists() {
        return Ok(path);
    }
    let culture = match crate::language::detect(question) {
        Some(lang) if lang.as_code() == "de" => "de",
        _ => "en",
    };
    let target = path.clone();
    let text = question.to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        const SCRIPT: &str = "Add-Type -AssemblyName System.Speech; \
            $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
            $voice = $s.GetInstalledVoices() | Where-Object { $_.Enabled -and $_.VoiceInfo.Culture.Name -like ($env:JBW_TTS_CULTURE + '*') } | Select-Object -First 1; \
            if ($voice) { $s.SelectVoice($voice.VoiceInfo.Name) }; \
            $f = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo(24000, [System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen, [System.Speech.AudioFormat.AudioChannel]::Mono); \
            $s.SetOutputToWaveFile($env:JBW_TTS_OUT, $f); $s.Speak($env:JBW_TTS_TEXT); $s.Dispose()";
        let mut command = std::process::Command::new("powershell");
        command
            .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT])
            .env("JBW_TTS_TEXT", &text)
            .env("JBW_TTS_OUT", &target)
            .env("JBW_TTS_CULTURE", culture);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // No console window flashing up.
            command.creation_flags(0x0800_0000);
        }
        let output = command.output().map_err(|error| error.to_string())?;
        if !output.status.success() || !target.exists() {
            return Err(String::from_utf8_lossy(&output.stderr).chars().take(200).collect());
        }
        Ok(target)
    })
    .await
    .map_err(|error| error.to_string())?
}

/// One recorded question played into system audio at speaking pace, then
/// `pause` of silence (an interviewer waiting for the answer).
pub async fn inject_question(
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

/// The samples of a PCM16 WAV file (its "data" chunk).
pub fn wav_pcm(wav: &[u8]) -> Vec<u8> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_samples_are_read_from_the_data_chunk() {
        let mut wav = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
        wav.extend_from_slice(&[0u8; 16]);
        wav.extend_from_slice(b"data\x04\0\0\0");
        wav.extend_from_slice(&[1, 2, 3, 4]);
        assert_eq!(wav_pcm(&wav), vec![1, 2, 3, 4]);
    }

    #[test]
    fn three_questions_in_two_languages_are_the_default() {
        let questions = default_questions();
        assert_eq!(questions.len(), 3);
        assert!(questions.iter().any(|question| question.starts_with("Wie")));
    }
}
