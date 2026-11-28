//! Application error type.
//!
//! Every error that can reach the renderer serialises to `{ kind, message }` so
//! the UI can branch on `kind` without string matching. Errors never carry
//! credentials: the variants below are constructed from paths, provider names
//! and validation messages only.

use std::path::Path;

pub type Result<T, E = AppError> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("configuration could not be loaded: {0}")]
    Config(String),

    #[error("invalid configuration: {0}")]
    Validation(String),

    #[error("no credential configured for {provider}; set {env_var} in .env (development) or in Windows Credential Manager (production)")]
    MissingCredential {
        provider: &'static str,
        env_var: &'static str,
    },

    #[error("i/o error at {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    /// Work was asked for while nobody is signed in.
    ///
    /// The renderer's gate normally makes this unreachable, which is exactly
    /// why it exists: a gate enforced only in the UI is decoration, and this is
    /// what makes it a boundary.
    #[error("Sign in to use JBWhisper.")]
    NotSignedIn,

    /// Work was asked for before a plan was chosen.
    ///
    /// Its own variant, not a `Billing` message, because the renderer must be
    /// able to tell this apart and open the plan chooser rather than showing an
    /// error. "Please select a plan first" is a dead end; the right response is
    /// to offer the choice and then carry on with what was asked.
    #[error("Choose a plan to start an interview.")]
    NoPlan,

    /// The JobBlynt entitlement service refused the request.
    ///
    /// Carries the server's machine-readable code (`DENY_TIME_QUOTA`,
    /// `DENY_PLAN`, …) so the renderer can offer the right way out — a plan, the
    /// own-key settings — and a sentence chosen here, never the server's detail.
    #[error("{message}")]
    Entitlement { code: String, message: String },

    /// The billing service refused the request and said why.
    #[error("{0}")]
    Billing(String),

    /// The billing service could not be reached at all.
    ///
    /// Separate from [`Self::Billing`] because the two need different words and
    /// different buttons. "Check your connection" and "your plan is not active"
    /// are not interchangeable, and showing the second when the first is true
    /// makes somebody think they have been charged wrongly.
    #[error("{0}")]
    BillingUnreachable(String),

    #[error("{0}")]
    Internal(String),

    /// Ordinary control flow used when a semantic question is superseded or a
    /// bounded run reaches its deadline. It must never be rendered as a model
    /// failure for a newer question.
    #[error("{0}")]
    Cancelled(String),
}

impl AppError {
    /// Stable machine-readable discriminant for the renderer.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Config(_) => "config",
            Self::Validation(_) => "validation",
            Self::MissingCredential { .. } => "missing_credential",
            Self::NotSignedIn => "not_signed_in",
            Self::NoPlan => "no_plan",
            Self::Entitlement { .. } => "entitlement",
            Self::Billing(_) => "billing",
            Self::BillingUnreachable(_) => "billing_unreachable",
            Self::Io { .. } => "io",
            Self::Internal(_) => "internal",
            Self::Cancelled(_) => "cancelled",
        }
    }

    pub fn io(path: impl AsRef<Path>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.as_ref().display().to_string(),
            source,
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal(message.into())
    }

    pub fn validation(message: impl Into<String>) -> Self {
        Self::Validation(message.into())
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::Cancelled(message.into())
    }

    pub const fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled(_))
    }
}

impl From<anyhow::Error> for AppError {
    fn from(value: anyhow::Error) -> Self {
        Self::Internal(format!("{value:#}"))
    }
}

impl serde::Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("AppError", 3)?;
        state.serialize_field("kind", self.kind())?;
        state.serialize_field("message", &self.to_string())?;
        if let Self::Entitlement { code, .. } = self {
            state.serialize_field("code", code)?;
        } else {
            state.skip_field("code")?;
        }
        state.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serialises_kind_and_message() {
        let err = AppError::validation("max_tool_calls must be at least 1");
        let json = serde_json::to_value(&err).expect("serialisable");
        assert_eq!(json["kind"], "validation");
        assert_eq!(
            json["message"],
            "invalid configuration: max_tool_calls must be at least 1"
        );
    }

    #[test]
    fn missing_credential_names_the_env_var_but_never_a_value() {
        let err = AppError::MissingCredential {
            provider: "openai",
            env_var: "OPENAI_API_KEY",
        };
        let message = err.to_string();
        assert!(message.contains("OPENAI_API_KEY"));
        assert!(message.contains("openai"));
    }
}
