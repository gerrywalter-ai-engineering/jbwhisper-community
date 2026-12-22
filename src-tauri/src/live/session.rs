//! One GPT-Live session over a WebSocket.
//!
//! `connect` returns only once the server has answered `session.started`: the
//! guide is explicit that nothing but `session.start` may be sent before that,
//! and a caller that starts streaming audio into a socket that is still being
//! configured loses the first words of the question.
//!
//! After that the socket is two independent halves — audio and appends up,
//! transcripts and audio down — which is what lets the model listen while it
//! speaks. Audio is queued with `try_send` and shed when the socket stalls: an
//! answer to something said ten seconds ago is worse than a gap.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, watch, Notify};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

use crate::config::{LiveTransport, SpeechEagerness};
use crate::error::{AppError, Result};
use crate::live::protocol::{self, AppendKind, LiveEvent, SessionSpec};

type Socket = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
>;

/// Where a WebRTC session's audio goes up: the window's peer connection,
/// through the PCM bridge. Called with 24 kHz PCM16; never waits.
pub type MediaUplink = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// How long a sideband attach is retried after `503` (OpenAI: "retry briefly
/// with backoff").
const ATTACH_RETRIES: u32 = 3;

/// Every GPT-Live session this run opened (the own-voice self-test proves it
/// stays at zero there).
pub static OPENED: AtomicU64 = AtomicU64::new(0);

/// How long the server has to answer `session.start`.
const START_TIMEOUT: Duration = Duration::from_secs(15);
/// How long `close` waits for `session.closed` and its final usage.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const OUTBOUND_DEPTH: usize = 512;

/// A connected, started session.
pub struct LiveSession {
    outbound: mpsc::Sender<Message>,
    shutdown: watch::Sender<bool>,
    closed: Arc<Notify>,
    closed_seen: Arc<AtomicBool>,
    session_id: Option<String>,
    next_event: AtomicU64,
    /// Audio chunks dropped because the socket could not keep up.
    shed: AtomicU64,
    /// The reply timing the server reported, when it did.
    speech_eagerness: Option<SpeechEagerness>,
    /// WebRTC: audio goes to the window's peer connection instead of the
    /// socket, which is only the sideband.
    media: Option<MediaUplink>,
    /// WebRTC: puts events into this session's stream from outside the socket
    /// (the window's output tap, a failed peer connection).
    inject: Option<mpsc::UnboundedSender<LiveEvent>>,
    /// Runs once when the session ends (closed or dropped): the WebRTC path
    /// uses it to tell the window to hang up its peer connection.
    on_end: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

/// Puts text into a running session from outside the task that owns it: the
/// video controls report start and stop of sharing this way. Cheap to clone;
/// its event ids have their own prefix so they never collide with the owner's.
#[derive(Clone)]
pub struct LiveAppender {
    outbound: mpsc::Sender<Message>,
    next_event: Arc<AtomicU64>,
}

impl std::fmt::Debug for LiveAppender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveAppender").finish_non_exhaustive()
    }
}

impl LiveAppender {
    pub fn append(&self, kind: AppendKind, content: &str) -> Result<String> {
        let event_id = format!("ext_{}", self.next_event.fetch_add(1, Ordering::Relaxed));
        let message = protocol::append(kind, &event_id, None, content);
        self.outbound
            .try_send(Message::text(message.to_string()))
            .map_err(|_| AppError::internal("JB-Live session is not accepting updates"))?;
        Ok(event_id)
    }
}

impl std::fmt::Debug for LiveSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSession")
            .field("session_id", &self.session_id)
            .field("transport", &self.transport())
            .finish_non_exhaustive()
    }
}

impl LiveSession {
    /// Open, authenticate, send `session.start` and wait for `session.started`.
    ///
    /// Events after `session.started` arrive on the returned receiver, which
    /// ends when the socket does.
    pub async fn connect(
        base_url: &str,
        api_key: &str,
        spec: &SessionSpec,
    ) -> Result<(Self, mpsc::UnboundedReceiver<LiveEvent>)> {
        crate::stt::install_crypto_provider();
        let url = protocol::live_url(base_url);
        tracing::info!(target: "live", %url, model = %spec.model, "opening a GPT-Live session");
        OPENED.fetch_add(1, Ordering::Relaxed);

        let mut request = url
            .as_str()
            .into_client_request()
            .map_err(|error| AppError::internal(format!("invalid JB-Live URL: {error}")))?;
        request.headers_mut().insert(
            "Authorization",
            format!("Bearer {api_key}")
                .parse()
                .map_err(|_| AppError::internal("credential is not a valid header value"))?,
        );

        let (mut stream, _) = tokio_tungstenite::connect_async(request)
            .await
            .map_err(|error| {
                AppError::internal(format!("could not open a JB-Live socket: {error}"))
            })?;

        stream
            .send(Message::text(
                protocol::session_start(spec, "event_start").to_string(),
            ))
            .await
            .map_err(|error| AppError::internal(format!("could not start JB-Live: {error}")))?;

        let (session_id, speech_eagerness) = tokio::time::timeout(START_TIMEOUT, async {
            while let Some(message) = stream.next().await {
                match message {
                    Ok(Message::Text(text)) => match protocol::decode(&text) {
                        Some(LiveEvent::Started {
                            session_id,
                            speech_eagerness,
                        }) => return Ok((session_id, speech_eagerness)),
                        Some(LiveEvent::Error { message, code, .. }) => {
                            return Err(AppError::internal(format!(
                                "JB-Live refused the session{}: {message}",
                                code.map(|code| format!(" ({code})")).unwrap_or_default()
                            )))
                        }
                        _ => {}
                    },
                    Ok(Message::Close(frame)) => {
                        return Err(AppError::internal(format!(
                            "JB-Live closed the socket before the session started: {}",
                            frame.map_or_else(|| "no reason".to_owned(), |f| f.reason.to_string())
                        )))
                    }
                    Ok(_) => {}
                    Err(error) => {
                        return Err(AppError::internal(format!(
                            "JB-Live socket failed: {error}"
                        )))
                    }
                }
            }
            Err(AppError::internal(
                "JB-Live closed the socket before the session started",
            ))
        })
        .await
        .map_err(|_| AppError::internal("JB-Live did not start the session in time"))??;

        Ok(Self::spawn(stream, session_id, speech_eagerness, None, false))
    }

    /// Attach the sideband to a WebRTC session the window already carries.
    ///
    /// No `session.start`: the HTTP request that exchanged the SDP started the
    /// session. The socket carries only events and commands; audio goes up
    /// through `media`, and the reflected copies the sideband receives are
    /// dropped, because the window's output tap is the one source of the
    /// agent's voice (two would play it twice).
    pub async fn attach(
        base_url: &str,
        api_key: &str,
        session_id: &str,
        speech_eagerness: Option<SpeechEagerness>,
        media: MediaUplink,
    ) -> Result<(Self, mpsc::UnboundedReceiver<LiveEvent>)> {
        crate::stt::install_crypto_provider();
        let url = protocol::attach_url(base_url, session_id);
        tracing::info!(target: "live", %url, "attaching the GPT-Live sideband");
        let mut attempt = 0;
        let stream = loop {
            let mut request = url
                .as_str()
                .into_client_request()
                .map_err(|error| AppError::internal(format!("invalid JB-Live URL: {error}")))?;
            request.headers_mut().insert(
                "Authorization",
                format!("Bearer {api_key}")
                    .parse()
                    .map_err(|_| AppError::internal("credential is not a valid header value"))?,
            );
            match tokio_tungstenite::connect_async(request).await {
                Ok((stream, _)) => break stream,
                Err(tokio_tungstenite::tungstenite::Error::Http(response))
                    if response.status().as_u16() == 503 && attempt < ATTACH_RETRIES =>
                {
                    attempt += 1;
                    tokio::time::sleep(Duration::from_millis(300 * u64::from(attempt))).await;
                }
                Err(error) => {
                    return Err(AppError::internal(format!(
                        "could not attach the JB-Live sideband: {error}"
                    )))
                }
            }
        };
        Ok(Self::spawn(
            stream,
            Some(session_id.to_owned()),
            speech_eagerness,
            Some(media),
            true,
        ))
    }

    /// Split a started socket into its two halves.
    fn spawn(
        stream: Socket,
        session_id: Option<String>,
        speech_eagerness: Option<SpeechEagerness>,
        media: Option<MediaUplink>,
        drop_reflected_audio: bool,
    ) -> (Self, mpsc::UnboundedReceiver<LiveEvent>) {
        let (mut sink, mut source) = stream.split();
        let (outbound, mut outbound_rx) = mpsc::channel::<Message>(OUTBOUND_DEPTH);
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let (shutdown, mut writer_stop) = watch::channel(false);
        let mut reader_stop = shutdown.subscribe();
        let closed = Arc::new(Notify::new());
        let closed_seen = Arc::new(AtomicBool::new(false));

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = writer_stop.changed() => {
                        if changed.is_err() || *writer_stop.borrow() { break; }
                    }
                    item = outbound_rx.recv() => {
                        let Some(item) = item else { break };
                        if let Err(error) = sink.send(item).await {
                            tracing::warn!(target: "live", %error, "GPT-Live send failed");
                            break;
                        }
                    }
                }
            }
            let _ = sink.close().await;
        });

        let inject = media.is_some().then(|| events_tx.clone());
        {
            let closed = Arc::clone(&closed);
            let closed_seen = Arc::clone(&closed_seen);
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        changed = reader_stop.changed() => {
                            if changed.is_err() || *reader_stop.borrow() { break; }
                        }
                        message = source.next() => {
                            let Some(message) = message else { break };
                            match message {
                                Ok(Message::Text(text)) => {
                                    let Some(event) = protocol::decode(&text) else { continue };
                                    if drop_reflected_audio && matches!(event, LiveEvent::OutputAudio(_)) {
                                        continue;
                                    }
                                    let is_closed = matches!(event, LiveEvent::Closed { .. });
                                    let _ = events_tx.send(event);
                                    if is_closed {
                                        closed_seen.store(true, Ordering::SeqCst);
                                        closed.notify_waiters();
                                        break;
                                    }
                                }
                                Ok(Message::Close(frame)) => {
                                    tracing::info!(target: "live", ?frame, "GPT-Live socket closed");
                                    break;
                                }
                                Ok(_) => {}
                                Err(error) => {
                                    let _ = events_tx.send(LiveEvent::Error {
                                        message: error.to_string(),
                                        code: Some("socket".into()),
                                        client_event_id: None,
                                    });
                                    break;
                                }
                            }
                        }
                    }
                }
                // Wake a `close` that is waiting even when the terminal event
                // never came; it reports that as unconfirmed usage.
                closed.notify_waiters();
            });
        }

        (
            Self {
                outbound,
                shutdown,
                closed,
                closed_seen,
                session_id,
                next_event: AtomicU64::new(1),
                shed: AtomicU64::new(0),
                speech_eagerness,
                media,
                inject,
                on_end: std::sync::Mutex::new(None),
            },
            events_rx,
        )
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// The reply timing the server reported at start, for telemetry.
    pub fn speech_eagerness(&self) -> Option<SpeechEagerness> {
        self.speech_eagerness
    }

    pub fn transport(&self) -> LiveTransport {
        if self.media.is_some() {
            LiveTransport::WebRtc
        } else {
            LiveTransport::WebSocket
        }
    }

    /// WebRTC: a handle that puts events into this session's stream from
    /// outside the socket. `None` on the WebSocket, where the socket is the
    /// only source.
    pub fn injector(&self) -> Option<mpsc::UnboundedSender<LiveEvent>> {
        self.inject.clone()
    }

    /// A handle for appends from outside the owning task.
    pub fn appender(&self) -> LiveAppender {
        LiveAppender {
            outbound: self.outbound.clone(),
            next_event: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Run `hook` once when this session ends, closed or dropped.
    pub fn on_end(&self, hook: impl FnOnce() + Send + 'static) {
        *self.on_end.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(hook));
    }

    fn ended(&self) {
        let hook = self
            .on_end
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(hook) = hook {
            hook();
        }
    }

    /// PCM16 at 24 kHz. Never waits on the network.
    pub fn send_audio(&self, pcm16: &[u8]) -> Result<()> {
        debug_assert!(pcm16.len() % 2 == 0, "PCM16 chunks must be sample-aligned");
        if let Some(media) = &self.media {
            media(pcm16);
            return Ok(());
        }
        let message = Message::text(protocol::input_audio_append(pcm16).to_string());
        match self.outbound.try_send(message) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.shed.fetch_add(1, Ordering::Relaxed);
                Err(AppError::internal(
                    "JB-Live upload queue is full; audio shed",
                ))
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                Err(AppError::internal("JB-Live session is closed"))
            }
        }
    }

    /// Put text into the session. Returns the event id the acknowledgement echoes.
    pub fn append(
        &self,
        kind: AppendKind,
        delegation_id: Option<&str>,
        content: &str,
    ) -> Result<String> {
        let event_id = format!("sb_{}", self.next_event.fetch_add(1, Ordering::Relaxed));
        let message = protocol::append(kind, &event_id, delegation_id, content);
        self.outbound
            .try_send(Message::text(message.to_string()))
            .map_err(|_| AppError::internal("JB-Live session is not accepting updates"))?;
        Ok(event_id)
    }

    pub fn audio_shed(&self) -> u64 {
        self.shed.load(Ordering::Relaxed)
    }

    /// Close gracefully: `session.close`, then wait for `session.closed` so the
    /// final usage is settled. Returns whether it was.
    pub async fn close(&self) -> bool {
        let waiting = self.closed.notified();
        tokio::pin!(waiting);
        waiting.as_mut().enable();
        let sent = self
            .outbound
            .try_send(Message::text(protocol::session_close().to_string()))
            .is_ok();
        let confirmed = if sent && !self.closed_seen.load(Ordering::SeqCst) {
            tokio::time::timeout(CLOSE_TIMEOUT, waiting).await.is_ok()
                && self.closed_seen.load(Ordering::SeqCst)
        } else {
            self.closed_seen.load(Ordering::SeqCst)
        };
        if !confirmed {
            tracing::warn!(target: "live", "GPT-Live closed without confirming final usage");
        }
        let _ = self.shutdown.send(true);
        self.ended();
        confirmed
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        self.ended();
    }
}
