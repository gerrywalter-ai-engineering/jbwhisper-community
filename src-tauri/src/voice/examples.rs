//! Which examples this particular question gets.
//!
//! Injecting the same two or three samples into every answer is how a voice
//! profile makes output *more* templated rather than less: the model learns one
//! shape and applies it to a behavioural question, a trade-off question and a
//! career question alike. So selection is question-aware.
//!
//! Classification costs nothing. Understanding has already read the question
//! and produced an intent, topics and an answer mode; this maps that reading
//! onto a [`VoiceCategory`] with a table and some keywords. Section 14 of the
//! specification asks for exactly that — reuse what is already known rather
//! than spending a model call on the style layer, on the critical path, while
//! somebody waits to speak.
//!
//! Everything here is synchronous, local and bounded: at most a handful of
//! string comparisons over a capped example list.

use crate::conversation::{Intent, InterviewState};
use crate::retrieval::AnswerMode;

use super::extractor::defactualize;
use super::profile::{CandidateVoiceProfile, VoiceCategory, VoiceExample, VoiceExamplePrompt};

/// Keyword tables, most specific first.
///
/// Order is the rule: "how did you handle a disagreement with your team lead"
/// matches leadership and behavioural and experience, and the useful answer is
/// shaped like a leadership answer.
const KEYWORDS: &[(VoiceCategory, &[&str])] = &[
    (
        VoiceCategory::Leadership,
        &[
            "disagree",
            "disagreement",
            "conflict",
            "mentor",
            "mentoring",
            "line manage",
            "managed a team",
            "your team",
            "stakeholder",
            "hiring",
            "performance review",
            "led the",
            "tech lead",
            "architect",
            "push back",
            "pushed back",
        ],
    ),
    (
        VoiceCategory::Behavioral,
        &[
            "tell me about a time",
            "describe a situation",
            "give me an example of a time",
            "how did you handle",
            "how do you handle",
            "biggest challenge",
            "a failure",
            "went wrong",
            "under pressure",
            "a mistake",
            "deadline",
        ],
    ),
    (
        VoiceCategory::Career,
        &[
            "why did you leave",
            "why are you leaving",
            "why this role",
            "why us",
            "why our",
            "career",
            "next step",
            "five years",
            "looking for",
            "what motivates",
            "salary",
            "notice period",
        ],
    ),
    (
        VoiceCategory::Tradeoff,
        &[
            "trade-off",
            "tradeoff",
            "versus",
            " vs ",
            " or ",
            "pros and cons",
            "which would you choose",
            "which one would you",
            "compare",
            "why not",
            "instead of",
        ],
    ),
    (
        VoiceCategory::SystemDesign,
        &[
            "design a",
            "how would you build",
            "architecture",
            "architect a",
            "scale to",
            "at scale",
            "high availability",
            "throughput",
            "partition",
            "sharding",
            "data model",
            "system that",
        ],
    ),
    (
        VoiceCategory::Coding,
        &[
            "write a function",
            "implement",
            "this code",
            "the bug",
            "refactor",
            "complexity of",
            "unit test",
            "compile",
        ],
    ),
    (
        VoiceCategory::Experience,
        &[
            "have you ever",
            "have you worked",
            "your experience",
            "worked with",
            "in your last",
            "at your current",
            "tell me about your",
            "walk me through your",
        ],
    ),
    (
        VoiceCategory::TechnicalExplanation,
        &[
            "how does",
            "what is",
            "what's the difference",
            "explain",
            "why does",
            "under the hood",
            "how would you debug",
            "what happens when",
        ],
    ),
];

/// Which shape of answer this question wants.
///
/// Takes the understanding reading rather than re-reading the question,
/// because understanding has already made the expensive judgement and made it
/// better than a keyword table can.
pub fn classify(state: &InterviewState, mode: AnswerMode) -> VoiceCategory {
    let question = state.active_question.as_deref().unwrap_or_default();
    classify_question(question, state.intent, mode, &state.topics)
}

/// The same decision, from plain values.
///
/// Separate so it can be exercised without an understanding reading, and so
/// callers that have a bare question — a coding request, a specialist sub-task
/// — can still classify one.
pub fn classify_question(
    question: &str,
    intent: Intent,
    mode: AnswerMode,
    topics: &[String],
) -> VoiceCategory {
    // The mode and the intent are the model's own reading, so they win over any
    // keyword. Coding is checked first because a coding question mentioning a
    // trade-off is still a coding answer.
    if mode == AnswerMode::Coding || intent == Intent::CodingTask {
        return VoiceCategory::Coding;
    }

    let haystack = format!(
        "{} {}",
        question.to_lowercase(),
        topics.join(" ").to_lowercase()
    );

    // A behavioural or design intent still gets refined: "behavioral" covers
    // leadership, and the two want visibly different answers.
    let keyed = KEYWORDS
        .iter()
        .find(|(_, keywords)| keywords.iter().any(|keyword| haystack.contains(keyword)))
        .map(|(category, _)| *category);

    match intent {
        Intent::Behavioral => {
            // Leadership is the only refinement worth making here; anything
            // else the interviewer called behavioural, is.
            if keyed == Some(VoiceCategory::Leadership) || keyed == Some(VoiceCategory::Career) {
                keyed.unwrap_or(VoiceCategory::Behavioral)
            } else {
                VoiceCategory::Behavioral
            }
        }
        Intent::SystemDesign => match keyed {
            Some(VoiceCategory::Tradeoff) => VoiceCategory::Tradeoff,
            _ => VoiceCategory::SystemDesign,
        },
        Intent::ScreenReference => keyed.unwrap_or(VoiceCategory::TechnicalExplanation),
        _ => keyed.unwrap_or_else(|| default_for(mode)),
    }
}

/// What an unrecognised question is, given only how it will be answered.
const fn default_for(mode: AnswerMode) -> VoiceCategory {
    match mode {
        AnswerMode::Coding => VoiceCategory::Coding,
        AnswerMode::RagDominant => VoiceCategory::Experience,
        AnswerMode::ScreenDominant | AnswerMode::DeepReasoning => {
            VoiceCategory::TechnicalExplanation
        }
        AnswerMode::Hybrid | AnswerMode::ModelOnly => VoiceCategory::General,
    }
}

/// Map a vault category folder name onto a voice category.
///
/// The harvester and the categoriser both name a folder in the vault's own
/// vocabulary — "GenAI", "System Design", "Leadership", "Career" — because that
/// is what a person browsing their notes wants to see. Voice needs a much
/// coarser answer, so this is a mapping rather than a second taxonomy: nothing
/// new is asked of a model, and a folder nobody anticipated falls back to
/// `General` rather than being dropped.
pub fn category_from_label(label: &str) -> VoiceCategory {
    let lowered = label.trim().to_lowercase();
    if lowered.is_empty() {
        return VoiceCategory::General;
    }
    for (category, keywords) in LABEL_KEYWORDS {
        if keywords.iter().any(|keyword| lowered.contains(keyword)) {
            return *category;
        }
    }
    VoiceCategory::General
}

/// Folder-name fragments, most specific first.
const LABEL_KEYWORDS: &[(VoiceCategory, &[&str])] = &[
    (
        VoiceCategory::Leadership,
        &["leader", "management", "managing", "mentor", "people"],
    ),
    (
        VoiceCategory::Behavioral,
        &[
            "behaviour",
            "behavior",
            "situational",
            "culture",
            "teamwork",
        ],
    ),
    (
        VoiceCategory::Career,
        &["career", "motivation", "compensation", "background"],
    ),
    (
        VoiceCategory::SystemDesign,
        &[
            "system design",
            "architecture",
            "scalability",
            "distributed",
            "infrastructure",
        ],
    ),
    (
        VoiceCategory::Coding,
        &[
            "coding",
            "algorithm",
            "data structure",
            "programming exercise",
            "leetcode",
        ],
    ),
    (
        VoiceCategory::Tradeoff,
        &["trade-off", "tradeoff", "decision", "comparison"],
    ),
    (
        VoiceCategory::Experience,
        &["experience", "project", "history", "portfolio"],
    ),
    (
        VoiceCategory::TechnicalExplanation,
        &[
            "genai",
            "java",
            "rust",
            "python",
            "database",
            "performance",
            "security",
            "testing",
            "networking",
            "cloud",
            "devops",
            "frontend",
            "backend",
            "machine learning",
            "ai",
            "technical",
        ],
    ),
];

/// Pick the examples this question gets, de-factualised and capped.
///
/// Three tiers, in the order section 14 asks for: the same category, then an
/// adjacent one, then whatever general samples exist. Never more than `limit`,
/// and each answer trimmed to `max_chars` — a style example is there to show a
/// shape, and a shape is visible in the first few sentences.
pub fn select(
    profile: &CandidateVoiceProfile,
    category: VoiceCategory,
    limit: usize,
    min_words: usize,
    max_chars: usize,
) -> Vec<VoiceExamplePrompt> {
    if limit == 0 {
        return Vec::new();
    }

    let mut chosen: Vec<&VoiceExample> = Vec::with_capacity(limit);
    let adjacent = category.adjacent();

    for tier in 0..3u8 {
        if chosen.len() >= limit {
            break;
        }
        let mut tier_matches: Vec<&VoiceExample> = profile
            .usable_examples(min_words)
            .filter(|example| match tier {
                0 => example.category == category,
                1 => adjacent.contains(&example.category),
                _ => example.category == VoiceCategory::General,
            })
            .filter(|example| !chosen.iter().any(|kept| kept.id == example.id))
            .collect();

        // Best-evidenced first, then most recent, then by id. The last is not
        // decoration: without a total order, two examples of equal strength
        // would swap places between runs and the prompt would differ for no
        // reason anybody could see.
        tier_matches.sort_by(|left, right| {
            strength(right)
                .total_cmp(&strength(left))
                .then_with(|| right.created_at_ms.cmp(&left.created_at_ms))
                .then_with(|| left.id.cmp(&right.id))
        });
        for example in tier_matches {
            if chosen.len() >= limit {
                break;
            }
            chosen.push(example);
        }
    }

    chosen
        .into_iter()
        .map(|example| VoiceExamplePrompt {
            category: example.category,
            question: truncate(&defactualize(&example.question), max_chars / 3 + 1),
            answer: truncate(&defactualize(&example.answer), max_chars),
        })
        .collect()
}

/// How much this example is worth as a model of the candidate's voice.
fn strength(example: &VoiceExample) -> f32 {
    example.source.weight() * example.confidence.clamp(0.0, 1.0)
}

/// Cut at a character budget, on a word boundary where there is one.
fn truncate(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_owned();
    }
    let mut cut: String = trimmed.chars().take(max_chars).collect();
    if let Some(space) = cut.rfind(char::is_whitespace) {
        // Only when it does not throw most of the example away.
        if space > max_chars / 2 {
            cut.truncate(space);
        }
    }
    format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice::profile::{VoiceExample, VoiceSampleSource};

    fn example(id: &str, category: VoiceCategory, answer: &str) -> VoiceExample {
        VoiceExample {
            id: id.to_owned(),
            category,
            question: "How did you handle it?".to_owned(),
            answer: answer.to_owned(),
            source: VoiceSampleSource::SpokenTraining,
            approved: true,
            confidence: 0.9,
            created_at_ms: 100,
        }
    }

    fn profile(examples: Vec<VoiceExample>) -> CandidateVoiceProfile {
        CandidateVoiceProfile {
            examples,
            ..CandidateVoiceProfile::default()
        }
    }

    fn long(word: &str) -> String {
        std::iter::repeat_n(word, 20).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn a_behavioural_question_is_classified_from_its_words() {
        assert_eq!(
            classify_question(
                "Tell me about a time you missed a deadline.",
                Intent::Question,
                AnswerMode::Hybrid,
                &[]
            ),
            VoiceCategory::Behavioral
        );
    }

    #[test]
    fn a_disagreement_with_an_architect_is_a_leadership_answer() {
        // Section 14's own example.
        assert_eq!(
            classify_question(
                "Tell me about a disagreement with an architect.",
                Intent::Behavioral,
                AnswerMode::Hybrid,
                &[]
            ),
            VoiceCategory::Leadership
        );
    }

    #[test]
    fn choosing_between_two_technologies_is_a_trade_off_answer() {
        // Section 14's other example.
        assert_eq!(
            classify_question(
                "Kafka or RabbitMQ for this workflow?",
                Intent::Question,
                AnswerMode::ModelOnly,
                &[]
            ),
            VoiceCategory::Tradeoff
        );
    }

    #[test]
    fn a_coding_mode_answer_is_always_a_coding_answer() {
        // Even when the words are about a trade-off.
        assert_eq!(
            classify_question(
                "Would you use a heap or a sorted list here?",
                Intent::CodingTask,
                AnswerMode::Coding,
                &[]
            ),
            VoiceCategory::Coding
        );
    }

    #[test]
    fn the_answer_mode_decides_when_nothing_else_does() {
        assert_eq!(
            classify_question(
                "Right, go on.",
                Intent::FollowUp,
                AnswerMode::RagDominant,
                &[]
            ),
            VoiceCategory::Experience
        );
        assert_eq!(
            classify_question(
                "Right, go on.",
                Intent::FollowUp,
                AnswerMode::ModelOnly,
                &[]
            ),
            VoiceCategory::General
        );
    }

    #[test]
    fn the_same_category_is_preferred_over_an_adjacent_one() {
        let profile = profile(vec![
            example("a", VoiceCategory::SystemDesign, &long("design")),
            example("b", VoiceCategory::Behavioral, &long("behaviour")),
        ]);

        let selected = select(&profile, VoiceCategory::Behavioral, 1, 5, 400);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].category, VoiceCategory::Behavioral);
    }

    #[test]
    fn an_adjacent_category_fills_in_before_the_general_pool() {
        let profile = profile(vec![
            example("general", VoiceCategory::General, &long("general")),
            example("adjacent", VoiceCategory::Leadership, &long("leadership")),
        ]);

        let selected = select(&profile, VoiceCategory::Behavioral, 1, 5, 400);
        assert_eq!(selected[0].category, VoiceCategory::Leadership);
    }

    #[test]
    fn selection_never_exceeds_the_configured_cap() {
        let profile = profile(
            (0..20)
                .map(|index| {
                    example(
                        &format!("id{index}"),
                        VoiceCategory::Behavioral,
                        &long("behaviour"),
                    )
                })
                .collect(),
        );

        assert_eq!(
            select(&profile, VoiceCategory::Behavioral, 3, 5, 400).len(),
            3
        );
        assert!(select(&profile, VoiceCategory::Behavioral, 0, 5, 400).is_empty());
    }

    #[test]
    fn examples_that_reach_a_prompt_have_had_their_facts_removed() {
        // The single most important property in this file. A style example is
        // not a second evidence channel.
        let profile = profile(vec![example(
            "leak",
            VoiceCategory::Experience,
            "At FooCorp we handled 50 million requests a day and I owned the ingest path \
             throughout the migration.",
        )]);

        let selected = select(&profile, VoiceCategory::Experience, 1, 5, 400);
        assert_eq!(selected.len(), 1);
        assert!(!selected[0].answer.contains("FooCorp"), "{:?}", selected[0]);
        assert!(!selected[0].answer.contains("50"), "{:?}", selected[0]);
    }

    #[test]
    fn a_rejected_or_short_example_is_never_selected() {
        let mut rejected = example("rejected", VoiceCategory::Behavioral, &long("behaviour"));
        rejected.approved = false;
        let short = example("short", VoiceCategory::Behavioral, "Yes.");

        let profile = profile(vec![rejected, short]);
        assert!(select(&profile, VoiceCategory::Behavioral, 3, 5, 400).is_empty());
    }

    #[test]
    fn stronger_sources_are_chosen_first() {
        let mut generated = example("generated", VoiceCategory::Career, &long("career"));
        generated.source = VoiceSampleSource::ExplicitlyApprovedGeneratedAnswer;
        let spoken = example("spoken", VoiceCategory::Career, &long("career"));

        let profile = profile(vec![generated, spoken]);
        let selected = select(&profile, VoiceCategory::Career, 1, 5, 400);

        assert_eq!(selected.len(), 1);
        assert!(selected[0].answer.contains("career"));
    }

    #[test]
    fn a_vault_folder_name_maps_onto_a_voice_category() {
        // The harvester names folders in the vault's vocabulary. Voice needs a
        // coarser answer, and an unanticipated folder has to land somewhere
        // rather than being dropped.
        assert_eq!(category_from_label("Leadership"), VoiceCategory::Leadership);
        assert_eq!(
            category_from_label("System Design"),
            VoiceCategory::SystemDesign
        );
        assert_eq!(
            category_from_label("GenAI"),
            VoiceCategory::TechnicalExplanation
        );
        assert_eq!(category_from_label("Career"), VoiceCategory::Career);
        assert_eq!(
            category_from_label("Underwater Basket Weaving"),
            VoiceCategory::General
        );
        assert_eq!(category_from_label("   "), VoiceCategory::General);
    }

    #[test]
    fn a_long_example_is_cut_rather_than_carried_whole() {
        let profile = profile(vec![example(
            "long",
            VoiceCategory::General,
            &long("sentence"),
        )]);

        let selected = select(&profile, VoiceCategory::General, 1, 5, 40);
        assert!(
            selected[0].answer.chars().count() <= 41,
            "{:?}",
            selected[0]
        );
        assert!(selected[0].answer.ends_with('…'));
    }
}
