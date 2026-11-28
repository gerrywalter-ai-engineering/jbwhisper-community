//! Real-inference acceptance for the coding path.
//!
//! ```text
//! cargo test --test acceptance_coding -- --ignored --nocapture --test-threads 2
//! ```
//!
//! Real unseen task → real code answer.
//!
//! "Unseen" is doing work in that sentence. The problems below are written for
//! this file and phrased so that a memorised solution to the nearest well-known
//! variant is wrong: the boundaries are unusual on purpose. A model that pattern
//! matches to the textbook version fails these.
//!
//! What is checked is what a reviewer notices first — is the code there at all,
//! does it handle the boundary the problem made awkward, and did it stub out the
//! interesting part — rather than style. The prompt's own rules (spoken
//! explanation first, no clarifying questions, no TODO where the assessed part
//! goes) are checked because those are what make the answer usable in a live
//! interview.

mod support;

use sb_interviewer_lib::answer::coding_request;
use sb_interviewer_lib::context::ContextBuilder;
use sb_interviewer_lib::llm::LlmClient;
use sb_interviewer_lib::retrieval::AnswerMode;

/// Ask for code, through the request the application ships.
async fn code_for(problem: &str) -> Option<String> {
    let secrets = support::secrets()?;
    let package = ContextBuilder::new(problem, AnswerMode::Coding, 4_000).build();

    let outcome = LlmClient::new()
        .complete_message(&support::config(), &secrets, &coding_request(&package))
        .await
        .expect("a model answered");

    let text = outcome
        .value
        .get("content")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();

    println!("--- {} ---\n{text}\n", outcome.model);
    Some(text)
}

/// The fenced code in a reply, lowercased for matching.
fn code_block(reply: &str) -> String {
    let mut inside = false;
    let mut code = String::new();

    for line in reply.lines() {
        if line.trim_start().starts_with("```") {
            inside = !inside;
            continue;
        }
        if inside {
            code.push_str(line);
            code.push('\n');
        }
    }

    code.to_lowercase()
}

#[tokio::test]
#[ignore = "real inference"]
async fn an_unseen_problem_gets_working_code_with_the_awkward_boundary_handled() {
    // Deliberately not the textbook sliding window: the window is defined over
    // *timestamps that may arrive out of order*, which the memorised solution
    // does not handle.
    let problem = "In Rust, implement `struct LateWindow` with \
        `fn record(&mut self, at_ms: u64, value: i64)` and \
        `fn sum_last(&self, now_ms: u64, window_ms: u64) -> i64`. Events may \
        arrive out of order and up to five seconds late, and `sum_last` must \
        include any event whose timestamp falls inside the window regardless of \
        when it was recorded. Events older than sixty seconds may be dropped.";

    let Some(reply) = code_for(problem).await else {
        support::skip("no provider credential configured");
        return;
    };

    let code = code_block(&reply);
    assert!(
        !code.trim().is_empty(),
        "no code block in the reply:\n{reply}"
    );
    assert!(
        code.contains("fn record") && code.contains("fn sum_last"),
        "the requested functions are not both there:\n{code}"
    );
    assert!(
        code.contains("struct latewindow") || code.contains("impl latewindow"),
        "the requested type is not there:\n{code}"
    );

    // Out-of-order arrival is the whole problem. Something must either sort,
    // scan all retained events, or key by timestamp — a solution that only
    // looks at the tail has missed the point.
    assert!(
        code.contains("sort")
            || code.contains("btreemap")
            || code.contains("iter()")
            || code.contains("retain")
            || code.contains("filter"),
        "nothing in the code copes with events arriving out of order:\n{code}"
    );
}

#[tokio::test]
#[ignore = "real inference"]
async fn the_interesting_part_is_not_stubbed_out() {
    // That is the part being assessed, and a TODO there is worse than nothing:
    // it looks finished at a glance.
    let problem = "In Python, write `def merge_ranges(ranges)` that merges \
        overlapping closed integer ranges given as (start, end) tuples, where \
        the input may contain inverted tuples (end < start) that should be \
        normalised rather than discarded, and must return the result sorted by \
        start.";

    let Some(reply) = code_for(problem).await else {
        support::skip("no provider credential configured");
        return;
    };

    let code = code_block(&reply);
    assert!(!code.trim().is_empty(), "no code block in the reply");

    for stub in ["todo", "your code here", "implement this", "pass  #", "..."] {
        assert!(
            !code.contains(stub),
            "the assessed part was stubbed out (`{stub}`):\n{code}"
        );
    }

    // The inverted-tuple rule is the unusual boundary; a memorised merge does
    // not handle it.
    assert!(
        code.contains("min(") || code.contains("max(") || code.contains("sorted("),
        "nothing normalises the inverted tuples:\n{code}"
    );
}

#[tokio::test]
#[ignore = "real inference"]
async fn the_reply_says_something_out_loud_before_the_code() {
    // Somebody has to speak while the code appears on screen.
    let problem = "In TypeScript, write a function `debounceAsync` that wraps an \
        async function so that only the last call within a delay actually runs, \
        and every caller made during that delay receives the result of that one \
        run.";

    let Some(reply) = code_for(problem).await else {
        support::skip("no provider credential configured");
        return;
    };

    let before_code = reply
        .split("```")
        .next()
        .unwrap_or_default()
        .trim()
        .to_owned();

    println!("spoken preamble: {before_code}");
    assert!(
        before_code.split_whitespace().count() >= 5,
        "there is nothing to say while the code appears:\n{reply}"
    );
    assert!(
        before_code.split_whitespace().count() <= 90,
        "the spoken part is a monologue, not an opening:\n{before_code}"
    );
}

#[tokio::test]
#[ignore = "real inference"]
async fn an_ambiguous_problem_is_answered_under_a_stated_assumption() {
    // Nobody in a live interview can wait for a clarifying question.
    let problem = "Write a function that returns the 'top' items from a stream.";

    let Some(reply) = code_for(problem).await else {
        support::skip("no provider credential configured");
        return;
    };

    assert!(
        reply.contains("```"),
        "the model asked instead of answering:\n{reply}"
    );

    let lowered = reply.to_lowercase();
    let states_an_assumption = [
        "assum",
        "i'll take",
        "i will take",
        "interpreting",
        "taking 'top'",
        "treating",
        "i'll define",
    ];
    assert!(
        states_an_assumption
            .iter()
            .any(|phrase| lowered.contains(phrase)),
        "the problem is ambiguous and the answer neither said which reading it \
         took nor asked:\n{reply}"
    );
}
