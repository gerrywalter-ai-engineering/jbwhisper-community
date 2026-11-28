//! Phase 20 acceptance: a ninety-minute session survives an interruption.
//!
//! The failure this whole design exists for is the interview that dies at
//! minute eighty-nine. This test builds one and then kills it the way a crash
//! does — no clean stop, no final manifest line, a half-written tail on disk —
//! and checks that everything before the interruption comes back.
//!
//! The audio is simulated at a low sample rate rather than 16 kHz. Ninety real
//! minutes is 172 MB, which would make this test a disk benchmark; every
//! quantity that matters here — segment count, manifest handling, the orphaned
//! tail, the merged duration — is driven by the sample rate arithmetic, so a
//! cheaper rate exercises the identical paths.

use sb_interviewer_lib::audio::AudioSource;
use sb_interviewer_lib::recording::{merge, segments, wav};

/// 200 bytes a second of "audio", so ninety minutes is about a megabyte.
const RATE: u32 = 100;
const SEGMENT_SECONDS: u32 = 60;
const SESSION_MINUTES: u64 = 90;

/// One second at [`RATE`], mono 16-bit.
fn second() -> Vec<u8> {
    vec![3u8; (RATE * 2) as usize]
}

/// Write `minutes` of audio, then stop the way a crash does.
///
/// The last segment is left open: its samples are on disk, and the manifest
/// line that would describe it was never written.
fn interrupted_session(directory: &std::path::Path, minutes: u64) {
    let mut writer =
        segments::SegmentWriter::create(directory, AudioSource::System, RATE, SEGMENT_SECONDS)
            .expect("segments opened");

    for second_index in 0..(minutes * 60) {
        writer
            .write(&second(), second_index * 1_000)
            .expect("written");
    }

    // No `finish()`. This is the crash: the process is gone, and whatever the
    // writer had open is whatever the OS had already flushed.
    drop(writer);
}

#[test]
fn a_ninety_minute_session_is_recovered_after_an_interruption() {
    let directory = tempfile::tempdir().expect("temp dir");

    // Ninety minutes and thirty seconds: the tail is a partial segment, which
    // is the realistic case. A crash does not wait for a segment boundary.
    interrupted_session(directory.path(), SESSION_MINUTES);
    std::fs::write(
        directory.path().join("system-00090.pcm"),
        second().repeat(30),
    )
    .expect("the tail the crash left behind");

    let known = segments::read_manifest(directory.path()).expect("manifest");
    assert_eq!(
        known.len(),
        SESSION_MINUTES as usize,
        "one closed segment a minute"
    );

    let orphans = segments::orphaned(directory.path(), &known, RATE);
    assert_eq!(
        orphans.len(),
        1,
        "the tail is on disk but not in the manifest"
    );

    let completion = merge::merge(directory.path(), RATE).expect("merged");
    assert!(completion.validated, "the merged file checks out");

    let track = &completion.tracks[0];
    assert_eq!(track.segments, SESSION_MINUTES as usize + 1);
    assert_eq!(track.recovered_segments, 1);
    assert_eq!(
        track.duration_ms,
        (SESSION_MINUTES * 60 + 30) * 1_000,
        "ninety minutes and the thirty-second tail"
    );

    let described = wav::describe(&directory.path().join(&track.file)).expect("described");
    assert!(described.is_consistent(), "header agrees with the samples");
    assert_eq!(described.format.sample_rate, RATE);
}

#[test]
fn the_recording_is_produced_locally_with_no_provider_involved() {
    // Merging is pure file work. If this ever needed a network call, this test
    // would be the place it showed up.
    let directory = tempfile::tempdir().expect("temp dir");
    interrupted_session(directory.path(), 2);

    let completion = merge::merge(directory.path(), RATE).expect("merged");
    let produced = directory.path().join(&completion.tracks[0].file);

    assert!(produced.is_file());
    assert!(std::fs::metadata(&produced).expect("metadata").len() > wav::HEADER_BYTES);
}

#[test]
fn an_interrupted_recording_is_listed_until_it_has_been_merged() {
    let recordings = tempfile::tempdir().expect("temp dir");
    let session = recordings.path().join("2026-08-08-interview");
    interrupted_session(&session, 3);

    assert_eq!(
        merge::unfinished(recordings.path()),
        vec![session.clone()],
        "an unmerged recording is offered for recovery"
    );

    merge::merge(&session, RATE).expect("merged");
    assert!(
        merge::unfinished(recordings.path()).is_empty(),
        "and stops being offered once it has been"
    );
}

#[test]
fn the_raw_segments_of_a_recovered_session_are_not_deleted_without_confirmation() {
    // The acceptance criterion, and the user's rule: temporary files are not
    // removed on the application's own initiative.
    let directory = tempfile::tempdir().expect("temp dir");
    interrupted_session(directory.path(), 2);
    merge::merge(directory.path(), RATE).expect("merged");

    let before = std::fs::read_dir(directory.path())
        .expect("read")
        .filter_map(std::result::Result::ok)
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "pcm")
        })
        .count();
    assert_eq!(before, 2);

    merge::cleanup(directory.path(), true, false).expect_err("refused without confirmation");
    assert!(directory.path().join("system-00000.pcm").exists());

    let removed = merge::cleanup(directory.path(), true, true).expect("confirmed");
    assert_eq!(removed, 2);
    assert!(
        directory.path().join("system.wav").exists(),
        "the recording itself survives the cleanup"
    );
}
