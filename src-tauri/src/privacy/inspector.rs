//! The outbound inspector.
//!
//! Every request that leaves this machine gets a line here: which provider,
//! which model, what it was for, and — the part that matters — exactly which
//! local context went with it.
//!
//! The payload itself is *not* recorded by default. An interview transcript and
//! somebody's private notes are precisely the content this application handles,
//! and a diagnostics buffer that quietly accumulates them is its own privacy
//! problem. `privacy.log_outbound_payloads` turns it on for someone debugging,
//! and even then the payload goes through redaction first.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{PoisonError, RwLock};

use serde::Serialize;

use crate::config::{ModelRole, Provider};
use crate::privacy::provenance::Provenance;

/// How many requests the inspector remembers.
///
/// Enough to cover a long interview's worth of questions without growing
/// without bound. It is a diagnostic view, not an audit log — the session log
/// is the thing that persists.
const CAPACITY: usize = 200;

/// How a request ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Outcome {
    /// Still in flight.
    Pending,
    Succeeded {
        latency_ms: u64,
        /// Reported by the provider, when it reports any.
        prompt_tokens: Option<u32>,
        completion_tokens: Option<u32>,
    },
    Failed {
        latency_ms: u64,
        error: String,
    },
}

/// One request, as the inspector saw it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboundRecord {
    pub id: u64,
    /// Milliseconds since the inspector started.
    pub at_ms: u64,
    pub role: ModelRole,
    pub provider: Provider,
    pub model: String,
    /// Whether this was the configured fallback rather than the first choice.
    pub used_fallback: bool,
    /// What the request carried from this machine.
    pub provenance: Provenance,
    pub messages: usize,
    /// Characters of prompt, so a request's size is visible without storing it.
    pub prompt_chars: usize,
    pub outcome: Outcome,
    /// The prompt itself, only when payload logging is switched on, and
    /// redacted either way.
    pub payload: Option<String>,
}

impl OutboundRecord {
    /// Whether anything from this machine's own files went out with it.
    pub fn carries_local_context(&self) -> bool {
        self.provenance.carries_local_context()
    }
}

/// A rolling window of recent outbound requests.
#[derive(Debug)]
pub struct Inspector {
    records: RwLock<VecDeque<OutboundRecord>>,
    next_id: AtomicU64,
    started: std::time::Instant,
}

impl Default for Inspector {
    fn default() -> Self {
        Self::new()
    }
}

/// What is known about a request before it is sent.
#[derive(Debug, Clone)]
pub struct Outbound {
    pub role: ModelRole,
    pub provider: Provider,
    pub model: String,
    pub used_fallback: bool,
    pub provenance: Provenance,
    pub messages: usize,
    pub prompt_chars: usize,
    pub payload: Option<String>,
}

impl Inspector {
    pub fn new() -> Self {
        Self {
            records: RwLock::new(VecDeque::with_capacity(CAPACITY)),
            next_id: AtomicU64::new(1),
            started: std::time::Instant::now(),
        }
    }

    /// Record a request as it goes out. Returns its id, for completing it.
    pub fn record(&self, outbound: Outbound) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);

        let record = OutboundRecord {
            id,
            at_ms: self.started.elapsed().as_millis() as u64,
            role: outbound.role,
            provider: outbound.provider,
            model: outbound.model,
            used_fallback: outbound.used_fallback,
            provenance: outbound.provenance,
            messages: outbound.messages,
            prompt_chars: outbound.prompt_chars,
            outcome: Outcome::Pending,
            payload: outbound.payload,
        };

        let mut records = self.records.write().unwrap_or_else(PoisonError::into_inner);
        if records.len() == CAPACITY {
            records.pop_front();
        }
        records.push_back(record);

        id
    }

    /// Mark a request as finished.
    ///
    /// A request whose id has already fallen out of the window is simply
    /// forgotten; losing the tail of a very old request is not worth growing
    /// the buffer for.
    pub fn complete(&self, id: u64, outcome: Outcome) {
        let mut records = self.records.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(record) = records.iter_mut().find(|record| record.id == id) {
            record.outcome = outcome;
        }
    }

    /// Recent requests, newest first.
    pub fn recent(&self, limit: usize) -> Vec<OutboundRecord> {
        self.records
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .rev()
            .take(limit)
            .cloned()
            .collect()
    }

    pub fn len(&self) -> usize {
        self.records
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        self.records
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outbound() -> Outbound {
        Outbound {
            role: ModelRole::InterviewAnswer,
            provider: Provider::OpenAi,
            model: "a-model".to_owned(),
            used_fallback: false,
            provenance: Provenance::default(),
            messages: 2,
            prompt_chars: 1_200,
            payload: None,
        }
    }

    #[test]
    fn every_request_gets_a_line() {
        let inspector = Inspector::new();
        inspector.record(outbound());
        inspector.record(outbound());

        let recent = inspector.recent(10);
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].provider, Provider::OpenAi);
        assert_eq!(recent[0].model, "a-model");
        assert_eq!(recent[0].role, ModelRole::InterviewAnswer);
    }

    #[test]
    fn a_request_starts_pending_and_is_completed_later() {
        let inspector = Inspector::new();
        let id = inspector.record(outbound());
        assert_eq!(inspector.recent(1)[0].outcome, Outcome::Pending);

        inspector.complete(
            id,
            Outcome::Succeeded {
                latency_ms: 412,
                prompt_tokens: Some(900),
                completion_tokens: Some(120),
            },
        );

        match &inspector.recent(1)[0].outcome {
            Outcome::Succeeded {
                latency_ms,
                prompt_tokens,
                ..
            } => {
                assert_eq!(*latency_ms, 412);
                assert_eq!(*prompt_tokens, Some(900));
            }
            other => panic!("expected success, got {other:?}"),
        }
    }

    #[test]
    fn a_failure_is_recorded_with_its_reason() {
        // A provider failure has to be visible, not silently absent.
        let inspector = Inspector::new();
        let id = inspector.record(outbound());

        inspector.complete(
            id,
            Outcome::Failed {
                latency_ms: 30_000,
                error: "429: rate limited".into(),
            },
        );

        match &inspector.recent(1)[0].outcome {
            Outcome::Failed { error, .. } => assert!(error.contains("429")),
            other => panic!("expected failure, got {other:?}"),
        }
    }

    #[test]
    fn the_newest_request_is_first() {
        let inspector = Inspector::new();
        for index in 0..3 {
            let mut request = outbound();
            request.model = format!("model-{index}");
            inspector.record(request);
        }

        assert_eq!(inspector.recent(3)[0].model, "model-2");
    }

    #[test]
    fn the_window_does_not_grow_without_bound() {
        let inspector = Inspector::new();
        for _ in 0..(CAPACITY + 50) {
            inspector.record(outbound());
        }

        assert_eq!(inspector.len(), CAPACITY);
    }

    #[test]
    fn completing_a_request_that_has_aged_out_is_not_an_error() {
        let inspector = Inspector::new();
        let first = inspector.record(outbound());
        for _ in 0..CAPACITY {
            inspector.record(outbound());
        }

        inspector.complete(
            first,
            Outcome::Succeeded {
                latency_ms: 1,
                prompt_tokens: None,
                completion_tokens: None,
            },
        );
        assert_eq!(inspector.len(), CAPACITY);
    }

    #[test]
    fn a_payload_is_absent_unless_it_was_deliberately_captured() {
        // Transcripts and private notes are exactly the content this handles.
        assert!(Inspector::new().recent(1).is_empty());

        let inspector = Inspector::new();
        inspector.record(outbound());
        assert!(inspector.recent(1)[0].payload.is_none());
    }

    #[test]
    fn a_request_reports_whether_it_carried_anything_local() {
        let inspector = Inspector::new();

        inspector.record(outbound());
        assert!(!inspector.recent(1)[0].carries_local_context());

        let mut with_notes = outbound();
        with_notes.provenance.vault_chunks = vec!["vc_1".into()];
        inspector.record(with_notes);
        assert!(inspector.recent(1)[0].carries_local_context());
    }

    #[test]
    fn the_inspector_can_be_emptied() {
        let inspector = Inspector::new();
        inspector.record(outbound());
        inspector.clear();

        assert!(inspector.is_empty());
    }
}
