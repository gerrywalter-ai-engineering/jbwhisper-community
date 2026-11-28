//! What to train next, and roughly what it would come to.
//!
//! Specification §9.1. A plan is arithmetic over [`super::readiness`] and
//! nothing else: the weakest categories first, stale ones pulled forward, and —
//! when a role has been named — the categories that role leans on lifted above
//! the ones it does not. Nothing here decides what a question *says*; that is
//! [`super::questions`], and it is a model.
//!
//! ```text
//!   readiness ─► order ─► how many answers each needs to be usable
//!                              │
//!                        the same formula, re-run ─► projected readiness
//! ```
//!
//! **The projection is a projection.** `projected_readiness` is what the
//! readiness formula returns if the planned answers land at the quality this
//! candidate has already shown in that category — same length, same confidence,
//! same shape, asked as varied questions. It is not a promise, and it is not a
//! second model: it is the identical arithmetic with a different sample count,
//! which is the only honest way to answer "what would this session get me".
//!
//! **A session aims at [`PLAN_TARGET_LEVEL`].** `suggested_questions` on a
//! category answers a different question — the next rung — and one answer is
//! often enough to move a category off the bottom of the ladder. A plan is a
//! sitting's worth of work, so each item asks for the answers that would make
//! its category actually worth drawing on.

use serde::{Deserialize, Serialize};

use crate::config::ReadinessConfig;
use crate::voice::{DriftState, SpeechPace, VoiceCategory};

use super::questions::SelectionReason;
use super::readiness::{CategoryProgress, ReadinessLevel, Shortfall};

/// What a planned session is trying to get each category to.
///
/// Usable rather than Strong: a plan somebody can finish in one sitting is
/// worth more than one that is right and never done, and a category at Usable
/// is one the answer path can already draw on.
pub const PLAN_TARGET_LEVEL: ReadinessLevel = ReadinessLevel::Usable;

/// Today's recommended session.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrainingPlan {
    /// The role it was built for, when one was named.
    pub role: Option<String>,
    pub items: Vec<TrainingPlanItem>,
    pub estimated_minutes: u32,
    /// Mean readiness across every category, as it stands.
    pub overall_readiness: f32,
    /// The same number on the ladder of specification §12.
    ///
    /// Carried rather than left to the renderer, for the reason every other
    /// readiness on this contract carries its level: the thresholds are
    /// configuration, and a copy of the mapping in TypeScript is a copy that
    /// goes stale the first time somebody retunes them.
    pub overall_level: ReadinessLevel,
    /// What that mean would be if this plan were carried out at the quality
    /// already measured. A projection, not a promise.
    pub projected_readiness: f32,
    pub projected_level: ReadinessLevel,
    /// Whether the voice profile still describes how this person speaks.
    ///
    /// Specification §9.8 feeding §9.1. It travels on the plan because it is a
    /// reason to train that readiness cannot see: every category can be at
    /// Usable and the profile still be six months out of date, and a plan that
    /// answered "nothing to do" in that state would be the one moment drift
    /// detection exists for. `None` when nothing measured it.
    pub drift: Option<DriftState>,
}

/// One category, and how many answers it is being asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrainingPlanItem {
    pub category: VoiceCategory,
    pub questions: usize,
    pub reason: SelectionReason,
}

/// The categories specification §13 phase D asks a senior engineer or architect
/// to prioritise, mapped onto the categories this application counts.
///
/// §13 phase D lists: system design, trade-offs, production incidents,
/// architecture decisions, debugging, reliability, leadership, mentoring,
/// project outcomes, stakeholder communication. Those fall into six of the
/// eight categories; the two that are missing — a plain technical explanation,
/// and why the candidate is looking — are the two a panel for that role spends
/// least of its time on.
///
/// **This orders a plan and decides nothing else.** It never chooses a
/// question, never writes one, and never overrides a measurement: a category
/// this list names is trained sooner than an equally weak one it does not, and
/// that is the whole of its effect. The role text itself goes to a model, in
/// [`super::questions`], which is where knowing what a role *means* belongs.
const ROLE_EMPHASIS: &[VoiceCategory] = &[
    VoiceCategory::SystemDesign,
    VoiceCategory::Tradeoff,
    VoiceCategory::Experience,
    VoiceCategory::Coding,
    VoiceCategory::Leadership,
    VoiceCategory::Behavioral,
];

/// Role wordings the emphasis above was written for.
///
/// Matched rather than assumed, because the emphasis is the specification's
/// list for one kind of role. A role this does not recognise gets no weighting
/// at all — an ordering built from a guess about what a role wants is worse
/// than one built from measurements alone, and the plan still has those.
const ENGINEERING_ROLES: &[&str] = &[
    "engineer",
    "engineering",
    "architect",
    "developer",
    "programmer",
    "sre",
    "devops",
    "platform",
    "backend",
    "back-end",
    "full stack",
    "full-stack",
    "tech lead",
    "technical lead",
];

/// Build the session to run next.
///
/// `pace` is the candidate's own measured pace, when the profile has one. The
/// estimate uses it rather than a constant because "twenty minutes" means
/// something different for somebody whose answers run ninety seconds than for
/// somebody whose run three minutes, and the profile already knows which.
///
/// `drift` is what [`crate::voice::drift`] made of the profile. It changes one
/// thing and only one: a plan that would otherwise be empty because every
/// category is already usable becomes a refresh, described in [`refresh`].
/// Nothing about the ordinary ordering moves, because drift is a fact about the
/// profile as a whole and says nothing about which subject to ask about.
pub fn build(
    progress: &[CategoryProgress],
    role: Option<&str>,
    pace: Option<SpeechPace>,
    drift: Option<DriftState>,
    config: &ReadinessConfig,
    now_ms: u64,
) -> TrainingPlan {
    let role = role
        .map(str::trim)
        .filter(|role| !role.is_empty())
        .map(str::to_owned);
    let emphasised = role.as_deref().is_some_and(is_engineering_role);

    // Ordered by how much attention each category needs: its readiness, lifted
    // by staleness and by the role. Ties fall back to the declaration order of
    // `VoiceCategory`, so the same measurements always produce the same plan.
    let mut ranked: Vec<&CategoryProgress> = progress.iter().collect();
    ranked.sort_by(|left, right| {
        priority(left, emphasised, config)
            .total_cmp(&priority(right, emphasised, config))
            .then_with(|| category_order(left.category()).cmp(&category_order(right.category())))
    });

    let mut items: Vec<TrainingPlanItem> = ranked
        .iter()
        .filter(|entry| entry.readiness.level < PLAN_TARGET_LEVEL)
        .take(config.max_plan_items.max(1))
        .map(|entry| TrainingPlanItem {
            category: entry.category(),
            questions: entry
                .questions_to_reach(PLAN_TARGET_LEVEL, config, now_ms)
                .clamp(1, config.max_plan_questions.max(1)),
            reason: reason_for(entry, emphasised),
        })
        .collect();

    if items.is_empty() && drift == Some(DriftState::UpdateRecommended) {
        items = refresh(progress, config);
    }

    let overall_readiness = super::readiness::overall(progress);
    let projected_readiness = projected(progress, &items, config, now_ms);

    TrainingPlan {
        overall_readiness,
        overall_level: super::readiness::level_for(overall_readiness, config),
        projected_readiness,
        projected_level: super::readiness::level_for(projected_readiness, config),
        estimated_minutes: minutes_for(&items, pace, config),
        role,
        items,
        drift,
    }
}

/// The session to run when the profile has gone out of date but nothing is
/// short of answers.
///
/// One question per category, across as many categories as a plan holds,
/// oldest-trained first. Wide and shallow rather than deep, because what a
/// drifted profile needs is *fresh* samples spread over the kinds of thing this
/// person is asked — six more system-design answers would move one category's
/// coverage and leave the profile still measured mostly from last spring.
///
/// Reported as [`SelectionReason::Staleness`], which is what it is: the
/// category was trained long enough ago that what it taught is no longer true
/// of the speaker. There is no separate drift reason code, because a renderer
/// would have to explain the two in the same sentence.
fn refresh(progress: &[CategoryProgress], config: &ReadinessConfig) -> Vec<TrainingPlanItem> {
    let mut oldest: Vec<&CategoryProgress> = progress.iter().collect();
    oldest.sort_by(|left, right| {
        // Never trained sorts first: it is the oldest evidence there is.
        left.readiness
            .last_trained_at_ms
            .unwrap_or(0)
            .cmp(&right.readiness.last_trained_at_ms.unwrap_or(0))
            .then_with(|| category_order(left.category()).cmp(&category_order(right.category())))
    });

    oldest
        .into_iter()
        .take(config.max_plan_items.max(1))
        .map(|entry| TrainingPlanItem {
            category: entry.category(),
            questions: 1,
            reason: SelectionReason::Staleness,
        })
        .collect()
}

/// Where a category sits in the queue. Lower is sooner.
fn priority(entry: &CategoryProgress, emphasised: bool, config: &ReadinessConfig) -> f32 {
    let mut priority = entry.readiness.readiness;
    if entry.readiness.stale {
        priority -= config.stale_priority_lift;
    }
    if emphasised && ROLE_EMPHASIS.contains(&entry.category()) {
        priority -= config.role_priority_lift;
    }
    priority
}

/// Why this category is in the plan.
///
/// One reason, in the order they actually explain the decision: a stale
/// category is here because it went stale, a repetitive one because it needs
/// different questions, a role-relevant one because of the role, and everything
/// else because it is simply the weakest thing left.
fn reason_for(entry: &CategoryProgress, emphasised: bool) -> SelectionReason {
    if entry.readiness.stale {
        return SelectionReason::Staleness;
    }
    if entry.readiness.shortfall == Some(Shortfall::TooSimilar) {
        return SelectionReason::Diversity;
    }
    if emphasised && ROLE_EMPHASIS.contains(&entry.category()) {
        return SelectionReason::RoleTarget;
    }
    SelectionReason::WeakestCategory
}

/// The readiness this plan would leave behind, on the same formula.
fn projected(
    progress: &[CategoryProgress],
    items: &[TrainingPlanItem],
    config: &ReadinessConfig,
    now_ms: u64,
) -> f32 {
    if progress.is_empty() {
        return 0.0;
    }
    let total: f32 = progress
        .iter()
        .map(|entry| {
            items
                .iter()
                .find(|item| item.category == entry.category())
                .map_or(entry.readiness.readiness, |item| {
                    entry.projected(item.questions, config, now_ms)
                })
        })
        .sum();
    (total / progress.len() as f32).clamp(0.0, 1.0)
}

/// Roughly how long this would take.
///
/// From the candidate's own measured answer duration when there is one —
/// `typical_answer_ms` already runs from the question to the last word, so it
/// covers the thinking as well as the talking. Rounded up, and never zero for a
/// plan that has anything in it: "0 minutes" reads as a bug.
fn minutes_for(
    items: &[TrainingPlanItem],
    pace: Option<SpeechPace>,
    config: &ReadinessConfig,
) -> u32 {
    let questions: u64 = items.iter().map(|item| item.questions as u64).sum();
    if questions == 0 {
        return 0;
    }
    let each_ms = pace
        .filter(|pace| pace.is_sound() && pace.typical_answer_ms > 0)
        .map_or_else(
            || u64::from(config.default_answer_seconds) * 1_000,
            |pace| pace.typical_answer_ms,
        );

    let minutes = questions.saturating_mul(each_ms).div_ceil(60_000).max(1);
    u32::try_from(minutes).unwrap_or(u32::MAX)
}

fn is_engineering_role(role: &str) -> bool {
    let lowered = role.to_lowercase();
    ENGINEERING_ROLES
        .iter()
        .any(|wanted| lowered.contains(wanted))
}

/// A category's position in `VoiceCategory::ALL`, for a stable tie-break.
fn category_order(category: VoiceCategory) -> usize {
    VoiceCategory::ALL
        .iter()
        .position(|known| *known == category)
        .unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::VoiceConfig;
    use crate::training::kinds::CaptureKind;
    use crate::training::readiness::{assess, fingerprint};
    use crate::training::store::CoverageEntry;
    use crate::voice::CandidateVoiceProfile;

    const DAY_MS: u64 = 86_400_000;
    const NOW: u64 = 1_800_000_000_000;

    fn config() -> ReadinessConfig {
        ReadinessConfig::default()
    }

    fn entry(category: VoiceCategory, question: &str, at_ms: u64) -> CoverageEntry {
        CoverageEntry {
            question_fingerprint: fingerprint(question),
            question: question.to_owned(),
            category,
            pair_id: None,
            difficulty: 3,
            at_ms,
            words: 80,
            confidence: 1.0,
            usable: true,
            capture_kind: CaptureKind::Interview,
        }
    }

    fn answers(category: VoiceCategory, count: usize, at_ms: u64) -> Vec<CoverageEntry> {
        (0..count)
            .map(|index| entry(category, &format!("{category} question {index}"), at_ms))
            .collect()
    }

    fn progress(coverage: &[CoverageEntry], now_ms: u64) -> Vec<CategoryProgress> {
        assess(
            coverage,
            &CandidateVoiceProfile::default(),
            &VoiceConfig::default(),
            &config(),
            now_ms,
        )
    }

    #[test]
    fn the_weakest_category_comes_first() {
        // Everything trained but one, and the one that is not is what the
        // session opens with.
        let mut coverage = Vec::new();
        for category in VoiceCategory::ALL {
            if *category == VoiceCategory::Leadership {
                continue;
            }
            coverage.extend(answers(*category, config().target_samples, NOW));
        }
        coverage.extend(answers(VoiceCategory::Leadership, 1, NOW));

        let plan = build(&progress(&coverage, NOW), None, None, None, &config(), NOW);

        assert_eq!(
            plan.items.first().map(|item| item.category),
            Some(VoiceCategory::Leadership)
        );
        assert_eq!(
            plan.items[0].reason,
            SelectionReason::WeakestCategory,
            "nothing else explains it"
        );
        assert!(plan.items[0].questions > 0);
        assert!(plan.role.is_none());
    }

    #[test]
    fn a_stale_category_is_pulled_forward_past_a_stronger_one() {
        // The property staleness exists for. Career has fewer answers and is
        // fresh; Leadership has a full set and nobody has touched it since the
        // spring — and the plan opens with Leadership. Every other category is
        // filled in so that the two being compared are the two in the plan.
        let later = NOW + 200 * DAY_MS;
        let mut coverage = Vec::new();
        for category in VoiceCategory::ALL {
            if matches!(category, VoiceCategory::Leadership | VoiceCategory::Career) {
                continue;
            }
            coverage.extend(answers(*category, config().target_samples, later));
        }
        coverage.extend(answers(
            VoiceCategory::Leadership,
            config().target_samples,
            NOW,
        ));
        coverage.extend(answers(VoiceCategory::Career, 2, later));

        let fresh = build(&progress(&coverage, NOW), None, None, None, &config(), NOW);
        assert_ne!(
            fresh.items.first().map(|item| item.category),
            Some(VoiceCategory::Leadership),
            "a full, fresh category is not what a session should open with"
        );

        let plan = build(
            &progress(&coverage, later),
            None,
            None,
            None,
            &config(),
            later,
        );
        let leadership = plan
            .items
            .iter()
            .position(|item| item.category == VoiceCategory::Leadership)
            .expect("a stale category is in the plan");
        let career = plan
            .items
            .iter()
            .position(|item| item.category == VoiceCategory::Career)
            .expect("a thin category is in the plan");

        assert!(
            leadership < career,
            "the stale category is pulled ahead of the merely thin one"
        );
        assert_eq!(plan.items[leadership].reason, SelectionReason::Staleness);
    }

    #[test]
    fn a_named_role_lifts_the_categories_that_role_leans_on() {
        // Specification §13 phase D. Two equally untrained categories, one the
        // role cares about and one it does not.
        let coverage = Vec::new();
        let progress = progress(&coverage, NOW);

        let neutral = build(&progress, None, None, None, &config(), NOW);
        let engineering = build(
            &progress,
            Some("Senior software engineer / architect"),
            None,
            None,
            &config(),
            NOW,
        );

        assert_eq!(
            engineering.role.as_deref(),
            Some("Senior software engineer / architect")
        );
        assert!(
            engineering
                .items
                .iter()
                .all(|item| ROLE_EMPHASIS.contains(&item.category)),
            "every item is one the role actually asks about: {:?}",
            engineering.items
        );
        assert!(engineering
            .items
            .iter()
            .any(|item| item.reason == SelectionReason::RoleTarget));
        assert_ne!(
            neutral.items, engineering.items,
            "naming a role has to change something"
        );

        // A role this does not recognise weights nothing rather than guessing.
        let unknown = build(&progress, Some("Head of Legal"), None, None, &config(), NOW);
        assert_eq!(unknown.items, neutral.items);
        assert!(unknown
            .items
            .iter()
            .all(|item| item.reason != SelectionReason::RoleTarget));
    }

    #[test]
    fn a_repetitive_category_is_asked_for_different_questions() {
        // Everything else finished, and one category that has been asked the
        // same thing six times — which is the case §7 step 3 warns about, and
        // which a sample count on its own would call complete.
        let mut coverage = Vec::new();
        for category in VoiceCategory::ALL {
            if *category == VoiceCategory::Career {
                continue;
            }
            coverage.extend(answers(*category, config().target_samples, NOW));
        }
        coverage.extend((0..6).map(|_| entry(VoiceCategory::Career, "Why are you looking?", NOW)));
        let plan = build(&progress(&coverage, NOW), None, None, None, &config(), NOW);

        let career = plan
            .items
            .iter()
            .find(|item| item.category == VoiceCategory::Career)
            .expect("a category answering one question is not finished");
        assert_eq!(career.reason, SelectionReason::Diversity);
    }

    #[test]
    fn the_projection_is_the_same_formula_with_the_answers_added() {
        // Not a promise, and not a second model: carrying out the plan has to
        // produce the readiness the plan projected.
        let coverage = answers(VoiceCategory::Behavioral, 2, NOW);
        let plan = build(&progress(&coverage, NOW), None, None, None, &config(), NOW);

        assert!(plan.projected_readiness > plan.overall_readiness);
        assert!(plan.projected_readiness <= 1.0);

        let mut carried_out = coverage.clone();
        for item in &plan.items {
            for index in 0..item.questions {
                carried_out.push(entry(
                    item.category,
                    &format!("planned {} {index}", item.category),
                    NOW,
                ));
            }
        }
        let after = super::super::readiness::overall(&progress(&carried_out, NOW));
        assert!(
            (after - plan.projected_readiness).abs() < 0.02,
            "projected {} and got {after}",
            plan.projected_readiness
        );
    }

    #[test]
    fn a_finished_profile_is_planned_no_further_work() {
        let mut coverage = Vec::new();
        for category in VoiceCategory::ALL {
            coverage.extend(answers(*category, config().target_samples, NOW));
        }
        let plan = build(&progress(&coverage, NOW), None, None, None, &config(), NOW);

        assert!(plan.items.is_empty(), "there is nothing left to ask for");
        assert_eq!(plan.estimated_minutes, 0);
        assert!((plan.overall_readiness - 1.0).abs() < 1e-5);
        assert!((plan.projected_readiness - plan.overall_readiness).abs() < 1e-5);
    }

    #[test]
    fn the_estimate_uses_the_candidates_own_answer_duration_when_there_is_one() {
        let coverage = answers(VoiceCategory::Behavioral, 1, NOW);
        let progress = progress(&coverage, NOW);

        let assumed = build(&progress, None, None, None, &config(), NOW);
        let measured = build(
            &progress,
            None,
            Some(SpeechPace {
                words_per_minute: 140.0,
                pause_frequency_per_minute: 4.0,
                mean_pause_ms: 600,
                // Three minutes an answer: twice the assumed ninety seconds.
                typical_answer_ms: 180_000,
                turn_taking_delay_ms: 900,
                samples: 6,
            }),
            None,
            &config(),
            NOW,
        );

        assert!(assumed.estimated_minutes > 0);
        assert!(
            measured.estimated_minutes > assumed.estimated_minutes,
            "somebody who takes three minutes an answer is not booked for ninety seconds"
        );

        // A pace that is not a measurement is not used as one.
        let unsound = build(
            &progress,
            None,
            Some(SpeechPace {
                words_per_minute: 0.0,
                pause_frequency_per_minute: 0.0,
                mean_pause_ms: 0,
                typical_answer_ms: 0,
                turn_taking_delay_ms: 0,
                samples: 0,
            }),
            None,
            &config(),
            NOW,
        );
        assert_eq!(unsound.estimated_minutes, assumed.estimated_minutes);
    }

    #[test]
    fn a_drifted_profile_is_a_reason_to_train_when_nothing_else_is() {
        // Everything trained past the target, so the ordinary plan is empty and
        // the panel would say there is nothing to do. Specification §9.8 is
        // exactly the case where that is wrong: the categories are covered and
        // the profile no longer sounds like the person.
        let mut coverage = Vec::new();
        for category in VoiceCategory::ALL {
            coverage.extend(answers(*category, config().target_samples * 2, NOW));
        }
        let progress = progress(&coverage, NOW);

        let settled = build(
            &progress,
            None,
            None,
            Some(DriftState::Stable),
            &config(),
            NOW,
        );
        assert!(
            settled.items.is_empty(),
            "nothing is short of answers: {settled:?}"
        );

        let drifted = build(
            &progress,
            None,
            None,
            Some(DriftState::UpdateRecommended),
            &config(),
            NOW,
        );

        assert!(!drifted.items.is_empty(), "drift is a reason to train");
        assert_eq!(drifted.drift, Some(DriftState::UpdateRecommended));
        assert!(
            drifted
                .items
                .iter()
                .all(|item| item.questions == 1 && item.reason == SelectionReason::Staleness),
            "a refresh is wide and shallow: {:?}",
            drifted.items
        );
        assert!(drifted.estimated_minutes > 0);
    }

    #[test]
    fn minor_drift_does_not_manufacture_a_session() {
        // The early warning is shown and not acted on. A plan invented for
        // every wobble would be a plan nobody believes.
        let mut coverage = Vec::new();
        for category in VoiceCategory::ALL {
            coverage.extend(answers(*category, config().target_samples * 2, NOW));
        }
        let plan = build(
            &progress(&coverage, NOW),
            None,
            None,
            Some(DriftState::MinorDrift),
            &config(),
            NOW,
        );

        assert!(plan.items.is_empty());
        assert_eq!(plan.drift, Some(DriftState::MinorDrift));
    }

    #[test]
    fn a_plan_is_capped_at_a_sitting() {
        let plan = build(&progress(&[], NOW), None, None, None, &config(), NOW);
        assert_eq!(plan.items.len(), config().max_plan_items);
        for item in &plan.items {
            assert!(item.questions >= 1);
            assert!(item.questions <= config().max_plan_questions);
        }
    }
}
