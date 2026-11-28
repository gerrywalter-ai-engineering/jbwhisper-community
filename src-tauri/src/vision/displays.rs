//! Every attached monitor, captured together.
//!
//! The screenshot button used to read one display: the one the ticker was
//! placed on, or the primary. Somebody with the coding task on one monitor and
//! the call on the other pressed it and got an answer about the call. This
//! captures all of them, labels them in a stable left-to-right order —
//! "screen 01", "screen 02" — and describes the layout, so the single vision
//! request that reads them can say which screen showed what.
//!
//! The planning is pure and tested without a display; only [`capture_all`]
//! talks to the graphics stack.

use std::time::Instant;

use serde::Serialize;

use crate::error::{AppError, Result};
use crate::vision::capture::{prepare, CapturedScreen, Screenshot};

/// Most screens read in one request. Each one is an image the model has to
/// look at; past four the request is slow and the answer is no better.
pub const MAX_SCREENS: usize = 4;

/// One monitor as the operating system reports it, before anything is captured.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorDescriptor {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// A monitor that will be captured, with the label the model and the answer use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedScreen {
    /// "screen 01", "screen 02", … in left-to-right, top-to-bottom order.
    pub label: String,
    pub display: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    /// "left", "right", "top", … when the arrangement makes that meaningful.
    pub position: Option<String>,
    /// Where this monitor sits in the list the OS returned, so the capture can
    /// find it again without matching names.
    #[serde(skip)]
    pub source_index: usize,
}

/// Decide which monitors to capture and how to label them.
///
/// Ordered by position rather than by how the OS enumerates them, because
/// enumeration order changes when a cable is replugged and "screen 01" should
/// keep meaning the left one.
pub fn plan_screens(monitors: &[MonitorDescriptor]) -> Result<Vec<PlannedScreen>> {
    if monitors.is_empty() {
        return Err(AppError::validation("no display is attached to capture"));
    }

    let mut order: Vec<usize> = (0..monitors.len()).collect();
    order.sort_by_key(|&index| (monitors[index].x, monitors[index].y, index));

    // Past the cap the primary always survives: it is where the ticker
    // usually is and where most people look first.
    if order.len() > MAX_SCREENS {
        let primary = order.iter().position(|&index| monitors[index].primary);
        let mut kept: Vec<usize> = order.iter().copied().take(MAX_SCREENS).collect();
        if let Some(at) = primary {
            if at >= MAX_SCREENS {
                kept[MAX_SCREENS - 1] = order[at];
                kept.sort_by_key(|&index| (monitors[index].x, monitors[index].y, index));
            }
        }
        order = kept;
    }

    let positions = positions(&order.iter().map(|&i| &monitors[i]).collect::<Vec<_>>());

    Ok(order
        .iter()
        .enumerate()
        .map(|(rank, &index)| {
            let monitor = &monitors[index];
            PlannedScreen {
                label: screen_label(rank),
                display: monitor.name.clone(),
                x: monitor.x,
                y: monitor.y,
                width: monitor.width,
                height: monitor.height,
                primary: monitor.primary,
                position: positions[rank].map(str::to_owned),
                source_index: index,
            }
        })
        .collect())
}

/// "screen 01" for the first.
pub fn screen_label(rank: usize) -> String {
    format!("screen {:02}", rank + 1)
}

/// Relative words for a row or a column of monitors; nothing for a mixed grid,
/// where "left" would be a guess.
fn positions(ordered: &[&MonitorDescriptor]) -> Vec<Option<&'static str>> {
    let count = ordered.len();
    if count < 2 {
        return vec![None; count];
    }
    let in_a_row = ordered
        .windows(2)
        .all(|pair| pair[0].x + i32::try_from(pair[0].width).unwrap_or(i32::MAX) <= pair[1].x);
    let in_a_column = !in_a_row && {
        let mut by_y = ordered.to_vec();
        by_y.sort_by_key(|monitor| monitor.y);
        by_y.windows(2)
            .all(|pair| pair[0].y + i32::try_from(pair[0].height).unwrap_or(i32::MAX) <= pair[1].y)
            && ordered.windows(2).all(|pair| pair[0].y <= pair[1].y)
    };
    let (first, middle, last) = if in_a_row {
        ("left", "middle", "right")
    } else if in_a_column {
        ("top", "middle", "bottom")
    } else {
        return vec![None; count];
    };
    (0..count)
        .map(|rank| {
            Some(if rank == 0 {
                first
            } else if rank + 1 == count {
                last
            } else {
                middle
            })
        })
        .collect()
}

/// One line per screen, for the vision request and the answer's context.
pub fn layout_description(screens: &[PlannedScreen]) -> String {
    screens
        .iter()
        .map(|screen| {
            let mut line = format!(
                "{}: {} {}x{} at ({}, {})",
                screen.label, screen.display, screen.width, screen.height, screen.x, screen.y
            );
            if let Some(position) = &screen.position {
                line.push_str(", ");
                line.push_str(position);
            }
            if screen.primary {
                line.push_str(", primary");
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A screen as it was captured: its plan and the image ready to send.
#[derive(Debug)]
pub struct CapturedPlannedScreen {
    pub plan: PlannedScreen,
    pub screenshot: Screenshot,
}

/// Capture and prepare every planned monitor.
///
/// Blocking: callers run it off the async runtime. One monitor that refuses to
/// be captured is skipped rather than failing the others — an answer about the
/// screen that could be read beats none — but if none can be read it fails.
pub fn capture_all() -> Result<Vec<CapturedPlannedScreen>> {
    let monitors = xcap::Monitor::all()
        .map_err(|error| AppError::internal(format!("could not list monitors: {error}")))?;
    let descriptors: Vec<MonitorDescriptor> = monitors
        .iter()
        .map(|monitor| MonitorDescriptor {
            name: monitor.name().unwrap_or_else(|_| "unknown".to_owned()),
            x: monitor.x().unwrap_or(0),
            y: monitor.y().unwrap_or(0),
            width: monitor.width().unwrap_or(0),
            height: monitor.height().unwrap_or(0),
            primary: monitor.is_primary().unwrap_or(false),
        })
        .collect();
    let plan = plan_screens(&descriptors)?;

    // Grabbing is quick; the resize and JPEG encode are what cost. Grab every
    // screen first so they show the same moment, then prepare them in parallel.
    let mut grabbed = Vec::with_capacity(plan.len());
    let mut failures = Vec::new();
    for planned in plan {
        let began = Instant::now();
        match monitors[planned.source_index].capture_image() {
            Ok(image) => grabbed.push((
                planned.clone(),
                CapturedScreen {
                    display: planned.display.clone(),
                    source_width: image.width(),
                    source_height: image.height(),
                    capture_ms: began.elapsed().as_millis() as u64,
                    image: image::DynamicImage::ImageRgba8(image),
                },
            )),
            Err(error) => {
                tracing::warn!(target: "vision", display = %planned.display, %error, "a screen could not be captured");
                failures.push(format!("{}: {error}", planned.label));
            }
        }
    }
    if grabbed.is_empty() {
        return Err(AppError::internal(format!(
            "no screen could be captured ({})",
            failures.join("; ")
        )));
    }

    let prepared: Vec<Result<CapturedPlannedScreen>> = std::thread::scope(|scope| {
        let handles: Vec<_> = grabbed
            .into_iter()
            .map(|(plan, captured)| {
                scope.spawn(move || {
                    prepare(captured).map(|screenshot| CapturedPlannedScreen { plan, screenshot })
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err(AppError::internal("preparing a screen panicked")))
            })
            .collect()
    });
    prepared.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(
        name: &str,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        primary: bool,
    ) -> MonitorDescriptor {
        MonitorDescriptor {
            name: name.into(),
            x,
            y,
            width,
            height,
            primary,
        }
    }

    /// The machine this was built for: a 1080p primary on the left and a
    /// 1440p monitor to its right.
    fn two_monitors() -> Vec<MonitorDescriptor> {
        vec![
            monitor(r"\\.\DISPLAY2", 1_920, 0, 2_560, 1_440, false),
            monitor(r"\\.\DISPLAY1", 0, 0, 1_920, 1_080, true),
        ]
    }

    #[test]
    fn every_attached_monitor_is_planned_not_just_the_primary() {
        let plan = plan_screens(&two_monitors()).expect("planned");
        assert_eq!(plan.len(), 2);
    }

    #[test]
    fn screens_are_labelled_left_to_right_whatever_order_the_os_reports() {
        let plan = plan_screens(&two_monitors()).expect("planned");

        assert_eq!(plan[0].label, "screen 01");
        assert_eq!(plan[0].display, r"\\.\DISPLAY1");
        assert!(plan[0].primary);
        assert_eq!(plan[0].position.as_deref(), Some("left"));
        assert_eq!(plan[0].source_index, 1, "points back at the OS's own list");

        assert_eq!(plan[1].label, "screen 02");
        assert_eq!(plan[1].display, r"\\.\DISPLAY2");
        assert_eq!((plan[1].width, plan[1].height), (2_560, 1_440));
        assert_eq!(plan[1].position.as_deref(), Some("right"));
    }

    #[test]
    fn the_layout_description_names_each_screen_its_size_and_place() {
        let description = layout_description(&plan_screens(&two_monitors()).expect("planned"));

        assert_eq!(
            description,
            "screen 01: \\\\.\\DISPLAY1 1920x1080 at (0, 0), left, primary\n\
             screen 02: \\\\.\\DISPLAY2 2560x1440 at (1920, 0), right"
        );
    }

    #[test]
    fn a_single_monitor_gets_no_relative_position() {
        let plan = plan_screens(&[monitor("only", 0, 0, 1_920, 1_080, true)]).expect("planned");
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].label, "screen 01");
        assert_eq!(plan[0].position, None);
    }

    #[test]
    fn stacked_monitors_are_top_and_bottom() {
        let plan = plan_screens(&[
            monitor("lower", 0, 1_080, 1_920, 1_080, false),
            monitor("upper", 0, 0, 1_920, 1_080, true),
        ])
        .expect("planned");
        assert_eq!(plan[0].display, "upper");
        assert_eq!(plan[0].position.as_deref(), Some("top"));
        assert_eq!(plan[1].position.as_deref(), Some("bottom"));
    }

    #[test]
    fn a_monitor_left_of_the_primary_comes_first() {
        // Negative coordinates are ordinary on Windows for a screen placed to
        // the left of the primary.
        let plan = plan_screens(&[
            monitor("primary", 0, 0, 1_920, 1_080, true),
            monitor("left", -2_560, 0, 2_560, 1_440, false),
        ])
        .expect("planned");
        assert_eq!(plan[0].display, "left");
        assert_eq!(plan[1].display, "primary");
    }

    #[test]
    fn past_the_cap_the_primary_is_always_kept() {
        let monitors: Vec<_> = (0..6)
            .map(|n| monitor(&format!("m{n}"), n * 1_920, 0, 1_920, 1_080, n == 5))
            .collect();
        let plan = plan_screens(&monitors).expect("planned");

        assert_eq!(plan.len(), MAX_SCREENS);
        assert!(
            plan.iter().any(|screen| screen.primary),
            "the primary survived the cap"
        );
        let labels: Vec<_> = plan.iter().map(|screen| screen.label.as_str()).collect();
        assert_eq!(labels, ["screen 01", "screen 02", "screen 03", "screen 04"]);
    }

    #[test]
    fn no_monitor_is_a_clear_error() {
        let error = plan_screens(&[]).expect_err("nothing to capture");
        assert!(error.to_string().contains("no display"));
    }
}
