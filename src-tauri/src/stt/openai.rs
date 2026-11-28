//! OpenAI realtime transcription.
//!
//! A single WebSocket per source, held open for the whole session. Audio goes
//! up as base64 PCM16 as it is captured; deltas and completions come back down
//! as they are recognised.
//!
//! The connection is real inference from the first frame. There is no offline
//! path, no cached phrase list and no sample transcript: if the socket cannot be
//! opened, the session reports a failure and the ticker says so.

use std::sync::Arc;

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::error::{AppError, Result};
use crate::speaker::AttributionRevision;
use crate::stt::events::{SessionState, TranscriptEvent, TranscriptFinal, TranscriptPartial};
use crate::stt::provider::{Provider, Session, SessionRequest};

/// The realtime API defines `pcm16` as 24 kHz mono little-endian.
const REQUIRED_SAMPLE_RATE: u32 = 24_000;

/// Outbound audio chunks queued before the sender starts shedding.
///
/// Bounded on purpose: if the socket stalls, dropping the oldest audio is
/// better than growing a queue that would eventually deliver a transcript
/// minutes behind the conversation.
const AUDIO_QUEUE_DEPTH: usize = 256;

const EVENT_CHANNEL_DEPTH: usize = 256;

#[derive(Debug)]
pub struct OpenAiRealtime;

#[async_trait]
impl Provider for OpenAiRealtime {
    fn name(&self) -> &'static str {
        "openai"
    }

    fn sample_rate(&self) -> u32 {
        REQUIRED_SAMPLE_RATE
    }

    async fn connect(&self, request: SessionRequest) -> Result<Box<dyn Session>> {
        let session = OpenAiSession::open(request).await?;
        Ok(Box::new(session))
    }
}

/// What the writer task can be asked to send.
#[derive(Debug)]
enum Outbound {
    Audio(Vec<u8>),
    /// End of utterance: ask the provider to finalise what it has.
    Commit,
}

#[derive(Debug)]
pub struct OpenAiSession {
    outbound: mpsc::Sender<Outbound>,
    events: broadcast::Sender<TranscriptEvent>,
    shutdown: Arc<tokio::sync::Notify>,
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

impl OpenAiSession {
    /// Queue one outbound message.
    ///
    /// `try_send` rather than `send`: this is called from the audio drain path
    /// and must never wait on the network.
    fn enqueue(&self, item: Outbound) -> Result<()> {
        match self.outbound.try_send(item) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => Err(AppError::internal(
                "transcription upload queue is full; audio is being shed",
            )),
            Err(mpsc::error::TrySendError::Closed(_)) => {
                Err(AppError::internal("transcription session is closed"))
            }
        }
    }
}

impl OpenAiSession {
    async fn open(request: SessionRequest) -> Result<Self> {
        let stream = handshake(&request).await?;
        let (mut sink, source) = stream.split();

        // Configure the session before any audio goes up.
        sink.send(Message::text(session_update(&request).to_string()))
            .await
            .map_err(|error| {
                AppError::internal(format!(
                    "could not configure the transcription session: {error}"
                ))
            })?;

        let (outbound_tx, outbound_rx) = mpsc::channel::<Outbound>(AUDIO_QUEUE_DEPTH);
        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_DEPTH);
        let shutdown = Arc::new(tokio::sync::Notify::new());

        spawn_writer(
            sink,
            outbound_rx,
            Arc::clone(&shutdown),
            events_tx.clone(),
            request.clone(),
        );
        spawn_reader(
            source,
            Arc::clone(&shutdown),
            events_tx.clone(),
            request.clone(),
        );

        // No `Ready` event here: a broadcast only reaches subscribers that
        // already exist, and the caller cannot subscribe until this returns.
        // `connect` returning `Ok` *is* the readiness signal; the manager
        // publishes the state change once it holds the session.
        Ok(Self {
            outbound: outbound_tx,
            events: events_tx,
            shutdown,
        })
    }
}

/// Open the socket, authenticated.
async fn handshake(request: &SessionRequest) -> Result<Socket> {
    let url = realtime_url(&request.base_url);
    tracing::info!(target: "stt", url = %url, "{}", request.describe());

    let mut client_request = url
        .as_str()
        .into_client_request()
        .map_err(|error| AppError::internal(format!("invalid realtime URL: {error}")))?;

    // No `OpenAI-Beta` header: the beta shape was retired, and sending it makes
    // the server close the socket with `beta_api_shape_disabled`.
    client_request.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", request.api_key)
            .parse()
            .map_err(|_| AppError::internal("credential is not a valid header value"))?,
    );

    let (stream, _response) = tokio_tungstenite::connect_async(client_request)
        .await
        .map_err(|error| {
            AppError::internal(format!(
                "could not open a realtime transcription socket: {error}"
            ))
        })?;

    Ok(stream)
}

/// Audio up, until told to stop or the socket refuses.
fn spawn_writer(
    mut sink: SplitSink<Socket, Message>,
    mut outbound: mpsc::Receiver<Outbound>,
    shutdown: Arc<tokio::sync::Notify>,
    events: broadcast::Sender<TranscriptEvent>,
    request: SessionRequest,
) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::select! {
                () = shutdown.notified() => break,
                item = outbound.recv() => {
                    let Some(item) = item else { break };
                    let message = match item {
                        Outbound::Audio(chunk) => json!({
                            "type": "input_audio_buffer.append",
                            "audio": BASE64.encode(&chunk),
                        }),
                        Outbound::Commit => json!({ "type": "input_audio_buffer.commit" }),
                    };
                    if let Err(error) = sink.send(Message::text(message.to_string())).await {
                        let _ = events.send(state_event(
                            &request,
                            SessionState::Reconnecting,
                            Some(format!("send failed: {error}")),
                        ));
                        break;
                    }
                }
            }
        }

        let _ = sink.close().await;
    });
}

/// Transcripts down, until the socket closes.
fn spawn_reader(
    mut source: SplitStream<Socket>,
    shutdown: Arc<tokio::sync::Notify>,
    events: broadcast::Sender<TranscriptEvent>,
    request: SessionRequest,
) {
    tauri::async_runtime::spawn(async move {
        let started = std::time::Instant::now();

        loop {
            tokio::select! {
                () = shutdown.notified() => break,
                message = source.next() => {
                    let Some(message) = message else { break };
                    match message {
                        Ok(Message::Text(text)) => {
                            let elapsed = started.elapsed().as_millis() as u64;
                            if let Some(event) = decode(&text, &request, elapsed) {
                                let _ = events.send(event);
                            }
                        }
                        Ok(Message::Close(frame)) => {
                            tracing::info!(target: "stt", ?frame, "realtime socket closed");
                            break;
                        }
                        // Ping/Pong are answered by the library.
                        Ok(_) => {}
                        Err(error) => {
                            let _ = events.send(state_event(
                                &request,
                                SessionState::Reconnecting,
                                Some(error.to_string()),
                            ));
                            break;
                        }
                    }
                }
            }
        }

        let _ = events.send(state_event(&request, SessionState::Closed, None));
    });
}

fn state_event(
    request: &SessionRequest,
    state: SessionState,
    message: Option<String>,
) -> TranscriptEvent {
    TranscriptEvent::State {
        source: request.source,
        state,
        provider: "openai".into(),
        model: request.model.clone(),
        message,
    }
}

#[async_trait]
impl Session for OpenAiSession {
    fn send_audio(&self, pcm16: &[u8]) -> Result<()> {
        self.enqueue(Outbound::Audio(pcm16.to_vec()))
    }

    fn commit(&self) -> Result<()> {
        self.enqueue(Outbound::Commit)
    }

    fn events(&self) -> broadcast::Receiver<TranscriptEvent> {
        self.events.subscribe()
    }

    async fn close(&self) {
        self.shutdown.notify_waiters();
    }
}

/// `https://api.openai.com/v1` → `wss://api.openai.com/v1/realtime?intent=transcription`
///
/// The session *kind* is chosen at connect time, and this is the whole reason
/// the endpoint is fiddly. Connecting with `?model=<realtime model>` opens a
/// conversational session, which then refuses a transcription configuration
/// ("passing a transcription session update to a realtime session is not
/// allowed"). `intent=transcription` asks for the transcription session
/// instead, and the model to transcribe with travels in the session
/// configuration rather than on the URL.
fn realtime_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    let websocket = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        trimmed.to_owned()
    };
    format!("{websocket}/realtime?intent=transcription")
}

/// The one configuration message, sent before any audio.
///
/// This is the GA session shape. The retired beta used a flat
/// `transcription_session.update`; sending that now earns a socket close with
/// `beta_api_shape_disabled`.
fn session_update(request: &SessionRequest) -> Value {
    let mut transcription = json!({ "model": request.model });
    if let Some(language) = &request.language {
        transcription["language"] = json!(language);
    }
    if let Some(prompt) = &request.prompt {
        transcription["prompt"] = json!(prompt);
    }

    json!({
        "type": "session.update",
        "session": {
            "type": "transcription",
            "audio": {
                "input": {
                    "format": {
                        "type": "audio/pcm",
                        "rate": request.sample_rate,
                    },
                    "transcription": transcription,
                    // The live transcription model does its own endpointing and
                    // rejects any `turn_detection` configuration outright, so
                    // the caller decides where an utterance ends and sends
                    // `input_audio_buffer.commit`. That is precisely the job
                    // local VAD exists for.
                    "turn_detection": Value::Null,
                }
            }
        }
    })
}

/// Translate one server message into an event, or `None` if it is bookkeeping.
fn decode(text: &str, request: &SessionRequest, elapsed_ms: u64) -> Option<TranscriptEvent> {
    let value: Value = serde_json::from_str(text).ok()?;
    let kind = value.get("type")?.as_str()?;
    let source = request.source;

    match kind {
        "conversation.item.input_audio_transcription.delta" => {
            let text = value.get("delta")?.as_str()?.to_owned();
            if text.is_empty() {
                return None;
            }
            Some(TranscriptEvent::Partial(TranscriptPartial {
                source,
                text,
                started_at_ms: elapsed_ms,
                received_at_ms: elapsed_ms,
                speaker: None,
                overlap_group: None,
                attribution_pending: false,
                attribution_revision: AttributionRevision::default(),
            }))
        }
        "conversation.item.input_audio_transcription.completed" => {
            let text = value.get("transcript")?.as_str()?.trim().to_owned();
            if text.is_empty() {
                return None;
            }
            Some(TranscriptEvent::Final(TranscriptFinal {
                source,
                text,
                started_at_ms: elapsed_ms,
                received_at_ms: elapsed_ms,
                final_: true,
                speaker: None,
                overlap_group: None,
                attribution_pending: false,
                attribution_revision: AttributionRevision::default(),
            }))
        }
        "input_audio_buffer.speech_started" => Some(TranscriptEvent::SpeechStarted {
            source,
            at_ms: elapsed_ms,
        }),
        "input_audio_buffer.speech_stopped" => Some(TranscriptEvent::SpeechStopped {
            source,
            at_ms: elapsed_ms,
        }),
        "error" => {
            let message = value
                .get("error")
                .and_then(|error| error.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("the provider reported an unspecified error")
                .to_owned();
            Some(TranscriptEvent::State {
                source,
                state: SessionState::Failed,
                provider: "openai".into(),
                model: request.model.clone(),
                message: Some(message),
            })
        }
        // transcription_session.created/updated, rate limits, item lifecycle.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioSource;

    fn request() -> SessionRequest {
        SessionRequest {
            source: AudioSource::System,
            model: "gpt-live-transcribe".into(),
            api_key: "sk-test".into(),
            base_url: "https://api.openai.com/v1".into(),
            language: Some("en".into()),
            prompt: None,
            sample_rate: REQUIRED_SAMPLE_RATE,
            silence_duration_ms: 500,
        }
    }

    /// Connecting with a `model` parameter instead opens a conversational
    /// session, which then refuses the transcription configuration.
    #[test]
    fn https_base_urls_become_secure_websockets_asking_for_transcription() {
        assert_eq!(
            realtime_url("https://api.openai.com/v1"),
            "wss://api.openai.com/v1/realtime?intent=transcription"
        );
    }

    #[test]
    fn a_trailing_slash_does_not_double_up() {
        assert_eq!(
            realtime_url("https://api.openai.com/v1/"),
            "wss://api.openai.com/v1/realtime?intent=transcription"
        );
    }

    #[test]
    fn a_local_proxy_over_plain_http_stays_plain() {
        assert_eq!(
            realtime_url("http://localhost:8080/v1"),
            "ws://localhost:8080/v1/realtime?intent=transcription"
        );
    }

    /// The retired beta used a flat `transcription_session.update`. The server
    /// closes the socket on that shape now, so this pins the GA nesting.
    #[test]
    fn the_session_update_uses_the_general_availability_shape() {
        let update = session_update(&request());

        assert_eq!(update["type"], "session.update");
        assert_eq!(update["session"]["type"], "transcription");

        let input = &update["session"]["audio"]["input"];
        assert_eq!(input["format"]["type"], "audio/pcm");
        assert_eq!(input["format"]["rate"], 24_000);
        assert_eq!(input["transcription"]["model"], "gpt-live-transcribe");
        assert_eq!(input["transcription"]["language"], "en");
        // The live transcription model rejects any turn_detection object:
        // "Turn detection is not supported for this transcription model."
        assert!(
            input["turn_detection"].is_null(),
            "turn detection must be left to the caller"
        );
    }

    #[test]
    fn an_unset_language_is_left_out_so_the_provider_detects_it() {
        let mut request = request();
        request.language = None;
        let update = session_update(&request);
        assert!(update["session"]["audio"]["input"]["transcription"]
            .get("language")
            .is_none());
    }

    #[test]
    fn a_delta_becomes_a_partial() {
        let event = decode(
            r#"{"type":"conversation.item.input_audio_transcription.delta","delta":"could you"}"#,
            &request(),
            1_200,
        )
        .expect("decoded");

        match event {
            TranscriptEvent::Partial(partial) => {
                assert_eq!(partial.text, "could you");
                assert_eq!(partial.source, AudioSource::System);
                assert_eq!(partial.received_at_ms, 1_200);
            }
            other => panic!("expected a partial, got {other:?}"),
        }
    }

    #[test]
    fn a_completion_becomes_a_final_with_surrounding_space_removed() {
        let event = decode(
            r#"{"type":"conversation.item.input_audio_transcription.completed","transcript":"  could you explain it?  "}"#,
            &request(),
            2_400,
        )
        .expect("decoded");

        match event {
            TranscriptEvent::Final(final_) => {
                assert_eq!(final_.text, "could you explain it?");
                assert!(final_.final_);
            }
            other => panic!("expected a final, got {other:?}"),
        }
    }

    #[test]
    fn empty_text_is_not_published() {
        assert!(decode(
            r#"{"type":"conversation.item.input_audio_transcription.delta","delta":""}"#,
            &request(),
            0
        )
        .is_none());
    }

    #[test]
    fn speech_boundaries_are_reported() {
        let started = decode(
            r#"{"type":"input_audio_buffer.speech_started"}"#,
            &request(),
            500,
        )
        .expect("decoded");
        assert!(matches!(started, TranscriptEvent::SpeechStarted { .. }));

        let stopped = decode(
            r#"{"type":"input_audio_buffer.speech_stopped"}"#,
            &request(),
            900,
        )
        .expect("decoded");
        assert!(matches!(stopped, TranscriptEvent::SpeechStopped { .. }));
    }

    #[test]
    fn a_provider_error_surfaces_rather_than_being_swallowed() {
        let event = decode(
            r#"{"type":"error","error":{"message":"invalid_api_key"}}"#,
            &request(),
            0,
        )
        .expect("decoded");

        match event {
            TranscriptEvent::State { state, message, .. } => {
                assert_eq!(state, SessionState::Failed);
                assert_eq!(message.as_deref(), Some("invalid_api_key"));
            }
            other => panic!("expected a state change, got {other:?}"),
        }
    }

    #[test]
    fn bookkeeping_messages_are_ignored_quietly() {
        assert!(decode(r#"{"type":"transcription_session.created"}"#, &request(), 0).is_none());
        assert!(decode(r#"{"type":"rate_limits.updated"}"#, &request(), 0).is_none());
    }

    #[test]
    fn malformed_json_does_not_panic() {
        assert!(decode("not json at all", &request(), 0).is_none());
        assert!(decode("{}", &request(), 0).is_none());
    }
}
