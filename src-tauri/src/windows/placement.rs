//! Where an overlay may sit.
//!
//! The failure this exists for: somebody undocks, the display their overlay was
//! pinned to disappears, and the overlay is now at coordinates no monitor
//! covers. It is not hidden — it is *drawn*, on nothing. There is no window to
//! drag back because there is no screen it is on, and the only way out is
//! editing the configuration file, which is not something to ask of somebody
//! mid-interview.
//!
//! The geometry is separated from the window handling so it can be tested
//! against a monitor layout rather than against a machine that happens to have
//! one screen.

use serde::Serialize;

/// A monitor's bounds in the virtual desktop's coordinate space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Bounds {
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.width as i32)
    }

    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.height as i32)
    }

    /// How much of `other` this monitor covers, in pixels.
    pub fn overlap_with(self, other: Self) -> u64 {
        let width = (self.right().min(other.right()) - self.x.max(other.x)).max(0);
        let height = (self.bottom().min(other.bottom()) - self.y.max(other.y)).max(0);

        u64::from(width.unsigned_abs()) * u64::from(height.unsigned_abs())
    }

    pub const fn area(self) -> u64 {
        self.width as u64 * self.height as u64
    }
}

/// How much of a window must be on a screen for it to count as reachable.
///
/// A tenth: enough of a title area to grab, and enough of an overlay to notice.
/// Requiring the whole window would move a window somebody had deliberately
/// nudged half off the edge.
const MIN_VISIBLE_FRACTION: f64 = 0.10;

/// Whether enough of this window is on some monitor to be usable.
pub fn is_reachable(window: Bounds, monitors: &[Bounds]) -> bool {
    if window.area() == 0 {
        // A zero-sized window has nothing to rescue and no sensible fraction.
        return true;
    }

    let visible: u64 = monitors
        .iter()
        .map(|monitor| monitor.overlap_with(window))
        .sum();

    visible as f64 >= window.area() as f64 * MIN_VISIBLE_FRACTION
}

/// Where to put a window that is not reachable.
///
/// Centred horizontally on the target monitor and a twelfth of the way down,
/// which is where a fresh overlay goes — a rescued window should land somewhere
/// deliberate rather than at the origin, where it would sit under the taskbar
/// or behind whatever is in the corner.
pub fn rescue_to(window: Bounds, monitor: Bounds) -> (i32, i32) {
    let x = monitor.x + i32::try_from(monitor.width.saturating_sub(window.width)).unwrap_or(0) / 2;
    let y = monitor.y + i32::try_from(monitor.height / 12).unwrap_or(0);

    (x, y)
}

/// The monitor a rescued window should go to.
///
/// The primary when there is one, because that is where somebody is looking.
pub fn rescue_target(monitors: &[Bounds], primary: Option<Bounds>) -> Option<Bounds> {
    primary.or_else(|| monitors.first().copied())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A common two-monitor desk: a laptop screen and an external to its right.
    fn two_monitors() -> Vec<Bounds> {
        vec![
            Bounds::new(0, 0, 1_920, 1_080),
            Bounds::new(1_920, 0, 2_560, 1_440),
        ]
    }

    #[test]
    fn a_window_on_a_monitor_is_reachable() {
        let window = Bounds::new(100, 100, 640, 200);
        assert!(is_reachable(window, &two_monitors()));
    }

    #[test]
    fn a_window_on_the_second_monitor_is_reachable() {
        let window = Bounds::new(2_400, 300, 640, 200);
        assert!(is_reachable(window, &two_monitors()));
    }

    #[test]
    fn a_window_where_the_unplugged_monitor_used_to_be_is_not_reachable() {
        // The failure this whole module exists for. The external is gone and
        // the overlay is drawn on nothing.
        let window = Bounds::new(2_400, 300, 640, 200);
        let remaining = vec![Bounds::new(0, 0, 1_920, 1_080)];

        assert!(!is_reachable(window, &remaining));
    }

    #[test]
    fn a_window_hanging_off_an_edge_is_left_alone() {
        // Somebody nudged it there on purpose; moving it would be rude.
        let window = Bounds::new(1_700, 100, 640, 200);
        let single = vec![Bounds::new(0, 0, 1_920, 1_080)];

        assert!(
            is_reachable(window, &single),
            "220 of 640 columns are visible"
        );
    }

    #[test]
    fn a_window_barely_clipping_an_edge_is_rescued() {
        // Ten pixels of a 640-wide overlay is not something anybody can use.
        let window = Bounds::new(1_910, 100, 640, 200);
        let single = vec![Bounds::new(0, 0, 1_920, 1_080)];

        assert!(!is_reachable(window, &single));
    }

    #[test]
    fn a_window_spanning_two_monitors_counts_both() {
        // Neither monitor alone holds enough of it.
        let window = Bounds::new(1_800, 100, 400, 200);
        assert!(is_reachable(window, &two_monitors()));
    }

    #[test]
    fn a_window_with_no_monitors_at_all_is_not_reachable() {
        // Every display asleep or disconnected. Nothing to rescue it onto yet,
        // but it must not report itself as fine.
        assert!(!is_reachable(Bounds::new(0, 0, 640, 200), &[]));
    }

    #[test]
    fn a_zero_sized_window_is_not_treated_as_stranded() {
        // There is nothing to move, and every fraction of zero is zero.
        assert!(is_reachable(Bounds::new(9_999, 9_999, 0, 0), &[]));
    }

    #[test]
    fn a_rescue_lands_somewhere_deliberate_rather_than_at_the_origin() {
        // The origin is under the taskbar or behind whatever is in the corner.
        let window = Bounds::new(5_000, 5_000, 640, 200);
        let monitor = Bounds::new(0, 0, 1_920, 1_080);

        let (x, y) = rescue_to(window, monitor);
        assert_eq!(x, (1_920 - 640) / 2, "centred horizontally");
        assert_eq!(y, 1_080 / 12);
        assert!(is_reachable(
            Bounds::new(x, y, 640, 200),
            std::slice::from_ref(&monitor)
        ));
    }

    #[test]
    fn a_rescue_onto_a_secondary_monitor_uses_its_offset() {
        let window = Bounds::new(9_000, 9_000, 640, 200);
        let monitor = Bounds::new(1_920, 0, 2_560, 1_440);

        let (x, y) = rescue_to(window, monitor);
        assert!(x >= 1_920, "landed on the monitor, not left of it");
        assert!(is_reachable(
            Bounds::new(x, y, 640, 200),
            std::slice::from_ref(&monitor)
        ));
    }

    #[test]
    fn a_window_wider_than_the_monitor_still_lands_on_it() {
        let window = Bounds::new(9_000, 9_000, 4_000, 200);
        let monitor = Bounds::new(0, 0, 1_920, 1_080);

        let (x, _) = rescue_to(window, monitor);
        assert_eq!(x, 0, "flush left rather than off to a negative coordinate");
    }

    #[test]
    fn a_rescue_prefers_the_primary_monitor() {
        // That is where somebody is looking.
        let primary = Bounds::new(1_920, 0, 2_560, 1_440);
        let target = rescue_target(&two_monitors(), Some(primary)).expect("a target");

        assert_eq!(target, primary);
    }

    #[test]
    fn a_rescue_falls_back_to_any_monitor_when_there_is_no_primary() {
        let target = rescue_target(&two_monitors(), None).expect("a target");
        assert_eq!(target, two_monitors()[0]);
    }

    #[test]
    fn there_is_no_rescue_target_when_every_display_is_gone() {
        assert!(rescue_target(&[], None).is_none());
    }

    #[test]
    fn overlap_is_symmetric_and_zero_when_apart() {
        let left = Bounds::new(0, 0, 100, 100);
        let right = Bounds::new(50, 50, 100, 100);

        assert_eq!(left.overlap_with(right), right.overlap_with(left));
        assert_eq!(left.overlap_with(right), 50 * 50);
        assert_eq!(left.overlap_with(Bounds::new(500, 500, 10, 10)), 0);
    }
}
