//! What a model makes of one captured pair.
//!
//! Design decision D6 and specification §7 step 5. A pair that has just closed
//! raises the same handful of questions every time — did that answer the
//! question, did it finish, is there anything in it that is actually *this*
//! person's, may it be filed as their knowledge, may it teach their voice, who
//! said it, and was any of that unclear — and this asks all of them in one
//! [`ModelRole::ConversationIntelligence`] call.
//!
//! ```text
//!   pair closes ─► accept (already detached) ─► analyse ─┬─ category  ─► the vault folder
//!                                                        ├─ speaker   ─► the review gates
//!                                                        └─ rationale ─► the review panel
//! ```
//!
//! **One call, not two.** It returns the vault folder category as well, so a
//! training pair no longer pays for [`crate::ingest::categorise`] *and* an
//! analysis. `categorise` is untouched and still serves its other callers —
//! the live answer path files generated answers through it, and that path has
//! no pair to analyse.
//!
//! **It never rewrites the sample.** The prompt says so at length, for the
//! reason [`super::harvest`]'s does: a polished version of somebody's answer
//! becomes something they are later told they said, in an interview, with no
//! way to check it. Nothing here returns wording at all — the schema has no
//! field that could carry a rewritten answer, which is the strongest form of
//! that rule available.
//!
//! **Failure is a review, never a loss.** Every path out of this module is
//! either an analysis or an error the caller swallows; a pair whose analysis
//! failed keeps `analysis: None`, is not filed automatically, and waits for a
//! person. It is never dropped, and it never fails the vault write —
//! specification §17's gates are about what may be saved without asking, not
//! about whether the words survive.

use serde::Deserialize;
use serde_json::json;

use crate::config::{AppConfig, ModelRole};
use crate::error::Result;
use crate::ingest::categorise::sanitise;
use crate::llm::{ChatMessage, ChatRequest, JsonSchema, LlmClient};
use crate::secrets::SecretStore;

use super::kinds::{CaptureKind, Speaker};
use super::session::PairAnalysis;

/// What is being analysed.
///
/// A struct rather than five arguments because the caller is assembling it
/// from a pair that has just closed, and a field left out of a positional call
/// would be a silently different question asked of the model.
#[derive(Debug, Clone, Copy)]
pub struct AnalysisRequest<'a> {
    pub question: &'a str,
    pub answer: &'a str,
    /// Why the pair was captured. The model is told, because a passage read
    /// aloud is a different thing to judge than an interview answer: it is
    /// *supposed* to contain nobody's own facts.
    pub kind: CaptureKind,
    /// Whether who spoke is already known from the channel the audio arrived
    /// on. In every live mode it is, and the model is asked to confirm rather
    /// than to guess — a microphone channel is better evidence than a reading
    /// of the words, and the two disagreeing is worth a reviewer's attention.
    pub attributed_by_channel: bool,
    /// Category folders already in the vault, so a name is reused rather than
    /// a synonym invented for it. The same courtesy `categorise` extends.
    pub existing: &'a [String],
}

/// The reply, in the model's own vocabulary.
///
/// Separate from [`PairAnalysis`], which crosses IPC in `camelCase` and holds
/// values this application has already made safe: a sanitised folder name, a
/// parsed speaker, clamped confidences. Deserialising the wire shape straight
/// into the stored one would tie the prompt's field names to the panel's.
#[derive(Debug, Deserialize)]
struct Analysed {
    addresses_question: bool,
    complete: bool,
    contains_candidate_facts: bool,
    evidence_suitable: bool,
    voice_suitable: bool,
    speaker: String,
    speaker_confidence: f64,
    ambiguity: Option<String>,
    rationale: String,
    category: String,
    confidence: f64,
}

const SYSTEM_PROMPT: &str = "\
You are reviewing one exchange from an interview training session: a question, \
and the words the candidate said after it. A person will read your reading of \
it before anything is kept, so say what you actually see.

Answer all of the following about this one exchange:

- `addresses_question`: true when the answer is a reply to the question that \
was asked, false when it answers a different one, wanders off, or is a request \
for clarification.
- `complete`: true when the answer reaches an end, false when it stops \
mid-thought, trails off, or is plainly the first part of something longer.
- `contains_candidate_facts`: true when the answer contains something specific \
to this person — a system they built, a number they measured, a decision they \
made, an incident they were in. General knowledge anybody could state is not a \
candidate fact.
- `evidence_suitable`: true when those specifics are concrete enough to be \
quoted back as things this person did. False when the answer is entirely \
generic, hypothetical, or about what one 'would' do.
- `voice_suitable`: true when this shows how the person explains things — \
enough continuous speech to see their phrasing. A one-line answer is not, \
however correct it is.
- `speaker`: 'candidate' when the person being interviewed said this, \
'interviewer' when the questioner answered their own question or was \
explaining something, 'unknown' when the words genuinely do not say.
- `speaker_confidence`: between 0 and 1, how sure you are of that.
- `ambiguity`: one sentence naming what you could not decide — an unclear \
speaker, a garbled passage, two questions run together. Null when nothing was \
unclear. Do not invent a doubt to fill this in.
- `rationale`: one sentence a human trainer will read, saying why you judged it \
this way.
- `category`: the subject area in one to three words, as a person would name a \
folder — 'GenAI', 'Java', 'System Design', 'Databases', 'Leadership', \
'Testing', 'Security', 'Career'. Reuse a name from the folders already in use \
whenever this fits one; judge the subject rather than the wording.
- `confidence`: between 0 and 1, how sure you are of this reading overall.

The rule that outranks every judgement above:

Do not rewrite the answer. Do not improve it, do not complete it, do not tidy \
it, and do not repeat a corrected version of it anywhere in your reply. What \
was said is a record, and a better version of somebody's answer is the worst \
possible thing to hand them: they will be told later that this is what they \
said, in an interview, with no way to check it. Judge the words as they are, \
including the false starts and the filler.

Report only what this exchange shows. An answer you would have liked is not an \
answer that was given, and a fact that was not stated is not a fact.";

fn schema() -> JsonSchema {
    JsonSchema {
        name: "pair_analysis".to_owned(),
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": [
                "addresses_question",
                "complete",
                "contains_candidate_facts",
                "evidence_suitable",
                "voice_suitable",
                "speaker",
                "speaker_confidence",
                "ambiguity",
                "rationale",
                "category",
                "confidence"
            ],
            "properties": {
                "addresses_question": { "type": "boolean" },
                "complete": { "type": "boolean" },
                "contains_candidate_facts": { "type": "boolean" },
                "evidence_suitable": { "type": "boolean" },
                "voice_suitable": { "type": "boolean" },
                "speaker": {
                    "type": "string",
                    "enum": ["candidate", "interviewer", "unknown"]
                },
                "speaker_confidence": { "type": "number" },
                "ambiguity": {
                    "type": ["string", "null"],
                    "description": "One sentence, or null when nothing was unclear."
                },
                "rationale": { "type": "string" },
                "category": {
                    "type": "string",
                    "description": "One to three words naming the subject area."
                },
                "confidence": { "type": "number" }
            }
        }),
    }
}

/// Read one closed pair, and say what it is.
///
/// One model call. The category comes back with everything else, which is the
/// whole reason this replaces the separate categorise call on the training
/// path rather than sitting beside it.
///
/// Errors are returned rather than swallowed *here* — the caller is the one
/// that knows a failed analysis means "send it to review", and it is the only
/// caller. Nothing in this function can fail a write.
pub async fn analyse(
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    request: &AnalysisRequest<'_>,
) -> Result<PairAnalysis> {
    let mut brief = Vec::new();
    if !request.existing.is_empty() {
        brief.push(format!(
            "Folders already in use: {}",
            request.existing.join(", ")
        ));
    }
    brief.push(format!("Capture: {}.", describes(request.kind)));
    if request.attributed_by_channel {
        brief.push(
            "This answer was recorded on the candidate's own microphone channel, so it is \
             almost certainly theirs. Say so unless the words themselves contradict it."
                .to_owned(),
        );
    }
    brief.push(format!(
        "Question: {}\n\nAnswer, exactly as it was said:\n{}",
        request.question.trim(),
        request.answer.trim()
    ));

    let chat = ChatRequest::new(
        // The same role every other reading job in training uses. No new role,
        // and no model named outside `config.rs`.
        ModelRole::ConversationIntelligence,
        vec![
            ChatMessage::system(SYSTEM_PROMPT),
            ChatMessage::user(brief.join("\n\n")),
        ],
    )
    .with_schema(schema())
    // A judgement, wanted the same way twice. The variety that helps question
    // generation would only make two readings of one answer disagree.
    .with_temperature(0.0)
    .with_max_output_tokens(800);

    let analysed = client.complete::<Analysed>(config, secrets, &chat).await?;
    Ok(settle(analysed.value, request.kind))
}

/// Turn a reply into the value the rest of the application may act on.
///
/// Pure, so the narrowing can be checked without a provider: the folder name is
/// sanitised the way every other category is, an unrecognised speaker is
/// `Unknown` rather than an error, the confidences are clamped, and an empty
/// ambiguity string is `None` rather than a sentence that says nothing.
fn settle(analysed: Analysed, kind: CaptureKind) -> PairAnalysis {
    let speaker = analysed
        .speaker
        .trim()
        .to_lowercase()
        .parse::<Speaker>()
        .unwrap_or(Speaker::Unknown);

    PairAnalysis {
        addresses_question: analysed.addresses_question,
        complete: analysed.complete,
        contains_candidate_facts: analysed.contains_candidate_facts,
        // A calibration is the candidate speaking sentences this application
        // supplied, or explaining a passage it chose. Whatever a model makes of
        // the content, it can never be filed as their own experience — and a
        // `true` here would put that claim in front of a reviewer as if it
        // were open for discussion. `kinds::evidence_eligible` is the rule;
        // this keeps the panel from contradicting it.
        evidence_suitable: analysed.evidence_suitable && kind.never_evidence().is_none(),
        voice_suitable: analysed.voice_suitable,
        speaker,
        speaker_confidence: analysed.speaker_confidence.clamp(0.0, 1.0),
        ambiguity: analysed
            .ambiguity
            .map(|note| note.trim().to_owned())
            .filter(|note| !note.is_empty()),
        rationale: analysed.rationale.trim().to_owned(),
        category: sanitise(&analysed.category),
        confidence: analysed.confidence.clamp(0.0, 1.0),
    }
}

/// What this kind of capture is, in the words the model needs.
const fn describes(kind: CaptureKind) -> &'static str {
    match kind {
        CaptureKind::Interview => "an interview question and the candidate's answer to it",
        CaptureKind::WarmUp => {
            "a low-pressure opening question, asked to settle the microphone rather than to test \
             anything"
        }
        CaptureKind::ReadingCalibration => {
            "the candidate reading a passage this application supplied, out loud. The words are \
             not theirs and none of the content is their own experience"
        }
        CaptureKind::ParaphraseCalibration => {
            "the candidate explaining, in their own words, a passage this application supplied. \
             The wording is theirs; the subject is not"
        }
        CaptureKind::Drill => "a training exercise on one question",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn analysed() -> Analysed {
        Analysed {
            addresses_question: true,
            complete: true,
            contains_candidate_facts: true,
            evidence_suitable: true,
            voice_suitable: true,
            speaker: "candidate".to_owned(),
            speaker_confidence: 0.94,
            ambiguity: None,
            rationale: "  The answer names the allocator change and the measured result.  "
                .to_owned(),
            category: "GenAI/../secrets".to_owned(),
            confidence: 1.4,
        }
    }

    #[test]
    fn the_prompt_forbids_rewriting_what_was_said() {
        // Standing rule 7, and the same assertion `harvest.rs` makes about its
        // own prompt. A captured answer is a verbatim record; an analysis that
        // improved it would replace the record with a paraphrase.
        assert!(SYSTEM_PROMPT.contains("Do not rewrite the answer"));
        assert!(SYSTEM_PROMPT.contains("Do not improve it"));
        assert!(SYSTEM_PROMPT.contains("do not complete it"));
        assert!(SYSTEM_PROMPT.contains("do not repeat a corrected version"));
        assert!(SYSTEM_PROMPT.contains("Report only what this exchange shows"));

        // And the schema gives it nowhere to put one: no field carries wording
        // back, so a model that ignored the instruction still cannot return a
        // polished answer that anything downstream would store.
        let schema = schema().schema.to_string();
        assert!(!schema.contains("\"answer\""), "{schema}");
        assert!(!schema.contains("\"question\""), "{schema}");
    }

    #[test]
    fn the_prompt_asks_every_question_step_five_asks() {
        // Specification §7 step 5, in one call. If a field stops being asked
        // for, the panel silently loses a column.
        for field in [
            "addresses_question",
            "complete",
            "contains_candidate_facts",
            "evidence_suitable",
            "voice_suitable",
            "speaker",
            "speaker_confidence",
            "ambiguity",
            "rationale",
            "category",
            "confidence",
        ] {
            assert!(SYSTEM_PROMPT.contains(field), "the prompt must ask {field}");
            assert!(
                schema().schema.to_string().contains(field),
                "the schema must require {field}"
            );
        }
    }

    #[test]
    fn a_reply_is_made_safe_before_anything_acts_on_it() {
        let analysis = settle(analysed(), CaptureKind::Interview);

        // A category becomes a directory name.
        assert_eq!(analysis.category, "GenAI secrets");
        // Confidences are bounded whatever the model wrote.
        assert!((analysis.confidence - 1.0).abs() < f64::EPSILON);
        assert!((analysis.speaker_confidence - 0.94).abs() < f64::EPSILON);
        assert_eq!(analysis.speaker, Speaker::Candidate);
        assert_eq!(
            analysis.rationale,
            "The answer names the allocator change and the measured result."
        );
        assert!(analysis.ambiguity.is_none());
    }

    #[test]
    fn a_speaker_nobody_recognises_is_unknown_rather_than_an_error() {
        // A failed analysis sends a pair to review; a *mangled* one must not
        // throw away the ten other fields that were fine.
        let analysis = settle(
            Analysed {
                speaker: "  Candidate ".to_owned(),
                ..analysed()
            },
            CaptureKind::Interview,
        );
        assert_eq!(analysis.speaker, Speaker::Candidate);

        let analysis = settle(
            Analysed {
                speaker: "the second voice".to_owned(),
                ..analysed()
            },
            CaptureKind::Interview,
        );
        assert_eq!(analysis.speaker, Speaker::Unknown);
    }

    #[test]
    fn an_empty_ambiguity_is_nothing_rather_than_a_sentence_saying_nothing() {
        let analysis = settle(
            Analysed {
                ambiguity: Some("   ".to_owned()),
                ..analysed()
            },
            CaptureKind::Interview,
        );
        assert!(analysis.ambiguity.is_none());

        let analysis = settle(
            Analysed {
                ambiguity: Some(" Two people may be speaking here. ".to_owned()),
                ..analysed()
            },
            CaptureKind::Interview,
        );
        assert_eq!(
            analysis.ambiguity.as_deref(),
            Some("Two people may be speaking here.")
        );
    }

    #[test]
    fn a_model_cannot_talk_a_calibration_into_being_evidence() {
        // Acceptance criterion 3 reaches the panel too. `evidence_eligible` is
        // the rule and it never asks a model — but a reviewer reading
        // "suitable as evidence: yes" beside a Save button that refuses is
        // being told two different things.
        for kind in [
            CaptureKind::ReadingCalibration,
            CaptureKind::ParaphraseCalibration,
        ] {
            let analysis = settle(analysed(), kind);
            assert!(!analysis.evidence_suitable, "{kind}");
            assert!(
                analysis.voice_suitable,
                "{kind} still teaches how somebody speaks"
            );
        }
        assert!(settle(analysed(), CaptureKind::Interview).evidence_suitable);
    }

    #[test]
    fn every_capture_kind_can_be_described_to_the_model() {
        for kind in CaptureKind::ALL {
            assert!(!describes(*kind).is_empty(), "{kind}");
        }
    }
}
