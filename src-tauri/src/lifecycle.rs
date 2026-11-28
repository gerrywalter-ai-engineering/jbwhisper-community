//! The session lifecycle: one authority on whether paid work may happen.
//!
//! An interview, a training duplex and plain listening all cost money while
//! they run. They used to be stopped by several commands that each knew about
//! some of the engines, and watched only by a timer in the main window — so a
//! frozen window, a closed overlay or a half-finished Stop could leave a
//! GPT-Live session, a draft or a server lease running with nobody looking.
//!
//! This is the one place that says a session is alive:
//!
//! * [`Lifecycle::begin`] opens an epoch when something paid starts.
//! * [`Lifecycle::invalidate`] ends it — first, before anything is stopped, so
//!   from that instant no task may start a model call for it. Idempotent.
//! * [`SessionToken`] is what every background task carries. A task spawned
//!   inside a session checks its token before each paid step and before it
//!   publishes; a token from an ended session is dead for good, so a late
//!   response can never bring a terminated interview back.
//! * [`verdict`] is the watchdog's decision, pure so every case has a test:
//!   engines running with no session (orphans), no window heartbeat, nothing
//!   happening for too long, or a session whose engines have all gone.
//!
//! The stopping itself lives with the engines (`ipc::terminate_session`); this
//! module only decides.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use serde::Serialize;

/// No window has said it is alive for this long: the interface is gone or
/// frozen, and nobody can press Stop.
pub const HEARTBEAT_LIMIT_MS: u64 = 60_000;
/// Nothing heard, said or answered for this long: the session was left on.
pub const IDLE_LIMIT_MS: u64 = 15 * 60_000;
/// A session that has just begun is given this long to bring its engines up
/// before "nothing is running" means it is over.
pub const START_GRACE_MS: u64 = 20_000;
/// The GPT-Live answerer may fail this many times in a row before the session
/// is ended instead of reconnecting again.
pub const MAX_CONSECUTIVE_FAILURES: u32 = 5;

/// Why a session ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    /// Stop, or closing the application.
    User,
    /// Every engine has stopped on its own: the session is complete.
    Completed,
    /// An engine failed and could not recover.
    Fatal,
    /// No window answered the heartbeat.
    Unresponsive,
    /// Nothing happened for [`IDLE_LIMIT_MS`].
    Idle,
    /// Engines were found running with no session behind them.
    Orphaned,
}

impl EndReason {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::User => "stopped",
            Self::Completed => "completed",
            Self::Fatal => "a fatal error",
            Self::Unresponsive => "the application stopped responding",
            Self::Idle => "nothing happened for fifteen minutes",
            Self::Orphaned => "agents were running with no session",
        }
    }
}

#[derive(Debug, Default)]
struct Shared {
    /// Bumped by every `begin` after an end. Never reused.
    epoch: AtomicU64,
    active: AtomicBool,
    began_ms: AtomicU64,
    beat_ms: AtomicU64,
    activity_ms: AtomicU64,
    /// Self-test only: behave as if every window had frozen.
    beats_ignored: AtomicBool,
}

/// See the module documentation.
#[derive(Debug)]
pub struct Lifecycle {
    shared: Arc<Shared>,
    clock: Instant,
    last_end: Mutex<Option<(u64, EndReason)>>,
}

impl Default for Lifecycle {
    fn default() -> Self {
        Self::new()
    }
}

/// Carried by a background task: is the session it was started in still the
/// live one?
#[derive(Debug, Clone)]
pub struct SessionToken {
    shared: Arc<Shared>,
    epoch: u64,
    /// Started inside a session. A task started with none running (a typed
    /// ask outside an interview) belongs to no session and is not ended by one.
    scoped: bool,
}

impl SessionToken {
    /// Whether this task may still spend money or publish.
    pub fn live(&self) -> bool {
        !self.scoped
            || (self.shared.active.load(Ordering::SeqCst)
                && self.shared.epoch.load(Ordering::SeqCst) == self.epoch)
    }

    pub const fn epoch(&self) -> u64 {
        self.epoch
    }
}

impl Lifecycle {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Shared::default()),
            clock: Instant::now(),
            last_end: Mutex::new(None),
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.clock.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Something paid is starting. Joins the running session, or opens a new
    /// epoch when none is. Returns the epoch.
    pub fn begin(&self) -> u64 {
        let now = self.now_ms();
        if !self.shared.active.swap(true, Ordering::SeqCst) {
            self.shared.epoch.fetch_add(1, Ordering::SeqCst);
            self.shared.began_ms.store(now, Ordering::SeqCst);
        }
        self.shared.beat_ms.store(now, Ordering::SeqCst);
        self.shared.activity_ms.store(now, Ordering::SeqCst);
        self.shared.epoch.load(Ordering::SeqCst)
    }

    /// End the session. `Some(epoch)` the first time; `None` when it was
    /// already over, so repeated stops are harmless.
    pub fn invalidate(&self, reason: EndReason) -> Option<u64> {
        if !self.shared.active.swap(false, Ordering::SeqCst) {
            return None;
        }
        let epoch = self.shared.epoch.load(Ordering::SeqCst);
        *self.last_end.lock().unwrap_or_else(PoisonError::into_inner) = Some((epoch, reason));
        Some(epoch)
    }

    pub fn is_active(&self) -> bool {
        self.shared.active.load(Ordering::SeqCst)
    }

    pub fn epoch(&self) -> u64 {
        self.shared.epoch.load(Ordering::SeqCst)
    }

    /// A token for a task being spawned now.
    pub fn token(&self) -> SessionToken {
        SessionToken {
            shared: Arc::clone(&self.shared),
            epoch: self.shared.epoch.load(Ordering::SeqCst),
            scoped: self.is_active(),
        }
    }

    /// A window is alive.
    pub fn beat(&self) {
        if self.shared.beats_ignored.load(Ordering::SeqCst) {
            return;
        }
        self.shared.beat_ms.store(self.now_ms(), Ordering::SeqCst);
    }

    /// Self-test only: drop heartbeats, as a frozen interface would.
    pub fn ignore_beats(&self, ignored: bool) {
        self.shared.beats_ignored.store(ignored, Ordering::SeqCst);
    }

    /// Something happened in the session: speech, a transcript, an answer.
    pub fn touch(&self) {
        self.shared
            .activity_ms
            .store(self.now_ms(), Ordering::SeqCst);
    }

    /// How the last session ended.
    pub fn last_end(&self) -> Option<(u64, EndReason)> {
        self.last_end
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// What the watchdog sees right now, given whether any engine is running.
    pub fn observe(&self, engines_running: bool) -> Observation {
        let now = self.now_ms();
        Observation {
            active: self.is_active(),
            engines_running,
            since_begin_ms: now.saturating_sub(self.shared.began_ms.load(Ordering::SeqCst)),
            since_beat_ms: now.saturating_sub(self.shared.beat_ms.load(Ordering::SeqCst)),
            since_activity_ms: now.saturating_sub(self.shared.activity_ms.load(Ordering::SeqCst)),
        }
    }
}

/// One look at the session, for [`verdict`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Observation {
    pub active: bool,
    pub engines_running: bool,
    pub since_begin_ms: u64,
    pub since_beat_ms: u64,
    pub since_activity_ms: u64,
}

/// Whether the session must be ended now, and why. `None` means leave it.
pub const fn verdict(seen: Observation) -> Option<EndReason> {
    if !seen.active {
        // Nothing should be running. If something is, it is an orphan.
        return if seen.engines_running {
            Some(EndReason::Orphaned)
        } else {
            None
        };
    }
    if !seen.engines_running {
        return if seen.since_begin_ms >= START_GRACE_MS {
            Some(EndReason::Completed)
        } else {
            None
        };
    }
    if seen.since_beat_ms >= HEARTBEAT_LIMIT_MS {
        return Some(EndReason::Unresponsive);
    }
    if seen.since_activity_ms >= IDLE_LIMIT_MS {
        return Some(EndReason::Idle);
    }
    None
}

/// What a termination did, for the log and the windows.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminationReport {
    pub reason: EndReason,
    pub message: String,
    /// False when the session had already ended: this call only re-verified.
    pub first: bool,
    /// Engines still up after every stop ran. Empty means verified dead.
    pub still_running: Vec<String>,
    pub clean: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(active: bool, engines_running: bool) -> Observation {
        Observation {
            active,
            engines_running,
            since_begin_ms: 60_000,
            since_beat_ms: 1_000,
            since_activity_ms: 1_000,
        }
    }

    #[test]
    fn a_stopped_session_blocks_every_task_started_in_it() {
        let life = Lifecycle::new();
        life.begin();
        let draft = life.token();
        assert!(draft.live());

        assert!(life.invalidate(EndReason::User).is_some());
        assert!(!draft.live(), "a background agent may not continue");
    }

    #[test]
    fn a_delayed_response_cannot_reactivate_a_terminated_session() {
        let life = Lifecycle::new();
        life.begin();
        let late = life.token();
        life.invalidate(EndReason::User);

        // A new interview starts while the old task is still in flight.
        life.begin();
        assert!(
            !late.live(),
            "the old session's task stays dead in the new one"
        );
        assert!(life.token().live());
        assert!(life.is_active(), "and it did not end the new session");
    }

    #[test]
    fn stopping_twice_is_safe() {
        let life = Lifecycle::new();
        let epoch = life.begin();
        assert_eq!(life.invalidate(EndReason::User), Some(epoch));
        assert_eq!(life.invalidate(EndReason::User), None);
        assert_eq!(life.invalidate(EndReason::Fatal), None);
        assert_eq!(
            life.last_end(),
            Some((epoch, EndReason::User)),
            "the first reason stands"
        );
        assert!(!life.is_active());
    }

    #[test]
    fn a_second_engine_joins_the_running_session() {
        let life = Lifecycle::new();
        let interview = life.begin();
        let duplex = life.begin();
        assert_eq!(interview, duplex);
    }

    #[test]
    fn a_task_started_outside_any_session_is_not_ended_by_one() {
        let life = Lifecycle::new();
        let ask = life.token();
        life.begin();
        life.invalidate(EndReason::User);
        assert!(
            ask.live(),
            "a typed ask outside an interview belongs to none"
        );
    }

    #[test]
    fn the_watchdog_ends_orphans() {
        assert_eq!(verdict(seen(false, true)), Some(EndReason::Orphaned));
        assert_eq!(verdict(seen(false, false)), None, "idle and quiet is fine");
    }

    #[test]
    fn the_watchdog_ends_a_session_nobody_can_reach() {
        let mut frozen = seen(true, true);
        frozen.since_beat_ms = HEARTBEAT_LIMIT_MS;
        assert_eq!(verdict(frozen), Some(EndReason::Unresponsive));
    }

    #[test]
    fn the_watchdog_ends_a_session_left_on() {
        let mut idle = seen(true, true);
        idle.since_activity_ms = IDLE_LIMIT_MS;
        assert_eq!(verdict(idle), Some(EndReason::Idle));
    }

    #[test]
    fn the_watchdog_closes_a_session_whose_engines_are_gone() {
        assert_eq!(verdict(seen(true, false)), Some(EndReason::Completed));
        let mut starting = seen(true, false);
        starting.since_begin_ms = 2_000;
        assert_eq!(verdict(starting), None, "engines get time to come up");
    }

    #[test]
    fn a_healthy_session_is_left_alone() {
        assert_eq!(verdict(seen(true, true)), None);
    }
}
