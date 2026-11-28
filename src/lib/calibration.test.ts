/**
 * Calibration: the checks before it, the words during it, and the decision
 * about whether it may start at all.
 *
 * Nothing here renders a component — the copy and the decisions are pure
 * functions precisely so that what a candidate reads can be asserted rather
 * than reviewed by eye. Every union is enumerated locally, so a variant added
 * to the backend arrives here as a failing test rather than as a blank cell.
 */

import { describe, expect, it } from 'vitest';

import { blockingChecks, canStartCalibration, preflightSummary } from './useCalibration';
import {
  CALIBRATION_KINDS,
  MEASUREMENT_NOTE,
  SILENT_READING_NOTE,
  calibrationInstruction,
  calibrationKindHint,
  calibrationKindLabel,
  calibrationKindOf,
  calibrationLength,
  calibrationPassageTitle,
  calibrationProgress,
  calibrationSafetyNote,
  describeCalibrationOutcome,
  describeCalibrationPassage,
  describeCalibrationResult,
  describeCalibrationSummary,
  describeSpeechPace,
  isCalibrationMode,
  preflightCheckLabel,
  preflightProblemMessage,
  preflightStateLabel,
  spokenDuration,
  spokenSeconds,
} from './types';
import type {
  CalibrationKind,
  CalibrationResult,
  CalibrationScript,
  CalibrationStep,
  CalibrationSummary,
  PreflightCheck,
  PreflightCheckId,
  PreflightProblem,
  PreflightState,
  SpeechPace,
  TrainingMode,
  TrainingPreflight,
} from './types';

/** Every check the backend can send. Kept here so adding one fails the test. */
const CHECKS: readonly PreflightCheckId[] = [
  'microphone',
  'input_level',
  'transcription',
  'language',
  'voice_learning',
  'storage',
];

const STATES: readonly PreflightState[] = ['ready', 'warning', 'blocked', 'unknown'];

/** Every reason a check can fail. Same reason. */
const PROBLEMS: readonly PreflightProblem[] = [
  'no_device',
  'silent',
  'not_running',
  'not_configured',
  'unwritable',
  'disabled',
  'no_credential',
];

const MODES: readonly TrainingMode[] = [
  'live',
  'transcript',
  'guided',
  'simulation',
  'reading_calibration',
  'paraphrase_calibration',
  'drill',
];

/**
 * Words that name the machinery rather than what the person is doing.
 *
 * Spec §15 gives the first few as the exact phrasings to avoid; the rest are
 * what this codebase calls things internally, plus the names of the models it
 * happens to use. None of them mean anything to somebody being interviewed
 * next week, and a model name in the copy is a promise that outlives the
 * contract behind it.
 */
const MACHINE_WORDS = [
  'embedding',
  'profile rebuild',
  'diarization',
  'diarisation',
  'admission',
  'confidence threshold',
  'ipc',
  'vault',
  'gpt',
  'claude',
  'whisper',
  'llama',
  'gemini',
  'sonnet',
];

function check(id: PreflightCheckId, overrides: Partial<PreflightCheck> = {}): PreflightCheck {
  return { id, state: 'ready', detail: null, problem: null, blocking: true, ...overrides };
}

function preflight(ready: boolean, checks: PreflightCheck[]): TrainingPreflight {
  return { ready, checks };
}

function script(overrides: Partial<CalibrationScript> = {}): CalibrationScript {
  return {
    id: 'neutral',
    kind: 'reading',
    title: 'A reliable system',
    text: 'A reliable system is not only one that works under normal conditions.',
    instruction: null,
    words: 12,
    targetSeconds: 30,
    ...overrides,
  };
}

function result(overrides: Partial<CalibrationResult> = {}): CalibrationResult {
  return {
    scriptId: 'neutral',
    spoken: 'A reliable system is not only one that works under normal conditions.',
    durationMs: 38_400,
    wordsPerMinute: 139.6,
    pauseCount: 4,
    meanPauseMs: 620,
    coverage: 0.96,
    omissions: 2,
    additions: 1,
    compression: 0.62,
    patterns: [],
    ...overrides,
  };
}

function step(overrides: Partial<CalibrationStep> = {}): CalibrationStep {
  return { index: 1, total: 5, script: script(), previous: null, ...overrides };
}

function summary(overrides: Partial<CalibrationSummary> = {}): CalibrationSummary {
  return {
    sessionId: 'cal_monday',
    kind: 'reading',
    results: [result(), result({ scriptId: 'technical', wordsPerMinute: 160.4, durationMs: 41_600 })],
    pace: pace(),
    profileConfidence: 0.62,
    voiceSamplesAdded: 2,
    ...overrides,
  };
}

function pace(overrides: Partial<SpeechPace> = {}): SpeechPace {
  return {
    wordsPerMinute: 141.2,
    pauseFrequencyPerMinute: 6.4,
    meanPauseMs: 620,
    typicalAnswerMs: 72_000,
    turnTakingDelayMs: 900,
    samples: 12,
    ...overrides,
  };
}

describe('the preflight readout', () => {
  it('calls every check what a person would call it', () => {
    // The names of spec §7 step 1. Not the names of the subsystems behind them.
    expect(preflightCheckLabel('microphone')).toBe('Microphone');
    expect(preflightCheckLabel('input_level')).toBe('Input level');
    expect(preflightCheckLabel('transcription')).toBe('Speech input');
    expect(preflightCheckLabel('language')).toBe('Language');
    expect(preflightCheckLabel('voice_learning')).toBe('Candidate voice');
    expect(preflightCheckLabel('storage')).toBe('Storage');

    for (const id of CHECKS) {
      expect(preflightCheckLabel(id)).toBeTruthy();
    }
  });

  it('has a short word for every state, including the one it could not read', () => {
    expect(preflightStateLabel('ready')).toBe('Ready');
    expect(preflightStateLabel('warning')).toBe('Worth a look');
    expect(preflightStateLabel('blocked')).toBe('Not ready');
    // A check that could not be made is not a check that failed, and somebody
    // deciding whether to press Start is entitled to that difference.
    expect(preflightStateLabel('unknown')).toBe('Not checked');

    for (const state of STATES) {
      expect(preflightStateLabel(state).length).toBeLessThan(20);
    }
  });

  it('says what to do about a problem rather than what was measured', () => {
    expect(preflightProblemMessage('silent')).toBe(
      'We cannot hear anything from your microphone. Check it is not muted, and say a few words to test it.',
    );
    expect(preflightProblemMessage('no_device')).toBe(
      'We cannot find a microphone. Plug one in, or pick one under Audio devices, then check again.',
    );
    expect(preflightProblemMessage('disabled')).toBe(
      'Learning how you speak is switched off, so this session would have nothing to teach. Turn Candidate voice on further down, then start again.',
    );

    for (const problem of PROBLEMS) {
      const message = preflightProblemMessage(problem);
      // A sentence, addressed to a person: long enough to say what to do, and
      // punctuated like something written rather than logged.
      expect(message.length).toBeGreaterThan(40);
      expect(message.endsWith('.')).toBe(true);
      expect(message).toMatch(/\byou\b|\byour\b|Sign in|Plug|Pick|Check|Turn/);
    }
  });
});

describe('the line at the top of the readout', () => {
  it('says what is happening before anything has been read', () => {
    expect(preflightSummary(null)).toBe(
      'Checking your microphone, your speech input and where this is kept…',
    );
  });

  it('says so outright when everything is ready', () => {
    expect(preflightSummary(preflight(true, [check('microphone')]))).toBe(
      'Everything is ready. You can start whenever you like.',
    );
  });

  it('counts what has to be sorted out, so nobody has to read six rows to find it', () => {
    const broken = preflight(false, [
      check('microphone', { state: 'blocked', problem: 'no_device' }),
      check('input_level', { state: 'blocked', problem: 'silent' }),
      check('language'),
    ]);

    expect(preflightSummary(broken)).toBe('2 things to sort out before you can start.');
    expect(
      preflightSummary(preflight(false, [check('microphone', { state: 'blocked' })])),
    ).toBe('1 thing to sort out before you can start.');
  });

  it('does not claim a count it cannot back up', () => {
    // Not ready, but nothing blocking says why. Better to point at the rows
    // than to announce zero things to fix beside a Start button that refuses.
    const vague = preflight(false, [check('input_level', { state: 'warning', blocking: false })]);
    expect(preflightSummary(vague)).toBe('Not everything is ready yet. Have a look at the rows below.');
  });
});

describe('the calibration screen', () => {
  it('names both calibrations and says what each one asks of you', () => {
    expect(calibrationKindLabel('reading')).toBe('Read a passage aloud');
    expect(calibrationKindLabel('paraphrase')).toBe('Explain it in your own words');

    for (const kind of CALIBRATION_KINDS) {
      expect(calibrationKindHint(kind).length).toBeGreaterThan(40);
    }
  });

  it('promises on the screen that a passage is never kept as knowledge', () => {
    // The calibration safety property of `phases.md` D2, where the person
    // reading our sentences into a microphone can actually see it.
    for (const kind of CALIBRATION_KINDS) {
      expect(calibrationSafetyNote(kind)).toContain('kept as something you know');
    }
    expect(calibrationSafetyNote('reading')).toContain('The words on the screen are ours');
    expect(calibrationSafetyNote('paraphrase')).toContain('they are never filed as it');
  });

  it('asks for an ordinary speaking voice, in the words of the specification', () => {
    // Spec §4.1. A passage read in a presenting voice measures a voice the
    // candidate will not be interviewed in.
    expect(calibrationInstruction(script())).toBe(
      'Read this aloud in your normal professional speaking voice. Do not try to sound like a ' +
        'presenter. Speak as if you were explaining it to an interviewer.',
    );
  });

  it('prefers the instruction the passage came with', () => {
    // Spec §16.4 puts the ask on the passage, because it is about that passage.
    const redis = script({
      kind: 'paraphrase',
      instruction:
        'Explain this in your own words, as if an interviewer had asked whether you would add Redis to a production system.',
    });

    expect(calibrationInstruction(redis)).toContain('add Redis to a production system');
  });

  it('tells somebody not to read a paraphrase passage out loud', () => {
    // Read aloud by mistake, it is a reading calibration, and nothing in the
    // recording afterwards can tell that it was meant to be their own words.
    expect(SILENT_READING_NOTE).toBe('Read this to yourself. Do not read it out loud.');
    expect(calibrationInstruction(script({ kind: 'paraphrase' }))).toBe(
      'Explain this in your own words, as if an interviewer had just brought it up.',
    );
  });

  it('counts the passages from one, whatever the backend counts from', () => {
    expect(calibrationProgress(step())).toBe('Passage 2 of 5');
    expect(calibrationProgress(step({ index: 0, total: 5 }))).toBe('Passage 1 of 5');
    expect(calibrationProgress(step({ index: 1, script: script({ kind: 'paraphrase' }) }))).toBe(
      'Exercise 2 of 5',
    );
  });

  it('never shows a position past the end of the run', () => {
    expect(calibrationProgress(step({ index: 6, total: 5 }))).toBe('Passage 7 of 7');
  });

  it('says how long the whole thing takes before anybody commits to it', () => {
    expect(calibrationLength([])).toBe('a few minutes');
    expect(calibrationLength([script({ targetSeconds: 40 })])).toBe('about a minute');
    expect(
      calibrationLength([
        script({ targetSeconds: 60 }),
        script({ targetSeconds: 60 }),
        script({ targetSeconds: 60 }),
        script({ targetSeconds: 60 }),
        script({ targetSeconds: 60 }),
      ]),
    ).toBe('about 5 minutes');
  });

  it('says which training modes are a calibration', () => {
    expect(calibrationKindOf('reading_calibration')).toBe('reading');
    expect(calibrationKindOf('paraphrase_calibration')).toBe('paraphrase');

    for (const mode of MODES) {
      const calibration = mode === 'reading_calibration' || mode === 'paraphrase_calibration';
      expect(isCalibrationMode(mode)).toBe(calibration);
      expect(calibrationKindOf(mode) === null).toBe(!calibration);
    }
  });
});

describe('what a passage measured', () => {
  it('reports a reading as a measurement and never as a verdict', () => {
    // Spec §4.1: "You spoke at about 140 words a minute" is a reading. "You
    // speak too slowly" is an opinion about a person, and this application
    // does not have those.
    const lines = describeCalibrationResult(result(), 'reading');

    expect(lines[0]).toBe('You spoke at about 140 words a minute.');
    expect(lines[1]).toBe('That one took you 38 seconds.');
    expect(lines[2]).toBe('You paused 4 times, for about 0.6 seconds each.');
    expect(lines[3]).toBe('You said about 96% of the passage as it was written.');
    expect(lines[4]).toBe(
      'You left out 2 words and added 1 of your own. That happens whenever anybody reads aloud, and it is part of how you sound.',
    );

    for (const line of lines) {
      expect(line).not.toMatch(/too slow|too fast|poor|bad|should have|failed/i);
    }
  });

  it('says nothing about the passage when the words were the candidate’s own', () => {
    // A paraphrase is not compared against the source word for word: the whole
    // point is that they did not repeat it, so "you left out 40 words" would be
    // measuring the exercise working.
    const lines = describeCalibrationResult(result(), 'paraphrase');

    expect(lines[3]).toBe('Your version came to about 62% of the length of the passage.');
    expect(lines[4]).toBe('It carried about 96% of what the passage said.');
    expect(lines.join(' ')).not.toContain('left out');
  });

  it('does not invent pauses that were not there', () => {
    const lines = describeCalibrationResult(result({ pauseCount: 0 }), 'reading');
    expect(lines[2]).toBe('You spoke it through without pausing.');
  });

  it('says so plainly when a passage came out exactly as written', () => {
    const lines = describeCalibrationResult(result({ omissions: 0, additions: 0 }), 'reading');
    expect(lines[4]).toBe('Every word came out as it was written.');
  });

  it('reads a single word and a single pause as singular', () => {
    const lines = describeCalibrationResult(
      result({ omissions: 1, additions: 0, pauseCount: 1, meanPauseMs: 1_000 }),
      'reading',
    );

    expect(lines[2]).toBe('You paused 1 time, for about 1 second each.');
    expect(lines[4]).toContain('left out 1 word.');
  });

  it('says once, on every screen that shows a number, that it is not a score', () => {
    expect(MEASUREMENT_NOTE).toBe(
      'This describes how you speak. It is not a score, and there is nothing here to pass or fail.',
    );
  });
});

describe('what a whole calibration came to', () => {
  it('reports the run at the scale of the run', () => {
    expect(describeCalibrationSummary(summary())).toEqual([
      'You spoke at about 150 words a minute across 2 passages.',
      'That was 1 minute 20 seconds of speaking in all.',
      'You said about 96% of the words as they were written.',
    ]);
  });

  it('describes a paraphrase run by what it did rather than by what it left out', () => {
    expect(describeCalibrationSummary(summary({ kind: 'paraphrase' })).at(-1)).toBe(
      'Your own versions ran to about 62% of the length of the exercises.',
    );
  });

  it('counts one passage as one', () => {
    expect(describeCalibrationSummary(summary({ results: [result()] }))[0]).toBe(
      'You spoke at about 140 words a minute across 1 passage.',
    );
  });

  it('says nothing about a run with nothing in it', () => {
    expect(describeCalibrationSummary(summary({ results: [] }))).toEqual([]);
  });

  it('puts each passage on one line rather than five', () => {
    expect(describeCalibrationPassage(result(), 'reading')).toBe(
      'About 140 words a minute, 38 seconds, 96% of it word for word.',
    );
    expect(describeCalibrationPassage(result(), 'paraphrase')).toBe(
      'About 140 words a minute, 38 seconds, 62% of the length of the passage.',
    );
  });

  it('names each passage, and falls back to its position rather than a blank row', () => {
    const shipped = [script({ id: 'neutral', title: 'A reliable system' })];

    expect(calibrationPassageTitle(shipped, 'neutral', 0, 'reading')).toBe('A reliable system');
    expect(calibrationPassageTitle(shipped, 'gone', 3, 'reading')).toBe('Passage 4');
    expect(calibrationPassageTitle([], 'gone', 1, 'paraphrase')).toBe('Exercise 2');
  });

  it('says what the session produced, which is the point of having done it', () => {
    expect(describeCalibrationOutcome(summary())).toEqual([
      '2 of them are being kept as examples of how you speak.',
      'How much of your speaking style has been learned so far: 62%.',
    ]);

    expect(describeCalibrationOutcome(summary({ voiceSamplesAdded: 1 }))[0]).toBe(
      '1 of them is being kept as an example of how you speak.',
    );
  });

  it('says what to do when a session kept nothing at all', () => {
    // A percentage that did not move, with no explanation, is how somebody
    // concludes the feature does not work rather than that nothing was heard.
    expect(describeCalibrationOutcome(summary({ voiceSamplesAdded: 0 }))[0]).toBe(
      'None of it could be kept as an example this time. Have a look at the rows under “Before you start”, then run it again.',
    );
  });

  it('grades nobody, at the scale of a session either', () => {
    const lines = [
      ...describeCalibrationSummary(summary()),
      ...describeCalibrationSummary(summary({ kind: 'paraphrase' })),
      ...describeCalibrationOutcome(summary()),
      ...describeCalibrationOutcome(summary({ voiceSamplesAdded: 0 })),
      describeCalibrationPassage(result(), 'reading'),
    ];

    for (const line of lines) {
      expect(line).not.toMatch(/too slow|too fast|poor|bad|weak|well done|score|out of ten/i);
    }
  });
});

describe('how you speak, on the voice panel', () => {
  it('describes the pace in sentences rather than figures', () => {
    expect(describeSpeechPace(pace())).toEqual([
      'You speak at about 141 words a minute.',
      'You pause about 6 times a minute, for about 0.6 seconds each.',
      'Your answers usually run 1 minute 12 seconds.',
      'You start speaking about 0.9 seconds after a question ends.',
      'Measured from 12 answers.',
    ]);
  });

  it('says nothing at all until something has been measured', () => {
    // Four zeroes rendered as sentences would read as findings about the
    // person rather than as nothing having happened yet.
    expect(describeSpeechPace(pace({ samples: 0 }))).toEqual([]);
  });

  it('counts one sample as one answer', () => {
    expect(describeSpeechPace(pace({ samples: 1 })).at(-1)).toBe('Measured from 1 answer.');
  });
});

describe('spans of speech in words', () => {
  it('reads a short span as seconds and a long one as minutes', () => {
    expect(spokenDuration(0)).toBe('0 seconds');
    expect(spokenDuration(1_000)).toBe('1 second');
    expect(spokenDuration(38_400)).toBe('38 seconds');
    expect(spokenDuration(60_000)).toBe('1 minute');
    expect(spokenDuration(72_000)).toBe('1 minute 12 seconds');
    expect(spokenDuration(605_000)).toBe('10 minutes 5 seconds');
  });

  it('never renders a negative span', () => {
    expect(spokenDuration(-5_000)).toBe('0 seconds');
    expect(spokenSeconds(-500)).toBe('0 seconds');
  });

  it('drops the decimal point where it says nothing', () => {
    expect(spokenSeconds(620)).toBe('0.6 seconds');
    expect(spokenSeconds(1_000)).toBe('1 second');
    expect(spokenSeconds(2_000)).toBe('2 seconds');
    expect(spokenSeconds(1_500)).toBe('1.5 seconds');
  });
});

describe('whether calibration may start', () => {
  it('refuses until the checks have actually been read', () => {
    // Nothing checked is not the same as nothing wrong, and a Start button
    // that goes ahead on an unread preflight is the one that records eight
    // minutes of silence.
    expect(canStartCalibration(null, false, false)).toBe(false);
  });

  it('starts when everything the backend checked came back ready', () => {
    const ready = preflight(true, [check('microphone'), check('input_level')]);
    expect(canStartCalibration(ready, false, false)).toBe(true);
  });

  it('refuses while something else is already running', () => {
    const ready = preflight(true, [check('microphone')]);
    expect(canStartCalibration(ready, false, true)).toBe(false);
    expect(canStartCalibration(ready, true, false)).toBe(false);
  });

  it('takes the pessimistic reading when the verdict and the checks disagree', () => {
    // They are computed in one place and should never disagree. If they ever
    // do, the failure this guards against is a session that records nothing
    // and reports that it went fine.
    const contradictory = preflight(true, [check('microphone', { state: 'blocked' })]);
    expect(canStartCalibration(contradictory, false, false)).toBe(false);
  });

  it('does not treat a warning on a check that does not block as a blocker', () => {
    const warned = preflight(true, [
      check('microphone'),
      check('input_level', { state: 'warning', blocking: false }),
    ]);

    expect(blockingChecks(warned)).toEqual([]);
    expect(canStartCalibration(warned, false, false)).toBe(true);
  });

  it('counts a blocking check it could not read as a blocker', () => {
    const unread = preflight(false, [check('microphone', { state: 'unknown' })]);
    expect(blockingChecks(unread).map((entry) => entry.id)).toEqual(['microphone']);
  });

  it('has nothing to list before the checks have been read', () => {
    expect(blockingChecks(null)).toEqual([]);
  });
});

describe('the words themselves', () => {
  it('describes none of it in the machine’s own words', () => {
    // Spec §15. The copy says what the person does and what to go and do about
    // it; what this application does with any of it afterwards is not the
    // candidate's problem and is not their language.
    const copy = [
      ...CHECKS.map((id) => preflightCheckLabel(id)),
      ...STATES.map((state) => preflightStateLabel(state)),
      ...PROBLEMS.map((problem) => preflightProblemMessage(problem)),
      ...CALIBRATION_KINDS.map((kind) => calibrationKindLabel(kind)),
      ...CALIBRATION_KINDS.map((kind) => calibrationKindHint(kind)),
      ...CALIBRATION_KINDS.map((kind) => calibrationSafetyNote(kind)),
      ...CALIBRATION_KINDS.map((kind: CalibrationKind) =>
        calibrationInstruction(script({ kind })),
      ),
      ...describeCalibrationResult(result(), 'reading'),
      ...describeCalibrationResult(result(), 'paraphrase'),
      ...describeCalibrationSummary(summary()),
      ...describeCalibrationSummary(summary({ kind: 'paraphrase' })),
      ...describeCalibrationOutcome(summary()),
      ...describeCalibrationOutcome(summary({ voiceSamplesAdded: 0 })),
      describeCalibrationPassage(result(), 'reading'),
      describeCalibrationPassage(result(), 'paraphrase'),
      calibrationPassageTitle([], 'gone', 0, 'reading'),
      ...describeSpeechPace(pace()),
      MEASUREMENT_NOTE,
      SILENT_READING_NOTE,
    ];

    for (const line of copy) {
      for (const word of MACHINE_WORDS) {
        expect(line.toLowerCase()).not.toContain(word);
      }
    }
  });
});
