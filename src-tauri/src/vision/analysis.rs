//! Frontier vision.
//!
//! Sends the actual pixels to a real multimodal model and gets back a
//! structured reading of what is on screen. There is no OCR heuristic, no
//! "looks like a stack trace" rule, and no cached description: the model looks
//! at the image or the feature does not run.
//!
//! The structure matters because the answer engine consumes it. `relevant_code`
//! is what makes "why is this unsafe?" answerable — the model transcribes what
//! it can read, and the answer is written against that transcription rather
//! than against a guess about what such code usually looks like.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::config::{AppConfig, ModelRole};
use crate::conversation::ScreenFidelity;
use crate::error::{AppError, Result};
use crate::llm::client::{ChatOutcome, JsonSchema};
use crate::llm::LlmClient;
use crate::secrets::SecretStore;
use crate::vision::capture::Screenshot;

/// What the model read off the screen.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ScreenAnalysis {
    /// What kind of screen this is, in the model's words: an editor, a terminal,
    /// a diagram, a coding challenge, a slide.
    pub screen_type: String,
    pub language: Option<String>,
    /// What the screen is asking of the candidate, if anything.
    pub task: Option<String>,
    /// The problem visible on screen — an error, a bug, a question.
    pub problem: Option<String>,
    /// Code transcribed from the screen, so the answer can be written against
    /// what is actually there.
    pub relevant_code: Option<String>,
    pub requires_code_solution: bool,
    /// How readable the screen was. Low means ask for a tighter crop rather
    /// than trusting the reading.
    pub confidence: f64,
}

impl ScreenAnalysis {
    /// A short description for the context package.
    pub fn describe(&self) -> String {
        let mut description = format!("Screen: {}", self.screen_type);

        if let Some(language) = &self.language {
            let _ = write!(description, " ({language})");
        }
        if let Some(task) = &self.task {
            let _ = write!(description, "\nTask: {task}");
        }
        if let Some(problem) = &self.problem {
            let _ = write!(description, "\nProblem: {problem}");
        }
        if let Some(code) = &self.relevant_code {
            let _ = write!(description, "\n\nCode on screen:\n{code}");
        }

        description
    }

    /// Whether the reading is trustworthy enough to answer from.
    ///
    /// Below this the model could not read the screen, and answering from a
    /// guess about blurry text is worse than saying so.
    pub fn is_legible(&self) -> bool {
        self.confidence >= 0.4
    }
}

pub fn schema() -> JsonSchema {
    JsonSchema {
        name: "screen_analysis".to_owned(),
        schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": [
                "screen_type",
                "language",
                "task",
                "problem",
                "relevant_code",
                "requires_code_solution",
                "confidence"
            ],
            "properties": {
                "screen_type": {
                    "type": "string",
                    "description": "What this screen is: code editor, terminal, architecture diagram, coding challenge, slide, browser, something else."
                },
                "language": {
                    "type": ["string", "null"],
                    "description": "Programming language visible, when there is one."
                },
                "task": {
                    "type": ["string", "null"],
                    "description": "What the screen asks the candidate to do, when it asks anything."
                },
                "problem": {
                    "type": ["string", "null"],
                    "description": "The specific problem visible: an error message, a bug, a failing assertion."
                },
                "relevant_code": {
                    "type": ["string", "null"],
                    "description": "Transcribe the code that matters, as literally as you can read it. Null when there is no code."
                },
                "requires_code_solution": {
                    "type": "boolean",
                    "description": "Whether answering well means writing code."
                },
                "confidence": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 1,
                    "description": "How readable the screen was. Be honest: low confidence is more useful than a confident guess."
                }
            }
        }),
    }
}

pub const SYSTEM_PROMPT: &str = "\
You are looking at a screenshot of a candidate's screen during a technical \
interview. Report what is actually there.

- Transcribe code as literally as you can read it. Do not tidy it, complete it, \
or correct what looks like a mistake — a bug you 'fixed' while reading is the \
bug the interviewer is asking about.
- If text is too small or blurred to read, say so through a low confidence \
rather than guessing at it.
- `problem` is what is visibly wrong or being asked, not what you suspect might \
be wrong in code you cannot see.
- Describe only what is on this screen. Do not infer the rest of the codebase.";

/// Ask a multimodal model to read the screen.
pub async fn analyse(
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    screenshot: &Screenshot,
    question: Option<&str>,
) -> Result<ChatOutcome<ScreenAnalysis>> {
    analyse_with_fidelity(
        client,
        config,
        secrets,
        screenshot,
        question,
        ScreenFidelity::High,
        None,
    )
    .await
}

/// Analyse with an explicit provider image-detail level.
///
/// The current Chat Completions transports document `low` and `high`; the
/// rolling cache never uses `auto`, so coarse relevance cannot silently become
/// a high-cost image request.
pub async fn analyse_with_fidelity(
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    screenshot: &Screenshot,
    question: Option<&str>,
    fidelity: ScreenFidelity,
    compliance: Option<crate::privacy::ComplianceProvenance>,
) -> Result<ChatOutcome<ScreenAnalysis>> {
    let request = analysis_request_with_authority(screenshot, question, fidelity, compliance);
    client
        .complete::<ScreenAnalysis>(config, secrets, &request)
        .await
}

/// The request that carries the image.
///
/// Multimodal content is an array of parts rather than a string, so this builds
/// the message content directly.
pub fn analysis_request(
    screenshot: &Screenshot,
    question: Option<&str>,
) -> crate::llm::ChatRequest {
    analysis_request_with_fidelity(screenshot, question, ScreenFidelity::High)
}

pub fn analysis_request_with_fidelity(
    screenshot: &Screenshot,
    question: Option<&str>,
    fidelity: ScreenFidelity,
) -> crate::llm::ChatRequest {
    analysis_request_with_authority(screenshot, question, fidelity, None)
}

/// The same request, carrying the compliance decision that permitted it.
///
/// A separate constructor rather than a fourth parameter on the one above,
/// because the plain form is what the tests and the diagnostic paths use and
/// they have no gate decision to hand. The live path always has one.
pub fn analysis_request_with_authority(
    screenshot: &Screenshot,
    question: Option<&str>,
    fidelity: ScreenFidelity,
    compliance: Option<crate::privacy::ComplianceProvenance>,
) -> crate::llm::ChatRequest {
    let instruction = question.map_or_else(
        || "Describe what is on this screen.".to_owned(),
        |question| format!("The interviewer just asked: \"{question}\"\n\nRead the screen with that question in mind."),
    );

    let content = json!([
        { "type": "text", "text": instruction },
        {
            "type": "image_url",
            "image_url": {
                "url": screenshot.to_data_uri(),
                "detail": provider_detail(fidelity)
            }
        }
    ]);

    let mut request = crate::llm::ChatRequest::new(
        ModelRole::Vision,
        vec![crate::llm::ChatMessage::system(SYSTEM_PROMPT)],
    )
    .with_schema(schema())
    .with_temperature(0.0)
    .with_max_output_tokens(1_200)
    // The pixels themselves, not a description of them. The inspector reports
    // that distinction, because it is the one people care about.
    .with_provenance({
        let provenance = crate::privacy::Provenance::default().with_image(
            &screenshot.info.display,
            screenshot.info.width,
            screenshot.info.height,
            screenshot.info.bytes,
        );
        match compliance {
            Some(compliance) => provenance.with_compliance(compliance),
            None => provenance,
        }
    });

    request.multimodal_user_content = Some(content);
    request
}

/// The system prompt when the images are several monitors or something the
/// candidate attached, rather than the one screen the rolling path reads.
pub const SHARED_IMAGES_SYSTEM_PROMPT: &str = "\
You are looking at images a candidate shared during a technical interview: a \
screenshot of each of their monitors, or an image they attached. Each image is \
introduced by its label. Report what is actually there.

- Read every image. In `screen_type`, say what each one shows, by its label — \
for example \"screen 01: code editor; screen 02: coding challenge in a browser\".
- `task` and `problem` come from whichever image shows them; name the label \
when it is not obvious.
- Transcribe code as literally as you can read it. Do not tidy it, complete it, \
or correct what looks like a mistake.
- If text is too small or blurred to read, say so through a low confidence \
rather than guessing at it.
- Describe only what is in these images.";

/// One labelled image in a shared-images request.
#[derive(Debug, Clone, Copy)]
pub struct LabelledImage<'a> {
    /// "screen 01", or "attached image `diagram.png`".
    pub label: &'a str,
    /// Extra description shown with the label, such as size and position.
    pub detail: &'a str,
    pub image: &'a Screenshot,
}

/// Every image in one request, so several monitors cost one model call rather
/// than one each plus a merge.
pub fn shared_images_request(
    images: &[LabelledImage<'_>],
    instruction: &str,
    compliance: Option<crate::privacy::ComplianceProvenance>,
) -> crate::llm::ChatRequest {
    let mut parts = vec![json!({ "type": "text", "text": instruction })];
    for image in images {
        let caption = if image.detail.is_empty() {
            format!("{}:", image.label)
        } else {
            format!("{} ({}):", image.label, image.detail)
        };
        parts.push(json!({ "type": "text", "text": caption }));
        parts.push(json!({
            "type": "image_url",
            "image_url": {
                "url": image.image.to_data_uri(),
                "detail": provider_detail(ScreenFidelity::High)
            }
        }));
    }

    // What the inspector shows: which images went, and how big they were in
    // total. One screen record, because that is what the provenance holds.
    let displays = images
        .iter()
        .map(|image| image.label)
        .collect::<Vec<_>>()
        .join(" + ");
    let width = images
        .iter()
        .map(|image| image.image.info.width)
        .max()
        .unwrap_or(0);
    let height = images
        .iter()
        .map(|image| image.image.info.height)
        .max()
        .unwrap_or(0);
    let bytes = images.iter().map(|image| image.image.info.bytes).sum();
    let provenance =
        crate::privacy::Provenance::default().with_image(&displays, width, height, bytes);

    let mut request = crate::llm::ChatRequest::new(
        ModelRole::Vision,
        vec![crate::llm::ChatMessage::system(SHARED_IMAGES_SYSTEM_PROMPT)],
    )
    .with_schema(schema())
    .with_temperature(0.0)
    // More room than one screen gets: two screens of code is twice the
    // transcription.
    .with_max_output_tokens(1_200 + 600 * images.len().saturating_sub(1).min(3) as u32)
    .with_provenance(match compliance {
        Some(compliance) => provenance.with_compliance(compliance),
        None => provenance,
    });
    request.multimodal_user_content = Some(serde_json::Value::Array(parts));
    request
}

/// Read several labelled images in one request.
pub async fn analyse_shared_images(
    client: &LlmClient,
    config: &AppConfig,
    secrets: &SecretStore,
    images: &[LabelledImage<'_>],
    instruction: &str,
    compliance: Option<crate::privacy::ComplianceProvenance>,
) -> Result<ChatOutcome<ScreenAnalysis>> {
    if images.is_empty() {
        return Err(AppError::validation("there is no image to read"));
    }
    let request = shared_images_request(images, instruction, compliance);
    client
        .complete::<ScreenAnalysis>(config, secrets, &request)
        .await
}

const fn provider_detail(fidelity: ScreenFidelity) -> &'static str {
    match fidelity {
        ScreenFidelity::High => "high",
        // `none` is not used by a valid screen analysis. Mapping it to the
        // cheapest documented shape is safer than allowing an implicit `auto`
        // if a future caller reaches this low-level builder directly.
        ScreenFidelity::None | ScreenFidelity::Low => "low",
    }
}

/// Reject an analysis that cannot be acted on.
pub fn require_legible(analysis: ScreenAnalysis) -> Result<ScreenAnalysis> {
    if analysis.is_legible() {
        return Ok(analysis);
    }
    Err(AppError::validation(
        "the screen could not be read clearly; move the window or zoom in and capture again",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vision::capture::ScreenshotInfo;
    use serde_json::Value;

    fn analysis() -> ScreenAnalysis {
        ScreenAnalysis {
            screen_type: "code editor".into(),
            language: Some("Rust".into()),
            task: Some("Explain why this is unsafe".into()),
            problem: Some("A raw pointer is dereferenced after the owner is dropped".into()),
            relevant_code: Some("let p = &raw const x;\ndrop(x);\nunsafe { *p }".into()),
            requires_code_solution: false,
            confidence: 0.9,
        }
    }

    fn screenshot() -> Screenshot {
        Screenshot {
            info: ScreenshotInfo {
                display: "test".into(),
                source_width: 1_920,
                source_height: 1_080,
                width: 1_280,
                height: 720,
                bytes: 3,
                capture_ms: 10,
                encode_ms: 5,
            },
            jpeg: vec![0xff, 0xd8, 0xff],
        }
    }

    #[test]
    fn the_schema_requires_every_field() {
        let schema = schema();
        let required = schema.schema["required"]
            .as_array()
            .expect("required")
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();

        for field in [
            "screen_type",
            "language",
            "task",
            "problem",
            "relevant_code",
            "requires_code_solution",
            "confidence",
        ] {
            assert!(required.contains(&field), "{field} must be required");
        }
        assert_eq!(schema.schema["additionalProperties"], false);
    }

    #[test]
    fn optional_readings_are_nullable_rather_than_absent() {
        // Strict structured output has no notion of an omitted property.
        let schema = schema();
        for field in ["language", "task", "problem", "relevant_code"] {
            let kinds = schema.schema["properties"][field]["type"]
                .as_array()
                .unwrap_or_else(|| panic!("{field} should be nullable"));
            assert!(kinds.iter().any(|kind| kind == "null"), "{field}");
        }
    }

    #[test]
    fn the_description_carries_the_code_so_an_answer_can_be_written_against_it() {
        let description = analysis().describe();

        assert!(description.contains("code editor"));
        assert!(description.contains("Rust"));
        assert!(description.contains("Code on screen:"));
        assert!(description.contains("unsafe { *p }"));
    }

    #[test]
    fn a_screen_with_no_code_describes_itself_without_an_empty_code_section() {
        let mut analysis = analysis();
        analysis.relevant_code = None;
        analysis.language = None;

        let description = analysis.describe();
        assert!(!description.contains("Code on screen:"));
        assert!(description.starts_with("Screen: code editor"));
    }

    #[test]
    fn an_unreadable_screen_is_rejected_rather_than_guessed_at() {
        // Answering from a guess about blurry text is worse than saying so.
        let mut analysis = analysis();
        analysis.confidence = 0.1;

        assert!(!analysis.is_legible());
        let error = require_legible(analysis).expect_err("rejected");
        assert!(error.to_string().contains("could not be read"));
    }

    #[test]
    fn a_readable_screen_passes_through_unchanged() {
        assert_eq!(require_legible(analysis()).expect("legible"), analysis());
    }

    #[test]
    fn the_request_carries_the_image_and_the_question() {
        let request = analysis_request(&screenshot(), Some("Why is this unsafe?"));
        let content = request
            .multimodal_user_content
            .as_ref()
            .expect("multimodal content");

        let parts = content.as_array().expect("array");
        assert_eq!(parts.len(), 2);
        assert!(parts[0]["text"]
            .as_str()
            .unwrap()
            .contains("Why is this unsafe?"));
        assert!(parts[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/jpeg;base64,"));
    }

    #[test]
    fn a_capture_with_no_question_still_asks_for_a_description() {
        let request = analysis_request(&screenshot(), None);
        let content = request.multimodal_user_content.expect("content");
        assert!(content[0]["text"]
            .as_str()
            .unwrap()
            .contains("Describe what is on this screen"));
    }

    #[test]
    fn the_request_uses_the_vision_role_at_zero_temperature() {
        // Reading a screen is transcription, not creativity.
        let request = analysis_request(&screenshot(), None);
        assert_eq!(request.role, ModelRole::Vision);
        assert_eq!(request.temperature, Some(0.0));
    }

    #[test]
    fn every_screen_goes_in_one_request_each_under_its_label() {
        let first = screenshot();
        let second = screenshot();
        let request = shared_images_request(
            &[
                LabelledImage {
                    label: "screen 01",
                    detail: "DISPLAY1 1920x1080, left, primary",
                    image: &first,
                },
                LabelledImage {
                    label: "screen 02",
                    detail: "DISPLAY2 2560x1440, right",
                    image: &second,
                },
            ],
            "Read both screens.",
            None,
        );

        let content = request.multimodal_user_content.as_ref().expect("content");
        let parts = content.as_array().expect("parts");
        assert_eq!(
            parts.len(),
            5,
            "instruction, then caption + image per screen"
        );
        assert_eq!(parts[0]["text"], "Read both screens.");
        assert_eq!(
            parts[1]["text"],
            "screen 01 (DISPLAY1 1920x1080, left, primary):"
        );
        assert_eq!(parts[2]["type"], "image_url");
        assert_eq!(parts[2]["image_url"]["detail"], "high");
        assert_eq!(parts[3]["text"], "screen 02 (DISPLAY2 2560x1440, right):");
        assert_eq!(parts[4]["type"], "image_url");
        assert_eq!(request.role, ModelRole::Vision);
        assert_eq!(
            request.max_output_tokens,
            Some(1_800),
            "room for a second screen"
        );
        assert!(
            request.schema.is_some(),
            "the same structured reading comes back"
        );
    }

    #[test]
    fn image_detail_is_explicit_and_fidelity_aware() {
        let low = analysis_request_with_fidelity(&screenshot(), None, ScreenFidelity::Low);
        let high = analysis_request_with_fidelity(&screenshot(), None, ScreenFidelity::High);

        assert_eq!(
            low.multimodal_user_content.as_ref().unwrap()[1]["image_url"]["detail"],
            "low"
        );
        assert_eq!(
            high.multimodal_user_content.as_ref().unwrap()[1]["image_url"]["detail"],
            "high"
        );
        assert_ne!(
            low.multimodal_user_content.unwrap()[1]["image_url"]["detail"],
            "auto"
        );
    }

    #[test]
    fn the_prompt_forbids_tidying_the_code_being_asked_about() {
        // A bug "fixed" while reading is the bug the interviewer asked about.
        assert!(SYSTEM_PROMPT.contains("Do not tidy it, complete it, or correct"));
        assert!(SYSTEM_PROMPT.contains("rather than guessing"));
    }

    #[test]
    fn a_reply_missing_a_field_is_rejected_rather_than_defaulted() {
        let partial = r#"{
            "screen_type": "terminal",
            "language": null,
            "task": null,
            "problem": null,
            "relevant_code": null,
            "confidence": 0.8
        }"#;
        assert!(serde_json::from_str::<ScreenAnalysis>(partial).is_err());
    }
}
