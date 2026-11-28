//! GPT-Live sessions against a local stand-in for the Live endpoint.
//!
//! The stand-in speaks the documented protocol — `session.start` first,
//! `session.started` back, audio and transcripts both ways, a client
//! delegation, `session.close` answered by `session.closed` — so these tests
//! pin the contract without a key or a network. A real session is the smoke
//! test; this is everything that can be checked before it.

// The handshake callback's signature is tungstenite's, not ours.
#![allow(clippy::result_large_err, clippy::assigning_clones)]

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::Message;

use sb_interviewer_lib::live::protocol::{AppendKind, Delegation, LiveEvent, SessionSpec};
use sb_interviewer_lib::live::turns::{TurnAction, TurnAssembler};
use sb_interviewer_lib::live::LiveSession;

fn spec() -> SessionSpec {
    SessionSpec {
        model: "gpt-live-1".into(),
        instructions: "Answer as the candidate.".into(),
        voice: "marin".into(),
        delegation: Delegation::Client,
    }
}

type Server = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

/// Accept one connection, recording the path and bearer token it arrived with.
async fn serve_once() -> (String, tokio::task::JoinHandle<(String, String, Server)>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let accept = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut path = String::new();
        let mut auth = String::new();
        let socket =
            tokio_tungstenite::accept_hdr_async(stream, |request: &Request, response: Response| {
                path = request.uri().to_string();
                auth = request
                    .headers()
                    .get("Authorization")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_owned();
                Ok(response)
            })
            .await
            .expect("handshake");
        (path, auth, socket)
    });
    (base, accept)
}

async fn next_json(socket: &mut Server) -> Value {
    loop {
        let message = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("a message in time")
            .expect("socket open")
            .expect("frame");
        if let Message::Text(text) = message {
            return serde_json::from_str(&text).expect("json");
        }
    }
}

async fn reply(socket: &mut Server, value: Value) {
    socket
        .send(Message::text(value.to_string()))
        .await
        .expect("send");
}

async fn next_event(events: &mut tokio::sync::mpsc::UnboundedReceiver<LiveEvent>) -> LiveEvent {
    tokio::time::timeout(Duration::from_secs(5), events.recv())
        .await
        .expect("an event in time")
        .expect("session open")
}

#[tokio::test]
async fn a_session_starts_streams_both_ways_answers_a_delegation_and_closes_gracefully() {
    let (base, accept) = serve_once().await;

    let server = tokio::spawn(async move {
        let (path, auth, mut socket) = accept.await.unwrap();
        assert_eq!(
            path, "/v1/live/sessions",
            "no query string on the Live endpoint"
        );
        assert_eq!(auth, "Bearer sk-test");

        // The first message must be session.start, fully nested.
        let start = next_json(&mut socket).await;
        assert_eq!(start["type"], "session.start");
        assert_eq!(start["session"]["model"], "gpt-live-1");
        assert_eq!(start["session"]["audio"]["format"]["rate"], 24_000);
        assert_eq!(start["session"]["delegation"]["type"], "client");
        reply(
            &mut socket,
            json!({"type": "session.started", "session": {"id": "sess_test"}}),
        )
        .await;

        // Audio arrives only after the session started.
        let audio = next_json(&mut socket).await;
        assert_eq!(audio["type"], "session.input_audio.append");
        assert_eq!(audio["audio"], "AAABAA==");

        // Full duplex: heard and said interleave on one socket.
        reply(&mut socket, json!({"type": "session.input_transcript.delta", "delta": "What did you ship", "start_ms": 0, "end_ms": 400})).await;
        reply(&mut socket, json!({"type": "session.output_transcript.delta", "delta": "We shipped", "start_ms": 450, "end_ms": 700})).await;
        reply(&mut socket, json!({"type": "session.input_transcript.delta", "delta": " last year?", "start_ms": 500, "end_ms": 800})).await;
        reply(
            &mut socket,
            json!({"type": "session.output_audio.delta", "delta": "AQACAA=="}),
        )
        .await;
        reply(&mut socket, json!({"type": "session.delegation.created", "offset_ms": 900, "delegation": {"id": "item_abc", "type": "delegation", "target": "client"}})).await;

        // The application answers the delegation with that id, unchanged.
        let result = next_json(&mut socket).await;
        assert_eq!(result["type"], "session.commentary.append");
        assert_eq!(result["delegation_id"], "item_abc");
        assert!(result["content"].as_str().unwrap().contains("notes"));
        reply(
            &mut socket,
            json!({"type": "session.commentary.appended", "client_event_id": result["event_id"]}),
        )
        .await;

        // Graceful close settles usage.
        let close = next_json(&mut socket).await;
        assert_eq!(close["type"], "session.close");
        reply(
            &mut socket,
            json!({"type": "session.closed", "usage": {"seconds": 3}}),
        )
        .await;
        let _ = socket.close(None).await;
    });

    let (session, mut events) = LiveSession::connect(&base, "sk-test", &spec())
        .await
        .expect("session started");
    assert_eq!(session.session_id(), Some("sess_test"));

    session.send_audio(&[0, 0, 1, 0]).expect("audio queued");

    let mut turns = TurnAssembler::new(900);
    let mut actions = Vec::new();
    let mut delegation = None;
    let mut audio = Vec::new();
    while delegation.is_none() {
        match next_event(&mut events).await {
            LiveEvent::InputTranscript { delta, .. } => turns.heard(&delta, 0),
            LiveEvent::OutputTranscript { delta, .. } => actions.extend(turns.said(&delta, 10)),
            LiveEvent::OutputAudio(bytes) => audio.extend(bytes),
            LiveEvent::DelegationCreated { id, target } => {
                assert_eq!(target, "client");
                delegation = Some(id);
            }
            other => panic!("unexpected event {other:?}"),
        }
    }
    assert_eq!(audio, vec![1, 0, 2, 0], "output audio is decoded PCM16");
    assert_eq!(
        actions,
        vec![
            TurnAction::Start {
                question: "What did you ship".into()
            },
            TurnAction::Delta {
                text: "We shipped".into()
            },
        ],
        "the answer opened on the model's first word, before the question finished"
    );
    assert_eq!(turns.recent_question(), "last year?");

    session
        .append(
            AppendKind::Commentary,
            delegation.as_deref(),
            "Excerpts from the candidate's own notes: shipped the billing rewrite.",
        )
        .expect("append queued");

    assert!(
        session.close().await,
        "session.closed confirmed the final usage"
    );
    server.await.expect("server assertions");
}

#[tokio::test]
async fn a_refused_session_start_is_an_error_with_the_reason() {
    let (base, accept) = serve_once().await;
    let server = tokio::spawn(async move {
        let (_, _, mut socket) = accept.await.unwrap();
        let _ = next_json(&mut socket).await;
        reply(
            &mut socket,
            json!({"type": "error", "error": {"type": "invalid_request_error", "code": "model_not_found", "message": "The model does not exist"}}),
        )
        .await;
    });

    let error = LiveSession::connect(&base, "sk-test", &spec())
        .await
        .expect_err("refused");
    let message = error.to_string();
    assert!(message.contains("model_not_found"), "{message}");
    assert!(message.contains("does not exist"), "{message}");
    server.await.unwrap();
}

#[tokio::test]
async fn a_socket_that_closes_before_starting_is_an_error_not_a_hang() {
    let (base, accept) = serve_once().await;
    let server = tokio::spawn(async move {
        let (_, _, mut socket) = accept.await.unwrap();
        let _ = next_json(&mut socket).await;
        let _ = socket.close(None).await;
    });

    let result = tokio::time::timeout(
        Duration::from_secs(10),
        LiveSession::connect(&base, "sk-test", &spec()),
    )
    .await
    .expect("connect gives up rather than hanging");
    assert!(result.is_err());
    server.await.unwrap();
}

#[tokio::test]
async fn closing_without_confirmation_reports_unsettled_usage() {
    let (base, accept) = serve_once().await;
    let server = tokio::spawn(async move {
        let (_, _, mut socket) = accept.await.unwrap();
        let _ = next_json(&mut socket).await;
        reply(
            &mut socket,
            json!({"type": "session.started", "session": {"id": "s"}}),
        )
        .await;
        // Drop the connection instead of answering session.close.
        let close = next_json(&mut socket).await;
        assert_eq!(close["type"], "session.close");
        drop(socket);
    });

    let (session, _events) = LiveSession::connect(&base, "sk-test", &spec())
        .await
        .expect("started");
    assert!(
        !session.close().await,
        "no session.closed means usage is unconfirmed"
    );
    server.await.unwrap();
}
