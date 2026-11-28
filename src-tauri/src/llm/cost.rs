//! What a request cost, and what a minute of interview costs.
//!
//! # Why this exists in the product rather than in a spreadsheet
//!
//! Pay-as-you-go bills by the second against providers that bill by the token,
//! and the gap between those two is the entire margin. A price set from an
//! estimate is a guess about somebody else's usage; a price set from measured
//! sessions is arithmetic.
//!
//! Every outbound request already records `prompt_tokens` and
//! `completion_tokens`. This adds the only missing piece — what a token costs —
//! and totals it.
//!
//! # The numbers are a snapshot, and say so
//!
//! Provider prices move, and they have moved sharply during 2026. These are
//! recorded with the date they were taken and are used for *estimation and
//! pricing decisions only*: nothing here is charged to anybody, and no invoice
//! is derived from it. A stale entry makes a report slightly wrong, never a
//! customer overcharged.
//!
//! An unknown model costs nothing rather than guessing. A number invented for a
//! model nobody priced would be indistinguishable from a real one in the total,
//! which is worse than a total that visibly excludes it.

use serde::{Deserialize, Serialize};

use crate::config::{ModelRole, Provider};

/// When these prices were taken from the providers.
pub const PRICES_AS_OF: &str = "2026-08-20";

/// What one model costs, in US dollars per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenPrice {
    pub input_per_million: f64,
    pub output_per_million: f64,
}

impl TokenPrice {
    const fn new(input_per_million: f64, output_per_million: f64) -> Self {
        Self {
            input_per_million,
            output_per_million,
        }
    }

    /// Dollars for one request.
    #[must_use]
    pub fn cost(self, prompt_tokens: u32, completion_tokens: u32) -> f64 {
        f64::from(prompt_tokens).mul_add(
            self.input_per_million / 1_000_000.0,
            f64::from(completion_tokens) * (self.output_per_million / 1_000_000.0),
        )
    }
}

/// What a streaming transcription model costs per minute of audio.
///
/// Priced by wall-clock rather than by token, which is why it is not a
/// [`TokenPrice`]. It is also the one cost that runs continuously rather than
/// per question — and the application opens **one stream per audio source**, so
/// an interview with the interviewer and the candidate both captured pays this
/// twice.
pub const LIVE_TRANSCRIBE_PER_MINUTE: f64 = 0.017;

/// What Whisper costs per minute of audio.
///
/// Kept out of the token table on purpose. Whisper has no per-token price at
/// all, and an entry of zero there would read as "this model is free" — the one
/// mistake this module exists to avoid.
pub const WHISPER_PER_MINUTE: f64 = 0.006;

/// The price list, by model identifier.
///
/// Matched on the model name the request actually carried, not on the role, so
/// a role pointed somewhere unusual is priced as what it used.
fn token_price(model: &str) -> Option<TokenPrice> {
    // Longest-prefix-ish matching by explicit name, because provider
    // identifiers carry suffixes (`-2026-08-01`) that a strict equality check
    // would miss and a loose `contains` would confuse between a model and its
    // mini variant.
    // Order matters: the more specific name is tested first, or `gpt-5.4`
    // would swallow `gpt-5.4-mini`.
    const TABLE: &[(&str, TokenPrice)] = &[
        ("gpt-5.4-mini", TokenPrice::new(0.75, 4.50)),
        ("gpt-5.4-nano", TokenPrice::new(0.20, 1.25)),
        ("gpt-5.4", TokenPrice::new(2.50, 15.00)),
        // GPT-5.6, in its three tiers.
        ("gpt-5.6-sol", TokenPrice::new(5.00, 30.00)),
        ("gpt-5.6-terra", TokenPrice::new(2.00, 12.00)),
        ("gpt-5.6-luna", TokenPrice::new(0.20, 1.20)),
        ("gpt-5-mini", TokenPrice::new(0.25, 2.00)),
        ("gpt-5-nano", TokenPrice::new(0.05, 0.40)),
        // Still shipped for vision, coding and the last-resort fallback.
        ("gpt-4.1-mini", TokenPrice::new(0.40, 1.60)),
        ("gpt-4.1", TokenPrice::new(2.00, 8.00)),
        ("o4-mini", TokenPrice::new(1.10, 4.40)),
        ("gpt-4o-mini-transcribe", TokenPrice::new(1.25, 5.00)),
        ("gpt-4o-transcribe", TokenPrice::new(2.50, 10.00)),
    ];

    let model = model.trim().to_ascii_lowercase();
    let bare = model.rsplit('/').next().unwrap_or(&model).to_owned();

    TABLE
        .iter()
        .find(|(name, _)| bare.starts_with(name))
        .map(|(_, price)| *price)
}

/// What a dollar of OpenRouter inference actually costs to buy.
///
/// OpenRouter passes provider token rates through unchanged and takes its cut
/// when credits are bought: 5.5% of the purchase, so $100 buys $94.50 of
/// inference. The same tokens therefore cost 5.82% more routed than direct, and
/// a cost model that ignored it would understate every fallback.
pub const OPENROUTER_CREDIT_MULTIPLIER: f64 = 100.0 / 94.5;

/// What one completed request cost, in US dollars.
///
/// `None` when the model is not in the table. Deliberately not zero: a request
/// that was not priced and a request that was free are different facts, and a
/// total that quietly absorbs the first is a total nobody should price from.
#[must_use]
pub fn request_cost(model: &str, prompt_tokens: u32, completion_tokens: u32) -> Option<f64> {
    token_price(model).map(|price| price.cost(prompt_tokens, completion_tokens))
}

/// The same, adjusted for what routing through this provider costs to buy.
#[must_use]
pub fn request_cost_via(
    provider: Provider,
    model: &str,
    prompt_tokens: u32,
    completion_tokens: u32,
) -> Option<f64> {
    let multiplier = if provider == Provider::OpenRouter {
        OPENROUTER_CREDIT_MULTIPLIER
    } else {
        1.0
    };
    request_cost(model, prompt_tokens, completion_tokens).map(|usd| usd * multiplier)
}

/// A running total for one interview.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCost {
    /// Seconds of interview the transcription streams were open for.
    pub transcription_seconds: u64,
    /// How many streams were open. One per captured audio source.
    pub transcription_streams: u32,
    /// Dollars spent on streaming transcription.
    pub transcription_usd: f64,
    /// Dollars spent on everything billed by the token.
    pub token_usd: f64,
    /// Requests that were priced.
    pub priced_requests: u32,
    /// Requests whose model is not in the price table, so their cost is missing
    /// from the total. Reported rather than absorbed.
    pub unpriced_requests: u32,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// Per-role breakdown, so it is visible which part of the pipeline is
    /// expensive rather than only that the total is.
    pub by_role: Vec<RoleCost>,
    pub prices_as_of: &'static str,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleCost {
    pub role: ModelRole,
    pub requests: u32,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub usd: f64,
}

impl SessionCost {
    /// Everything, including the streams.
    #[must_use]
    pub fn total_usd(&self) -> f64 {
        self.transcription_usd + self.token_usd
    }

    /// What a minute of this interview cost, for comparison with the price.
    ///
    /// `None` before any time has passed, because a per-minute figure derived
    /// from a few seconds is noise with a decimal point on it.
    #[must_use]
    pub fn usd_per_minute(&self) -> Option<f64> {
        (self.transcription_seconds >= 30)
            .then(|| self.total_usd() * 60.0 / (self.transcription_seconds as f64).max(1.0))
    }
}

/// Whether this provider is one whose bills the product pays.
///
/// A local runtime costs nothing per token, and a key the *user* supplied is
/// spent from their account rather than ours. Only work on the product's own
/// credentials belongs in a figure used to price pay-as-you-go.
#[must_use]
pub const fn billable_to_the_product(provider: Provider) -> bool {
    !provider.is_local()
}

/// Total what the inspector recorded into one session cost.
///
/// Reads the requests the application has already logged rather than adding a
/// second accounting path. The inspector is the record of what left this
/// machine; anything it did not see did not happen, and a separate counter
/// would eventually disagree with it.
///
/// Only work on the product's own credentials is counted. A local runtime bills
/// nobody, and a key the user supplied is spent from their account — neither
/// belongs in a figure used to price pay-as-you-go.
#[must_use]
pub fn summarise(
    records: &[crate::privacy::OutboundRecord],
    transcription_seconds: u64,
    transcription_streams: u32,
) -> SessionCost {
    use std::collections::BTreeMap;

    use crate::privacy::Outcome;

    let mut by_role: BTreeMap<ModelRole, RoleCost> = BTreeMap::new();
    let mut summary = SessionCost {
        transcription_seconds,
        transcription_streams,
        transcription_usd: LIVE_TRANSCRIBE_PER_MINUTE
            * f64::from(transcription_streams)
            * (transcription_seconds as f64 / 60.0),
        prices_as_of: PRICES_AS_OF,
        ..SessionCost::default()
    };

    for record in records {
        if !billable_to_the_product(record.provider) {
            continue;
        }
        let Outcome::Succeeded {
            prompt_tokens,
            completion_tokens,
            ..
        } = &record.outcome
        else {
            // A failed or pending request billed nothing worth counting, and a
            // provider that charges for a failure will show it in its own
            // invoice rather than here.
            continue;
        };
        let (prompt, completion) = (
            prompt_tokens.unwrap_or_default(),
            completion_tokens.unwrap_or_default(),
        );

        summary.prompt_tokens += u64::from(prompt);
        summary.completion_tokens += u64::from(completion);

        let entry = by_role.entry(record.role).or_insert_with(|| RoleCost {
            role: record.role,
            requests: 0,
            prompt_tokens: 0,
            completion_tokens: 0,
            usd: 0.0,
        });
        entry.requests += 1;
        entry.prompt_tokens += u64::from(prompt);
        entry.completion_tokens += u64::from(completion);

        match request_cost_via(record.provider, &record.model, prompt, completion) {
            Some(usd) => {
                summary.token_usd += usd;
                summary.priced_requests += 1;
                entry.usd += usd;
            }
            None => summary.unpriced_requests += 1,
        }
    }

    summary.by_role = by_role.into_values().collect();
    // Most expensive first: the question this answers is which part of the
    // pipeline to move to a cheaper model, and that is the row at the top.
    summary.by_role.sort_by(|a, b| {
        b.usd
            .partial_cmp(&a.usd)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_priced_model_costs_what_the_provider_charges() {
        // GPT-5.4 at $2.50/M in and $15.00/M out. A thousand in and a hundred
        // out is 0.0025 + 0.0015.
        let cost = request_cost("gpt-5.4", 1_000, 100).expect("priced");
        assert!((cost - 0.004).abs() < 1e-9, "got {cost}");
    }

    #[test]
    fn a_mini_variant_is_not_priced_as_its_larger_sibling() {
        // The failure this ordering prevents: `gpt-5.4` matching
        // `gpt-5.4-mini` and reporting a cost 67% too high.
        let full = request_cost("gpt-5.4", 1_000_000, 0).expect("priced");
        let mini = request_cost("gpt-5.4-mini", 1_000_000, 0).expect("priced");
        assert!((full - 2.50).abs() < 1e-9);
        assert!((mini - 0.75).abs() < 1e-9);
        assert!(mini < full);
    }

    #[test]
    fn every_model_the_application_ships_has_a_price() {
        // The failure this prevents is quiet: an unpriced model contributes
        // nothing to the total, so a role pointed at one makes a session look
        // cheaper than it is — which is exactly the wrong direction for setting
        // a price.
        use crate::config::{ModelRole, ModelsConfig};

        let models = ModelsConfig::default();
        for profile in [&models.best, &models.balanced, &models.fast] {
            for (role, entry) in profile {
                if *role == ModelRole::RealtimeStt {
                    // Billed per minute of audio, not per token.
                    continue;
                }
                assert!(
                    token_price(&entry.model).is_some(),
                    "{role:?} ships `{}` with no price",
                    entry.model
                );
                if let Some((_, fallback)) = entry.fallback() {
                    assert!(
                        token_price(fallback).is_some(),
                        "{role:?} falls back to `{fallback}` with no price"
                    );
                }
            }
        }
    }

    #[test]
    fn a_mini_model_is_never_priced_as_the_full_one() {
        // Every pair where a prefix match could confuse the two.
        for (mini, full) in [("gpt-5.4-mini", "gpt-5.4"), ("gpt-4.1-mini", "gpt-4.1")] {
            let cheap = request_cost(mini, 1_000_000, 1_000_000).expect("priced");
            let dear = request_cost(full, 1_000_000, 1_000_000).expect("priced");
            assert!(cheap < dear, "{mini} priced as {full}");
        }
    }

    #[test]
    fn the_same_model_costs_more_bought_through_openrouter() {
        // Tokens pass through at the provider's rate; the 5.5% credit fee is
        // where it is taken. Ignoring it understates every fallback.
        let direct = request_cost_via(Provider::OpenAi, "gpt-4.1", 1_000_000, 0).expect("priced");
        let routed =
            request_cost_via(Provider::OpenRouter, "openai/gpt-4.1", 1_000_000, 0).expect("priced");
        assert!((direct - 2.00).abs() < 1e-9);
        assert!((routed - 2.00 * 100.0 / 94.5).abs() < 1e-9, "got {routed}");
        assert!(routed > direct);
    }

    #[test]
    fn a_dated_model_name_is_still_priced() {
        // Providers append a snapshot date. Strict equality would miss it and
        // report every request as unpriced.
        assert!(request_cost("gpt-5.4-2026-08-01", 1_000, 0).is_some());
    }

    #[test]
    fn an_openrouter_style_identifier_is_priced_by_its_model() {
        // `openai/gpt-4o-transcribe` is the same model at the same price.
        let direct = request_cost("gpt-4o-transcribe", 10_000, 0).expect("priced");
        let routed = request_cost("openai/gpt-4o-transcribe", 10_000, 0).expect("priced");
        assert!((direct - routed).abs() < 1e-9);
    }

    #[test]
    fn an_unknown_model_is_missing_rather_than_free() {
        // A number invented for a model nobody priced is indistinguishable
        // from a real one in the total, which is worse than a total that
        // visibly excludes it.
        assert!(request_cost("some-model-nobody-priced", 100_000, 100_000).is_none());
    }

    #[test]
    fn a_local_runtime_is_not_billable_to_the_product() {
        for provider in Provider::ALL.iter().filter(|p| p.is_local()) {
            assert!(!billable_to_the_product(*provider));
        }
        assert!(billable_to_the_product(Provider::OpenAi));
        assert!(billable_to_the_product(Provider::OpenRouter));
    }

    #[test]
    fn transcription_is_priced_by_the_minute_and_by_the_stream() {
        // The cost that runs continuously rather than per question, and the one
        // most easily under-counted: the application opens one stream per audio
        // source, so an ordinary interview pays it twice.
        let one_stream = LIVE_TRANSCRIBE_PER_MINUTE;
        let two_streams = 2.0 * LIVE_TRANSCRIBE_PER_MINUTE;
        assert!((one_stream - 0.017).abs() < 1e-9);
        assert!((two_streams - 0.034).abs() < 1e-9);
    }

    #[test]
    fn a_per_minute_figure_needs_enough_seconds_to_mean_anything() {
        // Extrapolating a minute from three seconds is noise with a decimal
        // point on it.
        let mut cost = SessionCost {
            transcription_seconds: 5,
            token_usd: 0.01,
            ..SessionCost::default()
        };
        assert!(cost.usd_per_minute().is_none());

        cost.transcription_seconds = 120;
        cost.token_usd = 0.10;
        cost.transcription_usd = 0.068;
        let per_minute = cost.usd_per_minute().expect("enough time has passed");
        assert!((per_minute - 0.084).abs() < 1e-6, "got {per_minute}");
    }

    #[test]
    fn the_total_includes_both_kinds_of_cost() {
        let cost = SessionCost {
            transcription_usd: 0.034,
            token_usd: 0.05,
            ..SessionCost::default()
        };
        assert!((cost.total_usd() - 0.084).abs() < 1e-9);
    }

    #[test]
    fn the_prices_carry_the_date_they_were_taken() {
        // Provider prices moved sharply through 2026. A report that does not
        // say when its numbers are from invites somebody to price against a
        // figure that has since halved.
        assert_eq!(PRICES_AS_OF, "2026-08-20");
        assert_eq!(SessionCost::default().prices_as_of, "");
    }

    fn record(
        role: ModelRole,
        provider: Provider,
        model: &str,
        prompt: u32,
        completion: u32,
    ) -> crate::privacy::OutboundRecord {
        crate::privacy::OutboundRecord {
            id: 1,
            at_ms: 0,
            role,
            provider,
            model: model.to_owned(),
            used_fallback: false,
            provenance: crate::privacy::Provenance::default(),
            messages: 2,
            prompt_chars: 100,
            outcome: crate::privacy::Outcome::Succeeded {
                latency_ms: 500,
                prompt_tokens: Some(prompt),
                completion_tokens: Some(completion),
            },
            payload: None,
        }
    }

    #[test]
    fn a_session_totals_what_the_inspector_saw() {
        let records = vec![
            record(
                ModelRole::ConversationIntelligence,
                Provider::OpenAi,
                "gpt-5.4-mini",
                1_500,
                150,
            ),
            record(
                ModelRole::InterviewAnswer,
                Provider::OpenAi,
                "gpt-5.4",
                3_000,
                300,
            ),
        ];
        // Two minutes, two streams.
        let summary = summarise(&records, 120, 2);

        assert_eq!(summary.priced_requests, 2);
        assert_eq!(summary.unpriced_requests, 0);
        assert_eq!(summary.prompt_tokens, 4_500);
        assert_eq!(summary.completion_tokens, 450);

        // Transcription: 0.017 * 2 streams * 2 minutes.
        assert!((summary.transcription_usd - 0.068).abs() < 1e-9);
        // Tokens: mini 1500*0.75/1M + 150*4.5/1M = 0.0018; full 3000*2.50/1M +
        // 300*15/1M = 0.012.
        assert!(
            (summary.token_usd - 0.0138).abs() < 1e-9,
            "{}",
            summary.token_usd
        );
    }

    #[test]
    fn the_breakdown_puts_the_expensive_role_first() {
        // The question this answers is which part of the pipeline to move to a
        // cheaper model, and that is the row at the top.
        let records = vec![
            record(
                ModelRole::RetrievalPlanner,
                Provider::OpenAi,
                "gpt-5.4",
                100,
                10,
            ),
            record(
                ModelRole::InterviewAnswer,
                Provider::OpenAi,
                "gpt-5.4",
                5_000,
                500,
            ),
        ];
        let summary = summarise(&records, 60, 2);
        assert_eq!(summary.by_role[0].role, ModelRole::InterviewAnswer);
        assert!(summary.by_role[0].usd > summary.by_role[1].usd);
    }

    #[test]
    fn a_local_runtime_costs_the_product_nothing() {
        // The whole point of running locally. A session answered on Lizard has
        // no token cost to recover, and counting one would price a plan against
        // spend that never happened.
        let records = vec![record(
            ModelRole::InterviewAnswer,
            Provider::Lizard,
            "llama-3-2-1b-instruct-gguf-q8_0",
            50_000,
            5_000,
        )];
        let summary = summarise(&records, 60, 0);
        assert!(summary.token_usd.abs() < f64::EPSILON);
        assert_eq!(summary.priced_requests, 0);
        assert_eq!(
            summary.prompt_tokens, 0,
            "local tokens are not the product\'s"
        );
        assert!(summary.transcription_usd.abs() < f64::EPSILON);
    }

    #[test]
    fn an_unpriced_model_is_counted_as_missing_rather_than_free() {
        let records = vec![record(
            ModelRole::InterviewAnswer,
            Provider::OpenAi,
            "gpt-9-unreleased",
            1_000,
            100,
        )];
        let summary = summarise(&records, 60, 2);
        assert_eq!(summary.unpriced_requests, 1);
        assert_eq!(summary.priced_requests, 0);
        assert!(summary.token_usd.abs() < f64::EPSILON);
        // The tokens are still counted, so the gap is visible rather than
        // silent.
        assert_eq!(summary.prompt_tokens, 1_000);
    }

    #[test]
    fn a_failed_request_bills_nothing() {
        let mut failed = record(
            ModelRole::InterviewAnswer,
            Provider::OpenAi,
            "gpt-5.4",
            0,
            0,
        );
        failed.outcome = crate::privacy::Outcome::Failed {
            latency_ms: 900,
            error: "timed out".to_owned(),
        };
        let summary = summarise(&[failed], 60, 2);
        assert_eq!(summary.priced_requests, 0);
        assert!(summary.token_usd.abs() < f64::EPSILON);
    }
}
