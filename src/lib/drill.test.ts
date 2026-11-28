/**
 * Drills, and the interview simulation.
 *
 * Nothing here renders a component — the copy and the decisions are pure
 * functions precisely so that what a candidate reads can be asserted rather
 * than reviewed by eye. Every union is enumerated locally, so a variant added
 * to the backend arrives here as a failing test rather than as a blank cell in
 * front of somebody a week before an interview.
 *
 * The two sweeps phases 2 to 5 established run over everything this phase
 * writes, and they matter more here than anywhere. A drill asks somebody to do
 * the same thing three times and a challenge drill argues back at them, so if
 * any surface in this application is going to slip into grading a person, it is
 * this one. Spec §9.4 is explicit that the purpose is not psychological
 * scoring, and there is a test below that says so in code.
 */

import { describe, expect, it } from 'vitest';

import {
  applyDrillResult,
  applyDrillStep,
  applyDrillSummary,
  canAdvanceDrill,
  canStartDrill,
  drillQuestion,
} from './useDrill';
import { followedQuestion, rememberQuestion } from './useGuided';
import {
  CHALLENGE_NOTE,
  CONCISION_CLOSING,
  CONCISION_NOTE,
  DEPTH_NOTE,
  DRILL_AUDIENCES,
  DRILL_KINDS,
  DRILL_PRESSURES,
  FOLLOWS_SOMETHING_EARLIER,
  MEASUREMENT_NOTE,
  SIMULATION_DIFFERENCES,
  SIMULATION_NOTE,
  SIMULATION_REVIEW_NOTE,
  describeConcisionComparison,
  describeDrillAnswer,
  describeDrillMeasurements,
  describeDrillResult,
  describeFollowUp,
  describeTechnicalDensity,
  describeWithinLimit,
  drillAudienceHint,
  drillAudienceLabel,
  drillConstraint,
  drillConstraintDetail,
  drillKindHint,
  drillKindLabel,
  drillPressureInstruction,
  drillPressureLabel,
  drillProgress,
  drillShape,
  trainingModeHint,
  trainingModeLabel,
} from './types';
import type {
  DrillAudience,
  DrillKind,
  DrillPressure,
  DrillResult,
  DrillStep,
  DrillSummary,
  TrainingQuestion,
} from './types';

/** Every drill the backend can send. Kept here so adding one fails the test. */
const KINDS: readonly DrillKind[] = ['concision', 'depth', 'challenge'];

/** The three listeners of spec §9.6, least technical first. */
const AUDIENCES: readonly DrillAudience[] = ['recruiter', 'senior_engineer', 'architect'];

/** The six pressures of spec §9.4, in the order the specification lists them. */
const PRESSURES: readonly DrillPressure[] = [
  'interruption',
  'skepticism',
  'conflicting_requirement',
  'more_detail',
  'shorter',
  'concrete_example',
];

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

function result(overrides: Partial<DrillResult> = {}): DrillResult {
  return {
    step: 0,
    durationMs: 41_000,
    words: 96,
    withinLimit: true,
    wordsPerMinute: 140,
    technicalDensity: 0.18,
    ...overrides,
  };
}

function step(overrides: Partial<DrillStep> = {}): DrillStep {
  return {
    index: 0,
    total: 3,
    kind: 'concision',
    question: 'How did you keep the index consistent while it was being rebuilt?',
    seconds: 20,
    audience: null,
    pressure: null,
    previous: null,
    ...overrides,
  };
}

function question(overrides: Partial<TrainingQuestion> = {}): TrainingQuestion {
  return {
    id: 'q1',
    question: 'What was the hardest trade-off on that project?',
    category: 'tradeoff',
    difficulty: 3,
    reason: 'weakest_category',
    followUpTo: null,
    revisitOf: null,
    askedAtMs: 1_700_000_000_000,
    ...overrides,
  };
}

/** Every sentence a drill or a simulation can put in front of a candidate. */
function everyString(): string[] {
  return [
    ...KINDS.map((kind) => drillKindLabel(kind)),
    ...KINDS.map((kind) => drillKindHint(kind)),
    ...AUDIENCES.map((audience) => drillAudienceLabel(audience)),
    ...AUDIENCES.map((audience) => drillAudienceHint(audience)),
    ...PRESSURES.map((pressure) => drillPressureLabel(pressure)),
    ...PRESSURES.map((pressure) => drillPressureInstruction(pressure)),
    ...KINDS.map((kind) => drillConstraint(step({ kind }))),
    ...KINDS.map((kind) => drillConstraintDetail(step({ kind }))),
    ...[20, 45, 90, 30].map((seconds) => drillShape(seconds)),
    ...KINDS.flatMap((kind) => describeDrillResult(result(), kind)),
    ...describeDrillResult(result({ withinLimit: false }), 'concision'),
    ...describeConcisionComparison([result(), result({ step: 1, words: 240 })]),
    ...describeConcisionComparison([result()]),
    describeDrillAnswer(result()),
    describeTechnicalDensity(0),
    describeTechnicalDensity(0.4),
    describeWithinLimit(result()) ?? '',
    describeWithinLimit(result({ withinLimit: false })) ?? '',
    describeDrillMeasurements(2, 3) ?? '',
    drillProgress(step()),
    ...SIMULATION_DIFFERENCES,
    SIMULATION_NOTE,
    SIMULATION_REVIEW_NOTE,
    describeFollowUp(null),
    describeFollowUp('What was the hardest trade-off on that project?'),
    CHALLENGE_NOTE,
    CONCISION_NOTE,
    CONCISION_CLOSING,
    DEPTH_NOTE,
    trainingModeLabel('drill'),
    trainingModeHint('drill'),
    trainingModeLabel('simulation'),
    trainingModeHint('simulation'),
  ];
}

describe('the three drills', () => {
  it('offers all of them, and names each for the exercise rather than the outcome', () => {
    expect(DRILL_KINDS).toEqual(KINDS);

    expect(KINDS.map((kind) => drillKindLabel(kind))).toEqual([
      'The same answer, three lengths',
      'The same answer, three listeners',
      'The same answer, with somebody pushing back',
    ]);
  });

  it('says what each one is for, in the words of spec §9.4 to §9.6', () => {
    expect(drillKindHint('concision')).toBe(
      'One question, answered three times: in about twenty seconds, then forty-five, then ninety. It is not a race. The point is that the short version and the long version are both yours, so an answer written for you at either length still sounds like you.',
    );
    expect(drillKindHint('depth')).toBe(
      'One question, explained three times over — to a recruiter, then to a senior engineer, then to an architect. What moves between them is how much you assume the other person already knows. Your voice is meant to stay exactly where it is; the technical detail is the only thing being turned up.',
    );
    expect(drillKindHint('challenge')).toBe(
      'One question, with an interviewer who does not simply take the answer: interrupting, doubting it, changing the requirement half way through, asking for it shorter. It is here to learn how you speak when an interview stops going to plan.',
    );
  });
});

describe('the three listeners of spec §9.6', () => {
  it('asks them in the specification’s own words, least technical first', () => {
    expect(DRILL_AUDIENCES).toEqual(AUDIENCES);

    expect(AUDIENCES.map((audience) => drillAudienceLabel(audience))).toEqual([
      'Explain it to a recruiter.',
      'Explain it to a senior engineer.',
      'Explain it to an architect.',
    ]);
  });

  it('says what actually changes between them, or the drill is one instruction three times', () => {
    expect(drillAudienceHint('recruiter')).toBe(
      'Somebody who knows the role and not the technology. Say what it was for and what changed because of it, and leave the mechanism out — no tool names, and no numbers that would need explaining before they meant anything.',
    );
    expect(drillAudienceHint('senior_engineer')).toBe(
      'Somebody who could have built it themselves. You can name the technology and skip the background. What they are listening for is how it actually worked, and why you did it that way rather than the obvious way.',
    );
    expect(drillAudienceHint('architect')).toBe(
      'Somebody who will go straight to what it cost. The mechanism can be assumed. What earns its place here is the trade-off, what you ruled out and why, and where it would come apart under twice the load.',
    );
  });

  it('says the voice is not the thing that is meant to move', () => {
    expect(DEPTH_NOTE).toBe(
      'The same answer each time, pitched at somebody different. Your voice is not supposed to change between them — only how much you take as read.',
    );
  });
});

describe('the six pressures of spec §9.4', () => {
  it('has all six, in the order the specification lists them', () => {
    expect(DRILL_PRESSURES).toEqual(PRESSURES);

    expect(PRESSURES.map((pressure) => drillPressureLabel(pressure))).toEqual([
      'You get cut off part way',
      'The answer is not taken at face value',
      'The requirement changes under you',
      'You are asked to go further',
      'You are asked to keep it short',
      'You are asked for a real example',
    ]);
  });

  it('reads as an interviewer pushing back, and never as this application judging anybody', () => {
    // The delicate one. Every instruction describes what the interviewer is
    // doing and what there is to do about it. None of them says a word about
    // how it is going, because that would be an opinion about a person.
    for (const pressure of PRESSURES) {
      const instruction = drillPressureInstruction(pressure);
      expect(instruction).not.toMatch(GRADING);
      expect(instruction).not.toMatch(/you (should|must|failed|struggled)/i);
      expect(instruction).not.toMatch(/how well|handled it|hold up under/i);
    }
  });

  it('says each of them the way an interviewer would', () => {
    expect(drillPressureInstruction('interruption')).toBe(
      'You are going to be cut off part way through this one. Pick it up wherever you were and carry on — an interviewer who interrupts has usually heard something they want more of.',
    );
    expect(drillPressureInstruction('skepticism')).toBe(
      'This one is not taken at face value. Expect “are you sure that would hold?”. Say what you know and how you know it, and say so plainly where you do not.',
    );
    expect(drillPressureInstruction('conflicting_requirement')).toBe(
      'Half way through, the requirement changes into one that argues with what you have just said. Answer the new one without having to pretend the first answer was never given.',
    );
    expect(drillPressureInstruction('more_detail')).toBe(
      'The answer lands and the follow-up asks for more of it. Go one level down: the mechanism, the numbers, the part you would normally leave out for time.',
    );
    expect(drillPressureInstruction('shorter')).toBe(
      'You are asked for the short version. Say the same thing in a couple of sentences and stop — what you leave out when you have to is the interesting part.',
    );
    expect(drillPressureInstruction('concrete_example')).toBe(
      'You are asked for something that actually happened. One project, what you did in it, and how it turned out.',
    );
  });

  it('says out loud what spec §9.4 says about what challenge mode is not', () => {
    expect(CHALLENGE_NOTE).toBe(
      'None of this is a judgement about how you hold up. Interviews stop going to plan, and this is here so that how you speak when one does is learned too. Nothing about you is being rated — only how you put things is being recorded.',
    );
  });
});

describe('the lengths of a concision drill', () => {
  it('offers the three of spec §9.5 as a shape rather than as a deadline', () => {
    expect(drillShape(20)).toBe(
      'About twenty seconds — the version you give when the answer is on the way to the next question.',
    );
    expect(drillShape(45)).toBe(
      'About forty-five seconds — the answer with the reasoning in it, not only the conclusion.',
    );
    expect(drillShape(90)).toBe(
      'About a minute and a half — the whole thing, the way you would tell it to somebody who asked you to take your time.',
    );
  });

  it('says something sensible for a length this build has no sentence for', () => {
    expect(drillShape(30)).toBe('About 30 seconds.');
  });

  it('says once, above the run, that there is nothing here to fail', () => {
    expect(CONCISION_NOTE).toBe(
      'These are shapes to aim at, not deadlines. Going past one says how much room the answer wants, which is worth knowing on its own. There is nothing here to fail by running over.',
    );
  });

  it('treats running over as a measurement of the answer, not a mark against the person', () => {
    expect(describeWithinLimit(result({ withinLimit: false }))).toBe(
      'That one ran past the shape you were aiming at. That is how much room the answer wanted, and nothing more than that.',
    );
    expect(describeWithinLimit(result())).toBe(
      'That one came in inside the shape you were aiming at.',
    );
  });

  it('says nothing at all where there was no shape to aim at', () => {
    expect(describeWithinLimit(result({ withinLimit: null }))).toBeNull();
  });
});

describe('what an answer measured', () => {
  it('describes it, and only mentions the shape where there was one', () => {
    expect(describeDrillResult(result(), 'concision')).toEqual([
      'That one took 41 seconds and came to 96 words.',
      'You spoke at about 140 words a minute.',
      'About 18 words in every hundred were technical ones.',
      'That one came in inside the shape you were aiming at.',
    ]);

    // A depth drill has no shape, so the line about one never appears — even
    // if the backend sent a reading for it.
    expect(describeDrillResult(result(), 'depth')).toHaveLength(3);
  });

  it('counts one word as a word', () => {
    expect(describeDrillResult(result({ words: 1, durationMs: 1_000 }), 'depth')[0]).toBe(
      'That one took 1 second and came to 1 word.',
    );
  });

  it('says plainly when there was no technical vocabulary in it', () => {
    expect(describeTechnicalDensity(0)).toBe('There was no technical vocabulary in that one.');
    expect(describeTechnicalDensity(0.4)).toBe('About 40 words in every hundred were technical ones.');
    // A reading outside the range is a bug upstream, not something to render.
    expect(describeTechnicalDensity(1.6)).toBe('About 100 words in every hundred were technical ones.');
  });

  it('puts one answer on one line for the list at the end', () => {
    expect(describeDrillAnswer(result())).toBe('41 seconds · 96 words · about 140 words a minute');
  });
});

describe('the three lengths against each other', () => {
  it('compares them without calling any of the three the good one', () => {
    const lines = describeConcisionComparison([
      result({ step: 0, words: 60, durationMs: 20_000, wordsPerMinute: 180 }),
      result({ step: 1, words: 120, durationMs: 45_000, wordsPerMinute: 160 }),
      result({ step: 2, words: 240, durationMs: 90_000, wordsPerMinute: 160, technicalDensity: 0.3 }),
    ]);

    expect(lines[0]).toBe('The shortest came to 60 words and the longest to 240 — about 4 times as much.');
    expect(lines[1]).toBe(
      'You spoke at about 180 words a minute in the shortest and about 160 in the longest.',
    );
    expect(lines[2]).toBe(
      'There was more technical vocabulary in the longer one — the extra room went on detail rather than on more of the same.',
    );
    expect(lines[3]).toBe(CONCISION_CLOSING);
  });

  it('says when the pace held rather than inventing a difference in it', () => {
    const lines = describeConcisionComparison([
      result({ step: 0, words: 60, wordsPerMinute: 142 }),
      result({ step: 1, words: 120, wordsPerMinute: 138 }),
    ]);
    expect(lines[1]).toBe('Your pace held steady across them, at about 140 words a minute.');
  });

  it('has nothing to compare with one answer, and says so', () => {
    expect(describeConcisionComparison([result()])).toEqual([
      'There is only one measured answer here so far, so there is nothing to set it against yet.',
    ]);
    expect(describeConcisionComparison([])).toHaveLength(1);
  });

  it('says nothing when every answer has a measurement', () => {
    // The ordinary case now that the summary carries the last answer's reading.
    // This sentence existing at the end of a completed drill would be a bug
    // report written in the product's own voice.
    expect(describeDrillMeasurements(3, 3)).toBeNull();
    expect(describeDrillMeasurements(0, 0)).toBeNull();
  });

  it('names a measurement that really is missing, and counts it properly', () => {
    // Kept for the case where a reading genuinely did not arrive — an
    // abandoned run, or a step answered in silence.
    expect(describeDrillMeasurements(2, 3)).toBe(
      'One answer of the 3 has no measurement beside it. Every answer is in the list below to be looked at; it is only the timing that did not arrive.',
    );
    expect(describeDrillMeasurements(1, 3)).toBe(
      '2 answers of the 3 have no measurement beside them. Every answer is in the list below to be looked at; it is only the timing that did not arrive.',
    );
  });
});

describe('what a finished drill measured', () => {
  function summary(overrides: Partial<DrillSummary> = {}): DrillSummary {
    return {
      sessionId: 'drill-1',
      kind: 'concision',
      question: 'How did you cut the tail latency?',
      steps: [
        { index: 0, question: 'How did you cut the tail latency?', seconds: 20, audience: null, pressure: null },
        { index: 1, question: 'How did you cut the tail latency?', seconds: 45, audience: null, pressure: null },
        { index: 2, question: 'How did you cut the tail latency?', seconds: 90, audience: null, pressure: null },
      ],
      results: [result({ step: 0 }), result({ step: 1 }), result({ step: 2 })],
      ...overrides,
    };
  }

  it('carries the last answer, which no step ever did', () => {
    // The whole reason the summary exists. Two readings arrived on steps; the
    // third has nowhere to travel on, and a concision drill is about all three.
    const seen = [result({ step: 0 }), result({ step: 1 })];
    const complete = applyDrillSummary(seen, summary());

    expect(complete.map((entry) => entry.step)).toEqual([0, 1, 2]);
    expect(describeDrillMeasurements(complete.length, 3)).toBeNull();
  });

  it('keeps a reading that has not reached the file yet', () => {
    // Between an answer closing and the next command returning, a reading
    // exists on a step and not in the summary. Replacing rather than folding
    // would make it disappear and come back.
    const seen = [result({ step: 2, words: 200 })];
    const partial = applyDrillSummary(seen, summary({ results: [result({ step: 0 })] }));

    expect(partial.map((entry) => entry.step)).toEqual([0, 2]);
    expect(partial[1]?.words).toBe(200);
  });

  it('prefers the file over what went past, for an answer in both', () => {
    const seen = [result({ step: 0, words: 1 })];
    const folded = applyDrillSummary(seen, summary({ results: [result({ step: 0, words: 96 })] }));

    expect(folded).toHaveLength(1);
    expect(folded[0]?.words).toBe(96);
  });

  it('changes nothing when there has never been a drill', () => {
    const seen = [result({ step: 0 })];
    expect(applyDrillSummary(seen, null)).toEqual(seen);
  });

  it('compares every answer of the run once the summary has landed', () => {
    const complete = applyDrillSummary([], summary());
    expect(describeConcisionComparison(complete).length).toBeGreaterThan(1);
  });
});

describe('the step on screen', () => {
  it('says where in the run it is, counting from one', () => {
    expect(drillProgress(step())).toBe('Answer 1 of 3');
    expect(drillProgress(step({ index: 2 }))).toBe('Answer 3 of 3');
    // A step past the end of its own run is a bug upstream; it still reads.
    expect(drillProgress(step({ index: 4, total: 3 }))).toBe('Answer 5 of 5');
  });

  it('states the constraint of whichever drill this is', () => {
    expect(drillConstraint(step({ kind: 'concision', seconds: 45 }))).toBe(drillShape(45));
    expect(drillConstraint(step({ kind: 'depth', seconds: null, audience: 'architect' }))).toBe(
      'Explain it to an architect.',
    );
    expect(
      drillConstraint(step({ kind: 'challenge', seconds: null, pressure: 'skepticism' })),
    ).toBe(drillPressureInstruction('skepticism'));
  });

  it('never leaves the line blank when the backend sent no constraint at all', () => {
    expect(drillConstraint(step({ seconds: null }))).toBe(
      'Answer it in your own words, and take as long as it takes.',
    );
  });

  it('explains the constraint underneath it', () => {
    expect(drillConstraintDetail(step({ kind: 'depth', audience: 'recruiter' }))).toBe(
      drillAudienceHint('recruiter'),
    );
    expect(drillConstraintDetail(step({ kind: 'challenge', pressure: 'shorter' }))).toBe(
      CHALLENGE_NOTE,
    );
    expect(drillConstraintDetail(step())).toBe(CONCISION_NOTE);
  });
});

describe('keeping the readings of a run', () => {
  it('keeps one measurement per answer, in the order they were given', () => {
    const first = applyDrillResult([], result({ step: 1 }));
    const both = applyDrillResult(first, result({ step: 0 }));

    expect(both.map((entry) => entry.step)).toEqual([0, 1]);
  });

  it('replaces a reading that arrives twice rather than counting it twice', () => {
    // Which it does: a remount re-reads the step, and the step carries the
    // reading of the answer before it.
    const once = applyDrillResult([], result({ step: 0, words: 96 }));
    const twice = applyDrillResult(once, result({ step: 0, words: 96 }));

    expect(twice).toHaveLength(1);
  });

  it('takes the reading off a step, and nothing off one that has none', () => {
    expect(applyDrillStep([], step({ previous: result() }))).toHaveLength(1);
    expect(applyDrillStep([], step())).toHaveLength(0);
    expect(applyDrillStep([result()], null)).toHaveLength(1);
  });
});

describe('starting and moving through a drill', () => {
  it('will not start one over the top of a session that is already running', () => {
    expect(canStartDrill(false, false)).toBe(true);
    expect(canStartDrill(true, false)).toBe(false);
    expect(canStartDrill(false, true)).toBe(false);
  });

  it('will not move on outside a running drill with an answer on screen', () => {
    expect(canAdvanceDrill(true, false, step())).toBe(true);
    expect(canAdvanceDrill(false, false, step())).toBe(false);
    expect(canAdvanceDrill(true, true, step())).toBe(false);
    expect(canAdvanceDrill(true, false, null)).toBe(false);
  });

  it('treats an empty box as “you choose the question”', () => {
    expect(drillQuestion('')).toBeUndefined();
    expect(drillQuestion('   ')).toBeUndefined();
    expect(drillQuestion('  Why did you leave? ')).toBe('Why did you leave?');
  });
});

describe('the interview simulation', () => {
  it('says what it is before anybody starts one', () => {
    expect(SIMULATION_NOTE).toBe(
      'A simulation runs like an interview rather than like a lesson. It is the closest thing here to the real conversation, which is also what makes it the least comfortable one to start.',
    );
  });

  it('names the three things that are actually different about it', () => {
    // Spec §4.3: it does not pause, it follows up on what was said, and the
    // answers are reviewed at the end rather than as you go.
    expect(SIMULATION_DIFFERENCES).toEqual([
      'It does not pause between questions. The next one comes as soon as you have finished the last.',
      'It follows up on what you actually said, so the second question is usually about your first answer rather than about a new subject.',
      'You look at the answers at the end rather than one at a time. Nothing is kept until you do.',
    ]);
  });

  it('says where the answers went, while it is still running', () => {
    expect(SIMULATION_REVIEW_NOTE).toBe(
      'Every answer from this interview is waiting under Captured pairs below. None of it has been kept yet — that happens when you have looked at it.',
    );
  });

  it('says what a follow-up follows, and admits when it no longer knows', () => {
    expect(describeFollowUp('What was the hardest trade-off on that project?')).toBe(
      'This one follows on from your answer to: What was the hardest trade-off on that project?',
    );
    expect(describeFollowUp(null)).toBe(FOLLOWS_SOMETHING_EARLIER);
    expect(FOLLOWS_SOMETHING_EARLIER).toBe('This one follows on from something you said earlier.');
  });

  it('finds the question a follow-up follows, and gives up honestly when it cannot', () => {
    const asked = rememberQuestion([], question());

    expect(followedQuestion(asked, 'q1')).toBe('What was the hardest trade-off on that project?');
    // Asked before this panel was mounted. The short sentence is used rather
    // than a guess at which question it was.
    expect(followedQuestion(asked, 'q0')).toBeNull();
    expect(followedQuestion(asked, null)).toBeNull();
  });

  it('keeps the questions in the order they were asked, without duplicating one', () => {
    const first = rememberQuestion([], question());
    const second = rememberQuestion(first, question({ id: 'q2', question: 'And after that?' }));
    const again = rememberQuestion(second, question({ id: 'q1', question: 'Reworded.' }));

    expect(again.map((entry) => entry.id)).toEqual(['q1', 'q2']);
    expect(again[0]?.question).toBe('Reworded.');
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
    // The sweep that matters most on this surface. A drill is the one place
    // this application asks somebody to do better than they just did, and it
    // must never be the place it starts telling them how they did.
    for (const line of everyString()) {
      expect(line).not.toMatch(GRADING);
    }
  });

  it('never says an answer passed or failed anything', () => {
    for (const line of everyString()) {
      expect(line).not.toMatch(/you failed|failed to|not good enough|try harder/i);
    }
  });

  it('says once, wherever a measurement appears, that it is not a mark', () => {
    // Shared with calibration rather than written again: the same sentence
    // under every reading is the point of it.
    expect(MEASUREMENT_NOTE).toBe(
      'This describes how you speak. It is not a score, and there is nothing here to pass or fail.',
    );
  });
});
