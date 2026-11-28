/**
 * Drift — spec §9.8, and the one sentence on it that could do real harm.
 *
 * Nothing here renders a component. Every sentence a candidate reads about how
 * their speech has moved is a pure function of the measurement, so it can be
 * asserted word for word rather than reviewed by eye a year from now.
 *
 * The test this file exists for is the one about `insufficient_recent_data`.
 * It is the state on the day this is installed and after any long gap, it is
 * the easiest of the four to soften into "everything is fine", and somebody who
 * reads it that way walks into an interview trusting a profile that nothing has
 * been held up against in months. So the words it is allowed to use are pinned
 * here: it must say it cannot tell, and it must not say anything that reads as
 * an all-clear.
 *
 * The second is that the axes are never printed. Phase 6 settled that rule for
 * the answer-improvement loop — the readings are on scales this renderer has no
 * unit for — and drift reads the same scales, plus a speaking rate that is a
 * share rather than a figure.
 */

import { describe, expect, it } from 'vitest';

import {
  DRIFT_LOADING_NOTE,
  DRIFT_NOTE,
  DRIFT_NOTHING_MEASURED,
  DRIFT_REBUILD_LABEL,
  DRIFT_REBUILD_NOTE,
  DRIFT_STATES,
  describeDrift,
  describeDriftBasis,
  describeDriftCorrections,
  describeDriftSince,
  driftOffersRebuild,
  driftStateLabel,
  driftStateMeaning,
} from './types';
import type { DriftReport } from './types';
import { canRebuildForDrift, driftView } from './useDrift';

/** The list phase 2 swept its own copy with, plus the name of this feature. */
const MACHINE_WORDS = [
  'embedding',
  'profile rebuild',
  'diarization',
  'diarisation',
  'admission',
  'confidence threshold',
  'ipc',
  'vault',
  'readiness formula',
  'gpt',
  'claude',
  'whisper',
  'llama',
  'gemini',
  'sonnet',
  // The name of the thing, which is a word about a dataset rather than about
  // a person. The card is called "how you have been sounding lately".
  'drift',
];

/** Language that grades the person rather than describing the reading. */
const GRADING = /too slow|too fast|poor|bad|weak|well done|score|out of ten/i;

/**
 * Language that would turn "we cannot tell" into "everything is fine".
 *
 * Every one of these has appeared in somebody's empty state at some point. The
 * distinction is not stylistic: a person who reads an all-clear stops checking.
 */
const REASSURANCE =
  /\b(stable|unchanged|no change|nothing has changed|nothing to worry|still sounds like you|matches|as expected|all good|on track|everything is fine|looks fine|you are fine)\b/i;

function report(overrides: Partial<DriftReport> = {}): DriftReport {
  return {
    state: 'stable',
    recentSamples: 9,
    comparedAgainst: 34,
    directnessChange: 0,
    formalityChange: 0,
    technicalDensityChange: 0,
    sentenceLengthChange: 0,
    paceChange: null,
    corrections: 0,
    sinceMs: null,
    ...overrides,
  };
}

/** Every sentence this card can put in front of a candidate. */
function everyString(): string[] {
  return [
    DRIFT_NOTE,
    DRIFT_LOADING_NOTE,
    DRIFT_NOTHING_MEASURED,
    DRIFT_REBUILD_LABEL,
    DRIFT_REBUILD_NOTE,
    ...DRIFT_STATES.map(driftStateLabel),
    ...DRIFT_STATES.map(driftStateMeaning),
    describeDriftBasis(report()),
    describeDriftBasis(report({ recentSamples: 0 })),
    describeDriftBasis(report({ recentSamples: 1, comparedAgainst: 1 })),
    describeDriftCorrections(report({ corrections: 1 })) ?? '',
    describeDriftCorrections(report({ corrections: 4 })) ?? '',
    ...describeDrift(
      report({
        state: 'update_recommended',
        directnessChange: 0.4,
        formalityChange: -0.4,
        technicalDensityChange: 0.4,
        sentenceLengthChange: 6,
        paceChange: 0.4,
      }),
    ),
    ...describeDrift(
      report({
        state: 'minor_drift',
        directnessChange: -0.1,
        formalityChange: 0.1,
        technicalDensityChange: -0.1,
        sentenceLengthChange: -2,
        paceChange: -0.1,
      }),
    ),
    describeDriftSince(report({ sinceMs: 0 }), 0) ?? '',
    describeDriftSince(report({ sinceMs: 0 }), 5 * 86_400_000) ?? '',
    describeDriftSince(report({ sinceMs: 0 }), 30 * 86_400_000) ?? '',
    describeDriftSince(report({ sinceMs: 0 }), 200 * 86_400_000) ?? '',
  ];
}

describe('the four states', () => {
  it('names and explains every one of them', () => {
    expect(DRIFT_STATES).toEqual([
      'stable',
      'minor_drift',
      'update_recommended',
      'insufficient_recent_data',
    ]);

    for (const state of DRIFT_STATES) {
      expect(driftStateLabel(state).length).toBeGreaterThan(0);
      expect(driftStateMeaning(state).length).toBeGreaterThan(0);
    }
  });

  it('gives each of them a different name and a different explanation', () => {
    const labels = new Set(DRIFT_STATES.map(driftStateLabel));
    const meanings = new Set(DRIFT_STATES.map(driftStateMeaning));

    expect(labels.size).toBe(DRIFT_STATES.length);
    expect(meanings.size).toBe(DRIFT_STATES.length);
  });

  it('offers the rebuild on the one state that calls for it, and no other', () => {
    for (const state of DRIFT_STATES) {
      expect(driftOffersRebuild(state)).toBe(state === 'update_recommended');
    }
  });
});

describe('not enough to tell', () => {
  // The test this file exists for.
  it('never reads as reassurance', () => {
    expect(driftStateLabel('insufficient_recent_data')).not.toMatch(REASSURANCE);
    expect(driftStateMeaning('insufficient_recent_data')).not.toMatch(REASSURANCE);
  });

  it('says outright that it cannot tell', () => {
    const meaning = driftStateMeaning('insufficient_recent_data');

    expect(meaning).toMatch(/not enough/i);
    expect(meaning).toMatch(/cannot say|cannot tell/i);
    // And says what would change that, so it is not a dead end.
    expect(meaning).toMatch(/answer a few more/i);
  });

  it('is a different sentence from the one that says nothing moved', () => {
    expect(driftStateMeaning('insufficient_recent_data')).not.toBe(driftStateMeaning('stable'));
    expect(driftStateLabel('insufficient_recent_data')).not.toBe(driftStateLabel('stable'));
  });

  it('is given no findings, however the readings happen to have fallen', () => {
    // A profile with nothing recent behind it can still carry non-zero
    // arithmetic. Rendering that as a list of findings would be showing
    // somebody a measurement the state above has just said does not exist.
    const nothing = report({
      state: 'insufficient_recent_data',
      recentSamples: 1,
      directnessChange: 0.9,
      formalityChange: -0.9,
      sentenceLengthChange: 11,
      paceChange: 0.8,
    });

    expect(describeDrift(nothing)).toEqual([]);
  });

  it('is not the same thing as still waiting for an answer', () => {
    expect(driftView(null)).toBe('loading');
    expect(driftView(report({ state: 'insufficient_recent_data' }))).toBe('ready');
  });
});

describe('what came out differently', () => {
  it('says nothing at all when nothing moved', () => {
    expect(describeDrift(report())).toEqual([]);
  });

  it('reads direction and size, and never prints the reading', () => {
    const lines = describeDrift(
      report({
        state: 'update_recommended',
        directnessChange: 0.42,
        formalityChange: -0.2,
        technicalDensityChange: 0.08,
        sentenceLengthChange: -5,
        paceChange: 0.31,
      }),
    );

    expect(lines).toEqual([
      'Your recent sentences have been a good deal shorter.',
      'You have been coming to the point far sooner than you used to.',
      'You have been speaking noticeably more plainly.',
      'There has been slightly more technical vocabulary in what you say.',
      'You have been speaking noticeably faster than your stored style expects.',
    ]);

    // The whole rule of phase 6, still holding: these are readings on scales
    // this renderer has no unit for.
    for (const line of lines) {
      expect(line).not.toMatch(/\d/);
    }
  });

  it('treats a twentieth either way as the same delivery twice', () => {
    expect(
      describeDrift(
        report({
          directnessChange: 0.04,
          formalityChange: -0.04,
          technicalDensityChange: 0.04,
          sentenceLengthChange: 0.9,
          paceChange: 0.04,
        }),
      ),
    ).toEqual([]);
  });

  it('reads the speaking rate as a share rather than as words a minute', () => {
    // The backend sends `0.15` for fifteen per cent faster. A renderer that
    // read it as words a minute would call that no change at all.
    expect(describeDrift(report({ paceChange: 0.15 }))).toEqual([
      'You have been speaking noticeably faster than your stored style expects.',
    ]);
    expect(describeDrift(report({ paceChange: -0.5 }))).toEqual([
      'You have been speaking far more slowly than your stored style expects.',
    ]);
    // A profile with no pace on one side of the window says nothing about it.
    expect(describeDrift(report({ paceChange: null }))).toEqual([]);
  });
});

describe('what it was measured from', () => {
  it('gives both counts, so the state above can be weighed', () => {
    expect(describeDriftBasis(report({ recentSamples: 9, comparedAgainst: 34 }))).toBe(
      '9 recent answers, held against the 34 your stored style was built from.',
    );
    expect(describeDriftBasis(report({ recentSamples: 1, comparedAgainst: 1 }))).toBe(
      '1 recent answer, held against the 1 your stored style was built from.',
    );
  });

  it('says there is nothing recent rather than counting nought answers', () => {
    expect(describeDriftBasis(report({ recentSamples: 0, comparedAgainst: 12 }))).toBe(
      'Nothing recent to measure. Your stored style was built from 12 answers.',
    );
  });

  it('says how far back recent reaches, in a stretch of time rather than a date', () => {
    const day = 86_400_000;

    expect(describeDriftSince(report({ sinceMs: null }), day)).toBeNull();
    expect(describeDriftSince(report({ sinceMs: 0 }), 0)).toBe('Recent means today.');
    expect(describeDriftSince(report({ sinceMs: 0 }), 5 * day)).toBe(
      'Recent means the last 5 days.',
    );
    expect(describeDriftSince(report({ sinceMs: 0 }), 28 * day)).toBe(
      'Recent means the last 4 weeks.',
    );
    expect(describeDriftSince(report({ sinceMs: 0 }), 180 * day)).toBe(
      'Recent means the last 6 months.',
    );
  });

  it('says how much of it the person did on purpose, and stays quiet when none of it was', () => {
    expect(describeDriftCorrections(report({ corrections: 0 }))).toBeNull();
    expect(describeDriftCorrections(report({ corrections: 1 }))).toBe(
      'One of the recent answers is a wording you changed yourself, so part of this is a difference you made on purpose.',
    );
    expect(describeDriftCorrections(report({ corrections: 4 }))).toBe(
      '4 of the recent answers are wordings you changed yourself, so part of this is a difference you made on purpose.',
    );
  });
});

describe('the rebuild', () => {
  it('does nothing on the three states that are not asking for it', () => {
    for (const state of DRIFT_STATES) {
      expect(canRebuildForDrift(report({ state }), false)).toBe(state === 'update_recommended');
    }
  });

  it('does nothing while something else is running, or before an answer', () => {
    expect(canRebuildForDrift(report({ state: 'update_recommended' }), true)).toBe(false);
    expect(canRebuildForDrift(null, false)).toBe(false);
  });

  it('says what pressing it will do, and what it will not', () => {
    expect(DRIFT_REBUILD_NOTE).toMatch(/nothing is deleted/i);
    expect(DRIFT_REBUILD_NOTE).toMatch(/nothing new is claimed about you/i);
  });
});

describe('the words themselves', () => {
  it('describes none of it in the machine’s own words', () => {
    for (const line of everyString()) {
      for (const word of MACHINE_WORDS) {
        expect(line.toLowerCase()).not.toContain(word);
      }
    }
  });

  it('grades nobody, anywhere in it', () => {
    // Speaking more formally than you did in March is a fact about March.
    for (const line of everyString()) {
      expect(line).not.toMatch(GRADING);
      expect(line).not.toMatch(/better|worse|improved|stronger|deteriorat/i);
    }
  });

  it('reads as reassurance nowhere except where reassurance is the finding', () => {
    const consoling = everyString().filter((line) => REASSURANCE.test(line));

    // The one place an all-clear is allowed is the state that measured one.
    expect(consoling).toEqual([driftStateLabel('stable')]);
  });
});
