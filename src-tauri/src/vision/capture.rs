//! Screen capture and preprocessing.
//!
//! Captures the selected monitor, then shrinks it before it goes anywhere. The
//! shrinking is not an afterthought — a 4K screenshot is several megabytes and
//! a few seconds of upload, which is the whole latency budget spent before the
//! model has seen anything.
//!
//! What survives the resize is code readability. An answer about "why is this
//! unsafe?" depends on the model being able to read the identifiers, so the
//! first pass targets a long edge around 1280px: small enough to send quickly,
//! large enough that a monospace font is still legible.

use std::time::Instant;

use serde::Serialize;

use crate::error::{AppError, Result};

/// Long-edge target for the first pass.
///
/// A second, tighter crop can follow when the model says it cannot read
/// something; sending 4K first would cost that budget every time for the rare
/// case that needs it.
pub const FIRST_PASS_MAX_EDGE: u32 = 1_280;

/// JPEG quality. High enough that antialiased text stays sharp, low enough that
/// a screenshot is a few hundred kilobytes rather than several megabytes.
const JPEG_QUALITY: u8 = 82;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotInfo {
    pub display: String,
    /// Size as captured.
    pub source_width: u32,
    pub source_height: u32,
    /// Size after the resize, which is what is actually sent.
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
    pub capture_ms: u64,
    pub encode_ms: u64,
}

/// A captured screen, ready to send.
#[derive(Clone)]
pub struct Screenshot {
    pub info: ScreenshotInfo,
    /// JPEG bytes. Held in memory only; nothing is written to disk unless the
    /// user asked for recording.
    pub jpeg: Vec<u8>,
}

/// A captured display before resize and JPEG encoding.
///
/// The rolling cache compares a tiny grayscale preview at this point. Keeping
/// this intermediate form means an unchanged desktop never pays for another
/// resize/encode and never allocates another retained JPEG.
pub struct CapturedScreen {
    pub display: String,
    pub source_width: u32,
    pub source_height: u32,
    pub capture_ms: u64,
    pub(crate) image: image::DynamicImage,
}

impl std::fmt::Debug for CapturedScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapturedScreen")
            .field("display", &self.display)
            .field("source_width", &self.source_width)
            .field("source_height", &self.source_height)
            .field("capture_ms", &self.capture_ms)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Screenshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never dump the pixels into a log.
        f.debug_struct("Screenshot")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl Screenshot {
    /// A data URI, which is how the multimodal APIs take an inline image.
    pub fn to_data_uri(&self) -> String {
        use base64::Engine as _;
        format!(
            "data:image/jpeg;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&self.jpeg)
        )
    }
}

/// Capture one monitor by name, or the primary when unnamed.
///
/// Blocking: it talks to the graphics stack. Callers run it off the async
/// runtime.
pub fn capture(display: Option<&str>) -> Result<Screenshot> {
    prepare(capture_image(display)?)
}

/// Capture one monitor without doing the expensive resize/JPEG preparation.
///
/// Blocking: callers must keep this and [`prepare`] off the async runtime.
pub fn capture_image(display: Option<&str>) -> Result<CapturedScreen> {
    let began = Instant::now();

    let monitors = xcap::Monitor::all()
        .map_err(|error| AppError::internal(format!("could not list monitors: {error}")))?;

    let monitor = match display {
        Some(wanted) => monitors
            .into_iter()
            .find(|monitor| monitor.name().is_ok_and(|name| name == wanted))
            .ok_or_else(|| {
                AppError::validation(format!("no display named `{wanted}` is attached"))
            })?,
        None => monitors
            .into_iter()
            .find(|monitor| monitor.is_primary().unwrap_or(false))
            .ok_or_else(|| AppError::internal("no primary monitor was reported"))?,
    };

    let name = monitor.name().unwrap_or_else(|_| "unknown".to_owned());
    let image = monitor
        .capture_image()
        .map_err(|error| AppError::internal(format!("could not capture `{name}`: {error}")))?;

    Ok(CapturedScreen {
        display: name,
        source_width: image.width(),
        source_height: image.height(),
        capture_ms: began.elapsed().as_millis() as u64,
        image: image::DynamicImage::ImageRgba8(image),
    })
}

/// Resize and encode a raw capture after the rolling-cache change check.
pub fn prepare(captured: CapturedScreen) -> Result<Screenshot> {
    let CapturedScreen {
        display: display_name,
        source_width,
        source_height,
        capture_ms,
        image,
    } = captured;

    let encode_began = Instant::now();
    let resized = resize_to_fit(image, FIRST_PASS_MAX_EDGE);
    let (width, height) = (resized.width(), resized.height());
    let jpeg = encode_jpeg(&resized)?;
    let encode_ms = encode_began.elapsed().as_millis() as u64;

    tracing::info!(
        target: "vision",
        monitor = %display_name,
        source = format!("{source_width}x{source_height}"),
        sent = format!("{width}x{height}"),
        kilobytes = jpeg.len() / 1024,
        capture_ms,
        encode_ms,
        "screen captured"
    );

    Ok(Screenshot {
        info: ScreenshotInfo {
            display: display_name,
            source_width,
            source_height,
            width,
            height,
            bytes: jpeg.len(),
            capture_ms,
            encode_ms,
        },
        jpeg,
    })
}

/// Shrink so the long edge is at most `max_edge`, preserving aspect ratio.
///
/// An image already smaller is left alone: upscaling adds bytes and no detail.
pub fn resize_to_fit(image: image::DynamicImage, max_edge: u32) -> image::DynamicImage {
    let (width, height) = (image.width(), image.height());
    let longest = width.max(height);

    if longest <= max_edge || longest == 0 {
        return image;
    }

    let scale = f64::from(max_edge) / f64::from(longest);
    let target_width = ((f64::from(width) * scale).round() as u32).max(1);
    let target_height = ((f64::from(height) * scale).round() as u32).max(1);

    // Two stages, because one is unusably slow.
    //
    // Lanczos3 has a support of three source pixels per output pixel *per unit
    // of scale*, so shrinking a 4K screen straight to 1280 makes its kernel
    // about eighteen taps wide on each axis. Measured on a real display that
    // was a p95 of 4.5 seconds for a screenshot — the entire latency budget,
    // spent before the model had seen anything.
    //
    // A cheap box filter down to twice the target first cuts the source by an
    // order of magnitude, and the Lanczos3 pass that follows is then a 2:1
    // shrink where its kernel is small. The quality that matters is preserved:
    // the final antialiasing step, the one that keeps a monospace glyph
    // readable, is still Lanczos3.
    let prefiltered = if longest > max_edge * 2 {
        image.thumbnail(target_width * 2, target_height * 2)
    } else {
        image
    };

    prefiltered.resize_exact(
        target_width,
        target_height,
        image::imageops::FilterType::Lanczos3,
    )
}

/// Encode for sending. Public so document ingestion prepares images the same
/// way the screen path does, rather than inventing a second set of settings.
pub fn encode_jpeg(image: &image::DynamicImage) -> Result<Vec<u8>> {
    let mut jpeg = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY);

    // JPEG has no alpha; converting first avoids a surprising failure on a
    // screenshot that happens to carry one.
    encoder
        .encode_image(&image::DynamicImage::ImageRgb8(image.to_rgb8()))
        .map_err(|error| AppError::internal(format!("could not encode the screenshot: {error}")))?;

    Ok(jpeg)
}

/// Displays available to capture.
pub fn displays() -> Result<Vec<String>> {
    Ok(xcap::Monitor::all()
        .map_err(|error| AppError::internal(format!("could not list monitors: {error}")))?
        .into_iter()
        .filter_map(|monitor| monitor.name().ok())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, RgbaImage};

    fn image_of(width: u32, height: u32) -> DynamicImage {
        DynamicImage::ImageRgba8(RgbaImage::new(width, height))
    }

    #[test]
    fn a_large_screen_is_shrunk_to_the_target_long_edge() {
        let resized = resize_to_fit(image_of(3_840, 2_160), FIRST_PASS_MAX_EDGE);

        assert_eq!(resized.width(), FIRST_PASS_MAX_EDGE);
        assert_eq!(resized.height(), 720, "aspect ratio is preserved");
    }

    #[test]
    fn a_portrait_screen_is_bounded_by_its_height() {
        let resized = resize_to_fit(image_of(1_080, 1_920), FIRST_PASS_MAX_EDGE);

        assert_eq!(resized.height(), FIRST_PASS_MAX_EDGE);
        assert_eq!(resized.width(), 720);
    }

    #[test]
    fn a_small_screen_is_left_alone_rather_than_upscaled() {
        // Upscaling adds bytes and no detail.
        let resized = resize_to_fit(image_of(800, 600), FIRST_PASS_MAX_EDGE);
        assert_eq!((resized.width(), resized.height()), (800, 600));
    }

    #[test]
    fn an_image_exactly_at_the_limit_is_untouched() {
        let resized = resize_to_fit(image_of(FIRST_PASS_MAX_EDGE, 100), FIRST_PASS_MAX_EDGE);
        assert_eq!(resized.width(), FIRST_PASS_MAX_EDGE);
    }

    #[test]
    fn an_extreme_aspect_ratio_never_collapses_to_zero() {
        // A 0-pixel dimension makes the encoder fail rather than the resize.
        let resized = resize_to_fit(image_of(10_000, 3), 1_280);
        assert!(resized.height() >= 1);
        assert_eq!(resized.width(), 1_280);
    }

    #[test]
    fn encoding_produces_a_real_jpeg() {
        let jpeg = encode_jpeg(&image_of(64, 64)).expect("encodes");

        assert!(jpeg.len() > 100);
        // JPEG start-of-image marker.
        assert_eq!(&jpeg[..2], &[0xff, 0xd8]);
    }

    #[test]
    fn shrinking_a_screen_makes_it_dramatically_smaller_to_send() {
        // The whole reason the resize exists.
        let full = encode_jpeg(&image_of(3_840, 2_160)).expect("encodes");
        let shrunk = encode_jpeg(&resize_to_fit(image_of(3_840, 2_160), FIRST_PASS_MAX_EDGE))
            .expect("encodes");

        assert!(
            shrunk.len() < full.len(),
            "the resized screenshot must be cheaper to upload"
        );
    }

    #[test]
    fn a_data_uri_is_shaped_the_way_the_apis_expect() {
        let shot = Screenshot {
            info: ScreenshotInfo {
                display: "test".into(),
                source_width: 8,
                source_height: 8,
                width: 8,
                height: 8,
                bytes: 3,
                capture_ms: 1,
                encode_ms: 1,
            },
            jpeg: vec![0xff, 0xd8, 0xff],
        };

        let uri = shot.to_data_uri();
        assert!(uri.starts_with("data:image/jpeg;base64,"));
        assert!(uri.len() > "data:image/jpeg;base64,".len());
    }

    #[test]
    fn debug_output_does_not_dump_the_pixels() {
        let shot = Screenshot {
            info: ScreenshotInfo {
                display: "test".into(),
                source_width: 8,
                source_height: 8,
                width: 8,
                height: 8,
                bytes: 3,
                capture_ms: 1,
                encode_ms: 1,
            },
            jpeg: vec![0xde, 0xad, 0xbe, 0xef],
        };

        let rendered = format!("{shot:?}");
        assert!(rendered.contains("Screenshot"));
        assert!(!rendered.contains("222"), "raw bytes must not reach a log");
    }

    /// Enumeration must not panic on whatever hardware is present, and must not
    /// require a display (CI runners have none).
    #[test]
    fn listing_displays_succeeds_or_fails_cleanly() {
        match displays() {
            Ok(names) => {
                for name in names {
                    assert!(!name.is_empty());
                }
            }
            Err(error) => assert_eq!(error.kind(), "internal"),
        }
    }
}
