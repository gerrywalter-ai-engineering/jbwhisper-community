//! Samples and percentiles.
//!
//! Percentiles by the nearest-rank method, not by interpolating between two
//! samples. Interpolation reports a p95 of 3,847ms from twenty measurements,
//! and that third digit is invented: no request took 3,847ms, and no request
//! ever would. Nearest-rank returns a number that an actual request actually
//! took, which is the only kind of latency figure worth acting on.
//!
//! The sample count travels with every percentile for the same reason. A p95
//! over eight samples is the highest of eight; calling it "the 95th percentile"
//! without saying so invites somebody to treat it as a bound.

use serde::{Deserialize, Serialize};

use crate::benchmark::stage::Stage;

/// Below this, percentiles are reported but should not be believed.
///
/// Twenty is where p95 stops meaning "the slowest one" — at twenty, the 95th
/// percentile is the 19th of 20, which at least has one sample above it.
pub const MEANINGFUL_SAMPLES: usize = 20;

/// What one stage measured.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub stage: Stage,
    pub samples: usize,
    pub p50_ms: u64,
    pub p90_ms: u64,
    pub p95_ms: u64,
    pub min_ms: u64,
    pub max_ms: u64,
    pub target_p95_ms: u64,
    /// Whether p95 met the stage's target.
    pub within_target: bool,
    /// False when there were too few samples for the percentiles to mean much.
    pub trustworthy: bool,
}

/// The measurements for one stage.
#[derive(Debug, Clone, Default)]
pub struct Series {
    samples: Vec<u64>,
}

impl Series {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&mut self, elapsed_ms: u64) {
        self.samples.push(elapsed_ms);
    }

    pub fn len(&self) -> usize {
        self.samples.len()
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// The nearest-rank percentile: the smallest sample at or above the rank.
    ///
    /// Returns a value that some request genuinely took. `percentile` is
    /// 0..=100; anything outside is clamped rather than panicking, because a
    /// benchmark that crashes the app it is measuring is worse than useless.
    pub fn percentile(&self, percentile: u32) -> Option<u64> {
        if self.samples.is_empty() {
            return None;
        }

        let mut sorted = self.samples.clone();
        sorted.sort_unstable();

        let fraction = f64::from(percentile.min(100)) / 100.0;
        // Ceiling of n × p, at least one: the rank is one-based.
        let rank = (sorted.len() as f64 * fraction).ceil().max(1.0) as usize;
        sorted.get(rank.min(sorted.len()) - 1).copied()
    }

    pub fn summarise(&self, stage: Stage) -> Option<Summary> {
        let p95 = self.percentile(95)?;
        let mut sorted = self.samples.clone();
        sorted.sort_unstable();

        Some(Summary {
            stage,
            samples: sorted.len(),
            p50_ms: self.percentile(50)?,
            p90_ms: self.percentile(90)?,
            p95_ms: p95,
            min_ms: *sorted.first()?,
            max_ms: *sorted.last()?,
            target_p95_ms: stage.target_p95_ms(),
            within_target: p95 <= stage.target_p95_ms(),
            trustworthy: sorted.len() >= MEANINGFUL_SAMPLES,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn series(samples: &[u64]) -> Series {
        let mut series = Series::new();
        for sample in samples {
            series.record(*sample);
        }
        series
    }

    #[test]
    fn a_percentile_is_a_number_some_request_actually_took() {
        // Not an interpolation between two samples. No request took 3,847ms.
        let series = series(&[100, 200, 300, 400, 500, 600, 700, 800, 900, 1_000]);

        for percentile in [50, 90, 95, 99] {
            let value = series.percentile(percentile).expect("computed");
            assert!(
                [100, 200, 300, 400, 500, 600, 700, 800, 900, 1_000].contains(&value),
                "p{percentile} of {value} is not a sample that was taken"
            );
        }
    }

    #[test]
    fn nearest_rank_picks_the_expected_samples() {
        let series = series(&[10, 20, 30, 40, 50, 60, 70, 80, 90, 100]);

        assert_eq!(series.percentile(50), Some(50), "the 5th of 10");
        assert_eq!(series.percentile(90), Some(90), "the 9th of 10");
        assert_eq!(series.percentile(95), Some(100), "the 10th of 10");
        assert_eq!(series.percentile(100), Some(100));
    }

    #[test]
    fn samples_do_not_have_to_arrive_in_order() {
        let jumbled = series(&[500, 100, 900, 300, 700]);
        let ordered = series(&[100, 300, 500, 700, 900]);

        assert_eq!(jumbled.percentile(50), ordered.percentile(50));
        assert_eq!(jumbled.percentile(95), ordered.percentile(95));
    }

    #[test]
    fn one_sample_is_every_percentile() {
        let series = series(&[42]);
        assert_eq!(series.percentile(0), Some(42));
        assert_eq!(series.percentile(50), Some(42));
        assert_eq!(series.percentile(95), Some(42));
    }

    #[test]
    fn nothing_measured_reports_nothing_rather_than_zero() {
        // A zero would read as "instant", which is the opposite of the truth.
        let series = Series::new();
        assert_eq!(series.percentile(95), None);
        assert!(series.summarise(Stage::AudioToPartial).is_none());
    }

    #[test]
    fn an_out_of_range_percentile_is_clamped_rather_than_panicking() {
        // A benchmark that crashes the app it is measuring is worse than
        // useless.
        let series = series(&[10, 20, 30]);
        assert_eq!(series.percentile(1_000), Some(30));
    }

    #[test]
    fn a_summary_says_how_many_samples_it_is_built_from() {
        let summary = series(&[100, 200, 300])
            .summarise(Stage::QuestionToAnswerToken)
            .expect("summarised");

        assert_eq!(summary.samples, 3);
        assert!(
            !summary.trustworthy,
            "three samples is not a 95th percentile and should say so"
        );
    }

    #[test]
    fn enough_samples_makes_the_percentiles_worth_believing() {
        let samples: Vec<u64> = (1..=MEANINGFUL_SAMPLES as u64).map(|n| n * 100).collect();
        let summary = series(&samples)
            .summarise(Stage::QuestionToAnswerToken)
            .expect("summarised");

        assert!(summary.trustworthy);
        assert_eq!(summary.samples, MEANINGFUL_SAMPLES);
    }

    #[test]
    fn a_summary_reports_whether_the_target_was_met() {
        let fast = series(&[10, 20, 30])
            .summarise(Stage::HotkeyToScreenshot)
            .expect("summarised");
        assert!(fast.within_target);

        let slow = series(&[10_000, 20_000])
            .summarise(Stage::HotkeyToScreenshot)
            .expect("summarised");
        assert!(!slow.within_target);
        assert_eq!(
            slow.target_p95_ms,
            Stage::HotkeyToScreenshot.target_p95_ms()
        );
    }

    #[test]
    fn the_extremes_are_kept_alongside_the_percentiles() {
        // The slowest request is the one somebody complained about.
        let summary = series(&[50, 4_000, 120, 90])
            .summarise(Stage::QuestionToRetrieval)
            .expect("summarised");

        assert_eq!(summary.min_ms, 50);
        assert_eq!(summary.max_ms, 4_000);
    }
}
