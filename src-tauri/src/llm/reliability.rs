//! Provider reliability.
//!
//! Every failure mode here has a different right answer, and treating them all
//! as "retry twice" is how an interview spends thirty seconds on a model that
//! was never going to answer.
//!
//! - A malformed reply is worth another sample: the model can do it, it just
//!   didn't.
//! - A 500 or a dropped connection is worth a short backoff: the provider is
//!   having a moment.
//! - A rate limit is worth waiting for *only* if the provider says how long and
//!   the wait fits inside the time an answer has. Otherwise the fallback model
//!   is already faster than the retry would be.
//! - A bad key or a model that does not exist is not worth retrying at all.
//!   Retrying it burns two attempts on a certainty and delays the fallback that
//!   would have worked.
//!
//! The critical rule from the specification holds throughout: every failure
//! either falls back to another real model or is reported. Nothing here
//! substitutes a canned answer for one a model did not give.

use std::time::Duration;

use serde::Serialize;

use crate::error::AppError;

/// Longest a rate-limit wait may be before the fallback is simply faster.
///
/// An interview answer is worth having in a few seconds. A provider asking for
/// thirty is telling us to use something else.
pub const MAX_RATE_LIMIT_WAIT_MS: u64 = 4_000;

/// Base for the exponential backoff between attempts on one model.
const BACKOFF_BASE_MS: u64 = 250;

/// Ceiling for that backoff. Beyond this the fallback is the better move.
const BACKOFF_CEILING_MS: u64 = 2_000;

/// What went wrong, in terms of what to do about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// The model replied, but not in the shape that was asked for. Another
    /// sample usually fixes it.
    Malformed,
    /// The provider is having a moment: 5xx, a dropped connection, a timeout.
    Transient,
    /// Too many requests. Worth waiting for only if the wait is short.
    RateLimited,
    /// The account is out of credit. Another attempt on the same provider will
    /// fail the same way; another provider may not.
    Exhausted,
    /// The credential is wrong or lacks access. No amount of retrying helps.
    Auth,
    /// This model does not exist, or not for this account.
    UnknownModel,
    /// The request itself was rejected. Sending it again sends the same thing.
    Rejected,
}

impl FailureKind {
    /// Whether trying the same model again could plausibly work.
    pub const fn is_worth_retrying(self) -> bool {
        matches!(self, Self::Malformed | Self::Transient | Self::RateLimited)
    }

    /// Whether the remaining candidates should be tried.
    ///
    /// Always true: falling back to another real model is the entire point.
    /// Kept explicit so nobody later decides a 401 should abort the chain.
    pub const fn should_try_fallback(self) -> bool {
        true
    }

    /// Whether this failure says something about the *model* rather than the
    /// request, and so should count against a circuit breaker.
    ///
    /// A rejected request would fail identically on every model; holding it
    /// against this one would open a breaker for a bug in our own prompt.
    pub const fn counts_against_the_model(self) -> bool {
        matches!(
            self,
            Self::Transient | Self::RateLimited | Self::Auth | Self::UnknownModel | Self::Exhausted
        )
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Malformed => "malformed reply",
            Self::Transient => "provider unavailable",
            Self::RateLimited => "rate limited",
            Self::Exhausted => "out of credit",
            Self::Auth => "credential rejected",
            Self::UnknownModel => "unknown model",
            Self::Rejected => "request rejected",
        }
    }
}

/// One failed attempt, classified.
#[derive(Debug, Clone)]
pub struct Failure {
    pub kind: FailureKind,
    pub message: String,
    /// What the provider asked us to wait, when it said.
    pub retry_after: Option<Duration>,
}

impl Failure {
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            retry_after: None,
        }
    }

    #[must_use]
    pub const fn with_retry_after(mut self, retry_after: Option<Duration>) -> Self {
        self.retry_after = retry_after;
        self
    }

    /// From an HTTP status and the provider's own message.
    ///
    /// The provider's text is kept: "model `x` does not exist" is worth far
    /// more to whoever is reading the log than "404".
    pub fn from_status(status: u16, message: impl Into<String>) -> Self {
        let message = message.into();
        let kind = match status {
            401 | 403 => FailureKind::Auth,
            404 => FailureKind::UnknownModel,
            // A rate limit and an exhausted balance arrive on the same status
            // and mean opposite things: one clears in a second, the other will
            // not clear today. Retrying an exhausted account spends the
            // interview's seconds discovering that, so it is sent straight to
            // the other provider instead.
            // OpenRouter says it with a status of its own; OpenAI says it in
            // the body of a 429.
            402 => FailureKind::Exhausted,
            429 if mentions_exhausted_credit(&message) => FailureKind::Exhausted,
            429 => FailureKind::RateLimited,
            // Request timeout, conflict, too-early, and every server error:
            // the request was fine, the moment was not.
            408 | 409 | 425 | 500..=599 => FailureKind::Transient,
            _ => FailureKind::Rejected,
        };
        Self::new(kind, message)
    }

    /// Whether a provider's own words say the account is out of credit.
    ///
    /// The wording differs by provider and neither promises to keep it stable,
    /// so this is a hint that changes which route is tried first — never
    /// something a correctness decision rests on. Unrecognised wording falls
    /// back to treating it as an ordinary rate limit, which retries and then
    /// falls through anyway.
    ///
    /// A transport-level failure: no connection, a reset, a timeout.
    ///
    /// The three are reported differently on purpose. reqwest renders all of
    /// them as "error sending request for url (...)", which reads as *the
    /// provider is down* — and when the real cause was this application's own
    /// deadline, that sends whoever is debugging it to check the provider's
    /// status page instead of the timeout they configured. Naming the deadline
    /// is the difference between an hour of misdiagnosis and a one-line fix.
    pub fn transport(error: &reqwest::Error) -> Self {
        let message = if error.is_timeout() {
            format!("gave up waiting for a reply (our own timeout, not the provider): {error}")
        } else if error.is_connect() {
            format!("could not open a connection: {error}")
        } else {
            error.to_string()
        };
        Self::new(FailureKind::Transient, message)
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.kind.as_str(), self.message)
    }
}

impl From<Failure> for AppError {
    fn from(failure: Failure) -> Self {
        // Deliberately not `MissingCredential`: that means no key is
        // configured, and this means the provider rejected the one that is.
        // Telling somebody to set a key they already set wastes their time.
        Self::internal(failure.to_string())
    }
}

/// How long to wait before trying this model again, or `None` to move on.
///
/// `attempt` is one-based: the wait *after* the first failure is `attempt` 1.
pub fn wait_before_retry(
    failure: &Failure,
    attempt: u32,
    attempts_allowed: u32,
) -> Option<Duration> {
    if attempt >= attempts_allowed || !failure.kind.is_worth_retrying() {
        return None;
    }

    if failure.kind == FailureKind::RateLimited {
        // Only wait if the provider said how long and the wait is short enough
        // to beat simply asking the fallback.
        let asked = failure.retry_after?;
        return (asked.as_millis() as u64 <= MAX_RATE_LIMIT_WAIT_MS).then_some(asked);
    }

    Some(backoff(attempt))
}

/// Exponential backoff, capped.
///
/// No jitter: this is one desktop application making one request at a time, so
/// there is no thundering herd to spread out, and a predictable delay is easier
/// to reason about against the answer's time budget.
pub fn backoff(attempt: u32) -> Duration {
    let scaled = BACKOFF_BASE_MS.saturating_mul(1u64 << attempt.min(6));
    Duration::from_millis(scaled.min(BACKOFF_CEILING_MS))
}

/// Parse a `Retry-After` header.
///
/// Seconds only. The HTTP-date form is legal but no provider sends it here, and
/// mis-parsing a date into a forty-year wait would be worse than ignoring it.
pub fn parse_retry_after(value: &str) -> Option<Duration> {
    let seconds: f64 = value.trim().parse().ok()?;
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    Some(Duration::from_millis((seconds * 1_000.0) as u64))
}

/// Whether a provider's own words say the account is out of credit.
///
/// The wording differs by provider and neither promises to keep it stable, so
/// this only decides which route is tried first. Unrecognised wording stays an
/// ordinary rate limit, which retries and then falls through to the other
/// provider anyway — slower, never wrong.
fn mentions_exhausted_credit(message: &str) -> bool {
    let lowered = message.to_ascii_lowercase();
    [
        "insufficient_quota",
        "insufficient quota",
        "exceeded your current quota",
        "billing",
        "out of credit",
        "credit balance",
        "payment required",
    ]
    .iter()
    .any(|phrase| lowered.contains(phrase))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_malformed_reply_is_worth_another_sample() {
        // The model can do it; it just didn't.
        assert!(FailureKind::Malformed.is_worth_retrying());
    }

    #[test]
    fn a_bad_credential_is_never_retried() {
        // Retrying burns two attempts on a certainty and delays the fallback.
        assert!(!FailureKind::Auth.is_worth_retrying());
        assert!(!FailureKind::UnknownModel.is_worth_retrying());
        assert!(!FailureKind::Rejected.is_worth_retrying());
    }

    #[test]
    fn every_failure_still_tries_the_fallback() {
        // The specification's rule: fail visibly or fall back to a real model.
        for kind in [
            FailureKind::Malformed,
            FailureKind::Transient,
            FailureKind::RateLimited,
            FailureKind::Auth,
            FailureKind::UnknownModel,
            FailureKind::Rejected,
        ] {
            assert!(kind.should_try_fallback(), "{kind:?} refused to fall back");
        }
    }

    #[test]
    fn a_rejected_request_is_not_held_against_the_model() {
        // It would fail identically everywhere; opening a breaker for it would
        // punish a model for a bug in our own prompt.
        assert!(!FailureKind::Rejected.counts_against_the_model());
        assert!(!FailureKind::Malformed.counts_against_the_model());
        assert!(FailureKind::Transient.counts_against_the_model());
        assert!(FailureKind::Auth.counts_against_the_model());
    }

    #[test]
    fn statuses_map_to_what_to_do_about_them() {
        assert_eq!(Failure::from_status(401, "").kind, FailureKind::Auth);
        assert_eq!(Failure::from_status(403, "").kind, FailureKind::Auth);
        assert_eq!(
            Failure::from_status(404, "").kind,
            FailureKind::UnknownModel
        );
        assert_eq!(Failure::from_status(429, "").kind, FailureKind::RateLimited);
        assert_eq!(Failure::from_status(500, "").kind, FailureKind::Transient);
        assert_eq!(Failure::from_status(503, "").kind, FailureKind::Transient);
        assert_eq!(Failure::from_status(400, "").kind, FailureKind::Rejected);
    }

    #[test]
    fn the_providers_own_message_is_kept() {
        // "model `x` does not exist" is worth more than "404".
        let failure = Failure::from_status(404, "model `gpt-nonexistent` does not exist");
        assert!(failure.message.contains("gpt-nonexistent"));
        assert!(failure.to_string().contains("unknown model"));
    }

    #[test]
    fn a_short_rate_limit_is_waited_out() {
        let failure = Failure::new(FailureKind::RateLimited, "slow down")
            .with_retry_after(Some(Duration::from_millis(800)));

        assert_eq!(
            wait_before_retry(&failure, 1, 2),
            Some(Duration::from_millis(800))
        );
    }

    #[test]
    fn a_long_rate_limit_goes_to_the_fallback_instead() {
        // A provider asking for thirty seconds is telling us to use something
        // else.
        let failure = Failure::new(FailureKind::RateLimited, "slow down")
            .with_retry_after(Some(Duration::from_secs(30)));

        assert_eq!(wait_before_retry(&failure, 1, 2), None);
    }

    #[test]
    fn a_rate_limit_with_no_stated_wait_is_not_guessed_at() {
        let failure = Failure::new(FailureKind::RateLimited, "slow down");
        assert_eq!(wait_before_retry(&failure, 1, 2), None);
    }

    #[test]
    fn a_transient_failure_backs_off_before_retrying() {
        let failure = Failure::new(FailureKind::Transient, "502");
        assert_eq!(wait_before_retry(&failure, 1, 3), Some(backoff(1)));
    }

    #[test]
    fn the_last_allowed_attempt_does_not_wait_before_giving_up() {
        // Sleeping and then moving on spends interview seconds on nothing.
        let failure = Failure::new(FailureKind::Transient, "502");
        assert_eq!(wait_before_retry(&failure, 2, 2), None);
    }

    #[test]
    fn backoff_grows_and_then_stops() {
        assert_eq!(backoff(0), Duration::from_millis(250));
        assert_eq!(backoff(1), Duration::from_millis(500));
        assert_eq!(backoff(2), Duration::from_secs(1));
        assert_eq!(backoff(3), Duration::from_secs(2));
        assert_eq!(
            backoff(30),
            Duration::from_millis(BACKOFF_CEILING_MS),
            "capped, and no overflow"
        );
    }

    #[test]
    fn retry_after_is_read_in_seconds() {
        assert_eq!(parse_retry_after("2"), Some(Duration::from_secs(2)));
        assert_eq!(
            parse_retry_after(" 1.5 "),
            Some(Duration::from_millis(1_500))
        );
        assert_eq!(parse_retry_after("0"), Some(Duration::ZERO));
    }

    #[test]
    fn an_http_date_retry_after_is_ignored_rather_than_misread() {
        // Mis-parsing a date into a forty-year wait would be worse.
        assert_eq!(parse_retry_after("Wed, 21 Oct 2026 07:28:00 GMT"), None);
        assert_eq!(parse_retry_after("-5"), None);
        assert_eq!(parse_retry_after("soon"), None);
    }

    #[test]
    fn a_rejected_key_is_not_reported_as_a_missing_one() {
        // Telling somebody to set a key they already set wastes their time.
        let error: AppError = Failure::from_status(401, "invalid api key").into();

        assert_eq!(error.kind(), "internal");
        assert!(error.to_string().contains("credential rejected"));
        assert!(error.to_string().contains("invalid api key"));
    }

    /// An exhausted account and a rate limit arrive on the same status and
    /// mean opposite things. Retrying an empty balance spends interview
    /// seconds discovering it will not refill.
    #[test]
    fn an_exhausted_account_goes_straight_to_the_other_provider() {
        let quota = Failure::from_status(
            429,
            "You exceeded your current quota, please check your plan and billing details",
        );
        assert_eq!(quota.kind, FailureKind::Exhausted);
        assert!(
            !quota.kind.is_worth_retrying(),
            "another attempt fails the same way"
        );
        assert!(
            quota.kind.counts_against_the_model(),
            "the fallback route is the whole point"
        );

        // OpenRouter states it as a status of its own.
        assert_eq!(Failure::from_status(402, "").kind, FailureKind::Exhausted);

        // An ordinary rate limit still waits and retries.
        let busy = Failure::from_status(429, "Rate limit reached for requests");
        assert_eq!(busy.kind, FailureKind::RateLimited);
        assert!(busy.kind.is_worth_retrying());
    }
}
