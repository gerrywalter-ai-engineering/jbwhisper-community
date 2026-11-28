import { describe, expect, it } from 'vitest';

import { isStaleAnswerVersion } from './types';

describe('answer event versioning', () => {
  it('rejects a stale failure without rejecting events from the active run', () => {
    expect(isStaleAnswerVersion(12, 11)).toBe(true);
    expect(isStaleAnswerVersion(12, 12)).toBe(false);
    expect(isStaleAnswerVersion(12, 13)).toBe(false);
  });
});
