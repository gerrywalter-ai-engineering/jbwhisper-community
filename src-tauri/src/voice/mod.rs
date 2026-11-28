//! The Candidate Voice Profile.
//!
//! Everything in this subsystem answers one question — *how* should an answer
//! be said — and is structurally forbidden from answering the other one, which
//! is *what* may be said. That separation is the feature:
//!
//! ```text
//! Candidate evidence tells the model what the candidate may truthfully claim.
//! Candidate voice tells the model how the candidate prefers to say it.
//! ```
//!
//! ```text
//! candidate speech / approved text
//!            │
//!            ▼
//!   training + harvest ──► store ──► extractor ──► CandidateVoiceProfile
//!                                                        │  style only
//!                                                        ▼
//!  question ─► understanding ─► retrieval ─► ContextPackage ─► one model call
//! ```
//!
//! Four properties hold everywhere, and each is enforced in code rather than
//! left to a rule in a prompt:
//!
//! **Voice is never evidence.** There is no `EvidenceSource::Voice`. The
//! context package carries [`profile::VoiceContext`] in its own field, renders
//! it under its own heading, and that heading says the section grounds nothing.
//!
//! **Examples carry no facts.** [`extractor::defactualize`] strips employers,
//! projects, people, figures, money and dates on the way into a prompt, so even
//! a model that ignored the heading would find nothing in the section to claim.
//!
//! **Generated text never trains itself.** [`store::admit`] refuses any sample
//! whose source needs an explicit human yes and has not had one, and nothing in
//! the answer path calls the store at all.
//!
//! **The profile can go out of date, and says so.** [`drift`] compares the
//! newest samples with the stored profile — the same measurer, a smaller
//! corpus — and reports whether the profile still describes this person.
//! Arithmetic, off the answer path, and never a model call.
//!
//! **The live path stays one model call.** Selection is a synchronous table
//! lookup over a capped list; rendering is string formatting. No second pass,
//! no rewrite, no humaniser — those double the time before the first useful
//! sentence, which is the number this application exists to keep small.

pub mod drift;
pub mod examples;
pub mod extractor;
pub mod profile;
pub mod renderer;
pub mod store;

pub use drift::{DriftReport, DriftState};
pub use examples::{category_from_label, classify, classify_question};
pub use extractor::{defactualize, measure_text, phrases_in, TextMeasurement};
pub use profile::{
    now_ms, AnswerLength, AnswerVoice, CandidateVoiceProfile, RangePreference, SpeechPace,
    VoiceCategory, VoiceContext, VoiceExample, VoiceExamplePrompt, VoiceSampleSource, VoiceTone,
    PROFILE_VERSION,
};
pub use renderer::{render, VOICE_HEADING};
pub use store::{admit, sample, VoiceCategoryCount, VoiceProfileSummary, VoiceStore};
