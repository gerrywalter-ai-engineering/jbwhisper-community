//! The coding path.
//!
//! A coding answer is judged differently from a spoken one. Nobody is grading
//! the prose; they are reading the code, and they will notice the unwrapped
//! error, the off-by-one, and the mutex held across an await.
//!
//! So the coding instruction is longer and more specific than the general one.
//! It is not "write good code" — that produces the same average code it always
//! does — but the particular things a senior reviewer looks for first.

use crate::config::ModelRole;
use crate::context::ContextPackage;
use crate::llm::{ChatMessage, ChatRequest};

/// What a coding answer has to satisfy.
///
/// Ordered by how quickly a reviewer notices the absence: a wrong answer is
/// caught immediately, a swallowed error on the second read, and a naming
/// inconsistency only if they are being unkind.
pub const CODING_PROMPT: &str = "\
You are writing code during a live technical interview. It will be read by \
someone who writes this language every day.

Answer in this order:
1. One or two sentences, spoken, saying what the approach is. Not a preamble — \
the actual idea.
2. The code.
3. One line on complexity or the trade-off you made, only if it is worth saying \
aloud.

The code must be:
- Correct for the stated problem, including the boundaries: empty input, a single \
element, the maximum, duplicates, and whatever this specific problem makes \
awkward.
- Idiomatic for the language asked for. Use its standard library rather than \
reimplementing what it already has.
- Explicit about failure. Handle the errors that can actually happen; do not \
swallow them, and do not litter the happy path with handling that cannot.
- Concurrency-aware where it matters: no lock held across an await point, no \
shared mutable state without a reason, no assumption that two things happen in \
order because they were written in order.
- Named so it reads without comments. Comment the decisions a reader would \
question, not the mechanics they can see.

Do not write a test suite unless asked. Do not stub out functions you were asked \
to write. Do not leave a TODO where the interesting part goes — that is the part \
being assessed.

If the problem is ambiguous in a way that changes the answer, state the \
assumption in one clause and then write the code. Do not ask a clarifying \
question: nobody can wait for one.";

/// The staff-engineer structure, added when *Coding + tests* is on. The rules
/// of [`CODING_PROMPT`] stay; this adds the sections a reviewer asks for next.
pub const STAFF_CODING_INSTRUCTION: &str = "\
CODING ANSWER STRUCTURE (Coding + tests is on). Write these sections in order, \
each short, headed by its name on its own line:
Approach — one or two spoken sentences: the actual idea.
Assumptions — only those that change the answer, one line each; omit the \
section if there are none.
Code — complete, compilable, idiomatic, in the language the question, the \
screen or this session last used; standard library first; explicit error \
handling; concurrency-aware. One fenced block with the language named.
Complexity & trade-offs — time and space, and the alternative you did not choose.
Tests — three to six edge cases as one fenced test function (or a compact table).
Production notes — only for design-flavoured tasks: interfaces, failure modes, \
observability, scaling.
When the screen shows code that is partly written, continue or fix that code \
rather than rewriting it; if 30 lines or fewer change, show them as a unified \
diff in a ```diff block.";

/// The spoken shape of an architecture answer (spec F3): each section at most
/// two sentences, so it can be read aloud.
pub const ARCHITECTURE_SHAPE_INSTRUCTION: &str = "\
ARCHITECTURE ANSWER SHAPE. In this order, at most two sentences each, spoken: \
requirements and scale assumptions; the high-level components; the data flow; \
storage and consistency; scaling and failure; the trade-offs. No headings, no \
bullet points. A diagram is drawn separately; do not draw one in text.";

/// Code blocks in a finished answer, as code cards (spec F3).
///
/// Diagrams are not code: a `mermaid` block is left to the diagram path. A
/// block cut off by the end of the answer is kept, marked, because an
/// unfinished function is still what was written in this interview.
pub fn parse_artifacts(version: u64, text: &str) -> Vec<crate::session::workspace::CodeArtifact> {
    let approach = text
        .lines()
        .map(str::trim)
        .find(|line| {
            !line.is_empty() && !line.starts_with("```") && !line.eq_ignore_ascii_case("approach")
        })
        .map(|line| {
            line.trim_start_matches("Approach")
                .trim_start_matches([' ', ':', '—', '-'])
                .to_owned()
        })
        .unwrap_or_default();
    let mut artifacts = Vec::new();
    let mut lines = text.lines().peekable();
    let mut heading = String::new();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("```") else {
            if !trimmed.is_empty() {
                trimmed.trim_end_matches(':').clone_into(&mut heading);
            }
            continue;
        };
        let language = rest.trim().to_lowercase();
        let mut code = Vec::new();
        let mut closed = false;
        for inner in lines.by_ref() {
            if inner.trim_start().starts_with("```") {
                closed = true;
                break;
            }
            code.push(inner);
        }
        if language == "mermaid" || code.iter().all(|line| line.trim().is_empty()) {
            continue;
        }
        let title = if heading.chars().count() <= 60 {
            heading.clone()
        } else {
            String::new()
        };
        artifacts.push(crate::session::workspace::CodeArtifact {
            id: format!("{version}-{}", artifacts.len()),
            language: if language.is_empty() {
                "text".to_owned()
            } else {
                language
            },
            title,
            code: code.join("\n"),
            notes: if closed {
                approach.clone()
            } else {
                format!("{approach} (cut off before the end)")
                    .trim()
                    .to_owned()
            },
        });
    }
    artifacts
}

/// Build the request for a coding answer.
///
/// Uses the coding role, which the configuration can point at a stronger model
/// than the conversational one — writing code and talking about it are
/// different jobs.
pub fn coding_request(package: &ContextPackage) -> ChatRequest {
    ChatRequest::new(
        ModelRole::Coding,
        vec![
            ChatMessage::system(CODING_PROMPT),
            ChatMessage::user(package.render()),
        ],
    )
    // Slightly above zero: at exactly zero, models get stuck in a groove on
    // problems that want a different shape of solution.
    .with_temperature(0.2)
    .with_max_output_tokens(2_000)
    .with_provenance(package.provenance())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::ContextBuilder;
    use crate::retrieval::AnswerMode;

    fn package() -> ContextPackage {
        ContextBuilder::new(
            "Implement a rate limiter allowing twenty requests a second per user.",
            AnswerMode::Coding,
            2_000,
        )
        .build()
    }

    #[test]
    fn the_prompt_asks_for_the_spoken_explanation_first() {
        // Someone has to say something while the code appears.
        assert!(CODING_PROMPT.contains("One or two sentences, spoken"));
        assert!(CODING_PROMPT.contains("2. The code."));
    }

    #[test]
    fn the_prompt_names_the_boundaries_rather_than_saying_handle_edge_cases() {
        // "Handle edge cases" produces nothing; naming them produces code.
        assert!(CODING_PROMPT.contains("empty input"));
        assert!(
            CODING_PROMPT.contains("single \\\nelement")
                || CODING_PROMPT.contains("single element")
        );
        assert!(CODING_PROMPT.contains("duplicates"));
    }

    #[test]
    fn the_prompt_is_specific_about_concurrency() {
        assert!(CODING_PROMPT.contains("no lock held across an await"));
    }

    #[test]
    fn the_prompt_forbids_stubbing_out_the_part_being_assessed() {
        assert!(CODING_PROMPT.contains("Do not stub out"));
        assert!(CODING_PROMPT.contains("Do not leave a TODO"));
    }

    #[test]
    fn the_prompt_forbids_asking_a_clarifying_question() {
        // Nobody in a live interview can wait for one.
        assert!(CODING_PROMPT.contains("Do not ask a clarifying"));
        assert!(
            CODING_PROMPT.contains("state the \\\nassumption")
                || CODING_PROMPT.contains("state the assumption")
        );
    }

    #[test]
    fn the_request_uses_the_coding_role() {
        // Writing code and talking about it are different jobs, and the
        // configuration can point them at different models.
        assert_eq!(coding_request(&package()).role, ModelRole::Coding);
    }

    #[test]
    fn the_request_is_not_pinned_to_zero_temperature() {
        // At exactly zero, models get stuck in a groove on problems that want a
        // different shape of solution.
        let temperature = coding_request(&package()).temperature.expect("set");
        assert!(temperature > 0.0 && temperature < 0.5);
    }

    #[test]
    fn the_request_has_room_for_real_code() {
        let tokens = coding_request(&package()).max_output_tokens.expect("set");
        assert!(tokens >= 1_500, "a truncated function is worse than none");
    }

    #[test]
    fn the_staff_structure_keeps_the_sections_in_order() {
        let order = [
            "Approach",
            "Assumptions",
            "Code",
            "Complexity & trade-offs",
            "Tests",
            "Production notes",
        ];
        let positions: Vec<usize> = order
            .iter()
            .map(|name| STAFF_CODING_INSTRUCTION.find(name).expect(name))
            .collect();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(STAFF_CODING_INSTRUCTION.contains("```diff"));
    }

    #[test]
    fn well_formed_code_becomes_one_card_per_block() {
        let answer = "Approach: a doubly linked list plus a hash map.\n\nCode\n```rust\nstruct Lru {}\n```\n\nTests\n```rust\n#[test]\nfn empty() {}\n```\n\n```mermaid\nflowchart LR\nA-->B\n```";
        let cards = parse_artifacts(7, answer);
        assert_eq!(cards.len(), 2, "the diagram is not a code card");
        assert_eq!(cards[0].id, "7-0");
        assert_eq!(cards[0].language, "rust");
        assert_eq!(cards[0].title, "Code");
        assert_eq!(cards[0].code, "struct Lru {}");
        assert_eq!(cards[0].notes, "a doubly linked list plus a hash map.");
        assert_eq!(cards[1].title, "Tests");
    }

    #[test]
    fn a_block_cut_off_by_the_end_is_kept_and_marked() {
        let cards = parse_artifacts(1, "Use two pointers.\n```python\ndef f(xs):\n    return");
        assert_eq!(cards.len(), 1);
        assert!(cards[0].code.contains("def f(xs):"));
        assert!(cards[0].notes.contains("cut off"));
    }

    #[test]
    fn an_answer_without_fences_has_no_cards() {
        assert!(parse_artifacts(1, "Use a heap; it is O(n log k).").is_empty());
        assert!(parse_artifacts(1, "```\n\n```").is_empty());
    }

    #[test]
    fn the_request_carries_the_problem() {
        let request = coding_request(&package());
        assert!(request.messages[1].content.contains("rate limiter"));
    }
}
