//! What the candidate sounds like, and nothing about what they did.
//!
//! This is the whole of the type system's contribution to the invariant the
//! feature rests on:
//!
//! ```text
//! Candidate evidence tells the model what the candidate may truthfully claim.
//! Candidate voice tells the model how the candidate prefers to say it.
//! ```
//!
//! Nothing in this module is an [`EvidenceSource`], nothing here reaches
//! [`ContextPackage::evidence`], and nothing here may license a personal claim.
//! A style example is a shape a sentence takes; the employer it happens to name
//! is stripped before it is ever rendered, and even unstripped it would grant
//! no permission — the answer prompt's grounding rules decide that, and they
//! read the evidence sections only.
//!
//! [`EvidenceSource`]: crate::context::EvidenceSource
//! [`ContextPackage::evidence`]: crate::context::ContextPackage

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};
use crate::macros::string_enum;

/// The schema this build writes.
///
/// Bumped when a stored profile stops being readable as written. The store
/// migrates anything older and refuses anything newer, for the reason the
/// configuration loader does: a profile written by a newer build is not a
/// profile with unknown fields, it is a profile whose known fields may mean
/// something else.
pub const PROFILE_VERSION: u32 = 1;

string_enum! {
    /// The overall register an answer is delivered in.
    ///
    /// Derived from measurements rather than chosen: it is a label for where a
    /// person's formality and directness actually sit, which is what makes it
    /// safe to show them.
    VoiceTone {
        DirectProfessional => "direct_professional",
        ConversationalProfessional => "conversational_professional",
        ExecutiveConcise => "executive_concise",
        TechnicalDetailed => "technical_detailed",
        Custom => "custom",
    }
}

impl VoiceTone {
    /// How a person would describe this tone, for the prompt and the panel.
    pub const fn describe(self) -> &'static str {
        match self {
            Self::DirectProfessional => "professional and direct",
            Self::ConversationalProfessional => "professional but conversational",
            Self::ExecutiveConcise => "concise and executive: the conclusion, then why",
            Self::TechnicalDetailed => "technical and detailed, without becoming documentation",
            Self::Custom => "the candidate's own register",
        }
    }
}

string_enum! {
    /// What kind of question an answer is answering.
    ///
    /// The axis example selection runs along. A behavioural answer and a
    /// trade-off answer are different shapes in the same person's voice, and
    /// injecting one as the model for the other is most of why generated
    /// answers all sound the same.
    VoiceCategory {
        TechnicalExplanation => "technical_explanation",
        SystemDesign => "system_design",
        Tradeoff => "tradeoff",
        Experience => "experience",
        Behavioral => "behavioral",
        Leadership => "leadership",
        Coding => "coding",
        Career => "career",
        General => "general",
    }
}

impl VoiceCategory {
    /// Categories close enough to borrow an example from.
    ///
    /// Second choice, never first. A leadership answer shaped like a
    /// behavioural one is right; a leadership answer shaped like a coding one
    /// is not, which is why this is a list per category rather than "anything
    /// that is not the same".
    pub const fn adjacent(self) -> &'static [Self] {
        match self {
            Self::TechnicalExplanation => &[Self::SystemDesign, Self::Tradeoff],
            Self::SystemDesign => &[Self::Tradeoff, Self::TechnicalExplanation],
            Self::Tradeoff => &[Self::SystemDesign, Self::TechnicalExplanation],
            Self::Experience => &[Self::Behavioral, Self::Career],
            Self::Behavioral => &[Self::Leadership, Self::Experience],
            Self::Leadership => &[Self::Behavioral, Self::Experience],
            Self::Coding => &[Self::TechnicalExplanation, Self::SystemDesign],
            Self::Career => &[Self::Experience, Self::Behavioral],
            Self::General => &[Self::TechnicalExplanation, Self::Experience],
        }
    }

    /// The label the training panel counts under.
    pub const fn label(self) -> &'static str {
        match self {
            Self::TechnicalExplanation => "Technical",
            Self::SystemDesign => "System design",
            Self::Tradeoff => "Trade-offs",
            Self::Experience => "Experience",
            Self::Behavioral => "Behavioral",
            Self::Leadership => "Leadership",
            Self::Coding => "Coding",
            Self::Career => "Career",
            Self::General => "General",
        }
    }
}

string_enum! {
    /// Where a voice sample came from, which is what decides how far it is
    /// trusted.
    ///
    /// The ordering here is the defence against the feedback loop in section 11
    /// of the specification: an answer this application generated, approved for
    /// style, weighs a fraction of what the candidate's own recorded speech
    /// does. Without that, generated phrasing compounds into the profile and
    /// every answer drifts further towards sounding like a model.
    VoiceSampleSource {
        /// Captured from the microphone channel while training. The candidate
        /// said these words out loud.
        SpokenTraining => "spoken_training",
        /// Read out of a finished interview transcript, attributed to the
        /// interviewee by the harvester.
        HarvestedInterview => "harvested_interview",
        /// A proposed answer the candidate rewrote. The final wording is theirs.
        UserEditedAnswer => "user_edited_answer",
        /// Spoken during paraphrase calibration: the candidate read a passage
        /// silently and then explained it in their own words. The subject was
        /// supplied and the wording was not, so it shows how this person turns
        /// formal writing into speech — close to recorded speech, and below it
        /// because the topic was chosen for them.
        ParaphraseCalibration => "paraphrase_calibration",
        /// Writing or speech the candidate imported as their own.
        ImportedSample => "imported_sample",
        /// Spoken during reading calibration: the candidate read a shipped
        /// passage aloud. The delivery is theirs and the sentences are not, so
        /// this teaches pace and segmentation and nothing about vocabulary —
        /// which is why it weighs least of the sources a person actually spoke.
        ReadingCalibration => "reading_calibration",
        /// A generated answer the candidate explicitly marked as sounding like
        /// them. Style only, weakly weighted, and never automatic.
        ExplicitlyApprovedGeneratedAnswer => "explicitly_approved_generated_answer",
    }
}

impl VoiceSampleSource {
    /// How much this source counts when the profile is rebuilt.
    ///
    /// Section 11 of the specification, verbatim. Real speech outweighs
    /// approved generation by nearly two to one, so a profile built mostly from
    /// approved answers reports low confidence rather than quietly becoming the
    /// model's own voice wearing the candidate's name.
    ///
    /// The order is strictly decreasing with no ties, and [`Self::ALL`] is
    /// declared in it. A tie would make two different provenances
    /// interchangeable, which is precisely the distinction this list exists to
    /// keep.
    pub const fn weight(self) -> f32 {
        match self {
            Self::SpokenTraining => 1.00,
            Self::HarvestedInterview => 0.95,
            Self::UserEditedAnswer => 0.90,
            Self::ParaphraseCalibration => 0.88,
            Self::ImportedSample => 0.85,
            Self::ReadingCalibration => 0.70,
            Self::ExplicitlyApprovedGeneratedAnswer => 0.60,
        }
    }

    /// Whether a sample from this source needs an explicit human yes before it
    /// is used at all.
    ///
    /// Only generated text does. Everything else already originated with the
    /// candidate; this one originated here, and the whole point of the source
    /// is that somebody looked at it and said it sounded like them.
    pub const fn requires_explicit_approval(self) -> bool {
        matches!(self, Self::ExplicitlyApprovedGeneratedAnswer)
    }

    /// Whether this source is the candidate's own speech or writing.
    ///
    /// True of reading calibration as well: the candidate spoke it, which is
    /// what makes it worth measuring, even though the sentences were supplied.
    /// What stops those sentences becoming a claim about the candidate is the
    /// capture kind — see [`crate::training::kinds::evidence_eligible`] — and
    /// never this flag.
    pub const fn is_candidate_authored(self) -> bool {
        !matches!(self, Self::ExplicitlyApprovedGeneratedAnswer)
    }
}

string_enum! {
    /// Which voice an interview is answered in.
    ///
    /// A session-level choice rather than a profile field, because the same
    /// person wants their own voice in a behavioural round and a deliberately
    /// flat one in an assessment they have been told to keep neutral.
    AnswerVoice {
        /// No voice section at all. The prompt's own spoken-answer defaults.
        Neutral => "neutral",
        /// The learned profile.
        MyVoice => "my_voice",
        /// A preset: lead with the conclusion, stop early.
        ExecutiveConcise => "executive_concise",
        /// A preset: more of the mechanism, still spoken.
        TechnicalDetailed => "technical_detailed",
    }
}

impl Default for AnswerVoice {
    /// Neutral until a profile has earned the right to be the default.
    ///
    /// [`crate::voice::store::VoiceStore::default_answer_voice`] promotes this
    /// to [`Self::MyVoice`] only once the sample threshold and the confidence
    /// floor are both met.
    fn default() -> Self {
        Self::Neutral
    }
}

impl AnswerVoice {
    /// The label shown in the start-of-interview dialog.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Neutral => "Neutral",
            Self::MyVoice => "My Voice",
            Self::ExecutiveConcise => "Executive concise",
            Self::TechnicalDetailed => "Technical detailed",
        }
    }

    /// Whether this selection uses the learned profile rather than a preset.
    pub const fn uses_profile(self) -> bool {
        matches!(self, Self::MyVoice)
    }
}

string_enum! {
    /// How long the candidate wants an answer to be, overriding what was
    /// measured.
    ///
    /// The specification's precedence rule, made reachable: voice style loses
    /// to an explicit user setting. A profile measured from a fortnight of
    /// three-sentence answers is still a measurement, and somebody walking into
    /// a panel that wants more detail should be able to say so without
    /// retraining anything.
    AnswerLength {
        /// Whatever the samples say. The default, because a measurement of how
        /// somebody actually speaks beats a preference about it.
        AsMeasured => "as_measured",
        Concise => "concise",
        Detailed => "detailed",
    }
}

// Written out rather than derived: `string_enum!` generates the enum, and a
// `#[derive(Default)]` on an enum needs `#[default]` on a variant, which the
// macro has no way to place.
#[allow(clippy::derivable_impls)]
impl Default for AnswerLength {
    /// What was measured, until somebody says otherwise.
    fn default() -> Self {
        Self::AsMeasured
    }
}

impl AnswerLength {
    /// The sentence range this asks for, or the measured one.
    pub const fn range(self, measured: RangePreference) -> RangePreference {
        match self {
            Self::AsMeasured => measured,
            Self::Concise => RangePreference::new(1, 2, 3),
            Self::Detailed => RangePreference::new(4, 5, 7),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::AsMeasured => "As you speak",
            Self::Concise => "Concise",
            Self::Detailed => "Detailed",
        }
    }
}

/// How the candidate is paced when they speak.
///
/// Specification §4.1 and §10 *Acoustic / Pace*: speaking rate, pauses, answer
/// duration, turn-taking delay. Four timings and nothing else — §10 forbids
/// inferring a protected or sensitive trait from a voice, and this type is the
/// whole of what the voice profile is allowed to know about delivery.
///
/// Measured by [`crate::training::pace`] from transcript timestamps, never from
/// audio, and folded in one capture at a time. A single capture is a bound
/// rather than a reading — the transcript says when somebody stopped talking
/// and never when they started — so [`Self::samples`] travels with the numbers
/// and [`Self::merged`] weighs by it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechPace {
    pub words_per_minute: f32,
    pub pause_frequency_per_minute: f32,
    pub mean_pause_ms: u64,
    /// How long one answer usually runs, question to last word.
    pub typical_answer_ms: u64,
    /// How long the candidate waits before starting to answer.
    pub turn_taking_delay_ms: u64,
    /// Captures behind these numbers. Zero is not a measurement.
    pub samples: usize,
}

impl SpeechPace {
    /// Fold another capture's timings in, weighted by what each has seen.
    ///
    /// A running mean rather than a replacement: one answer given in a hurry
    /// should move the profile by one answer's worth, and the bound each
    /// capture contributes errs in the same direction every time, so the
    /// average converges on the speaker rather than wandering.
    #[must_use]
    pub fn merged(self, other: Self) -> Self {
        let (mine, theirs) = (self.samples.max(1) as f32, other.samples.max(1) as f32);
        let total = mine + theirs;
        let mean = |left: f32, right: f32| (left * mine + right * theirs) / total;
        let mean_ms =
            |left: u64, right: u64| (mean(left as f32, right as f32).max(0.0)).round() as u64;

        Self {
            words_per_minute: mean(self.words_per_minute, other.words_per_minute),
            pause_frequency_per_minute: mean(
                self.pause_frequency_per_minute,
                other.pause_frequency_per_minute,
            ),
            mean_pause_ms: mean_ms(self.mean_pause_ms, other.mean_pause_ms),
            typical_answer_ms: mean_ms(self.typical_answer_ms, other.typical_answer_ms),
            turn_taking_delay_ms: mean_ms(self.turn_taking_delay_ms, other.turn_taking_delay_ms),
            samples: self.samples.saturating_add(other.samples),
        }
    }

    /// Whether these numbers are arithmetic rather than the residue of a
    /// division by zero.
    pub fn is_sound(&self) -> bool {
        self.words_per_minute.is_finite()
            && self.words_per_minute >= 0.0
            && self.pause_frequency_per_minute.is_finite()
            && self.pause_frequency_per_minute >= 0.0
            && self.samples > 0
    }
}

/// How long an answer, or a sentence in one, usually runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RangePreference {
    pub min: usize,
    pub preferred: usize,
    pub max: usize,
}

impl RangePreference {
    pub const fn new(min: usize, preferred: usize, max: usize) -> Self {
        Self {
            min,
            preferred,
            max,
        }
    }

    /// Whether the three values are actually a range.
    pub const fn is_ordered(&self) -> bool {
        self.min <= self.preferred && self.preferred <= self.max && self.min > 0
    }

    /// Build a range around a measurement, clamped so it stays a range.
    pub fn around(preferred: usize, spread: usize, floor: usize, ceiling: usize) -> Self {
        let preferred = preferred.clamp(floor, ceiling);
        Self {
            min: preferred.saturating_sub(spread).max(floor),
            preferred,
            max: (preferred + spread).min(ceiling).max(preferred),
        }
    }
}

/// One example of the candidate answering something, kept for its shape.
///
/// The `answer` stored here is what they said. What reaches a prompt is a
/// de-factualised rendering of it — see
/// [`crate::voice::extractor::defactualize`] — because a style example that
/// still names an employer is a style example somebody will read a claim out of.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceExample {
    pub id: String,
    pub category: VoiceCategory,
    pub question: String,
    pub answer: String,
    pub source: VoiceSampleSource,
    /// Whether a person has said yes to this one.
    ///
    /// Candidate-authored samples arrive approved: they are already the
    /// candidate's own words, and asking somebody to re-approve their own
    /// speech is a review queue nobody works through. Generated text arrives
    /// only *by* approval, so it is never false on arrival either — the flag
    /// exists so a rejection can be recorded without deleting the row.
    pub approved: bool,
    /// How well this sample is believed to represent the candidate, 0..=1.
    pub confidence: f32,
    pub created_at_ms: u64,
}

impl VoiceExample {
    /// Words in the answer. The length gate everything else is expressed in.
    pub fn answer_words(&self) -> usize {
        self.answer.split_whitespace().count()
    }

    /// Whether this example may be used to build a profile or a prompt.
    ///
    /// Rejected examples are kept rather than deleted, so that rejecting one
    /// twice is not two different outcomes and a person can see what they
    /// turned down.
    pub fn is_usable(&self, min_words: usize) -> bool {
        self.approved && self.answer_words() >= min_words
    }
}

/// Everything learned about how the candidate speaks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CandidateVoiceProfile {
    pub version: u32,
    pub enabled: bool,
    /// BCP-47-ish tag. One profile per language is a future extension; this
    /// field is what makes the stored document forward-compatible with it.
    pub language: String,

    pub tone: VoiceTone,
    /// How readily the answer's conclusion arrives first, 0..=1.
    pub directness: f32,
    /// How formal the register is, 0..=1. Low is contractions and plain words.
    pub formality: f32,
    /// How much of the vocabulary is domain terminology, 0..=1.
    pub technical_density: f32,
    /// How much of this profile is believed, 0..=1. Decides whether My Voice
    /// may be the default, and is shown to the candidate rather than hidden.
    pub confidence: f32,

    pub preferred_answer_sentences: RangePreference,
    pub preferred_sentence_words: RangePreference,

    /// How this person builds an explanation, in short imperative lines.
    pub explanation_patterns: Vec<String>,
    /// Words and connectives they actually use.
    pub preferred_phrases: Vec<String>,
    /// Wording that does not sound like them, including the model tells the
    /// base prompt already fights.
    pub avoided_phrases: Vec<String>,

    pub examples: Vec<VoiceExample>,

    pub sample_count: usize,
    pub approved_sample_count: usize,
    /// How many samples existed the last time the profile was derived.
    ///
    /// Not in the specification's sketch of this type, and needed by the thing
    /// the specification does ask for: `profile_rebuild_after_new_samples` is a
    /// count of samples added *since* the last rebuild, and a counter held only
    /// in memory would reset every launch — so somebody who trains a few
    /// answers per session would never cross the threshold and would never see
    /// their profile change.
    #[serde(default)]
    pub built_from_sample_count: usize,
    /// How the candidate is paced when they speak, or `None` until a capture
    /// with usable timings has been seen.
    ///
    /// Added after version 1 shipped and read with `serde(default)` rather than
    /// behind a version bump, deliberately: the store refuses a profile from a
    /// newer build, so raising [`PROFILE_VERSION`] to add a field nobody has to
    /// understand would make every downgrade lose somebody's samples. An older
    /// profile simply has no pace yet, which is also true of a new one.
    #[serde(default)]
    pub pace: Option<SpeechPace>,
    pub last_updated_at_ms: u64,
}

impl Default for CandidateVoiceProfile {
    /// An empty profile that is switched on and has learned nothing.
    ///
    /// Enabled by default is safe because empty is inert: with no examples and
    /// zero confidence, [`crate::voice::renderer`] renders nothing at all and
    /// the answer path behaves exactly as it did before this module existed.
    fn default() -> Self {
        Self {
            version: PROFILE_VERSION,
            enabled: true,
            language: "en".to_owned(),
            tone: VoiceTone::ConversationalProfessional,
            directness: 0.5,
            formality: 0.5,
            technical_density: 0.5,
            confidence: 0.0,
            preferred_answer_sentences: RangePreference::new(2, 4, 5),
            preferred_sentence_words: RangePreference::new(8, 16, 28),
            explanation_patterns: Vec::new(),
            preferred_phrases: Vec::new(),
            avoided_phrases: Vec::new(),
            examples: Vec::new(),
            sample_count: 0,
            approved_sample_count: 0,
            built_from_sample_count: 0,
            pace: None,
            last_updated_at_ms: 0,
        }
    }
}

impl CandidateVoiceProfile {
    /// Refuse a profile this build cannot honestly read.
    ///
    /// Strict about the values a wrong reading would silently corrupt an answer
    /// with: an unreadable version, a range that is not a range, a probability
    /// outside 0..=1. The store turns a failure here into a reset-to-default
    /// with the bad file moved aside, rather than an application that will not
    /// start.
    pub fn validate(&self) -> Result<()> {
        if self.version == 0 || self.version > PROFILE_VERSION {
            return Err(AppError::validation(format!(
                "candidate voice profile version {} cannot be read by this build (understands up \
                 to {PROFILE_VERSION})",
                self.version
            )));
        }
        for (name, value) in [
            ("directness", self.directness),
            ("formality", self.formality),
            ("technical_density", self.technical_density),
            ("confidence", self.confidence),
        ] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(AppError::validation(format!(
                    "candidate voice profile `{name}` must be between 0.0 and 1.0"
                )));
            }
        }
        if !self.preferred_answer_sentences.is_ordered() {
            return Err(AppError::validation(
                "candidate voice profile preferred_answer_sentences must be an ordered range \
                 starting above zero",
            ));
        }
        if !self.preferred_sentence_words.is_ordered() {
            return Err(AppError::validation(
                "candidate voice profile preferred_sentence_words must be an ordered range \
                 starting above zero",
            ));
        }
        // A pace that is not arithmetic would be shown to somebody as a rate.
        // Refused rather than clamped: `NaN` words a minute is a measurement
        // that never happened, and the store's recovery is to start again.
        if let Some(pace) = self.pace {
            if !pace.is_sound() {
                return Err(AppError::validation(
                    "candidate voice profile pace is not a measurement",
                ));
            }
        }
        for example in &self.examples {
            if !example.confidence.is_finite() || !(0.0..=1.0).contains(&example.confidence) {
                return Err(AppError::validation(format!(
                    "voice example `{}` has a confidence outside 0.0..=1.0",
                    example.id
                )));
            }
        }
        Ok(())
    }

    /// Examples worth using: approved, and long enough to show a shape.
    pub fn usable_examples(&self, min_words: usize) -> impl Iterator<Item = &VoiceExample> {
        self.examples
            .iter()
            .filter(move |example| example.is_usable(min_words))
    }

    /// How many usable examples sit in each category, empty categories omitted.
    pub fn category_counts(&self, min_words: usize) -> Vec<(VoiceCategory, usize)> {
        VoiceCategory::ALL
            .iter()
            .map(|category| {
                let count = self
                    .usable_examples(min_words)
                    .filter(|example| example.category == *category)
                    .count();
                (*category, count)
            })
            .filter(|(_, count)| *count > 0)
            .collect()
    }

    /// Samples added since the profile was last derived.
    pub fn pending_samples(&self) -> usize {
        self.examples
            .len()
            .saturating_sub(self.built_from_sample_count)
    }

    /// Whether this profile has enough behind it to speak for somebody.
    ///
    /// Both halves matter. Sample count alone would let eight one-line answers
    /// become "your voice"; confidence alone would let a single very
    /// characteristic sample do it.
    pub fn is_ready(&self, min_samples: usize, min_confidence: f32) -> bool {
        self.enabled
            && self.approved_sample_count >= min_samples
            && self.confidence >= min_confidence
    }
}

/// One style example as it will appear in a prompt.
///
/// Separate from [`VoiceExample`] on purpose, and the difference is the safety
/// property. A `VoiceExample` holds what the candidate actually said, facts and
/// all, because that is the record. This holds what a model is allowed to see:
/// the same sentences with the employers, projects, figures and dates taken out
/// by [`crate::voice::extractor::defactualize`].
///
/// The conversion is one-way and happens at selection time, so there is no
/// route by which the factual form reaches a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceExamplePrompt {
    pub category: VoiceCategory,
    /// The kind of question this shape answers, de-factualised like the answer.
    pub question: String,
    /// The de-factualised answer. Never the stored one.
    pub answer: String,
}

/// The voice half of a context package.
///
/// Deliberately not an [`EvidenceSource`]. It travels beside the evidence in
/// [`crate::context::ContextPackage`] rather than among it, renders under its
/// own heading, and says in that heading that it grounds nothing.
///
/// [`EvidenceSource`]: crate::context::EvidenceSource
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceContext {
    /// The characteristics, already rendered as short lines.
    pub summary: String,
    pub examples: Vec<VoiceExamplePrompt>,
    /// How much of this is believed, carried through so the prompt can be
    /// honest about a thin profile rather than presenting a guess as a rule.
    pub confidence: f32,
}

impl VoiceContext {
    /// Whether there is anything here worth spending prompt space on.
    pub fn is_empty(&self) -> bool {
        self.summary.trim().is_empty() && self.examples.is_empty()
    }
}

/// Milliseconds since the Unix epoch.
///
/// A clock reading before 1970 is not something this application needs to
/// model, so a system clock set behind the epoch reads as 0 rather than
/// panicking on a unit conversion during an interview.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_speech_outweighs_an_approved_generated_answer() {
        // The whole defence against the feedback loop: an answer this
        // application wrote, approved for style, must never count as much as
        // the candidate's own recorded words. If these ever equalise, generated
        // phrasing compounds into the profile and every answer drifts further
        // towards sounding like a model.
        assert!(
            VoiceSampleSource::SpokenTraining.weight()
                > VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer.weight()
        );
        assert!(
            VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer.weight()
                < VoiceSampleSource::ImportedSample.weight()
        );
    }

    #[test]
    fn the_source_weights_are_strictly_decreasing_in_declaration_order() {
        // The ordering is the trust ranking, so a tie would make two different
        // provenances interchangeable and a source added in the middle without
        // a weight would silently equal its neighbour.
        for pair in VoiceSampleSource::ALL.windows(2) {
            let [stronger, weaker] = pair else {
                unreachable!("windows(2) yields pairs")
            };
            assert!(
                stronger.weight() > weaker.weight(),
                "{stronger} ({}) must outweigh {weaker} ({})",
                stronger.weight(),
                weaker.weight()
            );
        }
    }

    #[test]
    fn reading_a_script_aloud_teaches_less_than_explaining_it() {
        // Design decision D2: in a paraphrase the words are the candidate's
        // own, and in a reading they are not — so the two cannot weigh the
        // same, and both sit below the microphone in an actual interview.
        assert!(
            VoiceSampleSource::ParaphraseCalibration.weight()
                > VoiceSampleSource::ReadingCalibration.weight()
        );
        assert!(
            VoiceSampleSource::SpokenTraining.weight()
                > VoiceSampleSource::ParaphraseCalibration.weight()
        );
        assert!(
            VoiceSampleSource::ReadingCalibration.weight()
                > VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer.weight(),
            "words somebody actually said still beat words this application wrote"
        );
    }

    #[test]
    fn only_generated_text_needs_an_explicit_yes() {
        for source in VoiceSampleSource::ALL {
            assert_eq!(
                source.requires_explicit_approval(),
                *source == VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer,
                "{source} classified wrongly"
            );
            assert_eq!(
                source.is_candidate_authored(),
                !source.requires_explicit_approval()
            );
        }
    }

    #[test]
    fn an_empty_profile_is_valid_and_inert() {
        let profile = CandidateVoiceProfile::default();
        profile.validate().expect("the empty profile must be valid");
        assert_eq!(profile.usable_examples(12).count(), 0);
        assert!(!profile.is_ready(8, 0.5));
    }

    #[test]
    fn a_profile_from_a_newer_build_is_refused_rather_than_guessed_at() {
        let profile = CandidateVoiceProfile {
            version: PROFILE_VERSION + 1,
            ..CandidateVoiceProfile::default()
        };
        let error = profile
            .validate()
            .expect_err("a newer version must be refused");
        assert_eq!(error.kind(), "validation");
    }

    #[test]
    fn a_probability_outside_the_unit_interval_is_refused() {
        for broken in [-0.1_f32, 1.4, f32::NAN] {
            let profile = CandidateVoiceProfile {
                confidence: broken,
                ..CandidateVoiceProfile::default()
            };
            assert!(profile.validate().is_err(), "{broken} must be refused");
        }
    }

    #[test]
    fn a_range_that_is_not_a_range_is_refused() {
        let profile = CandidateVoiceProfile {
            preferred_answer_sentences: RangePreference::new(6, 3, 4),
            ..CandidateVoiceProfile::default()
        };
        assert!(profile.validate().is_err());
    }

    #[test]
    fn every_category_names_adjacent_categories_that_are_not_itself() {
        for category in VoiceCategory::ALL {
            let adjacent = category.adjacent();
            assert!(!adjacent.is_empty(), "{category} has no fallback");
            assert!(
                !adjacent.contains(category),
                "{category} lists itself as adjacent"
            );
        }
    }

    #[test]
    fn a_range_built_around_a_measurement_stays_ordered() {
        let range = RangePreference::around(3, 1, 1, 8);
        assert!(range.is_ordered());
        assert_eq!(range.preferred, 3);

        // Clamped from both ends without the ordering breaking.
        assert!(RangePreference::around(0, 2, 1, 6).is_ordered());
        assert!(RangePreference::around(99, 2, 1, 6).is_ordered());
    }
}
