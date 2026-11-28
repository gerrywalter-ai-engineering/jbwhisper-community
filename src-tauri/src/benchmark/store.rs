//! Storing reports.
//!
//! Locally, like everything else. A latency profile says a good deal about a
//! machine and about how somebody's interviews go, and there is no reason for
//! it to leave.
//!
//! One JSON file per report rather than one growing file: reports are compared
//! against each other, and a directory listing is the comparison.

use std::path::{Path, PathBuf};

use crate::benchmark::recorder::Report;
use crate::error::{AppError, Result};

/// Write a report, returning where it went.
pub fn save(benchmarks_dir: &Path, report: &Report) -> Result<PathBuf> {
    std::fs::create_dir_all(benchmarks_dir).map_err(|error| AppError::io(benchmarks_dir, error))?;

    let path = benchmarks_dir.join(format!("{}-{}.json", report.at, sanitise(&report.source)));
    let encoded = serde_json::to_vec_pretty(report)
        .map_err(|error| AppError::internal(format!("could not encode report: {error}")))?;

    std::fs::write(&path, encoded).map_err(|error| AppError::io(&path, error))?;
    tracing::info!(target: "benchmark", path = %path.display(), "report written");

    Ok(path)
}

pub fn load(path: &Path) -> Result<Report> {
    let raw = std::fs::read(path).map_err(|error| AppError::io(path, error))?;
    serde_json::from_slice(&raw)
        .map_err(|error| AppError::validation(format!("unreadable report: {error}")))
}

/// Reports on disk, newest first.
///
/// A file that will not parse is skipped rather than failing the listing: one
/// bad report should not hide the others.
pub fn list(benchmarks_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(benchmarks_dir) else {
        return Vec::new();
    };

    let mut found: Vec<PathBuf> = entries
        .filter_map(std::result::Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();

    found.sort();
    found.reverse();
    found
}

fn sanitise(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '-'
            }
        })
        .collect();

    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "run".to_owned()
    } else {
        trimmed.chars().take(60).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::benchmark::recorder::Benchmarks;
    use crate::benchmark::stage::Stage;

    fn report(source: &str) -> Report {
        let benchmarks = Benchmarks::new();
        benchmarks.record(Stage::QuestionToAnswerToken, 1_200);
        benchmarks.record(Stage::QuestionToAnswerToken, 900);
        benchmarks.report(source)
    }

    #[test]
    fn a_report_round_trips_through_disk() {
        let directory = tempfile::tempdir().expect("temp dir");
        let written = report("acceptance-run");

        let path = save(directory.path(), &written).expect("saved");
        let read = load(&path).expect("loaded");

        assert_eq!(read, written);
        assert_eq!(read.stages[0].p50_ms, 900);
    }

    #[test]
    fn reports_are_listed_newest_first() {
        let directory = tempfile::tempdir().expect("temp dir");
        for name in ["2026-08-01", "2026-08-09", "2026-08-05"] {
            let mut written = report("run");
            written.at = name.to_owned();
            save(directory.path(), &written).expect("saved");
        }

        let listed = list(directory.path());
        assert_eq!(listed.len(), 3);
        assert!(listed[0].to_string_lossy().contains("2026-08-09"));
    }

    #[test]
    fn a_source_name_becomes_a_safe_filename() {
        assert_eq!(sanitise("acceptance run 1"), "acceptance-run-1");
        assert_eq!(sanitise("../../escape"), "escape");
        assert_eq!(sanitise(""), "run");
    }

    #[test]
    fn listing_a_directory_that_does_not_exist_is_empty_rather_than_an_error() {
        assert!(list(Path::new("Z:/no/such/dir")).is_empty());
    }

    #[test]
    fn an_unreadable_report_does_not_hide_the_others() {
        let directory = tempfile::tempdir().expect("temp dir");
        save(directory.path(), &report("good")).expect("saved");
        std::fs::write(directory.path().join("broken.json"), "{not json").expect("written");

        assert_eq!(list(directory.path()).len(), 2, "both files are listed");
        let readable = list(directory.path())
            .iter()
            .filter(|path| load(path).is_ok())
            .count();
        assert_eq!(readable, 1);
    }
}
