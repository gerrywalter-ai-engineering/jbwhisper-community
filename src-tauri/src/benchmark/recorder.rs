//! The live recorder.
//!
//! Timings come from the running application, not from a separate harness that
//! approximates it. A benchmark that measures its own scaffolding tells you how
//! fast the scaffolding is.
//!
//! Recording is a couple of atomic operations on a lock, off any hot path — the
//! audio callback never touches this — so it stays on in ordinary use and the
//! numbers accumulate from real interviews rather than from a synthetic run.

use std::collections::HashMap;
use std::sync::{PoisonError, RwLock};
use std::time::Instant;

use serde::{Deserialize, Serialize};

use crate::benchmark::series::{Series, Summary};
use crate::benchmark::stage::Stage;

/// A full report, as written to disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    /// When this was written, as an ISO-8601 timestamp.
    pub at: String,
    /// What produced these numbers: a live session, or a named benchmark run.
    pub source: String,
    pub stages: Vec<Summary>,
}

impl Report {
    /// Stages that missed their p95 target, and whose sample count makes that
    /// worth saying.
    pub fn misses(&self) -> Vec<&Summary> {
        self.stages
            .iter()
            .filter(|summary| !summary.within_target && summary.trustworthy)
            .collect()
    }

    /// Render as a table somebody can read in a terminal.
    pub fn render(&self) -> String {
        use std::fmt::Write as _;

        let mut out = format!("Benchmark report — {} ({})\n\n", self.source, self.at);
        let _ = writeln!(
            out,
            "{:<34} {:>6} {:>8} {:>8} {:>8} {:>9}",
            "stage", "n", "p50", "p90", "p95", "target"
        );

        for summary in &self.stages {
            let _ = writeln!(
                out,
                "{:<34} {:>6} {:>7}ms {:>7}ms {:>7}ms {:>8}ms  {}",
                summary.stage.describe(),
                summary.samples,
                summary.p50_ms,
                summary.p90_ms,
                summary.p95_ms,
                summary.target_p95_ms,
                match (summary.trustworthy, summary.within_target) {
                    // Said plainly rather than with a tick: a p95 over six
                    // samples is the slowest of six, and pretending otherwise
                    // is how a number gets quoted as a bound.
                    (false, _) => "too few samples",
                    (true, true) => "within target",
                    (true, false) => "OVER TARGET",
                }
            );
        }

        out
    }
}

/// Collects timings for every stage.
#[derive(Debug, Default)]
pub struct Benchmarks {
    series: RwLock<HashMap<Stage, Series>>,
}

impl Benchmarks {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a completed stage.
    pub fn record(&self, stage: Stage, elapsed_ms: u64) {
        self.series
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(stage)
            .or_default()
            .record(elapsed_ms);

        tracing::debug!(target: "benchmark", stage = stage.as_str(), elapsed_ms, "stage");
    }

    /// Start timing a stage. The guard records when it is finished.
    pub fn start(&self, stage: Stage) -> Timing<'_> {
        Timing {
            benchmarks: self,
            stage,
            began: Instant::now(),
        }
    }

    pub fn samples(&self, stage: Stage) -> usize {
        self.series
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&stage)
            .map_or(0, Series::len)
    }

    /// Summarise every stage that has anything in it.
    ///
    /// Stages with no samples are absent rather than reported as zero: a zero
    /// reads as "instant", which is the opposite of "never measured".
    pub fn report(&self, source: impl Into<String>) -> Report {
        let series = self.series.read().unwrap_or_else(PoisonError::into_inner);

        let stages = Stage::ALL
            .iter()
            .filter_map(|stage| series.get(stage)?.summarise(*stage))
            .collect();

        Report {
            at: now(),
            source: source.into(),
            stages,
        }
    }

    pub fn clear(&self) {
        self.series
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

/// A stage in progress.
///
/// Recorded on `finish`, not on drop. A stage that was abandoned — the question
/// changed, the model failed — did not take any time worth measuring, and
/// letting a drop record it would fill the p95 with cancellations.
#[derive(Debug)]
pub struct Timing<'a> {
    benchmarks: &'a Benchmarks,
    stage: Stage,
    began: Instant,
}

impl Timing<'_> {
    pub fn elapsed_ms(&self) -> u64 {
        self.began.elapsed().as_millis() as u64
    }

    /// Record what this took.
    pub fn finish(self) -> u64 {
        let elapsed = self.elapsed_ms();
        self.benchmarks.record(self.stage, elapsed);
        elapsed
    }
}

/// An ISO-8601 timestamp for the report header.
fn now() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};

    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());

    // Deliberately not a date library: a report header does not justify a
    // dependency, and seconds since the epoch is unambiguous.
    format!("{seconds}s-since-epoch")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recorded_stage_appears_in_the_report() {
        let benchmarks = Benchmarks::new();
        benchmarks.record(Stage::QuestionToAnswerToken, 900);
        benchmarks.record(Stage::QuestionToAnswerToken, 1_100);

        let report = benchmarks.report("test");
        assert_eq!(report.stages.len(), 1);
        assert_eq!(report.stages[0].stage, Stage::QuestionToAnswerToken);
        assert_eq!(report.stages[0].samples, 2);
    }

    #[test]
    fn a_stage_nobody_measured_is_absent_rather_than_zero() {
        // A zero reads as "instant", which is the opposite of "never ran".
        let benchmarks = Benchmarks::new();
        benchmarks.record(Stage::AudioToPartial, 300);

        let report = benchmarks.report("test");
        assert_eq!(report.stages.len(), 1);
        assert!(!report
            .stages
            .iter()
            .any(|summary| summary.stage == Stage::QuestionToCodeToken));
    }

    #[test]
    fn a_timing_guard_records_when_it_is_finished() {
        let benchmarks = Benchmarks::new();
        let timing = benchmarks.start(Stage::HotkeyToScreenshot);
        let elapsed = timing.finish();

        assert_eq!(benchmarks.samples(Stage::HotkeyToScreenshot), 1);
        assert!(
            elapsed < 1_000,
            "the guard measured its own overhead as {elapsed}ms"
        );
    }

    #[test]
    fn an_abandoned_stage_is_not_recorded() {
        // The question changed, or the model failed. Letting a drop record it
        // would fill the p95 with cancellations.
        let benchmarks = Benchmarks::new();
        {
            let _timing = benchmarks.start(Stage::QuestionToAnswerToken);
        }

        assert_eq!(benchmarks.samples(Stage::QuestionToAnswerToken), 0);
    }

    #[test]
    fn a_miss_is_only_reported_when_there_are_enough_samples_to_mean_it() {
        let benchmarks = Benchmarks::new();
        benchmarks.record(Stage::HotkeyToScreenshot, 30_000);

        assert!(
            benchmarks.report("test").misses().is_empty(),
            "one slow sample is not a p95"
        );

        for _ in 0..crate::benchmark::series::MEANINGFUL_SAMPLES {
            benchmarks.record(Stage::HotkeyToScreenshot, 30_000);
        }
        assert_eq!(benchmarks.report("test").misses().len(), 1);
    }

    #[test]
    fn the_report_says_plainly_when_a_number_is_built_on_too_little() {
        let benchmarks = Benchmarks::new();
        benchmarks.record(Stage::QuestionToRetrieval, 400);

        let rendered = benchmarks.report("test").render();
        println!("{rendered}");
        assert!(rendered.contains("too few samples"));
        assert!(rendered.contains("question → first retrieval result"));
    }

    #[test]
    fn a_stage_over_its_target_says_so_loudly() {
        let benchmarks = Benchmarks::new();
        for _ in 0..crate::benchmark::series::MEANINGFUL_SAMPLES {
            benchmarks.record(Stage::HotkeyToScreenshot, 9_000);
        }

        assert!(benchmarks.report("test").render().contains("OVER TARGET"));
    }

    #[test]
    fn stages_are_reported_in_the_order_the_loop_runs_them() {
        // A report that reshuffles between runs is hard to compare against the
        // last one.
        let benchmarks = Benchmarks::new();
        benchmarks.record(Stage::QuestionToCodeToken, 10);
        benchmarks.record(Stage::AudioToPartial, 10);
        benchmarks.record(Stage::QuestionToRetrieval, 10);

        let report = benchmarks.report("test");
        let order: Vec<Stage> = report.stages.iter().map(|summary| summary.stage).collect();
        assert_eq!(
            order,
            vec![
                Stage::AudioToPartial,
                Stage::QuestionToRetrieval,
                Stage::QuestionToCodeToken
            ]
        );
    }

    #[test]
    fn clearing_starts_the_measurements_again() {
        let benchmarks = Benchmarks::new();
        benchmarks.record(Stage::AudioToPartial, 100);
        benchmarks.clear();

        assert_eq!(benchmarks.samples(Stage::AudioToPartial), 0);
        assert!(benchmarks.report("test").stages.is_empty());
    }
}
