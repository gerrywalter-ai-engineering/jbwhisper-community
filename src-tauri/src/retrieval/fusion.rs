//! Combining lexical and semantic results.
//!
//! Two searches answer different questions. FTS5 finds the note that says
//! `AUDCLNT_STREAMFLAGS_LOOPBACK`; vector search finds the note about "capturing
//! what the speakers are playing" when the query said "system audio". Neither
//! subsumes the other, and picking one loses real answers.
//!
//! Reciprocal rank fusion merges them using *rank* rather than score, which is
//! the point: BM25 and cosine similarity are not on the same scale and never
//! will be, so any attempt to weigh them numerically is arbitrary. Agreement
//! between the two lists is what RRF rewards, and agreement is the signal.
//!
//! What comes out is a *candidate pool*, not an answer. Fused rank is never
//! treated as semantic relevance — that judgement belongs to the model in
//! phase 9.

use std::collections::HashMap;

use serde::Serialize;

use crate::vault::ScoredChunk;

/// Where a candidate came from, kept so the judge and the diagnostics can see
/// whether both searches agreed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Retriever {
    Lexical,
    Semantic,
    /// Both found it. The strongest signal available before a model reads it.
    Both,
}

/// A chunk in the candidate pool.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub id: String,
    pub path: String,
    pub heading_path: Vec<String>,
    pub text: String,
    pub modified_at: String,
    /// Rank in the lexical list, 1-based.
    pub lexical_rank: Option<usize>,
    pub semantic_rank: Option<usize>,
    pub lexical_score: Option<f64>,
    pub semantic_score: Option<f64>,
    /// Reciprocal rank fusion score. Ordering only; it has no absolute meaning.
    pub fused_score: f64,
    pub retriever: Retriever,
}

impl Candidate {
    pub fn heading_trail(&self) -> String {
        self.heading_path.join(" > ")
    }
}

/// Merge two ranked lists.
///
/// `k` damps the difference between adjacent ranks; the conventional 60 means
/// the gap between first and second place matters, and the gap between
/// twentieth and twenty-first barely does.
pub fn reciprocal_rank_fusion(
    lexical: &[ScoredChunk],
    semantic: &[ScoredChunk],
    k: u32,
    limit: usize,
) -> Vec<Candidate> {
    let k = f64::from(k.max(1));
    let mut pool: HashMap<String, Candidate> = HashMap::new();

    for (index, hit) in lexical.iter().enumerate() {
        let rank = index + 1;
        let entry = pool.entry(hit.id.clone()).or_insert_with(|| Candidate {
            id: hit.id.clone(),
            path: hit.path.clone(),
            heading_path: hit.heading_path.clone(),
            text: hit.text.clone(),
            modified_at: hit.modified_at.clone(),
            lexical_rank: None,
            semantic_rank: None,
            lexical_score: None,
            semantic_score: None,
            fused_score: 0.0,
            retriever: Retriever::Lexical,
        });
        entry.lexical_rank = Some(rank);
        entry.lexical_score = Some(hit.score);
        entry.fused_score += 1.0 / (k + rank as f64);
    }

    for (index, hit) in semantic.iter().enumerate() {
        let rank = index + 1;
        let entry = pool.entry(hit.id.clone()).or_insert_with(|| Candidate {
            id: hit.id.clone(),
            path: hit.path.clone(),
            heading_path: hit.heading_path.clone(),
            text: hit.text.clone(),
            modified_at: hit.modified_at.clone(),
            lexical_rank: None,
            semantic_rank: None,
            lexical_score: None,
            semantic_score: None,
            fused_score: 0.0,
            retriever: Retriever::Semantic,
        });
        entry.semantic_rank = Some(rank);
        entry.semantic_score = Some(hit.score);
        entry.fused_score += 1.0 / (k + rank as f64);
        if entry.lexical_rank.is_some() {
            entry.retriever = Retriever::Both;
        }
    }

    let mut candidates: Vec<Candidate> = pool.into_values().collect();
    candidates.sort_by(|a, b| {
        b.fused_score
            .total_cmp(&a.fused_score)
            // Ties broken by identifier so the order is stable across runs;
            // an unstable pool makes a flaky judge look like a flaky model.
            .then_with(|| a.id.cmp(&b.id))
    });
    candidates.truncate(limit);
    candidates
}

/// Merge several already-fused pools, one per query.
///
/// A chunk found by two different phrasings keeps the better score rather than
/// the sum: it is one piece of evidence, and adding scores would let a model
/// inflate a weak chunk by asking the same thing three ways.
pub fn merge_pools(pools: Vec<Vec<Candidate>>, limit: usize) -> Vec<Candidate> {
    let mut merged: HashMap<String, Candidate> = HashMap::new();

    for pool in pools {
        for candidate in pool {
            merged
                .entry(candidate.id.clone())
                .and_modify(|existing| {
                    if candidate.fused_score > existing.fused_score {
                        existing.fused_score = candidate.fused_score;
                    }
                    // Agreement found by any phrasing is still agreement.
                    if candidate.retriever == Retriever::Both {
                        existing.retriever = Retriever::Both;
                    }
                })
                .or_insert(candidate);
        }
    }

    let mut candidates: Vec<Candidate> = merged.into_values().collect();
    candidates.sort_by(|a, b| {
        b.fused_score
            .total_cmp(&a.fused_score)
            .then_with(|| a.id.cmp(&b.id))
    });
    candidates.truncate(limit);
    candidates
}

/// How much a matching trained answer is preferred over an ordinary note.
///
/// A nudge, not an override. Reciprocal-rank fusion puts adjacent ranks within
/// roughly a hundredth of each other, so this is enough to lift a trained answer
/// past a note it was already competing with, and nowhere near enough to lift it
/// past one that genuinely answers the question better.
///
/// That balance is the requirement: prefer the trained answer when a future
/// question closely matches it, and still let the model combine vault knowledge
/// with what it knows generally. A filter would satisfy the first half and
/// destroy the second.
const TRAINED_ANSWER_BONUS: f64 = 0.01;
/// How much of the question's wording a trained answer must share to be preferred.
///
/// Deliberately high. The point is "this is the same question, asked again", not
/// "this is roughly the same topic" — and a trained answer promoted for a
/// question it does not actually answer is worse than no preference at all.
const TRAINED_ANSWER_OVERLAP: f64 = 0.6;

/// Prefer a trained answer that matches the question being asked.
///
/// Applied after fusion and before the judge sees the pool, so the judge still
/// makes the final call on every candidate — this only changes what order they
/// arrive in.
pub fn prefer_trained_answers(question: &str, candidates: &mut [Candidate]) {
    let asked = crate::answer::supervisor::normalize_question(question);
    if asked.is_empty() {
        return;
    }
    let asked_words: std::collections::HashSet<&str> = asked.split_whitespace().collect();
    if asked_words.is_empty() {
        return;
    }

    for candidate in candidates.iter_mut() {
        if !crate::context::is_trained_answer(&candidate.path) {
            continue;
        }
        // The trained question is the note's own heading trail or its text; both
        // carry the question's wording, and matching against the chunk text is
        // what works for a chunk taken from the middle of the note.
        let chunk = crate::answer::supervisor::normalize_question(&candidate.text);
        let chunk_words: std::collections::HashSet<&str> = chunk.split_whitespace().collect();
        if chunk_words.is_empty() {
            continue;
        }
        let shared = asked_words.intersection(&chunk_words).count();
        let overlap = shared as f64 / asked_words.len() as f64;
        if overlap >= TRAINED_ANSWER_OVERLAP {
            candidate.fused_score += TRAINED_ANSWER_BONUS;
        }
    }

    candidates.sort_by(|a, b| {
        b.fused_score
            .total_cmp(&a.fused_score)
            .then_with(|| a.id.cmp(&b.id))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(id: &str, score: f64) -> ScoredChunk {
        ScoredChunk {
            id: id.to_owned(),
            path: format!("{id}.md"),
            heading_path: vec!["Section".to_owned()],
            text: format!("text of {id}"),
            modified_at: "t".to_owned(),
            score,
        }
    }

    fn at_path(id: &str, path: &str, text: &str, fused_score: f64) -> Candidate {
        Candidate {
            id: id.to_owned(),
            path: path.to_owned(),
            heading_path: vec!["Question".to_owned()],
            text: text.to_owned(),
            modified_at: "t".to_owned(),
            lexical_rank: Some(1),
            semantic_rank: None,
            lexical_score: Some(1.0),
            semantic_score: None,
            fused_score,
            retriever: Retriever::Lexical,
        }
    }

    #[test]
    fn an_answer_the_candidate_already_gave_is_preferred_over_a_note_that_mentions_it() {
        // The requirement: prefer the trained vault answer when a future
        // question closely matches it.
        let question = "How did you cut the tail latency?";
        let mut candidates = vec![
            at_path(
                "ordinary",
                "Projects/Alpha.md",
                "The tail latency work is described elsewhere.",
                0.0160,
            ),
            at_path(
                "trained",
                &format!(
                    "{}/Performance/Answer.md",
                    crate::context::TRAINED_ANSWERS_FOLDER
                ),
                "How did you cut the tail latency? We replaced the allocator.",
                0.0155,
            ),
        ];

        prefer_trained_answers(question, &mut candidates);
        assert_eq!(
            candidates[0].id, "trained",
            "the answer they actually gave should come first"
        );
    }

    #[test]
    fn a_clearly_better_ordinary_note_still_wins() {
        // A nudge, not an override. A trained answer must not displace a note
        // that genuinely answers the question better, or the preference becomes
        // a way of burying the candidate's own written record.
        let question = "How did you cut the tail latency?";
        let mut candidates = vec![
            at_path(
                "ordinary",
                "Projects/Alpha.md",
                "How did you cut the tail latency — the allocator work, in full.",
                0.0500,
            ),
            at_path(
                "trained",
                &format!(
                    "{}/Performance/Answer.md",
                    crate::context::TRAINED_ANSWERS_FOLDER
                ),
                "How did you cut the tail latency? We replaced the allocator.",
                0.0155,
            ),
        ];

        prefer_trained_answers(question, &mut candidates);
        assert_eq!(candidates[0].id, "ordinary");
    }

    #[test]
    fn a_trained_answer_to_a_different_question_is_not_promoted() {
        // Promoting a trained answer for a question it does not answer is worse
        // than having no preference at all.
        let question = "How did you cut the tail latency?";
        let mut candidates = vec![
            at_path("ordinary", "Projects/Alpha.md", "Latency notes.", 0.0160),
            at_path(
                "trained",
                &format!(
                    "{}/Leadership/Answer.md",
                    crate::context::TRAINED_ANSWERS_FOLDER
                ),
                "How big was the team you led and how did you split the work?",
                0.0155,
            ),
        ];

        prefer_trained_answers(question, &mut candidates);
        assert_eq!(candidates[0].id, "ordinary");
    }

    #[test]
    fn a_generated_answer_is_never_promoted_by_the_trained_preference() {
        // The preference is for what the candidate said, never for what this
        // application said. Boosting a generated answer would make an invention
        // the first thing the judge sees.
        let question = "How did you cut the tail latency?";
        let mut candidates = vec![
            at_path("ordinary", "Projects/Alpha.md", "Latency notes.", 0.0160),
            at_path(
                "generated",
                &format!(
                    "{}/Performance/Answer.md",
                    crate::context::GENERATED_ANSWERS_FOLDER
                ),
                "How did you cut the tail latency? We replaced the allocator.",
                0.0155,
            ),
        ];

        prefer_trained_answers(question, &mut candidates);
        assert_eq!(candidates[0].id, "ordinary");
    }

    #[test]
    fn preferring_trained_answers_copes_with_nothing_to_prefer() {
        let mut empty: Vec<Candidate> = Vec::new();
        prefer_trained_answers("How did you cut the tail latency?", &mut empty);
        assert!(empty.is_empty());

        let mut candidates = vec![at_path("a", "Projects/Alpha.md", "text", 0.01)];
        prefer_trained_answers("   ", &mut candidates);
        assert!(
            (candidates[0].fused_score - 0.01).abs() < f64::EPSILON,
            "no question, no preference"
        );
    }

    #[test]
    fn a_chunk_both_searches_found_outranks_one_only_either_found() {
        // The whole reason for fusing: agreement is the signal.
        let lexical = vec![chunk("a", 9.0), chunk("b", 8.0)];
        let semantic = vec![chunk("c", 0.9), chunk("a", 0.8)];

        let fused = reciprocal_rank_fusion(&lexical, &semantic, 60, 10);

        assert_eq!(fused[0].id, "a");
        assert_eq!(fused[0].retriever, Retriever::Both);
        assert!(fused[0].fused_score > fused[1].fused_score);
    }

    #[test]
    fn each_search_contributes_results_the_other_missed() {
        let lexical = vec![chunk("only_lexical", 9.0)];
        let semantic = vec![chunk("only_semantic", 0.9)];

        let fused = reciprocal_rank_fusion(&lexical, &semantic, 60, 10);

        let ids: Vec<&str> = fused.iter().map(|c| c.id.as_str()).collect();
        assert!(ids.contains(&"only_lexical"));
        assert!(ids.contains(&"only_semantic"));
    }

    #[test]
    fn ranks_and_scores_from_both_sides_are_kept() {
        let fused = reciprocal_rank_fusion(&[chunk("a", 9.0)], &[chunk("a", 0.8)], 60, 10);

        assert_eq!(fused[0].lexical_rank, Some(1));
        assert_eq!(fused[0].semantic_rank, Some(1));
        assert_eq!(fused[0].lexical_score, Some(9.0));
        assert_eq!(fused[0].semantic_score, Some(0.8));
    }

    #[test]
    fn a_result_only_one_search_found_reports_that_retriever() {
        let fused = reciprocal_rank_fusion(&[chunk("a", 1.0)], &[], 60, 10);
        assert_eq!(fused[0].retriever, Retriever::Lexical);
        assert_eq!(fused[0].semantic_rank, None);

        let fused = reciprocal_rank_fusion(&[], &[chunk("a", 1.0)], 60, 10);
        assert_eq!(fused[0].retriever, Retriever::Semantic);
        assert_eq!(fused[0].lexical_rank, None);
    }

    #[test]
    fn fusion_uses_rank_not_score_so_incomparable_scales_do_not_matter() {
        // BM25 runs to double digits and cosine never exceeds 1. If scores were
        // weighed directly, the lexical list would always win.
        let lexical = vec![chunk("lex", 42.0)];
        let semantic = vec![chunk("sem", 0.99)];

        let fused = reciprocal_rank_fusion(&lexical, &semantic, 60, 10);

        assert!(
            (fused[0].fused_score - fused[1].fused_score).abs() < 1e-9,
            "equal ranks should fuse to equal scores regardless of scale"
        );
    }

    #[test]
    fn earlier_ranks_score_higher() {
        let lexical = vec![
            chunk("first", 9.0),
            chunk("second", 8.0),
            chunk("third", 7.0),
        ];
        let fused = reciprocal_rank_fusion(&lexical, &[], 60, 10);

        assert_eq!(fused[0].id, "first");
        assert_eq!(fused[1].id, "second");
        assert_eq!(fused[2].id, "third");
    }

    #[test]
    fn the_pool_is_capped() {
        let lexical: Vec<_> = (0..50).map(|i| chunk(&format!("c{i:02}"), 1.0)).collect();
        assert_eq!(reciprocal_rank_fusion(&lexical, &[], 60, 8).len(), 8);
    }

    #[test]
    fn ordering_is_stable_across_runs() {
        // An unstable pool makes a flaky judge look like a flaky model.
        let lexical = vec![chunk("b", 1.0), chunk("a", 1.0)];
        let first = reciprocal_rank_fusion(&lexical, &[], 60, 10);
        let second = reciprocal_rank_fusion(&lexical, &[], 60, 10);

        let ids = |pool: &[Candidate]| pool.iter().map(|c| c.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(&first), ids(&second));
    }

    #[test]
    fn two_empty_lists_fuse_to_nothing() {
        assert!(reciprocal_rank_fusion(&[], &[], 60, 10).is_empty());
    }

    #[test]
    fn a_zero_k_does_not_divide_by_zero() {
        let fused = reciprocal_rank_fusion(&[chunk("a", 1.0)], &[], 0, 10);
        assert!(fused[0].fused_score.is_finite());
    }

    #[test]
    fn merging_pools_keeps_the_better_score_rather_than_summing() {
        // Summing would let a model inflate a weak chunk by asking the same
        // thing three ways.
        let strong = reciprocal_rank_fusion(&[chunk("a", 1.0)], &[], 60, 10);
        let weak = reciprocal_rank_fusion(&[chunk("z", 1.0), chunk("a", 1.0)], &[], 60, 10);

        let merged = merge_pools(vec![strong.clone(), weak], 10);
        let a = merged.iter().find(|c| c.id == "a").expect("present");

        assert!((a.fused_score - strong[0].fused_score).abs() < 1e-9);
    }

    #[test]
    fn merging_keeps_agreement_found_by_any_phrasing() {
        let agreed = reciprocal_rank_fusion(&[chunk("a", 1.0)], &[chunk("a", 1.0)], 60, 10);
        let lexical_only = reciprocal_rank_fusion(&[chunk("a", 1.0)], &[], 60, 10);

        let merged = merge_pools(vec![lexical_only, agreed], 10);
        assert_eq!(merged[0].retriever, Retriever::Both);
    }

    #[test]
    fn merging_deduplicates() {
        let pool = reciprocal_rank_fusion(&[chunk("a", 1.0)], &[], 60, 10);
        let merged = merge_pools(vec![pool.clone(), pool.clone(), pool], 10);
        assert_eq!(merged.len(), 1);
    }

    #[test]
    fn merging_nothing_yields_nothing() {
        assert!(merge_pools(Vec::new(), 10).is_empty());
        assert!(merge_pools(vec![Vec::new()], 10).is_empty());
    }
}
