//! Training Evidence: a JSON file of interview questions for the GPT-Live
//! training (Agent 01 asks, Agent 02 answers). Training only — it never
//! reaches a real interview.
//!
//! Version 1 is deliberately small and grows by optional fields:
//!
//! ```json
//! {
//!   "version": 1,
//!   "title": "Senior Java backend",
//!   "role": "Senior Java Engineer",
//!   "followUps": true,
//!   "questions": [
//!     "Tell me about the most complex Java application you have developed.",
//!     { "question": "How do you handle distributed transactions?",
//!       "followUps": false,
//!       "followUp": ["When would you not use a saga?"],
//!       "evidence": "Payments service: saga with outbox, 3 services, Kafka." }
//!   ]
//! }
//! ```
//!
//! A bare array of questions is accepted too, and so is a plain list with one
//! question per line (what people paste first).

use serde::{Deserialize, Serialize};

use crate::error::{AppError, Result};

/// At most this many questions: a training, not a question bank.
pub const MAX_QUESTIONS: usize = 100;
/// At most this many characters per question, follow-up or evidence.
const MAX_FIELD_CHARS: usize = 4_000;
/// The whole file, at most.
pub const MAX_FILE_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceQuestion {
    pub question: String,
    /// Whether Agent 01 may follow up on this question. `None`: the file's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_ups: Option<bool>,
    /// Follow-ups Agent 01 should use (if it follows up).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub follow_up: Vec<String>,
    /// The candidate's own facts for this answer, for Agent 02.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrainingEvidence {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// The default for every question: may Agent 01 follow up?
    #[serde(default = "default_follow_ups")]
    pub follow_ups: bool,
    pub questions: Vec<EvidenceQuestion>,
}

const fn default_version() -> u32 {
    1
}

const fn default_follow_ups() -> bool {
    true
}

/// What the app shows about a loaded file.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceSummary {
    pub title: String,
    pub file_name: String,
    pub questions: usize,
    pub with_follow_ups: usize,
    pub with_evidence: usize,
    pub preview: Vec<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum QuestionInput {
    Text(String),
    Full(EvidenceQuestion),
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FileInput {
    List(Vec<QuestionInput>),
    Full {
        #[serde(default = "default_version")]
        version: u32,
        #[serde(default)]
        title: String,
        #[serde(default)]
        role: Option<String>,
        #[serde(default = "default_follow_ups", rename = "followUps")]
        follow_ups: bool,
        questions: Vec<QuestionInput>,
    },
}

impl TrainingEvidence {
    /// Read a file's text: the JSON object, a JSON array, or one question per line.
    pub fn parse(text: &str, file_name: &str) -> Result<Self> {
        if text.len() > MAX_FILE_BYTES {
            return Err(AppError::validation(
                "the training evidence file is larger than 512 KB",
            ));
        }
        let text = text.trim_start_matches('\u{feff}').trim();
        let fallback_title = file_name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(file_name)
            .trim_end_matches(".json")
            .trim_end_matches(".txt")
            .to_owned();
        let parsed = if text.starts_with('{') || text.starts_with('[') {
            let input: FileInput = serde_json::from_str(text).map_err(|error| {
                AppError::validation(format!("the training evidence file is not valid: {error}"))
            })?;
            match input {
                FileInput::List(questions) => Self {
                    version: 1,
                    title: fallback_title,
                    role: None,
                    follow_ups: true,
                    questions: questions.into_iter().map(Into::into).collect(),
                },
                FileInput::Full {
                    version,
                    title,
                    role,
                    follow_ups,
                    questions,
                } => Self {
                    version,
                    title: if title.trim().is_empty() {
                        fallback_title
                    } else {
                        title
                    },
                    role,
                    follow_ups,
                    questions: questions.into_iter().map(Into::into).collect(),
                },
            }
        } else {
            // One question per line; blank lines and "*** … ***" markers skipped.
            Self {
                version: 1,
                title: fallback_title,
                role: None,
                follow_ups: true,
                questions: text
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty() && !line.starts_with("***"))
                    .map(|line| EvidenceQuestion {
                        question: line.to_owned(),
                        follow_ups: None,
                        follow_up: Vec::new(),
                        evidence: None,
                    })
                    .collect(),
            }
        };
        parsed.validated()
    }

    fn validated(mut self) -> Result<Self> {
        if self.version != 1 {
            return Err(AppError::validation(format!(
                "training evidence version {} is not supported (this app reads version 1)",
                self.version
            )));
        }
        for question in &mut self.questions {
            question.question = question.question.trim().to_owned();
            question.follow_up.retain(|line| !line.trim().is_empty());
            question.evidence = question
                .evidence
                .take()
                .map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty());
        }
        self.questions
            .retain(|question| !question.question.is_empty());
        if self.questions.is_empty() {
            return Err(AppError::validation(
                "the training evidence file has no questions",
            ));
        }
        if self.questions.len() > MAX_QUESTIONS {
            return Err(AppError::validation(format!(
                "the training evidence file has {} questions; at most {MAX_QUESTIONS} fit one training",
                self.questions.len()
            )));
        }
        let too_long = self.questions.iter().any(|question| {
            question.question.chars().count() > MAX_FIELD_CHARS
                || question
                    .evidence
                    .as_deref()
                    .is_some_and(|text| text.chars().count() > MAX_FIELD_CHARS)
                || question
                    .follow_up
                    .iter()
                    .any(|line| line.chars().count() > MAX_FIELD_CHARS)
        });
        if too_long {
            return Err(AppError::validation(format!(
                "a question, follow-up or evidence is longer than {MAX_FIELD_CHARS} characters"
            )));
        }
        self.title = self.title.trim().chars().take(120).collect();
        Ok(self)
    }

    pub fn summary(&self, file_name: &str) -> EvidenceSummary {
        EvidenceSummary {
            title: self.title.clone(),
            file_name: file_name.to_owned(),
            questions: self.questions.len(),
            with_follow_ups: self.questions.iter().filter(|q| self.follows_up(q)).count(),
            with_evidence: self
                .questions
                .iter()
                .filter(|q| q.evidence.is_some())
                .count(),
            preview: self
                .questions
                .iter()
                .take(3)
                .map(|q| q.question.clone())
                .collect(),
        }
    }

    fn follows_up(&self, question: &EvidenceQuestion) -> bool {
        question.follow_ups.unwrap_or(self.follow_ups)
    }

    /// Agent 01's script: these questions, in this order, with or without
    /// follow-ups. Placed before the guardrail, like the earlier-training note.
    pub fn interviewer_script(&self) -> String {
        let mut script = String::from(
            "TRAINING SCRIPT. This training uses the candidate's own question list, and it \
             replaces any other question list or interview plan you were given above. After a \
             short greeting, ask exactly these questions, in this order, one at a time, in your \
             own natural voice (you may rephrase lightly, never change what is asked). Do not \
             invent other main questions. Listen to each whole answer. Where a question allows \
             follow-ups, ask a follow-up only if the answer has not already covered it (the \
             listed examples, or what is vague, missing a trade-off or a concrete example), at \
             most two, then move on; if the answer already covers it, go straight to the next \
             question. Where it says no follow-ups, move to the next question as soon as the \
             answer is complete. Never say 'mm-hm' or answer the candidate's own offers; you \
             lead. After the last question, thank the candidate briefly and close the interview.\n",
        );
        if let Some(role) = self
            .role
            .as_deref()
            .map(str::trim)
            .filter(|role| !role.is_empty())
        {
            script.push_str(&format!("\nThe role for this training: {role}.\n"));
        }
        if let Some(lang) = crate::language::chosen().or_else(|| self.language()) {
            let name = lang.name();
            script.push_str(&format!(
                "\nThe questions are in {name}: conduct the whole interview in {name} — the \
                 greeting, every question, every follow-up and the close — directly in {name}.\n"
            ));
        } else if self.mixed_languages() {
            script.push_str(
                "\nThe questions are in more than one language: ask each question, and its \
                 follow-ups, in the language it is written in, directly in that language — \
                 never translated. When the language changes, continue in the new language.\n",
            );
        }
        for (index, question) in self.questions.iter().enumerate() {
            let rule = if !self.follows_up(question) {
                "no follow-ups".to_owned()
            } else if question.follow_up.is_empty() {
                "follow-ups allowed".to_owned()
            } else {
                format!(
                    "follow-ups allowed, for example: {}",
                    question.follow_up.join(" / ")
                )
            };
            script.push_str(&format!("\n{}. {} [{rule}]", index + 1, question.question));
        }
        script
    }

    /// The role while this file is in use: its own, else the first sentence of
    /// the configured one. The configured role can carry a whole question
    /// plan ("… Ask exactly these four questions …"), which then competed with
    /// this list and won (live training: Agent 01 asked the rate limiter).
    pub fn role_for(&self, configured: &str) -> String {
        if let Some(role) = self
            .role
            .as_deref()
            .map(str::trim)
            .filter(|role| !role.is_empty())
        {
            return role.to_owned();
        }
        let first = configured
            .split_inclusive(['.', '\n'])
            .next()
            .unwrap_or(configured)
            .trim()
            .trim_end_matches('.');
        first.chars().take(120).collect()
    }

    /// The language the questions are written in, when they all share one.
    /// A list in several languages has none: each question is asked in its own.
    pub fn language(&self) -> Option<crate::language::Lang> {
        let mut found = None;
        for question in &self.questions {
            match (found, crate::language::detect(&question.question)) {
                (_, None) => {}
                (None, Some(lang)) => found = Some(lang),
                (Some(current), Some(lang)) if current != lang => return None,
                _ => {}
            }
        }
        found
    }

    /// Whether the questions are in more than one language.
    pub fn mixed_languages(&self) -> bool {
        let mut seen = None;
        self.questions
            .iter()
            .filter_map(|q| crate::language::detect(&q.question))
            .any(|lang| {
                let different = seen.is_some_and(|first| first != lang);
                seen.get_or_insert(lang);
                different
            })
    }

    /// The listed question or follow-up this asked question is, as a key
    /// (`question * 100`, `+ 1 + follow-up` for a follow-up) and its listed
    /// wording. Follow-ups are drafted early as well as main questions (live
    /// training: follow-ups waited 1.9–3.6 s, listed questions 0.4–0.6 s).
    pub fn listed_text(&self, asked: &str) -> Option<(usize, &str)> {
        let asked_words = words(asked);
        let mut best: Option<(usize, usize, &str)> = None;
        for (index, question) in self.questions.iter().enumerate() {
            let candidates = std::iter::once((index * 100, question.question.as_str())).chain(
                question
                    .follow_up
                    .iter()
                    .enumerate()
                    .map(move |(j, text)| (index * 100 + 1 + j, text.as_str())),
            );
            for (key, text) in candidates {
                let own = words(text);
                let shared = own.iter().filter(|word| asked_words.contains(word)).count();
                if !own.is_empty()
                    && shared * 5 >= own.len() * 3
                    && best.is_none_or(|(s, _, _)| shared > s)
                {
                    best = Some((shared, key, text));
                }
            }
        }
        best.map(|(_, key, text)| (key, text))
    }

    /// Which listed question (0-based) this asked question is, if any.
    pub fn listed_index(&self, asked: &str) -> Option<usize> {
        let asked_words = words(asked);
        self.questions
            .iter()
            .enumerate()
            .filter_map(|(index, question)| {
                let own = words(&question.question);
                let shared = own.iter().filter(|word| asked_words.contains(word)).count();
                (!own.is_empty() && shared * 5 >= own.len() * 3).then_some((shared, index))
            })
            .max_by_key(|(shared, _)| *shared)
            .map(|(_, index)| index)
    }

    /// The evidence for the question Agent 01 is asking, if one matches.
    pub fn evidence_for(&self, asked: &str) -> Option<(&str, &str)> {
        let asked_words = words(asked);
        if asked_words.is_empty() {
            return None;
        }
        self.questions
            .iter()
            .filter_map(|question| {
                let evidence = question.evidence.as_deref()?;
                let own = words(&question.question);
                let shared = own.iter().filter(|word| asked_words.contains(word)).count();
                // Most of the listed question's words were said.
                (!own.is_empty() && shared * 5 >= own.len() * 3).then_some((
                    shared,
                    question.question.as_str(),
                    evidence,
                ))
            })
            .max_by_key(|(shared, _, _)| *shared)
            .map(|(_, question, evidence)| (question, evidence))
    }
}

impl From<QuestionInput> for EvidenceQuestion {
    fn from(input: QuestionInput) -> Self {
        match input {
            QuestionInput::Text(question) => Self {
                question,
                follow_ups: None,
                follow_up: Vec::new(),
                evidence: None,
            },
            QuestionInput::Full(question) => question,
        }
    }
}

fn words(text: &str) -> Vec<String> {
    const SKIP: &[&str] = &[
        "the", "and", "you", "your", "how", "what", "when", "with", "that", "this", "have", "ever",
        "most", "about", "tell",
    ];
    let mut out: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.len() > 2)
        .map(str::to_lowercase)
        .filter(|word| !SKIP.contains(&word.as_str()))
        .collect();
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASTED: &str = "Tell me about the most complex Java application you have developed.\n\n\n\nWhat was the most difficult production issue you ever solved?\n\n*** questions ** finished";

    #[test]
    fn a_pasted_list_is_one_question_per_line() {
        let evidence = TrainingEvidence::parse(PASTED, "java.txt").unwrap();
        assert_eq!(evidence.questions.len(), 2);
        assert_eq!(evidence.title, "java");
        assert!(evidence.follow_ups);
    }

    #[test]
    fn a_json_array_and_the_full_form_both_read() {
        let list = TrainingEvidence::parse(
            r#"["How do you handle concurrent database operations?"]"#,
            "a.json",
        )
        .unwrap();
        assert_eq!(list.questions.len(), 1);
        let full = TrainingEvidence::parse(
            r#"{"version":1,"title":"Java","followUps":false,"questions":[
                "Explain the internal workings of Spring transactions.",
                {"question":"How do you handle distributed transactions?","followUps":true,
                 "followUp":["When would you not use a saga?"],"evidence":"Saga with outbox in payments."}]}"#,
            "b.json",
        )
        .unwrap();
        assert_eq!(full.title, "Java");
        let summary = full.summary("b.json");
        assert_eq!(
            (
                summary.questions,
                summary.with_follow_ups,
                summary.with_evidence
            ),
            (2, 1, 1)
        );
        let script = full.interviewer_script();
        assert!(script
            .contains("1. Explain the internal workings of Spring transactions. [no follow-ups]"));
        assert!(script.contains("When would you not use a saga?"));
    }

    #[test]
    fn the_documented_example_reads() {
        let example = TrainingEvidence::parse(
            include_str!("../../../docs/training-evidence.example.json"),
            "training-evidence.example.json",
        )
        .unwrap();
        let summary = example.summary("training-evidence.example.json");
        assert_eq!((summary.questions, summary.with_evidence), (4, 2));
        assert!(example
            .interviewer_script()
            .contains("Senior Java Engineer"));
    }

    #[test]
    fn a_list_in_two_languages_is_asked_question_by_question() {
        let mixed = TrainingEvidence::parse(
            r#"["Erzählen Sie mir von Ihrer Arbeit bei der Deutschen Telekom.", "What happens when Kafka consumers fail?"]"#,
            "mix.json",
        )
        .unwrap();
        assert_eq!(mixed.language(), None);
        assert!(mixed.mixed_languages());
        assert!(mixed
            .interviewer_script()
            .contains("in the language it is written in"));
        let german = TrainingEvidence::parse(r#"["Wie gehen Sie mit verteilten Transaktionen um?", "Was passiert, wenn Kafka-Consumer ausfallen?"]"#, "de.json").unwrap();
        assert_eq!(german.language(), Some(crate::language::Lang::German));
    }

    #[test]
    fn listed_follow_ups_are_recognised_for_early_drafts() {
        let evidence = TrainingEvidence::parse(
            r#"{"questions":[{"question":"Was war das schwierigste Produktionsproblem, das Sie jemals gelöst haben?",
                "followUp":["Wie haben Sie die eigentliche Ursache des Problems identifiziert?"]}]}"#,
            "de.json",
        )
        .unwrap();
        assert_eq!(
            evidence
                .listed_text(
                    "Was war das schwierigste Produktionsproblem, das Sie jemals gelöst haben?"
                )
                .map(|(key, _)| key),
            Some(0)
        );
        assert_eq!(
            evidence
                .listed_text(
                    "Und wie haben Sie die eigentliche Ursache des Problems identifiziert?"
                )
                .map(|(key, _)| key),
            Some(1)
        );
        assert!(evidence.listed_text("Wie geht es Ihnen heute?").is_none());
    }

    #[test]
    fn a_question_plan_in_the_configured_role_is_not_used() {
        let evidence = TrainingEvidence::parse(
            r#"["How do you handle concurrent database operations?"]"#,
            "a.json",
        )
        .unwrap();
        let configured = "Senior Java engineer and software architect. Ask exactly these four questions, in this order";
        assert_eq!(
            evidence.role_for(configured),
            "Senior Java engineer and software architect"
        );
        assert!(evidence
            .interviewer_script()
            .contains("replaces any other question list"));
    }

    #[test]
    fn bad_files_are_refused_with_a_reason() {
        assert!(TrainingEvidence::parse("{}", "x.json").is_err());
        assert!(
            TrainingEvidence::parse(r#"{"version":2,"questions":["a b c"]}"#, "x.json").is_err()
        );
        assert!(TrainingEvidence::parse("[]", "x.json").is_err());
        assert!(TrainingEvidence::parse("{not json", "x.json").is_err());
    }

    #[test]
    fn evidence_follows_the_question_agent_01_actually_asked() {
        let evidence = TrainingEvidence::parse(
            r#"{"questions":[{"question":"What happens when Kafka consumers fail?","evidence":"Retry topic, DLQ after 5."},
                              {"question":"How do you identify JVM performance bottlenecks?","evidence":"JFR and async-profiler."}]}"#,
            "k.json",
        )
        .unwrap();
        let (_, facts) = evidence
            .evidence_for("So, what happens in your system when the Kafka consumers fail?")
            .unwrap();
        assert_eq!(facts, "Retry topic, DLQ after 5.");
        assert!(evidence.evidence_for("Tell me about your team.").is_none());
    }
}
