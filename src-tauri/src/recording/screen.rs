//! Screen capture during a recording.
//!
//! This writes a timestamped sequence of still frames, not an encoded video.
//! That is a deliberate limit rather than an oversight: encoding H.264 needs a
//! codec this application does not otherwise carry, and shipping one to produce
//! a file nobody watches in full would be a large dependency for a small
//! return. What the recording is actually for — checking what was on screen
//! when a particular thing was said — a frame sequence answers directly.
//!
//! Frames are the same JPEGs the vision path produces — already encoded, and
//! resized to the edge limit the models take. Re-capturing at full resolution
//! purely for the recording would double the cost of every frame to preserve
//! detail nobody is going to read back. Each frame gets a manifest line, so a
//! crash costs the frame in flight and nothing else.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};
use crate::vision;

/// The frame manifest inside a recording directory.
pub const MANIFEST: &str = "frames.jsonl";

/// Never capture faster than this, whatever the configuration says.
///
/// A screen capture costs real CPU and a full-resolution copy; at some point it
/// competes with the audio pipeline, and dropped audio is worse than a coarser
/// timelapse.
pub const MIN_INTERVAL_MS: u64 = 1_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameRecord {
    /// Milliseconds since the recording started.
    pub at_ms: u64,
    pub file: String,
    pub display: String,
    pub width: u32,
    pub height: u32,
}

/// Writes screen frames and their manifest.
#[derive(Debug)]
pub struct FrameWriter {
    directory: PathBuf,
    index: u32,
    manifest: std::fs::File,
}

impl FrameWriter {
    pub fn create(directory: &Path) -> Result<Self> {
        let frames = directory.join("frames");
        std::fs::create_dir_all(&frames).map_err(|error| AppError::io(&frames, error))?;

        // A recording can temporarily disable screen capture while audio keeps
        // running (privacy toggle or `record_screen` change). Recreating the
        // writer must continue the existing sequence; starting at zero would
        // overwrite prior JPEGs and append duplicate manifest paths.
        let index = next_frame_index(directory, &frames)?;

        let path = directory.join(MANIFEST);
        let manifest = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|error| AppError::io(&path, error))?;

        Ok(Self {
            directory: directory.to_path_buf(),
            index,
            manifest,
        })
    }

    /// Capture one frame of the given display and record it.
    pub fn capture(&mut self, display: Option<&str>, at_ms: u64) -> Result<FrameRecord> {
        let shot = vision::capture(display)?;
        let name = format!("frames/{:06}.jpg", self.index);
        let path = self.directory.join(&name);

        std::fs::write(&path, &shot.jpeg).map_err(|error| AppError::io(&path, error))?;

        let record = FrameRecord {
            at_ms,
            file: name,
            display: shot.info.display,
            width: shot.info.width,
            height: shot.info.height,
        };

        let line = serde_json::to_string(&record)
            .map_err(|error| AppError::internal(format!("could not encode frame: {error}")))?;
        writeln!(self.manifest, "{line}")
            .and_then(|()| self.manifest.flush())
            .map_err(|error| AppError::io(self.directory.join(MANIFEST), error))?;

        self.index += 1;
        Ok(record)
    }

    pub const fn captured(&self) -> u32 {
        self.index
    }
}

fn next_frame_index(directory: &Path, frames: &Path) -> Result<u32> {
    let manifest_next = read_manifest(directory)?
        .into_iter()
        .filter_map(|record| {
            Path::new(&record.file)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .and_then(|stem| stem.parse::<u32>().ok())
        })
        .max()
        .and_then(|index| index.checked_add(1))
        .unwrap_or(0);

    let files_next = std::fs::read_dir(frames)
        .map_err(|error| AppError::io(frames, error))?
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            (path.extension().and_then(|ext| ext.to_str()) == Some("jpg"))
                .then(|| {
                    path.file_stem()
                        .and_then(|stem| stem.to_str())
                        .and_then(|stem| stem.parse::<u32>().ok())
                })
                .flatten()
        })
        .max()
        .and_then(|index| index.checked_add(1))
        .unwrap_or(0);

    Ok(manifest_next.max(files_next))
}

/// Read a recording's frame manifest.
pub fn read_manifest(directory: &Path) -> Result<Vec<FrameRecord>> {
    let path = directory.join(MANIFEST);
    if !path.exists() {
        return Ok(Vec::new());
    }

    let text = std::fs::read_to_string(&path).map_err(|error| AppError::io(&path, error))?;
    Ok(text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect())
}

/// The interval to capture at, floored so screen capture cannot starve audio.
pub const fn interval_ms(requested_ms: u64) -> u64 {
    if requested_ms < MIN_INTERVAL_MS {
        MIN_INTERVAL_MS
    } else {
        requested_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_capture_interval_is_floored_so_frames_cannot_starve_audio() {
        // Dropped audio is worse than a coarser timelapse.
        assert_eq!(interval_ms(0), MIN_INTERVAL_MS);
        assert_eq!(interval_ms(250), MIN_INTERVAL_MS);
        assert_eq!(interval_ms(5_000), 5_000);
    }

    #[test]
    fn a_writer_creates_the_frames_directory() {
        let directory = tempfile::tempdir().expect("temp dir");
        let writer = FrameWriter::create(directory.path()).expect("created");

        assert!(directory.path().join("frames").is_dir());
        assert_eq!(writer.captured(), 0);
    }

    #[test]
    fn frames_round_trip_through_the_manifest() {
        let directory = tempfile::tempdir().expect("temp dir");
        FrameWriter::create(directory.path()).expect("created");

        let record = FrameRecord {
            at_ms: 1_500,
            file: "frames/000000.jpg".into(),
            display: "DISPLAY1".into(),
            width: 2_560,
            height: 1_440,
        };
        let path = directory.path().join(MANIFEST);
        std::fs::write(
            &path,
            format!("{}\n", serde_json::to_string(&record).expect("encoded")),
        )
        .expect("write");

        assert_eq!(read_manifest(directory.path()).expect("read"), vec![record]);
    }

    #[test]
    fn recreating_a_writer_continues_after_existing_frames() {
        let directory = tempfile::tempdir().expect("temp dir");
        let frames = directory.path().join("frames");
        std::fs::create_dir_all(&frames).expect("frames directory");
        std::fs::write(frames.join("000004.jpg"), b"existing").expect("frame");
        std::fs::write(
            directory.path().join(MANIFEST),
            "{\"atMs\":0,\"file\":\"frames/000002.jpg\",\"display\":\"D\",\"width\":1,\"height\":1}\n",
        )
        .expect("manifest");

        let writer = FrameWriter::create(directory.path()).expect("recreated");

        assert_eq!(writer.captured(), 5);
    }

    #[test]
    fn a_torn_frame_line_is_skipped_rather_than_failing_the_read() {
        let directory = tempfile::tempdir().expect("temp dir");
        let path = directory.path().join(MANIFEST);
        std::fs::write(
            &path,
            "{\"atMs\":0,\"file\":\"frames/000000.jpg\",\"display\":\"D\",\"width\":1,\"height\":1}\n{\"atMs\":1,\"fi",
        )
        .expect("write");

        assert_eq!(read_manifest(directory.path()).expect("read").len(), 1);
    }

    #[test]
    fn a_missing_frame_manifest_reads_as_empty() {
        let directory = tempfile::tempdir().expect("temp dir");
        assert!(read_manifest(directory.path()).expect("read").is_empty());
    }
}
