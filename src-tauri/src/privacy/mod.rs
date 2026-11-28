//! Privacy and the outbound inspector.
//!
//! Two jobs, and they are the same job from different ends.
//!
//! The inspector answers "what left this machine, and what of mine went with
//! it" for every request, in terms of identity — which notes, which chunks,
//! whether a screenshot — rather than byte counts. Provenance is captured where
//! the context is assembled, because reconstructing what a prompt contained by
//! reading the prompt back is how an inspector ends up confidently wrong.
//!
//! The boundary is the other end: the provider layer has no access to the vault
//! and cannot acquire any. Everything a request carries was put there by the
//! caller and is therefore recorded. `tests/provider_boundary.rs` enforces it,
//! because this is the kind of invariant that decays quietly.

pub mod inspector;
pub mod provenance;

pub use inspector::{Inspector, Outbound, OutboundRecord, Outcome};
pub use provenance::{ComplianceProvenance, Provenance, ScreenProvenance, ToolOutputProvenance};

/// Redact known credentials from text bound for the inspector or a log.
///
/// Applied whenever `privacy.redact_secrets` is on, which is the default. The
/// only reason it is a switch at all is that a developer debugging an auth
/// failure needs to see what was actually sent.
pub fn redact(secrets: &crate::secrets::SecretStore, enabled: bool, text: &str) -> String {
    if enabled {
        secrets.redact(text)
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Provider;
    use crate::secrets::SecretStore;

    fn secrets() -> SecretStore {
        SecretStore::from_pairs([(Provider::OpenAi, "sk-test-abcdefghijklmnop".to_owned())])
    }

    #[test]
    fn redaction_removes_a_key_that_reached_the_inspector() {
        let redacted = redact(
            &secrets(),
            true,
            "Authorization: Bearer sk-test-abcdefghijklmnop",
        );

        assert!(!redacted.contains("sk-test"));
        assert!(redacted.contains("[redacted]"));
    }

    #[test]
    fn redaction_can_be_switched_off_for_debugging_an_auth_failure() {
        let text = "Bearer sk-test-abcdefghijklmnop";
        assert_eq!(redact(&secrets(), false, text), text);
    }
}
