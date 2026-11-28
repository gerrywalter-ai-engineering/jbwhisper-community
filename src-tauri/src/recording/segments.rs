//! Segmented, crash-safe capture.
//!
//! A ninety-minute interview is not written as one file. It is written as a
//! sequence of short raw-PCM segments plus an append-only manifest, for the
//! same reason the session log is JSONL: the failure that matters is the one
//! that happens eighty-nine minutes in.
//!
//! Raw PCM has no header to be wrong about and no index to lose. A power cut
//! costs the samples that were still in the OS buffer — a fraction of a second
//! — and everything before it is already readable. Recovery is then a matter of
//! finding the segments and writing one header over them.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::audio::AudioSource;
use crate::error::{AppError, Result};
use crate::recording::wav::Format;

/// The manifest filename inside a recording directory.
pub const MANIFEST: &str = "segments.jsonl";

/// Written once a recording has been merged and validated.
///
/// Its absence is what marks a recording as interrupted, which is how recovery
/// finds work to do after a crash.
pub const COMPLETE: &str = "complete.json";

/// One finished segment, as recorded in the manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentRecord {
    pub index: u32,
    pub source: AudioSource,
    /// Relative to the recording directory, so a moved recording still merges.
    pub file: String,
    pub pcm_bytes: u64,
    pub sample_rate: u32,
    /// Milliseconds since the recording started.
    pub started_at_ms: u64,
}

impl SegmentRecord {
    pub fn duration_ms(&self) -> u64 {
        Format::mono_16bit(self.sample_rate).duration_ms(self.pcm_bytes)
    }
}

/// Writes one source's audio as a run of segments.
#[derive(Debug)]
pub struct SegmentWriter {
    directory: PathBuf,
    source: AudioSource,
    sample_rate: u32,
    /// Bytes after which the current segment is closed and the next begun.
    segment_bytes: u64,
    index: u32,
    written: u64,
    started_at_ms: u64,
    current: Option<BufWriter<File>>,
    manifest: File,
}

impl SegmentWriter {
    /// Open a writer, creating the recording directory if needed.
    ///
    /// `segment_seconds` is clamped to at least one: a zero-second segment
    /// would close a file per frame and turn the recording into a directory
    /// listing.
    pub fn create(
        directory: &Path,
        source: AudioSource,
        sample_rate: u32,
        segment_seconds: u32,
    ) -> Result<Self> {
        std::fs::create_dir_all(directory).map_err(|source| AppError::io(directory, source))?;

        let manifest_path = directory.join(MANIFEST);
        let manifest = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&manifest_path)
            .map_err(|error| AppError::io(&manifest_path, error))?;

        let format = Format::mono_16bit(sample_rate);
        Ok(Self {
            directory: directory.to_path_buf(),
            source,
            sample_rate,
            segment_bytes: u64::from(format.byte_rate()) * u64::from(segment_seconds.max(1)),
            index: 0,
            written: 0,
            started_at_ms: 0,
            current: None,
            manifest,
        })
    }

    /// Append PCM, rolling to a new segment when the current one is full.
    pub fn write(&mut self, pcm: &[u8], at_ms: u64) -> Result<()> {
        if pcm.is_empty() {
            return Ok(());
        }

        if self.current.is_none() {
            self.open_segment(at_ms)?;
        }

        let path = self.segment_path(self.index);
        let writer = self
            .current
            .as_mut()
            .ok_or_else(|| AppError::internal("no open segment"))?;
        writer
            .write_all(pcm)
            .map_err(|error| AppError::io(&path, error))?;
        self.written += pcm.len() as u64;

        if self.written >= self.segment_bytes {
            self.close_segment()?;
        }
        Ok(())
    }

    /// Close the segment in progress and record it.
    ///
    /// Called on a clean stop. A crash skips this, which is exactly why the
    /// manifest is not the only source of truth during recovery.
    pub fn finish(&mut self) -> Result<()> {
        self.close_segment()
    }

    fn segment_path(&self, index: u32) -> PathBuf {
        self.directory
            .join(format!("{}-{index:05}.pcm", self.source.as_str()))
    }

    fn open_segment(&mut self, at_ms: u64) -> Result<()> {
        let path = self.segment_path(self.index);
        let file = File::create(&path).map_err(|error| AppError::io(&path, error))?;

        self.current = Some(BufWriter::new(file));
        self.written = 0;
        self.started_at_ms = at_ms;
        Ok(())
    }

    fn close_segment(&mut self) -> Result<()> {
        let Some(mut writer) = self.current.take() else {
            return Ok(());
        };
        let path = self.segment_path(self.index);

        writer.flush().map_err(|error| AppError::io(&path, error))?;
        // Ask the OS to put it on the platter. Without this, a crash can lose a
        // segment the manifest already claims exists.
        writer
            .get_ref()
            .sync_all()
            .map_err(|error| AppError::io(&path, error))?;
        drop(writer);

        let record = SegmentRecord {
            index: self.index,
            source: self.source,
            file: path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
            pcm_bytes: self.written,
            sample_rate: self.sample_rate,
            started_at_ms: self.started_at_ms,
        };

        let line = serde_json::to_string(&record)
            .map_err(|error| AppError::internal(format!("could not encode segment: {error}")))?;
        writeln!(self.manifest, "{line}")
            .and_then(|()| self.manifest.flush())
            .map_err(|error| AppError::io(self.directory.join(MANIFEST), error))?;

        self.index += 1;
        self.written = 0;
        Ok(())
    }
}

/// Read a recording's manifest.
///
/// A malformed line is skipped for the same reason it is in the session log:
/// eighty-nine minutes beats none.
pub fn read_manifest(directory: &Path) -> Result<Vec<SegmentRecord>> {
    let path = directory.join(MANIFEST);
    if !path.exists() {
        return Ok(Vec::new());
    }

    let text = std::fs::read_to_string(&path).map_err(|error| AppError::io(&path, error))?;
    Ok(text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| match serde_json::from_str(line) {
            Ok(record) => Some(record),
            Err(error) => {
                tracing::warn!(target: "recording", %error, "skipping unreadable segment record");
                None
            }
        })
        .collect())
}

/// Find segments on disk that the manifest never got to mention.
///
/// This is the crash case: the samples were written and the process died before
/// the record was appended. The file is right there — refusing to merge it
/// because a line is missing would throw away real audio.
pub fn orphaned(directory: &Path, known: &[SegmentRecord], sample_rate: u32) -> Vec<SegmentRecord> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };

    let mut found: Vec<SegmentRecord> = entries
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "pcm"))
        .filter_map(|path| {
            let name = path.file_name()?.to_string_lossy().into_owned();
            if known.iter().any(|record| record.file == name) {
                return None;
            }

            let (source, index) = parse_name(&name)?;
            let bytes = std::fs::metadata(&path).ok()?.len();
            if bytes == 0 {
                // An empty segment is the one the crash was in the middle of
                // opening. There is nothing in it to recover.
                return None;
            }

            Some(SegmentRecord {
                index,
                source,
                file: name,
                pcm_bytes: bytes,
                sample_rate,
                started_at_ms: 0,
            })
        })
        .collect();

    found.sort_by_key(|record| (record.source.as_str(), record.index));
    found
}

/// Pull the source and index back out of a segment filename.
fn parse_name(name: &str) -> Option<(AudioSource, u32)> {
    let stem = name.strip_suffix(".pcm")?;
    let (source, index) = stem.rsplit_once('-')?;

    Some((source.parse().ok()?, index.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 16_000;

    fn writer(directory: &Path, seconds: u32) -> SegmentWriter {
        SegmentWriter::create(directory, AudioSource::System, RATE, seconds).expect("created")
    }

    /// One second of 16 kHz mono 16-bit audio.
    fn second() -> Vec<u8> {
        vec![0u8; 32_000]
    }

    #[test]
    fn audio_is_split_into_segments_of_the_configured_length() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut writer = writer(directory.path(), 2);

        for index in 0..5 {
            writer.write(&second(), index * 1_000).expect("written");
        }
        writer.finish().expect("finished");

        let records = read_manifest(directory.path()).expect("manifest");
        assert_eq!(records.len(), 3, "two full segments and the tail");
        assert_eq!(records[0].pcm_bytes, 64_000);
        assert_eq!(records[1].pcm_bytes, 64_000);
        assert_eq!(records[2].pcm_bytes, 32_000);
    }

    #[test]
    fn each_segment_records_when_it_started() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut writer = writer(directory.path(), 1);

        writer.write(&second(), 0).expect("written");
        writer.write(&second(), 1_000).expect("written");
        writer.finish().expect("finished");

        let records = read_manifest(directory.path()).expect("manifest");
        assert_eq!(records[0].started_at_ms, 0);
        assert_eq!(records[1].started_at_ms, 1_000);
    }

    #[test]
    fn a_zero_second_segment_length_does_not_produce_a_file_per_frame() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut writer = writer(directory.path(), 0);

        writer.write(&vec![0u8; 640], 0).expect("written");
        writer.finish().expect("finished");

        assert_eq!(read_manifest(directory.path()).expect("manifest").len(), 1);
    }

    #[test]
    fn writing_nothing_creates_nothing() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut writer = writer(directory.path(), 1);

        writer.write(&[], 0).expect("written");
        writer.finish().expect("finished");

        assert!(read_manifest(directory.path())
            .expect("manifest")
            .is_empty());
    }

    #[test]
    fn a_segment_the_manifest_never_mentioned_is_still_recovered() {
        // The crash case: samples written, the process died before the record
        // was appended. Refusing it would throw away real audio.
        let directory = tempfile::tempdir().expect("temp dir");
        let mut writer = writer(directory.path(), 1);
        writer.write(&second(), 0).expect("written");
        writer.finish().expect("finished");

        std::fs::write(directory.path().join("system-00001.pcm"), second()).expect("orphan");

        let known = read_manifest(directory.path()).expect("manifest");
        let orphans = orphaned(directory.path(), &known, RATE);

        assert_eq!(orphans.len(), 1);
        assert_eq!(orphans[0].index, 1);
        assert_eq!(orphans[0].source, AudioSource::System);
        assert_eq!(orphans[0].pcm_bytes, 32_000);
    }

    #[test]
    fn an_empty_orphan_is_not_recovered() {
        // The segment the crash caught mid-open. There is nothing in it.
        let directory = tempfile::tempdir().expect("temp dir");
        std::fs::write(directory.path().join("system-00000.pcm"), []).expect("empty");

        assert!(orphaned(directory.path(), &[], RATE).is_empty());
    }

    #[test]
    fn segments_already_in_the_manifest_are_not_counted_twice() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut writer = writer(directory.path(), 1);
        writer.write(&second(), 0).expect("written");
        writer.finish().expect("finished");

        let known = read_manifest(directory.path()).expect("manifest");
        assert!(orphaned(directory.path(), &known, RATE).is_empty());
    }

    #[test]
    fn a_segment_filename_round_trips() {
        assert_eq!(
            parse_name("microphone-00042.pcm"),
            Some((AudioSource::Microphone, 42))
        );
        assert_eq!(
            parse_name("system-00000.pcm"),
            Some((AudioSource::System, 0))
        );
        assert_eq!(parse_name("nonsense.pcm"), None);
        assert_eq!(parse_name("system-00000.wav"), None);
        assert_eq!(parse_name("unknown-00000.pcm"), None);
    }

    #[test]
    fn a_missing_manifest_reads_as_empty_rather_than_failing() {
        let directory = tempfile::tempdir().expect("temp dir");
        assert!(read_manifest(directory.path()).expect("read").is_empty());
    }

    #[test]
    fn a_torn_manifest_line_costs_one_segment_not_the_recording() {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut writer = writer(directory.path(), 1);
        writer.write(&second(), 0).expect("written");
        writer.finish().expect("finished");

        let path = directory.path().join(MANIFEST);
        let mut raw = std::fs::read_to_string(&path).expect("read");
        raw.push_str("{\"index\":1,\"sour");
        std::fs::write(&path, raw).expect("write");

        assert_eq!(read_manifest(directory.path()).expect("manifest").len(), 1);
    }

    #[test]
    fn a_segment_reports_its_duration() {
        let record = SegmentRecord {
            index: 0,
            source: AudioSource::System,
            file: "system-00000.pcm".into(),
            pcm_bytes: 64_000,
            sample_rate: RATE,
            started_at_ms: 0,
        };
        assert_eq!(record.duration_ms(), 2_000);
    }
}
