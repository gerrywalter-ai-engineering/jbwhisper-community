import { describe, expect, it } from 'vitest';

import { classify, isSignal } from './useSilence';
import type { AudioSource } from './types';

/** A moment to measure from, so the arithmetic in the tests reads plainly. */
const NOW = 1_000_000;
const PATIENCE = 12_000;

describe('isSignal', () => {
  it('treats digital silence as silence', () => {
    // The engine reports -100 dBFS when every sample is zero, which is what a
    // line input with nothing plugged into it produces.
    expect(isSignal(-100)).toBe(false);
  });

  it('treats a quiet room as signal', () => {
    // Quiet is not the same as dead, and warning about a quiet room would
    // train people to ignore the warning.
    expect(isSignal(-60)).toBe(true);
    expect(isSignal(-50)).toBe(true);
  });

  it('treats speech as signal', () => {
    expect(isSignal(-27)).toBe(true);
  });
});

describe('classify', () => {
  const sources: AudioSource[] = ['system', 'microphone'];

  it('says nothing until patience has run out', () => {
    // A pause between sentences must never trigger this.
    const report = classify(sources, {}, { system: NOW, microphone: NOW }, NOW + 5_000, PATIENCE);

    expect(report.silent).toEqual([]);
    expect(report.heard).toEqual([]);
  });

  it('names a source that has never carried anything', () => {
    const report = classify(sources, {}, { system: NOW, microphone: NOW }, NOW + PATIENCE, PATIENCE);

    expect(report.silent).toEqual(['system', 'microphone']);
  });

  it('leaves alone a source that has carried signal, however long ago', () => {
    // The device works; the room is just quiet now. That is not a fault.
    const report = classify(
      sources,
      { microphone: NOW },
      { system: NOW, microphone: NOW },
      NOW + 60_000,
      PATIENCE,
    );

    expect(report.silent).toEqual(['system']);
    expect(report.heard).toEqual(['microphone']);
  });

  it('reports the real case: one good source and one dead device', () => {
    // Exactly what a machine whose default input is an empty line input does —
    // system audio working, microphone connected and producing zeros.
    const report = classify(
      sources,
      { system: NOW + 2_000 },
      { system: NOW, microphone: NOW },
      NOW + PATIENCE + 1,
      PATIENCE,
    );

    expect(report.heard).toEqual(['system']);
    expect(report.silent).toEqual(['microphone']);
  });

  it('gives a source added late the same patience as the others', () => {
    // Otherwise enabling a source mid-session accuses it immediately.
    const report = classify(
      sources,
      {},
      { system: NOW, microphone: NOW + PATIENCE },
      NOW + PATIENCE,
      PATIENCE,
    );

    expect(report.silent).toEqual(['system']);
  });

  it('ignores sources the configuration has switched off', () => {
    // A disabled source is silent on purpose, and saying so would be noise.
    const report = classify(['system'], {}, { system: NOW }, NOW + PATIENCE, PATIENCE);

    expect(report.silent).toEqual(['system']);
    expect(report.silent).not.toContain('microphone');
  });

  it('says nothing when nothing is enabled', () => {
    const report = classify([], {}, {}, NOW + PATIENCE, PATIENCE);

    expect(report.silent).toEqual([]);
    expect(report.heard).toEqual([]);
  });

  it('treats a source it has never seen watched as newly watched', () => {
    // No `since` entry means it started now, so it gets full patience rather
    // than being judged against the epoch.
    const report = classify(sources, {}, {}, NOW, PATIENCE);

    expect(report.silent).toEqual([]);
  });
});
