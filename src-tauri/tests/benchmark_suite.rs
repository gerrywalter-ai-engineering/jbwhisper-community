//! Phase 24: the performance benchmark suite.
//!
//! ```text
//! cargo test --test benchmark_suite -- --ignored --nocapture --test-threads 1
//! ```
//!
//! Measures the stages that involve a real model, over enough runs for the
//! percentiles to mean something, and writes a report to the benchmarks
//! directory.
//!
//! What is *not* here: the stages that only happen inside the running
//! application — audio to partial, and the answer's first token. Those are
//! recorded live by the app itself, because measuring them from a harness would
//! mean measuring the harness. Run the app, do an interview, then call
//! `save_benchmark_report`.
//!
//! Nothing fails on a missed target. A number that is missed is information
//! about this machine, this model and this network; turning it red would mean
//! the suite goes red when somebody's wifi is slow, which teaches nobody
//! anything. What *does* fail is a stage that produced no measurement at all —
//! that means the thing being timed did not run.

mod support;

use std::path::PathBuf;

use sb_interviewer_lib::benchmark::{self, Benchmarks, Stage};
use sb_interviewer_lib::conversation::{state_request, InterviewState};
use sb_interviewer_lib::llm::LlmClient;
use sb_interviewer_lib::retrieval::{retrieval_loop, RetrievalResult};

/// Runs per stage.
///
/// Below twenty, a p95 is just the slowest sample. Twenty real model calls per
/// stage is a few minutes and a few cents, which is the right trade for a
/// number somebody is going to quote.
const RUNS: usize = 20;

/// Transcripts to read, cycled so the model is not answering the same thing
/// twenty times and getting cached.
const TRANSCRIPTS: &[&str] = &[
    "[interviewer] So walk me through how you brought the tail latency down.",
    "[interviewer] What was the hardest part of the payments migration?",
    "[interviewer] How would you design a rate limiter for a multi-tenant API?",
    "[interviewer] Tell me about a time a deploy went badly.",
    "[interviewer] What's your notice period?",
];

/// Questions to retrieve for, likewise.
const QUESTIONS: &[&str] = &[
    "What was the tail latency before and after the allocator change?",
    "What caused the p99 gap in the inference runtime?",
    "What was the hard part of moving settlement to an event stream?",
    "How long is the notice period?",
];

const NOTES: &[(&str, &str)] = &[
    (
        "Work/InferenceRuntime.md",
        "# Inference runtime\n\n## Tail latency\n\nThe p99 was 410ms against a \
         p50 of 38ms. The gap was allocator pressure in the tokeniser. A pooled \
         slab allocator plus moving the tokeniser off the request thread brought \
         p99 to 74ms.\n",
    ),
    (
        "Work/PaymentsMigration.md",
        "# Payments\n\nSettlement moved from a nightly batch to an event stream. \
         The hard part was idempotency: the batch could be re-run safely and the \
         stream could not, so every consumer needed a dedupe key derived from \
         the transaction.\n",
    ),
    (
        "Personal/Logistics.md",
        "# Logistics\n\nThree month notice period. Hybrid, two days on site.\n",
    ),
];

fn state_for(question: &str) -> InterviewState {
    use sb_interviewer_lib::conversation::{Complexity, Intent, QuestionStatus};

    InterviewState {
        intent: Intent::Question,
        question_status: QuestionStatus::Complete,
        is_new_question: true,
        // One ask, matching the head: a turn that asked one thing
        // renders exactly as it did before multi-ask turns existed.
        questions: vec![sb_interviewer_lib::conversation::AskedQuestion {
            question: question.to_owned(),
            answer_goal: "Answer the question.".to_owned(),
            asked_by: None,
        }],
        active_question: Some(question.to_owned()),
        answer_goal: Some("Answer the question.".into()),
        constraints: Vec::new(),
        topics: Vec::new(),
        needs_rag: true,
        needs_personal_context: true,
        needs_session_memory: false,
        needs_screen: false,
        screen_fidelity: sb_interviewer_lib::conversation::ScreenFidelity::None,
        complexity: Complexity::Medium,
        confidence: 0.9,
        specialist_hints: Vec::new(),
        interviewer_count: 1,
        current_speaker: None,
    }
}

/// Where reports go when the suite runs outside the app.
fn benchmarks_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("benchmarks")
}

#[tokio::test]
#[ignore = "real inference"]
async fn measure_the_stages_that_involve_a_model() {
    let Some(secrets) = support::secrets() else {
        support::skip("no provider credential configured");
        return;
    };
    let Some(vault) = support::Vault::with_notes(NOTES).await else {
        return;
    };

    let benchmarks = Benchmarks::new();
    let client = LlmClient::new();
    let config = support::config();

    // transcript → question detection
    for run in 0..RUNS {
        let transcript = TRANSCRIPTS[run % TRANSCRIPTS.len()];
        let timing = benchmarks.start(Stage::TranscriptToQuestion);

        match client
            .complete::<InterviewState>(&config, &secrets, &state_request(transcript))
            .await
        {
            Ok(_) => {
                timing.finish();
            }
            Err(error) => {
                // A failed call is a reliability number, not a latency one.
                // Dropping it keeps a timeout out of the p95.
                eprintln!("run {run}: conversation reading failed: {error}");
            }
        }
    }

    // question → first retrieval result, and retrieval → evidence decision.
    //
    // Loops until enough samples are collected rather than a fixed number of
    // times: some questions are planned as needing no notes, and those runs
    // measure nothing. Counting them would leave the percentiles built on
    // fewer samples than they claim.
    let mut run = 0;
    while benchmarks.samples(Stage::QuestionToRetrieval) < RUNS && run < RUNS * 3 {
        let question = QUESTIONS[run % QUESTIONS.len()];
        run += 1;

        let result: RetrievalResult = match retrieval_loop::run(
            &client,
            &vault.index,
            &vault.config,
            &secrets,
            &state_for(question),
            &format!("[interviewer] {question}"),
            Vec::new(),
        )
        .await
        {
            Ok(result) => result,
            Err(error) => {
                eprintln!("run {run}: retrieval failed: {error}");
                continue;
            }
        };

        if !result.plan.needs_rag {
            // The planner decided the notes were not needed, so nothing was
            // searched and there is no search latency to record.
            continue;
        }

        benchmarks.record(Stage::QuestionToRetrieval, result.first_candidates_ms);
        benchmarks.record(
            Stage::RetrievalToEvidence,
            result.elapsed_ms.saturating_sub(result.first_candidates_ms),
        );
    }

    let report = benchmarks.report("benchmark_suite");
    println!("\n{}", report.render());

    let path = benchmark::save(&benchmarks_dir(), &report).expect("report written");
    println!("written to {}", path.display());

    // A stage with no samples means the thing being timed never ran, which is
    // a real failure. A stage that is merely slow is not.
    for stage in [
        Stage::TranscriptToQuestion,
        Stage::QuestionToRetrieval,
        Stage::RetrievalToEvidence,
    ] {
        assert!(
            report.stages.iter().any(|summary| summary.stage == stage),
            "{stage} produced no measurement at all — it did not run"
        );
    }

    for summary in &report.stages {
        assert!(
            summary.trustworthy,
            "{} has only {} samples; the percentiles do not mean much",
            summary.stage, summary.samples
        );
    }

    // Reported rather than asserted, on purpose.
    for missed in report.misses() {
        println!(
            "OVER TARGET: {} p95 {}ms against a target of {}ms",
            missed.stage.describe(),
            missed.p95_ms,
            missed.target_p95_ms
        );
    }
}

/// The attached display with the most pixels.
///
/// The worst case, and the one the target has to hold for: capture cost scales
/// with the source, so measuring only the primary would pass on a laptop screen
/// and mislead somebody plugged into a 4K panel.
fn largest_display() -> Option<String> {
    let names = sb_interviewer_lib::vision::displays().ok()?;

    // One capture each to find out how big they are. Costly, but this runs once
    // and picking the wrong screen would make the whole measurement misleading.
    let mut largest: Option<(u64, String)> = None;
    for name in names {
        let Ok(shot) = sb_interviewer_lib::vision::capture(Some(&name)) else {
            continue;
        };
        let pixels = u64::from(shot.info.source_width) * u64::from(shot.info.source_height);
        println!(
            "display {name}: {}x{}",
            shot.info.source_width, shot.info.source_height
        );

        if largest.as_ref().is_none_or(|(best, _)| pixels > *best) {
            largest = Some((pixels, name));
        }
    }

    largest.map(|(_, name)| name)
}

#[tokio::test]
#[ignore = "real inference"]
async fn measure_screen_capture() {
    // Local work, and the one stage where a missed target really is a defect in
    // our own code rather than a slow network.
    let benchmarks = Benchmarks::new();
    let display = largest_display();
    println!("measuring {}", display.as_deref().unwrap_or("the primary"));

    for run in 0..RUNS {
        let timing = benchmarks.start(Stage::HotkeyToScreenshot);
        let wanted = display.clone();
        match tokio::task::spawn_blocking(move || {
            sb_interviewer_lib::vision::capture(wanted.as_deref())
        })
        .await
        {
            Ok(Ok(shot)) => {
                let total = timing.finish();
                if run == 0 {
                    // Attribution, so a slow number says which half is slow:
                    // grabbing the pixels, or shrinking and encoding them.
                    println!(
                        "{}x{} → {}x{}: grab {}ms, shrink+encode {}ms, total {}ms",
                        shot.info.source_width,
                        shot.info.source_height,
                        shot.info.width,
                        shot.info.height,
                        shot.info.capture_ms,
                        shot.info.encode_ms,
                        total
                    );
                }
            }
            Ok(Err(error)) => {
                support::skip(&format!("no screen to capture: {error}"));
                return;
            }
            Err(error) => {
                eprintln!("run {run}: capture task failed: {error}");
            }
        }
    }

    let report = benchmarks.report("screen_capture");
    println!("\n{}", report.render());
    benchmark::save(&benchmarks_dir(), &report).expect("report written");

    let summary = report
        .stages
        .iter()
        .find(|summary| summary.stage == Stage::HotkeyToScreenshot)
        .expect("screen capture was measured");

    assert!(summary.trustworthy, "not enough captures to mean anything");
    assert!(
        summary.p95_ms < 5_000,
        "a screen capture taking {}ms at p95 is broken, not slow",
        summary.p95_ms
    );
}
