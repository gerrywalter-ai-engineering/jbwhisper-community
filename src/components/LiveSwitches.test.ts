import { describe, expect, it } from 'vitest';

import { DEFAULT_SWITCHES } from '@mirror/protocol';

import { nextValue, switchWord } from './LiveSwitches';

describe('live switches', () => {
  it('flips the on/off switches and cycles the diagrams switch', () => {
    expect(nextValue('notesFirst', DEFAULT_SWITCHES)).toBe('off');
    expect(nextValue('codingTests', { ...DEFAULT_SWITCHES, codingTests: false })).toBe('on');
    expect(nextValue('diagrams', { ...DEFAULT_SWITCHES, diagrams: 'off' })).toBe('auto');
    expect(nextValue('diagrams', { ...DEFAULT_SWITCHES, diagrams: 'auto' })).toBe('always');
    expect(nextValue('diagrams', { ...DEFAULT_SWITCHES, diagrams: 'always' })).toBe('off');
  });

  it('shows every state as a word', () => {
    expect(switchWord('notesFirst', DEFAULT_SWITCHES)).toBe('on');
    expect(switchWord('screensJoin', { ...DEFAULT_SWITCHES, screensJoin: false })).toBe('off');
    expect(switchWord('diagrams', DEFAULT_SWITCHES)).toBe('auto');
  });
});
