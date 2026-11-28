/**
 * Category readiness, the training plan, and the question on screen.
 *
 * Nothing here renders a component — the copy and the decisions are pure
 * functions precisely so that what a candidate reads can be asserted rather
 * than reviewed by eye. Every union is enumerated locally, so a variant added
 * to the backend arrives here as a failing test rather than as a blank cell.
 *
 * Two sweeps run over everything this phase writes. One says none of it is in
 * the machine's own words, and one says none of it grades the person: a
 * readiness percentage is a reading about how much this application has
 * learned, and the moment it starts reading as a mark out of a hundred the
 * feature is doing the opposite of what spec §15 asks for.
 */

import { describe, expect, it } from 'vitest';

import { byLeastLearned, canAskQuestion, needsTraining, readinessSummary } from './useGuided';
import {
  EMPTY_PLAN_NOTE,
  PROJECTION_NOTE,
  QUESTION_FAILED_NOTE,
  READINESS_LEVELS,
  READINESS_NOTE,
  STALE_NOTE,
  VOICE_CATEGORIES,
  WARM_UP_NOTE,
  describeCapturedSoFar,
  describeCategorySamples,
  describeLastTrained,
  describePlanItem,
  describePlanLength,
  describePlanProjection,
  describePlanRole,
  describeShortfall,
  difficultyLabel,
  plannedQuestions,
  readinessLevelLabel,
  readinessLevelMeaning,
  readinessPercent,
  selectionReasonLabel,
  shortfallMessage,
  voiceCategoryLabel,
} from './types';
import type {
  CategoryReadiness,
  ReadinessLevel,
  SelectionReason,
  Shortfall,
  TrainingPlan,
  TrainingPlanItem,
  VoiceCategory,
} from './types';

/** Every subject the backend can send. Kept here so adding one fails the test. */
const CATEGORIES: readonly VoiceCategory[] = [
  'technical_explanation',
  'system_design',
  'tradeoff',
  'experience',
  'behavioral',
  'leadership',
  'coding',
  'career',
  'general',
];

/** The six rungs of spec §12, lowest first. */
const LEVELS: readonly ReadinessLevel[] = [
  'not_trained',
  'starting',
  'basic',
  'usable',
  'strong',
  'well_calibrated',
];

/** Everything that can be missing in a subject. Same reason. */
const SHORTFALLS: readonly Shortfall[] = [
  'no_samples',
  'too_few_samples',
  'answers_too_short',
  'too_similar',
  'low_confidence',
  'stale',
  'inconsistent',
];

/** Every reason a question can have been chosen. Same reason. */
const REASONS: readonly SelectionReason[] = [
  'weakest_category',
  'requested_category',
  'diversity',
  'staleness',
  'role_target',
  'follow_up',
  'warm_up',
];

/**
 * Words that name the machinery rather than what the person is doing.
 *
 * The list phase 2 swept its own copy with, unchanged: spec §15 gives the first
 * few as the exact phrasings to avoid, the rest are what this codebase calls
 * things internally, and a model name in the copy is a promise that outlives
 * the contract behind it.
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
  'readiness formula',
  'gpt',
  'claude',
  'whisper',
  'llama',
  'gemini',
  'sonnet',
];

/**
 * Language that grades the person rather than describing the reading.
 *
 * The sweep phase 2 put over the calibration copy, extended to everything this
 * phase writes. A percentage here says how much this application has learned;
 * the moment the words around it start saying how good somebody is, it has
 * become a mark and the whole surface is a test.
 */
const GRADING = /too slow|too fast|poor|bad|weak|well done|score|out of ten/i;

function readiness(overrides: Partial<CategoryReadiness> = {}): CategoryReadiness {
  return {
    category: 'system_design',
    readiness: 0.42,
    level: 'basic',
    samples: 6,
    usableSamples: 6,
    questionsAsked: 6,
    coverage: 0.5,
    quality: 0.8,
    consistency: 0.7,
    confidence: 0.9,
    recency: 1,
    lastTrainedAtMs: null,
    stale: false,
    shortfall: null,
    suggestedQuestions: 0,
    ...overrides,
  };
}

function item(overrides: Partial<TrainingPlanItem> = {}): TrainingPlanItem {
  return { category: 'behavioral', questions: 3, reason: 'weakest_category', ...overrides };
}

function plan(overrides: Partial<TrainingPlan> = {}): TrainingPlan {
  return {
    role: null,
    drift: null,
    items: [item(), item({ category: 'leadership', questions: 2, reason: 'staleness' })],
    estimatedMinutes: 14,
    overallReadiness: 0.72,
    overallLevel: 'strong',
    projectedReadiness: 0.81,
    projectedLevel: 'strong',
    ...overrides,
  };
}

/** Every sentence this phase can put in front of a candidate. */
function everyString(): string[] {
  return [
    ...CATEGORIES.map((category) => voiceCategoryLabel(category)),
    ...LEVELS.map((level) => readinessLevelLabel(level)),
    ...LEVELS.map((level) => readinessLevelMeaning(level)),
    ...SHORTFALLS.map((shortfall) => shortfallMessage(shortfall)),
    ...SHORTFALLS.map(
      (shortfall) => describeShortfall(readiness({ shortfall, suggestedQuestions: 5 })) ?? '',
    ),
    ...REASONS.map((reason) => selectionReasonLabel(reason)),
    ...[1, 2, 3, 4, 5].map((level) => difficultyLabel(level)),
    describeCategorySamples(readiness()),
    describeCategorySamples(readiness({ samples: 0 })),
    describeCategorySamples(readiness({ usableSamples: 2, questionsAsked: 2 })),
    describeCategorySamples(readiness({ questionsAsked: 1 })),
    describeLastTrained(readiness(), 0),
    describeLastTrained(readiness({ lastTrainedAtMs: 0 }), 40 * 86_400_000),
    ...describePlanProjection(plan()),
    ...describePlanProjection(plan({ projectedReadiness: 0.72 })),
    describePlanLength(plan()),
    describePlanRole(plan()),
    describePlanRole(plan({ role: 'Staff engineer' })),
    describePlanItem(item()),
    describeCapturedSoFar(1) ?? '',
    describeCapturedSoFar(4) ?? '',
    readinessSummary([]),
    readinessSummary([readiness()]),
    readinessSummary([readiness({ shortfall: 'too_few_samples' })]),
    READINESS_NOTE,
    STALE_NOTE,
    PROJECTION_NOTE,
    EMPTY_PLAN_NOTE,
    WARM_UP_NOTE,
    QUESTION_FAILED_NOTE,
  ];
}

describe('the subjects training is measured in', () => {
  it('names every one of them, and lists them in the order the spec does', () => {
    expect(VOICE_CATEGORIES).toEqual(CATEGORIES);

    expect(CATEGORIES.map((category) => voiceCategoryLabel(category))).toEqual([
      'Technical explanation',
      'System design',
      'Trade-offs',
      'Experience and projects',
      'Behavioural',
      'Leadership',
      'Coding',
      'Career and motivation',
      'General',
    ]);
  });
});

describe('the ladder of spec §12', () => {
  it('has the six rungs the spec names, lowest first', () => {
    expect(READINESS_LEVELS).toEqual(LEVELS);

    expect(LEVELS.map((level) => readinessLevelLabel(level))).toEqual([
      'Not trained',
      'Starting',
      'Basic',
      'Usable',
      'Strong',
      'Well calibrated',
    ]);
  });

  it('says what each rung means to somebody with an interview coming', () => {
    expect(readinessLevelMeaning('not_trained')).toBe(
      'Nothing has been learned about how you answer questions like this. Anything answered here would come out in the ordinary spoken style rather than in yours.',
    );
    expect(readinessLevelMeaning('starting')).toBe(
      'There is a first impression of how you answer questions like this, built on very little. Treat anything written from it as a rough draft.',
    );
    expect(readinessLevelMeaning('basic')).toBe(
      'Enough has been learned to sound broadly like you here. It will still miss the things you only do some of the time.',
    );
    expect(readinessLevelMeaning('usable')).toBe(
      'There is enough here to answer in your own voice in this subject and have it hold together.',
    );
    expect(readinessLevelMeaning('strong')).toBe(
      'How you answer questions like this is understood in detail — the shape of it, how long you take, and the ground you cover.',
    );
    expect(readinessLevelMeaning('well_calibrated')).toBe(
      'Answers here come out very close to how you actually speak, and more of them would change little. This subject can be left alone.',
    );
  });

  it('describes what the application has learned rather than what the person can do', () => {
    // The distinction the whole ladder rests on. "Nothing has been learned" is
    // a fact about this application; "you are not ready" would be a verdict on
    // somebody a week before an interview.
    for (const level of LEVELS) {
      const meaning = readinessLevelMeaning(level);
      expect(meaning).not.toMatch(/you are (not )?(ready|good|able)/i);
      expect(meaning).not.toMatch(GRADING);
    }
  });

  it('rounds a readiness the way every other percentage here is rounded', () => {
    expect(readinessPercent(0.749)).toBe(75);
    expect(readinessPercent(0)).toBe(0);
    expect(readinessPercent(1)).toBe(100);
    // A reading outside the range is a bug upstream, not something to render.
    expect(readinessPercent(1.4)).toBe(100);
    expect(readinessPercent(-0.2)).toBe(0);
  });
});

describe('what is missing in a subject', () => {
  it('says what is true now, and then what to do about it', () => {
    // The shape of spec §12's worked example: "You have enough general voice
    // data, but only two system-design answers. Train 4-6 more varied
    // system-design questions." A statement, then an instruction.
    for (const shortfall of SHORTFALLS) {
      const message = shortfallMessage(shortfall);
      const sentences = message.split(/(?<=\.)\s+/);

      expect(sentences.length).toBeGreaterThanOrEqual(2);
      // What is true now: a statement about the subject, not an order.
      expect(sentences[0]).toMatch(/^(Nothing|There|The|It) /);
      // What to do: an instruction, addressed to the person.
      expect(sentences[1]).toMatch(/^Answer /);
    }
  });

  it('treats a subject answered ten ways round the same question as a variety problem', () => {
    // The interesting one. More of the same moves nothing, so the sentence has
    // to send somebody somewhere else rather than ask for another five.
    expect(shortfallMessage('too_similar')).toBe(
      'The questions answered in this subject have all been much alike, so the same answer has been learned several times over. Answer some that come at it from a different angle — what is missing here is variety, not volume.',
    );
  });

  it('says the rest of them in the same shape', () => {
    expect(shortfallMessage('no_samples')).toBe(
      'Nothing in this subject has been answered yet, so there is nothing here to learn from. Answer a handful of questions in it to make a start.',
    );
    expect(shortfallMessage('too_few_samples')).toBe(
      'There are only a few answers in this subject, which is not enough to tell a habit from a one-off. Answer more of them, on questions that are not all alike.',
    );
    expect(shortfallMessage('answers_too_short')).toBe(
      'The answers in this subject have been short ones, so there is little here of how you build a case. Answer some more and take them further — the reasoning as well as the conclusion.',
    );
    expect(shortfallMessage('low_confidence')).toBe(
      'It is not certain that these answers were yours rather than the interviewer’s. Answer some more with your microphone as the only thing recording, and correct the speaker on any row that has it wrong.',
    );
    expect(shortfallMessage('stale')).toBe(
      'Nothing has been added to this subject for a while, and how somebody speaks moves over months. Answer a few recent questions in it to bring it up to date.',
    );
    expect(shortfallMessage('inconsistent')).toBe(
      'The answers in this subject do not yet sound much like one another, so there is no settled way of speaking to learn. Answer some more in the voice you would actually use in an interview.',
    );
  });

  it('says how many more, when the backend has a figure for it', () => {
    expect(describeShortfall(readiness({ shortfall: 'too_few_samples', suggestedQuestions: 5 }))).toBe(
      'There are only a few answers in this subject, which is not enough to tell a habit from a one-off. Answer more of them, on questions that are not all alike. About 5 more answers here should be enough to move it on.',
    );

    expect(describeShortfall(readiness({ shortfall: 'stale', suggestedQuestions: 1 }))?.endsWith(
      'One more answer here should be enough to move it on.',
    )).toBe(true);
  });

  it('does not invent a number the backend did not send', () => {
    expect(describeShortfall(readiness({ shortfall: 'no_samples', suggestedQuestions: 0 }))).toBe(
      shortfallMessage('no_samples'),
    );
  });

  it('says nothing at all about a subject with nothing missing', () => {
    expect(describeShortfall(readiness())).toBeNull();
  });
});

describe('what a subject is built on', () => {
  it('counts the answers behind it', () => {
    expect(describeCategorySamples(readiness())).toBe('Built on 6 answers you gave.');
    expect(describeCategorySamples(readiness({ samples: 1, usableSamples: 1, questionsAsked: 1 }))).toBe(
      'Built on 1 answer you gave.',
    );
  });

  it('says so when some of them could not be used', () => {
    // A count that quietly drops the short ones is how somebody concludes the
    // counter is broken rather than that two answers were three words long.
    expect(describeCategorySamples(readiness({ usableSamples: 4 }))).toBe(
      'Built on 4 of the 6 answers you gave — the rest were short or unclear enough that there was nothing to take from them.',
    );
  });

  it('says how many different questions those answers came from', () => {
    // This line used to claim that questions had been "asked here and not
    // answered", which no reading of the data could produce: nothing is
    // recorded for a question nobody answered, so the count of questions can
    // never exceed the count of answers. What the two numbers really say is
    // how varied the questions were, which is the thing worth knowing.
    expect(describeCategorySamples(readiness({ questionsAsked: 2 }))).toBe(
      'Built on 6 answers you gave. They were answers to 2 different questions.',
    );
    expect(describeCategorySamples(readiness({ questionsAsked: 1 }))).toBe(
      'Built on 6 answers you gave. They were all answers to the same question.',
    );
  });

  it('says nothing about variety when every answer was to its own question', () => {
    expect(describeCategorySamples(readiness({ questionsAsked: 6 }))).toBe(
      'Built on 6 answers you gave.',
    );
    // A count the backend cannot produce leaves the sentence where it was
    // rather than printing arithmetic nobody can act on.
    expect(describeCategorySamples(readiness({ questionsAsked: 9 }))).toBe(
      'Built on 6 answers you gave.',
    );
  });

  it('says nothing has happened yet rather than reporting zero of zero', () => {
    expect(describeCategorySamples(readiness({ samples: 0, usableSamples: 0, questionsAsked: 0 }))).toBe(
      'Nothing in this subject has been answered yet.',
    );
  });
});

describe('when a subject was last trained', () => {
  const day = 86_400_000;

  it('says how long ago in words rather than printing a date', () => {
    expect(describeLastTrained(readiness({ lastTrainedAtMs: 100 }), 100)).toBe(
      'Last trained today.',
    );
    expect(describeLastTrained(readiness({ lastTrainedAtMs: 0 }), day)).toBe(
      'Last trained yesterday.',
    );
    expect(describeLastTrained(readiness({ lastTrainedAtMs: 0 }), 9 * day)).toBe(
      'Last trained 9 days ago.',
    );
    expect(describeLastTrained(readiness({ lastTrainedAtMs: 0 }), 45 * day)).toBe(
      'Last trained about 2 months ago.',
    );
    expect(describeLastTrained(readiness({ lastTrainedAtMs: 0 }), 32 * day)).toBe(
      'Last trained about 1 month ago.',
    );
  });

  it('says a subject with nothing behind it has not been trained', () => {
    expect(describeLastTrained(readiness(), Date.now())).toBe('Not trained yet.');
  });
});

describe('the order the subjects are read in', () => {
  it('puts what needs doing at the top', () => {
    const ordered = byLeastLearned([
      readiness({ category: 'coding', readiness: 0.8 }),
      readiness({ category: 'leadership', readiness: 0.2 }),
      readiness({ category: 'career', readiness: 0.5 }),
    ]);

    expect(ordered.map((entry) => entry.category)).toEqual(['leadership', 'career', 'coding']);
  });

  it('falls back to the spec’s own order when nothing has been trained at all', () => {
    const ordered = byLeastLearned([
      readiness({ category: 'general', readiness: 0 }),
      readiness({ category: 'system_design', readiness: 0 }),
      readiness({ category: 'technical_explanation', readiness: 0 }),
    ]);

    expect(ordered.map((entry) => entry.category)).toEqual([
      'technical_explanation',
      'system_design',
      'general',
    ]);
  });

  it('leaves what it was given alone', () => {
    const entries = [readiness({ readiness: 0.9 }), readiness({ readiness: 0.1 })];
    byLeastLearned(entries);
    expect(entries[0]?.readiness).toBe(0.9);
  });
});

describe('the line at the top of the readout', () => {
  it('says nothing has been read yet rather than that nothing needs training', () => {
    // An empty list is not good news. Nothing has been read, and reporting it
    // as "everything is fine" is the failure that looks like the feature
    // working.
    expect(readinessSummary([])).toBe('Reading how much has been learned in each subject…');
  });

  it('says so when there is nothing to do', () => {
    expect(readinessSummary([readiness(), readiness({ category: 'coding' })])).toBe(
      'Every subject has enough behind it. There is nothing that needs training right now.',
    );
  });

  it('counts the subjects worth an evening', () => {
    expect(
      readinessSummary([
        readiness({ shortfall: 'too_few_samples' }),
        readiness({ category: 'coding', stale: true }),
        readiness({ category: 'career' }),
      ]),
    ).toBe('2 of 3 subjects could do with more training.');
  });

  it('counts a stale subject as one that needs training, shortfall or not', () => {
    expect(needsTraining([readiness({ stale: true })]).length).toBe(1);
    expect(needsTraining([readiness({ shortfall: 'inconsistent' })]).length).toBe(1);
    expect(needsTraining([readiness()]).length).toBe(0);
  });
});

describe('today’s recommended session', () => {
  it('says what it asks for and roughly how long it takes', () => {
    expect(plannedQuestions(plan())).toBe(5);
    expect(describePlanLength(plan())).toBe(
      '5 questions across 2 subjects, about 14 minutes.',
    );
  });

  it('does not put a figure on a session it has no estimate for', () => {
    expect(describePlanLength(plan({ estimatedMinutes: 0 }))).toBe(
      '5 questions across 2 subjects, a few minutes.',
    );
  });

  it('counts one question in one subject as one of each', () => {
    expect(
      describePlanLength(plan({ items: [item({ questions: 1 })], estimatedMinutes: 1 })),
    ).toBe('1 question across 1 subject, about 1 minute.');
  });

  it('names what each line asks for, and why it is on the list', () => {
    expect(describePlanItem(item())).toBe('3 questions in Behavioural');
    expect(describePlanItem(item({ category: 'coding', questions: 1 }))).toBe(
      '1 question in Coding',
    );
    expect(selectionReasonLabel(item().reason)).toBe(
      'this is the subject with the least learned about you so far',
    );
  });

  it('says which job the questions were written against', () => {
    expect(describePlanRole(plan())).toBe(
      'No job named, so these will be ordinary interview questions rather than ones aimed at a particular role.',
    );
    expect(describePlanRole(plan({ role: 'Staff engineer' }))).toBe(
      'Written for the job you named: Staff engineer.',
    );
  });

  it('states the projection as what a measurement would say, not as a promise', () => {
    expect(describePlanProjection(plan())).toEqual([
      'Across every subject, 72% of the way you answer has been learned, which reads as Strong.',
      'Finish this session and the same measurement would read about 81%, which is Strong.',
    ]);

    expect(PROJECTION_NOTE).toBe(
      'The second figure is not a promise. It is what the same measurement would come to if the answers you give land the way the ones you have already given did.',
    );
  });

  it('says why the figure may not move, rather than showing it going nowhere', () => {
    // A plan aimed at the emptiest subjects can leave the overall figure almost
    // where it was. Left unexplained that reads as the session having been a
    // waste of an evening.
    expect(describePlanProjection(plan({ projectedReadiness: 0.72 }))[1]).toBe(
      'This session goes at the subjects with the least behind them, so the overall figure may barely move. That is the measurement working as it should rather than the session having gone wrong.',
    );
  });

  it('treats an empty plan as good news', () => {
    expect(EMPTY_PLAN_NOTE).toBe(
      'There is nothing to recommend today — every subject has enough behind it. Come back after your next interview, or train a subject you know is coming up.',
    );
  });
});

describe('the question on screen', () => {
  it('says why it was chosen, for every reason it can have been', () => {
    expect(REASONS.map((reason) => selectionReasonLabel(reason))).toEqual([
      'this is the subject with the least learned about you so far',
      'you asked to train this subject',
      'the last few here were much alike, and this one comes at it differently',
      'nothing has been answered in this subject for a while',
      'this is the sort of question the job you named gets asked',
      'it follows on from the answer you have just given',
      'an easy one to open with, so you and your microphone are settled before anything counts',
    ]);
  });

  it('names the kind of question rather than a level out of five', () => {
    // "Level 4" in front of somebody about to answer reads as a grade for the
    // answer they have not given yet.
    expect([1, 2, 3, 4, 5].map((level) => difficultyLabel(level))).toEqual([
      'A straight explanation',
      'Set in context',
      'A trade-off to weigh',
      'Somebody pushing back',
      'Open-ended, the way a real interview asks it',
    ]);
  });

  it('never renders a blank for a difficulty this build does not know', () => {
    expect(difficultyLabel(0)).toBe('A straight explanation');
    expect(difficultyLabel(9)).toBe('Open-ended, the way a real interview asks it');
    expect(difficultyLabel(Number.NaN)).toBe('A trade-off to weigh');
  });

  it('says a warm-up is a warm-up, and that it is not kept as knowledge', () => {
    expect(WARM_UP_NOTE).toBe(
      'This one is a warm-up. It is here to get you talking and to check you are being heard — it is never kept as something you know.',
    );
  });

  it('offers to try again when no question could be written', () => {
    // The questions come from a model and there is no list to fall back on, so
    // the failure is shown rather than covered with something canned.
    expect(QUESTION_FAILED_NOTE).toBe(
      'No question could be written this time. Nothing you have already answered is affected. Press Try again, and if it keeps happening check your connection.',
    );
  });

  it('will not ask for one outside a running guided session', () => {
    expect(canAskQuestion(true, false)).toBe(true);
    expect(canAskQuestion(false, false)).toBe(false);
    expect(canAskQuestion(true, true)).toBe(false);
  });

  it('confirms an answer was recorded, and leaves reading it for later', () => {
    expect(describeCapturedSoFar(1)).toBe(
      'One answer recorded so far. You will get to look at it before any of it is kept.',
    );
    expect(describeCapturedSoFar(4)).toBe(
      '4 answers recorded so far. You will get to look at them before any of it is kept.',
    );
  });

  it('says nothing before anything has been recorded', () => {
    expect(describeCapturedSoFar(0)).toBeNull();
  });
});

describe('the words themselves', () => {
  it('describes none of it in the machine’s own words', () => {
    // Spec §15. The copy says what the person did and what to go and do next;
    // what this application does with any of it afterwards is not the
    // candidate's problem and is not their language.
    for (const line of everyString()) {
      for (const word of MACHINE_WORDS) {
        expect(line.toLowerCase()).not.toContain(word);
      }
    }
  });

  it('grades nobody, anywhere in it', () => {
    // A readiness percentage says how much this application has learned. The
    // sentences around it have to make that unmistakable, and one word of
    // appraisal in any of them turns the whole surface into a test.
    for (const line of everyString()) {
      expect(line).not.toMatch(GRADING);
    }
  });

  it('says once, on the panel that shows the percentages, that they are not marks', () => {
    expect(READINESS_NOTE).toBe(
      'These say how much of the way you answer has been learned in each subject. They are not a mark, and there is nothing here to pass or fail.',
    );
    expect(STALE_NOTE).toBe(
      'Nothing has been added to this subject for a while. How somebody speaks moves over months, so what was learned here may not still be how you sound.',
    );
  });
});
