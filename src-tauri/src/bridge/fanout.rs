//! Sequencing, replay and the compliance gate.
//!
//! Everything a phone sees passes through here. Three properties matter, and
//! each is a design choice rather than an implementation detail:
//!
//! **The interview path never waits on a phone.** `publish` is synchronous and
//! cannot block: it takes a lock it holds for microseconds and pushes into a
//! `broadcast` channel that drops for slow receivers rather than applying
//! backpressure. A phone on bad Wi-Fi must not be able to slow down the
//! generation of an answer somebody is waiting to read aloud.
//!
//! **A client never renders across a gap it cannot prove is contiguous.** Every
//! frame carries a sequence number. A reconnecting client names the last one it
//! folded; if it is still in the ring and the run matches, it gets exactly the
//! missing tail, and otherwise it gets a snapshot and throws its view away.
//!
//! **A snapshot is frames, not derived state.** The answer-block lifecycle has
//! asymmetries that are easy to reimplement wrongly — a grounded start never
//! creates a block, an error does — so this module does not implement them. It
//! keeps a journal of the frames that still matter and replays them; the client
//! folds them with the reducer it already uses live. The only state kept here
//! is a per-version text buffer, which is a string append, not a lifecycle.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::broadcast;

use crate::bridge::protocol::{
    AnswerDelta, Bye, ByeReason, Empty, Envelope, Frame, Hello, Snapshot, Source, Variant,
    PROTOCOL_VERSION, REPLAY_RING,
};
use crate::bridge::redact;

/// How many frames one connection may fall behind before it is dropped.
///
/// A client that cannot keep up is disconnected, not waited for. See the module
/// comment: the alternative is letting a phone slow the interview.
const CHANNEL_DEPTH: usize = 256;

/// Committed lines kept for a snapshot, matching the ticker's own history bound.
const SNAPSHOT_FINALS: usize = 60;

/// Answers kept for a snapshot, matching the overlay's `KEPT`.
const SNAPSHOT_ANSWERS: usize = 6;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// What a reconnecting client gets.
#[derive(Debug)]
pub enum Resume {
    /// Exactly the frames it missed, in order.
    Replay(Vec<Envelope>),
    /// The gap could not be bridged. Rebuild from this and discard what you had.
    Snapshot(Envelope),
}

/// The frames still needed to rebuild one answer.
///
/// Deltas are coalesced into one string rather than kept individually: an
/// answer arrives as hundreds of fragments, and replaying them all would make a
/// snapshot larger than the interview.
#[derive(Debug, Default)]
struct AnswerJournal {
    started: Option<Frame>,
    grounded_started: Option<Frame>,
    text: String,
    grounded_text: String,
    terminal: Option<Frame>,
    grounded_terminal: Option<Frame>,
}

#[derive(Debug)]
struct Inner {
    run_id: String,
    seq: u64,
    ring: VecDeque<Envelope>,
    /// False when the compliance gate refuses `MirrorSession`.
    allowed: bool,
    denied_reason: Option<String>,

    // The journal a snapshot is built from.
    statuses: HashMap<String, Frame>,
    partials: HashMap<String, Frame>,
    finals: VecDeque<Frame>,
    session_state: Option<Frame>,
    answers: BTreeMap<u64, AnswerJournal>,
}

impl Inner {
    fn remember(&mut self, frame: &Frame) {
        match frame {
            Frame::SttStatus(status) => {
                self.statuses
                    .insert(source_key(status.source), frame.clone());
                // A dead socket clears its own line, so a partial kept from
                // before it died must not survive into a snapshot. The client
                // applies the same rule live; this keeps the two agreeing.
                if matches!(
                    status.state,
                    crate::bridge::protocol::State::Failed
                        | crate::bridge::protocol::State::Reconnecting
                        | crate::bridge::protocol::State::Closed
                ) {
                    self.partials.remove(&source_key(status.source));
                }
            }
            Frame::SttPartial(partial) => {
                self.partials
                    .insert(source_key(partial.source), frame.clone());
            }
            Frame::SttFinal(segment) => {
                // A final supersedes the partial it came from.
                self.partials.remove(&source_key(segment.source));
                self.finals.push_back(frame.clone());
                while self.finals.len() > SNAPSHOT_FINALS {
                    self.finals.pop_front();
                }
            }
            Frame::SttAttribution(segment) => {
                for remembered in &mut self.finals {
                    let matches_segment = matches!(remembered, Frame::SttFinal(existing) if existing.id == segment.id);
                    if matches_segment {
                        *remembered = Frame::SttFinal(segment.clone());
                        break;
                    }
                }
            }
            Frame::SessionState(_) => self.session_state = Some(frame.clone()),
            Frame::AnswerStarted(started) => {
                let journal = self.answers.entry(started.version).or_default();
                if started.variant == Variant::Grounded {
                    journal.grounded_started = Some(frame.clone());
                    journal.grounded_text.clear();
                    journal.grounded_terminal = None;
                } else {
                    *journal = AnswerJournal {
                        started: Some(frame.clone()),
                        ..AnswerJournal::default()
                    };
                }
                self.trim_answers();
            }
            Frame::AnswerDelta(delta) => {
                if let Some(journal) = self.answers.get_mut(&delta.version) {
                    if delta.variant == Variant::Grounded {
                        journal.grounded_text.push_str(&delta.text);
                    } else {
                        journal.text.push_str(&delta.text);
                    }
                }
            }
            Frame::AnswerDone(done) => {
                let journal = self.answers.entry(done.version).or_default();
                if done.variant == Variant::Grounded {
                    journal.grounded_terminal = Some(frame.clone());
                } else {
                    journal.terminal = Some(frame.clone());
                }
                self.trim_answers();
            }
            Frame::AnswerError(failure) => {
                // An error may be the first thing seen for a version: a run
                // that failed before it wrote anything still has to be visible,
                // or a blank overlay reads as "still thinking".
                let journal = self.answers.entry(failure.version).or_default();
                if failure.variant == Variant::Grounded {
                    journal.grounded_terminal = Some(frame.clone());
                } else {
                    journal.terminal = Some(frame.clone());
                }
                self.trim_answers();
            }
            Frame::Hello(_)
            | Frame::Snapshot(_)
            | Frame::Bye(_)
            | Frame::Ping(_)
            | Frame::Pong(_) => {}
        }
    }

    fn trim_answers(&mut self) {
        while self.answers.len() > SNAPSHOT_ANSWERS {
            let Some(oldest) = self.answers.keys().next().copied() else {
                break;
            };
            self.answers.remove(&oldest);
        }
    }

    /// The frames that rebuild the current view, in the order they must fold.
    fn snapshot_frames(&self) -> Vec<Frame> {
        let mut frames = Vec::new();

        // Status first: it decides whether a line may be shown at all.
        let mut statuses: Vec<_> = self.statuses.iter().collect();
        statuses.sort_by(|left, right| left.0.cmp(right.0));
        frames.extend(statuses.into_iter().map(|(_, frame)| frame.clone()));

        frames.extend(self.finals.iter().cloned());

        let mut partials: Vec<_> = self.partials.iter().collect();
        partials.sort_by(|left, right| left.0.cmp(right.0));
        frames.extend(partials.into_iter().map(|(_, frame)| frame.clone()));

        if let Some(state) = &self.session_state {
            frames.push(state.clone());
        }

        // Oldest answer first, so the stack rebuilds in the order it grew.
        for (version, journal) in &self.answers {
            if let Some(started) = &journal.started {
                frames.push(started.clone());
            }
            if !journal.text.is_empty() {
                frames.push(Frame::AnswerDelta(AnswerDelta {
                    version: *version,
                    variant: Variant::Original,
                    text: journal.text.clone(),
                }));
            }
            if let Some(started) = &journal.grounded_started {
                frames.push(started.clone());
            }
            if !journal.grounded_text.is_empty() {
                frames.push(Frame::AnswerDelta(AnswerDelta {
                    version: *version,
                    variant: Variant::Grounded,
                    text: journal.grounded_text.clone(),
                }));
            }
            // Terminals last: `done` replaces the accumulated text with what
            // the model stands behind, and `error` may mark the block
            // superseded. Either before its own deltas would be undone by them.
            if let Some(terminal) = &journal.grounded_terminal {
                frames.push(terminal.clone());
            }
            if let Some(terminal) = &journal.terminal {
                frames.push(terminal.clone());
            }
        }

        frames
    }
}

fn source_key(source: Source) -> String {
    match source {
        Source::System => "system",
        Source::Microphone => "microphone",
        Source::Aux => "aux",
    }
    .to_owned()
}

/// The bridge's publisher.
#[derive(Debug)]
pub struct Fanout {
    inner: Mutex<Inner>,
    sender: broadcast::Sender<Envelope>,
    app_version: String,
}

impl Fanout {
    pub fn new(app_version: impl Into<String>) -> Self {
        let (sender, _) = broadcast::channel(CHANNEL_DEPTH);
        Self {
            inner: Mutex::new(Inner {
                // A fresh identifier per run, so a client can tell a restarted
                // server from a gap in a running one.
                run_id: new_run_id(),
                seq: 0,
                ring: VecDeque::with_capacity(REPLAY_RING),
                allowed: false,
                denied_reason: Some("the mirror has not been authorised yet".to_owned()),
                statuses: HashMap::new(),
                partials: HashMap::new(),
                finals: VecDeque::new(),
                session_state: None,
                answers: BTreeMap::new(),
            }),
            sender,
            app_version: app_version.into(),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Envelope> {
        self.sender.subscribe()
    }

    pub fn run_id(&self) -> String {
        self.lock().run_id.clone()
    }

    /// Poisoned locks are not survivable state here, and the alternative --
    /// silently dropping frames -- would present as a phone that stopped
    /// updating for no visible reason.
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Record what the compliance gate decided.
    ///
    /// Denial is not a disconnection: a `hello` still says so, because a phone
    /// showing "this session is not authorised to mirror" is a better failure
    /// than one showing nothing.
    pub fn set_allowed(&self, allowed: bool, reason: Option<String>) {
        let mut inner = self.lock();
        inner.allowed = allowed;
        inner.denied_reason = reason;
    }

    pub fn is_allowed(&self) -> bool {
        self.lock().allowed
    }

    /// Start a new run: new identifier, sequence back to zero, journal cleared.
    pub fn restart(&self) {
        let mut inner = self.lock();
        inner.run_id = new_run_id();
        inner.seq = 0;
        inner.ring.clear();
        inner.statuses.clear();
        inner.partials.clear();
        inner.finals.clear();
        inner.session_state = None;
        inner.answers.clear();
    }

    /// Publish a desktop event, if the mirror carries it.
    ///
    /// Returns whether anything went out, which is what the caller logs. Called
    /// from a Tauri event handler on the interview's own thread, so it does no
    /// I/O and never awaits.
    pub fn publish_event(&self, event: &str, payload: &str) -> bool {
        let Some(frame) = redact::frame_for(event, payload) else {
            return false;
        };
        self.publish(frame).is_some()
    }

    /// Publish one frame. Returns the envelope it was given, or nothing when
    /// the gate withheld it.
    pub fn publish(&self, frame: Frame) -> Option<Envelope> {
        let mut inner = self.lock();

        // The gate. A denied session emits no content frame at all -- not a
        // truncated one, not an empty one.
        if frame.is_content() && !inner.allowed {
            return None;
        }

        inner.seq += 1;
        let envelope = Envelope::new(inner.seq, now_ms(), frame.clone());

        inner.remember(&frame);
        inner.ring.push_back(envelope.clone());
        while inner.ring.len() > REPLAY_RING {
            inner.ring.pop_front();
        }
        drop(inner);

        // Fails only when nobody is listening, which is the ordinary case.
        let _ = self.sender.send(envelope.clone());
        Some(envelope)
    }

    /// The greeting, which is the first thing on every connection.
    pub fn hello(&self, device_label: &str) -> Frame {
        let inner = self.lock();
        Frame::Hello(Hello {
            run_id: inner.run_id.clone(),
            app_version: self.app_version.clone(),
            protocol: PROTOCOL_VERSION,
            device_label: device_label.to_owned(),
            mirroring_allowed: inner.allowed,
            denied_reason: inner.denied_reason.clone(),
        })
    }

    /// A snapshot envelope carrying the current view.
    ///
    /// It takes the current sequence number rather than a new one: it describes
    /// the stream up to that point rather than being an event in it, so a
    /// client that folds it is exactly caught up.
    pub fn snapshot(&self) -> Envelope {
        let inner = self.lock();
        let frames = if inner.allowed {
            inner.snapshot_frames()
        } else {
            Vec::new()
        };
        Envelope::new(inner.seq, now_ms(), Frame::Snapshot(Snapshot { frames }))
    }

    /// What to send a client reconnecting from `since`.
    ///
    /// A replay is offered only when the run matches *and* the next frame it
    /// needs is still in the ring. Anything else is a snapshot, because a view
    /// built across an unproven gap is worse than one rebuilt from scratch.
    pub fn resume(&self, run_id: Option<&str>, since: Option<u64>) -> Resume {
        let inner = self.lock();

        let (Some(run_id), Some(since)) = (run_id, since) else {
            drop(inner);
            return Resume::Snapshot(self.snapshot());
        };
        if run_id != inner.run_id {
            drop(inner);
            return Resume::Snapshot(self.snapshot());
        }
        if since == inner.seq {
            return Resume::Replay(Vec::new());
        }
        let oldest = inner.ring.front().map(|envelope| envelope.seq);
        let bridgeable = oldest.is_some_and(|oldest| oldest <= since + 1);
        if !bridgeable {
            drop(inner);
            return Resume::Snapshot(self.snapshot());
        }

        Resume::Replay(
            inner
                .ring
                .iter()
                .filter(|envelope| envelope.seq > since)
                .cloned()
                .collect(),
        )
    }

    /// A goodbye, numbered like everything else so a client can tell whether it
    /// missed anything before it.
    pub fn bye(&self, reason: ByeReason) -> Envelope {
        let mut inner = self.lock();
        inner.seq += 1;
        Envelope::new(inner.seq, now_ms(), Frame::Bye(Bye { reason }))
    }

    pub fn ping(&self) -> Envelope {
        let mut inner = self.lock();
        inner.seq += 1;
        Envelope::new(inner.seq, now_ms(), Frame::Ping(Empty {}))
    }
}

fn new_run_id() -> String {
    use base64::Engine as _;
    use ring::rand::SecureRandom as _;

    let mut bytes = [0u8; 9];
    // A run identifier is not a secret; failing to get randomness for one is
    // not worth refusing to start a mirror over. The clock distinguishes runs
    // well enough as a fallback.
    if ring::rand::SystemRandom::new().fill(&mut bytes).is_err() {
        return format!("run-{}", now_ms());
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::protocol::{
        AnswerError, AnswerStarted, SessionStateFrame, State, SttFinal, SttPartial, SttStatus,
    };

    fn allowed() -> Fanout {
        let fanout = Fanout::new("0.1.0");
        fanout.set_allowed(true, None);
        fanout
    }

    fn partial(text: &str) -> Frame {
        Frame::SttPartial(SttPartial {
            source: Source::System,
            text: text.to_owned(),
            started_at_ms: 0,
            received_at_ms: 0,
            speaker: None,
            overlap_group: None,
            attribution_pending: false,
            attribution_revision: 0,
        })
    }

    fn final_(id: u64, text: &str) -> Frame {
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

    fn started(version: u64, variant: Variant) -> Frame {
        Frame::AnswerStarted(AnswerStarted {
            version,
            variant,
            question: format!("question {version}"),
            answer_mode: "hybrid".to_owned(),
            grounded: true,
        })
    }

    fn delta(version: u64, variant: Variant, text: &str) -> Frame {
        Frame::AnswerDelta(AnswerDelta {
            version,
            variant,
            text: text.to_owned(),
        })
    }

    fn status(state: State) -> Frame {
        Frame::SttStatus(SttStatus {
            source: Source::System,
            state,
            message: None,
        })
    }

    fn snapshot_frames(fanout: &Fanout) -> Vec<Frame> {
        match fanout.snapshot().frame {
            Frame::Snapshot(snapshot) => snapshot.frames,
            other => panic!("not a snapshot: {other:?}"),
        }
    }

    #[test]
    fn sequence_numbers_start_at_one_and_never_repeat() {
        let fanout = allowed();
        let first = fanout.publish(partial("a")).expect("published");
        let second = fanout.publish(partial("b")).expect("published");
        assert_eq!(first.seq, 1);
        assert_eq!(second.seq, 2);
    }

    #[test]
    fn a_denied_gate_emits_no_content_at_all() {
        // Not a truncated frame, not an empty one. Nothing.
        let fanout = Fanout::new("0.1.0");
        assert!(fanout.publish(partial("secret")).is_none());
        assert!(fanout.publish(final_(1, "secret")).is_none());
        assert!(fanout.publish(started(1, Variant::Original)).is_none());
        assert!(fanout
            .publish(Frame::SessionState(SessionStateFrame {
                version: 1,
                current_speaker: None,
                interviewer_count: 1,
                question_status: "asked".to_owned(),
                active_question: None,
            }))
            .is_none());
    }

    #[test]
    fn a_denied_gate_still_says_hello_and_says_why() {
        // A phone showing "not authorised" is a better failure than one
        // showing nothing at all.
        let fanout = Fanout::new("0.1.0");
        fanout.set_allowed(false, Some("no session authorisation".to_owned()));
        match fanout.hello("Pixel 8") {
            Frame::Hello(hello) => {
                assert!(!hello.mirroring_allowed);
                assert_eq!(
                    hello.denied_reason.as_deref(),
                    Some("no session authorisation")
                );
            }
            other => panic!("not a hello: {other:?}"),
        }
    }

    #[test]
    fn a_denied_gate_snapshots_nothing() {
        let fanout = allowed();
        fanout.publish(final_(1, "said out loud"));
        fanout.set_allowed(false, Some("revoked mid-session".to_owned()));

        assert!(snapshot_frames(&fanout).is_empty());
    }

    #[test]
    fn heartbeats_and_goodbyes_pass_a_denied_gate() {
        // They carry no interview content, and a client that cannot hear a
        // goodbye has to time out instead.
        let fanout = Fanout::new("0.1.0");
        assert!(fanout.publish(Frame::Ping(Empty {})).is_some());
        assert!(fanout
            .publish(Frame::Bye(Bye {
                reason: ByeReason::NotAuthorised
            }))
            .is_some());
    }

    #[test]
    fn a_reconnect_inside_the_ring_replays_exactly_what_was_missed() {
        let fanout = allowed();
        let run = fanout.run_id();
        for index in 0..10 {
            fanout.publish(final_(index, "line"));
        }

        match fanout.resume(Some(&run), Some(7)) {
            Resume::Replay(frames) => {
                assert_eq!(
                    frames
                        .iter()
                        .map(|envelope| envelope.seq)
                        .collect::<Vec<_>>(),
                    vec![8, 9, 10]
                );
            }
            Resume::Snapshot(_) => panic!("a bridgeable gap must replay"),
        }
    }

    #[test]
    fn a_client_that_missed_nothing_gets_nothing() {
        let fanout = allowed();
        let run = fanout.run_id();
        fanout.publish(final_(1, "line"));

        match fanout.resume(Some(&run), Some(1)) {
            Resume::Replay(frames) => assert!(frames.is_empty()),
            Resume::Snapshot(_) => panic!("nothing was missed"),
        }
    }

    #[test]
    fn a_gap_wider_than_the_ring_gets_a_snapshot() {
        // A view built across an unproven gap is worse than one rebuilt.
        let fanout = allowed();
        let run = fanout.run_id();
        for index in 0..(REPLAY_RING as u64 + 50) {
            fanout.publish(final_(index, "line"));
        }

        assert!(matches!(
            fanout.resume(Some(&run), Some(1)),
            Resume::Snapshot(_)
        ));
    }

    #[test]
    fn a_different_run_gets_a_snapshot_however_recent_the_sequence() {
        // A restarted server counts from zero again. Replaying into a view
        // built from the previous run would splice two interviews together.
        let fanout = allowed();
        fanout.publish(final_(1, "line"));

        assert!(matches!(
            fanout.resume(Some("some-other-run"), Some(1)),
            Resume::Snapshot(_)
        ));
    }

    #[test]
    fn a_first_connection_gets_a_snapshot() {
        let fanout = allowed();
        assert!(matches!(fanout.resume(None, None), Resume::Snapshot(_)));
    }

    #[test]
    fn restarting_changes_the_run_and_clears_the_view() {
        let fanout = allowed();
        let before = fanout.run_id();
        fanout.publish(final_(1, "line"));
        fanout.restart();

        assert_ne!(fanout.run_id(), before);
        assert!(snapshot_frames(&fanout).is_empty());
        assert_eq!(fanout.publish(partial("a")).expect("published").seq, 1);
    }

    #[test]
    fn a_snapshot_coalesces_an_answer_into_one_delta() {
        // An answer arrives as hundreds of fragments. Replaying them all would
        // make a snapshot larger than the interview.
        let fanout = allowed();
        fanout.publish(started(1, Variant::Original));
        for word in ["Load ", "shed ", "first."] {
            fanout.publish(delta(1, Variant::Original, word));
        }

        let frames = snapshot_frames(&fanout);
        let deltas: Vec<_> = frames
            .iter()
            .filter_map(|frame| match frame {
                Frame::AnswerDelta(delta) => Some(delta.text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["Load shed first."]);
    }

    #[test]
    fn a_snapshot_keeps_the_two_variants_apart() {
        let fanout = allowed();
        fanout.publish(started(1, Variant::Original));
        fanout.publish(delta(1, Variant::Original, "from memory"));
        fanout.publish(started(1, Variant::Grounded));
        fanout.publish(delta(1, Variant::Grounded, "from your notes"));

        let frames = snapshot_frames(&fanout);
        let texts: Vec<_> = frames
            .iter()
            .filter_map(|frame| match frame {
                Frame::AnswerDelta(delta) => Some((delta.variant, delta.text.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            texts,
            vec![
                (Variant::Original, "from memory".to_owned()),
                (Variant::Grounded, "from your notes".to_owned())
            ]
        );
    }

    #[test]
    fn a_terminal_frame_comes_after_the_deltas_it_replaces() {
        // `done` carries the completed text, which replaces the accumulated
        // fragments. Folded before them, the fragments would undo it.
        let fanout = allowed();
        fanout.publish(started(1, Variant::Original));
        fanout.publish(delta(1, Variant::Original, "partial wor"));
        fanout.publish(Frame::AnswerDone(crate::bridge::protocol::AnswerDone {
            version: 1,
            variant: Variant::Original,
            text: "partial words.".to_owned(),
        }));

        let frames = snapshot_frames(&fanout);
        let delta_at = frames
            .iter()
            .position(|frame| matches!(frame, Frame::AnswerDelta(_)));
        let done_at = frames
            .iter()
            .position(|frame| matches!(frame, Frame::AnswerDone(_)));
        assert!(delta_at < done_at, "{frames:?}");
    }

    #[test]
    fn a_snapshot_keeps_only_the_newest_six_answers() {
        let fanout = allowed();
        for version in 1..=10 {
            fanout.publish(started(version, Variant::Original));
        }

        let versions: Vec<_> = snapshot_frames(&fanout)
            .iter()
            .filter_map(|frame| match frame {
                Frame::AnswerStarted(started) => Some(started.version),
                _ => None,
            })
            .collect();
        assert_eq!(versions, vec![5, 6, 7, 8, 9, 10]);
    }

    #[test]
    fn an_answer_that_failed_before_writing_survives_into_a_snapshot() {
        // A blank overlay reads as "still thinking", which is the worst thing
        // to believe while somebody waits for you to speak.
        let fanout = allowed();
        fanout.publish(Frame::AnswerError(AnswerError {
            version: 3,
            variant: Variant::Original,
            message: "no provider".to_owned(),
        }));

        let frames = snapshot_frames(&fanout);
        assert!(frames
            .iter()
            .any(|frame| matches!(frame, Frame::AnswerError(_))));
    }

    #[test]
    fn a_dead_socket_drops_its_partial_from_the_snapshot() {
        // The client clears the line on a dead socket. A snapshot that still
        // carried the partial would put it straight back.
        let fanout = allowed();
        fanout.publish(partial("half a sen"));
        fanout.publish(status(State::Failed));

        let frames = snapshot_frames(&fanout);
        assert!(!frames
            .iter()
            .any(|frame| matches!(frame, Frame::SttPartial(_))));
    }

    #[test]
    fn a_final_supersedes_the_partial_it_came_from() {
        let fanout = allowed();
        fanout.publish(partial("How would you"));
        fanout.publish(final_(1, "How would you scale it?"));

        let frames = snapshot_frames(&fanout);
        assert!(!frames
            .iter()
            .any(|frame| matches!(frame, Frame::SttPartial(_))));
        assert_eq!(
            frames
                .iter()
                .filter(|frame| matches!(frame, Frame::SttFinal(_)))
                .count(),
            1
        );
    }

    #[test]
    fn a_snapshot_puts_status_before_the_lines_it_governs() {
        // Status decides whether a line may be shown at all, so it has to be
        // folded first.
        let fanout = allowed();
        fanout.publish(final_(1, "line"));
        fanout.publish(status(State::Ready));

        let frames = snapshot_frames(&fanout);
        let status_at = frames
            .iter()
            .position(|frame| matches!(frame, Frame::SttStatus(_)));
        let final_at = frames
            .iter()
            .position(|frame| matches!(frame, Frame::SttFinal(_)));
        assert!(status_at < final_at, "{frames:?}");
    }

    #[test]
    fn a_snapshot_describes_the_stream_rather_than_extending_it() {
        // It takes the current sequence number, so a client that folds it is
        // exactly caught up rather than one frame behind or ahead.
        let fanout = allowed();
        let last = fanout.publish(final_(1, "line")).expect("published").seq;
        assert_eq!(fanout.snapshot().seq, last);
    }

    #[test]
    fn only_sixty_committed_lines_are_kept() {
        let fanout = allowed();
        for index in 0..100 {
            fanout.publish(final_(index, "line"));
        }
        let kept = snapshot_frames(&fanout)
            .iter()
            .filter(|frame| matches!(frame, Frame::SttFinal(_)))
            .count();
        assert_eq!(kept, SNAPSHOT_FINALS);
    }

    #[tokio::test]
    async fn subscribers_receive_what_is_published() {
        let fanout = allowed();
        let mut receiver = fanout.subscribe();
        fanout.publish(partial("heard"));

        let envelope = receiver.recv().await.expect("a frame");
        assert_eq!(envelope.seq, 1);
    }

    #[tokio::test]
    async fn a_slow_subscriber_is_dropped_rather_than_slowing_the_interview() {
        // The property that keeps a phone on bad Wi-Fi from delaying an answer
        // somebody is waiting to read aloud.
        let fanout = allowed();
        let mut receiver = fanout.subscribe();

        for index in 0..(CHANNEL_DEPTH as u64 + 20) {
            // None of these may block, however far behind the receiver is.
            assert!(fanout.publish(final_(index, "line")).is_some());
        }

        assert!(matches!(
            receiver.recv().await,
            Err(broadcast::error::RecvError::Lagged(_))
        ));
    }

    #[test]
    fn publishing_with_no_subscribers_is_not_an_error() {
        // The ordinary case: the mirror is on and no phone is connected.
        let fanout = allowed();
        assert!(fanout.publish(partial("nobody is listening")).is_some());
    }

    #[test]
    fn a_desktop_event_reaches_the_wire_redacted() {
        let fanout = allowed();
        let payload = r#"{"version":1,"variant":"original","text":"answer",
            "firstTokenMs":400,"totalMs":1800}"#;
        assert!(fanout.publish_event(crate::answer::engine::DONE_EVENT, payload));

        let json = fanout.snapshot().to_json().expect("json");
        assert!(!json.contains("firstTokenMs"));
        assert!(!json.contains("totalMs"));
    }

    #[test]
    fn an_event_the_mirror_does_not_carry_publishes_nothing() {
        let fanout = allowed();
        assert!(!fanout.publish_event("hotkey://triggered", "{}"));
        assert_eq!(fanout.snapshot().seq, 0);
    }
}
