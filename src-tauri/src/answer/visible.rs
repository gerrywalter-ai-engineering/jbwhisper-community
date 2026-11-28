//! When the answer actually became readable.
//!
//! Every other answer timing in this application measures when *we* produced
//! something: a provider's first token, the moment a delta was emitted. None of
//! those is what the person in the interview experienced. They were waiting for
//! text on a screen, and the only process that knows when text reached a screen
//! is the overlay that drew it.
//!
//! So the overlay reports back the first fragment it renders for a version, and
//! this holds the one instant that report needs to be measured against: when
//! the question it answers started being answered.

use std::sync::{PoisonError, RwLock};
use std::time::Instant;

/// The start instant of the answer currently being produced.
///
/// One slot, not a map: exactly one answer is current, and an older version
/// arriving late must not be able to resurrect its own clock. Reading it also
/// takes it, so only the *first* rendered fragment of a version is timed — the
/// second one is not news.
#[derive(Debug, Default)]
pub struct VisibleAnswerClock {
    current: RwLock<Option<(u64, Instant)>>,
}

impl VisibleAnswerClock {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start timing this answer version, replacing any older one.
    pub fn begin(&self, version: u64, began: Instant) {
        let mut current = self.current.write().unwrap_or_else(PoisonError::into_inner);
        if current.is_none_or(|(existing, _)| version >= existing) {
            *current = Some((version, began));
        }
    }

    /// Milliseconds from the question to this version becoming readable.
    ///
    /// `None` when the version is not the one being timed: a fragment from a
    /// superseded generation was never shown as the current answer, and timing
    /// it against a newer question would invent a number for something nobody
    /// read.
    pub fn take_elapsed(&self, version: u64) -> Option<u64> {
        let mut current = self.current.write().unwrap_or_else(PoisonError::into_inner);
        let (pending, began) = (*current)?;
        if pending != version {
            return None;
        }
        *current = None;
        Some(began.elapsed().as_millis() as u64)
    }

    /// Forget the pending answer, so a cancelled run cannot be timed by a late
    /// report from an overlay that had already drawn it.
    pub fn clear(&self) {
        *self.current.write().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_rendered_fragment_is_the_one_that_is_timed() {
        let clock = VisibleAnswerClock::new();
        clock.begin(7, Instant::now());

        assert!(clock.take_elapsed(7).is_some());
        assert!(
            clock.take_elapsed(7).is_none(),
            "the second fragment of the same answer is not news"
        );
    }

    #[test]
    fn a_superseded_generation_cannot_be_timed_against_the_current_question() {
        // Its fragments were dropped rather than drawn, so there is no moment
        // of becoming readable to record.
        let clock = VisibleAnswerClock::new();
        clock.begin(8, Instant::now());

        assert!(clock.take_elapsed(7).is_none());
        assert!(clock.take_elapsed(8).is_some());
    }

    #[test]
    fn an_older_version_starting_late_does_not_displace_the_current_one() {
        let clock = VisibleAnswerClock::new();
        clock.begin(8, Instant::now());
        clock.begin(7, Instant::now());

        assert!(clock.take_elapsed(8).is_some());
    }

    #[test]
    fn a_cleared_clock_times_nothing() {
        let clock = VisibleAnswerClock::new();
        clock.begin(7, Instant::now());
        clock.clear();

        assert!(clock.take_elapsed(7).is_none());
    }
}
