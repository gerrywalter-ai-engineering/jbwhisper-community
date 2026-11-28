/**
 * Saying it your way — the answer-improvement loop of spec §4.7, and the rule
 * of spec §8 that it exists to keep.
 *
 * Nothing here renders a component. The sentences a candidate reads about their
 * own rewrite are pure functions of the measurement, so they can be asserted
 * word for word rather than reviewed by eye a year from now.
 *
 * The test this file exists for is the one about §8. "The system must never
 * close the loop using untouched AI-generated answers. Otherwise it will
 * progressively train itself to sound more like itself." That is the single
 * most important safety property in the training system, it is invisible from
 * the outside, and the only way a candidate can know it holds is that the
 * screen says so — so the screen saying so is pinned here.
 */

import { describe, expect, it } from 'vitest';

import {
  appendHeard,
  canCompare,
  chosenPair,
  improvablePairs,
  unchangedWording,
} from './useImprovement';
import {
  COMPARE_LABEL,
  IMPROVEMENT_EMPTY,
  IMPROVEMENT_NOTE,
  IMPROVEMENT_OUTCOME,
  IMPROVEMENT_PROMPT,
  NOTHING_ELSE_MOVED,
  OWN_WORDS_NOTE,
  SPEAKING_NOTE,
  SPEAK_YOUR_VERSION,
  STOP_SPEAKING,
  UNCHANGED_NOTE,
  describeDroppedPhrases,
  describeImprovementChoice,
  describeKeptPhrases,
  describeStyleDelta,
  describeStyleSummary,
  lengthComparison,
  wordingOnFile,
} from './types';
import type { ReviewedPair, StyleDelta } from './types';

/** The list phase 2 swept its own copy with, unchanged. */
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
];

/** Language that grades the person rather than describing the reading. */
const GRADING = /too slow|too fast|poor|bad|weak|well done|score|out of ten/i;

function delta(overrides: Partial<StyleDelta> = {}): StyleDelta {
  return {
    pairId: 'pair-1',
    generatedWords: 130,
    spokenWords: 84,
    lengthRatio: 0.65,
    sentenceLengthChange: 0,
    directnessChange: 0,
    formalityChange: 0,
    technicalDensityChange: 0,
    openingChanged: false,
    hedgingChange: 0,
    keptPhrases: [],
    droppedPhrases: [],
    ...overrides,
  };
}

function pair(overrides: Partial<ReviewedPair> = {}): ReviewedPair {
  return {
    id: 'pair-1',
    question: 'How did you decide to shard that table?',
    answer: 'We looked at the access pattern first.',
    category: 'Engineering',
    voiceCategory: 'system_design',
    tags: [],
    askedBy: null,
    startedAtMs: 0,
    endedAtMs: 1_000,
    confidence: 0.8,
    confidenceBreakdown: null,
    closeReason: 'settled',
    status: 'pending',
    reviewStatus: 'automatic',
    vaultPath: null,
    indexed: false,
    transcript: [],
    edited: false,
    answeredByCandidate: true,
    captureKind: 'interview',
    speaker: 'candidate',
    speakerConfidence: 0.9,
    evidenceEligible: true,
    voiceEligible: true,
    voiceWeight: 1,
    voiceApproved: null,
    durationMs: 1_000,
    wordCount: 7,
    interrupted: false,
    normalizedAnswer: 'We looked at the access pattern first.',
    originalQuestion: 'How did you decide to shard that table?',
    originalAnswer: 'We looked at the access pattern first.',
    editHistory: [],
    analysis: null,
    ...overrides,
  };
}

/** Every sentence this screen can put in front of a candidate. */
function everyString(): string[] {
  return [
    IMPROVEMENT_NOTE,
    OWN_WORDS_NOTE,
    IMPROVEMENT_PROMPT,
    IMPROVEMENT_EMPTY,
    IMPROVEMENT_OUTCOME,
    NOTHING_ELSE_MOVED,
    UNCHANGED_NOTE,
    SPEAKING_NOTE,
    SPEAK_YOUR_VERSION,
    STOP_SPEAKING,
    COMPARE_LABEL,
    ...describeStyleDelta(delta()),
    ...describeStyleDelta(
      delta({
        openingChanged: true,
        sentenceLengthChange: -5,
        directnessChange: 0.3,
        formalityChange: -0.2,
        technicalDensityChange: 0.1,
        hedgingChange: -0.4,
      }),
    ),
    ...describeStyleDelta(
      delta({
        lengthRatio: 1.6,
        sentenceLengthChange: 2,
        directnessChange: -0.1,
        formalityChange: 0.4,
        technicalDensityChange: -0.2,
        hedgingChange: 0.2,
      }),
    ),
    describeStyleSummary(delta()),
    describeStyleSummary(delta({ openingChanged: true, hedgingChange: -0.4 })),
    describeKeptPhrases(delta({ keptPhrases: ['the access pattern'] })) ?? '',
    describeDroppedPhrases(delta({ droppedPhrases: ['at the end of the day'] })) ?? '',
    describeImprovementChoice(pair()),
    ...[0, 0.3, 0.5, 0.7, 0.85, 1, 1.2, 1.5, 2, 4].map((ratio) => lengthComparison(ratio)),
  ];
}

describe('the rule of spec §8', () => {
  it('is on the screen, in the candidate’s own language', () => {
    // The property: the loop is never closed with untouched wording this
    // application produced. Invisible from outside, so the screen says it.
    expect(OWN_WORDS_NOTE).toBe(
      'Wording this application produced never teaches it anything on its own. Only what you write or say yourself does. Without that rule it would keep learning from its own sentences and end up sounding like itself rather than like you.',
    );
  });

  it('says which of the two versions teaches, at the moment the two are shown', () => {
    expect(IMPROVEMENT_OUTCOME).toBe(
      'Your version is the one that teaches. The wording on file is kept beside it as the thing it was compared against, and on its own it teaches nothing.',
    );
  });

  it('says what the screen is for without either version winning', () => {
    expect(IMPROVEMENT_NOTE).toBe(
      'Take an answer that is already on file, then give the version you would actually say. Nothing is marked and neither version wins. The two are compared because the difference between them — the length, where it starts, the words you keep — is the part worth learning.',
    );
  });

  it('asks for their version as a question rather than as an instruction', () => {
    expect(IMPROVEMENT_PROMPT).toBe('How would you have put it?');
    expect(SPEAK_YOUR_VERSION).toBe('Say it instead');
    expect(STOP_SPEAKING).toBe('Stop listening');
    expect(COMPARE_LABEL).toBe('Compare the two');
  });

  it('says that what the microphone hears is theirs to correct before anything happens', () => {
    // The half of the loop that could quietly go wrong: a rewrite submitted the
    // moment a transcription landed would be a rewrite nobody had read.
    expect(SPEAKING_NOTE).toBe(
      'What your microphone hears goes into the box, and you can correct it there before anything is compared. Nothing leaves this screen until you press Compare.',
    );
  });

  it('names the trap at the moment somebody could walk into it', () => {
    // An answer handed back unchanged is measured and learned from by nothing.
    // The backend enforces that; this is the sentence that means somebody is
    // not left wondering later why their voice never moved.
    expect(UNCHANGED_NOTE).toBe(
      'That is the wording as it stands, word for word. You can still compare it — a difference of nothing is an honest measurement — but nothing will be learned from it. Wording nobody changed would only teach this application what it already sounds like.',
    );
  });

  it('knows an answer handed back unchanged, whatever the punctuation says', () => {
    const onFile = 'We put a cache in front of Postgres.';

    expect(unchangedWording(onFile, onFile)).toBe(true);
    // The backend compares through its own normaliser, so casing, spacing and
    // punctuation are not a rewrite here either.
    expect(unchangedWording(onFile, '  we put a cache in front of postgres  ')).toBe(true);
    expect(unchangedWording(onFile, 'We put a cache in front of Postgres')).toBe(true);
    expect(unchangedWording(onFile, 'We put a cache in front of it.')).toBe(false);
    // An empty box is not an unchanged rewrite; it is no rewrite at all.
    expect(unchangedWording(onFile, '   ')).toBe(false);
  });

  it('compares against what was captured, not against a later correction', () => {
    // The backend measures from `originalAnswer` — comparing against the
    // corrected wording would measure the last edit rather than the whole
    // difference — so this screen has to show the same text it is comparing.
    expect(
      wordingOnFile(pair({ answer: 'The corrected one.', originalAnswer: 'The captured one.' })),
    ).toBe('The captured one.');
    // A pair that arrived without one still has something to compare against.
    expect(wordingOnFile(pair({ answer: 'The only one.', originalAnswer: '' }))).toBe(
      'The only one.',
    );
  });

  it('says plainly when there is nothing to rewrite yet', () => {
    expect(IMPROVEMENT_EMPTY).toBe(
      'There is nothing on file to rewrite yet. Answer a question in training, or run a session through a real interview, and the answers will be here to rewrite.',
    );
  });
});

describe('the difference between the two versions', () => {
  it('leads on length and on where the answer starts', () => {
    expect(describeStyleDelta(delta({ openingChanged: true }))).toEqual([
      'Yours came to 84 words against 130 on file — about two thirds the length.',
      'You opened it differently. Where an answer starts is most of how it lands, so that is the difference worth looking at first.',
      NOTHING_ELSE_MOVED,
    ]);
  });

  it('says so when the opening survived', () => {
    expect(describeStyleDelta(delta())[1]).toBe('You opened it the same way it did.');
  });

  it('describes each measured habit by direction and size', () => {
    const lines = describeStyleDelta(
      delta({
        sentenceLengthChange: -5,
        directnessChange: 0.3,
        formalityChange: -0.2,
        technicalDensityChange: 0.08,
        hedgingChange: -0.4,
      }),
    );

    expect(lines.slice(2)).toEqual([
      'Your sentences were a good deal shorter than the ones on file.',
      'You came to the point noticeably sooner than it did.',
      'Yours was noticeably plainer than the wording on file.',
      'There was slightly more technical vocabulary in yours.',
      'There were far fewer qualifiers in yours — the “probably”s and the “I think”s.',
    ]);
  });

  it('says the other direction of each of them too', () => {
    const lines = describeStyleDelta(
      delta({
        sentenceLengthChange: 2,
        directnessChange: -0.2,
        formalityChange: 0.4,
        technicalDensityChange: -0.2,
        hedgingChange: 0.2,
      }),
    );

    expect(lines.slice(2)).toEqual([
      'Your sentences ran a little longer than the ones on file.',
      'You took noticeably longer to reach the point than it did.',
      'Yours was far more formal than the wording on file.',
      'There was noticeably less technical vocabulary in yours.',
      'There were noticeably more qualifiers in yours — the “probably”s and the “I think”s.',
    ]);
  });

  it('treats a reading that barely moved as the same wording twice', () => {
    // These are signed readings on scales this renderer has no unit for. A
    // sentence about a fortieth of a scale would be a sentence about noise.
    expect(describeStyleDelta(delta({ directnessChange: 0.02, hedgingChange: -0.03 }))).toEqual([
      'Yours came to 84 words against 130 on file — about two thirds the length.',
      'You opened it the same way it did.',
      NOTHING_ELSE_MOVED,
    ]);
  });

  it('never prints one of those readings as a number', () => {
    // The units are the backend's. A confident figure in the wrong one is worse
    // than no figure, so only the word counts and the ratio are ever printed.
    const lines = describeStyleDelta(
      delta({
        sentenceLengthChange: -5.5,
        directnessChange: 0.31,
        formalityChange: -0.22,
        technicalDensityChange: 0.14,
        hedgingChange: -0.44,
      }),
    ).slice(1);

    for (const line of lines) {
      expect(line).not.toMatch(/\d/);
    }
  });

  it('counts a one-word answer as a word', () => {
    expect(describeStyleDelta(delta({ spokenWords: 1, lengthRatio: 0.01 }))[0]).toBe(
      'Yours came to 1 word against 130 on file — about a third the length.',
    );
  });

  it('says nothing moved when nothing did, which is a result of its own', () => {
    expect(NOTHING_ELSE_MOVED).toBe(
      'Nothing else moved much. The sentence lengths, how formal it was and how much technical vocabulary it carried all came out about the same.',
    );
  });
});

describe('the one sentence somebody walks away with', () => {
  it('reads as a sentence about two pieces of writing', () => {
    expect(
      describeStyleSummary(delta({ openingChanged: true, hedgingChange: -0.4 })),
    ).toBe('Yours was about two thirds the length, opened differently, and used fewer qualifiers.');
  });

  it('drops the clauses there is nothing to say for', () => {
    expect(describeStyleSummary(delta())).toBe('Yours was about two thirds the length.');
    expect(describeStyleSummary(delta({ openingChanged: true }))).toBe(
      'Yours was about two thirds the length and opened differently.',
    );
  });

  it('names one habit rather than pretending it can rank readings on four scales', () => {
    // Fixed precedence, and the reason is arithmetic: the readings are on
    // scales that cannot be compared with one another, so "the largest change"
    // would be a sum of units that do not add up.
    expect(describeStyleSummary(delta({ directnessChange: 0.4, hedgingChange: -0.4 }))).toBe(
      'Yours was about two thirds the length and came to the point sooner.',
    );
    expect(describeStyleSummary(delta({ formalityChange: 0.4 }))).toBe(
      'Yours was about two thirds the length and said it more formally.',
    );
    expect(describeStyleSummary(delta({ technicalDensityChange: -0.4 }))).toBe(
      'Yours was about two thirds the length and carried less technical vocabulary.',
    );
    expect(describeStyleSummary(delta({ sentenceLengthChange: -3 }))).toBe(
      'Yours was about two thirds the length and used shorter sentences.',
    );
  });

  it('puts a ratio into words a person can hold in their head', () => {
    expect(lengthComparison(0.3)).toBe('about a third the length');
    expect(lengthComparison(0.5)).toBe('about half the length');
    expect(lengthComparison(0.65)).toBe('about two thirds the length');
    expect(lengthComparison(0.85)).toBe('a little shorter');
    expect(lengthComparison(1)).toBe('about the same length');
    expect(lengthComparison(1.2)).toBe('a little longer');
    expect(lengthComparison(1.5)).toBe('about half as long again');
    expect(lengthComparison(2)).toBe('about twice the length');
    expect(lengthComparison(4)).toBe('a good deal longer');
    // A rewrite of nothing is a bug upstream, not something to divide by.
    expect(lengthComparison(0)).toBe('nothing at all beside it');
  });
});

describe('the wording that survived', () => {
  it('names what came through and what did not', () => {
    expect(describeKeptPhrases(delta({ keptPhrases: ['the access pattern', 'first'] }))).toBe(
      'Phrases that survived into your version: the access pattern, first.',
    );
    expect(
      describeDroppedPhrases(delta({ droppedPhrases: ['at the end of the day'] })),
    ).toBe('Wording of its own that you dropped: at the end of the day.');
  });

  it('says nothing at all when there is nothing to say', () => {
    expect(describeKeptPhrases(delta())).toBeNull();
    expect(describeDroppedPhrases(delta())).toBeNull();
  });
});

describe('choosing which answer to rewrite', () => {
  it('offers the newest first, and leaves out what there is no point rewriting', () => {
    const pairs = improvablePairs([
      pair({ id: 'a' }),
      pair({ id: 'b', status: 'rejected' }),
      pair({ id: 'c', answer: '   ', originalAnswer: '   ' }),
      pair({ id: 'd' }),
    ]);

    expect(pairs.map((entry) => entry.id)).toEqual(['d', 'a']);
  });

  it('does not disturb the queue it was given', () => {
    const queue = [pair({ id: 'a' }), pair({ id: 'd' })];
    improvablePairs(queue);

    expect(queue.map((entry) => entry.id)).toEqual(['a', 'd']);
  });

  it('keeps the chosen answer while it exists, and falls to the newest when it does not', () => {
    const pairs = [pair({ id: 'd' }), pair({ id: 'a' })];

    expect(chosenPair(pairs, 'a')).toBe('a');
    expect(chosenPair(pairs, null)).toBe('d');
    // Rejected while this screen was open. Pointing at it would offer a rewrite
    // of an answer that is no longer there.
    expect(chosenPair(pairs, 'gone')).toBe('d');
    expect(chosenPair([], 'a')).toBeNull();
  });

  it('says what each answer was, and how long it was', () => {
    expect(describeImprovementChoice(pair())).toBe(
      'How did you decide to shard that table? · 7 words',
    );
    expect(describeImprovementChoice(pair({ wordCount: 1 }))).toBe(
      'How did you decide to shard that table? · 1 word',
    );
    // A pair that arrived without a count is still worth counting.
    expect(describeImprovementChoice(pair({ wordCount: 0 }))).toBe(
      'How did you decide to shard that table? · 7 words',
    );
  });

  it('cuts a long question rather than letting it run off the picker', () => {
    const long = 'a'.repeat(200);
    const label = describeImprovementChoice(pair({ question: long }));

    expect(label.startsWith('a'.repeat(67))).toBe(true);
    expect(label).toContain('…');
  });
});

describe('their version, typed or spoken', () => {
  it('adds what the microphone heard to what is already in the box', () => {
    expect(appendHeard('I would say', 'it was mostly about the access pattern.')).toBe(
      'I would say it was mostly about the access pattern.',
    );
    expect(appendHeard('', 'It was the access pattern.')).toBe('It was the access pattern.');
    expect(appendHeard('I would say ', 'that it held.')).toBe('I would say that it held.');
  });

  it('adds nothing for a line with nothing in it', () => {
    expect(appendHeard('I would say', '   ')).toBe('I would say');
    expect(appendHeard('', '')).toBe('');
  });

  it('will not compare an empty box, or one with nothing to compare it against', () => {
    expect(canCompare('pair-1', 'How I would say it', false)).toBe(true);
    expect(canCompare('pair-1', '   ', false)).toBe(false);
    expect(canCompare(null, 'How I would say it', false)).toBe(false);
    expect(canCompare('pair-1', 'How I would say it', true)).toBe(false);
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

  it('grades neither version, and neither person', () => {
    // The whole screen is a comparison, which is exactly where an opinion would
    // creep in. "Yours was about two thirds the length" is a fact about two
    // pieces of writing; anything with better or worse in it is not.
    for (const line of everyString()) {
      expect(line).not.toMatch(GRADING);
      expect(line).not.toMatch(/better|worse|improved|stronger|correct(ed)? version/i);
    }
  });
});
