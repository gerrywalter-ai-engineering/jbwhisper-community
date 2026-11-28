//! Transcription through OpenRouter, one utterance at a time.
//!
//! # Why this is not the realtime path
//!
//! OpenAI holds a WebSocket open and streams partial text back while somebody
//! is still speaking. OpenRouter has no such endpoint — its transcription API
//! is `POST /api/v1/audio/transcriptions`, which takes a complete recording and
//! answers with the finished text. That is a different shape, and no amount of
//! wrapping makes it stream.
//!
//! So this provider does the honest version of the same job: buffer an
//! utterance, and when local voice detection says it ended, send it and publish
//! the result. The words arrive a beat after the sentence rather than during
//! it.
//!
//! # Why that is still worth having
//!
//! It is the difference between working and not working for anybody without an
//! OpenAI key. The same models are reachable — Whisper, GPT-4o Transcribe,
//! GPT-4o Mini Transcribe — just over a transport that needs a finished
//! utterance.
//!
//! And the cost is smaller than it sounds for this application. Nothing here
//! answers a half-spoken question: the orchestrator waits for a complete one,
//! and the supervisor waits for it to stop changing. Partial text makes the
//! ticker livelier; it is not what decides an answer. What is genuinely lost is
//! the live ticker during a long sentence, and the seconds between the full
//! stop and the transcript.
//!
//! # No partials, deliberately
//!
//! It would be possible to fake them by re-sending a growing buffer every
//! second. That would multiply cost by the length of the sentence, transcribe
//! the same audio repeatedly, and produce text that rewrites itself as context
//! arrives. A slower honest answer beats a fast one that keeps changing its
//! mind.

use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::PoisonError;

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use tokio::sync::broadcast;

use crate::error::{AppError, Result};
use crate::speaker::AttributionRevision;
use crate::stt::events::{SessionState, TranscriptEvent, TranscriptFinal};
use crate::stt::provider::{Provider, Session, SessionRequest};

/// The rate audio is sent at.
///
/// 16 kHz is what every speech model in this catalogue is trained on, and
/// sending more than that costs upload time for no accuracy. The manager
/// resamples to whatever this says.
const SAMPLE_RATE: u32 = 16_000;

/// How much audio one request may carry.
///
/// OpenRouter caps uploads at 25 MB. This is far below that on purpose: at 16
/// kHz mono 16-bit, two minutes is under 4 MB, and an "utterance" longer than
/// two minutes means voice detection has failed rather than that somebody is
/// still talking. Cutting it there bounds the cost of that failure instead of
/// letting one request grow without limit.
const MAX_UTTERANCE_BYTES: usize = 2 * 60 * SAMPLE_RATE as usize * 2;

/// Long enough to be worth a request.
///
/// A cough or a door closing passes voice detection often enough to matter, and
/// each one would otherwise be a paid round trip returning an empty string.
const MIN_UTTERANCE_BYTES: usize = SAMPLE_RATE as usize / 5 * 2;

#[derive(Debug)]
pub struct OpenRouterTranscription;

#[async_trait]
impl Provider for OpenRouterTranscription {
    fn name(&self) -> &'static str {
        "openrouter"
    }

    fn sample_rate(&self) -> u32 {
        SAMPLE_RATE
    }

    async fn connect(&self, request: SessionRequest) -> Result<Box<dyn Session>> {
        // Nothing to connect to: there is no session on the other end. The
        // client is built here so a bad base URL fails at start rather than at
        // the first utterance, which is the same moment the realtime provider
        // would have failed.
        let http = reqwest::Client::builder()
            .build()
            .map_err(|error| AppError::internal(format!("transcription client: {error}")))?;

        let (events, _) = broadcast::channel(64);
        // Announce readiness the way a connected socket would, so the manager's
        // lamp and the telemetry do not need a special case for this provider.
        let _ = events.send(TranscriptEvent::State {
            source: request.source,
            state: SessionState::Ready,
            provider: "openrouter".to_owned(),
            model: request.model.clone(),
            message: Some(
                "Transcribing one utterance at a time. Text arrives after each sentence rather \
                 than during it."
                    .to_owned(),
            ),
        });

        Ok(Box::new(SegmentedSession {
            request,
            http,
            events,
            buffer: Arc::new(StdMutex::new(Vec::new())),
            started_at_ms: Arc::new(StdMutex::new(None)),
        }))
    }
}

struct SegmentedSession {
    request: SessionRequest,
    http: reqwest::Client,
    events: broadcast::Sender<TranscriptEvent>,
    /// PCM for the utterance being spoken now.
    buffer: Arc<StdMutex<Vec<u8>>>,
    /// When it began, so the committed segment carries a real span.
    started_at_ms: Arc<StdMutex<Option<u64>>>,
}

impl std::fmt::Debug for SegmentedSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SegmentedSession")
            .field("model", &self.request.model)
            .field("buffered_bytes", &self.buffered())
            .finish_non_exhaustive()
    }
}

impl SegmentedSession {
    fn buffered(&self) -> usize {
        self.buffer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis() as u64)
    }
}

#[async_trait]
impl Session for SegmentedSession {
    fn send_audio(&self, pcm16: &[u8]) -> Result<()> {
        let mut buffer = self.buffer.lock().unwrap_or_else(PoisonError::into_inner);

        // The clock starts at the first sample of the utterance, not at the
        // commit — otherwise every segment would claim to have taken no time.
        if buffer.is_empty() {
            *self
                .started_at_ms
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(Self::now_ms());
        }

        // Bounded. Voice detection that never fires would otherwise grow this
        // until the process ran out of memory, and the failure would look like
        // a leak rather than like a microphone that never went quiet.
        if buffer.len() + pcm16.len() > MAX_UTTERANCE_BYTES {
            tracing::warn!(
                target: "stt",
                buffered = buffer.len(),
                "an utterance passed the upload ceiling; dropping the oldest audio"
            );
            let buffered = buffer.len();
            let overflow = (buffered + pcm16.len() - MAX_UTTERANCE_BYTES).min(buffered);
            buffer.drain(..overflow);
        }
        buffer.extend_from_slice(pcm16);
        Ok(())
    }

    fn commit(&self) -> Result<()> {
        let audio = {
            let mut buffer = self.buffer.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *buffer)
        };
        let started_at_ms = self
            .started_at_ms
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_else(Self::now_ms);

        // Silence, or a cough. Each of these would otherwise be a paid round
        // trip that returns an empty string.
        if audio.len() < MIN_UTTERANCE_BYTES {
            return Ok(());
        }

        // Spawned rather than awaited: `commit` is called from the audio drain,
        // which must not block on a network round trip. The next utterance
        // starts buffering immediately.
        let http = self.http.clone();
        let events = self.events.clone();
        let request = self.request.clone();
        let received_at_ms = Self::now_ms();
        tauri::async_runtime::spawn(async move {
            match transcribe(&http, &request, audio).await {
                Ok(text) if !text.trim().is_empty() => {
                    let _ = events.send(TranscriptEvent::Final(TranscriptFinal {
                        source: request.source,
                        text,
                        started_at_ms,
                        received_at_ms,
                        final_: true,
                        speaker: None,
                        overlap_group: None,
                        attribution_pending: false,
                        attribution_revision: AttributionRevision::default(),
                    }));
                }
                // An empty transcript is a normal answer to a segment of room
                // noise, not a failure worth showing anybody.
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(target: "stt", %error, "an utterance could not be transcribed");
                    let _ = events.send(TranscriptEvent::State {
                        source: request.source,
                        // Not `Failed`: the session is fine and the next
                        // utterance will be attempted. One lost sentence is a
                        // hiccup, and reporting it as a dead provider would
                        // make the lamp lie about the one after it.
                        state: SessionState::Ready,
                        provider: "openrouter".to_owned(),
                        model: request.model.clone(),
                        message: Some(error.to_string()),
                    });
                }
            }
        });
        Ok(())
    }

    fn events(&self) -> broadcast::Receiver<TranscriptEvent> {
        self.events.subscribe()
    }

    async fn close(&self) {
        // Whatever was mid-sentence is discarded rather than sent. A stop is
        // somebody ending the interview, and the tail of the last word is not
        // worth a request they did not ask for.
        self.buffer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let _ = self.events.send(TranscriptEvent::State {
            source: self.request.source,
            state: SessionState::Closed,
            provider: "openrouter".to_owned(),
            model: self.request.model.clone(),
            message: None,
        });
    }
}

/// The transcription models this endpoint actually serves, best first.
///
/// Exposed so the settings screen can offer them rather than letting somebody
/// type a name that fails one utterance at a time. Verified against the live
/// endpoint rather than taken from a list: `openai/whisper-1` and
/// `openai/gpt-4o-transcribe` both transcribe, and `openai/gpt-live-transcribe`
/// answers "Model does not exist" — which is exactly the mistake
/// [`resolve_model`] exists to catch.
pub const TRANSCRIPTION_MODELS: &[&str] = &[
    "openai/gpt-4o-transcribe",
    "openai/gpt-4o-mini-transcribe",
    "openai/whisper-1",
];

/// The model id to send, given whatever the role is configured with.
///
/// # Why this translation exists
///
/// The realtime role ships pointed at `gpt-live-transcribe`, which is an OpenAI
/// *realtime* model. It has no batch equivalent and OpenRouter does not carry
/// it — a request naming it comes back "Model openai/gpt-live-transcribe does
/// not exist", once per sentence, for the whole interview.
///
/// Falling back to a provider that cannot serve the configured model is not a
/// fallback. So a realtime-only name becomes the nearest batch model from the
/// same family, and the substitution is logged rather than done quietly.
///
/// A name that already looks like an OpenRouter id — anything with a slash — is
/// passed through untouched. Somebody who chose `groq/whisper-large-v3`
/// deliberately gets it.
pub fn resolve_model(configured: &str) -> String {
    let configured = configured.trim();
    if configured.contains('/') {
        return configured.to_owned();
    }

    let mapped = match configured {
        // Realtime-only names have no batch equivalent, so they become the
        // closest model from the same family; the bare batch name is the same
        // model already and only needs qualifying. Both land on the same id,
        // for different reasons.
        "gpt-live-transcribe"
        | "gpt-4o-realtime-preview"
        | "gpt-4o-mini-realtime-preview"
        | "gpt-4o-transcribe" => "openai/gpt-4o-transcribe",
        "gpt-4o-mini-transcribe" => "openai/gpt-4o-mini-transcribe",
        "whisper-1" | "whisper" => "openai/whisper-1",
        // Unknown, and unqualified. Sending it unchanged would fail; the
        // default at least transcribes, and the log says what happened.
        _ => TRANSCRIPTION_MODELS[0],
    };

    if mapped != configured {
        tracing::info!(
            target: "stt",
            configured,
            using = mapped,
            "the configured transcription model is not served here; using the nearest one"
        );
    }
    mapped.to_owned()
}

/// One utterance, one request.
async fn transcribe(
    http: &reqwest::Client,
    request: &SessionRequest,
    pcm16: Vec<u8>,
) -> Result<String> {
    let wav = wav_from_pcm16(&pcm16, SAMPLE_RATE);

    // Base64 JSON rather than multipart: the HTTP client in this application
    // is built without the multipart feature, and adding it for one endpoint
    // would pull in a dependency the provider boundary does not need.
    let mut body = serde_json::json!({
        "model": resolve_model(&request.model),
        "input_audio": {
            "data": STANDARD.encode(&wav),
            "format": "wav",
        },
    });

    // Omitted when unset, never sent as null.
    //
    // `Option::None` serialises to JSON null, and the endpoint validates the
    // field as a string — so an absent language hint was rejected outright with
    // "expected string, received null" and every utterance failed. An optional
    // field and a field that may be null are different contracts, and this one
    // is the first.
    if let Some(language) = request.language.as_deref().filter(|hint| !hint.is_empty()) {
        body["language"] = serde_json::Value::String(language.to_owned());
    }

    let url = format!(
        "{}/audio/transcriptions",
        request.base_url.trim_end_matches('/')
    );
    let response = http
        .post(&url)
        .bearer_auth(&request.api_key)
        .json(&body)
        .send()
        .await
        .map_err(|error| AppError::internal(format!("transcription request failed: {error}")))?;

    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        // The body can carry a provider error message; it cannot carry the key,
        // which was only ever in a header.
        return Err(AppError::internal(format!(
            "transcription refused ({status}): {}",
            first_line(&text)
        )));
    }

    parse_transcript(&text)
}

/// The transcript, from whichever shape came back.
///
/// The OpenAI-compatible answer is `{"text": "..."}`. Accepting a couple of
/// near-misses costs nothing and avoids an empty transcript being reported as
/// silence when it was really a field name nobody expected.
fn parse_transcript(body: &str) -> Result<String> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|_| AppError::internal("the transcription reply was not JSON"))?;

    for path in ["text", "transcript"] {
        if let Some(text) = value.get(path).and_then(serde_json::Value::as_str) {
            return Ok(text.to_owned());
        }
    }
    // Some gateways nest it under the first choice, mirroring chat completions.
    if let Some(text) = value
        .get("results")
        .and_then(|results| results.get(0))
        .and_then(|first| first.get("text"))
        .and_then(serde_json::Value::as_str)
    {
        return Ok(text.to_owned());
    }
    Err(AppError::internal(
        "the transcription reply carried no text field",
    ))
}

fn first_line(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect()
}

/// Wrap raw mono 16-bit PCM in a WAV container.
///
/// The endpoint identifies the format from the bytes, and raw PCM has no header
/// to identify. Forty-four bytes of it is the whole difference between "audio"
/// and "unrecognised upload".
pub fn wav_from_pcm16(pcm16: &[u8], sample_rate: u32) -> Vec<u8> {
    const CHANNELS: u16 = 1;
    const BITS: u16 = 16;
    let byte_rate = sample_rate * u32::from(CHANNELS) * u32::from(BITS) / 8;
    let block_align = CHANNELS * BITS / 8;
    let data_len = u32::try_from(pcm16.len()).unwrap_or(u32::MAX);

    let mut out = Vec::with_capacity(44 + pcm16.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&CHANNELS.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&BITS.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm16);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wav_header_describes_the_audio_that_follows() {
        // A wrong header is not a decode error at the far end; it is a
        // transcript of noise, which reads as a bad model rather than a bad
        // container.
        let pcm = vec![0u8; 3_200]; // 100ms at 16kHz mono 16-bit
        let wav = wav_from_pcm16(&pcm, 16_000);

        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(&wav[12..16], b"fmt ");
        assert_eq!(&wav[36..40], b"data");
        assert_eq!(wav.len(), 44 + pcm.len());

        // Sizes, little-endian.
        let riff_size = u32::from_le_bytes(wav[4..8].try_into().expect("4 bytes"));
        assert_eq!(riff_size as usize, 36 + pcm.len());
        let data_size = u32::from_le_bytes(wav[40..44].try_into().expect("4 bytes"));
        assert_eq!(data_size as usize, pcm.len());

        // Mono, 16 kHz, 16-bit.
        assert_eq!(u16::from_le_bytes(wav[22..24].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u16::from_le_bytes(wav[34..36].try_into().unwrap()), 16);
        // Byte rate = rate * channels * bits/8.
        assert_eq!(u32::from_le_bytes(wav[28..32].try_into().unwrap()), 32_000);
    }

    #[test]
    fn the_transcript_is_read_from_the_shape_the_endpoint_returns() {
        assert_eq!(
            parse_transcript(r#"{"text":"what was your hardest bug"}"#).expect("parsed"),
            "what was your hardest bug"
        );
    }

    #[test]
    fn a_couple_of_near_miss_shapes_are_accepted_too() {
        // Cheaper than reporting silence because a gateway named the field
        // something else.
        assert_eq!(
            parse_transcript(r#"{"transcript":"hello"}"#).expect("parsed"),
            "hello"
        );
        assert_eq!(
            parse_transcript(r#"{"results":[{"text":"hello"}]}"#).expect("parsed"),
            "hello"
        );
    }

    #[test]
    fn a_reply_with_no_text_is_an_error_rather_than_silence() {
        // Silence and "we could not read the answer" are different facts, and
        // the second one has to reach the log.
        assert!(parse_transcript(r#"{"usage":{"seconds":3}}"#).is_err());
        assert!(parse_transcript("not json at all").is_err());
    }

    #[test]
    fn an_error_body_is_truncated_and_single_line() {
        // It goes into a log line and a UI status message; a provider echoing a
        // wall of HTML must not take either over.
        let sprawling = format!("first line\n{}", "x".repeat(1_000));
        let summarised = first_line(&sprawling);
        assert_eq!(summarised, "first line");
        assert!(summarised.len() <= 200);
    }

    #[test]
    fn the_upload_ceiling_stays_well_under_the_endpoint_limit() {
        // OpenRouter caps uploads at 25 MB. An utterance that reaches this
        // ceiling means voice detection failed, and the ceiling exists to bound
        // the cost of that rather than to use the allowance.
        const { assert!(MAX_UTTERANCE_BYTES < 25 * 1024 * 1024 / 2) };
        // Two minutes of 16 kHz mono 16-bit.
        assert_eq!(MAX_UTTERANCE_BYTES, 3_840_000);
    }

    #[test]
    fn a_cough_is_not_worth_a_request() {
        // 200ms. Below this a segment is a door closing, and each one would be
        // a paid round trip returning an empty string.
        assert_eq!(MIN_UTTERANCE_BYTES, 6_400);
        const { assert!(MIN_UTTERANCE_BYTES < MAX_UTTERANCE_BYTES) };
    }

    #[test]
    fn the_provider_asks_for_the_rate_speech_models_are_trained_on() {
        assert_eq!(OpenRouterTranscription.sample_rate(), 16_000);
        assert_eq!(OpenRouterTranscription.name(), "openrouter");
    }

    #[test]
    fn a_realtime_only_model_becomes_the_nearest_batch_one() {
        // The role ships pointed at `gpt-live-transcribe`, which OpenRouter
        // answers "does not exist" for — once per sentence, all interview.
        assert_eq!(
            resolve_model("gpt-live-transcribe"),
            "openai/gpt-4o-transcribe"
        );
        assert_eq!(
            resolve_model("gpt-4o-realtime-preview"),
            "openai/gpt-4o-transcribe"
        );
    }

    #[test]
    fn a_bare_openai_name_is_qualified_rather_than_replaced() {
        assert_eq!(resolve_model("whisper-1"), "openai/whisper-1");
        assert_eq!(
            resolve_model("gpt-4o-mini-transcribe"),
            "openai/gpt-4o-mini-transcribe"
        );
    }

    #[test]
    fn a_deliberate_choice_is_passed_through() {
        // Anything already shaped like an OpenRouter id is somebody choosing,
        // and this must not second-guess them.
        for chosen in [
            "groq/whisper-large-v3",
            "google/chirp-3",
            "openai/gpt-4o-transcribe",
        ] {
            assert_eq!(resolve_model(chosen), chosen);
        }
    }

    #[test]
    fn an_unknown_bare_name_falls_back_to_something_that_works() {
        // Sending it unchanged fails every utterance. The default at least
        // transcribes, and the substitution is logged.
        assert_eq!(resolve_model("something-invented"), TRANSCRIPTION_MODELS[0]);
        assert!(TRANSCRIPTION_MODELS[0].contains('/'));
    }

    #[test]
    fn every_offered_model_is_fully_qualified() {
        // A bare name in this list would be offered to somebody and then fail,
        // which is worse than not offering it.
        for model in TRANSCRIPTION_MODELS {
            assert!(model.contains('/'), "{model} is not an OpenRouter id");
            assert_eq!(resolve_model(model), *model);
        }
    }

    #[test]
    fn the_language_hint_is_omitted_rather_than_sent_as_null() {
        // The live failure this fixes: `Option::None` serialises to JSON null,
        // the endpoint validates the field as a string, and every utterance
        // came back "expected string, received null".
        let source = include_str!("openrouter.rs");
        let build = source
            .split_once("async fn transcribe(")
            .expect("the request builder")
            .1
            .split_once("\n/// The transcript, from whichever shape")
            .expect("its end")
            .0;

        assert!(
            !build.contains("\"language\": request.language"),
            "the hint must not be serialised straight from an Option"
        );
        assert!(
            build.contains("if let Some(language)"),
            "the hint must only be set when there is one"
        );
    }
}
