//! Keeping an interview, as an interview.
//!
//! The vault already gets the *answers* — one note per question, filed by
//! subject, useful to retrieve against later. That is not the same thing as
//! keeping the interview itself, and conflating them loses the second one: a
//! vault note says what was answered, not what was asked, in what order, by
//! whom, or what it sounded like.
//!
//! So this writes the raw material somewhere it can be found again:
//!
//! ```text
//!   <data>/interviews/<account>/<archive id>/
//!       manifest.json     what this is, when, how much of it
//!       transcript.jsonl  the session log exactly as it was written
//!       transcript.md     the same thing, readable
//!       audio/            the recording, when there was one
//! ```
//!
//! **Scoped to the account, not to the machine.** Two people signing into one
//! install must not find each other's interviews, and the account subject is
//! the only identifier that survives a reinstall. It is hashed rather than used
//! raw: it is an identifier from the identity provider, and it has no business
//! being legible in a directory listing somebody screen-shares.
//!
//! **The archive id is unique and sortable.** A timestamp answers "which
//! interview" for a human, and the suffix stops two interviews stopped in the
//! same second from colliding — which is not hypothetical, because stopping and
//! immediately restarting is how people redo a bad opening.
//!
//! Nothing here deletes or moves the original. An archive is a copy, so a
//! failure half way through costs the copy rather than the interview.

use std::collections::hash_map::DefaultHasher;
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::error::{AppError, Result};

/// What was archived, for the dialog that offered it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchivedInterview {
    /// The unique id, which is also the directory name.
    pub id: String,
    /// Where it landed, so the dialog can offer to open it.
    pub folder: String,
    pub transcript_lines: usize,
    /// Audio files copied. Zero when nothing was recorded, which is the default.
    pub audio_files: usize,
    pub bytes: u64,
}

/// The account's own directory, named by a hash of its subject.
///
/// Hashed for two reasons. A Keycloak subject is a stable identifier for a real
/// person, and printing it into a path puts it in every screen share and backup
/// listing; and it makes no promises about being a legal filename. Sixteen hex
/// characters collide about as often as never for the number of accounts one
/// install ever sees.
fn account_folder(subject: &str) -> String {
    let mut hasher = DefaultHasher::new();
    subject.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// A sortable, unique directory name.
///
/// `YYYYMMDD-HHMMSS` reads as a date to a person scanning a directory, and the
/// millisecond suffix is what makes it unique: stopping and restarting an
/// interview inside one second is ordinary behaviour after a bad opening, and
/// two archives that collided would silently merge.
fn archive_id(now: SystemTime) -> String {
    let since = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = since.as_secs();
    let millis = since.subsec_millis();

    // Civil date from a Unix timestamp, without pulling in a calendar crate for
    // one directory name. Days-from-epoch to y/m/d by Howard Hinnant's method.
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_days(days);

    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}-{millis:03}",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// Days since 1970-01-01 to a civil date.
const fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Copy a directory's files, one level deep. Recordings are flat.
fn copy_files(from: &Path, into: &Path) -> Result<(usize, u64)> {
    let Ok(entries) = std::fs::read_dir(from) else {
        return Ok((0, 0));
    };
    std::fs::create_dir_all(into).map_err(|error| AppError::io(into, error))?;

    let mut count = 0usize;
    let mut bytes = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name() else {
            continue;
        };
        let target = into.join(name);
        let copied = std::fs::copy(&path, &target).map_err(|error| AppError::io(&target, error))?;
        count += 1;
        bytes += copied;
    }
    Ok((count, bytes))
}

/// Render the session log as something a person can read.
///
/// The `.jsonl` is kept alongside because it is the record; this exists because
/// nobody reads JSON lines to remember how an interview went.
fn readable(log: &str) -> String {
    let mut out = String::from("# Interview transcript\n\n");
    for line in log.lines().filter(|line| !line.trim().is_empty()) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            // A truncated tail is one event lost, not a failed archive.
            continue;
        };
        let kind = value.get("kind").and_then(serde_json::Value::as_str);
        let text = value
            .get("text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .trim();
        if text.is_empty() {
            continue;
        }
        match kind {
            Some(kind) => {
                let _ = write!(out, "**{kind}** \u{2014} {text}\n\n");
            }
            None => {
                let _ = write!(out, "{text}\n\n");
            }
        }
    }
    out
}

/// Copy an interview into the signed-in account's own archive.
///
/// `log` is the session's `.jsonl`; `recordings` is where its audio would be if
/// any was captured, and is allowed not to exist — recording is off by default
/// and an archive without audio is the normal case rather than a failure.
pub fn archive(
    data_dir: &Path,
    subject: &str,
    log: &Path,
    recordings: Option<&Path>,
    now: SystemTime,
) -> Result<ArchivedInterview> {
    let contents = std::fs::read_to_string(log).map_err(|error| AppError::io(log, error))?;
    let transcript_lines = contents
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();

    let id = archive_id(now);
    let folder = data_dir
        .join("interviews")
        .join(account_folder(subject))
        .join(&id);
    std::fs::create_dir_all(&folder).map_err(|error| AppError::io(&folder, error))?;

    let jsonl = folder.join("transcript.jsonl");
    std::fs::write(&jsonl, &contents).map_err(|error| AppError::io(&jsonl, error))?;
    let markdown = folder.join("transcript.md");
    let rendered = readable(&contents);
    std::fs::write(&markdown, &rendered).map_err(|error| AppError::io(&markdown, error))?;

    let mut bytes = contents.len() as u64 + rendered.len() as u64;
    let mut audio_files = 0usize;
    if let Some(recordings) = recordings.filter(|path| path.is_dir()) {
        let (count, copied) = copy_files(recordings, &folder.join("audio"))?;
        audio_files = count;
        bytes += copied;
    }

    // Written last: a manifest that exists is a promise the rest of the
    // directory is complete, and writing it first would make a half-copied
    // archive look finished.
    let manifest = serde_json::json!({
        "id": id,
        "archivedAt": now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
        "account": account_folder(subject),
        "source": log.to_string_lossy(),
        "transcriptLines": transcript_lines,
        "audioFiles": audio_files,
    });
    let manifest_path = folder.join("manifest.json");
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest).unwrap_or_default(),
    )
    .map_err(|error| AppError::io(&manifest_path, error))?;

    Ok(ArchivedInterview {
        id,
        folder: folder.to_string_lossy().into_owned(),
        transcript_lines,
        audio_files,
        bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn at(secs: u64, millis: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs) + Duration::from_millis(millis)
    }

    #[test]
    fn an_archive_id_reads_as_a_date_and_sorts_by_time() {
        // 2026-09-04T07:00:00Z
        let id = archive_id(at(1_788_505_200, 0));
        assert!(id.starts_with("20260904-"), "{id}");

        let earlier = archive_id(at(1_788_505_200, 0));
        let later = archive_id(at(1_788_505_260, 0));
        assert!(earlier < later, "ids must sort chronologically");
    }

    #[test]
    fn two_interviews_stopped_in_the_same_second_do_not_collide() {
        // Not hypothetical: stopping and restarting immediately is how anybody
        // redoes a bad opening, and a collision would merge the two archives.
        assert_ne!(
            archive_id(at(1_788_505_200, 10)),
            archive_id(at(1_788_505_200, 640))
        );
    }

    #[test]
    fn the_account_directory_never_spells_out_who_it_belongs_to() {
        let subject = "8f2a1c00-4b7e-11ee-be56-0242ac120002";
        let folder = account_folder(subject);

        assert!(!folder.contains(subject));
        assert_eq!(folder.len(), 16);
        assert!(folder.chars().all(|c| c.is_ascii_hexdigit()));
        // Same person, same directory, every session.
        assert_eq!(folder, account_folder(subject));
        assert_ne!(folder, account_folder("somebody-else"));
    }

    #[test]
    fn an_interview_is_copied_whole_and_the_original_is_left_alone() {
        let dir = tempfile::tempdir().expect("temp");
        let log = dir.path().join("interview.jsonl");
        std::fs::write(
            &log,
            "{\"kind\":\"interviewer\",\"text\":\"Why a ring buffer?\"}\n\
             {\"kind\":\"candidate\",\"text\":\"Single producer, single consumer.\"}\n",
        )
        .expect("written");

        let data = dir.path().join("data");
        let archived =
            archive(&data, "subject-1", &log, None, at(1_788_505_200, 0)).expect("archived");

        assert_eq!(archived.transcript_lines, 2);
        assert_eq!(archived.audio_files, 0);
        assert!(log.is_file(), "the original must survive being archived");

        let folder = Path::new(&archived.folder);
        assert!(folder.join("transcript.jsonl").is_file());
        assert!(folder.join("manifest.json").is_file());

        let readable = std::fs::read_to_string(folder.join("transcript.md")).expect("readable");
        assert!(readable.contains("Why a ring buffer?"));
        assert!(readable.contains("interviewer"));
    }

    #[test]
    fn audio_is_copied_when_there_is_any_and_missed_when_there_is_not() {
        let dir = tempfile::tempdir().expect("temp");
        let log = dir.path().join("interview.jsonl");
        std::fs::write(&log, "{\"text\":\"hello\"}\n").expect("written");

        let recordings = dir.path().join("recordings");
        std::fs::create_dir_all(&recordings).expect("made");
        std::fs::write(recordings.join("system.wav"), [0u8; 64]).expect("written");
        std::fs::write(recordings.join("microphone.wav"), [0u8; 32]).expect("written");

        let data = dir.path().join("data");
        let archived = archive(
            &data,
            "subject-1",
            &log,
            Some(&recordings),
            at(1_788_505_200, 0),
        )
        .expect("archived");

        assert_eq!(archived.audio_files, 2);
        assert!(Path::new(&archived.folder)
            .join("audio/system.wav")
            .is_file());

        // Recording is off by default, so no directory at all is the ordinary
        // case and must not be an error.
        let missing = dir.path().join("nothing-here");
        let without = archive(
            &data,
            "subject-1",
            &log,
            Some(&missing),
            at(1_788_505_260, 0),
        )
        .expect("archived without audio");
        assert_eq!(without.audio_files, 0);
    }

    #[test]
    fn two_accounts_never_share_a_directory() {
        let dir = tempfile::tempdir().expect("temp");
        let log = dir.path().join("interview.jsonl");
        std::fs::write(&log, "{\"text\":\"hello\"}\n").expect("written");
        let data = dir.path().join("data");

        let mine = archive(&data, "me", &log, None, at(1_788_505_200, 0)).expect("archived");
        let theirs = archive(&data, "you", &log, None, at(1_788_505_200, 0)).expect("archived");

        let mine = Path::new(&mine.folder).parent().expect("account dir");
        let theirs = Path::new(&theirs.folder).parent().expect("account dir");
        assert_ne!(mine, theirs, "one install, two people, two archives");
    }

    #[test]
    fn a_truncated_log_costs_one_event_rather_than_the_archive() {
        let dir = tempfile::tempdir().expect("temp");
        let log = dir.path().join("interview.jsonl");
        std::fs::write(&log, "{\"text\":\"kept\"}\n{not json\n").expect("written");
        let data = dir.path().join("data");

        let archived =
            archive(&data, "subject-1", &log, None, at(1_788_505_200, 0)).expect("archived");
        let readable = std::fs::read_to_string(Path::new(&archived.folder).join("transcript.md"))
            .expect("read");

        assert!(readable.contains("kept"));
    }
}
