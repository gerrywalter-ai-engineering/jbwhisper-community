//! A fake interview, for developing the Android app.
//!
//! Developing the mobile mirror against a real interview is impractical: it
//! needs live audio, a provider connection, billable tokens, and a second
//! person talking. Worse, the cases that break a mirror are the rare ones — a
//! socket dropped mid-answer, two overlapping questions, a transcription
//! session that fails and reconnects — and you cannot summon those on demand.
//!
//! This serves the **same listener** the desktop does, from the same
//! `bridge::server`, with the same certificate pinning and the same frames. It
//! only replaces where the frames come from: a script, rather than an
//! interview.
//!
//! Written in Rust rather than as the Node tool `SIMULATOR.md` first described,
//! for three reasons that all point the same way:
//!
//! * **No protocol drift is possible.** It imports `bridge::protocol`, so a
//!   frame that changed shape breaks this at compile time.
//! * **It exercises the real server.** A Node reimplementation would test the
//!   phone against a second implementation of the thing the phone will actually
//!   talk to, which is the bug this is meant to catch, not cause.
//! * **The certificate problem disappears.** `bridge::identity` already mints
//!   one; Node has no way to create a self-signed certificate without either a
//!   new dependency or a hand-rolled ASN.1 writer.
//!
//! ```text
//! cargo run --bin mirror-sim
//! cargo run --bin mirror-sim -- --scenario overlap --speed 3
//! cargo run --bin mirror-sim -- --host 10.0.2.2      # Android emulator
//! ```

use std::sync::{Arc, Mutex};
use std::time::Duration;

use sb_interviewer_lib::bridge::identity;
use sb_interviewer_lib::bridge::pairing::{IssuedDevice, PendingPairing, Registry};
use sb_interviewer_lib::bridge::protocol::{
    AnswerDelta, AnswerDone, AnswerError, AnswerStarted, Frame, SessionStateFrame, Source, State,
    SttFinal, SttPartial, SttStatus, Variant,
};
use sb_interviewer_lib::bridge::{server, Fanout, Host, PairedDevice};
use sb_interviewer_lib::error::Result;

/// A desktop, as far as the listener is concerned.
#[derive(Debug)]
struct SimHost {
    fanout: Fanout,
    registry: Mutex<Registry>,
    pending: Mutex<Option<PendingPairing>>,
    fingerprint: String,
}

impl Host for SimHost {
    fn pair(&self, presented: &str, label: &str) -> Result<IssuedDevice> {
        let mut pending = self.pending.lock().expect("pairing lock");
        let code = pending.take().ok_or_else(|| {
            sb_interviewer_lib::error::AppError::validation("no pairing code is showing")
        })?;
        let issued = self.registry.lock().expect("registry lock").pair(
            &code,
            presented,
            label,
            std::time::SystemTime::now(),
        )?;
        println!("  paired: {} ({})", issued.device.label, issued.device.id);
        // A simulator that made you re-show a code after every pairing would
        // be tedious to develop against, so a fresh one replaces it at once.
        *pending = PendingPairing::issue(&self.fingerprint).ok();
        Ok(issued)
    }

    fn authenticate(&self, token: &str) -> Option<PairedDevice> {
        self.registry
            .lock()
            .expect("registry lock")
            .authenticate(token, &self.fingerprint)
            .cloned()
    }

    fn note_seen(&self, _device_id: &str) {}

    fn fanout(&self) -> &Fanout {
        &self.fanout
    }
}

/// One scripted step: a frame, and how long to wait before the next.
struct Step {
    frame: Frame,
    after: Duration,
}

fn step(frame: Frame, millis: u64) -> Step {
    Step {
        frame,
        after: Duration::from_millis(millis),
    }
}

fn partial(text: &str, source: Source) -> Frame {
    Frame::SttPartial(SttPartial {
        source,
        text: text.to_owned(),
        started_at_ms: 0,
        received_at_ms: 0,
        speaker: None,
        overlap_group: None,
        attribution_pending: false,
        attribution_revision: 0,
    })
}

fn committed(id: u64, text: &str, source: Source) -> Frame {
    Frame::SttFinal(SttFinal {
        id,
        source,
        text: text.to_owned(),
        started_at_ms: 0,
        ended_at_ms: 0,
        speaker: None,
        overlap_group: None,
        attribution_pending: false,
        attribution_revision: 0,
    })
}

fn status(state: State) -> Frame {
    Frame::SttStatus(SttStatus {
        source: Source::System,
        state,
        message: None,
    })
}

fn started(version: u64, question: &str, grounded: bool, variant: Variant) -> Frame {
    Frame::AnswerStarted(AnswerStarted {
        version,
        variant,
        question: question.to_owned(),
        answer_mode: if grounded {
            "rag_dominant"
        } else {
            "model_only"
        }
        .to_owned(),
        grounded,
    })
}

fn delta(version: u64, text: &str, variant: Variant) -> Frame {
    Frame::AnswerDelta(AnswerDelta {
        version,
        variant,
        text: text.to_owned(),
    })
}

fn done(version: u64, text: &str, variant: Variant) -> Frame {
    Frame::AnswerDone(AnswerDone {
        version,
        variant,
        text: text.to_owned(),
    })
}

fn failed(version: u64, message: &str) -> Frame {
    Frame::AnswerError(AnswerError {
        version,
        variant: Variant::Original,
        message: message.to_owned(),
    })
}

fn reading(version: u64, speaker: Option<&str>, interviewers: u32, question: &str) -> Frame {
    Frame::SessionState(SessionStateFrame {
        version,
        current_speaker: speaker.map(str::to_owned),
        interviewer_count: interviewers,
        question_status: "answering".to_owned(),
        active_question: Some(question.to_owned()),
    })
}

/// Type an answer out the way a model streams one: in fragments, not at once.
fn stream(steps: &mut Vec<Step>, version: u64, text: &str, variant: Variant) {
    let mut buffer = String::new();
    for word in text.split_inclusive(' ') {
        buffer.push_str(word);
        steps.push(step(delta(version, word, variant), 45));
    }
    steps.push(step(done(version, &buffer, variant), 400));
}

/// Ask a question one partial at a time, then commit it.
fn ask(steps: &mut Vec<Step>, id: u64, question: &str, source: Source) {
    let mut spoken = String::new();
    for word in question.split_inclusive(' ') {
        spoken.push_str(word);
        steps.push(step(partial(&spoken, source), 90));
    }
    steps.push(step(committed(id, question, source), 250));
}

fn scenario(name: &str) -> Vec<Step> {
    let mut steps = vec![step(status(State::Ready), 400)];

    match name {
        // One interviewer, ordinary questions, grounded answers.
        "normal" => {
            for (index, (question, answer)) in [
                (
                    "Tell me about a time you debugged something hard.",
                    "The build was dying with no diagnostic at all. It turned out the page file could not grow because the target directory had filled the disk, so the linker was being killed mid-run. ",
                ),
                (
                    "How would you scale the ingestion pipeline?",
                    "Load shed at the edge first, then rate limit per tenant, and only then think about sharding. Most of the pain is in the tail, not the mean. ",
                ),
            ]
            .into_iter()
            .enumerate()
            {
                let version = index as u64 + 1;
                ask(&mut steps, version, question, Source::System);
                steps.push(step(reading(version, Some("Marcus"), 1, question), 200));
                steps.push(step(started(version, question, true, Variant::Original), 300));
                stream(&mut steps, version, answer, Variant::Original);
            }
        }

        // Two interviewers. The ticker must say which one is speaking.
        "panel" => {
            ask(&mut steps, 1, "Marcus here. What owns the retry budget?", Source::System);
            steps.push(step(reading(1, Some("Marcus"), 1, "retry budget"), 200));
            steps.push(step(started(1, "What owns the retry budget?", true, Variant::Original), 200));
            stream(&mut steps, 1, "The caller owns it, and it is spent, never refilled by a downstream. ", Variant::Original);

            ask(&mut steps, 2, "This is Priya. And when it runs out?", Source::System);
            steps.push(step(reading(2, Some("Priya"), 2, "budget exhaustion"), 200));
            steps.push(step(started(2, "And when it runs out?", true, Variant::Original), 200));
            stream(&mut steps, 2, "The request fails fast and says so, rather than queueing behind a retry that cannot happen. ", Variant::Original);
        }

        // A second question arrives while the first answer is still streaming.
        // The one to watch: no splicing, and the superseded block says so.
        "overlap" => {
            ask(&mut steps, 1, "How do you test a distributed system?", Source::System);
            steps.push(step(started(1, "How do you test a distributed system?", false, Variant::Original), 200));
            for word in "You start from the failure you are afraid of and work backwards to the ".split_inclusive(' ') {
                steps.push(step(delta(1, word, Variant::Original), 60));
            }
            // Interrupted mid-sentence.
            ask(&mut steps, 2, "Sorry, actually -- what about clock skew?", Source::System);
            steps.push(step(started(2, "What about clock skew?", false, Variant::Original), 150));
            steps.push(step(failed(1, "superseded by a newer question"), 100));
            stream(&mut steps, 2, "Assume it exists and never order events by wall clock. Use a logical clock, or accept that two machines will disagree about what happened first. ", Variant::Original);
        }

        // Both variants of the same answer, interleaved.
        "grounded" => {
            ask(&mut steps, 1, "What did you actually ship at your last job?", Source::System);
            steps.push(step(started(1, "What did you actually ship?", false, Variant::Original), 200));
            steps.push(step(started(1, "What did you actually ship?", true, Variant::Grounded), 50));
            for (original, grounded) in [
                ("I worked on ", "Your notes say you led "),
                ("a data platform ", "the ingestion rewrite "),
                ("for a while. ", "over two quarters. "),
            ] {
                steps.push(step(delta(1, original, Variant::Original), 120));
                steps.push(step(delta(1, grounded, Variant::Grounded), 120));
            }
            steps.push(step(done(1, "I worked on a data platform for a while. ", Variant::Original), 100));
            steps.push(step(done(1, "Your notes say you led the ingestion rewrite over two quarters. ", Variant::Grounded), 600));
        }

        // A transcription failure, a recovery, and an answer that never lands.
        "failure" => {
            ask(&mut steps, 1, "Walk me through your approach to on-call.", Source::System);
            steps.push(step(partial("and the thing about pager fat", Source::System), 300));
            // The line must clear here rather than freezing mid-word.
            steps.push(step(status(State::Failed), 1_500));
            steps.push(step(status(State::Reconnecting), 1_200));
            steps.push(step(status(State::Ready), 600));
            steps.push(step(started(2, "What about escalation?", false, Variant::Original), 400));
            steps.push(step(failed(2, "provider unavailable"), 1_500));
        }

        other => {
            eprintln!("unknown scenario `{other}`; running `normal`");
            return scenario("normal");
        }
    }

    steps.push(step(status(State::Closed), 2_000));
    steps
}

/// The QR, as half-block characters, so pairing works from the terminal.
fn print_qr(payload: &str) {
    use qrcode::{EcLevel, QrCode};

    let Ok(code) = QrCode::with_error_correction_level(payload.as_bytes(), EcLevel::M) else {
        println!("  (could not render a QR; use the values above)");
        return;
    };
    let width = code.width();
    let dark: Vec<bool> = code
        .into_colors()
        .into_iter()
        .map(|colour| colour == qrcode::Color::Dark)
        .collect();

    // A quiet zone of two rows, and two module-rows per printed line.
    let at = |x: usize, y: usize| -> bool {
        y < width && dark.get(y * width + x).copied().unwrap_or(false)
    };

    println!();
    for _ in 0..2 {
        println!("  {}", " ".repeat(width + 4));
    }
    for y in (0..width).step_by(2) {
        let mut line = String::from("    ");
        for x in 0..width {
            line.push(match (at(x, y), at(x, y + 1)) {
                (true, true) => '\u{2588}',
                (true, false) => '\u{2580}',
                (false, true) => '\u{2584}',
                (false, false) => ' ',
            });
        }
        println!("  {line}");
    }
    println!();
}

struct Options {
    scenario: String,
    speed: f64,
    repeat: bool,
    host: Option<String>,
    port: u16,
}

fn parse_options() -> Options {
    let mut options = Options {
        scenario: "normal".to_owned(),
        speed: 1.0,
        repeat: false,
        host: None,
        port: sb_interviewer_lib::bridge::DEFAULT_PORT,
    };

    let mut args = std::env::args().skip(1);
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--scenario" => options.scenario = args.next().unwrap_or_default(),
            "--speed" => options.speed = args.next().and_then(|v| v.parse().ok()).unwrap_or(1.0),
            "--loop" => options.repeat = true,
            "--host" => options.host = args.next(),
            "--port" => {
                options.port = args
                    .next()
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(sb_interviewer_lib::bridge::DEFAULT_PORT);
            }
            "--help" | "-h" => {
                println!(
                    "mirror-sim -- a fake interview for developing the Android app\n\n\
                     --scenario <normal|panel|overlap|grounded|failure>\n\
                     --speed <n>     run the script n times faster\n\
                     --loop          start again when the script ends\n\
                     --host <addr>   address to advertise (10.0.2.2 for the emulator)\n\
                     --port <n>      default 7850"
                );
                std::process::exit(0);
            }
            other => eprintln!("ignoring unknown argument `{other}`"),
        }
    }
    options
}

/// The address a phone on the same network would use.
fn lan_address() -> String {
    sb_interviewer_lib::bridge::host::local_addresses()
        .first()
        .cloned()
        .unwrap_or_else(|| "127.0.0.1".to_owned())
}

#[tokio::main]
async fn main() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let options = parse_options();

    let advertised = options.host.clone().unwrap_or_else(lan_address);
    let identity = identity::mint("MIRROR-SIM", &[advertised.clone(), "127.0.0.1".to_owned()])
        .expect("mint a development identity");
    let fingerprint = identity.fingerprint().to_owned();

    let host = Arc::new(SimHost {
        fanout: Fanout::new(concat!(env!("CARGO_PKG_VERSION"), "-sim")),
        registry: Mutex::new(Registry::default()),
        pending: Mutex::new(PendingPairing::issue(&fingerprint).ok()),
        fingerprint: fingerprint.clone(),
    });
    // A simulator with the gate closed would only ever show "not authorised",
    // which is its own scenario rather than the default one.
    host.fanout.set_allowed(true, None);

    let token = host
        .pending
        .lock()
        .expect("pairing lock")
        .as_ref()
        .map(|pending| pending.token().to_owned())
        .unwrap_or_default();

    let payload = serde_json::json!({
        "v": 1,
        "h": advertised,
        "p": options.port,
        "f": fingerprint,
        "t": token,
        "n": "MIRROR-SIM",
    })
    .to_string();

    let acceptor = server::acceptor(&identity).expect("a TLS acceptor");
    let listener = tokio::net::TcpListener::bind(("0.0.0.0", options.port))
        .await
        .unwrap_or_else(|error| panic!("could not bind port {}: {error}", options.port));

    println!(
        "\n  mirror-sim -- scenario `{}` at {}x\n",
        options.scenario, options.speed
    );
    println!(
        "  LAN address (a real phone):   {advertised}:{}",
        options.port
    );
    println!("  Emulator address:             10.0.2.2:{}", options.port);
    println!("  Fingerprint:                  {fingerprint}");
    println!("  Pairing code:                 {token}");
    print_qr(&payload);
    println!("  Scan the code, or type the values above. Ctrl-C to stop.\n");

    let (_shutdown, shutdown_rx) = tokio::sync::oneshot::channel();
    let serving: Arc<dyn Host> = Arc::clone(&host) as Arc<dyn Host>;
    tokio::spawn(server::serve(serving, listener, acceptor, shutdown_rx));

    // Keep a usable pairing code on screen.
    //
    // A code lasts 120 seconds, which is right on the desktop -- it sits on a
    // screen that may be shared -- and wrong in a tool you develop against for
    // an hour. Without this, every attempt after the first two minutes fails
    // with "that code was already used or has expired", and the fix is to
    // restart the simulator, which mints a new identity and forces the phone to
    // pair from scratch anyway.
    //
    // So a fresh one is minted as the old one lapses, and printed. The window
    // is unchanged; there is simply always a live code.
    {
        let host = Arc::clone(&host);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(90)).await;
                let fresh = PendingPairing::issue(&host.fingerprint).ok();
                if let Some(pending) = &fresh {
                    println!("  new pairing code:             {}", pending.token());
                }
                *host.pending.lock().expect("pairing lock") = fresh;
            }
        });
    }

    let speed = if options.speed > 0.0 {
        options.speed
    } else {
        1.0
    };
    loop {
        for Step { frame, after } in scenario(&options.scenario) {
            host.fanout.publish(frame);
            tokio::time::sleep(Duration::from_secs_f64(after.as_secs_f64() / speed)).await;
        }
        if !options.repeat {
            println!("  the script has finished; phones stay connected. Ctrl-C to stop.");
            std::future::pending::<()>().await;
        }
        println!("  --- starting again ---");
        host.fanout.restart();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(name: &str) -> Vec<Frame> {
        scenario(name).into_iter().map(|step| step.frame).collect()
    }

    #[test]
    fn every_named_scenario_produces_a_script() {
        for name in ["normal", "panel", "overlap", "grounded", "failure"] {
            assert!(frames(name).len() > 5, "{name} is empty");
        }
    }

    #[test]
    fn an_unknown_scenario_falls_back_rather_than_panicking() {
        // Typing a scenario name wrongly should cost a warning, not a crash
        // in the middle of a demo.
        assert_eq!(frames("nonsense").len(), frames("normal").len());
    }

    #[test]
    fn the_overlap_scenario_actually_overlaps() {
        // Its whole purpose: a second answer starts while the first is still
        // streaming, and the first is then cut off by the backend's own
        // wording. Without both, it is not testing what it claims to.
        let frames = frames("overlap");
        let second_started = frames
            .iter()
            .position(
                |frame| matches!(frame, Frame::AnswerStarted(started) if started.version == 2),
            )
            .expect("a second answer");
        let first_cut_off = frames
            .iter()
            .position(|frame| matches!(frame, Frame::AnswerError(failure) if failure.version == 1))
            .expect("the first answer being cut off");

        assert!(
            second_started < first_cut_off,
            "the answers did not overlap"
        );
        assert!(frames.iter().any(|frame| matches!(
            frame,
            Frame::AnswerError(failure) if failure.message.contains("superseded")
        )));
    }

    #[test]
    fn the_failure_scenario_leaves_a_partial_hanging_before_the_socket_dies() {
        // The case the ticker must handle: a half-spoken line, then a dead
        // socket. If the script committed the line first, it would prove
        // nothing.
        let frames = frames("failure");
        let partial_at = frames
            .iter()
            .position(|frame| matches!(frame, Frame::SttPartial(_)))
            .expect("a partial");
        let failed_at = frames
            .iter()
            .position(
                |frame| matches!(frame, Frame::SttStatus(status) if status.state == State::Failed),
            )
            .expect("a failure");

        assert!(partial_at < failed_at);
    }

    #[test]
    fn the_grounded_scenario_streams_both_variants() {
        let frames = frames("grounded");
        for variant in [Variant::Original, Variant::Grounded] {
            assert!(
                frames.iter().any(|frame| matches!(
                    frame,
                    Frame::AnswerDelta(delta) if delta.variant == variant
                )),
                "{variant:?} never streamed"
            );
        }
    }

    #[test]
    fn the_panel_scenario_names_two_interviewers() {
        let speakers: Vec<String> = frames("panel")
            .iter()
            .filter_map(|frame| match frame {
                Frame::SessionState(state) => state.current_speaker.clone(),
                _ => None,
            })
            .collect();
        assert!(speakers.contains(&"Marcus".to_owned()));
        assert!(speakers.contains(&"Priya".to_owned()));
    }

    #[test]
    fn a_streamed_answer_is_delivered_in_fragments_then_completed() {
        // One burst would not exercise the thing the overlay is built around.
        let mut steps = Vec::new();
        stream(&mut steps, 1, "one two three ", Variant::Original);

        let deltas = steps
            .iter()
            .filter(|step| matches!(step.frame, Frame::AnswerDelta(_)))
            .count();
        assert_eq!(deltas, 3);
        assert!(matches!(
            steps.last().map(|step| &step.frame),
            Some(Frame::AnswerDone(_))
        ));
    }

    #[test]
    fn a_completed_answer_says_what_the_fragments_spelled() {
        // `done` replaces the accumulated text, so a mismatch here would make
        // the answer visibly rewrite itself at the end.
        let mut steps = Vec::new();
        stream(&mut steps, 1, "Load shed first. ", Variant::Original);
        match steps.last().map(|step| &step.frame) {
            Some(Frame::AnswerDone(done)) => assert_eq!(done.text, "Load shed first. "),
            other => panic!("expected a done frame, got {other:?}"),
        }
    }
}
