//! The live transcript.
//!
//! Deltas accumulate into a per-source line while the provider is still
//! revising; a completion turns that line into a committed segment. Two sources
//! speaking at once keep two independent lines, which is the whole point of
//! carrying the source through the pipeline.
//!
//! This is memory only. Phase 16 writes it to disk and gives the model tools to
//! search it.

use std::collections::HashMap;
use std::sync::{PoisonError, RwLock};

use serde::{Deserialize, Serialize};

use crate::audio::AudioSource;
use crate::speaker::{AttributionRevision, SpeakerAttribution, SpeakerId};

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(value: &bool) -> bool {
    !*value
}

/// A committed piece of transcript.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptSegment {
    pub id: u64,
    pub source: AudioSource,
    pub text: String,
    pub started_at_ms: u64,
    pub ended_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<SpeakerAttribution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap_group: Option<u64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub attribution_pending: bool,
    #[serde(default, skip_serializing_if = "AttributionRevision::is_zero")]
    pub attribution_revision: AttributionRevision,
}

/// What one source is currently saying, before the provider commits.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveLine {
    pub text: String,
    pub started_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<SpeakerAttribution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlap_group: Option<u64>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub attribution_pending: bool,
    #[serde(default, skip_serializing_if = "AttributionRevision::is_zero")]
    pub attribution_revision: AttributionRevision,
}

#[derive(Debug, Default)]
pub struct TranscriptStore {
    inner: RwLock<Inner>,
}

/// Revisions captured while the transcript mutation lock is still held.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TranscriptRevision {
    pub transcript_revision: u64,
    pub source_revision: u64,
    pub attribution_revision: AttributionRevision,
}

/// A mutation result paired with the exact revisions it produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionedMutation<T> {
    pub value: T,
    pub revision: TranscriptRevision,
    pub changed: bool,
}

/// A source-local snapshot used when a subscriber starts after ingestion.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TranscriptSourceSnapshot {
    pub revision: TranscriptRevision,
    pub has_content: bool,
}

#[derive(Debug, Default)]
struct Inner {
    next_id: u64,
    revision: u64,
    source_revisions: HashMap<AudioSource, u64>,
    attribution_revision: AttributionRevision,
    segments: Vec<TranscriptSegment>,
    live: HashMap<AudioSource, LiveLine>,
    /// Sources that have committed something meaningful this session.
    ///
    /// Maintained rather than derived. `source_snapshot` asks this question on
    /// every transcript event — many times a second — and answering it by
    /// walking `segments` meant walking a list that only grows, for the whole
    /// length of an interview, in exactly the pauses where the live line is
    /// empty and the scan cannot short-circuit.
    committed: HashMap<AudioSource, bool>,
}

impl TranscriptStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a delta to a source's live line.
    pub fn push_delta(&self, source: AudioSource, delta: &str, at_ms: u64) -> String {
        self.push_delta_versioned(source, delta, at_ms).value
    }

    /// Append a delta and return the revisions produced by this exact mutation.
    pub fn push_delta_versioned(
        &self,
        source: AudioSource,
        delta: &str,
        at_ms: u64,
    ) -> VersionedMutation<String> {
        self.push_delta_attributed_versioned(source, delta, at_ms, None, None, false)
    }

    /// Append a delta while retaining any provisional speaker metadata.
    pub fn push_delta_attributed_versioned(
        &self,
        source: AudioSource,
        delta: &str,
        at_ms: u64,
        speaker: Option<SpeakerAttribution>,
        overlap_group: Option<u64>,
        attribution_pending: bool,
    ) -> VersionedMutation<String> {
        let mut inner = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        let (text, changed) = {
            let line = inner.live.entry(source).or_insert_with(|| LiveLine {
                text: String::new(),
                started_at_ms: at_ms,
                updated_at_ms: at_ms,
                speaker: None,
                overlap_group: None,
                attribution_pending: false,
                attribution_revision: AttributionRevision::default(),
            });

            // Providers send word fragments; join without inventing spacing.
            let before = line.text.trim().to_owned();
            line.text.push_str(delta);
            line.updated_at_ms = at_ms;
            line.attribution_revision = speaker
                .as_ref()
                .map_or_else(AttributionRevision::default, |speaker| speaker.revision);
            line.speaker = speaker;
            line.overlap_group = overlap_group;
            line.attribution_pending = attribution_pending;
            (line.text.clone(), line.text.trim() != before)
        };
        if changed {
            advance_revision(&mut inner, source);
        }
        VersionedMutation {
            value: text,
            revision: revision_for(&inner, source),
            changed,
        }
    }

    /// Commit a source's utterance, replacing whatever its live line held.
    ///
    /// The committed text comes from the provider's completion rather than the
    /// accumulated deltas: the provider revises, and the completion is what it
    /// stands behind.
    pub fn commit(
        &self,
        source: AudioSource,
        text: String,
        at_ms: u64,
    ) -> Option<TranscriptSegment> {
        self.commit_versioned(source, text, at_ms).value
    }

    /// Commit an utterance and return its exact post-mutation revisions.
    ///
    /// A blank provider final clears a meaningful live line and advances the
    /// revisions, but never creates an empty committed segment.
    pub fn commit_versioned(
        &self,
        source: AudioSource,
        text: String,
        at_ms: u64,
    ) -> VersionedMutation<Option<TranscriptSegment>> {
        self.commit_attributed_versioned(source, text, at_ms, None, None, false)
    }

    /// Commit text with optional identity metadata. Attribution remains
    /// independently correctable after the text is committed.
    pub fn commit_attributed_versioned(
        &self,
        source: AudioSource,
        text: String,
        at_ms: u64,
        mut speaker: Option<SpeakerAttribution>,
        overlap_group: Option<u64>,
        attribution_pending: bool,
    ) -> VersionedMutation<Option<TranscriptSegment>> {
        let mut inner = self.inner.write().unwrap_or_else(PoisonError::into_inner);

        let live = inner.live.remove(&source);
        let live_was_meaningful = live
            .as_ref()
            .is_some_and(|line| !line.text.trim().is_empty());
        let started_at_ms = live.as_ref().map_or(at_ms, |line| line.started_at_ms);
        let segment = if text.trim().is_empty() {
            None
        } else {
            let has_attribution =
                speaker.is_some() || overlap_group.is_some() || attribution_pending;
            if has_attribution {
                inner.attribution_revision.0 = inner.attribution_revision.0.saturating_add(1);
                if let Some(speaker) = &mut speaker {
                    speaker.revision = inner.attribution_revision;
                }
            }
            inner.next_id += 1;
            let segment = TranscriptSegment {
                id: inner.next_id,
                source,
                text,
                started_at_ms,
                ended_at_ms: at_ms,
                speaker,
                overlap_group,
                attribution_pending,
                attribution_revision: inner.attribution_revision,
            };
            inner.segments.push(segment.clone());
            // The text was checked nonblank on the branch above, so this
            // segment is by construction the meaningful content the snapshot
            // asks about.
            inner.committed.insert(source, true);
            Some(segment)
        };
        if segment.is_some() || live_was_meaningful {
            // A committed utterance is meaningful even when its final text is
            // identical to the live line. Removing nonblank live text is also
            // meaningful when the provider's authoritative final is blank.
            advance_revision(&mut inner, source);
        }
        let changed = segment.is_some() || live_was_meaningful;
        VersionedMutation {
            value: segment,
            revision: revision_for(&inner, source),
            changed,
        }
    }

    /// Correct identity metadata without changing text identity or text
    /// revisions. Returns `None` when the segment does not exist.
    pub fn correct_attribution(
        &self,
        segment_id: u64,
        mut speaker: Option<SpeakerAttribution>,
        overlap_group: Option<u64>,
        attribution_pending: bool,
    ) -> VersionedMutation<Option<TranscriptSegment>> {
        let mut inner = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        let Some(index) = inner
            .segments
            .iter()
            .position(|segment| segment.id == segment_id)
        else {
            return VersionedMutation {
                value: None,
                revision: TranscriptRevision {
                    transcript_revision: inner.revision,
                    source_revision: 0,
                    attribution_revision: inner.attribution_revision,
                },
                changed: false,
            };
        };

        let source = inner.segments[index].source;
        let changed = {
            let segment = &inner.segments[index];
            !same_attribution(segment.speaker.as_ref(), speaker.as_ref())
                || segment.overlap_group != overlap_group
                || segment.attribution_pending != attribution_pending
        };
        if changed {
            inner.attribution_revision.0 = inner.attribution_revision.0.saturating_add(1);
            let revision = inner.attribution_revision;
            if let Some(speaker) = &mut speaker {
                speaker.revision = revision;
            }
            let segment = &mut inner.segments[index];
            segment.speaker = speaker;
            segment.overlap_group = overlap_group;
            segment.attribution_pending = attribution_pending;
            segment.attribution_revision = revision;
        }

        VersionedMutation {
            value: Some(inner.segments[index].clone()),
            revision: revision_for(&inner, source),
            changed,
        }
    }

    /// Drop a source's live line without committing it, e.g. after a reconnect
    /// where the half-recognised words are no longer trustworthy.
    pub fn discard_live(&self, source: AudioSource) {
        self.discard_live_versioned(source);
    }

    /// Discard a live line and return the exact post-mutation revisions.
    pub fn discard_live_versioned(&self, source: AudioSource) -> TranscriptRevision {
        let mut inner = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        let meaningful = inner
            .live
            .remove(&source)
            .is_some_and(|line| !line.text.trim().is_empty());
        if meaningful {
            advance_revision(&mut inner, source);
        }
        revision_for(&inner, source)
    }

    pub fn live(&self, source: AudioSource) -> Option<LiveLine> {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .live
            .get(&source)
            .cloned()
    }

    /// The most recent committed segments, oldest first.
    pub fn recent(&self, limit: usize) -> Vec<TranscriptSegment> {
        let inner = self.inner.read().unwrap_or_else(PoisonError::into_inner);
        let start = inner.segments.len().saturating_sub(limit);
        inner.segments[start..].to_vec()
    }

    /// The last `turns` **speaker turns**, not the last `turns` segments.
    ///
    /// The distinction is the whole point, and getting it wrong is a bug that
    /// hides in plain sight. A provider commits a spoken paragraph as a dozen
    /// short segments, so asking for "the last six" of those returns the tail
    /// of one person's sentence. A candidate who answers for a minute then
    /// **evicts their own answer** from the context before anyone asks a
    /// follow-up about it — which is exactly what happened: the interviewer
    /// asked "would you make that call again", and the model could no longer
    /// see what the call had been.
    ///
    /// A turn is a run of consecutive segments from one source. Counting those
    /// keeps a whole answer together however finely it was chopped up.
    ///
    /// `char_budget` is the second half of the fix. Turns bound how far back to
    /// look; the budget bounds how much comes back, so one speaker who talks
    /// for five minutes cannot push the prompt over its limit. It is applied
    /// from the newest segment backwards, because the recent end is the part a
    /// follow-up is actually about.
    pub fn recent_turns(&self, turns: usize, char_budget: usize) -> Vec<TranscriptSegment> {
        let inner = self.inner.read().unwrap_or_else(PoisonError::into_inner);
        if turns == 0 {
            return Vec::new();
        }

        let mut taken: Vec<TranscriptSegment> = Vec::new();
        let mut spent = 0usize;
        let mut counted = 0usize;
        let mut previous: Option<TurnIdentity> = None;

        for segment in inner.segments.iter().rev() {
            // A change of speaker closes the turn that was being collected.
            let identity = TurnIdentity::from(segment);
            if previous
                .as_ref()
                .is_some_and(|previous| previous != &identity)
            {
                counted += 1;
                if counted >= turns {
                    break;
                }
            }
            let cost = segment.text.chars().count();
            // Always keep at least one segment: an empty context is worse than
            // an over-budget one, and a single segment cannot be split anyway.
            if !taken.is_empty() && spent + cost > char_budget {
                break;
            }
            spent += cost;
            previous = Some(identity);
            taken.push(segment.clone());
        }

        taken.reverse();
        taken
    }

    pub fn len(&self) -> usize {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .segments
            .len()
    }

    /// A mark in the segment stream that "everything after this" can be read
    /// against.
    ///
    /// The store is never cleared between sessions — it is the interview's
    /// memory, and the tools search back through it — so anything wanting only
    /// *its own* segments has to say where it started. Segment identifiers are
    /// monotonic and are not reused even across a clear, which is what makes
    /// this safe to compare against later.
    pub fn segment_watermark(&self) -> u64 {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .next_id
    }

    /// Segments committed after `watermark`, oldest first.
    pub fn since(&self, watermark: u64) -> Vec<TranscriptSegment> {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .segments
            .iter()
            .filter(|segment| segment.id > watermark)
            .cloned()
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Monotonic revision of all meaningful transcript mutations.
    pub fn revision(&self) -> u64 {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .revision
    }

    /// Monotonic revision of meaningful transcript mutations for one source.
    pub fn source_revision(&self, source: AudioSource) -> u64 {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .source_revisions
            .get(&source)
            .copied()
            .unwrap_or(0)
    }

    pub fn attribution_revision(&self) -> AttributionRevision {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .attribution_revision
    }

    /// Inspect a source and its revisions under one read lock.
    pub fn source_snapshot(&self, source: AudioSource) -> TranscriptSourceSnapshot {
        let inner = self.inner.read().unwrap_or_else(PoisonError::into_inner);
        TranscriptSourceSnapshot {
            revision: revision_for(&inner, source),
            has_content: has_content(&inner, source),
        }
    }

    /// Run `operation` only while the requested source revision is current.
    ///
    /// The read guard remains held for the operation, making the check and its
    /// result linearizable with transcript ingestion, which takes the write
    /// guard before publishing the corresponding event.
    pub(crate) fn with_source_revision<R>(
        &self,
        source: AudioSource,
        expected: u64,
        operation: impl FnOnce() -> R,
    ) -> Option<R> {
        let inner = self.inner.read().unwrap_or_else(PoisonError::into_inner);
        let current = inner.source_revisions.get(&source).copied().unwrap_or(0);
        (current == expected).then(operation)
    }

    pub fn clear(&self) {
        let mut inner = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        let affected: Vec<_> = AudioSource::ALL
            .iter()
            .copied()
            .filter(|source| has_content(&inner, *source))
            .collect();
        inner.segments.clear();
        inner.live.clear();
        inner.committed.clear();
        if !affected.is_empty() {
            inner.revision = inner.revision.saturating_add(1);
            for source in affected {
                let revision = inner.source_revisions.entry(source).or_default();
                *revision = revision.saturating_add(1);
            }
        }
    }

    /// Every committed segment, for putting a cleared run back (undo).
    pub fn committed_segments(&self) -> Vec<TranscriptSegment> {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .segments
            .clone()
    }

    /// Put committed segments back after a clear. Whatever was recorded since
    /// the clear stays, after them.
    pub fn restore_segments(&self, mut restored: Vec<TranscriptSegment>) {
        if restored.is_empty() {
            return;
        }
        let mut inner = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        let since = std::mem::take(&mut inner.segments);
        // `next_id` is the last id handed out.
        let mut next = restored
            .iter()
            .map(|segment| segment.id)
            .max()
            .unwrap_or(0)
            .max(inner.next_id)
            + 1;
        // Segments recorded after the clear keep their order, with fresh ids
        // so none collides with a restored one.
        for mut segment in since {
            if restored.iter().any(|old| old.id == segment.id) {
                segment.id = next;
                next += 1;
            }
            restored.push(segment);
        }
        inner.next_id = next - 1;
        let sources: Vec<AudioSource> = restored.iter().map(|segment| segment.source).collect();
        inner.segments = restored;
        inner.revision = inner.revision.saturating_add(1);
        for source in sources {
            inner.committed.insert(source, true);
            let revision = inner.source_revisions.entry(source).or_default();
            *revision = revision.saturating_add(1);
        }
    }
}

/// Whether this source has said anything worth calling content.
///
/// Live text or a committed segment. Both are answered in constant time: the
/// live line is one map lookup, and the committed side is a flag maintained at
/// the two places that can change it rather than a walk over every segment
/// recorded so far.
fn has_content(inner: &Inner, source: AudioSource) -> bool {
    inner
        .live
        .get(&source)
        .is_some_and(|line| !line.text.trim().is_empty())
        || inner.committed.get(&source).copied().unwrap_or(false)
}

fn advance_revision(inner: &mut Inner, source: AudioSource) {
    inner.revision = inner.revision.saturating_add(1);
    let revision = inner.source_revisions.entry(source).or_default();
    *revision = revision.saturating_add(1);
}

fn revision_for(inner: &Inner, source: AudioSource) -> TranscriptRevision {
    TranscriptRevision {
        transcript_revision: inner.revision,
        source_revision: inner.source_revisions.get(&source).copied().unwrap_or(0),
        attribution_revision: inner.attribution_revision,
    }
}

fn same_attribution(left: Option<&SpeakerAttribution>, right: Option<&SpeakerAttribution>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(left), Some(right)) => {
            left.speaker_id == right.speaker_id
                && left.display_name == right.display_name
                && left.role == right.role
                && left.source == right.source
                && same_confidence(left.acoustic_confidence, right.acoustic_confidence)
                && same_confidence(left.role_confidence, right.role_confidence)
                && left.method == right.method
        }
        (None, Some(_)) | (Some(_), None) => false,
    }
}

fn same_confidence(left: f32, right: f32) -> bool {
    matches!(left.partial_cmp(&right), Some(std::cmp::Ordering::Equal))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TurnIdentity {
    Speaker(SpeakerId),
    DegradedSource(AudioSource),
}

impl From<&TranscriptSegment> for TurnIdentity {
    fn from(segment: &TranscriptSegment) -> Self {
        segment.speaker.as_ref().map_or_else(
            || Self::DegradedSource(segment.source),
            |speaker| Self::Speaker(speaker.speaker_id.clone()),
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::audio::frame::AudioSource;

    /// A transcript with one entry per (source, text) pair, in order.
    fn transcript_of(lines: &[(AudioSource, &str)]) -> super::TranscriptStore {
        let transcript = super::TranscriptStore::new();
        for (source, text) in lines {
            transcript.commit(*source, (*text).to_owned(), 0);
        }
        transcript
    }

    #[test]
    fn a_long_answer_is_not_evicted_by_its_own_segments() {
        // The bug this exists to stop, and it cost a whole afternoon to find.
        // A provider commits a spoken paragraph as many short segments, so
        // taking "the last six segments" returned the tail of the candidate's
        // own sentence and dropped everything they had actually said. The
        // interviewer then asked "would you make that call again" and the
        // model could no longer see what the call had been.
        let transcript = transcript_of(&[
            (AudioSource::Microphone, "Walk me through the backbone."),
            (AudioSource::System, "We did not use Kafka."),
            (AudioSource::System, "We ran Redpanda instead."),
            (AudioSource::System, "With nineteen partitions."),
            (AudioSource::System, "Because the ops team was tiny."),
            (AudioSource::System, "And we did not want Zookeeper."),
            (AudioSource::System, "That mattered later."),
            (AudioSource::System, "We were happy with it."),
            (AudioSource::Microphone, "Why did that matter?"),
        ]);

        let segments = transcript.recent_turns(3, 10_000);
        let text: Vec<&str> = segments.iter().map(|s| s.text.as_str()).collect();

        assert!(
            text.contains(&"We ran Redpanda instead."),
            "the fact the follow-up is about was evicted: {text:#?}"
        );
        assert!(text.contains(&"Walk me through the backbone."));
        assert!(text.contains(&"Why did that matter?"));

        // The old behaviour, kept alongside so the difference is visible: six
        // segments does not reach back past the candidate's fourth sentence.
        let by_segment = transcript.recent(6);
        assert!(
            !by_segment
                .iter()
                .any(|s| s.text == "We ran Redpanda instead."),
            "this assertion documents the bug; if it fails the fix is redundant"
        );
    }

    #[test]
    fn a_turn_is_a_run_of_segments_from_one_speaker() {
        let transcript = transcript_of(&[
            (AudioSource::Microphone, "one"),
            (AudioSource::System, "two"),
            (AudioSource::System, "three"),
            (AudioSource::Microphone, "four"),
        ]);

        // Two turns back from the end: the last microphone turn and the
        // system turn before it, whatever they cost in segments.
        let text: Vec<String> = transcript
            .recent_turns(2, 10_000)
            .into_iter()
            .map(|s| s.text)
            .collect();

        assert_eq!(text, vec!["two", "three", "four"]);
    }

    #[test]
    fn the_character_budget_bounds_a_speaker_who_never_stops() {
        // Turns bound how far back to look; the budget bounds how much comes
        // back, so one five-minute monologue cannot push the prompt over.
        let long = "x".repeat(400);
        let transcript = transcript_of(&[
            (AudioSource::System, long.as_str()),
            (AudioSource::System, long.as_str()),
            (AudioSource::System, long.as_str()),
        ]);

        let segments = transcript.recent_turns(6, 500);

        assert_eq!(segments.len(), 1, "the budget should stop after one");
        assert_eq!(segments[0].text.chars().count(), 400);
    }

    #[test]
    fn one_segment_is_returned_even_when_it_alone_exceeds_the_budget() {
        // An empty context is worse than an over-budget one, and a single
        // segment cannot be split.
        let transcript = transcript_of(&[(AudioSource::System, &"y".repeat(900))]);

        assert_eq!(transcript.recent_turns(4, 100).len(), 1);
    }

    #[test]
    fn asking_for_no_turns_returns_nothing() {
        let transcript = transcript_of(&[(AudioSource::System, "anything")]);

        assert!(transcript.recent_turns(0, 10_000).is_empty());
    }

    use super::*;

    #[test]
    fn deltas_accumulate_into_one_line() {
        let store = TranscriptStore::new();

        store.push_delta(AudioSource::System, "could ", 100);
        store.push_delta(AudioSource::System, "you ", 200);
        let line = store.push_delta(AudioSource::System, "explain", 300);

        assert_eq!(line, "could you explain");
        assert_eq!(store.live(AudioSource::System).expect("live").text, line);
    }

    #[test]
    fn the_line_remembers_when_the_utterance_began() {
        let store = TranscriptStore::new();
        store.push_delta(AudioSource::System, "a", 100);
        store.push_delta(AudioSource::System, "b", 900);

        let line = store.live(AudioSource::System).expect("live");
        assert_eq!(line.started_at_ms, 100);
        assert_eq!(line.updated_at_ms, 900);
    }

    #[test]
    fn two_sources_keep_separate_lines() {
        let store = TranscriptStore::new();

        store.push_delta(AudioSource::System, "what did you", 100);
        store.push_delta(AudioSource::Microphone, "well I", 120);

        assert_eq!(
            store.live(AudioSource::System).expect("live").text,
            "what did you"
        );
        assert_eq!(
            store.live(AudioSource::Microphone).expect("live").text,
            "well I"
        );
    }

    #[test]
    fn committing_uses_the_providers_final_text_not_the_accumulated_deltas() {
        let store = TranscriptStore::new();
        store.push_delta(AudioSource::System, "could you explan", 100);

        // The provider revised its own spelling in the completion.
        let segment = store
            .commit(AudioSource::System, "Could you explain?".into(), 800)
            .expect("nonblank final commits");

        assert_eq!(segment.text, "Could you explain?");
        assert_eq!(
            segment.started_at_ms, 100,
            "the segment spans the utterance"
        );
        assert_eq!(segment.ended_at_ms, 800);
        assert!(store.live(AudioSource::System).is_none());
    }

    #[test]
    fn segments_are_numbered_in_order() {
        let store = TranscriptStore::new();
        let first = store
            .commit(AudioSource::System, "one".into(), 10)
            .expect("nonblank final commits");
        let second = store
            .commit(AudioSource::Microphone, "two".into(), 20)
            .expect("nonblank final commits");

        assert_eq!(first.id, 1);
        assert_eq!(second.id, 2);
        assert_eq!(store.len(), 2);
    }

    #[test]
    fn recent_returns_the_tail_oldest_first() {
        let store = TranscriptStore::new();
        for index in 0..5 {
            store.commit(AudioSource::System, format!("line {index}"), index * 10);
        }

        let recent = store.recent(2);
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].text, "line 3");
        assert_eq!(recent[1].text, "line 4");
    }

    #[test]
    fn asking_for_more_than_exists_returns_everything() {
        let store = TranscriptStore::new();
        store.commit(AudioSource::System, "only".into(), 0);
        assert_eq!(store.recent(100).len(), 1);
    }

    #[test]
    fn a_discarded_line_leaves_committed_segments_alone() {
        let store = TranscriptStore::new();
        store.commit(AudioSource::System, "committed".into(), 0);
        store.push_delta(AudioSource::System, "half a th", 100);

        store.discard_live(AudioSource::System);

        assert!(store.live(AudioSource::System).is_none());
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn a_new_store_is_empty() {
        assert!(TranscriptStore::new().is_empty());
    }

    #[test]
    fn revisions_advance_only_for_meaningful_stored_changes() {
        let store = TranscriptStore::new();
        assert_eq!(store.revision(), 0);
        assert_eq!(store.source_revision(AudioSource::System), 0);

        store.push_delta(AudioSource::System, "   ", 1);
        store.push_delta(AudioSource::System, "", 2);
        assert_eq!(store.revision(), 0, "blank deltas are not meaningful");

        store.push_delta(AudioSource::System, "what", 3);
        assert_eq!(store.revision(), 1);
        assert_eq!(store.source_revision(AudioSource::System), 1);
        assert_eq!(store.source_revision(AudioSource::Microphone), 0);

        store.push_delta(AudioSource::Microphone, "I would", 4);
        assert_eq!(store.revision(), 2);
        assert_eq!(store.source_revision(AudioSource::System), 1);
        assert_eq!(store.source_revision(AudioSource::Microphone), 1);
    }

    #[test]
    fn commit_discard_and_clear_keep_revisions_monotonic_per_source() {
        let store = TranscriptStore::new();
        store.push_delta(AudioSource::System, "question", 1);
        store.commit(AudioSource::System, "question".into(), 2);
        assert_eq!(store.revision(), 2, "committing changes the live state");
        assert_eq!(store.source_revision(AudioSource::System), 2);

        store.push_delta(AudioSource::Microphone, "partial", 3);
        store.discard_live(AudioSource::Microphone);
        assert_eq!(store.source_revision(AudioSource::Microphone), 2);

        let before_clear = store.revision();
        store.clear();
        assert!(store.revision() > before_clear);
        assert_eq!(store.source_revision(AudioSource::System), 3);
        assert_eq!(store.source_revision(AudioSource::Microphone), 2);

        let after_clear = store.revision();
        store.clear();
        assert_eq!(
            store.revision(),
            after_clear,
            "empty clear is not meaningful"
        );
    }

    #[test]
    fn blank_final_removes_live_text_without_committing_an_empty_segment() {
        let store = TranscriptStore::new();
        store.push_delta(AudioSource::System, "provider may revise this", 1);
        let before = store.source_revision(AudioSource::System);

        let mutation = store.commit_versioned(AudioSource::System, "   ".into(), 2);

        assert!(mutation.value.is_none());
        assert!(store.live(AudioSource::System).is_none());
        assert_eq!(store.len(), 0);
        assert_eq!(mutation.revision.source_revision, before + 1);
        assert_eq!(
            store.source_revision(AudioSource::System),
            mutation.revision.source_revision
        );
    }

    #[test]
    fn versioned_mutations_capture_the_revision_of_their_own_change() {
        let store = TranscriptStore::new();
        let system = store.push_delta_versioned(AudioSource::System, "question", 1);
        let microphone = store.push_delta_versioned(AudioSource::Microphone, "answer", 2);

        assert_eq!(system.revision.transcript_revision, 1);
        assert_eq!(system.revision.source_revision, 1);
        assert_eq!(microphone.revision.transcript_revision, 2);
        assert_eq!(microphone.revision.source_revision, 1);
    }

    #[test]
    fn a_source_reports_content_from_live_text_or_a_committed_segment() {
        // The flag replaced a scan over every segment recorded so far. It has to
        // answer identically in each of the states that scan covered.
        let store = TranscriptStore::new();
        assert!(!store.source_snapshot(AudioSource::System).has_content);

        // Live text alone counts.
        store.push_delta(AudioSource::System, "could you", 1);
        assert!(store.source_snapshot(AudioSource::System).has_content);
        assert!(!store.source_snapshot(AudioSource::Microphone).has_content);

        // And it survives the commit that empties the live line.
        store.commit(AudioSource::System, "Could you explain?".into(), 2);
        assert!(store.live(AudioSource::System).is_none());
        assert!(
            store.source_snapshot(AudioSource::System).has_content,
            "a committed segment is content even once the live line is gone"
        );

        // A blank final neither commits a segment nor invents content.
        store.push_delta(AudioSource::Microphone, "  ", 3);
        store.commit(AudioSource::Microphone, "   ".into(), 4);
        assert!(!store.source_snapshot(AudioSource::Microphone).has_content);

        // A discarded live line leaves the committed history alone.
        store.push_delta(AudioSource::System, "half a th", 5);
        store.discard_live(AudioSource::System);
        assert!(store.source_snapshot(AudioSource::System).has_content);

        // And clearing the session forgets all of it.
        store.clear();
        assert!(!store.source_snapshot(AudioSource::System).has_content);
        assert!(!store.source_snapshot(AudioSource::Microphone).has_content);
    }

    #[test]
    fn clearing_still_advances_exactly_the_sources_that_held_something() {
        // `clear` used to decide this with the same scan; it now shares the
        // helper, so the revision bookkeeping has to be unchanged.
        let store = TranscriptStore::new();
        store.commit(AudioSource::System, "spoken".into(), 1);
        let system_before = store.source_revision(AudioSource::System);
        let microphone_before = store.source_revision(AudioSource::Microphone);

        store.clear();

        assert_eq!(
            store.source_revision(AudioSource::System),
            system_before + 1
        );
        assert_eq!(
            store.source_revision(AudioSource::Microphone),
            microphone_before,
            "a source that never said anything is not affected by a clear"
        );
    }

    #[test]
    fn a_watermark_reads_only_what_was_said_after_it() {
        // The bug this exists for: a second training session re-reading the
        // first one's transcript, because the store is never cleared between
        // them and "everything so far" therefore means everything since the
        // application started.
        let store = TranscriptStore::new();
        store.commit(AudioSource::System, "the first session".into(), 1);
        store.commit(AudioSource::Microphone, "and its answer".into(), 2);

        let watermark = store.segment_watermark();
        assert!(
            store.since(watermark).is_empty(),
            "nothing has been said since the mark was taken"
        );

        store.commit(AudioSource::System, "the second session".into(), 3);
        let fresh = store.since(watermark);

        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].text, "the second session");
        assert_eq!(
            store.recent(store.len()).len(),
            3,
            "and the whole transcript is still there for everything else"
        );
    }

    #[test]
    fn a_watermark_taken_on_an_empty_store_reads_everything_after_it() {
        let store = TranscriptStore::new();
        let watermark = store.segment_watermark();
        store.commit(AudioSource::System, "the only thing said".into(), 1);

        assert_eq!(store.since(watermark).len(), 1);
    }

    #[test]
    fn a_watermark_survives_a_clear_rather_than_reading_the_past_twice() {
        // Identifiers are not reused after a clear, so a mark taken before one
        // must not suddenly match segments recorded after it.
        let store = TranscriptStore::new();
        store.commit(AudioSource::System, "before".into(), 1);
        let watermark = store.segment_watermark();

        store.clear();
        store.commit(AudioSource::System, "after".into(), 2);

        let fresh = store.since(watermark);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].text, "after");
    }

    #[test]
    fn guarded_source_revision_rejects_stale_operations() {
        let store = TranscriptStore::new();
        store.push_delta(AudioSource::System, "first", 1);
        assert_eq!(
            store.with_source_revision(AudioSource::System, 1, || "published"),
            Some("published")
        );

        store.push_delta(AudioSource::System, " second", 2);
        assert_eq!(
            store.with_source_revision(AudioSource::System, 1, || "stale"),
            None
        );
    }

    /// Clearing is what makes a new interview a new interview.
    ///
    /// This existed and nothing called it, so the store outlived the session
    /// that filled it: a second interview began with the first one's words
    /// already in `recent`, which is exactly what the answer path reads as
    /// evidence. Two sessions, two authorisations, one pool of words.
    #[test]
    fn clearing_leaves_nothing_a_later_session_could_read() {
        let store = TranscriptStore::new();
        store.push_delta(AudioSource::System, "what was your hardest bug", 0);
        store.commit(
            AudioSource::System,
            "what was your hardest bug".to_owned(),
            1_000,
        );
        store.push_delta(AudioSource::Microphone, "a lock ordering deadlock", 1_000);
        store.commit(
            AudioSource::Microphone,
            "a lock ordering deadlock".to_owned(),
            2_000,
        );
        assert_eq!(store.len(), 2);

        store.clear();

        // Every route by which the answer path could reach a word.
        assert_eq!(store.len(), 0);
        assert!(store.is_empty());
        assert!(store.recent(100).is_empty());
        assert!(store.since(0).is_empty());
        for source in AudioSource::ALL {
            assert!(store.live(*source).is_none(), "{source:?} kept a live line");
        }
    }

    /// A cleared store advances its revisions.
    ///
    /// Anything holding a revision from the previous session — a screen
    /// artifact, a queued answer run — has to see that the ground moved, or it
    /// could commit work against a transcript that no longer exists.
    #[test]
    fn clearing_invalidates_the_revisions_the_last_session_was_holding() {
        let store = TranscriptStore::new();
        store.push_delta(AudioSource::System, "a question", 0);
        store.commit(AudioSource::System, "a question".to_owned(), 500);

        let before = store.revision();
        let source_before = store.source_revision(AudioSource::System);

        store.clear();

        assert!(store.revision() > before);
        assert!(store.source_revision(AudioSource::System) > source_before);
    }

    /// Clearing an empty store is not a change.
    ///
    /// Start runs this on every interview, including the first. Bumping a
    /// revision for nothing would invalidate work that had just been admitted.
    #[test]
    fn clearing_nothing_changes_nothing() {
        let store = TranscriptStore::new();
        let before = store.revision();
        store.clear();
        assert_eq!(store.revision(), before);
    }
}
