//! Context fusion.
//!
//! Assembles the one message the answer model sees. Everything upstream decided
//! *what* is true; this decides what is *sent*, and it is the last place before
//! the network where the local-first boundary is enforced in practice.
//!
//! Three rules shape it:
//!
//! **Sources are labelled, never blended.** The model must be able to tell "the
//! candidate's notes say X" from "you know X in general". Section 14 forbids
//! claiming personal experience that no evidence supports, and a model cannot
//! honour that rule if it cannot see which is which.
//!
//! **Only the minimum useful context goes out.** Never the whole vault, never
//! the whole session. What leaves is the question, a few recent turns, and the
//! specific chunks a judge selected.
//!
//! **The budget truncates, it never fabricates.** When evidence does not fit,
//! chunks are dropped whole from the end rather than each being trimmed to a
//! misleading fragment.

pub mod package;

pub use package::{
    is_generated_answer, is_trained_answer, ContextBuilder, ContextPackage, EvidenceSource,
    PackedEvidence, GENERATED_ANSWERS_FOLDER, TRAINED_ANSWERS_FOLDER,
};
