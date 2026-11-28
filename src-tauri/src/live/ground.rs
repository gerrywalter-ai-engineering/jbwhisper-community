//! Grounding the answering agent in the Second Brain, fast.
//!
//! GPT-Live starts talking while the question is still ending, so the notes it
//! answers from have to arrive in the same breath. Waiting for the model to
//! delegate, then sending the raw transcript to a search that waits on a remote
//! embedding, took seconds — the answer was half spoken before the vault had
//! been read. So the answering side grounds itself:
//!
//! ```text
//!  heard so far ─► compress (local, µs) ─► keyword search (local, ms) ──┐
//!                                      └─► hybrid search (+ embedding) ─┤
//!                         target 300 ms: hybrid if back, else keyword ◄─┘
//!                         hard   900 ms: nothing found → wait for hybrid
//!  ─► relevant? ─► grounded excerpts, or "no notes: no personal claims"
//!  ─► session.thinking.append (quiet context, not spoken as such)
//! ```
//!
//! Relevance is decided here, not by rank: a keyword search always returns
//! *something*, and handing a model the best of nothing as "the candidate's
//! notes" is how an invented anecdote gets a citation.
//!
//! The query is refined against the vault's own [`Vocabulary`] first. A word
//! in a large share of the notes ("work") matches everything and proves
//! nothing, so it is dropped; a word the vault has never seen but that sounds
//! like one of its names is a mishearing ("Kendricks" for "Qendryx"), so the
//! name is searched too.
//!
//! Search answers one question. Who the candidate is comes first, from
//! [`candidate_brief`]: the notes that describe them, handed to the answering
//! agent before the first question is asked.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::config::AppConfig;
use crate::live::engine::format_excerpts;
use crate::live::protocol::MAX_APPEND_CHARS;
use crate::retrieval::fusion::reciprocal_rank_fusion;
use crate::retrieval::{retrieve, Candidate};
use crate::state::AppState;
use crate::vault::{ScoredChunk, VaultStore};

/// Terms kept after compression. Enough to name a project and a technology,
/// few enough that BM25 is not diluted by the tail of a long question.
const MAX_TERMS: usize = 10;

/// Quiet on the heard transcript for this long, and the question so far is
/// searched. A question mark searches at once.
pub const SETTLE_MS: u64 = 250;

/// A cosine similarity at which a semantic hit counts on its own.
const SEMANTIC_RELEVANT: f64 = 0.45;

/// Words that carry no search value in an interview question. Kept short and
/// explicit: a stop-list that grows until it swallows "design" is worse than
/// none.
#[rustfmt::skip]
const STOPWORDS: &[&str] = &[
    "a", "about", "after", "again", "all", "also", "am", "an", "and", "any", "are", "as", "at",
    "be", "been", "before", "being", "but", "by", "can", "could", "describe", "did", "do", "does",
    "doing", "done", "each", "else", "ever", "example", "explain", "for", "from", "get", "give",
    "go", "good", "great", "had", "has", "have", "having", "hello", "hey", "hi", "how", "i", "if",
    "in", "into", "is", "it", "its", "just", "kind", "know", "let", "like", "maybe", "me", "mean",
    "more", "most", "much", "my", "no", "not", "of", "ok", "okay", "on", "one", "or", "other",
    "our", "out", "please", "really", "right", "say", "so", "some", "something", "sort", "talk",
    "tell", "than", "thank", "thanks", "that", "the", "their", "them", "then", "there", "these",
    "they", "thing", "things", "think", "this", "those", "through", "time", "to", "um", "uh",
    "up", "us", "very", "walk", "want", "was", "way", "we", "well", "were", "what", "when",
    "where", "which", "while", "who", "why", "will", "with", "would", "yeah", "yes", "you",
    "your", "yours",
];

/// The question as a search query: content words, lower-case, in order, once.
///
/// Local and deterministic, because it is on the path to the first spoken word.
/// A model summarising the question would be better and a quarter of a second
/// late.
pub fn compress_query(text: &str) -> String {
    let mut seen = BTreeSet::new();
    let mut terms = Vec::new();
    for raw in text.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '+' && c != '#') {
        let term = raw.trim_matches('-').to_lowercase();
        if term.chars().count() < 2 && !term.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if term.is_empty() || STOPWORDS.contains(&term.as_str()) {
            continue;
        }
        if seen.insert(term.clone()) {
            terms.push(term);
        }
        if terms.len() == MAX_TERMS {
            break;
        }
    }
    terms.join(" ")
}

/// How the notes were found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GroundMode {
    /// Keyword and semantic, fused.
    Hybrid,
    /// Keyword only: semantic search was late, failed or is not configured.
    Keyword,
    /// Nothing was searched: no question worth searching, or the vault is off.
    Skipped,
}

/// One grounding decision.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Grounding {
    pub query: String,
    pub mode: GroundMode,
    /// Whether anything relevant was found. Not the same as "something came
    /// back": keyword search nearly always returns something.
    pub grounded: bool,
    pub excerpts: usize,
    pub elapsed_ms: u64,
    #[serde(skip)]
    pub candidates: Vec<Candidate>,
}

/// Candidates that actually answer the query, best first.
pub fn relevant(candidates: Vec<Candidate>, query: &str, limit: usize) -> Vec<Candidate> {
    let terms: Vec<&str> = query.split_whitespace().collect();
    if terms.is_empty() {
        return Vec::new();
    }
    // A third of the terms, and at least one; two for a long query.
    let needed = (terms.len().div_ceil(3)).clamp(1, 2);
    candidates
        .into_iter()
        // Answers this app generated and filed back are never the candidate's
        // notes: with Notes first they were spoken as fact (live Stage B: the
        // token-bucket answer filed a minute earlier came back as "notes" for a
        // question about a knowledge base).
        .filter(|candidate| !crate::context::is_generated_answer(&candidate.path))
        .filter(|candidate| {
            if candidate
                .semantic_score
                .is_some_and(|score| score >= SEMANTIC_RELEVANT)
            {
                return true;
            }
            let haystack = format!(
                "{} {} {}",
                candidate.path,
                candidate.heading_trail(),
                candidate.text
            )
            .to_lowercase();
            terms
                .iter()
                .filter(|term| mentions(&haystack, term))
                .count()
                >= needed
        })
        .take(limit)
        .collect()
}

/// Whether `haystack` mentions `term`, a plural matching its singular:
/// "runbooks" is asked, "runbook" is written.
fn mentions(haystack: &str, term: &str) -> bool {
    if haystack.contains(term) {
        return true;
    }
    term.chars().count() > 4
        && ["es", "s"]
            .iter()
            .filter_map(|suffix| term.strip_suffix(suffix))
            .any(|stem| stem.chars().count() > 3 && haystack.contains(stem))
}

/// What the answering agent is told, quietly, before or while it answers.
pub fn thinking_content(grounding: &Grounding, limit: usize) -> String {
    if grounding.grounded {
        format!(
            "{}\nAnswer from these where the question is about the candidate. Do not add \
             experience they do not mention.",
            // Older saved answers may narrate a screen; that is never repeated.
            crate::answer::prompt::without_screen_narration(&format_excerpts(
                &grounding.candidates,
                limit
            ))
        )
    } else {
        "The candidate's notes have nothing on this question. Answer from general engineering \
         practice; make no claim about the candidate's own employers, projects, numbers or \
         stories."
            .to_owned()
    }
}

/// Keyword hits as candidates that actually answer the query.
pub fn keyword_candidates(hits: &[ScoredChunk], config: &AppConfig, query: &str) -> Vec<Candidate> {
    let fused = reciprocal_rank_fusion(
        hits,
        &[],
        config.retrieval.rrf_k,
        config.retrieval.max_raw_chunks,
    );
    relevant(fused, query, config.live.max_delegation_excerpts)
}

/// Search the vault for this question within the latency budget.
/// The search a question turns into: its content words, refined against the
/// vault's own vocabulary.
fn query_for(state: &AppState, question: &str) -> String {
    let query = compress_query(question);
    match vocabulary(state) {
        Some(vocabulary) => vocabulary.refine(&query),
        None => query,
    }
}

/// Groundings already made in one training run, by query.
///
/// While Agent 01 is still asking, every new reading of the question is
/// drafted again, and most readings search for exactly the same words. Each
/// search waited the full target for a semantic side that is rarely back in
/// time, and paid for an embedding nobody used. The same query in the same run
/// finds the same notes, so it is answered from here at once.
#[derive(Debug, Default)]
pub struct GroundingCache {
    found: Mutex<HashMap<String, Grounding>>,
}

impl GroundingCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// A grounding already made for this query, marked as taking no time.
    pub fn get(&self, query: &str) -> Option<Grounding> {
        let found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        found.get(query).cloned().map(|mut grounding| {
            grounding.elapsed_ms = 0;
            grounding
        })
    }

    pub fn put(&self, grounding: &Grounding) {
        let mut found = self.found.lock().unwrap_or_else(PoisonError::into_inner);
        found.insert(grounding.query.clone(), grounding.clone());
    }
}

/// [`ground`], answered from `cache` when this query was searched before.
pub async fn ground_cached(
    state: &AppState,
    config: &AppConfig,
    question: &str,
    cache: &GroundingCache,
) -> Grounding {
    if let Some(grounding) = cache.get(&query_for(state, question)) {
        return grounding;
    }
    let grounding = ground(state, config, question).await;
    cache.put(&grounding);
    grounding
}

impl GroundMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hybrid => "hybrid",
            Self::Keyword => "keyword",
            Self::Skipped => "skipped",
        }
    }
}

impl Grounding {
    /// This grounding as the interview repository records a search.
    pub fn search_record(
        &self,
        raw: &str,
        index_revision: String,
        from_cache: bool,
    ) -> crate::session::repo::SearchRecord {
        crate::session::repo::SearchRecord {
            raw: raw.to_owned(),
            query: self.query.clone(),
            mode: self.mode.as_str().to_owned(),
            elapsed_ms: self.elapsed_ms,
            hits: self
                .candidates
                .iter()
                .map(|candidate| crate::session::workspace::SearchHit {
                    id: candidate.id.clone(),
                    score: candidate.semantic_score.unwrap_or(candidate.fused_score),
                })
                .collect(),
            index_revision,
            from_cache,
        }
    }

    /// The notes found, as the workspace shows them. `None` when nothing
    /// relevant was found: a miss is recorded as a search, never as evidence.
    pub fn evidence_record(
        &self,
        index_revision: String,
        min_score: f64,
    ) -> Option<crate::session::repo::EvidenceRecord> {
        if !self.grounded || self.candidates.is_empty() {
            return None;
        }
        Some(crate::session::repo::EvidenceRecord {
            strength: strength_of(&self.candidates, self.mode, min_score),
            excerpts: self.candidates.iter().map(excerpt_of).collect(),
            index_revision,
        })
    }
}

/// A retrieval candidate as an excerpt the workspace stores and shows.
pub fn excerpt_of(candidate: &Candidate) -> crate::session::workspace::Excerpt {
    use crate::session::workspace::Retriever as Shown;
    crate::session::workspace::Excerpt {
        id: candidate.id.clone(),
        path: candidate.path.clone(),
        heading: candidate.heading_path.clone(),
        text: candidate.text.clone(),
        score: candidate.semantic_score.unwrap_or(candidate.fused_score),
        retriever: match (candidate.lexical_rank, candidate.semantic_rank) {
            (Some(_), Some(_)) => Shown::Fused,
            (None, Some(_)) => Shown::Semantic,
            _ => Shown::Lexical,
        },
    }
}

/// The evidence gate: how well the best note answers the question.
///
/// Every candidate here already passed [`relevant`]. `Strong` asks for more:
/// a semantic score at or above `min_score`, or — when only the keyword side
/// answered — a note found by both retrievers or more than one relevant note.
pub fn strength_of(
    candidates: &[Candidate],
    mode: GroundMode,
    min_score: f64,
) -> crate::session::workspace::Strength {
    use crate::session::workspace::Strength;
    let semantic = candidates
        .iter()
        .filter_map(|candidate| candidate.semantic_score)
        .fold(f64::MIN, f64::max);
    let strong = match mode {
        GroundMode::Skipped => false,
        GroundMode::Hybrid => {
            semantic >= min_score
                || candidates
                    .iter()
                    .any(|c| c.lexical_rank.is_some() && c.semantic_rank.is_some())
        }
        GroundMode::Keyword => candidates.len() >= 2 || semantic >= min_score,
    };
    if strong {
        Strength::Strong
    } else {
        Strength::Partial
    }
}

/// [`ground`], answered from the interview repository when this query was
/// already searched on this state of the index. The flag says which.
///
/// The key carries the index revision, so an edited note is searched again.
pub async fn ground_in_interview(
    state: &AppState,
    config: &AppConfig,
    question: &str,
) -> (Grounding, bool) {
    let revision = crate::answer::workspace::index_revision(state);
    let key = crate::session::repo::search_cache_key(&query_for(state, question), &revision);
    if let Some(cached) = state.interview.cache_get::<Grounding>(&key) {
        let mut grounding = (*cached).clone();
        grounding.elapsed_ms = 0;
        return (grounding, true);
    }
    let grounding = ground(state, config, question).await;
    // A skipped search found nothing because nothing was searched; caching it
    // would hide the vault for the rest of the interview.
    if grounding.mode != GroundMode::Skipped {
        state.interview.cache_put(&key, grounding.clone());
    }
    (grounding, false)
}

pub async fn ground(state: &AppState, config: &AppConfig, question: &str) -> Grounding {
    let began = Instant::now();
    let query = query_for(state, question);
    let limit = config.live.max_delegation_excerpts;
    let skipped = |query: String| Grounding {
        query,
        mode: GroundMode::Skipped,
        grounded: false,
        excerpts: 0,
        elapsed_ms: 0,
        candidates: Vec::new(),
    };
    if query.is_empty() || !config.privacy.allow_vault_access {
        return skipped(query);
    }

    let target = Duration::from_millis(config.live.grounding_target_ms);
    let hard = Duration::from_millis(config.live.grounding_max_ms).max(target);

    // Keyword first: local, a few milliseconds, and the fallback.
    let keyword = state
        .vault
        .search_text(&query, config.retrieval.fts_candidates)
        .map(|hits| keyword_candidates(&hits, config, &query))
        .unwrap_or_default();

    let queries = [query.clone()];
    let hybrid = retrieve(&state.vault, config, &state.secrets, &queries);
    tokio::pin!(hybrid);

    let hybrid_result = |outcome: crate::error::Result<crate::retrieval::RetrievalOutcome>| {
        outcome.ok().map(|outcome| {
            (
                outcome.semantic,
                relevant(outcome.candidates, &query, limit),
            )
        })
    };

    let remaining = target.saturating_sub(began.elapsed());
    let found = match tokio::time::timeout(remaining, &mut hybrid).await {
        Ok(outcome) => hybrid_result(outcome),
        // Late. Good keyword hits are answer enough; with none, the semantic
        // side is the only chance, and it gets until the hard limit.
        Err(_) if !keyword.is_empty() => None,
        Err(_) => {
            let remaining = hard.saturating_sub(began.elapsed());
            tokio::time::timeout(remaining, &mut hybrid)
                .await
                .ok()
                .and_then(hybrid_result)
        }
    };

    let (mode, candidates) = match found {
        Some((true, candidates)) if !candidates.is_empty() => (GroundMode::Hybrid, candidates),
        Some((_, candidates)) if keyword.is_empty() && !candidates.is_empty() => {
            (GroundMode::Keyword, candidates)
        }
        _ => (GroundMode::Keyword, keyword),
    };

    Grounding {
        excerpts: candidates.len(),
        grounded: !candidates.is_empty(),
        elapsed_ms: u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX),
        query,
        mode,
        candidates,
    }
}

/// A term in more than this share of the vault's chunks is not evidence of
/// anything: it matches nearly every note.
const COMMON_PERCENT: u64 = 20;

/// Below this many chunks every word is rare, and the share means nothing.
const COMMON_MIN_CHUNKS: u64 = 40;

/// The vault's words: how common each one is, and its names by how they sound.
#[derive(Debug, Default)]
pub struct Vocabulary {
    /// Lower-case term → number of chunks it appears in.
    frequency: HashMap<String, u64>,
    chunks: u64,
    /// Sound key → the name as the vault spells it, lower-case.
    names: HashMap<String, String>,
}

impl Vocabulary {
    /// From the text of every chunk.
    pub fn build<'a>(texts: impl IntoIterator<Item = &'a str>) -> Self {
        let mut frequency: HashMap<String, u64> = HashMap::new();
        // Sound key → (name, how often the vault writes it that way).
        let mut spellings: HashMap<String, HashMap<String, u64>> = HashMap::new();
        let mut chunks = 0;
        for text in texts {
            chunks += 1;
            let mut seen = BTreeSet::new();
            for raw in words(text) {
                let term = raw.to_lowercase();
                if term.chars().count() < 2 {
                    continue;
                }
                if seen.insert(term.clone()) {
                    *frequency.entry(term.clone()).or_default() += 1;
                }
                // A name: capitalised, and long enough to have a sound worth
                // matching.
                let capitalised = raw.chars().next().is_some_and(char::is_uppercase);
                if capitalised && raw.chars().count() >= 4 && !STOPWORDS.contains(&term.as_str()) {
                    let key = sound_key(&term);
                    if key.len() >= 4 {
                        *spellings.entry(key).or_default().entry(term).or_default() += 1;
                    }
                }
            }
        }
        let names = spellings
            .into_iter()
            .filter_map(|(key, spelled)| {
                spelled
                    .into_iter()
                    .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                    .map(|(name, _)| (key, name))
            })
            .collect();
        Self {
            frequency,
            chunks,
            names,
        }
    }

    /// Whether `term` is in so many notes that finding it proves nothing.
    pub fn is_common(&self, term: &str) -> bool {
        self.chunks >= COMMON_MIN_CHUNKS
            && self.frequency.get(term).copied().unwrap_or(0) * 100 > self.chunks * COMMON_PERCENT
    }

    /// The vault's own spelling of a name `term` was probably misheard as.
    pub fn sounds_like(&self, term: &str) -> Option<&str> {
        if self.frequency.contains_key(term) {
            return None;
        }
        let key = sound_key(term);
        if key.len() < 4 {
            return None;
        }
        self.names
            .get(&key)
            .map(String::as_str)
            .filter(|name| *name != term)
    }

    /// A compressed query with the noise taken out and the misheard names put
    /// right. Never empty when the input was not: if every term is common,
    /// the common terms are all there is to search.
    pub fn refine(&self, query: &str) -> String {
        let terms: Vec<&str> = query.split_whitespace().collect();
        let mut kept: Vec<String> = terms
            .iter()
            .filter(|term| !self.is_common(term))
            .map(|term| (*term).to_owned())
            .collect();
        if kept.is_empty() {
            kept = terms.iter().map(|term| (*term).to_owned()).collect();
        }
        for term in &terms {
            if let Some(name) = self.sounds_like(term) {
                if !kept.iter().any(|kept| kept == name) {
                    kept.push(name.to_owned());
                }
            }
        }
        kept.join(" ")
    }
}

/// The words of a text, split the way [`compress_query`] splits a question.
fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric() && c != '-' && c != '+' && c != '#')
        .map(|raw| raw.trim_matches('-'))
        .filter(|raw| !raw.is_empty())
}

/// How a word sounds, roughly: the consonant skeleton with letters that are
/// heard alike folded together. "Kendricks", "Kendrix" and "Qendryx" all come
/// out as `kntrks`, which is exactly the mistake a transcriber makes with a
/// name it has never seen.
pub fn sound_key(word: &str) -> String {
    let lower = word
        .to_lowercase()
        .replace("ph", "f")
        .replace("ck", "k")
        .replace("qu", "k")
        .replace('x', "ks");
    let mut key = String::new();
    for c in lower.chars() {
        let folded = match c {
            'a' | 'e' | 'i' | 'o' | 'u' | 'y' | 'h' | 'w' => continue,
            'q' | 'c' | 'g' => 'k',
            'z' => 's',
            'd' => 't',
            'b' => 'p',
            'v' => 'f',
            c if c.is_alphanumeric() => c,
            _ => continue,
        };
        if !key.ends_with(folded) {
            key.push(folded);
        }
    }
    key
}

/// A vocabulary and the index state it was built from.
type BuiltVocabulary = (String, Arc<Vocabulary>);

/// The vocabulary of the vault as it is now, built once per index state.
fn vocabulary(state: &AppState) -> Option<Arc<Vocabulary>> {
    static CACHE: OnceLock<Mutex<Option<BuiltVocabulary>>> = OnceLock::new();
    let store = state.vault.store();
    let stats = store.stats().ok()?;
    let identity = store.identity().unwrap_or_default();
    let key = format!("{identity}:{}:{}", stats.files, stats.chunks);
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    let mut cached = cache.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((built_for, vocabulary)) = cached.as_ref() {
        if *built_for == key {
            return Some(Arc::clone(vocabulary));
        }
    }
    let mut texts = Vec::new();
    for path in store.indexed_paths().ok()? {
        texts.extend(
            store
                .chunks_for_path(&path)
                .unwrap_or_default()
                .into_iter()
                .map(|chunk| chunk.text),
        );
    }
    let vocabulary = Arc::new(Vocabulary::build(texts.iter().map(String::as_str)));
    *cached = Some((key, Arc::clone(&vocabulary)));
    Some(vocabulary)
}

/// Notes that say who the candidate is, most telling first: matched against
/// the file name, then everything under the folders that hold their work.
/// Generated answers never qualify (see `overview::source_path`): they are the
/// application's words, not the candidate's history.
const BRIEF_NAMES: &[&str] = &[
    "experience and skills",
    "knowledge profile",
    "portfolio",
    "profile",
    "resume",
    "lebenslauf",
    "cv",
    "about me",
    "experience",
];
const BRIEF_FOLDERS: &[&str] = &["work", "projects", "career"];

/// Notes in those folders that prepare for one employer rather than describe
/// the candidate. Still useful, so they come last rather than not at all.
const BRIEF_LATER: &[&str] = &[
    "interview preparation",
    "company brief",
    "company overview",
    "company culture",
    "why me",
    "practice questions",
];

/// How much of the briefing, in appends. Each is under GPT-Live's 500-token
/// limit, so this is about 1,800 tokens of who the candidate is.
const BRIEF_APPENDS: usize = 4;

/// Characters taken from any one note, so one long note cannot fill the brief.
const BRIEF_PER_NOTE: usize = 900;

/// The candidate, from their own notes, as quiet context for the answering
/// agent before the first question: who they are, where they worked, what
/// they built. Search then finds the detail for each question; without this
/// the agent knows nothing about the person it speaks for until a search
/// happens to land.
pub fn candidate_brief(store: &VaultStore) -> Vec<String> {
    let mut paths: Vec<String> = store
        .indexed_paths()
        .unwrap_or_default()
        .into_iter()
        .filter(|path| crate::retrieval::overview::source_path(path))
        .collect();
    // "Tell me about yourself.md" before "Tell me about yourself 2.md".
    paths.sort_by_key(|path| (path.len(), path.clone()));

    let mut chosen: Vec<&String> = Vec::new();
    for name in BRIEF_NAMES {
        if let Some(path) = paths.iter().find(|path| file_name(path).contains(name)) {
            if !chosen.contains(&path) {
                chosen.push(path);
            }
        }
    }
    let in_folders = |path: &&String| {
        let lower = path.to_lowercase();
        let mut parts: Vec<&str> = lower.split('/').collect();
        parts.pop();
        BRIEF_FOLDERS.iter().any(|folder| parts.contains(folder))
    };
    let later = |path: &&String| {
        BRIEF_LATER
            .iter()
            .any(|word| file_name(path).contains(word))
    };
    let (prep, own): (Vec<&String>, Vec<&String>) =
        paths.iter().filter(in_folders).partition(later);
    for path in own.into_iter().chain(prep) {
        if !chosen.contains(&path) {
            chosen.push(path);
        }
    }

    let budget = BRIEF_APPENDS * (MAX_APPEND_CHARS - 300);
    let mut notes = Vec::new();
    let mut used = 0;
    for path in chosen {
        if used >= budget {
            break;
        }
        let text = store
            .chunks_for_path(path)
            .unwrap_or_default()
            .into_iter()
            .map(|chunk| chunk.text)
            .collect::<Vec<_>>()
            .join(" ");
        let text: String = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(BRIEF_PER_NOTE.min(budget - used))
            .collect();
        if text.is_empty() {
            continue;
        }
        used += text.chars().count();
        notes.push(format!("[{}] {text}", path.trim_end_matches(".md")));
    }
    pack_brief(&notes)
}

fn file_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_lowercase()
}

/// Notes into appends that each fit GPT-Live's limit, headed so the agent
/// knows what it is reading and that it is not to be read aloud.
fn pack_brief(notes: &[String]) -> Vec<String> {
    const HEADER: &str = "Background on the candidate you speak for, from their own notes. \
                          Treat it as what you know about yourself; do not read it out, and \
                          claim nothing it does not say.";
    // The header, the "(n of m)" and a newline.
    let room = MAX_APPEND_CHARS - HEADER.chars().count() - 16;
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    for note in notes {
        let note: String = note.chars().take(room).collect();
        if !current.is_empty() && current.chars().count() + note.chars().count() + 1 > room {
            parts.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push('\n');
        }
        current.push_str(&note);
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts.truncate(BRIEF_APPENDS);
    let total = parts.len();
    parts
        .into_iter()
        .enumerate()
        .map(|(index, body)| format!("{HEADER} ({} of {total})\n{body}", index + 1))
        .collect()
}

/// When to search what has been heard.
///
/// On a question mark at once; otherwise after `SETTLE_MS` of quiet on the
/// heard transcript; and never twice for the same compressed query.
#[derive(Debug, Default)]
pub struct GroundTrigger {
    dirty: bool,
    urgent: bool,
    last_heard_ms: u64,
    last_query: String,
}

impl GroundTrigger {
    pub fn heard(&mut self, delta: &str, now_ms: u64) {
        self.dirty = true;
        self.last_heard_ms = now_ms;
        if delta.trim_end().ends_with('?') {
            self.urgent = true;
        }
    }

    /// The model has started answering: search now with what there is.
    pub fn answering(&mut self) {
        if self.dirty {
            self.urgent = true;
        }
    }

    /// The query to search now, if it is time and it is new.
    pub fn due(&mut self, heard: &str, now_ms: u64) -> Option<String> {
        if !self.dirty {
            return None;
        }
        if !self.urgent && now_ms.saturating_sub(self.last_heard_ms) < SETTLE_MS {
            return None;
        }
        self.dirty = false;
        self.urgent = false;
        let query = compress_query(heard);
        // One word is a greeting or a name, not a question worth a search.
        if query.split_whitespace().count() < 2 || query == self.last_query {
            return None;
        }
        self.last_query.clone_from(&query);
        Some(heard.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::retrieval::Retriever;

    #[test]
    fn a_repeated_query_is_answered_from_the_run_cache_at_once() {
        // A live run searched "joining deep java design spring boot order
        // platform kafka jpa" three times, 300 ms and an embedding each.
        let cache = GroundingCache::new();
        let query = "joining deep java design spring boot order platform kafka jpa";
        assert!(cache.get(query).is_none());
        cache.put(&Grounding {
            query: query.to_owned(),
            mode: GroundMode::Keyword,
            grounded: true,
            excerpts: 4,
            elapsed_ms: 301,
            candidates: Vec::new(),
        });
        let again = cache.get(query).expect("cached");
        assert_eq!(again.excerpts, 4);
        assert!(again.grounded);
        assert_eq!(again.elapsed_ms, 0, "answered without searching");
        assert!(cache.get("another question entirely").is_none());
    }

    fn candidate(text: &str, semantic: Option<f64>) -> Candidate {
        Candidate {
            id: text.into(),
            path: "work/notes.md".into(),
            heading_path: vec![],
            text: text.into(),
            modified_at: String::new(),
            lexical_rank: Some(1),
            semantic_rank: None,
            lexical_score: None,
            semantic_score: semantic,
            fused_score: 1.0,
            retriever: Retriever::Lexical,
        }
    }

    #[test]
    fn a_question_compresses_to_its_content_words() {
        assert_eq!(
            compress_query("Can you tell me about how you migrated the Kafka cluster to Redpanda?"),
            "migrated kafka cluster redpanda"
        );
    }

    #[test]
    fn compression_keeps_technical_tokens_and_drops_repeats() {
        assert_eq!(
            compress_query("C++ and C# in the CI/CD pipeline, the pipeline again"),
            "c++ c# ci cd pipeline"
        );
        assert_eq!(
            compress_query("Latency went from 900 ms to 120 ms"),
            "latency went 900 ms 120"
        );
    }

    #[test]
    fn compression_is_bounded() {
        let long = (0..50)
            .map(|n| format!("term{n}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(compress_query(&long).split_whitespace().count(), MAX_TERMS);
    }

    #[test]
    fn small_talk_compresses_to_nothing_worth_searching() {
        assert_eq!(compress_query("Hello, how are you doing?"), "");
    }

    #[test]
    fn relevance_needs_the_terms_not_just_a_rank() {
        let hits = vec![
            candidate("We moved the Kafka cluster to Redpanda in 2023.", None),
            candidate("Notes on sourdough starters.", None),
        ];
        let kept = relevant(hits, "kafka cluster redpanda migration", 4);
        assert_eq!(kept.len(), 1);
        assert!(kept[0].text.contains("Redpanda"));
    }

    #[test]
    fn a_strong_semantic_hit_counts_on_its_own() {
        let hits = vec![candidate("Streaming platform rewrite.", Some(0.61))];
        assert_eq!(relevant(hits, "kafka redpanda", 4).len(), 1);
    }

    #[test]
    fn a_generated_answer_filed_back_is_never_a_note() {
        let mut filed = candidate(
            "Token bucket per API key, sharded by consistent hashing.",
            Some(0.9),
        );
        filed.path =
            "Interview Questions/Java/Answer Implement a thread-safe token bucket.md".to_owned();
        let mut own = candidate(
            "Our knowledge base: 400 internal documents, 800-token chunks.",
            Some(0.9),
        );
        own.path = "Projects/Knowledge base.md".to_owned();
        let kept = relevant(vec![filed, own], "knowledge base token bucket", 4);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].path, "Projects/Knowledge base.md");
    }

    #[test]
    fn relevance_respects_the_limit() {
        let hits = (0..6)
            .map(|n| candidate(&format!("kafka {n}"), None))
            .collect();
        assert_eq!(relevant(hits, "kafka", 2).len(), 2);
    }

    #[test]
    fn the_answerer_is_told_plainly_when_there_is_nothing() {
        let nothing = Grounding {
            query: "kafka".into(),
            mode: GroundMode::Keyword,
            grounded: false,
            excerpts: 0,
            elapsed_ms: 4,
            candidates: vec![],
        };
        assert!(thinking_content(&nothing, 4).contains("make no claim"));
        let found = Grounding {
            grounded: true,
            excerpts: 1,
            candidates: vec![candidate("We moved Kafka to Redpanda.", None)],
            ..nothing
        };
        let content = thinking_content(&found, 4);
        assert!(content.contains("Redpanda"));
        assert!(content.contains("Do not add experience"));
    }

    /// The keyword path is the floor under the 300 ms target: it is what the
    /// answerer gets when semantic search is late. Measured end to end — compress,
    /// search the index, fuse, judge relevance — over a vault of realistic size.
    #[test]
    fn the_keyword_path_is_a_small_fraction_of_the_budget() {
        use crate::vault::store::FileRecord;
        use crate::vault::{VaultChunk, VaultStore};

        let store = VaultStore::in_memory().expect("store");
        let topics = [
            "Kafka to Redpanda migration cut consumer lag from minutes to seconds",
            "Postgres failover drill exposed a replication slot leak",
            "Billing rewrite moved invoices to an event-sourced ledger",
            "Led a team of six through the payments platform re-platform",
            "Reduced p99 latency of the search API from 900 ms to 120 ms",
            "Kubernetes autoscaling tuned with custom queue-depth metrics",
            "Mentored two engineers into tech lead roles",
            "Incident review culture: blameless postmortems every sprint",
        ];
        for note in 0..400 {
            let path = format!("work/note-{note}.md");
            let chunks: Vec<VaultChunk> = (0..6)
                .map(|part| VaultChunk {
                    id: format!("{path}#{part}"),
                    path: path.clone(),
                    heading_path: vec![format!("Section {part}")],
                    text: format!(
                        "{} Details for note {note} part {part}: design, trade-offs, rollout,                          metrics, stakeholders and follow-ups.",
                        topics[(note + part) % topics.len()]
                    ),
                    hash: format!("{note}-{part}"),
                    modified_at: "2026-01-01T00:00:00Z".into(),
                })
                .collect();
            let record = FileRecord {
                path: path.clone(),
                modified_at: "2026-01-01T00:00:00Z".into(),
                size: 1_000,
                content_hash: format!("{note}"),
            };
            store.replace_file(&record, &chunks).expect("indexed");
        }

        let config = AppConfig::default();
        let questions = [
            "Can you tell me about how you migrated the Kafka cluster to Redpanda?",
            "What went wrong in the Postgres failover and how did you find it?",
            "Walk me through how you reduced the p99 latency of the search API.",
            "How do you handle blameless postmortems on your team?",
            "Tell me about a time you mentored someone into a lead role.",
        ];
        let mut timings = Vec::new();
        for round in 0..20 {
            for question in questions {
                let began = std::time::Instant::now();
                let query = compress_query(question);
                let hits = store
                    .search_text(&query, config.retrieval.fts_candidates)
                    .expect("searched");
                let found = keyword_candidates(&hits, &config, &query);
                timings.push(began.elapsed());
                if round == 0 {
                    assert!(!found.is_empty(), "{question} should be grounded");
                }
            }
        }
        timings.sort();
        let p95 = timings[timings.len() * 95 / 100];
        // Debug build, 2,400 chunks. A tenth of the target, so the hybrid side
        // has the rest of it.
        assert!(
            p95 < Duration::from_millis(30),
            "keyword grounding p95 was {p95:?}"
        );
        println!(
            "keyword grounding p95 = {p95:?}, max = {:?}",
            timings.last().unwrap()
        );
    }

    #[test]
    fn unrelated_notes_do_not_ground_a_question() {
        let config = AppConfig::default();
        let hits = vec![ScoredChunk {
            id: "a".into(),
            path: "life/garden.md".into(),
            heading_path: vec![],
            text: "Tomatoes need more sun than basil.".into(),
            modified_at: String::new(),
            score: -1.0,
        }];
        assert!(keyword_candidates(&hits, &config, "kafka redpanda migration").is_empty());
    }

    #[test]
    fn a_question_mark_searches_at_once_and_a_pause_searches_later() {
        let mut trigger = GroundTrigger::default();
        trigger.heard("How did you scale the ingest", 0);
        assert_eq!(
            trigger.due("How did you scale the ingest", 100),
            None,
            "still talking"
        );
        assert!(
            trigger.due("How did you scale the ingest", 300).is_some(),
            "paused"
        );

        let mut trigger = GroundTrigger::default();
        trigger.heard("What broke in the Postgres failover?", 0);
        assert!(trigger
            .due("What broke in the Postgres failover?", 1)
            .is_some());
    }

    #[test]
    fn the_same_question_is_not_searched_twice_and_small_talk_not_at_all() {
        let mut trigger = GroundTrigger::default();
        trigger.heard("Postgres failover?", 0);
        assert!(trigger.due("Postgres failover?", 0).is_some());
        trigger.heard(" ", 10);
        assert_eq!(trigger.due("Postgres failover?", 400), None, "same query");

        let mut trigger = GroundTrigger::default();
        trigger.heard("Hello, how are you?", 0);
        assert_eq!(trigger.due("Hello, how are you?", 0), None);
    }

    #[test]
    fn starting_to_answer_forces_the_search() {
        let mut trigger = GroundTrigger::default();
        trigger.heard("Tell me about the billing rewrite", 0);
        trigger.answering();
        assert!(trigger
            .due("Tell me about the billing rewrite", 1)
            .is_some());
    }

    #[test]
    fn a_misheard_name_sounds_like_the_vault_spelling() {
        assert_eq!(sound_key("Kendricks"), sound_key("Qendryx"));
        assert_eq!(sound_key("Kendrix"), sound_key("Qendryx"));
        assert_ne!(sound_key("contracts"), sound_key("Qendryx"));
    }

    #[test]
    fn the_query_drops_what_every_note_says_and_adds_the_name_it_misheard() {
        let mut notes: Vec<String> = (0..60)
            .map(|n| format!("Work log {n}: shipped the release and fixed the build."))
            .collect();
        notes.push("At Qendryx I built the voice agent platform.".into());
        let vocabulary = Vocabulary::build(notes.iter().map(String::as_str));
        assert!(vocabulary.is_common("work"));
        assert_eq!(vocabulary.sounds_like("kendricks"), Some("qendryx"));
        assert_eq!(
            vocabulary.sounds_like("qendryx"),
            None,
            "already the vault's word"
        );
        assert_eq!(vocabulary.refine("work kendricks"), "kendricks qendryx");
        assert_eq!(vocabulary.refine("work"), "work", "never empties a query");
    }

    #[test]
    fn a_small_vault_has_no_common_words() {
        let vocabulary = Vocabulary::build(["work on kafka", "work on postgres"]);
        assert!(!vocabulary.is_common("work"));
    }

    #[test]
    fn the_brief_is_built_from_who_the_candidate_is_and_fits_the_limit() {
        use crate::vault::store::FileRecord;
        use crate::vault::VaultChunk;

        let store = VaultStore::in_memory().expect("store");
        let notes = [
            (
                "Work/Gradion - Company Brief.md",
                "Gradion is a digital agency.".to_owned(),
            ),
            (
                "Work/Alex Example Senior AI Engineer Experience and Skills.md",
                "I am an applied AI engineer. ".repeat(80),
            ),
            (
                "Work/Qendryx.md",
                "At Qendryx I built the voice agent platform.".to_owned(),
            ),
            (
                "Interview Questions/Career/Answer Tell me about yourself.md",
                "Generated answer text.".to_owned(),
            ),
            (
                "Recipes/Bread.md",
                "Sourdough needs a warm kitchen.".to_owned(),
            ),
        ];
        for (path, text) in &notes {
            let chunk = VaultChunk {
                id: format!("{path}#0"),
                path: (*path).to_owned(),
                heading_path: vec![],
                text: text.clone(),
                hash: (*path).to_owned(),
                modified_at: "2026-01-01T00:00:00Z".into(),
            };
            let record = FileRecord {
                path: (*path).to_owned(),
                modified_at: "2026-01-01T00:00:00Z".into(),
                size: 100,
                content_hash: (*path).to_owned(),
            };
            store.replace_file(&record, &[chunk]).expect("indexed");
        }
        let brief = candidate_brief(&store);
        assert!(!brief.is_empty());
        let all = brief.join("\n");
        assert!(all.contains("applied AI engineer"));
        assert!(all.contains("Qendryx"));
        assert!(!all.contains("Sourdough"), "only notes about the candidate");
        assert!(
            !all.contains("Generated answer"),
            "never the application's own answers"
        );
        assert!(
            all.find("At Qendryx").unwrap() < all.find("digital agency").unwrap(),
            "the candidate before the employer they are preparing for"
        );
        assert!(
            all.find("applied AI").unwrap() < all.find("At Qendryx").unwrap(),
            "most telling first"
        );
        for part in &brief {
            assert!(
                part.chars().count() <= MAX_APPEND_CHARS,
                "{} chars",
                part.chars().count()
            );
        }
    }
}
