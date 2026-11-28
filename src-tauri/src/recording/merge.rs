//! Merging, validation, and cleanup.
//!
//! The segments are the recording; the WAV is a convenience built from them.
//! That ordering is what makes the segments safe to keep and the merge safe to
//! repeat: merging reads, it never consumes, so a merge interrupted halfway can
//! simply be run again.
//!
//! Nothing here deletes anything on its own. Cleanup is a separate call that
//! refuses without an explicit confirmation, because the segments are the only
//! copy of an interview that cannot be recorded twice.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::audio::AudioSource;
use crate::error::{AppError, Result};
use crate::recording::segments::{self, SegmentRecord, COMPLETE};
use crate::recording::wav::{self, Format};

/// What a finished recording contains.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergedTrack {
    pub source: AudioSource,
    pub file: String,
    pub duration_ms: u64,
    pub segments: usize,
    /// Segments that were on disk but missing from the manifest — the tail a
    /// crash left behind.
    pub recovered_segments: usize,
}

/// The marker written once a recording has been merged and validated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Completion {
    pub tracks: Vec<MergedTrack>,
    /// Whether every merged file's header agrees with its contents.
    pub validated: bool,
}

/// Merge a recording directory's segments into one WAV per source.
///
/// Reads only. The segments stay where they are until [`cleanup`] is called
/// with a confirmation, so an interrupted merge can be run again and a merge
/// that produced something wrong can be inspected against its inputs.
pub fn merge(directory: &Path, sample_rate: u32) -> Result<Completion> {
    if !directory.is_dir() {
        return Err(AppError::validation(format!(
            "{} is not a recording directory",
            directory.display()
        )));
    }

    let known = segments::read_manifest(directory)?;
    let recovered = segments::orphaned(directory, &known, sample_rate);
    if !recovered.is_empty() {
        tracing::info!(
            target: "recording",
            count = recovered.len(),
            "recovering segments the manifest never recorded"
        );
    }

    let mut tracks = Vec::new();
    for source in AudioSource::ALL {
        let mut ordered: Vec<&SegmentRecord> = known
            .iter()
            .chain(recovered.iter())
            .filter(|record| record.source == *source)
            .collect();
        if ordered.is_empty() {
            continue;
        }
        ordered.sort_by_key(|record| record.index);

        let recovered_here = ordered
            .iter()
            .filter(|record| !known.iter().any(|existing| existing.file == record.file))
            .count();

        tracks.push(write_track(
            directory,
            *source,
            &ordered,
            sample_rate,
            recovered_here,
        )?);
    }

    if tracks.is_empty() {
        return Err(AppError::validation(format!(
            "{} contains no audio to merge",
            directory.display()
        )));
    }

    let completion = Completion {
        validated: validate(directory, &tracks),
        tracks,
    };

    let marker = directory.join(COMPLETE);
    let encoded = serde_json::to_vec_pretty(&completion)
        .map_err(|error| AppError::internal(format!("could not encode completion: {error}")))?;
    std::fs::write(&marker, encoded).map_err(|error| AppError::io(&marker, error))?;

    Ok(completion)
}

/// Concatenate one source's segments into a single WAV.
fn write_track(
    directory: &Path,
    source: AudioSource,
    ordered: &[&SegmentRecord],
    sample_rate: u32,
    recovered_segments: usize,
) -> Result<MergedTrack> {
    let format = Format::mono_16bit(sample_rate);
    let name = format!("{}.wav", source.as_str());
    let path = directory.join(&name);

    let mut output = std::fs::File::create(&path).map_err(|error| AppError::io(&path, error))?;
    // Zero for now; the real length is patched in once it is known. Writing a
    // placeholder and correcting it beats buffering ninety minutes in memory.
    wav::write_header(&mut output, format, 0).map_err(|error| AppError::io(&path, error))?;

    let mut pcm_bytes: u64 = 0;
    for record in ordered {
        let segment = directory.join(&record.file);
        let samples = match std::fs::read(&segment) {
            Ok(samples) => samples,
            Err(error) => {
                // A segment named by the manifest but gone from disk is a real
                // loss, and skipping it beats refusing to merge the rest.
                tracing::warn!(target: "recording", path = %segment.display(), %error, "skipping unreadable segment");
                continue;
            }
        };

        output
            .write_all(&samples)
            .map_err(|error| AppError::io(&path, error))?;
        pcm_bytes += samples.len() as u64;
    }

    wav::patch_sizes(&mut output, u32::try_from(pcm_bytes).unwrap_or(u32::MAX))
        .map_err(|error| AppError::io(&path, error))?;
    output
        .sync_all()
        .map_err(|error| AppError::io(&path, error))?;

    Ok(MergedTrack {
        source,
        file: name,
        duration_ms: format.duration_ms(pcm_bytes),
        segments: ordered.len(),
        recovered_segments,
    })
}

/// Check that every merged file is a WAV whose header matches its contents.
///
/// Worth doing rather than assuming: this is the last point at which the
/// segments still exist to merge again.
fn validate(directory: &Path, tracks: &[MergedTrack]) -> bool {
    let mut ok = true;

    for track in tracks {
        let path = directory.join(&track.file);
        match wav::describe(&path) {
            Ok(described) if described.is_consistent() => {}
            Ok(described) => {
                tracing::error!(
                    target: "recording",
                    path = %path.display(),
                    declared = described.declared_pcm_bytes,
                    actual = described.actual_pcm_bytes,
                    "merged file header disagrees with its contents"
                );
                ok = false;
            }
            Err(error) => {
                tracing::error!(target: "recording", path = %path.display(), %error, "merged file is unreadable");
                ok = false;
            }
        }
    }

    ok
}

/// Recordings on disk that were never merged.
///
/// The absence of the completion marker is the signal. A directory listed here
/// is an interview whose audio survived a crash and is waiting to be recovered.
pub fn unfinished(recordings_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(recordings_dir) else {
        return Vec::new();
    };

    let mut found: Vec<PathBuf> = entries
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && !path.join(COMPLETE).exists())
        .filter(|path| {
            // A directory with no segments is not an unfinished recording, it
            // is an empty directory.
            std::fs::read_dir(path).is_ok_and(|mut entries| {
                entries.any(|entry| {
                    entry.is_ok_and(|entry| {
                        entry
                            .path()
                            .extension()
                            .is_some_and(|extension| extension == "pcm")
                    })
                })
            })
        })
        .collect();

    found.sort();
    found
}

/// Delete the raw segments of a merged recording.
///
/// Refuses without `confirmed` when the configuration asks for confirmation,
/// and refuses outright if the recording was never merged. The segments are the
/// only copy of an interview that cannot be recorded twice; the merged WAV is
/// the derived artefact, and deleting the source before the derivative is
/// verified is how people lose things.
pub fn cleanup(directory: &Path, confirm_required: bool, confirmed: bool) -> Result<usize> {
    if confirm_required && !confirmed {
        return Err(AppError::validation(
            "the recording's raw segments were not deleted: confirmation is required",
        ));
    }

    let marker = directory.join(COMPLETE);
    if !marker.exists() {
        return Err(AppError::validation(format!(
            "{} has not been merged yet; its segments are the only copy",
            directory.display()
        )));
    }

    let completion: Completion = serde_json::from_slice(
        &std::fs::read(&marker).map_err(|error| AppError::io(&marker, error))?,
    )
    .map_err(|error| AppError::validation(format!("unreadable completion marker: {error}")))?;

    if !completion.validated {
        return Err(AppError::validation(format!(
            "{} did not validate; its segments are kept",
            directory.display()
        )));
    }

    let mut removed = 0;
    let entries = std::fs::read_dir(directory).map_err(|error| AppError::io(directory, error))?;
    for path in entries
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "pcm"))
    {
        match std::fs::remove_file(&path) {
            Ok(()) => removed += 1,
            Err(error) => {
                tracing::warn!(target: "recording", path = %path.display(), %error, "could not remove segment");
            }
        }
    }

    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::segments::SegmentWriter;

    const RATE: u32 = 16_000;

    fn second() -> Vec<u8> {
        vec![7u8; 32_000]
    }

    /// A recording of `seconds` seconds of system audio, in one-second segments.
    fn recorded(seconds: u64) -> tempfile::TempDir {
        let directory = tempfile::tempdir().expect("temp dir");
        let mut writer =
            SegmentWriter::create(directory.path(), AudioSource::System, RATE, 1).expect("created");

        for index in 0..seconds {
            writer.write(&second(), index * 1_000).expect("written");
        }
        writer.finish().expect("finished");
        directory
    }

    #[test]
    fn segments_merge_into_one_playable_file() {
        let directory = recorded(3);
        let completion = merge(directory.path(), RATE).expect("merged");

        assert!(completion.validated);
        assert_eq!(completion.tracks.len(), 1);
        assert_eq!(completion.tracks[0].duration_ms, 3_000);
        assert_eq!(completion.tracks[0].segments, 3);

        let described = wav::describe(&directory.path().join("system.wav")).expect("described");
        assert!(described.is_consistent());
        assert_eq!(described.actual_pcm_bytes, 96_000);
    }

    #[test]
    fn merging_does_not_consume_the_segments() {
        // An interrupted merge has to be repeatable.
        let directory = recorded(2);
        merge(directory.path(), RATE).expect("merged");

        assert_eq!(
            segments::read_manifest(directory.path())
                .expect("manifest")
                .len(),
            2
        );
        assert!(
            merge(directory.path(), RATE)
                .expect("merged again")
                .validated
        );
    }

    #[test]
    fn an_interrupted_recording_is_recovered_including_the_unrecorded_tail() {
        // The acceptance case: the process died with a segment on disk that the
        // manifest never mentioned.
        let directory = recorded(2);
        std::fs::write(directory.path().join("system-00002.pcm"), second()).expect("orphan");

        let completion = merge(directory.path(), RATE).expect("merged");
        assert_eq!(completion.tracks[0].segments, 3);
        assert_eq!(completion.tracks[0].recovered_segments, 1);
        assert_eq!(completion.tracks[0].duration_ms, 3_000);
    }

    #[test]
    fn each_source_becomes_its_own_track() {
        let directory = tempfile::tempdir().expect("temp dir");
        for source in [AudioSource::System, AudioSource::Microphone] {
            let mut writer =
                SegmentWriter::create(directory.path(), source, RATE, 1).expect("created");
            writer.write(&second(), 0).expect("written");
            writer.finish().expect("finished");
        }

        let completion = merge(directory.path(), RATE).expect("merged");
        assert_eq!(completion.tracks.len(), 2);
        assert!(directory.path().join("system.wav").exists());
        assert!(directory.path().join("microphone.wav").exists());
    }

    #[test]
    fn a_missing_segment_costs_itself_and_not_the_recording() {
        let directory = recorded(3);
        std::fs::remove_file(directory.path().join("system-00001.pcm")).expect("removed");

        let completion = merge(directory.path(), RATE).expect("merged");
        assert!(completion.validated);
        assert_eq!(completion.tracks[0].duration_ms, 2_000, "the rest survives");
    }

    #[test]
    fn a_directory_with_nothing_in_it_is_an_error_rather_than_an_empty_wav() {
        let directory = tempfile::tempdir().expect("temp dir");
        assert!(merge(directory.path(), RATE).is_err());
    }

    #[test]
    fn an_unmerged_recording_is_listed_for_recovery() {
        let recordings = tempfile::tempdir().expect("temp dir");
        let session = recordings.path().join("2026-08-08-1400");

        let mut writer =
            SegmentWriter::create(&session, AudioSource::System, RATE, 1).expect("created");
        writer.write(&second(), 0).expect("written");
        writer.finish().expect("finished");

        assert_eq!(unfinished(recordings.path()), vec![session.clone()]);

        merge(&session, RATE).expect("merged");
        assert!(unfinished(recordings.path()).is_empty());
    }

    #[test]
    fn an_empty_directory_is_not_an_unfinished_recording() {
        let recordings = tempfile::tempdir().expect("temp dir");
        std::fs::create_dir(recordings.path().join("empty")).expect("created");

        assert!(unfinished(recordings.path()).is_empty());
    }

    #[test]
    fn segments_are_not_deleted_without_confirmation() {
        // The user's rule, and the acceptance criterion.
        let directory = recorded(2);
        merge(directory.path(), RATE).expect("merged");

        assert!(cleanup(directory.path(), true, false).is_err());
        assert!(directory.path().join("system-00000.pcm").exists());
    }

    #[test]
    fn confirmed_cleanup_removes_the_segments_and_keeps_the_recording() {
        let directory = recorded(2);
        merge(directory.path(), RATE).expect("merged");

        assert_eq!(cleanup(directory.path(), true, true).expect("cleaned"), 2);
        assert!(!directory.path().join("system-00000.pcm").exists());
        assert!(
            directory.path().join("system.wav").exists(),
            "the merged recording stays"
        );
    }

    #[test]
    fn segments_are_never_deleted_before_the_merge_exists() {
        // Even with confirmation: the merged file is the derived artefact, and
        // there is nothing derived from them yet.
        let directory = recorded(2);
        assert!(cleanup(directory.path(), false, true).is_err());
        assert!(directory.path().join("system-00000.pcm").exists());
    }

    #[test]
    fn segments_are_kept_when_the_merge_did_not_validate() {
        let directory = recorded(2);
        merge(directory.path(), RATE).expect("merged");

        let marker = directory.path().join(COMPLETE);
        let mut completion: Completion =
            serde_json::from_slice(&std::fs::read(&marker).expect("read")).expect("parsed");
        completion.validated = false;
        std::fs::write(&marker, serde_json::to_vec(&completion).expect("encoded")).expect("write");

        assert!(cleanup(directory.path(), false, true).is_err());
        assert!(directory.path().join("system-00000.pcm").exists());
    }
}
