//! Interview compliance: which capabilities may run, in this session, for this
//! person, right now.
//!
//! # Why this exists as its own authority
//!
//! The application already had two gates before this one. Authentication
//! answers *who is this*, and billing answers *what has this account paid for*.
//! Neither answers the question that actually matters during an interview:
//! **is AI assistance permitted in this particular interview?**
//!
//! A signed-in, fully paid-up account can be sitting in an assessment where
//! outside help is prohibited, and nothing in an entitlement can tell you that.
//! So compliance is a third, independent authority. It never replaces the other
//! two and it never overrides a privacy setting — it is one more `AND`.
//!
//! # The shape of a decision
//!
//! ```text
//! feature enabled?
//!   AND entitlement covers it?
//!   AND local privacy setting permits it?
//!   AND (mode grants it OR session authorisation carries it OR a valid override)
//!   AND no hard guardrail blocks it
//! ```
//!
//! Every consumer asks [`gate::ComplianceGate`] rather than reproducing that
//! expression, because five copies of a permission check is four chances to get
//! it wrong.
//!
//! # What is deliberately not here
//!
//! No feature whose purpose is to make assistance invisible to a proctoring or
//! monitoring system. Turning Compliance Mode off relaxes *product-level
//! interview-policy enforcement* for an account that has accepted
//! responsibility for that; it is not a master bypass, and the
//! [`model::HardGuardrail`] list is what says so in code.

pub mod audit;
pub mod authority;
pub mod contract;
pub mod gate;
pub mod model;
pub mod session;
pub mod store;

pub use audit::{ComplianceEvent, ComplianceEventKind};
pub use authority::{ComplianceAcceptanceRequest, ComplianceAuthority, ADMIN_ROLE};
pub use contract::{
    render_contract, Acknowledgements, ComplianceContractAcceptance, RenderedContract,
    COMPLIANCE_CONTRACT_VERSION, COMPLIANCE_POLICY_VERSION,
};
pub use gate::{ComplianceGate, GateInputs, SessionSnapshot};
pub use model::{
    ActiveSessionSummary, ActorRef, ActorType, AuthorizationSource, Capability, ComplianceStatus,
    GateDecision, GateReason, HardGuardrail, InterviewAuthorization, InterviewMode,
    SessionPermissions,
};
pub use session::InterviewAuthorizationRequest;
pub use store::{ComplianceHistory, ComplianceStore};
