//! The GPT-Live wire protocol, as pure functions.
//!
//! Everything here is JSON in and JSON out, so the whole contract is testable
//! without a socket. The shapes follow OpenAI's GPT-Live WebSocket guide:
//!
//! ```text
//!  connect  wss://…/v1/live/sessions            (no query string)
//!  ─► session.start { session: { model, instructions, audio, delegation } }
//!  ◄─ session.started
//!  ─► session.input_audio.append { audio: base64 PCM16 }      …continuously
//!  ◄─ session.input_transcript.delta / session.output_transcript.delta
//!  ◄─ session.output_audio.delta { delta: base64 PCM16 }
//!  ◄─ session.delegation.created { delegation: { id, target } }
//!  ─► session.thinking.append / session.commentary.append { delegation_id, content }
//!  ─► session.close
//!  ◄─ session.closed { usage }
//! ```
//!
//! Unlike the older Realtime API there is no commit and no `response.create`
//! turn loop: the model decides when to listen and when to speak, which is the
//! whole reason it can start answering before the question has finished.

use serde_json::{json, Value};

use crate::config::SpeechEagerness;

/// GPT-Live's one PCM rate for this application. 24 kHz is the documented
/// default and matches the realtime transcription socket, so one resampler
/// setting serves both.
pub const SAMPLE_RATE: u32 = 24_000;

/// `content` on every append is limited to 500 tokens (GPT-Live's rule).
/// Characters are only a proxy: English averages about four per token, but
/// German, technical names and symbols run nearer three - 1,800 characters of
/// German notes went over, and GPT-Live rejected every context append of a
/// live interview ("Context append text must not exceed 500 tokens",
/// 2026-11-23). 1,200 stays under 500 tokens even at 2.5 characters a token.
pub const MAX_APPEND_CHARS: usize = 1_200;

/// `https://api.openai.com/v1` → `wss://api.openai.com/v1/live/sessions`
pub fn live_url(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    let websocket = if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else {
        trimmed.to_owned()
    };
    format!("{websocket}/live/sessions")
}

/// How the backend is reached for delegated work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delegation {
    /// This application handles `session.delegation.created` itself.
    Client,
    /// OpenAI calls a hosted Responses model.
    Responses {
        model: String,
        instructions: Option<String>,
    },
}

impl Default for Delegation {
    fn default() -> Self {
        Self::Client
    }
}

/// Standby (WebRTC only): the session waits for speech before inference
/// starts, and returns to standby after `idle_timeout_s` without a transcript.
/// Billed at the lower standby rate while it waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Standby {
    /// 5-60, OpenAI's documented range.
    pub idle_timeout_s: u8,
}

/// Everything fixed at session start.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionSpec {
    pub model: String,
    pub instructions: String,
    /// A named API voice (`marin`).
    pub voice: String,
    pub delegation: Delegation,
    /// `None` leaves the server default (`medium`).
    pub speech_eagerness: Option<SpeechEagerness>,
    /// WebRTC only; ignored on the WebSocket, where standby does not exist.
    pub standby: Option<Standby>,
}

/// The `session` object both transports share, minus anything only one of
/// them carries.
fn session_object(spec: &SessionSpec) -> Value {
    let delegation = match &spec.delegation {
        Delegation::Client => json!({ "type": "client" }),
        Delegation::Responses {
            model,
            instructions,
        } => {
            let mut responses = json!({ "model": model });
            if let Some(instructions) = instructions {
                responses["instructions"] = json!(instructions);
            }
            json!({ "type": "responses", "responses": responses })
        }
    };

    let mut session = json!({
        "model": spec.model,
        "instructions": spec.instructions,
        "audio": { "output": { "voice": spec.voice.trim() } },
        "delegation": delegation,
    });
    if let Some(eagerness) = spec.speech_eagerness {
        session["speech_eagerness"] = json!(eagerness.as_str());
    }
    session
}

/// The first message on the WebSocket. Standby is WebRTC-only and is left out.
pub fn session_start(spec: &SessionSpec, event_id: &str) -> Value {
    let mut session = session_object(spec);
    session["audio"]["format"] = json!({ "type": "audio/pcm", "rate": SAMPLE_RATE });
    json!({
        "type": "session.start",
        "event_id": event_id,
        "session": session,
    })
}

/// The body of `POST /v1/live/sessions` for a WebRTC session: the same
/// `session` object, without `audio.format` (SDP negotiates it), with standby
/// when asked for, and the browser's offer as `transport.sdp`. No
/// `session.start` follows: the HTTP request starts the session.
pub fn webrtc_create_body(spec: &SessionSpec, offer_sdp: &str) -> Value {
    let mut session = session_object(spec);
    if let Some(standby) = spec.standby {
        session["wake_policy"] = json!({ "type": "speech" });
        session["idle_timeout_s"] = json!(standby.idle_timeout_s.clamp(5, 60));
    }
    json!({
        "session": session,
        "transport": { "type": "webrtc", "sdp": offer_sdp },
    })
}

/// What `POST /v1/live/sessions` answers for WebRTC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebRtcAnswer {
    pub session_id: String,
    pub sdp_answer: String,
    /// Echoed back when the server includes the session snapshot.
    pub speech_eagerness: Option<SpeechEagerness>,
}

/// Read the create response. Tolerant: the documented shape is
/// `{ session: { id }, transport: { type, sdp } }`; a flat `id`/`sdp` is
/// accepted as well.
pub fn parse_webrtc_answer(body: &Value) -> Option<WebRtcAnswer> {
    let session_id = body
        .pointer("/session/id")
        .or_else(|| body.get("id"))
        .or_else(|| body.get("session_id"))
        .and_then(Value::as_str)
        .filter(|id| !id.trim().is_empty())?
        .to_owned();
    let sdp_answer = body
        .pointer("/transport/sdp")
        .or_else(|| body.get("sdp"))
        .and_then(Value::as_str)
        .filter(|sdp| !sdp.trim().is_empty())?
        .to_owned();
    let speech_eagerness = body
        .pointer("/session/speech_eagerness")
        .and_then(Value::as_str)
        .and_then(SpeechEagerness::parse);
    Some(WebRtcAnswer {
        session_id,
        sdp_answer,
        speech_eagerness,
    })
}

/// `https://api.openai.com/v1` → `https://api.openai.com/v1/live/sessions`
pub fn sessions_url(base_url: &str) -> String {
    format!("{}/live/sessions", base_url.trim_end_matches('/'))
}

/// The sideband for a running session:
/// `wss://api.openai.com/v1/live/sessions/{id}/attach`, with the person's
/// own key (the Community Edition has no gateway).
pub fn attach_url(base_url: &str, session_id: &str) -> String {
    format!("{}/{}/attach", live_url(base_url), session_id.trim())
}

/// PCM16 up. Callers must keep chunks sample-aligned (even byte length).
pub fn input_audio_append(pcm16: &[u8]) -> Value {
    use base64::engine::general_purpose::STANDARD as BASE64;
    use base64::Engine as _;
    json!({
        "type": "session.input_audio.append",
        "audio": BASE64.encode(pcm16),
    })
}

/// The three ways to put text into a running session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendKind {
    /// Behaviour and speech: greetings, redirections.
    Instructions,
    /// Quiet context the model may use later.
    Thinking,
    /// Something the model should say, paraphrased.
    Commentary,
}

impl AppendKind {
    const fn event_type(self) -> &'static str {
        match self {
            Self::Instructions => "session.instructions.append",
            Self::Thinking => "session.thinking.append",
            Self::Commentary => "session.commentary.append",
        }
    }
}

/// An append. `delegation_id` is required on the wire even when it is null.
pub fn append(
    kind: AppendKind,
    event_id: &str,
    delegation_id: Option<&str>,
    content: &str,
) -> Value {
    json!({
        "type": kind.event_type(),
        "event_id": event_id,
        "delegation_id": delegation_id,
        "content": clip(content, MAX_APPEND_CHARS),
    })
}

pub fn session_close() -> Value {
    json!({ "type": "session.close" })
}

/// Cut at a character boundary, never mid-codepoint.
fn clip(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((index, _)) => text[..index].to_owned(),
        None => text.to_owned(),
    }
}

/// A server event this application acts on.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveEvent {
    Started {
        session_id: Option<String>,
        /// The reply timing the server applied, for telemetry.
        speech_eagerness: Option<SpeechEagerness>,
    },
    /// What the other side said, as GPT-Live heard it. `start_ms`/`end_ms`
    /// are the fragment's place on the session timeline, kept for turn
    /// splitting by timing rather than packet arrival.
    InputTranscript {
        delta: String,
        start_ms: Option<u64>,
        end_ms: Option<u64>,
    },
    /// What GPT-Live is saying.
    OutputTranscript {
        delta: String,
        start_ms: Option<u64>,
        end_ms: Option<u64>,
    },
    /// Decoded PCM16 at [`SAMPLE_RATE`].
    OutputAudio(Vec<u8>),
    DelegationCreated {
        id: String,
        target: String,
    },
    /// A text fragment from a hosted Responses backend.
    BackendText {
        delegation_id: Option<String>,
        delta: String,
    },
    Error {
        message: String,
        code: Option<String>,
        client_event_id: Option<String>,
    },
    Closed {
        usage: Option<Value>,
    },
    /// An instructions, thinking or commentary append reached the model's
    /// context. Not proof it was spoken.
    Appended {
        client_event_id: Option<String>,
    },
    /// Standby (WebRTC): the idle timeout stopped inference; the connection
    /// and the sideband stay open.
    Paused,
    /// Standby (WebRTC): inference is ready again, including the first wake.
    Resumed,
}

/// Translate one server message, or `None` for bookkeeping.
pub fn decode(text: &str) -> Option<LiveEvent> {
    let value: Value = serde_json::from_str(text).ok()?;
    let kind = value.get("type")?.as_str()?;
    let string = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);

    match kind {
        "session.started" => Some(LiveEvent::Started {
            session_id: value
                .get("session")
                .and_then(|session| session.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            speech_eagerness: value
                .pointer("/session/speech_eagerness")
                .and_then(Value::as_str)
                .and_then(SpeechEagerness::parse),
        }),
        "session.paused" => Some(LiveEvent::Paused),
        "session.resumed" => Some(LiveEvent::Resumed),
        "session.input_transcript.delta" | "session.output_transcript.delta" => {
            let delta = string("delta")?;
            if delta.is_empty() {
                return None;
            }
            let start_ms = value.get("start_ms").and_then(Value::as_u64);
            let end_ms = value.get("end_ms").and_then(Value::as_u64);
            Some(if kind == "session.input_transcript.delta" {
                LiveEvent::InputTranscript { delta, start_ms, end_ms }
            } else {
                LiveEvent::OutputTranscript { delta, start_ms, end_ms }
            })
        }
        "session.output_audio.delta" => {
            use base64::engine::general_purpose::STANDARD as BASE64;
            use base64::Engine as _;
            let bytes = BASE64.decode(string("delta")?).ok()?;
            (!bytes.is_empty()).then_some(LiveEvent::OutputAudio(bytes))
        }
        "session.delegation.created" => {
            let delegation = value.get("delegation")?;
            Some(LiveEvent::DelegationCreated {
                id: delegation.get("id")?.as_str()?.to_owned(),
                target: delegation
                    .get("target")
                    .and_then(Value::as_str)
                    .unwrap_or("client")
                    .to_owned(),
            })
        }
        // Responses delegation wraps backend events; only the text matters here.
        "response.event" => {
            let inner = value.get("event")?;
            if inner.get("type")?.as_str()? != "response.output_text.delta" {
                return None;
            }
            Some(LiveEvent::BackendText {
                delegation_id: string("delegation_id"),
                delta: inner.get("delta")?.as_str()?.to_owned(),
            })
        }
        "error" => {
            let error = value.get("error");
            let field = |key: &str| {
                error
                    .and_then(|error| error.get(key))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            };
            Some(LiveEvent::Error {
                message: field("message")
                    .unwrap_or_else(|| "JB-Live reported an unspecified error".to_owned()),
                code: field("code"),
                client_event_id: field("client_event_id"),
            })
        }
        "session.closed" => Some(LiveEvent::Closed {
            usage: value.get("usage").cloned(),
        }),
        "session.instructions.appended"
        | "session.thinking.appended"
        | "session.commentary.appended" => Some(LiveEvent::Appended {
            client_event_id: string("client_event_id"),
        }),
        // Acknowledgements, usage snapshots, mute state, nested lifecycle.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(delegation: Delegation) -> SessionSpec {
        SessionSpec {
            model: crate::config::LIVE_MODEL.into(),
            instructions: "Answer as the candidate.".into(),
            voice: "marin".into(),
            delegation,
            ..SessionSpec::default()
        }
    }

    #[test]
    fn the_url_is_the_live_sessions_endpoint_with_no_query() {
        assert_eq!(
            live_url("https://api.openai.com/v1"),
            "wss://api.openai.com/v1/live/sessions"
        );
        assert_eq!(
            live_url("https://api.openai.com/v1/"),
            "wss://api.openai.com/v1/live/sessions"
        );
        assert_eq!(
            live_url("http://127.0.0.1:9000/v1"),
            "ws://127.0.0.1:9000/v1/live/sessions"
        );
    }

    #[test]
    fn session_start_nests_everything_under_session() {
        let start = session_start(&spec(Delegation::Client), "event_start");
        assert_eq!(start["type"], "session.start");
        assert_eq!(start["event_id"], "event_start");
        let session = &start["session"];
        assert_eq!(session["model"], crate::config::LIVE_MODEL);
        assert_eq!(session["audio"]["format"]["type"], "audio/pcm");
        assert_eq!(session["audio"]["format"]["rate"], 24_000);
        assert_eq!(session["audio"]["output"]["voice"], "marin");
        assert_eq!(session["delegation"]["type"], "client");
        assert!(session["delegation"].get("responses").is_none());
    }

    #[test]
    fn responses_delegation_carries_its_backend_model() {
        let start = session_start(
            &spec(Delegation::Responses {
                model: "gpt-5.6-luna".into(),
                instructions: Some("Be brief.".into()),
            }),
            "e",
        );
        let delegation = &start["session"]["delegation"];
        assert_eq!(delegation["type"], "responses");
        assert_eq!(delegation["responses"]["model"], "gpt-5.6-luna");
        assert_eq!(delegation["responses"]["instructions"], "Be brief.");
    }

    #[test]
    fn audio_goes_up_as_base64() {
        let append = input_audio_append(&[1, 0, 2, 0]);
        assert_eq!(append["type"], "session.input_audio.append");
        assert_eq!(append["audio"], "AQACAA==");
    }

    #[test]
    fn appends_always_carry_a_delegation_id_even_when_null() {
        let quiet = append(AppendKind::Thinking, "t1", None, "context");
        assert_eq!(quiet["type"], "session.thinking.append");
        assert!(quiet.get("delegation_id").is_some());
        assert!(quiet["delegation_id"].is_null());

        let spoken = append(AppendKind::Commentary, "c1", Some("item_1"), "result");
        assert_eq!(spoken["type"], "session.commentary.append");
        assert_eq!(spoken["delegation_id"], "item_1");

        let steer = append(AppendKind::Instructions, "i1", None, "greet");
        assert_eq!(steer["type"], "session.instructions.append");
    }

    #[test]
    fn an_append_is_clipped_to_the_token_limit_without_splitting_a_character() {
        let long = "é".repeat(MAX_APPEND_CHARS + 50);
        let value = append(AppendKind::Thinking, "t", None, &long);
        let content = value["content"].as_str().unwrap();
        assert_eq!(content.chars().count(), MAX_APPEND_CHARS);
    }

    #[test]
    fn started_carries_the_session_id() {
        let event = decode(r#"{"type":"session.started","session":{"id":"sess_1"}}"#).unwrap();
        assert_eq!(
            event,
            LiveEvent::Started {
                session_id: Some("sess_1".into()),
                speech_eagerness: None,
            }
        );
    }

    #[test]
    fn transcripts_are_told_apart_by_direction() {
        let heard = decode(
            r#"{"type":"session.input_transcript.delta","delta":"What is","start_ms":1000,"end_ms":1200}"#,
        )
        .unwrap();
        assert_eq!(
            heard,
            LiveEvent::InputTranscript {
                delta: "What is".into(),
                start_ms: Some(1000),
                end_ms: Some(1200),
            }
        );
        let said =
            decode(r#"{"type":"session.output_transcript.delta","delta":" I led"}"#).unwrap();
        assert!(matches!(said, LiveEvent::OutputTranscript { ref delta, .. } if delta == " I led"));
    }

    #[test]
    fn transcript_spaces_are_preserved_exactly() {
        let said = decode(r#"{"type":"session.output_transcript.delta","delta":" the "}"#).unwrap();
        assert!(matches!(said, LiveEvent::OutputTranscript { ref delta, .. } if delta == " the "));
    }

    #[test]
    fn output_audio_is_decoded() {
        let event = decode(r#"{"type":"session.output_audio.delta","delta":"AQACAA=="}"#).unwrap();
        assert_eq!(event, LiveEvent::OutputAudio(vec![1, 0, 2, 0]));
    }

    #[test]
    fn a_delegation_is_identified_by_its_opaque_id() {
        let event = decode(
            r#"{"type":"session.delegation.created","offset_ms":1000,"delegation":{"id":"item_9tA","type":"delegation","target":"client"}}"#,
        )
        .unwrap();
        assert_eq!(
            event,
            LiveEvent::DelegationCreated {
                id: "item_9tA".into(),
                target: "client".into()
            }
        );
    }

    #[test]
    fn nested_backend_text_is_unwrapped_and_other_nested_events_ignored() {
        let text = decode(
            r#"{"type":"response.event","delegation_id":"item_1","event":{"type":"response.output_text.delta","delta":"The forecast"}}"#,
        )
        .unwrap();
        assert_eq!(
            text,
            LiveEvent::BackendText {
                delegation_id: Some("item_1".into()),
                delta: "The forecast".into()
            }
        );
        assert!(decode(
            r#"{"type":"response.event","event":{"type":"response.created","response":{}}}"#
        )
        .is_none());
    }

    #[test]
    fn errors_surface_with_their_command() {
        let event = decode(
            r#"{"type":"error","error":{"type":"invalid_request_error","code":"immutable_field_update","message":"nope","client_event_id":"u1"}}"#,
        )
        .unwrap();
        assert_eq!(
            event,
            LiveEvent::Error {
                message: "nope".into(),
                code: Some("immutable_field_update".into()),
                client_event_id: Some("u1".into())
            }
        );
    }

    #[test]
    fn closed_keeps_the_final_usage() {
        let event = decode(r#"{"type":"session.closed","usage":{"seconds":12}}"#).unwrap();
        assert!(
            matches!(event, LiveEvent::Closed { usage: Some(ref usage) } if usage["seconds"] == 12)
        );
    }

    #[test]
    fn an_acknowledged_append_names_its_command() {
        let event = decode(
            r#"{"type":"session.instructions.appended","client_event_id":"sb_1","start_ms":0,"end_ms":900}"#,
        )
        .unwrap();
        assert_eq!(
            event,
            LiveEvent::Appended {
                client_event_id: Some("sb_1".into())
            }
        );
        assert!(matches!(
            decode(r#"{"type":"session.commentary.appended"}"#),
            Some(LiveEvent::Appended {
                client_event_id: None
            })
        ));
    }

    #[test]
    fn bookkeeping_and_garbage_are_ignored() {
        assert!(decode(r#"{"type":"session.usage.updated"}"#).is_none());
        assert!(decode(r#"{"type":"session.output_transcript.delta","delta":""}"#).is_none());
        assert!(decode("not json").is_none());
        assert!(decode("{}").is_none());
    }

    #[test]
    fn eagerness_goes_up_only_when_set_and_nothing_is_stored() {
        let plain = session_start(&spec(Delegation::Client), "e");
        assert!(plain["session"].get("speech_eagerness").is_none());
        assert!(plain["session"].get("store").is_none(), "store stays the server's false");

        let tuned = session_start(
            &SessionSpec {
                speech_eagerness: Some(SpeechEagerness::Low),
                ..spec(Delegation::Client)
            },
            "e",
        );
        assert_eq!(tuned["session"]["speech_eagerness"], "low");
        assert!(tuned["session"].get("store").is_none());
    }

    #[test]
    fn the_websocket_start_never_carries_standby() {
        let start = session_start(
            &SessionSpec {
                standby: Some(Standby { idle_timeout_s: 20 }),
                ..spec(Delegation::Client)
            },
            "e",
        );
        assert!(start["session"].get("wake_policy").is_none());
        assert!(start["session"].get("idle_timeout_s").is_none());
    }

    #[test]
    fn the_webrtc_create_body_has_no_audio_format_and_carries_the_offer() {
        let body = webrtc_create_body(
            &SessionSpec {
                speech_eagerness: Some(SpeechEagerness::High),
                standby: Some(Standby { idle_timeout_s: 90 }),
                ..spec(Delegation::Client)
            },
            "v=0 offer",
        );
        let session = &body["session"];
        assert_eq!(session["model"], crate::config::LIVE_MODEL);
        assert_eq!(session["speech_eagerness"], "high");
        assert!(session["audio"].get("format").is_none(), "SDP negotiates the format");
        assert_eq!(session["audio"]["output"]["voice"], "marin");
        assert_eq!(session["wake_policy"]["type"], "speech");
        assert_eq!(session["idle_timeout_s"], 60, "clamped to the documented range");
        assert_eq!(body["transport"]["type"], "webrtc");
        assert_eq!(body["transport"]["sdp"], "v=0 offer");
        assert!(body.get("type").is_none(), "not a session.start event");
    }

    #[test]
    fn the_webrtc_answer_is_read_from_the_documented_shape_and_tolerantly() {
        let documented = json!({
            "session": { "id": "live_123", "speech_eagerness": "low" },
            "transport": { "type": "webrtc", "sdp": "v=0 answer" }
        });
        assert_eq!(
            parse_webrtc_answer(&documented),
            Some(WebRtcAnswer {
                session_id: "live_123".into(),
                sdp_answer: "v=0 answer".into(),
                speech_eagerness: Some(SpeechEagerness::Low),
            })
        );
        let flat = json!({ "id": "live_9", "sdp": "v=0" });
        assert_eq!(parse_webrtc_answer(&flat).unwrap().session_id, "live_9");
        assert!(parse_webrtc_answer(&json!({ "session": { "id": "x" } })).is_none());
        assert!(parse_webrtc_answer(&json!({ "transport": { "sdp": "v=0" } })).is_none());
    }

    #[test]
    fn the_create_and_sideband_urls_go_straight_to_openai() {
        assert_eq!(
            attach_url("https://api.openai.com/v1", "live_123"),
            "wss://api.openai.com/v1/live/sessions/live_123/attach"
        );
        assert_eq!(
            sessions_url("https://api.openai.com/v1/"),
            "https://api.openai.com/v1/live/sessions"
        );
    }

    #[test]
    fn started_reports_the_applied_eagerness_and_standby_is_decoded() {
        let event = decode(
            r#"{"type":"session.started","session":{"id":"s","speech_eagerness":"high"}}"#,
        )
        .unwrap();
        assert!(matches!(
            event,
            LiveEvent::Started { speech_eagerness: Some(SpeechEagerness::High), .. }
        ));
        assert_eq!(decode(r#"{"type":"session.paused"}"#), Some(LiveEvent::Paused));
        assert_eq!(decode(r#"{"type":"session.resumed"}"#), Some(LiveEvent::Resumed));
    }

    #[test]
    fn reflected_input_audio_on_a_sideband_is_ignored() {
        // The sideband reflects the caller's audio; the app already has it.
        assert!(decode(r#"{"type":"session.input_audio.append","audio":"AAAA"}"#).is_none());
    }
}
