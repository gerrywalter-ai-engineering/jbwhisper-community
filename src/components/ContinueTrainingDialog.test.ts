import { describe, expect, it } from 'vitest';

import { trainingWhen } from './ContinueTrainingDialog';

describe('trainingWhen', () => {
  it('reads the time from the training log name', () => {
    expect(trainingWhen('training-2026-11-15-093012')).toBe('15.11.2026 09:30 UTC');
  });

  it('shows the name when it carries no time', () => {
    expect(trainingWhen('training-old')).toBe('training-old');
  });
});
