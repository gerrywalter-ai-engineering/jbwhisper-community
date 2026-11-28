//! The mirror bridge, over a real socket.
//!
//! Everything here runs against an actual TLS listener on `127.0.0.1` with an
//! actual WebSocket client, because the parts most worth testing are the ones
//! that only exist once bytes move: the handshake, the certificate pin, the
//! token check that must happen *before* the upgrade, and the catch-up a
//! reconnecting phone gets.
//!
//! The client's certificate verifier is the same rule the Android app applies —
//! compare the SPKI fingerprint, refuse everything else, offer no way to
//! proceed anyway. Writing it here means the rule is exercised on every run
//! rather than only on a phone.

use std::sync::{Arc, Mutex};

use futures_util::StreamExt as _;
use sb_interviewer_lib::bridge::identity::{self, Identity};
use sb_interviewer_lib::bridge::pairing::{IssuedDevice, PendingPairing, Registry};
use sb_interviewer_lib::bridge::protocol::{
    AnswerDelta, Envelope, Frame, Source, SttFinal, Variant,
};
use sb_interviewer_lib::bridge::{server, Fanout, Host, PairedDevice};
use sb_interviewer_lib::error::Result;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::protocol::Message;

// --- a host, standing in for the application --------------------------------------

#[derive(Debug)]
struct TestHost {
    fanout: Fanout,
    registry: Mutex<Registry>,
    pending: Mutex<Option<PendingPairing>>,
    fingerprint: String,
}

impl TestHost {
    fn new(fingerprint: &str) -> Self {
        let fanout = Fanout::new("0.1.0-test");
        fanout.set_allowed(true, None);
        Self {
            fanout,
            registry: Mutex::new(Registry::default()),
            pending: Mutex::new(None),
            fingerprint: fingerprint.to_owned(),
        }
    }

    /// Show a pairing code, as the desktop panel would.
    fn show_code(&self) -> String {
        let pending = PendingPairing::issue(&self.fingerprint).expect("issue");
        let token = pending.token().to_owned();
        *self.pending.lock().expect("lock") = Some(pending);
        token
    }

    fn revoke_all(&self) {
        self.registry.lock().expect("lock").revoke_all();
    }
}

impl Host for TestHost {
    fn pair(&self, presented: &str, label: &str) -> Result<IssuedDevice> {
        let mut pending = self.pending.lock().expect("lock");
        let code = pending.take().ok_or_else(|| {
            sb_interviewer_lib::error::AppError::Config("no pairing code is showing".to_owned())
        })?;
        self.registry.lock().expect("lock").pair(
            &code,
            presented,
            label,
            std::time::SystemTime::now(),
        )
    }

    fn authenticate(&self, token: &str) -> Option<PairedDevice> {
        self.registry
            .lock()
            .expect("lock")
            .authenticate(token, &self.fingerprint)
            .cloned()
    }

    fn note_seen(&self, device_id: &str) {
        self.registry.lock().expect("lock").note_seen(device_id);
    }

    fn fanout(&self) -> &Fanout {
        &self.fanout
    }
}

// --- the client's pin check, which is the phone's rule ----------------------------

#[derive(Debug)]
struct PinnedVerifier {
    fingerprint: String,
}

impl rustls::client::danger::ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        // The whole verification: this key, or nothing. There is no name
        // validation to fall back to and no way to proceed anyway.
        let seen = identity::spki_fingerprint(end_entity)
            .map_err(|_| rustls::Error::General("unreadable certificate".to_owned()))?;
        if seen == self.fingerprint {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "certificate pin mismatch".to_owned(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

// --- harness ----------------------------------------------------------------------

struct Bridge {
    host: Arc<TestHost>,
    port: u16,
    identity: Identity,
    _shutdown: tokio::sync::oneshot::Sender<()>,
}

async fn start() -> Bridge {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let identity = identity::mint("TEST-MACHINE", &["127.0.0.1".to_owned()]).expect("mint");
    let host = Arc::new(TestHost::new(identity.fingerprint()));
    let acceptor = server::acceptor(&identity).expect("acceptor");

    // Port 0: the OS picks a free one, so tests never collide.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();

    let (shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
    let serving = Arc::clone(&host) as Arc<dyn Host>;
    tokio::spawn(server::serve(serving, listener, acceptor, shutdown_rx));

    Bridge {
        host,
        port,
        identity,
        _shutdown: shutdown,
    }
}

impl Bridge {
    /// A TLS stream to the bridge, pinned to `fingerprint`.
    async fn connect_with(
        &self,
        fingerprint: &str,
    ) -> std::result::Result<tokio_rustls::client::TlsStream<TcpStream>, String> {
        let config = rustls::ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedVerifier {
                fingerprint: fingerprint.to_owned(),
            }))
            .with_no_client_auth();

        let stream = TcpStream::connect(("127.0.0.1", self.port))
            .await
            .map_err(|error| error.to_string())?;
        TlsConnector::from(Arc::new(config))
            .connect(
                rustls::pki_types::ServerName::try_from("localhost").expect("name"),
                stream,
            )
            .await
            .map_err(|error| error.to_string())
    }

    async fn connect(&self) -> tokio_rustls::client::TlsStream<TcpStream> {
        self.connect_with(self.identity.fingerprint())
            .await
            .expect("a pinned connection")
    }

    /// Pair, as a phone that has just scanned the code would.
    async fn pair(&self, code: &str, label: &str) -> (u16, String) {
        let mut tls = self.connect().await;
        let body = format!(r#"{{"token":"{code}","label":"{label}"}}"#);
        let request = format!(
            "POST /pair HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        tls.write_all(request.as_bytes()).await.expect("write");

        let mut response = Vec::new();
        // A clean close ends with `close_notify`; tolerate its absence anyway,
        // so a helper quirk can never be mistaken for a server bug.
        let _ = tls.read_to_end(&mut response).await;
        let text = String::from_utf8_lossy(&response).into_owned();
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or(0);
        let body = text
            .split_once("\r\n\r\n")
            .map(|(_, b)| b.to_owned())
            .unwrap_or_default();
        (status, body)
    }

    /// Open the mirror socket and read frames from it.
    async fn mirror(&self, query: &str) -> std::result::Result<Stream, u16> {
        let tls = self.connect().await;
        let url = format!("wss://127.0.0.1:{}/mirror?{query}", self.port);
        match tokio_tungstenite::client_async(url, tls).await {
            Ok((socket, _)) => Ok(Stream { socket }),
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                Err(response.status().as_u16())
            }
            Err(error) => panic!("unexpected websocket failure: {error}"),
        }
    }
}

struct Stream {
    socket: tokio_tungstenite::WebSocketStream<tokio_rustls::client::TlsStream<TcpStream>>,
}

impl Stream {
    /// The next frame, or `None` if the socket closed or went quiet.
    async fn next(&mut self) -> Option<Envelope> {
        loop {
            let message =
                tokio::time::timeout(std::time::Duration::from_secs(5), self.socket.next())
                    .await
                    .ok()??;
            match message.ok()? {
                Message::Text(text) => {
                    return serde_json::from_str(&text).ok();
                }
                Message::Close(_) => return None,
                // A ping, a pong, a binary frame: not a mirror frame, so keep
                // reading rather than treating it as the end of the stream.
                _ => {}
            }
        }
    }

    /// Read until a frame of this type arrives, or give up.
    async fn until(&mut self, matches: impl Fn(&Frame) -> bool) -> Option<Envelope> {
        for _ in 0..50 {
            let envelope = self.next().await?;
            if matches(&envelope.frame) {
                return Some(envelope);
            }
        }
        None
    }
}

fn a_final(id: u64, text: &str) -> Frame {
    Frame::SttFinal(SttFinal {
        id,
        source: Source::System,
        text: text.to_owned(),
        started_at_ms: 0,
        ended_at_ms: 0,
        speaker: None,
        overlap_group: None,
        attribution_pending: false,
        attribution_revision: 0,
    })
}

// --- the tests --------------------------------------------------------------------

#[tokio::test]
async fn a_phone_pairs_then_mirrors_the_interview() {
    let bridge = start().await;
    let code = bridge.host.show_code();

    let (status, body) = bridge.pair(&code, "Pixel 8").await;
    assert_eq!(status, 200, "{body}");
    let issued: serde_json::Value = serde_json::from_str(&body).expect("json");
    let token = issued["deviceToken"].as_str().expect("a token").to_owned();

    let mut stream = bridge
        .mirror(&format!("token={token}"))
        .await
        .expect("the mirror opened");

    // Greeting first, naming the device so the phone can confirm it paired.
    let hello = stream.next().await.expect("a hello");
    match hello.frame {
        Frame::Hello(hello) => {
            assert!(hello.mirroring_allowed);
            assert_eq!(hello.device_label, "Pixel 8");
        }
        other => panic!("expected a hello, got {other:?}"),
    }

    // Then a snapshot, because this client has folded nothing yet.
    let snapshot = stream.next().await.expect("a snapshot");
    assert!(matches!(snapshot.frame, Frame::Snapshot(_)));

    // Then the interview, live.
    bridge
        .host
        .fanout()
        .publish(a_final(1, "How would you scale it?"));
    let live = stream
        .until(|frame| matches!(frame, Frame::SttFinal(_)))
        .await
        .expect("the transcript");
    match live.frame {
        Frame::SttFinal(segment) => assert_eq!(segment.text, "How would you scale it?"),
        other => panic!("expected a final, got {other:?}"),
    }
}

#[tokio::test]
async fn a_wrong_certificate_pin_is_refused_with_no_way_to_proceed() {
    // The property the whole pairing scheme rests on. A phone that could be
    // talked out of its pin is a phone with no protection at all.
    let bridge = start().await;
    let other = identity::mint("SOMEONE-ELSE", &["127.0.0.1".to_owned()]).expect("mint");

    let outcome = bridge.connect_with(other.fingerprint()).await;
    assert!(outcome.is_err(), "a mismatched pin completed the handshake");
}

#[tokio::test]
async fn an_unpaired_token_never_reaches_the_mirror() {
    let bridge = start().await;
    let refused = bridge.mirror("token=not-a-real-token").await;
    assert_eq!(refused.err(), Some(401));
}

#[tokio::test]
async fn a_missing_token_is_refused_the_same_way_as_a_wrong_one() {
    let bridge = start().await;
    assert_eq!(bridge.mirror("").await.err(), Some(401));
}

#[tokio::test]
async fn a_revoked_device_cannot_reconnect() {
    let bridge = start().await;
    let code = bridge.host.show_code();
    let (_, body) = bridge.pair(&code, "Pixel 8").await;
    let issued: serde_json::Value = serde_json::from_str(&body).expect("json");
    let token = issued["deviceToken"].as_str().expect("a token").to_owned();

    assert!(bridge.mirror(&format!("token={token}")).await.is_ok());

    bridge.host.revoke_all();
    assert_eq!(
        bridge.mirror(&format!("token={token}")).await.err(),
        Some(401)
    );
}

#[tokio::test]
async fn a_pairing_code_works_once() {
    let bridge = start().await;
    let code = bridge.host.show_code();

    assert_eq!(bridge.pair(&code, "first").await.0, 200);
    // The code was consumed. Replaying it -- from a screen recording, or a
    // shoulder-surfed photograph -- buys nothing.
    assert_eq!(bridge.pair(&code, "second").await.0, 403);
}

#[tokio::test]
async fn a_wrong_pairing_code_is_refused() {
    let bridge = start().await;
    bridge.host.show_code();
    assert_eq!(bridge.pair("not-the-code", "Pixel 8").await.0, 403);
}

#[tokio::test]
async fn an_unknown_path_is_a_404() {
    let bridge = start().await;
    let mut tls = bridge.connect().await;
    tls.write_all(b"GET /admin HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .expect("write");

    let mut response = Vec::new();
    let _ = tls.read_to_end(&mut response).await;
    assert!(String::from_utf8_lossy(&response).starts_with("HTTP/1.1 404"));
}

#[tokio::test]
async fn a_reconnecting_phone_is_given_exactly_what_it_missed() {
    // The property that makes a dropped Wi-Fi packet invisible to the reader.
    let bridge = start().await;
    let code = bridge.host.show_code();
    let (_, body) = bridge.pair(&code, "Pixel 8").await;
    let issued: serde_json::Value = serde_json::from_str(&body).expect("json");
    let token = issued["deviceToken"].as_str().expect("a token").to_owned();
    let run = bridge.host.fanout().run_id();

    // Three lines arrive while nothing is connected.
    for index in 1..=3 {
        bridge
            .host
            .fanout()
            .publish(a_final(index, &format!("line {index}")));
    }

    let mut stream = bridge
        .mirror(&format!("token={token}&run={run}&since=1"))
        .await
        .expect("the mirror opened");

    let hello = stream.next().await.expect("a hello");
    assert!(matches!(hello.frame, Frame::Hello(_)));

    // A replay, not a snapshot: the gap was bridgeable.
    let first = stream.next().await.expect("a frame");
    assert!(
        !matches!(first.frame, Frame::Snapshot(_)),
        "a bridgeable gap must replay rather than resend everything"
    );
    assert_eq!(first.seq, 2);

    let second = stream.next().await.expect("a frame");
    assert_eq!(second.seq, 3);
}

#[tokio::test]
async fn a_phone_returning_to_a_restarted_desktop_rebuilds_from_scratch() {
    // A restarted server counts from zero again. Replaying into the view built
    // from the previous run would splice two interviews together.
    let bridge = start().await;
    let code = bridge.host.show_code();
    let (_, body) = bridge.pair(&code, "Pixel 8").await;
    let issued: serde_json::Value = serde_json::from_str(&body).expect("json");
    let token = issued["deviceToken"].as_str().expect("a token").to_owned();

    bridge.host.fanout().publish(a_final(1, "from the old run"));

    let mut stream = bridge
        .mirror(&format!("token={token}&run=a-run-that-ended&since=1"))
        .await
        .expect("the mirror opened");

    let _hello = stream.next().await.expect("a hello");
    let next = stream.next().await.expect("a frame");
    assert!(
        matches!(next.frame, Frame::Snapshot(_)),
        "a stale run identifier must force a snapshot"
    );
}

#[tokio::test]
async fn a_denied_session_says_so_and_sends_no_interview_content() {
    let bridge = start().await;
    let code = bridge.host.show_code();
    let (_, body) = bridge.pair(&code, "Pixel 8").await;
    let issued: serde_json::Value = serde_json::from_str(&body).expect("json");
    let token = issued["deviceToken"].as_str().expect("a token").to_owned();

    bridge.host.fanout().publish(a_final(1, "SAID OUT LOUD"));
    bridge
        .host
        .fanout()
        .set_allowed(false, Some("this session is not authorised".to_owned()));

    let mut stream = bridge
        .mirror(&format!("token={token}"))
        .await
        .expect("the mirror opened");

    match stream.next().await.expect("a hello").frame {
        Frame::Hello(hello) => {
            assert!(!hello.mirroring_allowed);
            assert_eq!(
                hello.denied_reason.as_deref(),
                Some("this session is not authorised")
            );
        }
        other => panic!("expected a hello, got {other:?}"),
    }

    // A goodbye, and nothing else. Not a snapshot, not a truncated one.
    let bye = stream.next().await.expect("a goodbye");
    assert!(matches!(bye.frame, Frame::Bye(_)), "{:?}", bye.frame);
    assert!(stream.next().await.is_none(), "the socket must close");
}

#[tokio::test]
async fn a_refusal_is_numbered_so_a_client_cannot_read_it_as_a_gap() {
    // The bug this exists to prevent, seen on a real phone: the refusal screen
    // flickering twice a second, indefinitely.
    //
    // The greeting carries a sentinel sequence of 0, because the server sends
    // it before deciding what comes next. The goodbye carries a real one. A
    // client that took the greeting as its baseline saw the goodbye as
    // discontinuous, called it a gap, and reconnected -- straight back into the
    // refusal it had just been given.
    //
    // `hasGap` now exempts a goodbye outright, and the greeting no longer sets
    // the baseline. This asserts the server side of that: the two frames really
    // do carry unrelated sequence numbers, so nothing downstream may assume
    // they are adjacent.
    let bridge = start().await;
    let code = bridge.host.show_code();
    let (_, body) = bridge.pair(&code, "Pixel 8").await;
    let issued: serde_json::Value = serde_json::from_str(&body).expect("json");
    let token = issued["deviceToken"].as_str().expect("a token").to_owned();

    // Put some distance between the greeting's 0 and the goodbye's number, so
    // an off-by-one cannot make them look adjacent by accident.
    for index in 1..=20 {
        bridge.host.fanout().publish(a_final(index, "line"));
    }
    bridge
        .host
        .fanout()
        .set_allowed(false, Some("this session is not authorised".to_owned()));

    let mut stream = bridge
        .mirror(&format!("token={token}"))
        .await
        .expect("the mirror opened");

    let hello = stream.next().await.expect("a hello");
    assert_eq!(hello.seq, 0, "the greeting must carry the sentinel");

    let bye = stream.next().await.expect("a goodbye");
    assert!(matches!(bye.frame, Frame::Bye(_)));
    assert!(
        bye.seq > 1,
        "the goodbye should carry the run's real sequence, not 1 -- otherwise          this test cannot tell the two apart"
    );
}

#[tokio::test]
async fn a_snapshot_carries_the_interview_so_far() {
    let bridge = start().await;
    let code = bridge.host.show_code();
    let (_, body) = bridge.pair(&code, "Pixel 8").await;
    let issued: serde_json::Value = serde_json::from_str(&body).expect("json");
    let token = issued["deviceToken"].as_str().expect("a token").to_owned();

    bridge
        .host
        .fanout()
        .publish(a_final(1, "Tell me about a hard bug."));
    bridge.host.fanout().publish(Frame::AnswerStarted(
        sb_interviewer_lib::bridge::protocol::AnswerStarted {
            version: 1,
            variant: Variant::Original,
            question: "Tell me about a hard bug.".to_owned(),
            answer_mode: "hybrid".to_owned(),
            grounded: true,
        },
    ));
    bridge
        .host
        .fanout()
        .publish(Frame::AnswerDelta(AnswerDelta {
            version: 1,
            variant: Variant::Original,
            text: "The paging file was too small.".to_owned(),
        }));

    let mut stream = bridge
        .mirror(&format!("token={token}"))
        .await
        .expect("the mirror opened");
    let _hello = stream.next().await.expect("a hello");

    match stream.next().await.expect("a snapshot").frame {
        Frame::Snapshot(snapshot) => {
            let has_transcript = snapshot
                .frames
                .iter()
                .any(|frame| matches!(frame, Frame::SttFinal(_)));
            let answer_text: String = snapshot
                .frames
                .iter()
                .filter_map(|frame| match frame {
                    Frame::AnswerDelta(delta) => Some(delta.text.clone()),
                    _ => None,
                })
                .collect();
            assert!(has_transcript, "the transcript was missing");
            assert_eq!(answer_text, "The paging file was too small.");
        }
        other => panic!("expected a snapshot, got {other:?}"),
    }
}

#[tokio::test]
async fn nothing_on_the_wire_carries_provider_model_or_timing() {
    // The redaction rule, checked against the bytes a phone actually receives
    // rather than against what redact.rs intends.
    let bridge = start().await;
    let code = bridge.host.show_code();
    let (_, body) = bridge.pair(&code, "Pixel 8").await;
    let issued: serde_json::Value = serde_json::from_str(&body).expect("json");
    let token = issued["deviceToken"].as_str().expect("a token").to_owned();

    let mut stream = bridge
        .mirror(&format!("token={token}"))
        .await
        .expect("the mirror opened");
    let _hello = stream.next().await.expect("a hello");
    let _snapshot = stream.next().await.expect("a snapshot");

    bridge.host.fanout().publish_event(
        sb_interviewer_lib::answer::engine::DONE_EVENT,
        r#"{"version":1,"variant":"original","text":"answer","firstTokenMs":400,"totalMs":1800}"#,
    );
    bridge.host.fanout().publish_event(
        sb_interviewer_lib::stt::manager::STATUS_EVENT,
        r#"{"kind":"state","source":"system","state":"ready","provider":"openai",
            "model":"gpt-live-transcribe","message":null}"#,
    );

    for _ in 0..2 {
        let envelope = stream.next().await.expect("a frame");
        let json = serde_json::to_string(&envelope).expect("json");
        for forbidden in ["provider", "\"model\"", "firstTokenMs", "totalMs", "openai"] {
            assert!(
                !json.contains(forbidden),
                "a frame carried {forbidden}: {json}"
            );
        }
    }
}

#[tokio::test]
async fn two_phones_both_see_the_interview() {
    let bridge = start().await;

    let mut streams = Vec::new();
    for label in ["Pixel 8", "Tablet"] {
        let code = bridge.host.show_code();
        let (_, body) = bridge.pair(&code, label).await;
        let issued: serde_json::Value = serde_json::from_str(&body).expect("json");
        let token = issued["deviceToken"].as_str().expect("a token").to_owned();
        let mut stream = bridge
            .mirror(&format!("token={token}"))
            .await
            .expect("the mirror opened");
        let _hello = stream.next().await.expect("a hello");
        let _snapshot = stream.next().await.expect("a snapshot");
        streams.push(stream);
    }

    bridge.host.fanout().publish(a_final(1, "heard by both"));

    for stream in &mut streams {
        let frame = stream
            .until(|frame| matches!(frame, Frame::SttFinal(_)))
            .await
            .expect("the transcript");
        match frame.frame {
            Frame::SttFinal(segment) => assert_eq!(segment.text, "heard by both"),
            other => panic!("expected a final, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn publishing_never_waits_on_a_phone_that_stopped_reading() {
    // The load-bearing property: a phone on bad Wi-Fi must not be able to slow
    // the generation of an answer somebody is waiting to read aloud.
    let bridge = start().await;
    let code = bridge.host.show_code();
    let (_, body) = bridge.pair(&code, "Pixel 8").await;
    let issued: serde_json::Value = serde_json::from_str(&body).expect("json");
    let token = issued["deviceToken"].as_str().expect("a token").to_owned();

    // Connected, then never read from again.
    let _stalled = bridge
        .mirror(&format!("token={token}"))
        .await
        .expect("the mirror opened");

    let started = std::time::Instant::now();
    for index in 0..5_000 {
        bridge.host.fanout().publish(a_final(index, "line"));
    }
    let elapsed = started.elapsed();

    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "publishing blocked on a stalled phone: {elapsed:?}"
    );
}
