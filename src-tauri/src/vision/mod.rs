//! Screen capture and frontier vision.
//!
//! ```text
//!   monitor ─► capture ─► resize ─► JPEG ─► multimodal model ─► reading
//! ```
//!
//! The resize is the interesting part. A 4K screenshot is several megabytes and
//! a few seconds of upload, which is the whole latency budget spent before the
//! model has seen anything. Shrinking to a ~1280px long edge keeps a monospace
//! glyph readable while making the upload an order of magnitude cheaper —
//! readable code being the entire point.
//!
//! The model looks at the actual pixels. There is no OCR heuristic, no "this
//! looks like a stack trace" rule and no cached description: real inference or
//! the feature does not run.

pub mod analysis;
pub mod ask;
pub mod attachment;
pub mod binding;
pub mod cache;
pub mod capture;
pub mod displays;

pub use analysis::{analyse, analyse_with_fidelity, require_legible, ScreenAnalysis};
pub use cache::{
    AnalysisKey, CaptureResult, ScreenCacheStats, ScreenContextCache, ScreenContextView,
    ScreenFrameMetadata,
};
pub use capture::{capture, displays, Screenshot, ScreenshotInfo};
