//! What sort of question this is, decided locally.
//!
//! The kind shapes the answer — an architecture question gets a diagram, a
//! coding question gets the staff-engineer structure — and it labels the turn
//! in both overlays. It never decides whether the notes are searched; they
//! always are.
//!
//! Keywords and interrogatives, no model call: this runs on the path to the
//! first word of a full-duplex answer, where a quarter of a second spent
//! asking a model what kind of question it is would be the whole budget.

use crate::retrieval::AnswerMode;
use crate::session::workspace::TurnKind;

const CODING: &[&str] = &[
    "write a function",
    "write code",
    "write a program",
    "write a method",
    "write a query",
    "write an sql",
    "sql query",
    "implement",
    "leetcode",
    "algorithm for",
    "code that",
    "coding",
    "refactor",
    "fix this code",
    "debug this",
    "time complexity",
    "big o",
    "reverse a",
    "linked list",
    "binary tree",
    "binary search",
    "two pointers",
    "dynamic programming",
    "unit test for",
    "regex for",
];

const ARCHITECTURE: &[&str] = &[
    "design a",
    "design an",
    "design the",
    "how would you design",
    "system design",
    "architecture",
    "architect ",
    "scale to",
    "at scale",
    "high level design",
    "high-level design",
    "data flow",
    "data model for",
    "component diagram",
    "sequence diagram",
    "draw",
    "diagram",
    "microservice",
    "event-driven",
    "event driven",
    "deployment",
    "how would you build",
    "how would you shard",
    "rate limiter",
    "load balanc",
];

const BEHAVIOURAL: &[&str] = &[
    "tell me about a time",
    "describe a time",
    "a time when",
    "a situation where",
    "conflict",
    "disagree",
    "disagreement",
    "feedback",
    "a mistake",
    "failure",
    "failed",
    "difficult colleague",
    "difficult stakeholder",
    "your weakness",
    "your strength",
    "proud of",
    "why do you want",
    "why should we",
    "where do you see yourself",
    "how do you handle",
    "how do you deal",
    "how do you prioriti",
    "motivat",
    "mentor",
];

const EXPERIENCE: &[&str] = &[
    "tell me about your",
    "tell me about yourself",
    "tell me about the",
    "walk me through your",
    "walk me through the",
    "walk us through",
    "how did you",
    "what did you",
    "why did you",
    "when did you",
    "have you ever",
    "have you worked",
    "have you used",
    "did you",
    "your experience",
    "your role",
    "your team",
    "your project",
    "your last",
    "your current",
    "your previous",
    "you worked",
    "you built",
    "you led",
    "you mentioned",
    "on your resume",
    "on your cv",
    "in your last",
    "at your",
    // Last, and broad: a question about "your" anything is about the
    // candidate. Knowledge questions rarely say it.
    " your ",
];

const KNOWLEDGE: &[&str] = &[
    "what is ",
    "what's ",
    "what are ",
    "what does ",
    "explain ",
    "define ",
    "definition of",
    "difference between",
    "how does ",
    "how do ",
    "why is ",
    "why does ",
    "why are ",
    "when would you use",
    "when should you",
    "compare ",
    "versus",
    " vs ",
    "pros and cons",
    "trade-off",
    "tradeoff",
];

const SCREEN: &[&str] = &[
    "on the screen",
    "on screen",
    "on my screen",
    "this screenshot",
    "what you see",
    "shown here",
];

fn has(text: &str, phrases: &[&str]) -> bool {
    phrases.iter().any(|phrase| text.contains(phrase))
}

/// The kind of a question from its wording alone.
///
/// Ordered by how much the kind changes the answer: a coding task that
/// mentions "your experience" is still a coding task.
pub fn classify(question: &str) -> TurnKind {
    let text = format!(" {} ", question.to_lowercase());
    if text.trim().is_empty() {
        return TurnKind::Other;
    }
    if has(&text, CODING) {
        TurnKind::Coding
    } else if has(&text, ARCHITECTURE) {
        TurnKind::Architecture
    } else if has(&text, SCREEN) {
        TurnKind::Screen
    } else if has(&text, BEHAVIOURAL) {
        TurnKind::Behavioural
    } else if has(&text, EXPERIENCE) {
        TurnKind::Experience
    } else if has(&text, KNOWLEDGE) {
        TurnKind::Knowledge
    } else {
        TurnKind::Other
    }
}

/// The kind of a question the planner has already routed.
///
/// The planner's mode wins where it is unambiguous — it read the conversation
/// and a screen, which the wording alone cannot — and the wording decides the
/// rest.
pub fn classify_with_mode(question: &str, mode: AnswerMode) -> TurnKind {
    match mode {
        AnswerMode::Coding => TurnKind::Coding,
        AnswerMode::ScreenDominant => match classify(question) {
            TurnKind::Coding => TurnKind::Coding,
            _ => TurnKind::Screen,
        },
        _ => classify(question),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interview_questions_land_in_the_kind_an_engineer_would_name() {
        let cases = [
            (
                "How did you scale the ingestion pipeline?",
                TurnKind::Experience,
            ),
            ("Tell me about your last project.", TurnKind::Experience),
            ("What is a B-tree?", TurnKind::Knowledge),
            (
                "Explain the difference between TCP and UDP.",
                TurnKind::Knowledge,
            ),
            (
                "How would you design a rate limiter?",
                TurnKind::Architecture,
            ),
            (
                "Design a URL shortener that can scale to a billion links.",
                TurnKind::Architecture,
            ),
            (
                "Write a function that reverses a linked list.",
                TurnKind::Coding,
            ),
            ("Implement an LRU cache in Rust.", TurnKind::Coding),
            (
                "Tell me about a time you disagreed with a colleague.",
                TurnKind::Behavioural,
            ),
            (
                "How do you handle a missed deadline?",
                TurnKind::Behavioural,
            ),
            (
                "What is wrong with the code on the screen?",
                TurnKind::Screen,
            ),
            ("Okay.", TurnKind::Other),
            ("", TurnKind::Other),
        ];
        for (question, expected) in cases {
            assert_eq!(classify(question), expected, "{question}");
        }
    }

    #[test]
    fn a_coding_task_about_your_own_work_is_still_a_coding_task() {
        assert_eq!(
            classify("Implement the retry logic you built at your last job."),
            TurnKind::Coding
        );
    }

    #[test]
    fn the_planner_mode_wins_where_it_is_unambiguous() {
        assert_eq!(
            classify_with_mode("Can you do this one?", AnswerMode::Coding),
            TurnKind::Coding
        );
        assert_eq!(
            classify_with_mode("What does this do?", AnswerMode::ScreenDominant),
            TurnKind::Screen
        );
        assert_eq!(
            classify_with_mode("How did you scale it?", AnswerMode::Hybrid),
            TurnKind::Experience
        );
    }

    #[test]
    fn classification_is_fast_enough_for_a_full_duplex_answer() {
        let began = std::time::Instant::now();
        for _ in 0..1_000 {
            let _ = classify("Can you tell me how you migrated the Kafka cluster to Redpanda?");
        }
        assert!(began.elapsed().as_millis() < 500, "{:?}", began.elapsed());
    }
}
