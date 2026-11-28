import { describe, expect, it } from 'vitest';

import { describeTraining } from '../components/Transport';
import { applyPair, availableMode, isLatest, pendingPairs, settled } from './useTraining';
import {
  captureKindLabel,
  closeReasonLabel,
  confidencePercent,
  speakerLabel,
  trainingModeHint,
  trainingModeLabel,
  trainingTimestamp,
} from './types';
import type {
  CaptureKind,
  ReviewedPair,
  Speaker,
  TrainingMode,
  TrainingModeInfo,
  TrainingStatus,
} from './types';

/** Every mode the backend can send. Kept here so adding one fails the test. */
const MODES: readonly TrainingMode[] = [
  'live',
  'transcript',
  'guided',
  'simulation',
  'reading_calibration',
  'paraphrase_calibration',
  'drill',
];

/** Every kind a capture can be. Same reason. */
const CAPTURE_KINDS: readonly CaptureKind[] = [
  'interview',
  'warm_up',
  'reading_calibration',
  'paraphrase_calibration',
  'drill',
];

const SPEAKERS: readonly Speaker[] = ['candidate', 'interviewer', 'unknown'];

/** The two calibrations, which are the modes that promise the most. */
const CALIBRATIONS: readonly TrainingMode[] = ['reading_calibration', 'paraphrase_calibration'];

/**
 * Words that name the machinery rather than what the person is doing.
 *
 * Spec §15 gives three of these as the exact phrasings to avoid, and the
 * fourth is the one the backend calls the gate a voice sample passes. None of
 * them mean anything to somebody being interviewed next week.
 */
const MACHINE_WORDS = ['embedding', 'profile rebuild', 'diarization', 'diarisation', 'admission'];

function status(overrides: Partial<TrainingStatus> = {}): TrainingStatus {
  return {
    active: true,
    paused: false,
    mode: 'live',
    harvesting: false,
    session: 'monday',
    elapsedMs: 1_000,
    captured: 0,
    saved: 0,
    pending: 0,
    rejected: 0,
    awaiting: null,
    answerWords: 0,
    transcriptLines: 0,
    lastError: null,
    ...overrides,
  };
}

function pair(id: string, overrides: Partial<ReviewedPair> = {}): ReviewedPair {
  return {
    id,
    question: 'How did you cut the tail latency?',
    answer: 'We replaced the allocator.',
    category: 'Performance',
    voiceCategory: 'system_design',
    tags: [],
    askedBy: 'Tom',
    startedAtMs: 1_000,
    endedAtMs: 4_000,
    confidence: 0.82,
    // Contributions to the total rather than scores out of one: the four
    // ceilings are 0.60, 0.15, 0.15 and 0.10.
    confidenceBreakdown: {
      total: 0.82,
      reading: 0.42,
      completeness: 0.15,
      length: 0.15,
      uninterrupted: 0.1,
    },
    closeReason: 'settled',
    status: 'pending',
    reviewStatus: 'approved',
    vaultPath: null,
    indexed: false,
    transcript: [],
    answeredByCandidate: true,
    edited: false,
    captureKind: 'interview',
    speaker: 'candidate',
    speakerConfidence: 0.97,
    evidenceEligible: true,
    voiceEligible: true,
    voiceWeight: 1,
    voiceApproved: null,
    durationMs: 3_000,
    wordCount: 4,
    interrupted: false,
    normalizedAnswer: 'We replaced the allocator.',
    originalQuestion: 'How did you cut the tail latency?',
    originalAnswer: 'We replaced the allocator.',
    editHistory: [],
    analysis: null,
    ...overrides,
  };
}

function modeInfo(
  mode: TrainingMode,
  available: boolean,
  requires: string | null = null,
): TrainingModeInfo {
  return { mode, available, requires };
}

describe('the captured-pair queue', () => {
  it('adds a pair it has not seen before', () => {
    const queue = applyPair([], pair('tq_1'));
    expect(queue).toHaveLength(1);
    expect(queue[0]?.id).toBe('tq_1');
  });

  it('replaces a pair rather than showing it twice', () => {
    // The same pair arrives again every time it is saved, edited or rejected.
    // Appending would leave the reviewer looking at two copies of one exchange.
    const first = applyPair([], pair('tq_1'));
    const saved = applyPair(first, pair('tq_1', { status: 'saved', indexed: true }));

    expect(saved).toHaveLength(1);
    expect(saved[0]?.status).toBe('saved');
    expect(saved[0]?.indexed).toBe(true);
  });

  it('keeps a replaced pair in its original position', () => {
    // A row that jumps while somebody is reading it is a row they lose.
    const queue = [pair('tq_1'), pair('tq_2'), pair('tq_3')];
    const updated = applyPair(queue, pair('tq_2', { answer: 'A longer answer.' }));

    expect(updated.map((entry) => entry.id)).toEqual(['tq_1', 'tq_2', 'tq_3']);
    expect(updated[1]?.answer).toBe('A longer answer.');
  });

  it('does not mutate the queue it was given', () => {
    const queue = [pair('tq_1')];
    applyPair(queue, pair('tq_1', { status: 'saved' }));
    expect(queue[0]?.status).toBe('pending');
  });

  it('counts only what is still waiting for a person', () => {
    const queue = [
      pair('tq_1'),
      pair('tq_2', { status: 'saved' }),
      pair('tq_3', { status: 'rejected' }),
      pair('tq_4'),
    ];

    expect(pendingPairs(queue).map((entry) => entry.id)).toEqual(['tq_1', 'tq_4']);
  });
});

describe('what the review panel shows', () => {
  it('rounds confidence rather than truncating it', () => {
    // 0.749 reading as 74% while the threshold is 75% would look like a bug to
    // somebody comparing the badge against the setting.
    expect(confidencePercent(0.749)).toBe(75);
    expect(confidencePercent(0.82)).toBe(82);
    expect(confidencePercent(0)).toBe(0);
    expect(confidencePercent(1)).toBe(100);
  });

  it('clamps a confidence outside the range instead of rendering nonsense', () => {
    expect(confidencePercent(-1)).toBe(0);
    expect(confidencePercent(2)).toBe(100);
  });

  it('shows the hour only when there is one', () => {
    expect(trainingTimestamp(0)).toBe('0:00');
    expect(trainingTimestamp(9_000)).toBe('0:09');
    expect(trainingTimestamp(412_300)).toBe('6:52');
    expect(trainingTimestamp(3_723_000)).toBe('1:02:03');
  });

  it('never renders a negative position', () => {
    expect(trainingTimestamp(-5_000)).toBe('0:00');
  });

  it('says why an answer stopped in words rather than a code', () => {
    expect(closeReasonLabel('settled')).toBe('they stopped speaking');
    expect(closeReasonLabel('new_question')).toBe('the next question arrived');
    expect(closeReasonLabel('length_limit')).toBe('the answer ran long');
    expect(closeReasonLabel('session_ended')).toBe('training stopped');
  });

  // Was "names both modes": there are seven now, and a mode reaching the picker
  // without a label or a hint is a radio button with nothing to decide on.
  it('names every mode and explains what each one asks of you', () => {
    for (const mode of MODES) {
      expect(trainingModeLabel(mode)).toBeTruthy();
      expect(trainingModeHint(mode).length).toBeGreaterThan(40);
    }

    expect(trainingModeLabel('live')).toBe('Pair as you speak');
    expect(trainingModeLabel('transcript')).toBe('Record and read after');
    expect(trainingModeLabel('guided')).toBe('One question at a time');
    expect(trainingModeLabel('simulation')).toBe('Full mock interview');
    expect(trainingModeLabel('reading_calibration')).toBe('Read a passage aloud');
    expect(trainingModeLabel('paraphrase_calibration')).toBe('Explain it in your own words');
    expect(trainingModeLabel('drill')).toBe('Practice one question');

    // The distinctions that decide which one somebody should pick.
    expect(trainingModeHint('live')).toContain('microphone');
    expect(trainingModeHint('transcript')).toContain('when you stop');
    expect(trainingModeHint('guided')).toContain('one interview question');
    expect(trainingModeHint('simulation')).toContain('interrupted');
    expect(trainingModeHint('drill')).toContain('more than once');
  });

  it('promises at the point of choosing that a calibration teaches style only', () => {
    // D2 and spec §4.5. This is the one thing about these two modes somebody
    // has to be able to read before they start, not after.
    for (const mode of CALIBRATIONS) {
      expect(trainingModeHint(mode)).toContain('kept as something you know');
    }
    // And for a reading passage, why: the sentences were written for them.
    expect(trainingModeHint('reading_calibration')).toContain('The words are not yours');
  });

  it('says what a capture was in the words a candidate would use', () => {
    expect(captureKindLabel('interview')).toBe('interview answer');
    expect(captureKindLabel('warm_up')).toBe('warm-up');
    expect(captureKindLabel('reading_calibration')).toBe('a passage you read aloud');
    expect(captureKindLabel('paraphrase_calibration')).toBe('a passage in your own words');
    expect(captureKindLabel('drill')).toBe('practice question');

    for (const kind of CAPTURE_KINDS) {
      expect(captureKindLabel(kind)).toBeTruthy();
    }
  });

  it('says plainly when it does not know who spoke', () => {
    // Spec §15: "not sure who said this", not a confidence figure nobody
    // outside this codebase can act on. The pair is theirs to correct.
    expect(speakerLabel('candidate')).toBe('you answered this');
    expect(speakerLabel('interviewer')).toBe('the interviewer said this');
    expect(speakerLabel('unknown')).toBe('not sure who said this');

    for (const speaker of SPEAKERS) {
      expect(speakerLabel(speaker)).toBeTruthy();
    }
  });

  it('describes none of it in the machine’s own words', () => {
    // Spec §15. The copy says what the person does; what this application does
    // with it afterwards is not the candidate's problem and not their language.
    const copy = [
      ...MODES.map((mode) => trainingModeLabel(mode)),
      ...MODES.map((mode) => trainingModeHint(mode)),
      ...CAPTURE_KINDS.map((kind) => captureKindLabel(kind)),
      ...SPEAKERS.map((speaker) => speakerLabel(speaker)),
    ];

    for (const line of copy) {
      for (const word of MACHINE_WORDS) {
        expect(line.toLowerCase()).not.toContain(word);
      }
    }
  });
});

describe('which mode Start points at', () => {
  it('keeps the chosen mode when the backend can run it', () => {
    const modes = [modeInfo('live', true), modeInfo('guided', true)];
    expect(availableMode(modes, 'guided')).toBe('guided');
  });

  it('moves off a mode this build has no driver for', () => {
    // Otherwise the picker shows nothing selected while Start goes ahead with
    // the unavailable mode anyway, which reads as the button being broken.
    const modes = [modeInfo('live', true), modeInfo('drill', false, 'Drills arrive in a later update.')];
    expect(availableMode(modes, 'drill')).toBe('live');
  });

  it('leaves the choice alone when nothing is available rather than inventing one', () => {
    expect(availableMode([], 'live')).toBe('live');
    expect(availableMode([modeInfo('guided', false, 'Needs a voice profile first.')], 'live')).toBe(
      'live',
    );
  });
});

describe('what the transport strip says while training runs', () => {
  it('tells recording apart from capturing', () => {
    // Transcript mode collects nothing until it stops. Saying "capturing" would
    // make somebody think their answers were already being filed.
    const recording = describeTraining(status({ mode: 'transcript' }));
    expect(recording).toContain('Nothing is captured until you stop');
    expect(recording).not.toContain('Capturing your answers');

    const live = describeTraining(status({ mode: 'live', captured: 3, pending: 2 }));
    expect(live).toContain('Capturing your answers');
    expect(live).toContain('3 captured');
    expect(live).toContain('2 awaiting review');
  });

  it('says when a model is reading the transcript, whichever mode it was', () => {
    // The one state where the session is over but work is still happening, and
    // the moment somebody is most likely to think it has finished.
    const harvesting = describeTraining(
      status({ active: false, harvesting: true, mode: 'transcript' }),
    );
    expect(harvesting).toContain('reading the whole transcript');
  });

  it('says a paused session is collecting nothing', () => {
    expect(describeTraining(status({ paused: true }))).toContain('until you resume');
  });

  it('reports what transcript mode has filed once it has filed something', () => {
    const done = describeTraining(status({ mode: 'transcript', captured: 7 }));
    expect(done).toContain('7 filed so far');
  });

  it('never tells a calibration that its answers are being filed', () => {
    // The strip is the only thing on screen during a session, and a reading
    // passage described as a captured answer is the promise of D2 broken in
    // the one place somebody would read it.
    for (const mode of CALIBRATIONS) {
      const line = describeTraining(status({ mode, captured: 2 }));
      expect(line).toContain('Nothing said here is kept as something you know');
      expect(line).toContain('2 recorded so far');
      expect(line).not.toContain('Capturing your answers');
    }
  });

  it('says something for every mode rather than falling silent on a new one', () => {
    for (const mode of MODES) {
      expect(describeTraining(status({ mode }))).toBeTruthy();
    }
  });
});

describe('commands and reads that overlap', () => {
  it('applies a read only while nothing newer is known', () => {
    // Asked third, and nothing has happened since: it is the news.
    expect(isLatest(3, 3)).toBe(true);
    // Asked third; an event or a later read arrived before it came back.
    expect(isLatest(3, 4)).toBe(false);
  });

  it('stays busy until the last command is back, and never counts below zero', () => {
    expect(settled(2)).toBe(1);
    expect(settled(1)).toBe(0);
    expect(settled(0)).toBe(0);
  });
});
