//! Answer events, recorded and then shown.
//!
//! Every answer path — the classic stream, the hosted run, an attached ask,
//! Agent 02 — announces itself through here. Each function writes to the
//! interview repository first and emits to the windows second, so the record
//! is never behind the screen, and adds what the workspace needs to the
//! payload: the turn the answer belongs to, what it stands on, who wrote it.
//!
//! The additions are merged into the existing payloads rather than replacing
//! them. An older overlay or phone ignores fields it does not know.

use serde::Serialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager as _};

use crate::answer::diagram::{DiagramReady, DIAGRAM_EVENT};
use crate::answer::engine::{
    AnswerDelta, AnswerDone, AnswerError, AnswerStarted, AnswerVariant, DELTA_EVENT, DONE_EVENT,
    ERROR_EVENT, STARTED_EVENT,
};
use crate::context::{ContextPackage, EvidenceSource};
use crate::session::repo::{
    EvidenceMeta, EvidenceRecord, SearchRecord, StartRecord, TurnCommitted,
};
use crate::session::workspace::{
    AnswerState, Author, Basis, CodeArtifact, Excerpt, Part, Retriever, SearchHit, Strength,
    TurnKind, TurnOrigin,
};
use crate::state::AppState;

/// The notes an answer was given, shown before its first word.
pub const EVIDENCE_EVENT: &str = "answer://evidence";
/// Code parsed out of a finished answer.
pub const CODE_EVENT: &str = "answer://code";
/// What an answer part stands on changed after it started.
pub const BASIS_CHANGED_EVENT: &str = "answer://basis-changed";
/// A turn came into existence.
pub const TURN_COMMITTED_EVENT: &str = "turn://committed";
/// A screenshot or file joined a turn.
pub const TURN_ATTACHMENT_EVENT: &str = "turn://attachment";
/// How many words of an answer Agent 02 has spoken so far. Display only.
pub const SPOKEN_EVENT: &str = "answer://spoken";
/// A live switch changed.
pub const SWITCHES_EVENT: &str = "live://switches-changed";
/// Who answers changed.
pub const ANSWERER_EVENT: &str = "live://answerer-changed";

/// The line that separates the short answer from the notes from what the
/// model adds on its own. Chosen to be something no answer says by accident.
pub const LIVE_MARKER: &str = "[[LIVE]]";

/// How an answer announces itself.
#[derive(Debug, Clone, Copy, Default)]
pub struct Announce {
    pub author: Author,
    pub origin: TurnOrigin,
    /// The answer was told to answer from the notes only.
    pub evidence_only: bool,
    /// Known kind, when the caller has a better one than the wording gives.
    pub kind: Option<TurnKind>,
    pub from_cache: bool,
}

fn merged<T: Serialize>(payload: &T, extra: Value) -> Value {
    let mut value = serde_json::to_value(payload).unwrap_or_else(|_| json!({}));
    if let (Some(object), Value::Object(extra)) = (value.as_object_mut(), extra) {
        object.extend(extra);
    }
    value
}

pub fn turn_committed(app: &AppHandle, opened: Option<&TurnCommitted>) {
    if let Some(opened) = opened {
        let _ = app.emit(TURN_COMMITTED_EVENT, opened);
    }
}

/// An answer has started.
pub fn started(app: &AppHandle, started: &AnswerStarted, how: Announce) -> tauri::Result<()> {
    let state = app.state::<AppState>();
    state.lifecycle.touch();
    let kind = how.kind.unwrap_or_else(|| {
        crate::retrieval::kind::classify_with_mode(&started.question, started.answer_mode)
    });
    let meta = state.interview.started(StartRecord {
        version: started.version,
        review: started.variant == AnswerVariant::Grounded,
        question: started.question.clone(),
        kind,
        origin: how.origin,
        mode: started.answer_mode.as_str().to_owned(),
        provider: started.provider.clone(),
        model: started.model.clone(),
        author: how.author,
        evidence_only: how.evidence_only,
        from_cache: how.from_cache,
    });
    turn_committed(app, meta.opened.as_ref());
    if let Some(evidence) = &meta.evidence {
        let _ = app.emit(EVIDENCE_EVENT, evidence);
    }
    app.emit(
        STARTED_EVENT,
        merged(
            started,
            json!({
                "turnId": meta.turn_id,
                "kind": meta.kind,
                "basis": meta.basis,
                "author": meta.author,
                "fromCache": meta.from_cache,
                // Kept for older clients, and now derived: nothing is
                // "grounded" that has no stored evidence.
                "grounded": meta.basis == Basis::Grounded || started.grounded,
            }),
        ),
    )
}

/// A fragment of a streaming answer.
pub fn delta(app: &AppHandle, delta: &AnswerDelta, part: Part) -> tauri::Result<()> {
    let state = app.state::<AppState>();
    let turn_id = state.interview.delta(
        delta.version,
        delta.variant == AnswerVariant::Grounded,
        part,
        &delta.text,
    );
    app.emit(
        DELTA_EVENT,
        merged(delta, json!({ "turnId": turn_id, "part": part })),
    )
}

/// An answer finished. `done.text` is the primary text — the short answer from
/// the notes when there is one — and `live_text` what the model added.
pub fn done(app: &AppHandle, done: &AnswerDone, live_text: &str) -> tauri::Result<()> {
    let state = app.state::<AppState>();
    let turn_id = state.interview.finished(
        done.version,
        done.variant == AnswerVariant::Grounded,
        AnswerState::Done,
        &done.text,
        live_text,
        None,
        done.first_token_ms,
        done.total_ms,
    );
    let emitted = app.emit(
        DONE_EVENT,
        merged(done, json!({ "turnId": turn_id, "liveText": live_text })),
    );
    if done.variant != AnswerVariant::Grounded {
        audit_grounded(app, done.version);
        // Code cards, parsed once, at the end, from every answer path. A turn
        // reopened later reads them from the record instead.
        let state = app.state::<AppState>();
        if state.interview.code_for(done.version).is_empty() {
            let full = if live_text.is_empty() {
                done.text.clone()
            } else {
                format!("{}\n\n{live_text}", done.text)
            };
            code(
                app,
                done.version,
                crate::answer::coding::parse_artifacts(done.version, &full),
            );
        }
    }
    emitted
}

/// How an error message says the answer ended.
pub fn state_for(message: &str) -> AnswerState {
    let lower = message.to_lowercase();
    if lower.contains("superseded") {
        AnswerState::Superseded
    } else if lower.contains("cancelled") || lower.contains("canceled") {
        AnswerState::Cancelled
    } else {
        AnswerState::Error
    }
}

/// An answer failed, was cancelled, or was replaced. Whatever had streamed
/// stays in the record.
pub fn error(app: &AppHandle, failure: &AnswerError) -> tauri::Result<()> {
    let state = app.state::<AppState>();
    let turn_id = state.interview.finished(
        failure.version,
        failure.variant == AnswerVariant::Grounded,
        state_for(&failure.message),
        "",
        "",
        Some(failure.message.clone()),
        0,
        0,
    );
    app.emit(ERROR_EVENT, merged(failure, json!({ "turnId": turn_id })))
}

/// A diagram for an answer already on screen.
pub fn diagram(app: &AppHandle, ready: &DiagramReady, required: bool) -> tauri::Result<()> {
    let state = app.state::<AppState>();
    let turn_id = state.interview.diagram(
        ready.version,
        ready.diagram.kind.as_str(),
        ready.diagram.grammar.as_str(),
        &ready.diagram.mermaid,
        &ready.diagram.steps,
        required,
    );
    app.emit(
        DIAGRAM_EVENT,
        merged(ready, json!({ "turnId": turn_id, "required": required })),
    )
}

/// Code parsed from a finished answer.
pub fn code(app: &AppHandle, version: u64, artifacts: Vec<CodeArtifact>) {
    if artifacts.is_empty() {
        return;
    }
    let state = app.state::<AppState>();
    let turn_id = state.interview.code(version, artifacts.clone());
    let _ = app.emit(
        CODE_EVENT,
        json!({ "turnId": turn_id, "version": version, "artifacts": artifacts }),
    );
}

/// Tell the windows about evidence the repository has just stored.
pub fn evidence_recorded(app: &AppHandle, meta: &EvidenceMeta) {
    turn_committed(app, meta.opened.as_ref());
    let _ = app.emit(EVIDENCE_EVENT, meta);
    if meta.became_grounded {
        basis_changed(
            app,
            meta.version,
            Part::Grounded,
            Basis::Grounded,
            "the notes arrived while the answer was being given",
            None,
        );
    }
}

/// Change what an answer part stands on, on the record and on screen.
pub fn basis_changed(
    app: &AppHandle,
    version: u64,
    part: Part,
    basis: Basis,
    reason: &str,
    sentence: Option<String>,
) {
    let state = app.state::<AppState>();
    let Some(turn_id) =
        state
            .interview
            .basis_changed(version, part, basis, reason, sentence.clone())
    else {
        return;
    };
    let _ = app.emit(
        BASIS_CHANGED_EVENT,
        json!({
            "turnId": turn_id,
            "version": version,
            "part": part,
            "basis": basis,
            "reason": reason,
            "sentence": sentence,
        }),
    );
}

/// Names and numbers in a grounded answer that none of its notes contain.
///
/// The deterministic half of the supervisor's grounding check, the same rule
/// Agent 02's spoken answers are held to: paraphrase is fine, a new fact is
/// not. Citations are removed first; a chunk id is not a claim.
pub fn unsupported_in_grounded(text: &str, question: &str, excerpts: &[String]) -> Vec<String> {
    // Code is not a claim about anybody: its numbers are literals.
    let mut prose = String::with_capacity(text.len());
    let mut in_fence = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            prose.push_str(line);
            prose.push('\n');
        }
    }
    let mut clean = String::with_capacity(prose.len());
    let mut depth = 0_u32;
    for character in prose.chars() {
        match character {
            '[' => depth += 1,
            ']' if depth > 0 => depth -= 1,
            _ if depth == 0 => clean.push(character),
            _ => {}
        }
    }
    let mut sources: Vec<&str> = excerpts.iter().map(String::as_str).collect();
    sources.push(question);
    // Only what the notes would have to back up: a number anywhere, or a name
    // in a sentence about the candidate. "G1GC", "CPU" or "API" in a general
    // sentence is engineering vocabulary, not a claim about anyone.
    crate::live::prethink::unsupported_claims(&clean, &sources)
        .into_iter()
        // Big-O notation is analysis, not a claim: O(n), O(log n).
        .filter(|claim| !claim.starts_with("O("))
        .filter(|claim| {
            // A measured number ("40%", "2024", "3x"), not a name with a
            // digit in it ("G1GC", "S3").
            claim.chars().next().is_some_and(|c| c.is_ascii_digit())
                || clean
                    // A heading line ends where the line ends.
                    .split_inclusive(['.', '!', '?', '\n'])
                    .filter(|sentence| sentence.contains(claim.as_str()))
                    .any(is_personal)
        })
        .collect()
}

/// Whether a sentence states the candidate's own history: first person, and
/// not an opinion or a plan. "We moved to ZGC" is a claim the notes must
/// hold; "I'd pick ZGC" is advice anyone may give.
fn is_personal(sentence: &str) -> bool {
    let words: Vec<String> = sentence
        .split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '\u{2019}')
        .map(|word| word.to_lowercase().replace('\u{2019}', "'"))
        .collect();
    let has = |list: &[&str]| words.iter().any(|word| list.contains(&word.as_str()));
    has(&[
        "i", "i'm", "i've", "me", "my", "we", "we've", "we're", "our", "us",
    ]) && !has(&[
        "i'd",
        "we'd",
        "i'll",
        "we'll",
        "would",
        "could",
        "should",
        "might",
        "prefer",
        "recommend",
        "think",
        "suggest",
        "usually",
        "typically",
        "generally",
    ])
}

/// The sentence of `text` that holds `claim`, for the record.
fn sentence_with(text: &str, claim: &str) -> Option<String> {
    text.split_inclusive(['.', '!', '?'])
        .find(|sentence| sentence.contains(claim))
        .map(|sentence| sentence.trim().to_owned())
}

/// Check a finished grounded answer against its notes. A name or number the
/// notes do not hold takes the grounded label away, on the record and on
/// screen, with the reason. Run after `done`, off the stream.
pub fn audit_grounded(app: &AppHandle, version: u64) {
    let state = app.state::<AppState>();
    let Some((text, question, excerpts)) = state.interview.grounding_sources(version) else {
        return;
    };
    let claims = unsupported_in_grounded(&text, &question, &excerpts);
    let Some(first) = claims.first() else {
        return;
    };
    tracing::warn!(target: "answer", version, ?claims, "a grounded answer said what its notes do not");
    basis_changed(
        app,
        version,
        Part::Grounded,
        Basis::Live,
        &format!("not in the notes: {}", claims.join(", ")),
        sentence_with(&text, first),
    );
}

/// The vault excerpts in a package, as the workspace shows them.
///
/// Only the candidate's own notes. Session evidence, screen text and this
/// application's earlier answers never make an answer grounded.
pub fn vault_excerpts(package: &ContextPackage) -> Vec<Excerpt> {
    package
        .evidence
        .iter()
        .filter(|item| item.source == EvidenceSource::Vault)
        .map(|item| {
            let mut parts = item.origin.split(" > ");
            let path = parts.next().unwrap_or_default().to_owned();
            Excerpt {
                id: item.id.clone(),
                path,
                heading: parts.map(str::to_owned).collect(),
                text: item.text.clone(),
                score: 0.0,
                retriever: Retriever::Fused,
            }
        })
        .collect()
}

/// The state of the index a search ran against. A changed note changes it.
pub fn index_revision(state: &AppState) -> String {
    let store = state.vault.store();
    let identity = store.identity().unwrap_or_default();
    store.stats().map_or(identity.clone(), |stats| {
        format!("{identity}:{}:{}", stats.files, stats.chunks)
    })
}

/// Record the search a classic answer made and the notes it was given, and
/// show the notes. Returns whether there are vault notes to answer from.
pub fn classic_evidence(
    app: &AppHandle,
    version: u64,
    package: &ContextPackage,
    search: SearchRecord,
    strong: bool,
) -> bool {
    let state = app.state::<AppState>();
    let kind = crate::retrieval::kind::classify_with_mode(&package.question, package.answer_mode);
    let excerpts = vault_excerpts(package);
    let revision = search.index_revision.clone();
    let opened = state.interview.search(
        version,
        &package.question,
        kind,
        SearchRecord {
            hits: excerpts
                .iter()
                .map(|excerpt| SearchHit {
                    id: excerpt.id.clone(),
                    score: excerpt.score,
                })
                .collect(),
            ..search
        },
    );
    turn_committed(app, opened.as_ref());
    if excerpts.is_empty() {
        return false;
    }
    let meta = state.interview.evidence(
        version,
        &package.question,
        kind,
        EvidenceRecord {
            strength: if strong {
                Strength::Strong
            } else {
                Strength::Partial
            },
            excerpts,
            index_revision: revision,
        },
    );
    evidence_recorded(app, &meta);
    true
}

/// Splits a streaming answer at [`LIVE_MARKER`] without ever showing the
/// marker, or a piece of it, to the reader.
///
/// The marker can arrive split across fragments, so the tail of what has been
/// seen is held back for as long as it could still turn out to be the start of
/// one.
#[derive(Debug)]
pub struct PartSplitter {
    part: Part,
    held: String,
}

impl PartSplitter {
    /// `two_part`: the answer was asked to write the notes part first. Without
    /// it everything is one part and nothing is held back.
    pub const fn new(two_part: bool) -> Self {
        Self {
            part: if two_part { Part::Grounded } else { Part::Live },
            held: String::new(),
        }
    }

    pub const fn part(&self) -> Part {
        self.part
    }

    pub fn push(&mut self, delta: &str) -> Vec<(Part, String)> {
        if self.part == Part::Live {
            return vec![(Part::Live, delta.to_owned())];
        }
        self.held.push_str(delta);
        let mut out = Vec::new();
        if let Some(index) = self.held.find(LIVE_MARKER) {
            let before = self.held[..index].trim_end().to_owned();
            let after = self.held[index + LIVE_MARKER.len()..]
                .trim_start_matches(['\r', '\n', ' '])
                .to_owned();
            self.held.clear();
            self.part = Part::Live;
            if !before.is_empty() {
                out.push((Part::Grounded, before));
            }
            if !after.is_empty() {
                out.push((Part::Live, after));
            }
            return out;
        }
        // Keep back trailing whitespace and anything that could still become
        // the marker; release the rest.
        let keep = marker_prefix_len(&self.held);
        let release_to = self.held.len() - keep;
        let release_to = self.held[..release_to].trim_end().len();
        if release_to > 0 {
            let released: String = self.held.drain(..release_to).collect();
            out.push((Part::Grounded, released));
        }
        out
    }

    /// The stream ended. Whatever was held back was not a marker after all.
    pub fn finish(&mut self) -> Vec<(Part, String)> {
        let rest = std::mem::take(&mut self.held);
        let rest = rest.trim_end();
        if rest.is_empty() {
            Vec::new()
        } else {
            vec![(self.part, rest.to_owned())]
        }
    }
}

/// How many bytes at the end of `text` are a proper prefix of the marker.
fn marker_prefix_len(text: &str) -> usize {
    (1..LIVE_MARKER.len())
        .rev()
        .find(|&len| text.ends_with(&LIVE_MARKER[..len]))
        .unwrap_or(0)
}

/// A finished two-part answer as its two texts: from the notes, and live.
pub fn split_parts(text: &str) -> (String, String) {
    match text.split_once(LIVE_MARKER) {
        Some((grounded, live)) => (grounded.trim().to_owned(), live.trim().to_owned()),
        None => (text.trim().to_owned(), String::new()),
    }
}

/// The first `limit` sentences of a text, for holding a grounded answer to its
/// length whatever the model wrote.
pub fn first_sentences(text: &str, limit: usize) -> (String, String) {
    let mut count = 0;
    let mut in_fence = false;
    let mut previous = '\0';
    let bytes: Vec<(usize, char)> = text.char_indices().collect();
    for (position, &(index, character)) in bytes.iter().enumerate() {
        if text[index..].starts_with("```") {
            in_fence = !in_fence;
        }
        let ends = matches!(character, '.' | '!' | '?')
            && !in_fence
            && previous != '.'
            && bytes
                .get(position + 1)
                .is_none_or(|&(_, next)| next.is_whitespace() || next == '[');
        previous = character;
        if !ends {
            continue;
        }
        // A citation directly after the full stop belongs to the sentence.
        let mut end = index + character.len_utf8();
        let rest = &text[end..];
        let trimmed = rest.trim_start_matches(' ');
        if trimmed.starts_with('[') {
            if let Some(close) = trimmed.find(']') {
                end += (rest.len() - trimmed.len()) + close + 1;
            }
        }
        count += 1;
        if count == limit {
            return (text[..end].trim().to_owned(), text[end..].trim().to_owned());
        }
    }
    (text.trim().to_owned(), String::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(two_part: bool, fragments: &[&str]) -> (String, String) {
        let mut splitter = PartSplitter::new(two_part);
        let mut grounded = String::new();
        let mut live = String::new();
        let mut take = |pieces: Vec<(Part, String)>| {
            for (part, text) in pieces {
                assert!(
                    !text.contains('['),
                    "a piece of the marker reached the reader: {text:?}"
                );
                match part {
                    Part::Grounded => grounded.push_str(&text),
                    Part::Live => live.push_str(&text),
                }
            }
        };
        for fragment in fragments {
            take(splitter.push(fragment));
        }
        take(splitter.finish());
        (grounded, live)
    }

    #[test]
    fn the_marker_splits_an_answer_into_notes_and_live() {
        let (grounded, live) = run(
            true,
            &[
                "We sharded by tenant.\n",
                "[[LIVE]]\n",
                "In general, shard on the hot key.",
            ],
        );
        assert_eq!(grounded, "We sharded by tenant.");
        assert_eq!(live, "In general, shard on the hot key.");
    }

    #[test]
    fn a_marker_cut_across_fragments_is_never_shown() {
        for cut in 1..LIVE_MARKER.len() {
            let (head, tail) = LIVE_MARKER.split_at(cut);
            let first = format!("From the notes.\n{head}");
            let second = format!("{tail}\nFrom knowledge.");
            let (grounded, live) = run(true, &[&first, &second]);
            assert_eq!(grounded, "From the notes.", "cut at {cut}");
            assert_eq!(live, "From knowledge.", "cut at {cut}");
        }
    }

    #[test]
    fn an_answer_with_no_live_part_is_all_from_the_notes() {
        let (grounded, live) = run(true, &["Moved to Redpanda ", "in 2024."]);
        assert_eq!(grounded, "Moved to Redpanda in 2024.");
        assert_eq!(live, "");
    }

    #[test]
    fn a_one_part_answer_streams_straight_through() {
        let mut splitter = PartSplitter::new(false);
        assert_eq!(
            splitter.push("A B-tree is "),
            vec![(Part::Live, "A B-tree is ".to_owned())]
        );
        assert!(splitter.finish().is_empty());
    }

    #[test]
    fn a_finished_answer_splits_the_same_way() {
        assert_eq!(
            split_parts("Short.\n[[LIVE]]\nLonger."),
            ("Short.".to_owned(), "Longer.".to_owned())
        );
        assert_eq!(
            split_parts(" Only notes. "),
            ("Only notes.".to_owned(), String::new())
        );
    }

    #[test]
    fn a_grounded_answer_is_held_to_three_sentences() {
        let (kept, rest) = first_sentences("One. Two [c1]. Three! Four. Five.", 3);
        assert_eq!(kept, "One. Two [c1]. Three!");
        assert_eq!(rest, "Four. Five.");
    }

    #[test]
    fn a_citation_after_the_full_stop_stays_with_its_sentence() {
        let (kept, rest) = first_sentences("We sharded by tenant. [c1] Then we paged.", 1);
        assert_eq!(kept, "We sharded by tenant. [c1]");
        assert_eq!(rest, "Then we paged.");
    }

    #[test]
    fn version_numbers_and_short_answers_are_not_cut() {
        let (kept, rest) = first_sentences("We moved to v2.1 of the API in 2024.", 3);
        assert_eq!(kept, "We moved to v2.1 of the API in 2024.");
        assert_eq!(rest, "");
    }

    #[test]
    fn a_grounded_answer_may_paraphrase_its_notes_but_not_add_to_them() {
        let notes =
            vec!["Work/Kafka.md Migration We moved settlement to Redpanda in 2024.".to_owned()];
        let question = "How did you migrate the Kafka cluster?";

        assert!(
            unsupported_in_grounded(
                "We moved settlement over to Redpanda in 2024. [c1]",
                question,
                &notes
            )
            .is_empty(),
            "a paraphrase with a citation is fine"
        );
        assert_eq!(
            unsupported_in_grounded(
                "We moved to Redpanda in 2024 and cut costs by 40%.",
                question,
                &notes
            ),
            vec!["40%".to_owned()],
        );
        assert_eq!(
            unsupported_in_grounded("At Stripe we moved to Redpanda.", question, &notes),
            vec!["Stripe".to_owned()],
        );
        // Found in the live run: general vocabulary is not a claim.
        assert!(
            unsupported_in_grounded(
                "For low latency, G1GC or ZGC keeps pauses short. The API layer stays stateless.",
                question,
                &notes
            )
            .is_empty(),
            "an acronym in a general sentence is not a personal claim"
        );
        assert_eq!(
            unsupported_in_grounded("We tuned G1GC on our Redpanda brokers.", question, &notes),
            vec!["G1GC".to_owned()],
            "the same name in a sentence about the candidate still needs the notes"
        );
        // Found in the third coding run: a heading and Big-O are not claims.
        assert!(unsupported_in_grounded(
            "Complexity\nWe keep get at O(1) and worst-case eviction at O(n).",
            question,
            &notes
        )
        .is_empty());
        // Found in the coding live run: literals in code are not claims.
        assert!(
            unsupported_in_grounded(
                "We keep it simple.\n```java\nprivate final long ttl = 1_000_000L;\nfloat load = 0.75f;\n```",
                question,
                &notes
            )
            .is_empty()
        );
        // Found in the second live run: an opinion in the first person is
        // not a claim about the candidate's history.
        assert!(unsupported_in_grounded(
            "I'd pick ZGC or Shenandoah for that. I would push updates over WebSocket, or SSE.",
            question,
            &notes
        )
        .is_empty());
        assert!(
            unsupported_in_grounded("The cluster [chunk-7f3a2b9] moved.", question, &notes)
                .is_empty(),
            "a chunk id is not a claim"
        );
    }

    #[test]
    fn the_sentence_a_claim_is_in_is_kept_for_the_record() {
        assert_eq!(
            sentence_with("We moved in 2024. It cut costs by 40%. Done.", "40%").as_deref(),
            Some("It cut costs by 40%.")
        );
    }

    #[test]
    fn the_error_message_says_how_an_answer_ended() {
        assert_eq!(
            state_for("superseded by a newer question"),
            AnswerState::Superseded
        );
        assert_eq!(state_for("answer run cancelled"), AnswerState::Cancelled);
        assert_eq!(
            state_for("Could not generate an answer."),
            AnswerState::Error
        );
    }
}
