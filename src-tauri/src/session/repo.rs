//! The interview repository.
//!
//! One component knows everything that happened in the interview and is the
//! only place the workspace state is kept. Every answer path writes here
//! *before* it emits to a window, so the record can never be behind the screen.
//!
//! Storage is the existing session log: each [`WorkspaceEvent`] is one flushed
//! JSON line. What this adds is the typed API, the in-memory projection the
//! overlays hydrate from, the rule that binds an answer to a turn, the rule
//! that decides what an answer stands on, and the caches — all of which are
//! rebuilt from the log, so there is no second store to disagree with it.

use std::any::Any;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use serde::Serialize;

use crate::session::store::{SessionEvent, SessionStore};
use crate::session::workspace::{
    normalise_question, AnswerState, Answerer, Author, Basis, CodeArtifact, Excerpt,
    InterviewState, LiveSwitches, Part, SearchHit, Strength, TurnKind, TurnOrigin, WorkspaceEvent,
    EXCERPTS_SHOWN,
};

/// Characters streamed between two checkpoints of an answer in the log.
const CHECKPOINT_CHARS: usize = 400;

/// How long a turn stays the one a bare screenshot joins.
pub const ACTIVE_TURN_MS: u64 = 120_000;

/// A vault search, as the caller found it.
#[derive(Debug, Clone, Default)]
pub struct SearchRecord {
    pub raw: String,
    pub query: String,
    pub mode: String,
    pub elapsed_ms: u64,
    pub hits: Vec<SearchHit>,
    pub index_revision: String,
    pub from_cache: bool,
}

/// What an answer was given to stand on.
#[derive(Debug, Clone, Default)]
pub struct EvidenceRecord {
    pub strength: Strength,
    pub excerpts: Vec<Excerpt>,
    pub index_revision: String,
}

/// An answer announcing itself.
#[derive(Debug, Clone, Default)]
pub struct StartRecord {
    pub version: u64,
    /// The engine's grounded-review variant rather than the answer itself.
    pub review: bool,
    pub question: String,
    pub kind: TurnKind,
    pub origin: TurnOrigin,
    pub mode: String,
    pub provider: String,
    pub model: String,
    pub author: Author,
    /// Whether the answer was told to answer from the notes only. Necessary
    /// for a grounded basis, never sufficient: the evidence has to be stored.
    pub evidence_only: bool,
    pub from_cache: bool,
}

/// What the windows need to know about an answer that just started.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartedMeta {
    pub turn_id: u64,
    pub kind: TurnKind,
    pub basis: Basis,
    pub author: Author,
    pub from_cache: bool,
    /// Set when this start opened the turn.
    #[serde(skip)]
    pub opened: Option<TurnCommitted>,
    /// Notes found before the answer had a version, now stored with it.
    #[serde(skip)]
    pub evidence: Option<EvidenceMeta>,
}

/// A turn coming into existence.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnCommitted {
    pub turn_id: u64,
    pub question: String,
    pub kind: TurnKind,
    pub origin: TurnOrigin,
    pub segment_ids: Vec<u64>,
}

/// Evidence recorded for an answer, as the windows are told about it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceMeta {
    pub turn_id: u64,
    pub version: u64,
    pub strength: Strength,
    pub excerpts: Vec<Excerpt>,
    /// Set when storing this evidence turned a running answer grounded.
    #[serde(skip)]
    pub became_grounded: bool,
    #[serde(skip)]
    pub opened: Option<TurnCommitted>,
}

/// A grounded answer given earlier in this interview.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedAnswer {
    pub turn_id: u64,
    pub text: String,
}

#[derive(Default)]
struct Pending {
    question: String,
    search: Option<SearchRecord>,
    evidence: Option<EvidenceRecord>,
}

struct Inner {
    state: InterviewState,
    sink: Option<Arc<SessionStore>>,
    clock: Instant,
    next_turn: u64,
    /// Searches and notes found before the answer they are for has a version.
    pending: HashMap<Author, Pending>,
    /// Characters each streaming answer had at its last checkpoint.
    checkpoints: HashMap<(u64, bool), usize>,
    /// Versions joined to the current turn because their question was only a
    /// preamble so far. They move once the real question arrives.
    tentative: std::collections::HashSet<u64>,
    /// Typed caches keyed by caller; see [`InterviewRepo::cache_get`].
    cache: HashMap<String, Arc<dyn Any + Send + Sync>>,
    grounded: HashMap<String, CachedAnswer>,
    /// Every finished answer with its question's words, for a question asked
    /// again in other words (see [`InterviewRepo::answered_before`]).
    answered: Vec<(Vec<String>, CachedAnswer)>,
    /// Answer versions → what their question was understood to ask, until
    /// they finish (see [`InterviewRepo::note_goal`]).
    goals: HashMap<u64, String>,
    /// The turn the next answer joins, whatever its question says.
    join_next: Option<u64>,
    /// Counted so tests can prove a repeated question searched nothing.
    searches_recorded: u64,
}

impl Inner {
    fn now_ms(&self) -> u64 {
        self.sink.as_ref().map_or_else(
            || u64::try_from(self.clock.elapsed().as_millis()).unwrap_or(u64::MAX),
            |sink| sink.elapsed_ms(),
        )
    }

    /// Write, then fold. In that order: the log is the record.
    fn record(&mut self, event: WorkspaceEvent) {
        let at_ms = self.now_ms();
        if let Some(sink) = &self.sink {
            if let Err(error) = sink.append(SessionEvent::Workspace {
                at_ms,
                event: event.clone(),
            }) {
                tracing::warn!(target: "session", %error, "could not record a workspace event");
            }
        }
        self.state.apply(at_ms, &event);
    }

    fn open_turn(
        &mut self,
        question: &str,
        kind: TurnKind,
        origin: TurnOrigin,
        segment_ids: Vec<u64>,
    ) -> TurnCommitted {
        self.next_turn = self.next_turn.max(self.state.last_turn_id()) + 1;
        let committed = TurnCommitted {
            turn_id: self.next_turn,
            question: question.to_owned(),
            kind,
            origin,
            segment_ids: segment_ids.clone(),
        };
        self.record(WorkspaceEvent::TurnOpened {
            turn_id: committed.turn_id,
            question: committed.question.clone(),
            kind,
            origin,
            segment_ids,
        });
        committed
    }

    /// The turn an answer version belongs to, opening one when it is a new
    /// question.
    ///
    /// In order: a version already placed stays where it is; an explicit join
    /// wins next; the same question asked again is a new version of the same
    /// turn; anything else is a new turn.
    fn bind(
        &mut self,
        version: u64,
        question: &str,
        kind: TurnKind,
        origin: TurnOrigin,
    ) -> (u64, Option<TurnCommitted>) {
        if let Some(turn_id) = self.state.turn_of(version) {
            // Joined while only a preamble had been heard, and now a real
            // question: it gets the turn it asks for.
            if self.tentative.contains(&version) && asks_something(question, kind) {
                self.tentative.remove(&version);
                let committed = self.open_turn(question, kind, origin, Vec::new());
                self.record(WorkspaceEvent::AnswerMoved {
                    version,
                    from: turn_id,
                    to: committed.turn_id,
                });
                return (committed.turn_id, Some(committed));
            }
            // The version that opened a turn may read its question again; the
            // turn follows. A later version never rewrites it.
            let revised = self.state.turn(turn_id).is_some_and(|turn| {
                !wanted_differs_only_in_case(&turn.question, question)
                    && !question.trim().is_empty()
                    && turn
                        .answers
                        .first()
                        .is_none_or(|first| first.version == version)
            });
            if revised {
                self.record(WorkspaceEvent::TurnRevised {
                    turn_id,
                    question: question.to_owned(),
                    kind,
                });
                return (
                    turn_id,
                    Some(TurnCommitted {
                        turn_id,
                        question: question.to_owned(),
                        kind,
                        origin,
                        segment_ids: Vec::new(),
                    }),
                );
            }
            return (turn_id, None);
        }
        if let Some(turn_id) = self.join_next.take() {
            if self.state.turn(turn_id).is_some() {
                self.state.versions.insert(version, turn_id);
                return (turn_id, None);
            }
        }
        let wanted = normalise_question(question);
        if let Some(last) = self.state.turns.last() {
            // "Give me a second", "Thinking.": not a question, so not a turn
            // of its own. Found in a live run, where each opened one.
            if !asks_something(question, kind) {
                let turn_id = last.turn_id;
                self.state.versions.insert(version, turn_id);
                self.tentative.insert(version);
                return (turn_id, None);
            }
            if !wanted.is_empty() && normalise_question(&last.question) == wanted {
                let turn_id = last.turn_id;
                self.state.versions.insert(version, turn_id);
                return (turn_id, None);
            }
        }
        let committed = self.open_turn(question, kind, origin, Vec::new());
        self.state.versions.insert(version, committed.turn_id);
        (committed.turn_id, Some(committed))
    }

    fn write_search(&mut self, turn_id: u64, mut search: SearchRecord) {
        self.searches_recorded += u64::from(!search.from_cache);
        for hit in &mut search.hits {
            hit.score = round_score(hit.score);
        }
        self.record(WorkspaceEvent::VaultSearch {
            turn_id,
            raw: search.raw,
            query: search.query,
            mode: search.mode,
            elapsed_ms: search.elapsed_ms,
            hit: !search.hits.is_empty(),
            hits: search.hits,
            index_revision: search.index_revision,
            from_cache: search.from_cache,
        });
    }

    fn write_evidence(
        &mut self,
        turn_id: u64,
        version: u64,
        evidence: EvidenceRecord,
    ) -> EvidenceMeta {
        let shown: Vec<Excerpt> = evidence
            .excerpts
            .into_iter()
            .take(EXCERPTS_SHOWN)
            .map(Excerpt::trimmed)
            .map(|mut excerpt| {
                excerpt.score = round_score(excerpt.score);
                excerpt
            })
            .collect();
        let new: Vec<Excerpt> = shown
            .iter()
            .filter(|excerpt| !self.state.excerpts.contains_key(&excerpt.id))
            .cloned()
            .collect();
        self.record(WorkspaceEvent::Evidence {
            turn_id,
            version,
            strength: evidence.strength,
            excerpts: new,
            ids: shown.iter().map(|excerpt| excerpt.id.clone()).collect(),
            index_revision: evidence.index_revision,
        });
        EvidenceMeta {
            turn_id,
            version,
            strength: evidence.strength,
            excerpts: shown,
            became_grounded: false,
            opened: None,
        }
    }

    fn has_evidence(&self, version: u64) -> bool {
        self.state
            .turn_of(version)
            .and_then(|turn_id| self.state.turn(turn_id))
            .and_then(|turn| turn.answer(version))
            .is_some_and(|answer| !answer.evidence.is_empty())
    }
}

/// See the module documentation.
pub struct InterviewRepo {
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for InterviewRepo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InterviewRepo").finish_non_exhaustive()
    }
}

impl Default for InterviewRepo {
    fn default() -> Self {
        Self::new()
    }
}

/// An interview question phrased as a request, without a question mark:
/// "Erzählen Sie mir von …", "Tell me about …". Live training: the German
/// request was not taken for a question and its answer hung under the
/// greeting for 11 s until the turn was moved.
fn is_request(text: &str) -> bool {
    const OPENERS: &[&str] = &[
        "erzählen sie",
        "erzähl",
        "erklären sie",
        "erkläre",
        "beschreiben sie",
        "beschreibe",
        "schildern sie",
        "nennen sie",
        "geben sie",
        "stellen sie sich vor",
        "zeigen sie",
        "tell me",
        "explain",
        "describe",
        "walk me through",
        "talk me through",
        "show me",
        "name ",
        "outline",
        "design ",
        "implement",
        "write ",
    ];
    let lower = text.trim_start().to_lowercase();
    text.split_whitespace().count() >= 4 && OPENERS.iter().any(|opener| lower.starts_with(opener))
}

/// Whether a line asks something: a question mark, a recognised kind, or
/// enough words to be a task stated without one.
fn asks_something(text: &str, kind: TurnKind) -> bool {
    text.contains('?')
        || kind != TurnKind::Other
        || is_request(text)
        || crate::retrieval::kind::classify(text) != TurnKind::Other
        || text.split_whitespace().count() >= 12
}

/// A score as it is recorded: six decimals. More precision means nothing for
/// a relevance score, and a long float read back from JSON can differ in its
/// last bit, which would make the log disagree with the screen.
fn round_score(score: f64) -> f64 {
    (score * 1_000_000.0).round() / 1_000_000.0
}

/// Words that carry no meaning of their own in a question.
const FILLER_WORDS: &[&str] = &[
    "the", "and", "for", "you", "your", "would", "could", "can", "how", "what", "why", "when",
    "with", "that", "this", "are", "was", "were", "does", "did", "have", "has", "about", "into",
    "from", "then", "them", "they", "will", "just", "like", "me", "walk", "through", "tell",
];

/// A question with fewer meaningful words than this is never matched as a
/// repeat: "Why?" or "And then?" is not the same question twice.
const REPEAT_MIN_WORDS: usize = 4;

/// A question's meaningful words, lower-cased, without punctuation.
fn content_words(text: &str) -> Vec<String> {
    let mut words: Vec<String> = text
        .split_whitespace()
        .map(|word| {
            word.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|word| word.len() > 2 && !FILLER_WORDS.contains(&word.as_str()))
        .collect();
    words.sort();
    words.dedup();
    words
}

/// Whether two questions are the same question in other words: most of the
/// shorter one's words are in the longer one, and they share most of what
/// either says. A follow-up on the same subject shares some words, not most.
fn same_question(a: &[String], b: &[String]) -> bool {
    if a.len() < REPEAT_MIN_WORDS || b.len() < REPEAT_MIN_WORDS {
        return false;
    }
    let shared = a.iter().filter(|word| b.contains(word)).count();
    let (smaller, larger) = (a.len().min(b.len()), a.len().max(b.len()));
    // Half of the longer: the reader adds context when it re-words a question
    // ("…keeping the token bucket rate limit…"), which the stricter 60 % missed.
    shared * 5 >= smaller * 4 && shared * 2 >= larger
}

fn wanted_differs_only_in_case(known: &str, incoming: &str) -> bool {
    normalise_question(known) == normalise_question(incoming)
}

fn grounded_key(question: &str, ids: &[String]) -> String {
    let mut ids = ids.to_vec();
    ids.sort();
    format!("{}|{}", normalise_question(question), ids.join(","))
}

impl InterviewRepo {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                state: InterviewState::default(),
                sink: None,
                clock: Instant::now(),
                next_turn: 0,
                pending: HashMap::new(),
                checkpoints: HashMap::new(),
                tentative: std::collections::HashSet::new(),
                cache: HashMap::new(),
                grounded: HashMap::new(),
                answered: Vec::new(),
                goals: HashMap::new(),
                join_next: None,
                searches_recorded: 0,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Begin a new interview on this log. The switches and the answerer are the
    /// person's standing choices and carry over; everything else starts empty.
    pub fn begin(&self, sink: Option<Arc<SessionStore>>) {
        let mut inner = self.lock();
        let switches = inner.state.switches;
        let answerer = inner.state.answerer;
        inner.state = InterviewState {
            switches,
            answerer,
            ..InterviewState::default()
        };
        inner.sink = sink;
        inner.clock = Instant::now();
        inner.next_turn = 0;
        inner.pending.clear();
        inner.checkpoints.clear();
        inner.cache.clear();
        inner.grounded.clear();
        inner.answered.clear();
        inner.goals.clear();
        inner.tentative.clear();
        inner.join_next = None;
        inner.searches_recorded = 0;
    }

    /// Continue an interview from its log: the projection and the caches that
    /// can be rebuilt from it. New events go to `sink`.
    pub fn restore(&self, events: &[SessionEvent], sink: Option<Arc<SessionStore>>) {
        let mut state = project(events);
        state.close_open_answers();
        let mut inner = self.lock();
        // Standing choices made before this log was opened are kept unless the
        // log itself recorded a change.
        if state.switch_changes.is_empty() {
            state.switches = inner.state.switches;
            state.answerer = inner.state.answerer;
        }
        inner.grounded = state
            .turns
            .iter()
            .flat_map(|turn| turn.answers.iter().map(move |answer| (turn, answer)))
            .filter(|(_, answer)| {
                answer.basis == Basis::Grounded
                    && answer.state == AnswerState::Done
                    && !answer.evidence.is_empty()
            })
            .map(|(turn, answer)| {
                (
                    grounded_key(&turn.question, &answer.evidence),
                    CachedAnswer {
                        turn_id: turn.turn_id,
                        text: answer.text.clone(),
                    },
                )
            })
            .collect();
        inner.next_turn = state.last_turn_id();
        inner.answered = state
            .turns
            .iter()
            .flat_map(|turn| turn.answers.iter().map(move |answer| (turn, answer)))
            .filter(|(_, answer)| answer.state == AnswerState::Done)
            .filter_map(|(turn, answer)| {
                let text = [answer.text.trim(), answer.live_text.trim()]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                (!text.is_empty()).then(|| {
                    (
                        content_words(&turn.question),
                        CachedAnswer {
                            turn_id: turn.turn_id,
                            text,
                        },
                    )
                })
            })
            .collect();
        inner.state = state;
        inner.sink = sink;
        inner.pending.clear();
        inner.checkpoints.clear();
        inner.cache.clear();
        inner.join_next = None;
    }

    /// The whole interview, for a window that has just opened.
    pub fn snapshot(&self) -> InterviewState {
        self.lock().state.clone()
    }

    pub fn switches(&self) -> LiveSwitches {
        self.lock().state.switches
    }

    pub fn answerer(&self) -> Answerer {
        self.lock().state.answerer
    }

    /// Install the standing choices read from the configuration at start-up,
    /// without recording a change nobody made.
    pub fn load_choices(&self, switches: LiveSwitches, answerer: Answerer) {
        let mut inner = self.lock();
        inner.state.switches = switches;
        inner.state.answerer = answerer;
    }

    /// Set one switch. `None` when the name or the value is not one, or when it
    /// already has that value.
    pub fn set_switch(&self, name: &str, value: &str) -> Option<LiveSwitches> {
        let mut inner = self.lock();
        let before = inner.state.switches;
        let after = before.with(name, value)?;
        if after == before {
            return None;
        }
        inner.record(WorkspaceEvent::SwitchChanged {
            name: name.to_owned(),
            from: before.word(name).to_owned(),
            to: after.word(name).to_owned(),
            switches: after,
        });
        Some(after)
    }

    /// Choose who answers from the next turn on. `false` when nothing changed.
    pub fn set_answerer(&self, answerer: Answerer) -> bool {
        let mut inner = self.lock();
        if inner.state.answerer == answerer {
            return false;
        }
        inner.record(WorkspaceEvent::AnswererChanged { answerer });
        true
    }

    /// Open a turn for a question that has no answer yet.
    pub fn open_turn(
        &self,
        question: &str,
        kind: TurnKind,
        origin: TurnOrigin,
        segment_ids: Vec<u64>,
    ) -> TurnCommitted {
        self.lock().open_turn(question, kind, origin, segment_ids)
    }

    /// A complete question was heard on the call (system audio): it gets its
    /// turn now, before anyone answers, so the ticker shows it the way a
    /// training shows Agent 01's question. The next answer joins it, whoever
    /// writes it — Agent 02 or the classic writer for the person.
    ///
    /// `None` when nothing changes: not a question, or the turn already shows
    /// it. A question still being refined (`is_new` false) revises its own
    /// unanswered turn instead of opening another.
    pub fn question_heard(
        &self,
        question: &str,
        kind: TurnKind,
        is_new: bool,
    ) -> Option<TurnCommitted> {
        let mut inner = self.lock();
        let question = question.trim();
        if question.is_empty() || !asks_something(question, kind) {
            return None;
        }
        let wanted = normalise_question(question);
        if let Some(last) = inner.state.turns.last() {
            if normalise_question(&last.question) == wanted {
                return None;
            }
            if !is_new {
                if !last.answers.is_empty() {
                    return None;
                }
                let turn_id = last.turn_id;
                inner.record(WorkspaceEvent::TurnRevised {
                    turn_id,
                    question: question.to_owned(),
                    kind,
                });
                return Some(TurnCommitted {
                    turn_id,
                    question: question.to_owned(),
                    kind,
                    origin: TurnOrigin::Spoken,
                    segment_ids: Vec::new(),
                });
            }
        }
        let committed = inner.open_turn(question, kind, TurnOrigin::Spoken, Vec::new());
        inner.join_next = Some(committed.turn_id);
        Some(committed)
    }

    /// Give a turn its whole question when it was opened on part of it.
    /// None when the turn is unknown or already reads that way.
    pub fn revise_question(&self, turn_id: u64, question: &str) -> Option<TurnCommitted> {
        let mut inner = self.lock();
        let turn = inner.state.turn(turn_id)?;
        if normalise_question(&turn.question) == normalise_question(question) {
            return None;
        }
        let kind = turn.kind;
        let origin = turn.origin;
        inner.record(WorkspaceEvent::TurnRevised {
            turn_id,
            question: question.to_owned(),
            kind,
        });
        Some(TurnCommitted {
            turn_id,
            question: question.to_owned(),
            kind,
            origin,
            segment_ids: Vec::new(),
        })
    }

    /// The newest turn and how long ago it opened.
    pub fn active_turn(&self) -> Option<(u64, u64)> {
        let inner = self.lock();
        let now = inner.now_ms();
        inner
            .state
            .turns
            .last()
            .map(|turn| (turn.turn_id, now.saturating_sub(turn.opened_at_ms)))
    }

    /// Make the next answer a new version of `turn_id`, whatever it is asked.
    pub fn join_next(&self, turn_id: u64) {
        self.lock().join_next = Some(turn_id);
    }

    pub fn turn_of(&self, version: u64) -> Option<u64> {
        self.lock().state.turn_of(version)
    }

    /// A search made for an answer whose version is known.
    pub fn search(
        &self,
        version: u64,
        question: &str,
        kind: TurnKind,
        search: SearchRecord,
    ) -> Option<TurnCommitted> {
        let mut inner = self.lock();
        let (turn_id, opened) = inner.bind(version, question, kind, TurnOrigin::Spoken);
        inner.write_search(turn_id, search);
        opened
    }

    /// The notes an answer with a known version was given.
    pub fn evidence(
        &self,
        version: u64,
        question: &str,
        kind: TurnKind,
        evidence: EvidenceRecord,
    ) -> EvidenceMeta {
        let mut inner = self.lock();
        let (turn_id, opened) = inner.bind(version, question, kind, TurnOrigin::Spoken);
        let was_live = inner
            .state
            .turn(turn_id)
            .and_then(|turn| turn.answer(version))
            .is_some_and(|answer| {
                answer.state == AnswerState::Streaming && answer.basis == Basis::Live
            });
        let has_excerpts = !evidence.excerpts.is_empty();
        let mut meta = inner.write_evidence(turn_id, version, evidence);
        meta.opened = opened;
        meta.became_grounded = was_live && has_excerpts;
        meta
    }

    /// A search and its notes for the next answer `author` gives, found before
    /// that answer has a version — the live path searches while the question
    /// is still being asked.
    pub fn pending(
        &self,
        author: Author,
        question: &str,
        search: SearchRecord,
        evidence: Option<EvidenceRecord>,
    ) {
        self.lock().pending.insert(
            author,
            Pending {
                question: question.to_owned(),
                search: Some(search),
                evidence,
            },
        );
    }

    /// An answer has started. Places it in a turn, decides what it stands on,
    /// and writes both down.
    pub fn started(&self, start: StartRecord) -> StartedMeta {
        let mut inner = self.lock();
        let question = if start.question.trim().is_empty() {
            inner
                .pending
                .get(&start.author)
                .map(|pending| pending.question.clone())
                .unwrap_or_default()
        } else {
            start.question.clone()
        };
        let (turn_id, opened) = inner.bind(start.version, &question, start.kind, start.origin);

        let mut stored = None;
        if !start.review {
            if let Some(pending) = inner.pending.remove(&start.author) {
                if let Some(search) = pending.search {
                    inner.write_search(turn_id, search);
                }
                if let Some(evidence) = pending.evidence {
                    stored = Some(inner.write_evidence(turn_id, start.version, evidence));
                }
            }
        }

        // No evidence, no "grounded". Whatever the prompt asked for.
        let basis = if start.evidence_only && inner.has_evidence(start.version) {
            Basis::Grounded
        } else {
            Basis::Live
        };
        let kind = inner
            .state
            .turn(turn_id)
            .map_or(start.kind, |turn| turn.kind);
        inner.checkpoints.remove(&(start.version, start.review));
        inner.record(WorkspaceEvent::AnswerStarted {
            turn_id,
            version: start.version,
            variant: if start.review { "grounded" } else { "original" }.into(),
            mode: start.mode,
            provider: start.provider,
            model: start.model,
            basis,
            author: start.author,
            from_cache: start.from_cache,
        });
        StartedMeta {
            turn_id,
            kind,
            basis,
            author: start.author,
            from_cache: start.from_cache,
            opened,
            evidence: stored,
        }
    }

    /// A fragment of a streaming answer. Kept in memory at once and written to
    /// the log every [`CHECKPOINT_CHARS`], so the stream is not paced by disk.
    pub fn delta(&self, version: u64, review: bool, part: Part, text: &str) -> Option<u64> {
        let mut inner = self.lock();
        let turn_id = inner.state.turn_of(version)?;
        let variant = if review { "grounded" } else { "original" };
        let (so_far, live) = {
            let answer = inner
                .state
                .turns
                .iter_mut()
                .find(|turn| turn.turn_id == turn_id)?
                .answers
                .iter_mut()
                .find(|answer| answer.version == version)?;
            if review {
                answer.review_text.push_str(text);
                (answer.review_text.clone(), String::new())
            } else if part == Part::Live && answer.basis == Basis::Grounded {
                answer.live_text.push_str(text);
                (answer.text.clone(), answer.live_text.clone())
            } else {
                answer.text.push_str(text);
                (answer.text.clone(), answer.live_text.clone())
            }
        };
        let written = so_far.chars().count() + live.chars().count();
        let last = inner
            .checkpoints
            .get(&(version, review))
            .copied()
            .unwrap_or(0);
        if written >= last + CHECKPOINT_CHARS {
            inner.checkpoints.insert((version, review), written);
            inner.record(WorkspaceEvent::AnswerProgress {
                version,
                variant: variant.into(),
                text: so_far,
                live_text: live,
            });
        }
        Some(turn_id)
    }

    /// An answer version reached its end, whichever end that was.
    #[allow(clippy::too_many_arguments)]
    pub fn finished(
        &self,
        version: u64,
        review: bool,
        state: AnswerState,
        text: &str,
        live_text: &str,
        message: Option<String>,
        first_token_ms: u64,
        total_ms: u64,
    ) -> Option<u64> {
        let mut inner = self.lock();
        let turn_id = inner.state.turn_of(version)?;
        inner.checkpoints.remove(&(version, review));
        inner.record(WorkspaceEvent::AnswerFinished {
            version,
            variant: if review { "grounded" } else { "original" }.into(),
            state,
            text: text.to_owned(),
            live_text: live_text.to_owned(),
            message,
            first_token_ms,
            total_ms,
        });
        if !review && state == AnswerState::Done {
            let cached = inner.state.turn(turn_id).and_then(|turn| {
                let answer = turn.answer(version)?;
                (answer.basis == Basis::Grounded && !answer.evidence.is_empty()).then(|| {
                    (
                        grounded_key(&turn.question, &answer.evidence),
                        CachedAnswer {
                            turn_id,
                            text: answer.text.clone(),
                        },
                    )
                })
            });
            if let Some((key, answer)) = cached {
                inner.grounded.entry(key).or_insert(answer);
            }
            let any = inner.state.turn(turn_id).and_then(|turn| {
                let answer = turn.answer(version)?;
                let text = [answer.text.trim(), answer.live_text.trim()]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                (!text.is_empty()).then(|| {
                    (
                        content_words(&turn.question),
                        CachedAnswer { turn_id, text },
                    )
                })
            });
            if let Some(entry) = any {
                // What the question was understood to ask finds it again too:
                // the turn may be filed under its last sentence only ("Walk me
                // through the architecture.") while the repeat says it in full.
                if let Some(goal) = inner.goals.remove(&version) {
                    let words = content_words(&goal);
                    if !words.is_empty() {
                        inner.answered.push((words, entry.1.clone()));
                    }
                }
                inner.answered.push(entry);
            }
        }
        Some(turn_id)
    }

    /// What this answer's question was understood to ask (the reading's answer
    /// goal), so a repeat worded in full matches it.
    pub fn note_goal(&self, version: u64, goal: &str) {
        if !goal.trim().is_empty() {
            self.lock().goals.insert(version, goal.to_owned());
        }
    }

    /// The short grounded answer already given for this question on these
    /// notes, if there is one. The standing rule: no second model call for
    /// something this interview already holds.
    /// The latest finished grounded answer to this question in this interview,
    /// whatever notes it used. A question asked again is served from here
    /// before anything is searched: the notes can have changed in between (an
    /// answer written back to the vault moves the index revision), which made
    /// the evidence-keyed lookup miss and the repeat cost a search and a model
    /// call again.
    ///
    /// Matched on the question's meaningful words rather than its exact
    /// wording: the reader tidies a question differently each time it is asked
    /// (live run: "…per second? Walk me through…" the first time, "…design a
    /// token bucket rate limiter…" the second). Any finished answer counts,
    /// grounded or live: a live answer repeated costs a model call as well.
    /// The other asks an answer covered find it again too.
    pub fn remember_asks(&self, version: u64, asks: &[String]) {
        if asks.is_empty() {
            return;
        }
        let Some(turn_id) = self.turn_of(version) else {
            return;
        };
        let mut inner = self.lock();
        let Some(cached) = inner
            .answered
            .iter()
            .rev()
            .find(|(_, cached)| cached.turn_id == turn_id)
            .map(|(_, cached)| cached.clone())
        else {
            return;
        };
        for ask in asks {
            let words = content_words(ask);
            if !words.is_empty() && !inner.answered.iter().any(|(known, _)| *known == words) {
                inner.answered.push((words, cached.clone()));
            }
        }
    }

    pub fn answered_before(&self, question: &str) -> Option<CachedAnswer> {
        // A request to go deeper names the earlier question on purpose; it
        // wants a new, deeper answer, never the old one served again.
        if question
            .trim_start()
            .starts_with(crate::answer::prompt::DEEPER_PREFIX)
        {
            return None;
        }
        let wanted = content_words(question);
        // The very same short question ("Walk me through the architecture.")
        // is a repeat too; the word-overlap rule below needs four words and
        // missed it (live Stage B run). Not a follow-up like "tell me more",
        // which means something new each time.
        let exact = !wanted.is_empty()
            && question.split_whitespace().count() >= 4
            && !crate::answer::prompt::is_deeper_request(question);
        if wanted.len() < REPEAT_MIN_WORDS && !exact {
            return None;
        }
        self.lock()
            .answered
            .iter()
            .rev()
            .find(|(words, _)| same_question(&wanted, words) || (exact && *words == wanted))
            .map(|(_, cached)| cached.clone())
    }

    pub fn cached_grounded(&self, question: &str, evidence_ids: &[String]) -> Option<CachedAnswer> {
        if evidence_ids.is_empty() {
            return None;
        }
        self.lock()
            .grounded
            .get(&grounded_key(question, evidence_ids))
            .cloned()
    }

    /// Change what a running or finished answer part stands on, with the
    /// reason. `None` when the version is unknown.
    pub fn basis_changed(
        &self,
        version: u64,
        part: Part,
        basis: Basis,
        reason: &str,
        sentence: Option<String>,
    ) -> Option<u64> {
        let mut inner = self.lock();
        let turn_id = inner.state.turn_of(version)?;
        inner.record(WorkspaceEvent::BasisChanged {
            turn_id,
            version,
            part,
            basis,
            reason: reason.to_owned(),
            sentence,
        });
        Some(turn_id)
    }

    pub fn diagram(
        &self,
        version: u64,
        kind: &str,
        grammar: &str,
        mermaid: &str,
        steps: &[String],
        required: bool,
    ) -> Option<u64> {
        let mut inner = self.lock();
        let turn_id = inner.state.turn_of(version)?;
        inner.record(WorkspaceEvent::Diagram {
            turn_id,
            version,
            kind: kind.to_owned(),
            grammar: grammar.to_owned(),
            mermaid: mermaid.to_owned(),
            steps: steps.to_vec(),
            required,
        });
        Some(turn_id)
    }

    pub fn diagram_failed(&self, version: u64, reason: &str, retries: u32) -> Option<u64> {
        let mut inner = self.lock();
        let turn_id = inner.state.turn_of(version)?;
        inner.record(WorkspaceEvent::DiagramFailed {
            turn_id,
            version,
            reason: reason.to_owned(),
            retries,
        });
        Some(turn_id)
    }

    /// A drawn diagram or parsed code for this version, if the interview
    /// already holds one. Reopening a turn never regenerates.
    pub fn code_for(&self, version: u64) -> Vec<CodeArtifact> {
        let inner = self.lock();
        inner
            .state
            .turn_of(version)
            .and_then(|turn_id| inner.state.turn(turn_id))
            .and_then(|turn| turn.answer(version))
            .map(|answer| answer.code.clone())
            .unwrap_or_default()
    }

    pub fn code(&self, version: u64, artifacts: Vec<CodeArtifact>) -> Option<u64> {
        let mut inner = self.lock();
        let turn_id = inner.state.turn_of(version)?;
        inner.record(WorkspaceEvent::Code {
            turn_id,
            version,
            artifacts,
        });
        Some(turn_id)
    }

    pub fn attachment(
        &self,
        turn_id: u64,
        id: &str,
        kind: &str,
        thumbnail: &str,
        summary: &str,
        is_new_task: bool,
    ) {
        self.lock().record(WorkspaceEvent::Attachment {
            turn_id,
            id: id.to_owned(),
            kind: kind.to_owned(),
            thumbnail: thumbnail.to_owned(),
            summary: summary.to_owned(),
            is_new_task,
        });
    }

    /// A value cached for this interview under `key`. Cleared with the
    /// interview; the caller puts whatever invalidates it into the key.
    pub fn cache_get<T: Any + Send + Sync>(&self, key: &str) -> Option<Arc<T>> {
        let cached = self.lock().cache.get(key).cloned()?;
        cached.downcast::<T>().ok()
    }

    pub fn cache_put<T: Any + Send + Sync>(&self, key: &str, value: T) {
        self.lock().cache.insert(key.to_owned(), Arc::new(value));
    }

    /// What a grounded answer must be checked against: its text, its question
    /// and the excerpts it was given. `None` unless the answer is grounded.
    pub fn grounding_sources(&self, version: u64) -> Option<(String, String, Vec<String>)> {
        let inner = self.lock();
        let turn = inner.state.turn(inner.state.turn_of(version)?)?;
        let answer = turn.answer(version)?;
        if answer.basis != Basis::Grounded {
            return None;
        }
        let excerpts = answer
            .evidence
            .iter()
            .filter_map(|id| inner.state.excerpts.get(id))
            .map(|excerpt| {
                format!(
                    "{} {} {}",
                    excerpt.path,
                    excerpt.heading.join(" "),
                    excerpt.text
                )
            })
            .collect();
        Some((answer.text.clone(), turn.question.clone(), excerpts))
    }

    /// Vault searches actually performed in this interview (cache hits excluded).
    pub fn searches_performed(&self) -> u64 {
        self.lock().searches_recorded
    }
}

/// The workspace projection of a session log.
pub fn project(events: &[SessionEvent]) -> InterviewState {
    InterviewState::replay(events.iter().filter_map(|event| match event {
        SessionEvent::Workspace { at_ms, event } => Some((*at_ms, event)),
        _ => None,
    }))
}

/// The key a vault search is cached under: what was searched, on which state
/// of the index. An edited note changes the revision and misses.
pub fn search_cache_key(query: &str, index_revision: &str) -> String {
    format!("search|{index_revision}|{}", normalise_question(query))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::workspace::Retriever;

    fn excerpt(id: &str, text: &str) -> Excerpt {
        Excerpt {
            id: id.into(),
            path: "Work/Ingestion.md".into(),
            heading: vec!["Scaling".into()],
            text: text.into(),
            score: 0.7,
            retriever: Retriever::Fused,
        }
    }

    fn start(version: u64, question: &str, author: Author, evidence_only: bool) -> StartRecord {
        StartRecord {
            version,
            question: question.into(),
            author,
            evidence_only,
            mode: "hybrid".into(),
            ..StartRecord::default()
        }
    }

    fn notes(texts: &[(&str, &str)]) -> EvidenceRecord {
        EvidenceRecord {
            strength: Strength::Strong,
            excerpts: texts.iter().map(|(id, text)| excerpt(id, text)).collect(),
            index_revision: "vault:1:10".into(),
        }
    }

    fn logged() -> (tempfile::TempDir, Arc<SessionStore>, InterviewRepo) {
        let directory = tempfile::tempdir().expect("temp dir");
        let store = Arc::new(SessionStore::create(directory.path(), "interview").expect("log"));
        let repo = InterviewRepo::new();
        repo.begin(Some(Arc::clone(&store)));
        (directory, store, repo)
    }

    #[test]
    fn an_answer_is_never_grounded_without_stored_evidence() {
        let repo = InterviewRepo::new();
        // Told to answer from the notes, and there are none on record.
        let meta = repo.started(start(1, "How did you scale it?", Author::Classic, true));
        assert_eq!(meta.basis, Basis::Live);

        // With the notes on record, the same claim holds.
        repo.evidence(
            2,
            "What broke?",
            TurnKind::Experience,
            notes(&[("c1", "The queue.")]),
        );
        let meta = repo.started(start(2, "What broke?", Author::Classic, true));
        assert_eq!(meta.basis, Basis::Grounded);

        // Notes on record but an answer that was free to use its own
        // knowledge is still live.
        repo.evidence(
            3,
            "And then?",
            TurnKind::Experience,
            notes(&[("c2", "We paged.")]),
        );
        let meta = repo.started(start(3, "And then?", Author::Classic, false));
        assert_eq!(meta.basis, Basis::Live);
    }

    #[test]
    fn both_answer_paths_draw_turn_ids_from_one_counter() {
        let repo = InterviewRepo::new();
        let classic = repo.started(start(1, "First question?", Author::Classic, false));
        let live = repo.started(start(2, "Second question?", Author::Agent02, false));
        let again = repo.started(start(3, "Third question?", Author::Classic, false));

        assert_eq!(
            (classic.turn_id, live.turn_id, again.turn_id),
            (1, 2, 3),
            "interleaved paths must neither share nor skip a turn id"
        );
        assert!(classic.opened.is_some() && live.opened.is_some());
    }

    #[test]
    fn the_same_question_again_is_a_new_version_of_the_same_turn() {
        let repo = InterviewRepo::new();
        let first = repo.started(start(1, "How did you scale it?", Author::Classic, false));
        let again = repo.started(start(2, "how did you scale it", Author::Classic, false));

        assert_eq!(first.turn_id, again.turn_id);
        assert!(again.opened.is_none());
        assert_eq!(repo.snapshot().turns[0].answers.len(), 2);
    }

    #[test]
    fn a_joined_answer_lands_in_the_turn_it_was_sent_to() {
        let repo = InterviewRepo::new();
        let first = repo.started(start(1, "Design a rate limiter.", Author::Classic, false));
        repo.join_next(first.turn_id);
        let joined = repo.started(start(2, "What is on the screen?", Author::Classic, false));
        let after = repo.started(start(3, "Something else?", Author::Classic, false));

        assert_eq!(joined.turn_id, first.turn_id);
        assert_ne!(after.turn_id, first.turn_id, "the join is used once");
    }

    #[test]
    fn notes_found_while_the_question_was_asked_ground_agent_02() {
        let repo = InterviewRepo::new();
        repo.pending(
            Author::Agent02,
            "How did you migrate Kafka?",
            SearchRecord {
                raw: "How did you migrate Kafka?".into(),
                query: "migrate kafka".into(),
                mode: "hybrid".into(),
                elapsed_ms: 212,
                hits: vec![SearchHit {
                    id: "c1".into(),
                    score: 0.6,
                }],
                index_revision: "vault:1:10".into(),
                from_cache: false,
            },
            Some(notes(&[("c1", "Moved to Redpanda in 2024.")])),
        );
        let meta = repo.started(start(
            7,
            "How did you migrate Kafka?",
            Author::Agent02,
            true,
        ));

        assert_eq!(meta.basis, Basis::Grounded);
        assert_eq!(meta.author, Author::Agent02);
        let state = repo.snapshot();
        let turn = state.turn(meta.turn_id).unwrap();
        assert_eq!(turn.searches.len(), 1);
        assert!(turn.searches[0].hit);
        assert_eq!(turn.answer(7).unwrap().evidence, vec!["c1"]);
    }

    #[test]
    fn notes_that_arrive_mid_answer_report_the_change() {
        let repo = InterviewRepo::new();
        repo.started(start(
            4,
            "Tell me about the outage.",
            Author::Agent02,
            false,
        ));
        let meta = repo.evidence(
            4,
            "Tell me about the outage.",
            TurnKind::Experience,
            notes(&[("c9", "A bad deploy.")]),
        );
        assert!(meta.became_grounded);
        assert!(repo
            .basis_changed(4, Part::Grounded, Basis::Grounded, "notes arrived", None)
            .is_some());
        assert_eq!(repo.snapshot().turns[0].answers[0].basis, Basis::Grounded);
    }

    #[test]
    fn a_grounded_answer_is_split_into_its_two_parts() {
        let repo = InterviewRepo::new();
        repo.evidence(1, "q?", TurnKind::Experience, notes(&[("c1", "note")]));
        repo.started(start(1, "q?", Author::Classic, true));
        repo.delta(1, false, Part::Grounded, "From the notes. ");
        repo.delta(1, false, Part::Live, "In general, too.");

        let answer = repo.snapshot().turns[0].answers[0].clone();
        assert_eq!(answer.text, "From the notes. ");
        assert_eq!(answer.live_text, "In general, too.");
    }

    #[test]
    fn replaying_the_log_reproduces_the_projection() {
        let (_directory, store, repo) = logged();
        repo.set_switch("diagrams", "always");
        repo.evidence(
            1,
            "How did you scale it?",
            TurnKind::Experience,
            notes(&[("c1", "Sharded.")]),
        );
        repo.started(start(1, "How did you scale it?", Author::Classic, true));
        repo.delta(1, false, Part::Grounded, &"word ".repeat(120));
        repo.finished(
            1,
            false,
            AnswerState::Done,
            "We sharded.",
            "Generally, shard.",
            None,
            80,
            900,
        );
        repo.diagram(
            1,
            "data_flow",
            "flowchart",
            "flowchart LR\nA-->B",
            &["A sends to B.".to_owned()],
            true,
        );
        repo.code(
            1,
            vec![CodeArtifact {
                id: "1-0".into(),
                language: "rust".into(),
                code: "fn main() {}".into(),
                ..CodeArtifact::default()
            }],
        );
        repo.attachment(1, "s1", "screen", "", "A stack trace.", false);
        repo.started(start(2, "Something else?", Author::Agent02, false));
        repo.finished(
            2,
            false,
            AnswerState::Superseded,
            "Half",
            "",
            Some("superseded".into()),
            0,
            0,
        );
        repo.set_answerer(Answerer::Agent02);

        let live = repo.snapshot();
        let replayed = project(&SessionStore::read(store.path()).expect("read"));

        assert_eq!(
            serde_json::to_string(&replayed).unwrap(),
            serde_json::to_string(&live).unwrap(),
            "the log must reproduce the screen byte for byte"
        );
        assert_eq!(live.turns[1].answers[0].state, AnswerState::Superseded);
    }

    #[test]
    fn a_log_with_a_truncated_last_line_still_restores_the_rest() {
        let (_directory, store, repo) = logged();
        repo.started(start(1, "First?", Author::Classic, false));
        repo.finished(1, false, AnswerState::Done, "Done.", "", None, 1, 2);
        repo.started(start(2, "Second?", Author::Classic, false));
        // The process died while writing the next line.
        std::fs::OpenOptions::new()
            .append(true)
            .open(store.path())
            .and_then(|mut file| {
                std::io::Write::write_all(&mut file, b"{\"kind\":\"workspace\",\"at_")
            })
            .expect("truncated tail");

        let restored = InterviewRepo::new();
        restored.restore(&SessionStore::read(store.path()).expect("read"), None);
        let state = restored.snapshot();

        assert_eq!(state.turns.len(), 2);
        assert_eq!(state.turns[0].answers[0].text, "Done.");
        assert_eq!(
            state.turns[1].answers[0].state,
            AnswerState::Cancelled,
            "an answer cut off by the crash says so"
        );
        // And the next turn does not reuse an id.
        let next = restored.started(start(3, "Third?", Author::Classic, false));
        assert_eq!(next.turn_id, 3);
    }

    #[test]
    fn a_streaming_answer_is_checkpointed_so_a_crash_keeps_most_of_it() {
        let (_directory, store, repo) = logged();
        repo.started(start(1, "Explain it.", Author::Classic, false));
        for _ in 0..30 {
            repo.delta(1, false, Part::Live, &"x".repeat(50));
        }
        // No `finished`: the app is killed here.
        let mut state = project(&SessionStore::read(store.path()).expect("read"));
        state.close_open_answers();

        let kept = state.turns[0].answers[0].text.chars().count();
        assert!(kept >= 1_200, "only {kept} of 1500 characters survived");
    }

    #[test]
    fn a_repeated_question_is_answered_from_the_interview() {
        let repo = InterviewRepo::new();
        let ids = vec!["c1".to_owned()];
        assert!(repo
            .cached_grounded("How did you scale it?", &ids)
            .is_none());

        repo.evidence(
            1,
            "How did you scale it?",
            TurnKind::Experience,
            notes(&[("c1", "Sharded.")]),
        );
        repo.started(start(1, "How did you scale it?", Author::Classic, true));
        repo.finished(
            1,
            false,
            AnswerState::Done,
            "We sharded by tenant.",
            "",
            None,
            1,
            2,
        );

        let cached = repo
            .cached_grounded("how did you scale it", &ids)
            .expect("cached");
        assert_eq!(cached.text, "We sharded by tenant.");
        assert_eq!(cached.turn_id, 1);
        assert!(
            repo.cached_grounded("How did you scale it?", &["c2".to_owned()])
                .is_none(),
            "different notes are a different answer"
        );
    }

    #[test]
    fn a_live_answer_is_never_served_as_a_cached_grounded_one() {
        let repo = InterviewRepo::new();
        repo.started(start(1, "What is a B-tree?", Author::Classic, false));
        repo.finished(
            1,
            false,
            AnswerState::Done,
            "A balanced tree.",
            "",
            None,
            1,
            2,
        );
        assert!(repo
            .cached_grounded("What is a B-tree?", &["c1".to_owned()])
            .is_none());
    }

    #[test]
    fn the_search_cache_misses_when_the_index_changes() {
        let repo = InterviewRepo::new();
        repo.cache_put(&search_cache_key("kafka redpanda", "vault:1:10"), 7_u32);

        assert_eq!(
            repo.cache_get::<u32>(&search_cache_key("Kafka  Redpanda", "vault:1:10"))
                .as_deref(),
            Some(&7)
        );
        assert!(repo
            .cache_get::<u32>(&search_cache_key("kafka redpanda", "vault:1:11"))
            .is_none());
    }

    #[test]
    fn cached_searches_are_recorded_but_not_counted_as_searches() {
        let repo = InterviewRepo::new();
        let search = |from_cache| SearchRecord {
            query: "kafka".into(),
            from_cache,
            ..SearchRecord::default()
        };
        repo.search(1, "Kafka?", TurnKind::Knowledge, search(false));
        repo.search(2, "Kafka?", TurnKind::Knowledge, search(true));

        assert_eq!(repo.searches_performed(), 1);
        assert_eq!(
            repo.snapshot().turns[0].searches.len(),
            2,
            "both are on record"
        );
    }

    #[test]
    fn a_new_interview_keeps_the_standing_choices_and_nothing_else() {
        let repo = InterviewRepo::new();
        repo.set_switch("notesFirst", "off");
        repo.set_answerer(Answerer::Agent02);
        repo.started(start(1, "q?", Author::Classic, false));

        repo.begin(None);
        let state = repo.snapshot();
        assert!(state.turns.is_empty());
        assert!(!state.switches.notes_first);
        assert_eq!(state.answerer, Answerer::Agent02);
    }

    #[test]
    fn a_switch_flipped_mid_answer_applies_from_the_next_turn() {
        let repo = InterviewRepo::new();

        // Turn 1: the pipeline takes its snapshot, then the person flips
        // Notes first off while the answer is still streaming.
        let snapshot = repo.switches();
        repo.evidence(
            1,
            "How did you scale it?",
            TurnKind::Experience,
            notes(&[("c1", "Sharded.")]),
        );
        let first = repo.started(start(
            1,
            "How did you scale it?",
            Author::Classic,
            snapshot.two_part(true),
        ));
        assert!(repo.set_switch("notesFirst", "off").is_some());
        repo.delta(1, false, Part::Grounded, "We sharded by tenant.");
        repo.finished(
            1,
            false,
            AnswerState::Done,
            "We sharded by tenant.",
            "",
            None,
            1,
            2,
        );

        // Turn 2 takes a new snapshot and follows the change.
        let snapshot = repo.switches();
        repo.evidence(
            2,
            "What broke first?",
            TurnKind::Experience,
            notes(&[("c2", "The queue.")]),
        );
        let second = repo.started(start(
            2,
            "What broke first?",
            Author::Agent02,
            snapshot.two_part(true),
        ));

        assert_eq!(
            first.basis,
            Basis::Grounded,
            "the running answer kept its switches"
        );
        assert_eq!(second.basis, Basis::Live, "the next turn used the new ones");
        let state = repo.snapshot();
        assert_eq!(state.turns[0].answers[0].state, AnswerState::Done);
        assert_eq!(state.switch_changes.len(), 1, "the change is on the record");
    }

    #[test]
    fn every_switch_can_be_flipped_and_flipped_back_during_one_interview() {
        let repo = InterviewRepo::new();
        for (name, there, back) in [
            ("notesFirst", "off", "on"),
            ("diagrams", "always", "auto"),
            ("codingTests", "off", "on"),
            ("screensJoin", "off", "on"),
        ] {
            assert!(repo.set_switch(name, there).is_some(), "{name} → {there}");
            assert_eq!(repo.switches().word(name), there);
            assert!(repo.set_switch(name, back).is_some(), "{name} → {back}");
        }
        assert_eq!(repo.switches(), LiveSwitches::default());
        assert_eq!(repo.snapshot().switch_changes.len(), 8);
    }

    #[test]
    fn a_line_that_asks_nothing_joins_the_current_turn() {
        let repo = InterviewRepo::new();
        let first = repo.started(start(
            1,
            "Implement a thread-safe LRU cache in Java.",
            Author::Agent02,
            false,
        ));
        let filler = repo.started(start(
            2,
            "Give me a second and I'll think on that.",
            Author::Agent02,
            false,
        ));
        let thinking = repo.started(start(3, "Thinking.", Author::Agent02, false));
        let next = repo.started(start(
            4,
            "How does get behave when an entry expires?",
            Author::Agent02,
            false,
        ));

        assert_eq!(filler.turn_id, first.turn_id);
        assert_eq!(thinking.turn_id, first.turn_id);
        assert_ne!(next.turn_id, first.turn_id);
        assert_eq!(repo.snapshot().turns.len(), 2);
    }

    #[test]
    fn a_follow_up_that_starts_with_a_preamble_still_gets_its_own_turn() {
        let (_directory, store, repo) = logged();
        let first = repo.started(start(
            1,
            "Implement a thread-safe LRU cache in Java.",
            Author::Agent02,
            false,
        ));
        // The first reading of the follow-up is only its preamble.
        let early = repo.started(start(
            2,
            "Assume we do want expiry checked on put.",
            Author::Agent02,
            false,
        ));
        assert_eq!(early.turn_id, first.turn_id);
        // Then the question arrives, on the same answer version.
        let late = repo.started(start(
            2,
            "Assume we do want expiry checked on put. Walk me through how your lazy eviction works on get?",
            Author::Agent02,
            false,
        ));
        assert_ne!(late.turn_id, first.turn_id);
        let state = repo.snapshot();
        assert_eq!(state.turns.len(), 2);
        assert_eq!(
            state.turns[0].answers.len(),
            1,
            "the version left the first turn"
        );
        assert_eq!(state.turns[1].answers.len(), 1);
        // And the log reproduces it.
        let replayed = project(&SessionStore::read(store.path()).unwrap());
        assert_eq!(
            serde_json::to_string(&replayed).unwrap(),
            serde_json::to_string(&state).unwrap()
        );
    }

    #[test]
    fn a_switch_set_to_what_it_already_is_records_nothing() {
        let repo = InterviewRepo::new();
        assert!(repo.set_switch("notesFirst", "on").is_none());
        assert!(repo.set_switch("notesFirst", "off").is_some());
        assert_eq!(repo.snapshot().switch_changes.len(), 1);
    }

    #[test]
    fn old_logs_without_workspace_events_project_to_an_empty_interview() {
        let events = vec![
            SessionEvent::Started { at_ms: 0 },
            SessionEvent::Question {
                at_ms: 5,
                text: "q".into(),
                topics: vec![],
            },
        ];
        assert!(project(&events).turns.is_empty());
    }
}

#[cfg(test)]
mod question_heard_tests {
    use super::*;

    #[test]
    fn a_question_from_the_call_gets_its_turn_before_any_answer() {
        let repo = InterviewRepo::new();
        repo.begin(None);
        let opened = repo
            .question_heard(
                "How would you design a rate limiter for a public API?",
                TurnKind::Other,
                true,
            )
            .expect("a turn");
        let state = repo.snapshot();
        assert_eq!(state.turns.len(), 1);
        assert!(
            state.turns[0].answers.is_empty(),
            "shown before anybody answers"
        );
        assert_eq!(opened.turn_id, state.turns[0].turn_id);
    }

    #[test]
    fn the_same_question_read_again_opens_nothing() {
        let repo = InterviewRepo::new();
        repo.begin(None);
        repo.question_heard(
            "How does a HashMap handle collisions?",
            TurnKind::Other,
            true,
        );
        assert!(repo
            .question_heard(
                "how does a hashmap handle collisions",
                TurnKind::Other,
                true
            )
            .is_none());
        assert_eq!(repo.snapshot().turns.len(), 1);
    }

    #[test]
    fn a_question_still_being_refined_revises_its_own_turn() {
        let repo = InterviewRepo::new();
        repo.begin(None);
        let first = repo
            .question_heard(
                "How would you design a rate limiter?",
                TurnKind::Other,
                true,
            )
            .expect("opened");
        let revised = repo
            .question_heard(
                "How would you design a rate limiter for fifty thousand requests a second?",
                TurnKind::Other,
                false,
            )
            .expect("revised");
        assert_eq!(revised.turn_id, first.turn_id);
        let state = repo.snapshot();
        assert_eq!(state.turns.len(), 1);
        assert!(state.turns[0].question.contains("fifty thousand"));
    }

    #[test]
    fn small_talk_is_not_a_turn() {
        let repo = InterviewRepo::new();
        repo.begin(None);
        assert!(repo
            .question_heard("Okay.", TurnKind::Other, true)
            .is_none());
        assert!(repo.snapshot().turns.is_empty());
    }

    #[test]
    fn the_answer_joins_the_turn_the_question_opened() {
        let repo = InterviewRepo::new();
        repo.begin(None);
        let opened = repo
            .question_heard(
                "Tell me about a production incident you led.",
                TurnKind::Other,
                true,
            )
            .expect("opened");
        // The answer arrives with slightly different wording of the question.
        repo.started(StartRecord {
            version: 7,
            question: "tell me about a production incident you have led".to_owned(),
            ..StartRecord::default()
        });
        let state = repo.snapshot();
        assert_eq!(state.turns.len(), 1, "no second turn for the answer");
        assert_eq!(state.turn_of(7), Some(opened.turn_id));
    }
}

#[cfg(test)]
mod repeat_tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        content_words(text)
    }

    #[test]
    fn the_same_question_in_other_words_is_a_repeat() {
        // The live run's two wordings of one question.
        let first = words("How would you design a rate limiter for a public API that handles fifty thousand requests per second? Walk me through it.");
        let again = words("How would you design a token bucket rate limiter for a public API that handles fifty thousand requests per second?");
        assert!(same_question(&first, &again));
        // Re-worded with context added, as the reader does.
        let reworded = words("How would you design a rate limiter for a public API that handles fifty thousand requests per second? Walk me through the architecture, keeping the token bucket rate limiter thread safe across nodes.");
        assert!(same_question(&first, &reworded));
    }

    #[test]
    fn a_follow_up_on_the_same_subject_is_not_a_repeat() {
        let first = words("Walk me through how you designed the multi-agent orchestration layer in SonicMind Connect.");
        let follow = words("In SonicMind Connect's multi-agent orchestration layer, what prevents a retry from repeating a side effect?");
        assert!(!same_question(&first, &follow));
        let other =
            words("How would you keep those rate limits consistent across several data centres?");
        let limiter = words("How would you design a rate limiter for a public API that handles fifty thousand requests per second?");
        assert!(!same_question(&other, &limiter));
    }

    #[test]
    fn a_short_question_is_never_a_repeat() {
        assert!(!same_question(&words("Why?"), &words("Why?")));
        assert!(!same_question(
            &words("And then what?"),
            &words("And then what?")
        ));
    }

    #[test]
    fn any_finished_answer_is_found_again_live_or_grounded() {
        let repo = InterviewRepo::new();
        repo.begin(None);
        repo.started(StartRecord {
            version: 1,
            question: "How would you design a rate limiter for a public API that handles fifty thousand requests per second?".to_owned(),
            ..StartRecord::default()
        });
        repo.finished(
            1,
            false,
            AnswerState::Done,
            "A token bucket per client.",
            "",
            None,
            10,
            20,
        );
        let found = repo
            .answered_before("How would you design a token bucket rate limiter for a public API handling fifty thousand requests per second?")
            .expect("the repeat is found");
        assert_eq!(found.text, "A token bucket per client.");
        assert!(repo
            .answered_before("Tell me about your last team.")
            .is_none());
    }

    #[test]
    fn the_very_same_short_question_is_a_repeat() {
        // Live Stage B: "Walk me through the architecture." twice, two content
        // words, never found again.
        let repo = InterviewRepo::new();
        repo.begin(None);
        repo.started(StartRecord {
            version: 1,
            question: "Walk me through the architecture.".to_owned(),
            ..StartRecord::default()
        });
        repo.finished(
            1,
            false,
            AnswerState::Done,
            "Gateway, limiter, store.",
            "",
            None,
            10,
            20,
        );
        assert!(repo
            .answered_before("Walk me through the architecture?")
            .is_some());
        assert!(repo
            .answered_before("Walk me through the deployment.")
            .is_none());
        assert!(repo.answered_before("Tell me more").is_none());
    }

    #[test]
    fn a_request_without_a_question_mark_is_a_question() {
        assert!(is_request(
            "Erzählen Sie mir von der komplexesten Java-Anwendung, die Sie entwickelt haben."
        ));
        assert!(is_request(
            "Tell me about the most complex Java application you have developed."
        ));
        assert!(!is_request("Hi hoffe du fühlst dich gut - fangen wir an."));
        assert!(!is_request("Give me a second."));
        assert!(asks_something(
            "Erklären Sie die interne Funktionsweise von Spring-Transaktionen.",
            TurnKind::Other
        ));
    }

    #[test]
    fn a_repeat_worded_in_full_finds_the_answer_through_its_goal() {
        // Live Stage B: filed as "Walk me through the architecture.", asked
        // again as "Walk me through the architecture of a rate limiter for a
        // public API that handles fifty thousand requests per second."
        let repo = InterviewRepo::new();
        repo.begin(None);
        repo.note_goal(1, "Explain the architecture of a rate limiter for a public API handling fifty thousand requests per second");
        repo.started(StartRecord {
            version: 1,
            question: "Walk me through the architecture.".to_owned(),
            ..StartRecord::default()
        });
        repo.finished(
            1,
            false,
            AnswerState::Done,
            "Gateway, limiter, store.",
            "",
            None,
            10,
            20,
        );
        let again = "Walk me through the architecture of a rate limiter for a public API that handles fifty thousand requests per second.";
        assert_eq!(
            repo.answered_before(again).map(|cached| cached.turn_id),
            Some(1)
        );
        assert!(repo
            .answered_before("How do you handle distributed transactions across services?")
            .is_none());
    }

    #[test]
    fn an_ask_beside_the_filed_question_finds_the_answer_too() {
        let repo = InterviewRepo::new();
        repo.begin(None);
        repo.started(StartRecord {
            version: 1,
            question: "Walk me through the architecture.".to_owned(),
            ..StartRecord::default()
        });
        repo.finished(
            1,
            false,
            AnswerState::Done,
            "Gateway, limiter, store.",
            "",
            None,
            10,
            20,
        );
        let full = "How would you design a rate limiter for a public API that handles fifty thousand requests per second?";
        assert!(repo.answered_before(full).is_none());
        repo.remember_asks(1, &[full.to_owned()]);
        assert_eq!(
            repo.answered_before(full).map(|cached| cached.turn_id),
            Some(1)
        );
    }
}

#[cfg(test)]
mod diagram_steps_tests {
    use super::*;

    #[test]
    fn a_diagram_keeps_its_steps_on_the_record() {
        let repo = InterviewRepo::new();
        repo.begin(None);
        repo.started(StartRecord {
            version: 1,
            question: "How would you design a rate limiter?".to_owned(),
            ..StartRecord::default()
        });
        let steps = vec![
            "The client calls the API gateway.".to_owned(),
            "The gateway asks Redis for a token.".to_owned(),
        ];
        repo.diagram(
            1,
            "data_flow",
            "flowchart",
            "flowchart LR\nA-->B",
            &steps,
            false,
        );
        let state = repo.snapshot();
        let diagram = state.turns[0].answers[0].diagram.as_ref().expect("diagram");
        assert_eq!(diagram.steps, steps);
    }
}
