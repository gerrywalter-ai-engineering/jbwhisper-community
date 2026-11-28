import { describe, expect, it } from 'vitest';

import { alignTail, markParts, microphoneProgress, pacedWords, splitSpoken, tailOf } from './spoken';

describe('spoken marking', () => {
  it('marks the spoken words and the sentence being spoken now', () => {
    const { split } = splitSpoken('I would use a map. It keeps order cheap. Then evict.', 6);
    expect(split.spoken).toBe('I would use a map. It ');
    expect(split.now).toBe('keeps order cheap. ');
    expect(split.rest).toBe('Then evict.');
  });

  it('marks nothing before Agent 02 has spoken', () => {
    expect(splitSpoken('One. Two.', 0).split).toEqual({ spoken: '', now: '', rest: 'One. Two.' });
  });

  it('carries the count past a fully spoken part and skips code', () => {
    const marks = markParts(
      [
        { text: 'Use a lock. ', fenced: false },
        { text: 'class Lru {}', fenced: true },
        { text: 'Then test it well.', fenced: false },
      ],
      4,
    );
    expect(marks[0]).toEqual({ spoken: 'Use a lock. ', now: '', rest: '' });
    expect(marks[1]).toBeNull();
    expect(marks[2]).toEqual({ spoken: 'Then ', now: 'test it well.', rest: '' });
  });

  it('leaves later parts plain once the current sentence is found', () => {
    const marks = markParts(
      [
        { text: 'One two three. Four five.', fenced: false },
        { text: 'Six seven.', fenced: false },
      ],
      2,
    );
    expect(marks[0]?.now).toBe('three. ');
    expect(marks[1]).toEqual({ spoken: '', now: '', rest: 'Six seven.' });
  });

  it('moves at speaking pace, never past what was heard', () => {
    // Forty words arrived at once; two seconds in, about five are said.
    expect(pacedWords(40, 0, 2_000)).toBe(5);
    expect(pacedWords(3, 0, 10_000)).toBe(3);
    expect(pacedWords(10, 5_000, 4_000)).toBe(0);
  });

  it('does nothing without a count', () => {
    expect(markParts([{ text: 'x', fenced: false }], undefined)).toEqual([null]);
  });
});

describe('alignTail', () => {
  const answer = [
    {
      text: 'I would use a token bucket per client. Redis holds the counters. A token bucket refills at a fixed rate.',
      fenced: false,
    },
  ];

  it('places the marker by what was said, not by how many words', () => {
    // Agent 02 added two words of its own: a count would be two ahead.
    const at = alignTail(answer, 'well, honestly, Redis holds the counters.', 12);
    expect(at).toBe(12);
  });

  it('picks the occurrence nearest the count when a phrase repeats', () => {
    expect(alignTail(answer, 'use a token bucket', 7)).toBe(6);
    expect(alignTail(answer, 'A token bucket', 16)).toBe(15);
  });

  it('skips code, which is not read aloud', () => {
    const parts = [
      { text: 'First the idea.', fenced: false },
      { text: 'class Bucket {}', fenced: true },
      { text: 'Then the test runs.', fenced: false },
    ];
    expect(alignTail(parts, 'then the test runs', 3)).toBe(7);
  });

  it('gives up on a paraphrase, so the count is used', () => {
    expect(alignTail(answer, 'something else entirely here', 5)).toBeNull();
    expect(alignTail(answer, 'Redis', 5)).toBeNull();
    expect(alignTail(answer, undefined, 5)).toBeNull();
  });
});
describe('microphoneProgress', () => {
  const answer = [
    {
      text: 'I would use a token bucket per client. Redis holds the counters. Each request takes one token.',
      fenced: false,
    },
  ];

  it('follows the candidate through the prepared answer as they say it', () => {
    expect(microphoneProgress(answer, 'so I would use a token bucket per client')).toBe(8);
    expect(microphoneProgress(answer, 'I would use a token bucket per client and Redis holds the counters')).toBe(12);
  });

  it('never moves on words that are not the answer', () => {
    expect(microphoneProgress(answer, 'could you repeat the question please')).toBeNull();
    expect(microphoneProgress(answer, '')).toBeNull();
  });

  it('keeps the last six words as the tail', () => {
    expect(tailOf('one two three four five six seven eight')).toBe('three four five six seven eight');
  });
});