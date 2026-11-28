//! Who is currently doing billable work, and what that means for the clock.
//!
//! There is exactly one billable clock. Both things that can start paid work —
//! an interview and a training session — attach to it rather than owning one,
//! because training in Live mode *starts an interview internally*. Two clocks
//! there would bill the same wall-clock minute twice, and it would look
//! entirely correct from either side.
//!
//! So this module is level-triggered, not edge-triggered: callers report what
//! is attached, and the transition to take is derived from before and after.
//! A nested start is then not a special case to remember — it is a set that
//! already contains the member being added.
//!
//! The rules, from SPEC.md section 10:
//!
//! - accrue when at least one consumer is running;
//! - pause only when every attached consumer is paused;
//! - stop only when none are attached.

use std::fmt;

/// A top-level thing that can start paid work.
///
/// Deliberately closed. Anything that bills has to be named here, so adding a
/// third one is a decision somebody makes on purpose rather than a string that
/// appears in a call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Consumer {
    /// Ordered first so `mode_flags` comes out canonically sorted.
    Interview,
    Training,
}

impl Consumer {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Interview => "interview",
            Self::Training => "training",
        }
    }
}

impl fmt::Display for Consumer {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// What the clock should be doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockState {
    Running,
    Paused,
}

impl ClockState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Paused => "paused",
        }
    }
}

/// What changed, and therefore what to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transition {
    /// Nothing was attached and now something is: open a session.
    Start {
        state: ClockState,
        mode_flags: Vec<String>,
    },
    /// The set or a member's state changed while the session stays open: the
    /// next heartbeat carries it. Pause and resume are ordinary heartbeats.
    Update {
        state: ClockState,
        mode_flags: Vec<String>,
    },
    /// The last consumer detached: close the session.
    Stop,
    /// Nothing observable changed — a nested start, or a detach of something
    /// that was never attached. Explicit rather than an `Option`, because
    /// "this is the nested case and it is handled" is the whole point.
    Unchanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Attachment {
    Running,
    Paused,
}

/// The attached consumers and their individual states.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Consumers {
    interview: Option<Attachment>,
    training: Option<Attachment>,
}

impl Consumers {
    pub const fn new() -> Self {
        Self {
            interview: None,
            training: None,
        }
    }

    fn slot(&mut self, consumer: Consumer) -> &mut Option<Attachment> {
        match consumer {
            Consumer::Interview => &mut self.interview,
            Consumer::Training => &mut self.training,
        }
    }

    fn get(&self, consumer: Consumer) -> Option<Attachment> {
        match consumer {
            Consumer::Interview => self.interview,
            Consumer::Training => self.training,
        }
    }

    pub fn is_attached(&self, consumer: Consumer) -> bool {
        self.get(consumer).is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.interview.is_none() && self.training.is_none()
    }

    /// The canonical sorted, non-empty set the wire format requires.
    ///
    /// Empty when nothing is attached, which is only ever observed by a caller
    /// that is about to stop — a start or heartbeat with empty flags would be
    /// rejected by the service, and correctly so.
    pub fn mode_flags(&self) -> Vec<String> {
        let mut flags: Vec<String> = [Consumer::Interview, Consumer::Training]
            .into_iter()
            .filter(|consumer| self.is_attached(*consumer))
            .map(|consumer| consumer.as_str().to_owned())
            .collect();
        flags.sort();
        flags
    }

    /// Running if *any* attached consumer is running.
    ///
    /// Paused requires all of them, because a paused training panel while an
    /// interview is still live is not a moment anybody would accept not paying
    /// for — the interview is still running.
    pub fn state(&self) -> ClockState {
        let any_running = [self.interview, self.training]
            .into_iter()
            .flatten()
            .any(|attachment| attachment == Attachment::Running);
        if any_running {
            ClockState::Running
        } else {
            ClockState::Paused
        }
    }

    pub fn attach(&mut self, consumer: Consumer) -> Transition {
        self.apply(consumer, Some(Attachment::Running))
    }

    pub fn pause(&mut self, consumer: Consumer) -> Transition {
        // Pausing something that is not attached must not attach it. Otherwise
        // a stray pause from a panel nobody started would open a billed
        // session, which is the worst possible direction for this to fail.
        if !self.is_attached(consumer) {
            return Transition::Unchanged;
        }
        self.apply(consumer, Some(Attachment::Paused))
    }

    pub fn resume(&mut self, consumer: Consumer) -> Transition {
        if !self.is_attached(consumer) {
            return Transition::Unchanged;
        }
        self.apply(consumer, Some(Attachment::Running))
    }

    pub fn detach(&mut self, consumer: Consumer) -> Transition {
        self.apply(consumer, None)
    }

    /// Detach everything — process shutdown, or sign-out.
    pub fn detach_all(&mut self) -> Transition {
        if self.is_empty() {
            return Transition::Unchanged;
        }
        *self = Self::new();
        Transition::Stop
    }

    fn apply(&mut self, consumer: Consumer, next: Option<Attachment>) -> Transition {
        let was_empty = self.is_empty();
        let before = self.get(consumer);
        if before == next {
            return Transition::Unchanged;
        }
        *self.slot(consumer) = next;

        if self.is_empty() {
            return Transition::Stop;
        }
        let state = self.state();
        let mode_flags = self.mode_flags();
        if was_empty {
            Transition::Start { state, mode_flags }
        } else {
            Transition::Update { state, mode_flags }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn the_first_attach_starts_and_the_last_detach_stops() {
        let mut consumers = Consumers::new();
        assert_eq!(
            consumers.attach(Consumer::Interview),
            Transition::Start {
                state: ClockState::Running,
                mode_flags: flags(&["interview"]),
            }
        );
        assert_eq!(consumers.detach(Consumer::Interview), Transition::Stop);
        assert!(consumers.is_empty());
    }

    /// The case this module exists for: training in Live mode calls
    /// `start_conversation` internally, so the interview attaches second. That
    /// must extend the open session, never open another.
    #[test]
    fn training_starting_an_interview_reuses_the_one_clock() {
        let mut consumers = Consumers::new();
        assert!(matches!(
            consumers.attach(Consumer::Training),
            Transition::Start { .. }
        ));
        let nested = consumers.attach(Consumer::Interview);
        assert_eq!(
            nested,
            Transition::Update {
                state: ClockState::Running,
                mode_flags: flags(&["interview", "training"]),
            },
            "a nested start must extend the session, not open a second clock"
        );
        assert!(
            !matches!(nested, Transition::Start { .. }),
            "a second Start would bill the same minute twice"
        );
    }

    /// And the reverse order: an interview already running when somebody opens
    /// the training panel.
    #[test]
    fn training_joining_a_running_interview_reuses_the_one_clock() {
        let mut consumers = Consumers::new();
        consumers.attach(Consumer::Interview);
        assert_eq!(
            consumers.attach(Consumer::Training),
            Transition::Update {
                state: ClockState::Running,
                mode_flags: flags(&["interview", "training"]),
            }
        );
    }

    #[test]
    fn attaching_something_already_attached_and_running_changes_nothing() {
        let mut consumers = Consumers::new();
        consumers.attach(Consumer::Interview);
        assert_eq!(
            consumers.attach(Consumer::Interview),
            Transition::Unchanged,
            "a repeated start must not resend anything"
        );
    }

    /// Stopping training while the interview continues must keep billing.
    #[test]
    fn detaching_one_of_two_keeps_the_clock_running() {
        let mut consumers = Consumers::new();
        consumers.attach(Consumer::Interview);
        consumers.attach(Consumer::Training);
        assert_eq!(
            consumers.detach(Consumer::Training),
            Transition::Update {
                state: ClockState::Running,
                mode_flags: flags(&["interview"]),
            }
        );
        assert!(!consumers.is_empty());
    }

    #[test]
    fn the_clock_pauses_only_when_every_consumer_is_paused() {
        let mut consumers = Consumers::new();
        consumers.attach(Consumer::Interview);
        consumers.attach(Consumer::Training);

        assert_eq!(
            consumers.pause(Consumer::Training),
            Transition::Update {
                state: ClockState::Running,
                mode_flags: flags(&["interview", "training"]),
            },
            "the interview is still running, so time still accrues"
        );
        assert_eq!(
            consumers.pause(Consumer::Interview),
            Transition::Update {
                state: ClockState::Paused,
                mode_flags: flags(&["interview", "training"]),
            }
        );
        assert_eq!(consumers.state(), ClockState::Paused);
    }

    #[test]
    fn resuming_any_consumer_resumes_the_clock() {
        let mut consumers = Consumers::new();
        consumers.attach(Consumer::Interview);
        consumers.attach(Consumer::Training);
        consumers.pause(Consumer::Interview);
        consumers.pause(Consumer::Training);
        assert_eq!(consumers.state(), ClockState::Paused);

        assert_eq!(
            consumers.resume(Consumer::Training),
            Transition::Update {
                state: ClockState::Running,
                mode_flags: flags(&["interview", "training"]),
            }
        );
    }

    /// Detaching the last consumer stops even if it was paused — a paused
    /// session left open holds a lease and keeps a subscription looking active.
    #[test]
    fn detaching_the_last_paused_consumer_still_stops() {
        let mut consumers = Consumers::new();
        consumers.attach(Consumer::Interview);
        consumers.pause(Consumer::Interview);
        assert_eq!(consumers.detach(Consumer::Interview), Transition::Stop);
    }

    #[test]
    fn pausing_or_resuming_something_unattached_does_nothing() {
        let mut consumers = Consumers::new();
        assert_eq!(consumers.pause(Consumer::Training), Transition::Unchanged);
        assert_eq!(consumers.resume(Consumer::Training), Transition::Unchanged);
        assert!(
            consumers.is_empty(),
            "a stray pause must never open a billed session"
        );
    }

    #[test]
    fn detaching_something_unattached_does_nothing() {
        let mut consumers = Consumers::new();
        consumers.attach(Consumer::Interview);
        assert_eq!(consumers.detach(Consumer::Training), Transition::Unchanged);
        assert!(!consumers.is_empty());
    }

    #[test]
    fn mode_flags_are_sorted_and_non_empty_whenever_something_is_attached() {
        let mut consumers = Consumers::new();
        // Attach in the order that would produce the wrong sort if unsorted.
        consumers.attach(Consumer::Training);
        consumers.attach(Consumer::Interview);
        let flags = consumers.mode_flags();
        assert_eq!(flags, vec!["interview", "training"]);
        let mut sorted = flags.clone();
        sorted.sort();
        assert_eq!(flags, sorted);
        assert!(!flags.is_empty());
    }

    #[test]
    fn detach_all_stops_once_and_then_reports_nothing_to_do() {
        let mut consumers = Consumers::new();
        consumers.attach(Consumer::Interview);
        consumers.attach(Consumer::Training);
        assert_eq!(consumers.detach_all(), Transition::Stop);
        assert!(consumers.is_empty());
        assert_eq!(consumers.detach_all(), Transition::Unchanged);
    }

    /// Whatever the sequence, the number of Starts never exceeds the number of
    /// Stops plus one — i.e. two clocks are never open at once.
    #[test]
    fn no_interleaving_ever_opens_two_clocks() {
        use Consumer::{Interview, Training};
        let operations = [Interview, Training];
        let mut open = false;
        let mut consumers = Consumers::new();

        // Every sequence of five attach/pause/resume/detach steps over both
        // consumers, checked for the invariant rather than for a fixed result.
        for seed in 0_u32..4_u32.pow(5) {
            consumers = Consumers::new();
            open = false;
            let mut value = seed;
            for _ in 0..5 {
                let consumer = operations[(value % 2) as usize];
                let action = (value / 2) % 4;
                value /= 8;
                let transition = match action {
                    0 => consumers.attach(consumer),
                    1 => consumers.pause(consumer),
                    2 => consumers.resume(consumer),
                    _ => consumers.detach(consumer),
                };
                match transition {
                    Transition::Start { .. } => {
                        assert!(!open, "a second clock was opened while one was running");
                        open = true;
                    }
                    Transition::Stop => {
                        assert!(open, "a clock was stopped without being started");
                        open = false;
                    }
                    Transition::Update { ref mode_flags, .. } => {
                        assert!(open, "an update was emitted with no open clock");
                        assert!(!mode_flags.is_empty(), "an update needs a non-empty set");
                    }
                    Transition::Unchanged => {}
                }
                assert_eq!(
                    open,
                    !consumers.is_empty(),
                    "the open clock must track the attached set exactly"
                );
            }
        }
        assert_eq!(open, !consumers.is_empty());
    }
}
