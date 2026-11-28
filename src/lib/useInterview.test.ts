import { describe, expect, it } from 'vitest';

import { EMPTY_INTERVIEW, type InterviewState } from '@mirror/protocol';

import { INTERVIEW_EVENTS } from './useInterview';

function fold(events: [string, unknown][]): InterviewState {
  const table = new Map(INTERVIEW_EVENTS);
  return events.reduce((state, [name, payload]) => {
    const step = table.get(name);
    if (!step) throw new Error(`no handler for ${name}`);
    return step(payload)(state);
  }, EMPTY_INTERVIEW);
}

describe('useInterview event table', () => {
  it('follows one Agent 02 turn from the notes to the finished answer', () => {
    const state = fold([
      ['turn://committed', { turnId: 1, question: 'How did you migrate Kafka?', kind: 'experience', origin: 'spoken' }],
      [
        'answer://evidence',
        {
          turnId: 1,
          version: 3,
          strength: 'strong',
          excerpts: [{ id: 'c1', path: 'Work/Kafka.md', heading: [], text: 'Redpanda, 2024.', score: 0.6, retriever: 'fused' }],
        },
      ],
      ['answer://started', { turnId: 1, version: 3, question: 'How did you migrate Kafka?', basis: 'grounded', author: 'agent02', grounded: true }],
      ['answer://delta', { turnId: 1, version: 3, text: 'We moved to Redpanda in 2024.', part: 'grounded' }],
      ['answer://done', { turnId: 1, version: 3, text: 'We moved to Redpanda in 2024.', liveText: '' }],
      ['live://answerer-changed', { answerer: 'agent02', available: true, reason: null }],
    ]);

    const answer = state.turns[0]?.answers[0];
    expect(answer?.author).toBe('agent02');
    expect(answer?.basis).toBe('grounded');
    expect(answer?.state).toBe('done');
    expect(answer?.evidence).toEqual(['c1']);
    expect(state.answerer).toBe('agent02');
  });

  it('replaces everything when a new interview begins', () => {
    const state = fold([
      ['turn://committed', { turnId: 1, question: 'q', kind: 'other', origin: 'spoken' }],
      ['interview://state', { turns: [], switches: { notesFirst: false } }],
    ]);
    expect(state.turns).toEqual([]);
    expect(state.switches.notesFirst).toBe(false);
    expect(state.switches.diagrams).toBe('auto');
  });
});
