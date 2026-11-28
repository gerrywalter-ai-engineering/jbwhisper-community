//! Which turn a screenshot, a pasted file or a typed ask belongs to (spec §3.1).
//!
//! A screenshot with no question of its own is about whatever is being asked
//! right now, so it joins that turn and re-answers it with the screen as
//! context. A screen that shows a new task is a new question. Typed text is a
//! new question unless it starts with `+`, which means "and also, about this".
//!
//! Pure, so every rule has a test; the caller supplies the active turn and the
//! switches it read when the ask arrived.

use base64::Engine as _;

use crate::session::repo::ACTIVE_TURN_MS;
use crate::session::workspace::{LiveSwitches, TurnKind, TurnOrigin};
use crate::vision::ask::ContextOrigin;

/// What an ask does to the workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binding {
    /// A new version of an existing turn.
    Join { turn_id: u64, origin: TurnOrigin },
    /// A turn of its own.
    New { kind: TurnKind, origin: TurnOrigin },
}

/// The ask, as far as binding cares.
#[derive(Debug, Clone, Copy)]
pub struct Ask<'a> {
    /// What was typed, after cleaning. `None` for a bare screenshot or file.
    pub typed: Option<&'a str>,
    /// Where attached context came from, if anything was attached.
    pub origin: Option<ContextOrigin>,
    /// The reading found a new problem statement on screen.
    pub is_new_task: bool,
}

/// Decide the binding. `active` is the newest turn and its age in ms.
pub fn bind(ask: Ask<'_>, active: Option<(u64, u64)>, switches: LiveSwitches) -> Binding {
    let joinable = |age: u64| switches.screen_joins(age, ACTIVE_TURN_MS);
    match (ask.typed, ask.origin) {
        // A bare screenshot or file.
        (None, Some(origin)) => {
            let from = if origin.is_screen() {
                TurnOrigin::Screenshot
            } else {
                TurnOrigin::Typed
            };
            if ask.is_new_task {
                return Binding::New {
                    kind: TurnKind::Coding,
                    origin: from,
                };
            }
            match active {
                Some((turn_id, age)) if joinable(age) => Binding::Join {
                    turn_id,
                    origin: from,
                },
                _ => Binding::New {
                    kind: TurnKind::Screen,
                    origin: from,
                },
            }
        }
        // Typed, with or without something attached.
        (Some(typed), _) => {
            if let (Some(rest), Some((turn_id, _))) = (follow_up(typed), active) {
                if !rest.is_empty() {
                    return Binding::Join {
                        turn_id,
                        origin: TurnOrigin::FollowUp,
                    };
                }
            }
            Binding::New {
                kind: crate::retrieval::kind::classify(typed.trim_start_matches('+')),
                origin: TurnOrigin::Typed,
            }
        }
        (None, None) => Binding::New {
            kind: TurnKind::Other,
            origin: TurnOrigin::Typed,
        },
    }
}

/// The question after a leading `+`, when there is one.
pub fn follow_up(typed: &str) -> Option<&str> {
    typed.trim_start().strip_prefix('+').map(str::trim)
}

/// Largest thumbnail, as a data URL, that goes on the record and the wire.
pub const THUMBNAIL_BYTES: usize = 64 * 1024;
const THUMBNAIL_WIDTH: u32 = 320;

/// A small JPEG data URL of an encoded image, or empty when it cannot be made
/// small enough. The full image is never written anywhere.
pub fn thumbnail(encoded: &[u8]) -> String {
    let Ok(image) = image::load_from_memory(encoded) else {
        return String::new();
    };
    let small = if image.width() > THUMBNAIL_WIDTH {
        image.thumbnail(THUMBNAIL_WIDTH, THUMBNAIL_WIDTH * 4)
    } else {
        image
    };
    for quality in [70_u8, 50, 30] {
        let mut out = Vec::new();
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
        if small.to_rgb8().write_with_encoder(encoder).is_err() {
            return String::new();
        }
        let url = format!(
            "data:image/jpeg;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&out)
        );
        if url.len() <= THUMBNAIL_BYTES {
            return url;
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    const ON: LiveSwitches = LiveSwitches {
        notes_first: true,
        diagrams: crate::session::workspace::DiagramSwitch::Auto,
        coding_tests: true,
        screens_join: true,
    };

    fn screenshot(is_new_task: bool) -> Ask<'static> {
        Ask {
            typed: None,
            origin: Some(ContextOrigin::Screens),
            is_new_task,
        }
    }

    #[test]
    fn a_bare_screenshot_joins_the_question_being_asked() {
        assert_eq!(
            bind(screenshot(false), Some((7, 30_000)), ON),
            Binding::Join {
                turn_id: 7,
                origin: TurnOrigin::Screenshot
            }
        );
    }

    #[test]
    fn a_screen_with_a_new_task_is_a_new_coding_turn() {
        assert_eq!(
            bind(screenshot(true), Some((7, 30_000)), ON),
            Binding::New {
                kind: TurnKind::Coding,
                origin: TurnOrigin::Screenshot
            }
        );
    }

    #[test]
    fn with_screens_join_off_a_screenshot_is_always_a_new_turn() {
        let off = LiveSwitches {
            screens_join: false,
            ..ON
        };
        assert!(matches!(
            bind(screenshot(false), Some((7, 1_000)), off),
            Binding::New {
                kind: TurnKind::Screen,
                ..
            }
        ));
    }

    #[test]
    fn a_stale_turn_is_not_joined() {
        assert!(matches!(
            bind(screenshot(false), Some((7, ACTIVE_TURN_MS + 1)), ON),
            Binding::New {
                kind: TurnKind::Screen,
                ..
            }
        ));
        assert!(matches!(
            bind(screenshot(false), None, ON),
            Binding::New { .. }
        ));
    }

    #[test]
    fn typed_text_is_a_new_turn_unless_it_starts_with_a_plus() {
        let typed = |text| Ask {
            typed: Some(text),
            origin: None,
            is_new_task: false,
        };
        assert_eq!(
            bind(
                typed("How would you design a rate limiter?"),
                Some((3, 1_000)),
                ON
            ),
            Binding::New {
                kind: TurnKind::Architecture,
                origin: TurnOrigin::Typed
            }
        );
        assert_eq!(
            bind(
                typed("+ and how would you test it?"),
                Some((3, 500_000)),
                ON
            ),
            Binding::Join {
                turn_id: 3,
                origin: TurnOrigin::FollowUp
            },
            "a follow-up joins however old the turn is"
        );
        assert!(matches!(
            bind(typed("+ and how would you test it?"), None, ON),
            Binding::New { .. }
        ));
        assert!(matches!(
            bind(typed("+"), Some((3, 0)), ON),
            Binding::New { .. }
        ));
    }

    #[test]
    fn a_thumbnail_is_small_and_never_the_full_image() {
        let image = image::RgbImage::from_fn(1920, 1080, |x, y| {
            image::Rgb([(x % 251) as u8, (y % 241) as u8, ((x + y) % 239) as u8])
        });
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgb8(image)
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .expect("encoded");

        let url = thumbnail(&jpeg);
        assert!(url.starts_with("data:image/jpeg;base64,"));
        assert!(url.len() <= THUMBNAIL_BYTES, "{} bytes", url.len());
        assert!(thumbnail(b"not an image").is_empty());
    }
}
