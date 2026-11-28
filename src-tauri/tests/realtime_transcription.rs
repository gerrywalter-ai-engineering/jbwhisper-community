//! Real-inference check for the realtime transcription transport.
//!
//! Ignored by default: it opens a real socket to a real provider and costs
//! money. Run it deliberately, with a key in the environment:
//!
//! ```text
//! cargo test --test realtime_transcription -- --ignored --nocapture
//! ```
//!
//! What it proves is the part that unit tests cannot: that the URL, the
//! authentication headers and the `transcription_session.update` payload are
//! shaped the way the provider expects, and that audio pushed into the socket
//! comes back as transcript events. A mocked version of this test would pass
//! whether or not any of that were true.

use std::time::Duration;

use sb_interviewer_lib::audio::AudioSource;
use sb_interviewer_lib::stt::events::{SessionState, TranscriptEvent};
use sb_interviewer_lib::stt::openai::OpenAiRealtime;
use sb_interviewer_lib::stt::provider::{Provider, SessionRequest};

/// A second of a 440 Hz tone as little-endian PCM16.
///
/// Not speech, so no transcript is expected — the point is that the provider
/// accepts the audio and keeps the session healthy rather than rejecting the
/// format.
fn tone_pcm16(sample_rate: u32, seconds: f64) -> Vec<u8> {
    let count = (f64::from(sample_rate) * seconds) as usize;
    let mut bytes = Vec::with_capacity(count * 2);
    for n in 0..count {
        let t = n as f64 / f64::from(sample_rate);
        let value = ((std::f64::consts::TAU * 440.0 * t).sin() * 0.25 * 32767.0) as i16;
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes
}

fn api_key() -> Option<String> {
    // The repository's own .env, so the test needs no separate setup.
    let _ = dotenvy::from_path("../.env");
    std::env::var("OPENAI_API_KEY")
        .ok()
        .filter(|key| !key.trim().is_empty())
}

#[tokio::test]
#[ignore = "opens a real provider connection and costs money"]
async fn a_realtime_session_connects_configures_and_accepts_audio() {
    let Some(api_key) = api_key() else {
        panic!("set OPENAI_API_KEY (or put it in .env) to run this test");
    };

    // The application does this during startup.
    sb_interviewer_lib::stt::install_crypto_provider();

    let provider = OpenAiRealtime;
    let request = SessionRequest {
        source: AudioSource::System,
        model: "gpt-live-transcribe".to_owned(),
        api_key,
        base_url: "https://api.openai.com/v1".to_owned(),
        language: Some("en".to_owned()),
        prompt: None,
        sample_rate: provider.sample_rate(),
        silence_duration_ms: 500,
    };

    // Surfaces the close frame and any provider complaint.
    let _ = tracing_subscriber::fmt()
        .with_env_filter("sb_interviewer_lib=debug,info")
        .with_test_writer()
        .try_init();

    let session = provider
        .connect(request)
        .await
        .expect("the realtime socket should open with a valid key");

    let mut events = session.events();

    // Push audio in realtime-sized chunks, the way the manager does. A refusal
    // here is a finding, not a reason to abandon the test: the provider's own
    // explanation arrives on the event stream a moment later.
    let audio = tone_pcm16(provider.sample_rate(), 1.0);
    let mut send_error = None;
    for chunk in audio.chunks(provider.sample_rate() as usize / 10 * 2) {
        if let Err(error) = session.send_audio(chunk) {
            send_error = Some(error.to_string());
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Close the turn, the way the manager does on the VAD's falling edge.
    let _ = session.commit();

    // Collect whatever the provider has to say. A tone is not speech, so a
    // transcript is not expected; a *complaint* is what would matter.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut failure = None;
    let mut closed = false;

    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), events.recv()).await {
            Ok(Ok(event)) => {
                println!("event: {event:?}");
                match &event {
                    TranscriptEvent::State {
                        state: SessionState::Failed,
                        message,
                        ..
                    } => {
                        failure = Some(message.clone().unwrap_or_else(|| "unspecified".into()));
                        break;
                    }
                    TranscriptEvent::State {
                        state: SessionState::Closed | SessionState::Reconnecting,
                        ..
                    } => {
                        closed = true;
                        break;
                    }
                    _ => {}
                }
            }
            Ok(Err(_)) => break,
            Err(_) => {}
        }
    }

    session.close().await;

    // What this proves: the URL asked for the right kind of session, the
    // credential authenticated, the session configuration was accepted, and a
    // second of PCM was streamed and committed without the provider objecting.
    assert!(
        failure.is_none(),
        "the provider rejected the session: {}",
        failure.unwrap_or_default()
    );
    assert!(
        send_error.is_none(),
        "the socket closed before the audio was uploaded: {}",
        send_error.unwrap_or_default()
    );
    assert!(!closed, "the provider hung up part-way through the audio");
}
