import { describe, expect, it } from 'vitest';

import {
  EMPTY_TICKER,
  joinSpoken,
  onAttributionCorrection,
  onFinal,
  onPartial,
  onSessionState,
  onStatus,
  summarise,
  trimToTail,
  type TickerState,
} from './ticker.ts';
import type { TranscriptSegment } from './domain.ts';

function segment(id: number, text: string, source: TranscriptSegment['source'] = 'system'): TranscriptSegment {
  return { id, source, text, startedAtMs: 0, endedAtMs: 0 };
}

describe('joinSpoken', () => {
  it('keeps both halves of a sentence that arrived in two pieces', () => {
    // The bug this fixes: each partial replaced the last, so committed
    // sentences vanished the moment the next one began.
    expect(joinSpoken('So here is the setup.', 'How would you scale it?')).toBe(
      'So here is the setup. How would you scale it?',
    );
  });

  it('does not double or lose the space between them', () => {
    expect(joinSpoken('one  ', '  two')).toBe('one two');
    expect(joinSpoken('', 'first words')).toBe('first words');
    expect(joinSpoken('already said', '')).toBe('already said');
  });
});

describe('trimToTail', () => {
  it('leaves a short conversation alone', () => {
    expect(trimToTail('a short line')).toBe('a short line');
  });

  it('keeps the newest words when it has to cut', () => {
    const long = `${'word '.repeat(300)}final words here`;
    const tail = trimToTail(long);
    expect(tail.endsWith('final words here')).toBe(true);
    expect(tail.length).toBeLessThanOrEqual(600);
  });

  it('cuts at a word boundary rather than mid-word', () => {
    // Half a word at the left edge reads as a transcription error.
    const long = `${'alpha '.repeat(200)}omega`;
    expect(trimToTail(long).startsWith('alpha')).toBe(true);
  });
});

describe('the ticker fold', () => {
  it('corrects the displayed final without duplicating text or accepting stale revisions', () => {
    const original = segment(1, 'The host is speaking.', 'microphone');
    const corrected: TranscriptSegment = {
      ...original,
      attributionRevision: 2,
      speaker: {
        speakerId: 'host', displayName: null, role: 'host', source: 'microphone',
        acousticConfidence: 0.9, roleConfidence: 0.9,
        method: 'session_cluster', revision: 2,
      },
    };
    const state = onAttributionCorrection(onFinal(EMPTY_TICKER, original), corrected);
    expect(state.line?.speaker?.role).toBe('host');
    expect(state.line?.text).toBe(original.text);
    expect(state.history).toEqual([corrected]);
    expect(onAttributionCorrection(state, { ...original, attributionRevision: 1 })).toBe(state);
    const live = onPartial(state, { source: 'system', text: 'A new question.' });
    const updated = onAttributionCorrection(live, { ...corrected, attributionRevision: 3 });
    expect(updated.line).toBe(live.line);
    expect(updated.history[0]?.attributionRevision).toBe(3);
  });
  it('draws a partial after the settled tail without advancing it', () => {
    let state = onFinal(EMPTY_TICKER, segment(1, 'So here is the setup.'));
    state = onPartial(state, { source: 'system', text: 'How would you' });

    expect(state.line?.text).toBe('So here is the setup. How would you');
    // The settled tail is untouched: only a final advances it.
    expect(state.line?.settled).toBe('So here is the setup.');
  });

  it('replaces the live sentence rather than appending each revision', () => {
    // A partial carries the whole line so far, not a delta. Appending them
    // would produce "How How would How would you".
    let state = onPartial(EMPTY_TICKER, { source: 'system', text: 'How' });
    state = onPartial(state, { source: 'system', text: 'How would' });
    state = onPartial(state, { source: 'system', text: 'How would you scale it?' });

    expect(state.line?.text).toBe('How would you scale it?');
  });

  it('folds a final into the tail and waits for what is said next', () => {
    let state = onPartial(EMPTY_TICKER, { source: 'system', text: 'How would you' });
    state = onFinal(state, segment(1, 'How would you scale it?'));

    expect(state.line?.text).toBe('How would you scale it?');
    expect(state.line?.settled).toBe('How would you scale it?');
    expect(state.history).toHaveLength(1);
  });

  it('keeps the history bounded', () => {
    let state: TickerState = EMPTY_TICKER;
    for (let index = 0; index < 80; index += 1) {
      state = onFinal(state, segment(index, `line ${index}`));
    }
    expect(state.history).toHaveLength(60);
    expect(state.history.at(-1)?.id).toBe(79);
  });

  it('clears the line when its own socket dies', () => {
    // A sentence frozen mid-word looks exactly like one still being spoken.
    let state = onPartial(EMPTY_TICKER, { source: 'system', text: 'half a sen' });
    state = onStatus(state, { source: 'system', state: 'failed' });

    expect(state.line).toBeNull();
  });

  it('leaves the line alone when a different source dies', () => {
    let state = onPartial(EMPTY_TICKER, { source: 'system', text: 'still being spoken' });
    state = onStatus(state, { source: 'microphone', state: 'failed' });

    expect(state.line?.text).toBe('still being spoken');
  });

  it.each(['failed', 'reconnecting', 'closed'] as const)('clears on %s', (dead) => {
    let state = onPartial(EMPTY_TICKER, { source: 'system', text: 'words' });
    state = onStatus(state, { source: 'system', state: dead });
    expect(state.line).toBeNull();
  });

  it('does not clear on connecting or ready', () => {
    let state = onPartial(EMPTY_TICKER, { source: 'system', text: 'words' });
    state = onStatus(state, { source: 'system', state: 'ready' });
    expect(state.line?.text).toBe('words');
  });

  it('never counts the room back down', () => {
    // An interviewer who has stopped talking is still in the room, and a
    // flickering count is worse than none.
    let state = onSessionState(EMPTY_TICKER, { currentSpeaker: 'Marcus', interviewerCount: 2 });
    state = onSessionState(state, { currentSpeaker: null, interviewerCount: 1 });

    expect(state.room.interviewers).toBe(2);
    // A null speaker means "no reading", not "nobody".
    expect(state.room.speaker).toBe('Marcus');
  });
});

describe('summarise', () => {
  it('says plainly that nothing is listening', () => {
    expect(summarise({})).toMatchObject({ label: 'idle', tone: 'normal' });
  });

  it('reports listening when any source is ready', () => {
    expect(summarise({ system: 'ready', microphone: 'failed' })).toMatchObject({
      label: 'listening',
    });
  });

  it('prefers connecting over reconnecting when both are in flight', () => {
    expect(summarise({ system: 'connecting', microphone: 'reconnecting' }).label).toBe(
      'connecting',
    );
    expect(summarise({ microphone: 'reconnecting' }).label).toBe('reconnecting');
  });

  it('marks a failure as bad so it is not mistaken for quiet', () => {
    expect(summarise({ system: 'failed' })).toMatchObject({ label: 'failed', tone: 'bad' });
  });

  it('reports a clean stop without alarm', () => {
    expect(summarise({ system: 'closed' })).toMatchObject({ label: 'stopped', tone: 'normal' });
  });
});
