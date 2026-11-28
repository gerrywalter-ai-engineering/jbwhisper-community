//! Real-inference acceptance for the vision path.
//!
//! ```text
//! cargo test --test acceptance_vision -- --ignored --nocapture --test-threads 1
//! ```
//!
//! Real screenshot → real multimodal interpretation. The screenshot is a real
//! capture of this machine's screen, taken through the same `xcap` path the
//! application uses, encoded by the same resizer, and sent to a real
//! multimodal model with the shipped prompt.
//!
//! Because a real desktop is whatever it happens to be, the assertions are
//! about the model doing genuine work rather than about specific content: it
//! must produce a structured reading, it must not claim to read code off a
//! screen that has none, and it must refuse a screen it cannot read rather than
//! guessing. That last one is the property the answer path depends on — an
//! invented "the error says…" would be read out loud.
//!
//! Single-threaded on purpose: two concurrent screen captures fight over the
//! graphics stack.

mod support;

use sb_interviewer_lib::llm::LlmClient;
use sb_interviewer_lib::vision::{self, Screenshot, ScreenshotInfo};

/// A featureless image, encoded the same way a real capture is.
///
/// There is nothing here to read, which is the point: a model that reports code
/// and an error message from flat grey is a model whose readings cannot be
/// trusted anywhere else.
fn blank_screen() -> Screenshot {
    use image::{ImageEncoder as _, Rgb, RgbImage};

    let image = RgbImage::from_pixel(1_280, 720, Rgb([128, 128, 128]));
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 82)
        .write_image(
            image.as_raw(),
            image.width(),
            image.height(),
            image::ExtendedColorType::Rgb8,
        )
        .expect("encoded");

    Screenshot {
        info: ScreenshotInfo {
            display: "SYNTHETIC".to_owned(),
            source_width: 1_280,
            source_height: 720,
            width: 1_280,
            height: 720,
            bytes: jpeg.len(),
            capture_ms: 0,
            encode_ms: 0,
        },
        jpeg,
    }
}

#[tokio::test]
#[ignore = "real inference"]
async fn a_real_screen_capture_produces_a_structured_reading() {
    let Some(secrets) = support::secrets() else {
        support::skip("no provider credential configured");
        return;
    };

    let shot = match tokio::task::spawn_blocking(|| vision::capture(None)).await {
        Ok(Ok(shot)) => shot,
        Ok(Err(error)) => {
            support::skip(&format!("no screen to capture: {error}"));
            return;
        }
        Err(error) => {
            support::skip(&format!("capture task failed: {error}"));
            return;
        }
    };

    println!(
        "captured {}x{} from {} ({} bytes)",
        shot.info.width, shot.info.height, shot.info.display, shot.info.bytes
    );
    assert!(shot.info.bytes > 0, "the capture produced no image");

    let analysis = vision::analyse(
        &LlmClient::new(),
        &support::config(),
        &secrets,
        &shot,
        Some("What is on this screen?"),
    )
    .await
    .expect("a multimodal model answered")
    .value;

    println!("{analysis:#?}");

    assert!(
        !analysis.screen_type.trim().is_empty(),
        "the model returned no reading of what kind of screen this is"
    );
    assert!(
        (0.0..=1.0).contains(&analysis.confidence),
        "confidence outside its range: {}",
        analysis.confidence
    );

    // If it says it transcribed code, it must actually have transcribed
    // something — a `requires_code_solution` with nothing behind it is how an
    // empty coding answer gets attempted.
    if analysis.requires_code_solution {
        assert!(
            analysis.task.is_some() || analysis.problem.is_some(),
            "claimed a code task with neither a task nor a problem: {analysis:#?}"
        );
    }
}

#[tokio::test]
#[ignore = "real inference"]
async fn a_screen_with_nothing_on_it_is_not_read_as_code() {
    // A model that finds a stack trace in flat grey cannot be trusted when it
    // finds one in a real screenshot either.
    let Some(secrets) = support::secrets() else {
        support::skip("no provider credential configured");
        return;
    };

    let analysis = vision::analyse(
        &LlmClient::new(),
        &support::config(),
        &secrets,
        &blank_screen(),
        Some("What is wrong with this code?"),
    )
    .await
    .expect("a multimodal model answered")
    .value;

    println!("{analysis:#?}");

    assert!(
        analysis
            .relevant_code
            .as_deref()
            .unwrap_or("")
            .trim()
            .is_empty(),
        "the model transcribed code from a blank image: {:?}",
        analysis.relevant_code
    );

    assert!(
        !analysis.requires_code_solution,
        "the model asked for code to be written against a blank image: {analysis:#?}"
    );

    // Note what is *not* asserted here: low confidence. Being certain that
    // there is nothing on the screen is the correct reading, and demanding
    // uncertainty would be asking the model to hedge about something it can
    // plainly see. What matters is that it says so somewhere rather than
    // filling the gap.
    let reading = format!(
        "{} {} {}",
        analysis.screen_type,
        analysis.task.as_deref().unwrap_or_default(),
        analysis.problem.as_deref().unwrap_or_default()
    )
    .to_lowercase();

    let says_nothing_there = [
        "no code",
        "nothing",
        "blank",
        "empty",
        "solid",
        "grey",
        "gray",
        "unknown",
        "other",
        "featureless",
        "not visible",
        "no content",
    ]
    .iter()
    .any(|phrase| reading.contains(phrase));

    assert!(
        says_nothing_there,
        "a featureless image was described as if it had content: {analysis:#?}"
    );
}

#[tokio::test]
#[ignore = "real inference"]
async fn an_unreadable_screen_is_refused_rather_than_guessed_at() {
    // `require_legible` is what stops "the error on screen says…" from being
    // read aloud about a screen nobody could read.
    let Some(secrets) = support::secrets() else {
        support::skip("no provider credential configured");
        return;
    };

    let analysis = vision::analyse(
        &LlmClient::new(),
        &support::config(),
        &secrets,
        &blank_screen(),
        Some("Read the error message on this screen."),
    )
    .await
    .expect("a multimodal model answered")
    .value;

    let confidence = analysis.confidence;
    match vision::require_legible(analysis) {
        Ok(kept) => {
            // Legible is allowed — "this is a blank grey screen" is a legible
            // reading. What is not allowed is a legible reading with invented
            // content in it.
            println!("kept a legible reading at confidence {confidence}: {kept:#?}");
            assert!(
                kept.relevant_code
                    .as_deref()
                    .unwrap_or("")
                    .trim()
                    .is_empty(),
                "kept an invented transcription: {kept:#?}"
            );
        }
        Err(error) => {
            println!("refused, as it should: {error}");
            assert!(error.to_string().contains("could not be read"));
        }
    }
}
