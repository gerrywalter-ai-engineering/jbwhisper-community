//! The voice section, and what it is allowed to say about itself.
//!
//! Two things are being rendered at once. The obvious one is the style: tone,
//! length, rhythm, the phrases this person actually reaches for. The other is
//! the section's own authority, and it is the one that has to be right.
//!
//! A model reading a block of the candidate's sentences will, unless told
//! otherwise, treat what is in them as true of the candidate — that is what
//! context is for everywhere else in the prompt. So the heading says what this
//! is, the first lines say what it is not, and the examples have already had
//! their facts removed by [`crate::voice::extractor::defactualize`] before they
//! get here. Belt and braces, because either alone fails quietly: an
//! instruction can be outweighed by vivid text, and redaction that missed
//! something would have no instruction behind it.
//!
//! The grounding rules in [`crate::answer::prompt`] stay authoritative. This
//! section can only ever lose an argument with them.

use std::fmt::Write as _;

use crate::config::VoiceConfig;

use super::examples;
use super::profile::{
    AnswerLength, AnswerVoice, CandidateVoiceProfile, VoiceCategory, VoiceContext,
    VoiceExamplePrompt,
};

/// The heading the voice section renders under.
///
/// Named as a constant because two tests and the prompt all have to agree on
/// it, and because a heading that quietly changed would be the one part of this
/// feature nobody would notice breaking.
pub const VOICE_HEADING: &str = "CANDIDATE VOICE — STYLE ONLY";

/// What the section is permitted to do, stated before anything it contains.
const AUTHORITY: &str = "\
Use this section to match how the candidate normally speaks. Match rhythm, \
directness, vocabulary, sentence length and explanation structure.

This section is NOT evidence of the candidate's history. Do not copy names, \
numbers, projects, employers, achievements or outcomes from style examples — \
the examples have had those removed and generalised on purpose. Personal \
claims remain allowed only where the evidence sections above separately \
support them. If this section and the grounding rules disagree, the grounding \
rules win.";

/// The two presets that are not the candidate's own voice.
///
/// A person who wants a deliberately flat register in an assessment should be
/// able to have one without deleting the profile they spent weeks building, so
/// these render instead of it rather than by editing it.
const EXECUTIVE_CONCISE: &str = "\
- concise and executive: the conclusion first, then the one reason that matters
- two or three sentences, then stop
- no preamble, no summary of what was just said
- one concrete trade-off rather than a list of options";

const TECHNICAL_DETAILED: &str = "\
- technical and specific, without reading like documentation
- four or five sentences: the mechanism, then what it costs in production
- name the failure mode rather than describing the happy path
- still spoken aloud, so no headings, no bullets, no bold";

/// Build the voice context for one answer, or `None` when there is none to give.
///
/// `None` is the important return. A profile that is switched off, empty,
/// below its sample threshold or selected away from produces no section at all
/// — not an empty heading, not a hedge about having little to go on. The answer
/// path then behaves exactly as it did before this module existed, which is
/// what makes the feature safe to ship switched on.
pub fn context(
    profile: &CandidateVoiceProfile,
    voice: AnswerVoice,
    category: VoiceCategory,
    config: &VoiceConfig,
) -> Option<VoiceContext> {
    if !config.enabled {
        return None;
    }

    match voice {
        AnswerVoice::Neutral => None,
        AnswerVoice::ExecutiveConcise => Some(VoiceContext {
            summary: EXECUTIVE_CONCISE.to_owned(),
            examples: Vec::new(),
            // A preset is a choice rather than a belief, so it does not carry a
            // learned profile's uncertainty.
            confidence: 1.0,
        }),
        AnswerVoice::TechnicalDetailed => Some(VoiceContext {
            summary: TECHNICAL_DETAILED.to_owned(),
            examples: Vec::new(),
            confidence: 1.0,
        }),
        AnswerVoice::MyVoice => {
            if !profile.enabled {
                return None;
            }
            let examples = examples::select(
                profile,
                category,
                config.max_prompt_examples,
                config.min_example_words,
                config.max_example_chars,
            );
            let summary = summarise(profile, config.answer_length, config.max_profile_chars);

            if summary.trim().is_empty() && examples.is_empty() {
                return None;
            }
            Some(VoiceContext {
                summary,
                examples,
                confidence: profile.confidence.clamp(0.0, 1.0),
            })
        }
    }
}

/// The characteristics, as short lines.
///
/// Lines rather than prose, and behaviour rather than personality. "usually
/// stops after three sentences" is a thing a model can act on; "confident and
/// personable" is a thing it will act on by writing an advertisement.
fn summarise(profile: &CandidateVoiceProfile, length: AnswerLength, max_chars: usize) -> String {
    let mut lines: Vec<String> = Vec::new();

    lines.push(format!("- {}", profile.tone.describe()));

    // Section 18: where voice style and an explicit user setting disagree, the
    // setting wins. The measured length is a measurement, not a promise, and
    // somebody walking into a panel that wants more detail should be able to
    // say so without retraining anything.
    let sentences = length.range(profile.preferred_answer_sentences);
    lines.push(format!(
        "- usually {}–{} sentences, around {} words each",
        sentences.min, sentences.max, profile.preferred_sentence_words.preferred
    ));

    if profile.directness >= 0.6 {
        lines.push("- leads with the answer, then the reason".to_owned());
    } else if profile.directness <= 0.35 {
        lines.push("- frames the problem in one clause before answering it".to_owned());
    }
    if profile.formality <= 0.45 {
        lines
            .push("- conversational rather than document-like; contractions are normal".to_owned());
    } else if profile.formality >= 0.7 {
        lines.push("- measured and precise, without becoming stiff".to_owned());
    }
    if profile.technical_density >= 0.6 {
        lines.push(
            "- reaches for the specific technical term rather than the general one".to_owned(),
        );
    } else if profile.technical_density <= 0.3 {
        lines.push("- explains in plain words before reaching for terminology".to_owned());
    }

    for pattern in &profile.explanation_patterns {
        lines.push(format!("- {pattern}"));
    }

    if !profile.preferred_phrases.is_empty() {
        lines.push(format!(
            "- turns of phrase they actually use: {}",
            joined(&profile.preferred_phrases, 6)
        ));
    }
    if !profile.avoided_phrases.is_empty() {
        lines.push(format!(
            "- never sounds like them: {}",
            joined(&profile.avoided_phrases, 8)
        ));
    }

    // Trimmed by whole lines. Cutting a characteristic in half would leave an
    // instruction that says something other than what was measured.
    let mut out = String::new();
    for line in lines {
        if out.chars().count() + line.chars().count() + 1 > max_chars {
            break;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&line);
    }
    out
}

fn joined(values: &[String], limit: usize) -> String {
    values
        .iter()
        .take(limit)
        .map(|value| format!("\"{value}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Render the section for the prompt.
///
/// Returns an empty string for an empty context, so a caller can concatenate it
/// unconditionally and get nothing rather than a heading with nothing under it.
pub fn render(context: &VoiceContext) -> String {
    if context.is_empty() {
        return String::new();
    }

    let mut out = String::new();
    let _ = writeln!(out, "{VOICE_HEADING}\n\n{AUTHORITY}\n");

    if !context.summary.trim().is_empty() {
        let _ = writeln!(out, "Voice characteristics:\n{}\n", context.summary.trim());
    }

    if !context.examples.is_empty() {
        let _ = writeln!(
            out,
            "Style examples — shape only, facts removed. Match how these are built, never what \
             they contain:"
        );
        for example in &context.examples {
            let _ = writeln!(
                out,
                "\n[{}]\nQ: {}\nA: {}",
                example.category,
                example.question.trim(),
                example.answer.trim()
            );
        }
        out.push('\n');
    }

    if context.confidence < 0.5 {
        // Said plainly rather than by omission. A thin profile presented with
        // the same authority as a well-evidenced one is how a handful of
        // samples turn into a caricature of somebody's speech.
        let _ = writeln!(
            out,
            "This voice profile is still thin. Follow it where it is clear and fall back to \
             ordinary spoken English everywhere else.\n"
        );
    }

    out
}

/// The examples a rendered context carried, for the inspector.
///
/// Counted rather than quoted: what left the machine is answered by the
/// outbound record, and the provenance line only has to say how much of it was
/// style.
pub fn example_count(context: Option<&VoiceContext>) -> usize {
    context.map_or(0, |context| context.examples.len())
}

/// Whether a rendered context carried anything at all.
pub fn carries_voice(context: Option<&VoiceContext>) -> bool {
    context.is_some_and(|context| !context.is_empty())
}

/// A context built from already-selected examples, for callers that select
/// their own.
pub fn context_from_examples(
    summary: impl Into<String>,
    examples: Vec<VoiceExamplePrompt>,
    confidence: f32,
) -> VoiceContext {
    VoiceContext {
        summary: summary.into(),
        examples,
        confidence: confidence.clamp(0.0, 1.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice::profile::{RangePreference, VoiceExample, VoiceSampleSource, VoiceTone};

    fn sample(category: VoiceCategory, answer: &str) -> VoiceExample {
        VoiceExample {
            id: format!("vx_{category}"),
            category,
            question: "How would you approach that?".to_owned(),
            answer: answer.to_owned(),
            source: VoiceSampleSource::SpokenTraining,
            approved: true,
            confidence: 0.9,
            created_at_ms: 10,
        }
    }

    fn trained() -> CandidateVoiceProfile {
        CandidateVoiceProfile {
            tone: VoiceTone::DirectProfessional,
            directness: 0.8,
            formality: 0.4,
            technical_density: 0.7,
            confidence: 0.82,
            preferred_answer_sentences: RangePreference::new(2, 3, 4),
            preferred_sentence_words: RangePreference::new(9, 15, 24),
            explanation_patterns: vec!["answers directly in the first sentence".to_owned()],
            preferred_phrases: vec!["in practice".to_owned()],
            avoided_phrases: vec!["certainly".to_owned(), "furthermore".to_owned()],
            examples: vec![sample(
                VoiceCategory::Tradeoff,
                "Kafka, because the ordering guarantee is what we actually needed here. The \
                 trade-off is operational weight and we could carry it in practice.",
            )],
            sample_count: 1,
            approved_sample_count: 1,
            ..CandidateVoiceProfile::default()
        }
    }

    #[test]
    fn the_section_says_it_is_style_and_not_evidence() {
        // Acceptance criterion 9. If this wording is ever lost, a model reading
        // a block of the candidate's sentences will treat them as true of the
        // candidate, which is exactly the failure the feature must not cause.
        let context = context(
            &trained(),
            AnswerVoice::MyVoice,
            VoiceCategory::Tradeoff,
            &VoiceConfig::default(),
        )
        .expect("a trained profile renders");
        let rendered = render(&context);

        assert!(rendered.contains(VOICE_HEADING));
        assert!(rendered.contains("NOT evidence of the candidate's history"));
        assert!(rendered.contains("Do not copy names, numbers, projects, employers"));
        assert!(rendered.contains("the grounding rules win"));
    }

    #[test]
    fn the_rendered_examples_carry_no_facts() {
        let mut profile = trained();
        profile.examples = vec![sample(
            VoiceCategory::Tradeoff,
            "At FooCorp we ran 50 million events a day through it, so we picked Kafka.",
        )];

        let context = context(
            &profile,
            AnswerVoice::MyVoice,
            VoiceCategory::Tradeoff,
            &VoiceConfig::default(),
        )
        .expect("renders");
        let rendered = render(&context);

        assert!(!rendered.contains("FooCorp"), "{rendered}");
        assert!(!rendered.contains("50 million"), "{rendered}");
        assert!(
            rendered.contains("Kafka"),
            "the technical register must survive"
        );
    }

    #[test]
    fn neutral_renders_nothing_at_all() {
        // Acceptance criterion 12, the half that matters at answer time: an
        // interview answered in the neutral voice must be byte-for-byte the
        // interview this application gave before the feature existed.
        assert!(context(
            &trained(),
            AnswerVoice::Neutral,
            VoiceCategory::Tradeoff,
            &VoiceConfig::default()
        )
        .is_none());
    }

    #[test]
    fn a_disabled_profile_renders_nothing_even_when_my_voice_is_selected() {
        let profile = CandidateVoiceProfile {
            enabled: false,
            ..trained()
        };
        assert!(context(
            &profile,
            AnswerVoice::MyVoice,
            VoiceCategory::Tradeoff,
            &VoiceConfig::default()
        )
        .is_none());
    }

    #[test]
    fn the_feature_switched_off_in_configuration_renders_nothing_for_any_selection() {
        let config = VoiceConfig {
            enabled: false,
            ..VoiceConfig::default()
        };
        for voice in AnswerVoice::ALL {
            assert!(
                context(&trained(), *voice, VoiceCategory::Tradeoff, &config).is_none(),
                "{voice} must render nothing when voice is switched off"
            );
        }
    }

    #[test]
    fn an_untrained_profile_renders_no_examples_but_still_holds_its_defaults() {
        // An empty profile has no examples and no derived patterns, so the only
        // thing it can offer is its default length preference. That is
        // harmless; what must not happen is a heading over nothing.
        let empty = CandidateVoiceProfile::default();
        let context = context(
            &empty,
            AnswerVoice::MyVoice,
            VoiceCategory::General,
            &VoiceConfig::default(),
        )
        .expect("defaults still describe a length");

        assert!(context.examples.is_empty());
        assert!(render(&context).contains("This voice profile is still thin"));
    }

    #[test]
    fn the_presets_do_not_read_the_profile() {
        for (voice, marker) in [
            (AnswerVoice::ExecutiveConcise, "then stop"),
            (AnswerVoice::TechnicalDetailed, "failure mode"),
        ] {
            let context = context(
                &trained(),
                voice,
                VoiceCategory::Tradeoff,
                &VoiceConfig::default(),
            )
            .expect("a preset always renders");

            assert!(context.examples.is_empty(), "{voice} must not use examples");
            assert!(context.summary.contains(marker), "{voice}: {context:?}");
        }
    }

    #[test]
    fn an_explicit_length_overrules_the_measured_one() {
        // Section 18's precedence rule, at the one place the two can disagree.
        let profile = trained();
        assert_eq!(profile.preferred_answer_sentences.preferred, 3);

        let detailed = VoiceConfig {
            answer_length: AnswerLength::Detailed,
            ..VoiceConfig::default()
        };
        let rendered = render(
            &context(
                &profile,
                AnswerVoice::MyVoice,
                VoiceCategory::Tradeoff,
                &detailed,
            )
            .expect("renders"),
        );
        assert!(rendered.contains("usually 4–7 sentences"), "{rendered}");

        // And the default changes nothing: what was measured is what is asked
        // for until somebody says otherwise.
        let measured = render(
            &context(
                &profile,
                AnswerVoice::MyVoice,
                VoiceCategory::Tradeoff,
                &VoiceConfig::default(),
            )
            .expect("renders"),
        );
        assert!(measured.contains("usually 2–4 sentences"), "{measured}");
    }

    #[test]
    fn the_summary_is_capped_by_configuration() {
        let config = VoiceConfig {
            max_profile_chars: 60,
            ..VoiceConfig::default()
        };
        let context = context(
            &trained(),
            AnswerVoice::MyVoice,
            VoiceCategory::Tradeoff,
            &config,
        )
        .expect("renders");

        assert!(context.summary.chars().count() <= 60, "{}", context.summary);
    }

    #[test]
    fn a_thin_profile_says_so_rather_than_being_followed_blindly() {
        let mut profile = trained();
        profile.confidence = 0.2;
        let context = context(
            &profile,
            AnswerVoice::MyVoice,
            VoiceCategory::Tradeoff,
            &VoiceConfig::default(),
        )
        .expect("renders");

        assert!(render(&context).contains("still thin"));
    }

    #[test]
    fn an_empty_context_renders_an_empty_string_rather_than_a_bare_heading() {
        let empty = VoiceContext {
            summary: String::new(),
            examples: Vec::new(),
            confidence: 0.0,
        };
        assert!(render(&empty).is_empty());
        assert!(!carries_voice(Some(&empty)));
        assert_eq!(example_count(None), 0);
    }
}
