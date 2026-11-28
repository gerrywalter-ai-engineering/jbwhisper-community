//! Circuit breakers, per model.
//!
//! When a model has failed several times in a row for reasons that are about
//! *the model* — it is down, the key is wrong, the name is wrong — the next
//! request should not spend its timeout finding that out again. It should go
//! straight to the fallback.
//!
//! The breaker is deliberately eager to close again. This is one desktop
//! application, not a fleet: a model that came back should be used the moment
//! it works, and a cooldown measured in minutes would keep a good model off the
//! table for an entire interview over one bad thirty seconds.
//!
//! Nothing here ever substitutes an answer. An open breaker means "skip this
//! model", never "reply without asking one".

use std::collections::HashMap;
use std::sync::{PoisonError, RwLock};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::config::Provider;

/// Consecutive model-level failures before a breaker opens.
///
/// Two, not one: a single 503 is noise. Three would mean spending three
/// timeouts on a model that is plainly down.
const FAILURES_TO_OPEN: u32 = 2;

/// How long a breaker stays open before one request is let through.
///
/// Short on purpose. The cost of trying a recovered model too early is one
/// request; the cost of trying it too late is a whole interview on the
/// fallback.
const COOLDOWN: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CircuitState {
    /// Requests go through normally.
    Closed,
    /// The model is being skipped.
    Open,
    /// The cooldown has passed; one request is allowed through to find out.
    HalfOpen,
}

/// A model's recent history.
#[derive(Debug, Clone)]
struct Circuit {
    consecutive_failures: u32,
    opened_at: Option<Instant>,
}

impl Circuit {
    const fn new() -> Self {
        Self {
            consecutive_failures: 0,
            opened_at: None,
        }
    }

    fn state(&self) -> CircuitState {
        match self.opened_at {
            None => CircuitState::Closed,
            Some(opened) if opened.elapsed() >= COOLDOWN => CircuitState::HalfOpen,
            Some(_) => CircuitState::Open,
        }
    }
}

/// What a breaker looks like from outside, for health reporting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CircuitStatus {
    pub provider: Provider,
    pub model: String,
    pub state: CircuitState,
    pub consecutive_failures: u32,
    /// Milliseconds until the breaker lets a request through, if it is open.
    pub reopens_in_ms: Option<u64>,
}

/// Breakers for every model this session has used.
#[derive(Debug, Default)]
pub struct Breakers {
    circuits: RwLock<HashMap<(Provider, String), Circuit>>,
}

impl Breakers {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether this model should be tried right now.
    ///
    /// A half-open breaker says yes: exactly one request goes through, and its
    /// outcome decides whether the breaker closes or opens again.
    pub fn allows(&self, provider: Provider, model: &str) -> bool {
        let circuits = self.circuits.read().unwrap_or_else(PoisonError::into_inner);
        circuits
            .get(&(provider, model.to_owned()))
            .is_none_or(|circuit| circuit.state() != CircuitState::Open)
    }

    /// Note that this model answered. Closes the breaker.
    pub fn record_success(&self, provider: Provider, model: &str) {
        let mut circuits = self
            .circuits
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        circuits.insert((provider, model.to_owned()), Circuit::new());
    }

    /// Note a failure that says something about the model.
    ///
    /// Failures that would happen on any model — a rejected request, a reply in
    /// the wrong shape — are not passed here, because punishing this model for
    /// them would take a working model off the table.
    pub fn record_failure(&self, provider: Provider, model: &str) {
        let mut circuits = self
            .circuits
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        let circuit = circuits
            .entry((provider, model.to_owned()))
            .or_insert_with(Circuit::new);

        circuit.consecutive_failures += 1;
        if circuit.consecutive_failures >= FAILURES_TO_OPEN {
            // Re-stamp on every failure while open, so a model that keeps
            // failing its half-open probe stays out for another cooldown.
            circuit.opened_at = Some(Instant::now());
        }
    }

    pub fn state(&self, provider: Provider, model: &str) -> CircuitState {
        self.circuits
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(provider, model.to_owned()))
            .map_or(CircuitState::Closed, Circuit::state)
    }

    /// Every breaker this session has opened or closed, for the health view.
    pub fn status(&self) -> Vec<CircuitStatus> {
        let circuits = self.circuits.read().unwrap_or_else(PoisonError::into_inner);

        let mut statuses: Vec<CircuitStatus> = circuits
            .iter()
            .map(|((provider, model), circuit)| CircuitStatus {
                provider: *provider,
                model: model.clone(),
                state: circuit.state(),
                consecutive_failures: circuit.consecutive_failures,
                reopens_in_ms: circuit.opened_at.and_then(|opened| {
                    COOLDOWN
                        .checked_sub(opened.elapsed())
                        .map(|left| left.as_millis() as u64)
                }),
            })
            .collect();

        statuses.sort_by(|left, right| {
            left.provider
                .as_str()
                .cmp(right.provider.as_str())
                .then_with(|| left.model.cmp(&right.model))
        });
        statuses
    }

    /// Close every breaker. Used when the configuration changes, since the
    /// model that was failing may not even be configured any more.
    pub fn reset(&self) {
        self.circuits
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL: &str = "a-model";

    fn breakers() -> Breakers {
        Breakers::new()
    }

    #[test]
    fn a_model_nobody_has_used_is_allowed() {
        assert!(breakers().allows(Provider::OpenAi, MODEL));
        assert_eq!(
            breakers().state(Provider::OpenAi, MODEL),
            CircuitState::Closed
        );
    }

    #[test]
    fn one_failure_does_not_take_a_model_off_the_table() {
        // A single 503 is noise.
        let breakers = breakers();
        breakers.record_failure(Provider::OpenAi, MODEL);

        assert!(breakers.allows(Provider::OpenAi, MODEL));
    }

    #[test]
    fn repeated_failures_open_the_breaker() {
        let breakers = breakers();
        for _ in 0..FAILURES_TO_OPEN {
            breakers.record_failure(Provider::OpenAi, MODEL);
        }

        assert!(!breakers.allows(Provider::OpenAi, MODEL));
        assert_eq!(breakers.state(Provider::OpenAi, MODEL), CircuitState::Open);
    }

    #[test]
    fn a_success_closes_the_breaker_immediately() {
        // A model that came back should be used the moment it works.
        let breakers = breakers();
        for _ in 0..FAILURES_TO_OPEN {
            breakers.record_failure(Provider::OpenAi, MODEL);
        }
        breakers.record_success(Provider::OpenAi, MODEL);

        assert!(breakers.allows(Provider::OpenAi, MODEL));
        assert_eq!(
            breakers.state(Provider::OpenAi, MODEL),
            CircuitState::Closed
        );
    }

    #[test]
    fn a_breaker_is_per_model_not_per_provider() {
        // One bad model name must not disable a provider that works.
        let breakers = breakers();
        for _ in 0..FAILURES_TO_OPEN {
            breakers.record_failure(Provider::OpenAi, "broken-model");
        }

        assert!(!breakers.allows(Provider::OpenAi, "broken-model"));
        assert!(breakers.allows(Provider::OpenAi, "working-model"));
    }

    #[test]
    fn the_same_model_name_on_two_providers_is_two_breakers() {
        let breakers = breakers();
        for _ in 0..FAILURES_TO_OPEN {
            breakers.record_failure(Provider::OpenAi, MODEL);
        }

        assert!(!breakers.allows(Provider::OpenAi, MODEL));
        assert!(breakers.allows(Provider::OpenRouter, MODEL));
    }

    #[test]
    fn an_open_breaker_reports_when_it_will_let_a_request_through() {
        let breakers = breakers();
        for _ in 0..FAILURES_TO_OPEN {
            breakers.record_failure(Provider::OpenAi, MODEL);
        }

        let status = breakers.status();
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].state, CircuitState::Open);
        assert_eq!(status[0].consecutive_failures, FAILURES_TO_OPEN);
        assert!(status[0].reopens_in_ms.is_some_and(|left| left > 0));
    }

    #[test]
    fn a_closed_breaker_has_no_reopening_time() {
        let breakers = breakers();
        breakers.record_success(Provider::OpenAi, MODEL);

        let status = breakers.status();
        assert_eq!(status[0].state, CircuitState::Closed);
        assert!(status[0].reopens_in_ms.is_none());
    }

    #[test]
    fn breakers_are_listed_in_a_stable_order() {
        // The health view should not reshuffle itself between polls.
        let breakers = breakers();
        breakers.record_success(Provider::OpenRouter, "z-model");
        breakers.record_success(Provider::OpenAi, "b-model");
        breakers.record_success(Provider::OpenAi, "a-model");

        let status = breakers.status();
        let models: Vec<&str> = status.iter().map(|entry| entry.model.as_str()).collect();
        assert_eq!(models, vec!["a-model", "b-model", "z-model"]);
    }

    #[test]
    fn a_configuration_change_closes_everything() {
        // The model that was failing may not even be configured any more.
        let breakers = breakers();
        for _ in 0..FAILURES_TO_OPEN {
            breakers.record_failure(Provider::OpenAi, MODEL);
        }
        breakers.reset();

        assert!(breakers.allows(Provider::OpenAi, MODEL));
        assert!(breakers.status().is_empty());
    }
}
