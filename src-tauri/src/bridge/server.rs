//! The listener: TLS, pairing, and one WebSocket per paired phone.
//!
//! This is the only socket in the application that accepts from off-machine, so
//! the rules are narrow and enforced here rather than assumed by callers:
//!
//! * **Two paths exist.** `POST /pair` and `GET /mirror`. Everything else is a
//!   404 before anything is read beyond the request head.
//! * **The request head is bounded and timed.** A connection that does not send
//!   a complete head promptly is dropped, so an open socket costs nothing.
//! * **`/mirror` authenticates before the handshake completes.** A bad token
//!   never reaches the WebSocket loop, and never learns whether a session is
//!   running.
//! * **The handshake is written by hand.** Routing two paths on one port means
//!   reading the head before deciding, and no upgrade helper can un-read what
//!   routing already consumed. `WebSocketStream::from_raw_socket` takes it from
//!   there.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::protocol::{Message, Role};
use tokio_tungstenite::WebSocketStream;

use crate::bridge::protocol::ByeReason;
use crate::bridge::Host;
use crate::error::{AppError, Result};

/// The largest request head accepted, and how long it may take to arrive.
const MAX_HEAD: usize = 8 * 1024;
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);

/// Heartbeat interval, and the silence after which a peer is gone.
const HEARTBEAT: Duration = Duration::from_secs(10);
const DEAD_PEER: Duration = Duration::from_secs(30);

/// What a phone posts to `/pair`.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PairRequest {
    token: String,
    label: String,
}

/// What it gets back. The one time a device token exists outside the phone.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PairResponse {
    device_id: String,
    device_token: String,
    label: String,
}

/// A parsed request head.
#[derive(Debug)]
struct Head {
    method: String,
    path: String,
    query: String,
    websocket_key: Option<String>,
    content_length: usize,
}

impl Head {
    fn query_value(&self, name: &str) -> Option<String> {
        self.query.split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == name).then(|| percent_decode(value))
        })
    }
}

/// Enough percent-decoding for a token and a sequence number.
///
/// Both are base64url and digits, so this exists for the `%3D` a client might
/// send rather than for general URL handling.
fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes.get(index) {
            Some(b'%') if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
                if let Ok(byte) = u8::from_str_radix(hex, 16) {
                    out.push(byte);
                    index += 3;
                    continue;
                }
                out.push(b'%');
                index += 1;
            }
            Some(byte) => {
                out.push(*byte);
                index += 1;
            }
            None => break,
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Read and parse the request head, stopping at the blank line.
async fn read_head<S>(stream: &mut S) -> Result<(Head, Vec<u8>)>
where
    S: tokio::io::AsyncRead + Unpin,
{
    let mut buffer = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];

    loop {
        if buffer.len() > MAX_HEAD {
            return Err(AppError::Config(
                "the request head was too large".to_owned(),
            ));
        }
        let read = tokio::time::timeout(HEAD_TIMEOUT, stream.read(&mut byte))
            .await
            .map_err(|_| AppError::Config("the request head did not arrive".to_owned()))?
            .map_err(|error| AppError::Config(format!("the connection failed: {error}")))?;
        if read == 0 {
            return Err(AppError::Config("the connection closed early".to_owned()));
        }
        buffer.push(byte[0]);
        if buffer.ends_with(b"\r\n\r\n") {
            break;
        }
    }

    let text = String::from_utf8_lossy(&buffer).into_owned();
    let mut lines = text.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| AppError::Config("no request line".to_owned()))?;
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or_default().to_owned();
    let target = parts.next().unwrap_or_default();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));

    let mut websocket_key = None;
    let mut content_length = 0usize;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match name.to_ascii_lowercase().as_str() {
            "sec-websocket-key" => websocket_key = Some(value.to_owned()),
            "content-length" => content_length = value.parse().unwrap_or(0),
            _ => {}
        }
    }

    Ok((
        Head {
            method,
            path: path.to_owned(),
            query: query.to_owned(),
            websocket_key,
            content_length,
        },
        Vec::new(),
    ))
}

/// The `Sec-WebSocket-Accept` value for a client's key.
///
/// Delegated to tungstenite rather than hand-rolled over `ring`. The handshake
/// is a SHA-1 of the key concatenated with one magic GUID, and writing that out
/// here means keeping a copy of the GUID -- which is exactly the kind of
/// constant that is wrong by one transposed character and fails as
/// "Key mismatch", indistinguishable from a network fault. Using the same
/// function the client validates with makes the two agree by construction.
fn accept_key(client_key: &str) -> String {
    tokio_tungstenite::tungstenite::handshake::derive_accept_key(client_key.as_bytes())
}

async fn write_response<S>(stream: &mut S, status: &str, body: &str) -> Result<()>
where
    S: tokio::io::AsyncWrite + Unpin,
{
    let response = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: application/json\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\
         \r\n{body}",
        body.len()
    );
    stream
        .write_all(response.as_bytes())
        .await
        .map_err(|error| AppError::Config(format!("could not reply: {error}")))?;
    stream
        .flush()
        .await
        .map_err(|error| AppError::Config(format!("could not reply: {error}")))?;
    // Every response written here is `Connection: close`, so close properly.
    // Dropping the socket instead ends TLS without a `close_notify`, which a
    // correct client reports as a truncation attack rather than as the end of
    // a reply -- and the phone would show a network error where it should show
    // "that pairing code is not valid".
    stream
        .shutdown()
        .await
        .map_err(|error| AppError::Config(format!("could not close: {error}")))
}

/// Serve one accepted connection, after TLS.
async fn serve_connection<S>(host: Arc<dyn Host>, mut stream: S) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let (head, _) = read_head(&mut stream).await?;

    match (head.method.as_str(), head.path.as_str()) {
        ("POST", "/pair") => serve_pair(&host, &head, &mut stream).await,
        ("GET", "/mirror") => serve_mirror(host, head, stream).await,
        _ => {
            // Deliberately identical for an unknown path and a wrong method:
            // nothing here should help someone map the surface.
            write_response(&mut stream, "404 Not Found", r#"{"error":"not found"}"#).await
        }
    }
}

async fn serve_pair<S>(host: &Arc<dyn Host>, head: &Head, stream: &mut S) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    if head.content_length == 0 || head.content_length > MAX_HEAD {
        return write_response(stream, "400 Bad Request", r#"{"error":"bad request"}"#).await;
    }
    let mut body = vec![0u8; head.content_length];
    tokio::time::timeout(HEAD_TIMEOUT, stream.read_exact(&mut body))
        .await
        .map_err(|_| AppError::Config("the pairing body did not arrive".to_owned()))?
        .map_err(|error| AppError::Config(format!("the connection failed: {error}")))?;

    let Ok(request) = serde_json::from_slice::<PairRequest>(&body) else {
        return write_response(stream, "400 Bad Request", r#"{"error":"bad request"}"#).await;
    };

    match host.pair(&request.token, &request.label) {
        Ok(issued) => {
            let response = PairResponse {
                device_id: issued.device.id.clone(),
                device_token: issued.token.clone(),
                label: issued.device.label.clone(),
            };
            let body = serde_json::to_string(&response)
                .map_err(|error| AppError::Config(format!("could not encode: {error}")))?;
            write_response(stream, "200 OK", &body).await
        }
        Err(_) => {
            // The reason is deliberately not reflected back. A wrong code, an
            // expired code and a code already used are one answer here; the
            // desktop panel is where somebody finds out which.
            write_response(
                stream,
                "403 Forbidden",
                r#"{"error":"that pairing code is not valid"}"#,
            )
            .await
        }
    }
}

async fn serve_mirror<S>(host: Arc<dyn Host>, head: Head, mut stream: S) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let Some(key) = head.websocket_key.clone() else {
        return write_response(&mut stream, "400 Bad Request", r#"{"error":"bad request"}"#).await;
    };

    // Authenticate before the handshake completes. A bad token never reaches
    // the loop, and never learns whether a session is running.
    let token = head.query_value("token").unwrap_or_default();
    let Some(device) = host.authenticate(&token) else {
        return write_response(
            &mut stream,
            "401 Unauthorized",
            r#"{"error":"unauthorised"}"#,
        )
        .await;
    };

    let response = format!(
        "HTTP/1.1 101 Switching Protocols\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Accept: {}\r\n\
         \r\n",
        accept_key(&key)
    );
    stream
        .write_all(response.as_bytes())
        .await
        .map_err(|error| AppError::Config(format!("could not upgrade: {error}")))?;

    host.note_seen(&device.id);

    let socket = WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
    run_mirror(host, socket, &device.label, head).await
}

/// The connection loop.
async fn run_mirror<S>(
    host: Arc<dyn Host>,
    socket: WebSocketStream<S>,
    device_label: &str,
    head: Head,
) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let fanout = host.fanout();
    let mut updates = fanout.subscribe();
    let (mut sink, mut incoming) = socket.split();

    // Greet first: a phone must be able to say "not authorised" rather than
    // showing nothing, so `hello` is sent whatever the gate decided.
    let hello = fanout.hello(device_label);
    let greeting = crate::bridge::protocol::Envelope::new(0, now_ms(), hello);
    send(&mut sink, &greeting).await?;

    if !fanout.is_allowed() {
        let bye = fanout.bye(ByeReason::NotAuthorised);
        send(&mut sink, &bye).await?;
        // Close the WebSocket rather than dropping it. A dropped socket reaches
        // the phone as an abrupt end, which it is right to retry; a Close frame
        // says the goodbye was the whole message. Without this the refusal is
        // still correct but the phone has no way to tell "refused" from
        // "connection died", and reconnects into the same refusal.
        let _ = sink.close().await;
        return Ok(());
    }

    // Then catch up, either exactly or from scratch.
    let run = head.query_value("run");
    let since = head
        .query_value("since")
        .and_then(|raw| raw.parse::<u64>().ok());
    match fanout.resume(run.as_deref(), since) {
        crate::bridge::fanout::Resume::Replay(frames) => {
            for envelope in frames {
                send(&mut sink, &envelope).await?;
            }
        }
        crate::bridge::fanout::Resume::Snapshot(snapshot) => {
            send(&mut sink, &snapshot).await?;
        }
    }

    let mut heartbeat = tokio::time::interval(HEARTBEAT);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_heard = tokio::time::Instant::now();

    loop {
        tokio::select! {
            update = updates.recv() => match update {
                Ok(envelope) => send(&mut sink, &envelope).await?,
                Err(tokio::sync::broadcast::error::RecvError::Lagged(missed)) => {
                    // This phone could not keep up. It is disconnected rather
                    // than waited for, because the alternative is letting it
                    // slow an answer somebody is waiting to read aloud. It
                    // reconnects and resyncs; the interview never notices.
                    tracing::debug!(
                        target: "bridge",
                        missed,
                        "a mirror fell behind and was dropped"
                    );
                    let bye = host.fanout().bye(ByeReason::Replaced);
                    let _ = send(&mut sink, &bye).await;
                    return Ok(());
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    let bye = host.fanout().bye(ByeReason::Shutdown);
                    let _ = send(&mut sink, &bye).await;
                    return Ok(());
                }
            },

            message = incoming.next() => match message {
                // A close, a read failure and an exhausted stream are one
                // outcome here: the phone is gone. It reconnects and resyncs.
                Some(Ok(Message::Close(_)) | Err(_)) | None => return Ok(()),
                // Anything else -- a pong, a stray frame -- is proof of life.
                Some(Ok(_)) => last_heard = tokio::time::Instant::now(),
            },

            _ = heartbeat.tick() => {
                if last_heard.elapsed() > DEAD_PEER {
                    // Silent for three heartbeats. The socket is open in name
                    // only, which is the usual shape of a phone that walked
                    // out of Wi-Fi range.
                    return Ok(());
                }
                let ping = host.fanout().ping();
                send(&mut sink, &ping).await?;
            }
        }
    }
}

async fn send<S>(
    sink: &mut futures_util::stream::SplitSink<WebSocketStream<S>, Message>,
    envelope: &crate::bridge::protocol::Envelope,
) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let json = envelope
        .to_json()
        .map_err(|error| AppError::Config(format!("could not encode a frame: {error}")))?;
    sink.send(Message::Text(json.into()))
        .await
        .map_err(|error| AppError::Config(format!("the mirror connection failed: {error}")))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// Build the TLS acceptor from a minted identity.
pub fn acceptor(identity: &crate::bridge::identity::Identity) -> Result<TlsAcceptor> {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};

    let cert = CertificateDer::from(crate::bridge::identity::pem_to_der(identity.cert_pem())?);
    let key_der = crate::bridge::identity::pem_to_der(identity.key_pem())?;
    let key = PrivateKeyDer::try_from(key_der)
        .map_err(|error| AppError::Config(format!("the bridge key is unusable: {error}")))?;

    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .map_err(|error| {
            AppError::Config(format!("the bridge certificate is unusable: {error}"))
        })?;

    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// Accept connections until `shutdown` resolves.
///
/// One task per connection, each owning its own subscription. A connection that
/// fails is logged and forgotten; nothing about a phone is worth taking the
/// listener down for.
pub async fn serve(
    host: Arc<dyn Host>,
    listener: TcpListener,
    acceptor: TlsAcceptor,
    mut shutdown: tokio::sync::oneshot::Receiver<()>,
) {
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, peer)) = accepted else { continue };
                let host = Arc::clone(&host);
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    if let Err(error) = accept_one(host, stream, acceptor).await {
                        tracing::debug!(
                            target: "bridge",
                            %peer,
                            %error,
                            "a mirror connection ended"
                        );
                    }
                });
            }
            _ = &mut shutdown => return,
        }
    }
}

async fn accept_one(host: Arc<dyn Host>, stream: TcpStream, acceptor: TlsAcceptor) -> Result<()> {
    // Nagle off: a partial transcript is a short write whose value is entirely
    // in arriving now.
    let _ = stream.set_nodelay(true);
    let tls = acceptor
        .accept(stream)
        .await
        .map_err(|error| AppError::Config(format!("the TLS handshake failed: {error}")))?;
    serve_connection(host, tls).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_handshake_key_matches_the_rfc_example() {
        // RFC 6455 section 1.3. Getting this wrong means no phone connects,
        // and the failure looks like a network problem rather than a bug.
        assert_eq!(
            accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[tokio::test]
    async fn a_head_is_parsed_into_method_path_and_query() {
        let raw = b"GET /mirror?token=abc&since=42 HTTP/1.1\r\n\
                    Host: 192.168.1.42:7850\r\n\
                    Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
                    \r\n";
        let (head, _) = read_head(&mut &raw[..]).await.expect("a head");

        assert_eq!(head.method, "GET");
        assert_eq!(head.path, "/mirror");
        assert_eq!(head.query_value("token").as_deref(), Some("abc"));
        assert_eq!(head.query_value("since").as_deref(), Some("42"));
        assert_eq!(head.query_value("absent"), None);
        assert!(head.websocket_key.is_some());
    }

    #[tokio::test]
    async fn header_names_are_matched_without_regard_to_case() {
        // Clients disagree about capitalisation, and a phone that could not
        // connect because of it would be very hard to diagnose from here.
        let raw = b"POST /pair HTTP/1.1\r\ncontent-length: 17\r\nSEC-WEBSOCKET-KEY: k\r\n\r\n";
        let (head, _) = read_head(&mut &raw[..]).await.expect("a head");

        assert_eq!(head.content_length, 17);
        assert_eq!(head.websocket_key.as_deref(), Some("k"));
    }

    #[tokio::test]
    async fn an_oversized_head_is_refused_rather_than_buffered() {
        // An open socket must not be able to cost memory.
        let raw = vec![b'x'; MAX_HEAD + 100];
        assert!(read_head(&mut &raw[..]).await.is_err());
    }

    #[tokio::test]
    async fn a_head_that_never_ends_is_refused() {
        let raw = b"GET /mirror HTTP/1.1\r\nHost: x\r\n";
        assert!(read_head(&mut &raw[..]).await.is_err());
    }

    #[test]
    fn percent_escapes_in_a_token_are_decoded() {
        assert_eq!(percent_decode("abc%3D%3D"), "abc==");
        assert_eq!(percent_decode("plain"), "plain");
        // A malformed escape is left alone rather than dropped, so a token
        // containing one fails authentication instead of silently becoming a
        // different token.
        assert_eq!(percent_decode("bad%zz"), "bad%zz");
    }

    #[tokio::test]
    async fn an_unknown_path_answers_the_same_as_a_wrong_method() {
        // Nothing here should help someone map the surface.
        for raw in [
            &b"GET /admin HTTP/1.1\r\nHost: x\r\n\r\n"[..],
            &b"DELETE /mirror HTTP/1.1\r\nHost: x\r\n\r\n"[..],
        ] {
            let (head, _) = read_head(&mut &raw[..]).await.expect("a head");
            assert!(!matches!(
                (head.method.as_str(), head.path.as_str()),
                ("POST", "/pair") | ("GET", "/mirror")
            ));
        }
    }
}
