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

use crate::error::{AppError, Result};
use crate::live::protocol::{self, AppendKind, LiveEvent, SessionSpec};

/// Every GPT-Live session this run opened (the own-voice self-test proves it
/// stays at zero there).
pub static OPENED: AtomicU64 = AtomicU64::new(0);

/// How long the server has to answer `session.start`.
const START_TIMEOUT: Duration = Duration::from_secs(15);
/// How long `close` waits for `session.closed` and its final usage.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const OUTBOUND_DEPTH: usize = 512;

/// A connected, started session.
#[derive(Debug)]
pub struct LiveSession {
    outbound: mpsc::Sender<Message>,
    shutdown: watch::Sender<bool>,
    closed: Arc<Notify>,
    closed_seen: Arc<AtomicBool>,
    session_id: Option<String>,
    next_event: AtomicU64,
    /// Audio chunks dropped because the socket could not keep up.
    shed: AtomicU64,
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

        let session_id = tokio::time::timeout(START_TIMEOUT, async {
            while let Some(message) = stream.next().await {
                match message {
                    Ok(Message::Text(text)) => match protocol::decode(&text) {
                        Some(LiveEvent::Started { session_id }) => return Ok(session_id),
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

        Ok((
            Self {
                outbound,
                shutdown,
                closed,
                closed_seen,
                session_id,
                next_event: AtomicU64::new(1),
                shed: AtomicU64::new(0),
            },
            events_rx,
        ))
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }

    /// PCM16 at 24 kHz. Never waits on the network.
    pub fn send_audio(&self, pcm16: &[u8]) -> Result<()> {
        debug_assert!(pcm16.len() % 2 == 0, "PCM16 chunks must be sample-aligned");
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
        confirmed
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
    }
}
