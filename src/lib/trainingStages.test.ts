/**
 * Where the training tab sends somebody.
 *
 * The tab used to be fourteen open cards in one column, and the complaint that
 * produced this file was not that any of them was wrong — it was that nothing
 * on the screen said which one was yours tonight. So the answer to that is a
 * function, and the reason it is a function is that it can be pinned here.
 *
 * The order of the checks is the whole behaviour, and each of these tests is
 * one thing beating another: a running session beats a nagging queue, an unread
 * preflight beats calibration, a blocked microphone beats everything that would
 * record into it. Reorder them and one of these fails, which is the point —
 * getting this order wrong is how somebody ends up being told to calibrate
 * while they are half way through answering a question.
 */

import { describe, expect, it } from 'vitest';

import {
  FEATURED_TILE,
  PRACTICE_PHASES,
  PRACTICE_TILES,
  TRAINING_CARDS,
  TRAINING_STAGES,
  nextStep,
  practicePhase,
  runnerCard,
  stageMarks,
  stageOfCard,
  tileOfMode,
  type TrainingRouteInput,
} from './trainingStages';
import type {
  DriftReport,
  PreflightCheck,
  TrainingPlan,
  TrainingPreflight,
  VoiceProfileSummary,
} from './types';

// --- fixtures ----------------------------------------------------------------

function check(overrides: Partial<PreflightCheck> = {}): PreflightCheck {
  return {
    id: 'microphone',
    state: 'ready',
    blocking: true,
    detail: null,
    problem: null,
    ...overrides,
  };
}

function preflight(overrides: Partial<TrainingPreflight> = {}): TrainingPreflight {
  return { ready: true, checks: [check()], ...overrides };
}

function profile(overrides: Partial<VoiceProfileSummary> = {}): VoiceProfileSummary {
  return {
    enabled: true,
    available: true,
    language: 'en',
    tone: 'conversational_professional',
    toneDescription: '',
    confidence: 0.6,
    confidenceLevel: 'usable',
    directness: 0.5,
    formality: 0.5,
    technicalDensity: 0.5,
    sampleCount: 20,
    approvedSampleCount: 12,
    pendingSamples: 0,
    preferredSentences: 4,
    preferredSentenceWords: 16,
    categories: [],
    explanationPatterns: [],
    preferredPhrases: [],
    ready: true,
    answerVoice: 'my_voice',
    answerLength: 'as_measured',
    pace: null,
    lastUpdatedAtMs: 0,
    ...overrides,
  };
}

function plan(overrides: Partial<TrainingPlan> = {}): TrainingPlan {
  return {
    role: null,
    drift: null,
    items: [{ category: 'leadership', questions: 3, reason: 'weakest_category' }],
    estimatedMinutes: 12,
    overallReadiness: 0.4,
    overallLevel: 'basic',
    projectedReadiness: 0.5,
    projectedLevel: 'usable',
    ...overrides,
  };
}

/** Everything green, nothing outstanding: the state the last branch is for. */
function settled(overrides: Partial<TrainingRouteInput> = {}): TrainingRouteInput {
  return {
    preflight: preflight(),
    sessionActive: false,
    sessionMode: 'guided',
    pending: 0,
    profile: profile(),
    drift: null,
    plan: null,
    readiness: [],
    ...overrides,
  };
}

// --- the order of the checks -------------------------------------------------

describe('nextStep', () => {
  it('always has an answer, even with nothing left to fix', () => {
    const step = nextStep(settled());

    expect(step.card).toBe(TRAINING_CARDS.start);
    expect(step.stage).toBe('practise');
    expect(step.urgent).toBe(false);
  });

  it('sends somebody to the runner their session is being answered in', () => {
    const step = nextStep(settled({ sessionActive: true, sessionMode: 'drill', pending: 4 }));

    expect(step.card).toBe(TRAINING_CARDS.drills);
    expect(step.stage).toBe('practise');
  });

  it('does not nag about the queue while a session is running', () => {
    const running = nextStep(settled({ sessionActive: true, sessionMode: 'guided', pending: 9 }));

    expect(running.card).toBe(TRAINING_CARDS.guided);
    expect(running.title).toBe('A session is running');
  });

  it('falls back to the start card for a session with no runner of its own', () => {
    const step = nextStep(settled({ sessionActive: true, sessionMode: 'transcript' }));

    expect(step.card).toBe(TRAINING_CARDS.start);
  });

  it('treats an unread preflight as a blocker rather than as a pass', () => {
    const step = nextStep(settled({ preflight: null, profile: profile() }));

    expect(step.card).toBe(TRAINING_CARDS.preflight);
    expect(step.urgent).toBe(true);
  });

  it('counts the blocking checks in the line it shows', () => {
    const two = preflight({
      ready: false,
      checks: [
        check({ id: 'microphone', state: 'blocked' }),
        check({ id: 'transcription', state: 'unknown' }),
        // Not blocking, so not counted: a warning is not a reason to stop.
        check({ id: 'storage', state: 'warning', blocking: false }),
      ],
    });

    expect(nextStep(settled({ preflight: two })).title).toBe('2 things to sort out first');
  });

  it('says "thing" rather than "things" for one', () => {
    const one = preflight({
      ready: false,
      checks: [check({ state: 'blocked' })],
    });

    expect(nextStep(settled({ preflight: one })).title).toBe('1 thing to sort out first');
  });

  it('keeps somebody on the checks when the backend says not ready, blockers or not', () => {
    // Nothing here is blocking, so the count is zero — and a session still
    // cannot start, which is the case this branch exists for.
    const warned = preflight({
      ready: false,
      checks: [check({ id: 'voice_learning', state: 'warning', blocking: false })],
    });
    const step = nextStep(settled({ preflight: warned }));

    expect(step.card).toBe(TRAINING_CARDS.preflight);
    expect(step.urgent).toBe(true);
  });

  it('puts calibration ahead of the queue and the plan', () => {
    const step = nextStep(
      settled({
        profile: profile({ confidenceLevel: 'not_trained' }),
        pending: 5,
        plan: plan(),
      }),
    );

    expect(step.card).toBe(TRAINING_CARDS.calibration);
    expect(step.stage).toBe('setup');
  });

  it('does not send somebody to calibrate when voice learning is switched off', () => {
    const step = nextStep(
      settled({ profile: profile({ available: false, confidenceLevel: 'not_trained' }) }),
    );

    expect(step.card).not.toBe(TRAINING_CARDS.calibration);
  });

  it('puts the waiting queue ahead of drift and the plan', () => {
    const report: DriftReport = { state: 'update_recommended' } as DriftReport;
    const step = nextStep(settled({ pending: 3, drift: report, plan: plan() }));

    expect(step.card).toBe(TRAINING_CARDS.captured);
    expect(step.title).toBe('3 answers waiting for you');
  });

  it('says "answer" rather than "answers" for one', () => {
    expect(nextStep(settled({ pending: 1 })).title).toBe('1 answer waiting for you');
  });

  it('raises drift only in the state that recommends doing something', () => {
    const stable: DriftReport = { state: 'stable' } as DriftReport;
    const moved: DriftReport = { state: 'update_recommended' } as DriftReport;

    expect(nextStep(settled({ drift: stable })).card).toBe(TRAINING_CARDS.start);
    expect(nextStep(settled({ drift: moved })).card).toBe(TRAINING_CARDS.drift);
  });

  it('quotes the plan when there is one to quote', () => {
    const step = nextStep(settled({ plan: plan() }));

    expect(step.card).toBe(TRAINING_CARDS.start);
    expect(step.detail).toContain('3 questions across 1 subject');
    expect(step.detail).toContain('about 12 minutes');
  });

  it('ignores a plan with nothing in it', () => {
    const step = nextStep(settled({ plan: plan({ items: [] }) }));

    expect(step.title).toBe('Start a session');
  });

  it('never marks an ordinary suggestion urgent', () => {
    const suggestions = [
      settled(),
      settled({ pending: 2 }),
      settled({ plan: plan() }),
      settled({ profile: profile({ confidenceLevel: 'not_trained' }) }),
    ];

    for (const input of suggestions) expect(nextStep(input).urgent).toBe(false);
  });
});

// --- the rail ----------------------------------------------------------------

describe('stageMarks', () => {
  it('shows the waiting count from anywhere on the tab', () => {
    expect(stageMarks(settled({ pending: 7 })).review).toEqual({ text: '7', tone: 'attention' });
  });

  it('says nothing about a queue that is empty', () => {
    expect(stageMarks(settled()).review.text).toBeNull();
  });

  it('marks set up as unchecked before the preflight has been read', () => {
    expect(stageMarks(settled({ preflight: null })).setup).toEqual({
      text: 'not checked',
      tone: 'attention',
    });
  });

  it('counts what has to be fixed ahead of asking for a calibration', () => {
    const blocked = preflight({ ready: false, checks: [check({ state: 'blocked' })] });
    const marks = stageMarks(
      settled({ preflight: blocked, profile: profile({ confidenceLevel: 'not_trained' }) }),
    );

    expect(marks.setup).toEqual({ text: '1 to fix', tone: 'warn' });
  });

  it('does not read as ready while the backend says it is not', () => {
    const warned = preflight({
      ready: false,
      checks: [check({ id: 'voice_learning', state: 'warning', blocking: false })],
    });

    expect(stageMarks(settled({ preflight: warned })).setup).toEqual({
      text: 'have a look',
      tone: 'warn',
    });
  });

  it('asks for a calibration once nothing is blocking one', () => {
    const marks = stageMarks(settled({ profile: profile({ confidenceLevel: 'not_trained' }) }));

    expect(marks.setup).toEqual({ text: 'calibrate', tone: 'attention' });
  });

  it('reads as ready once the checks pass and the profile has been trained', () => {
    expect(stageMarks(settled()).setup).toEqual({ text: 'ready', tone: 'ok' });
  });

  it('says a session is running rather than how many are planned', () => {
    const marks = stageMarks(settled({ sessionActive: true, plan: plan() }));

    expect(marks.practise).toEqual({ text: 'running', tone: 'ok' });
  });

  it('carries the planned count when nothing is running', () => {
    expect(stageMarks(settled({ plan: plan() })).practise).toEqual({
      text: '3 planned',
      tone: 'muted',
    });
  });

  it('marks the profile out of date only when a rebuild is recommended', () => {
    const moved: DriftReport = { state: 'update_recommended' } as DriftReport;
    const thin: DriftReport = { state: 'insufficient_recent_data' } as DriftReport;

    expect(stageMarks(settled({ drift: moved })).profile.text).toBe('out of date');
    expect(stageMarks(settled({ drift: thin })).profile.text).toBeNull();
  });
});

// --- the map -----------------------------------------------------------------

describe('the stage map', () => {
  it('gives every card a stage that exists', () => {
    const ids = new Set(TRAINING_STAGES.map((stage) => stage.id));

    for (const card of Object.values(TRAINING_CARDS)) {
      expect(ids.has(stageOfCard(card))).toBe(true);
    }
  });

  it('numbers the stages from one, in order', () => {
    expect(TRAINING_STAGES.map((stage) => stage.step)).toEqual([1, 2, 3, 4]);
  });

  it('puts the JB-Live interviewer with the other ways of practising', () => {
    expect(stageOfCard(TRAINING_CARDS.live)).toBe('practise');
  });

  it('describes every stage in one short sentence', () => {
    for (const stage of TRAINING_STAGES) {
      expect(stage.lead.split('. ').length).toBeLessThanOrEqual(2);
      expect(stage.lead.length).toBeLessThanOrEqual(90);
    }
  });

  it('points a calibration session at the calibration card', () => {
    expect(runnerCard('reading_calibration')).toBe(TRAINING_CARDS.calibration);
    expect(runnerCard('paraphrase_calibration')).toBe(TRAINING_CARDS.calibration);
  });

  it('has no runner for the modes that are not answered on this tab', () => {
    expect(runnerCard('live')).toBeNull();
    expect(runnerCard('transcript')).toBeNull();
  });
});

describe('the Practise stage', () => {
  it('offers the JB-Live interviewer first', () => {
    expect(PRACTICE_TILES[0]).toBe(FEATURED_TILE);
    expect(FEATURED_TILE.mode).toBeNull();
  });

  it('gives every other way to practise a mode and one short line', () => {
    for (const tile of PRACTICE_TILES.slice(1)) {
      expect(tile.mode).not.toBeNull();
      expect(tile.line.split(' ').length).toBeLessThanOrEqual(7);
    }
  });

  it('keeps calibration out of Practise: it belongs to Set up', () => {
    expect(tileOfMode('reading_calibration')).toBeNull();
    expect(tileOfMode('paraphrase_calibration')).toBeNull();
    expect(tileOfMode('guided')).toBe('guided');
  });

  it('walks the timeline choose, start, answer, review', () => {
    expect(PRACTICE_PHASES.map((phase) => phase.id)).toEqual([
      'choose',
      'start',
      'answer',
      'review',
    ]);
    expect(practicePhase({ chosen: false, active: false, pending: 0 })).toBe('choose');
    expect(practicePhase({ chosen: true, active: false, pending: 0 })).toBe('start');
    expect(practicePhase({ chosen: true, active: true, pending: 3 })).toBe('answer');
    expect(practicePhase({ chosen: false, active: false, pending: 2 })).toBe('review');
  });
});
