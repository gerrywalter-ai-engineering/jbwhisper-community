/**
 * The end-of-session report and the training metrics — spec §7 step 9 and §18.
 *
 * Nothing here renders a component. The copy and the decisions are pure
 * functions precisely so that what somebody reads can be asserted rather than
 * reviewed by eye, and every union is enumerated as a total `Record` so that a
 * variant added to the backend arrives here as a compile error rather than as a
 * blank cell.
 *
 * Three properties this file exists to hold.
 *
 * **A measurement that was never taken is absent, never zero.** `docs/
 * BENCHMARKS.md` states the rule and the backend honours it by sending `null`.
 * Nought milliseconds reads as "instant", which is the opposite of "nothing
 * measured it", so an unexercised stage has to reach the screen as words.
 *
 * **A session that taught nothing says so.** The profile confidence is on
 * screen either way and reads the same whether the last twenty minutes were
 * worth anything or not; the line that matters is what *moved*, and when
 * nothing did, that is the line.
 *
 * **`null` is an answer, not a failure.** No session has finished yet is an
 * ordinary state on a fresh install, and it must read as a plain statement
 * rather than as an error or as an empty report full of zeroes.
 *
 * Two sweeps run over the copy, the ones phases 2 to 4 established. One says
 * none of the candidate-facing text is in the machine's own words. The other
 * says none of it — candidate-facing or diagnostic — grades the person.
 */

import { describe, expect, it } from 'vitest';

import { reportState, reportableSessions } from './useReport';
import {
  METRICS_NOTE,
  NOTHING_LEARNED_NOTE,
  NOT_MEASURED,
  NO_REPORT_NOTE,
  REPORT_LOADING_NOTE,
  REPORT_NEXT_HEADING,
  REPORT_NEXT_NOTE,
  REPORT_NOTE,
  REPORT_NOTHING_NEXT_NOTE,
  REPORT_OVERLAP_NOTE,
  REPORT_PROFILE_HEADING,
  REPORT_STRONGEST_HEADING,
  REPORT_WEAKEST_HEADING,
  describeAnswerShape,
  describeCalibrationOutcome,
  describeCoverage,
  describeMeasurement,
  describeProfileChange,
  describeRate,
  describeReportFigures,
  describeReportStanding,
  describeReportWhen,
  describeSessionChoice,
  describeSessionMetrics,
  describeSystemMetrics,
  describeVoiceMetrics,
  stageLabel,
  voiceToneDescription,
} from './types';
import type {
  BenchmarkStage,
  CalibrationSummary,
  CategoryReadiness,
  ProfileSnapshot,
  QuestionOutcome,
  ReportFigure,
  SessionMetrics,
  SpeechPace,
  SystemMetrics,
  TrainingReport,
  TrainingSessionRef,
  VoiceMetrics,
  VoiceTone,
} from './types';

/**
 * Every measured gap the backend can name.
 *
 * A total `Record` rather than an array, so a stage added to the union without
 * a line here fails to compile. That is the point: the four training stages
 * this phase adds arrived exactly this way, as four blank cells in a table
 * nothing had noticed was short.
 */
const EVERY_STAGE: Record<BenchmarkStage, true> = {
  audio_to_partial: true,
  transcript_to_question: true,
  question_to_retrieval: true,
  retrieval_to_evidence: true,
  question_to_answer_token: true,
  hotkey_to_screenshot: true,
  screenshot_to_vision_token: true,
  question_to_code_token: true,
  question_to_cached_screen: true,
  question_to_orchestration_decision: true,
  decision_to_specialist_reports: true,
  cancellation_to_silence: true,
  question_to_orchestrated_token: true,
  question_to_visible_answer: true,
  training_pairing: true,
  training_harvest: true,
  training_pair_analysis: true,
  voice_profile_rebuild: true,
};

const STAGES = Object.keys(EVERY_STAGE) as BenchmarkStage[];

/** Everything that can become of a question that was put to somebody. */
const EVERY_OUTCOME: Record<QuestionOutcome, true> = {
  asked: true,
  answered: true,
  rejected: true,
  skipped: true,
  unanswered: true,
};

const OUTCOMES = Object.keys(EVERY_OUTCOME) as QuestionOutcome[];

/** Every way the backend can classify how somebody comes across. */
const EVERY_TONE: Record<VoiceTone, true> = {
  direct_professional: true,
  conversational_professional: true,
  executive_concise: true,
  technical_detailed: true,
  custom: true,
};

const TONES = Object.keys(EVERY_TONE) as VoiceTone[];

/** The list phases 2 to 4 swept their copy with, unchanged. */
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

const NOW = 1_800_000_000_000;

function readiness(overrides: Partial<CategoryReadiness> = {}): CategoryReadiness {
  return {
    category: 'system_design',
    readiness: 0.42,
    level: 'basic',
    samples: 6,
    usableSamples: 5,
    questionsAsked: 4,
    coverage: 0.5,
    quality: 0.6,
    consistency: 0.7,
    confidence: 0.8,
    recency: 0.9,
    lastTrainedAtMs: NOW,
    stale: false,
    shortfall: null,
    suggestedQuestions: 0,
    ...overrides,
  };
}

function pace(overrides: Partial<SpeechPace> = {}): SpeechPace {
  return {
    wordsPerMinute: 140,
    pauseFrequencyPerMinute: 4,
    meanPauseMs: 700,
    typicalAnswerMs: 60_000,
    turnTakingDelayMs: 900,
    samples: 12,
    ...overrides,
  };
}

function snapshot(overrides: Partial<ProfileSnapshot> = {}): ProfileSnapshot {
  return {
    confidence: 0.5,
    level: 'basic',
    sampleCount: 10,
    tone: 'conversational_professional',
    preferredSentences: [3, 5],
    pace: null,
    ...overrides,
  };
}

/** The session spec §7 step 9 works through, with its own numbers. */
function report(overrides: Partial<TrainingReport> = {}): TrainingReport {
  return {
    sessionId: 'monday',
    mode: 'guided',
    startedAtMs: NOW,
    durationMs: 1_122_000,
    questions: 16,
    usable: 14,
    needsReview: 2,
    rejected: 0,
    voiceSamplesAdded: 13,
    evidenceEntriesAdded: 9,
    averageAnswerMs: 62_000,
    averageWords: 118,
    strongest: [readiness({ category: 'technical_explanation', readiness: 0.86, level: 'strong' })],
    weakest: [readiness({ category: 'leadership', readiness: 0.41, level: 'starting' })],
    profileBefore: snapshot(),
    profileAfter: snapshot({ sampleCount: 23 }),
    nextActions: [{ category: 'leadership', questions: 4, reason: 'weakest_category' }],
    ...overrides,
  };
}

function session(overrides: Partial<SessionMetrics> = {}): SessionMetrics {
  return {
    sessionId: 'monday',
    questionsAttempted: 16,
    usableAnswers: 14,
    rejectedAnswers: 1,
    reviewRate: 0.125,
    averageAnswerMs: 62_000,
    averageWords: 118,
    pairingConfidence: 0.91,
    ...overrides,
  };
}

function voice(overrides: Partial<VoiceMetrics> = {}): VoiceMetrics {
  return {
    totalSamples: 23,
    approvedSamples: 20,
    samplesPerCategory: [],
    profileConfidence: 0.78,
    profileLevel: 'usable',
    preferredAnswerLength: [3, 5],
    directness: 0.6,
    formality: 0.55,
    technicalDensity: 0.4,
    profileDrift: 'stable',
    ...overrides,
  };
}

function system(overrides: Partial<SystemMetrics> = {}): SystemMetrics {
  return {
    pairingLatencyMs: 900,
    harvestMs: 41_000,
    analysisMs: 2_300,
    rebuildMs: 12,
    storeFailures: 0,
    ambiguousSpeakerRate: 0.08,
    ...overrides,
  };
}

/** Nothing has run in this process, so nothing has been timed. */
function unmeasured(): SystemMetrics {
  return {
    pairingLatencyMs: null,
    harvestMs: null,
    analysisMs: null,
    rebuildMs: null,
    storeFailures: 0,
    ambiguousSpeakerRate: null,
  };
}

function sessionRef(overrides: Partial<TrainingSessionRef> = {}): TrainingSessionRef {
  return {
    id: 'monday',
    name: 'Monday evening',
    mode: 'guided',
    startedAtMs: NOW,
    endedAtMs: NOW + 1_122_000,
    captured: 16,
    saved: 14,
    hasReport: true,
    ...overrides,
  };
}

function calibration(overrides: Partial<CalibrationSummary> = {}): CalibrationSummary {
  return {
    sessionId: 'monday',
    kind: 'reading',
    results: [],
    pace: null,
    profileConfidence: 0.78,
    voiceSamplesAdded: 4,
    ...overrides,
  };
}

/** The figure under one label, for asserting a readout row by row. */
function value(figures: readonly ReportFigure[], label: string): string | undefined {
  return figures.find((figure) => figure.label === label)?.value;
}

/**
 * Every sentence this phase puts in front of the candidate.
 *
 * Swept for the machine's own words as well as for appraisal. The diagnostics
 * labels are deliberately not in here — "profile rebuild" is exactly the right
 * name for a row on the Diagnostics tab and exactly the wrong thing to say to
 * somebody the week before an interview, which is why the two pools differ.
 */
function candidateStrings(): string[] {
  return [
    ...describeReportFigures(report()).flatMap((figure) => [figure.label, figure.value]),
    ...describeProfileChange(snapshot(), snapshot({ sampleCount: 23 })),
    ...describeProfileChange(snapshot(), snapshot()),
    ...describeProfileChange(snapshot(), snapshot({ level: 'strong' })),
    ...describeProfileChange(snapshot({ level: 'strong' }), snapshot()),
    ...describeProfileChange(snapshot(), snapshot({ tone: 'executive_concise' })),
    ...describeProfileChange(snapshot(), snapshot({ preferredSentences: [1, 1] })),
    ...describeProfileChange(snapshot(), snapshot({ pace: pace() })),
    ...describeProfileChange(
      snapshot({ pace: pace() }),
      snapshot({ pace: pace({ wordsPerMinute: 165 }) }),
    ),
    ...TONES.map((tone) => voiceToneDescription(tone)),
    describeReportStanding(readiness()),
    describeAnswerShape(report()) ?? '',
    describeReportWhen(report(), NOW),
    describeSessionChoice(sessionRef(), NOW + 3 * 86_400_000),
    ...describeCalibrationOutcome(calibration(), 'usable'),
    REPORT_NOTE,
    REPORT_OVERLAP_NOTE,
    REPORT_STRONGEST_HEADING,
    REPORT_WEAKEST_HEADING,
    REPORT_PROFILE_HEADING,
    REPORT_NEXT_HEADING,
    REPORT_NEXT_NOTE,
    REPORT_NOTHING_NEXT_NOTE,
    REPORT_LOADING_NOTE,
    NO_REPORT_NOTE,
    NOTHING_LEARNED_NOTE,
  ];
}

/** Everything above, plus the diagnostics readout. Swept for appraisal only. */
function everyString(): string[] {
  return [
    ...candidateStrings(),
    ...describeSessionMetrics(session()).flatMap((figure) => [figure.label, figure.value]),
    ...describeSessionMetrics(
      session({
        reviewRate: null,
        averageAnswerMs: null,
        averageWords: null,
        pairingConfidence: null,
      }),
    ).flatMap((figure) => [figure.label, figure.value]),
    ...describeVoiceMetrics(voice()).flatMap((figure) => [figure.label, figure.value]),
    ...describeSystemMetrics(system()).flatMap((figure) => [figure.label, figure.value]),
    ...describeSystemMetrics(unmeasured()).flatMap((figure) => [figure.label, figure.value]),
    describeCoverage([]),
    describeCoverage([readiness(), readiness({ stale: true, shortfall: 'stale' })]),
    ...STAGES.map((stage) => stageLabel(stage)),
    METRICS_NOTE,
    NOT_MEASURED,
  ];
}

describe('the stages that are timed', () => {
  it('names all eighteen of them, the four training ones included', () => {
    // The Rust side asserts eighteen. A stage added there without a line in the
    // Record above fails to compile rather than rendering as a blank cell.
    expect(STAGES).toHaveLength(18);
    expect(STAGES).toContain('training_pairing');
    expect(STAGES).toContain('training_harvest');
    expect(STAGES).toContain('training_pair_analysis');
    expect(STAGES).toContain('voice_profile_rebuild');
  });

  it('gives every one of them a label of its own', () => {
    const labels = STAGES.map((stage) => stageLabel(stage));

    for (const label of labels) expect(label.trim()).not.toBe('');
    expect(new Set(labels).size).toBe(labels.length);
  });

  it('describes the four training ones as the gap they measure', () => {
    expect(stageLabel('training_pairing')).toBe('closed exchange → reviewable pair');
    expect(stageLabel('training_harvest')).toBe('finished transcript → exchanges read out');
    expect(stageLabel('training_pair_analysis')).toBe('captured pair → model has read it');
    expect(stageLabel('voice_profile_rebuild')).toBe('voice samples → profile derived');
  });
});

describe('what became of a question', () => {
  it('has a name for every one of the five endings', () => {
    // Including the two nothing else in the application records: a question
    // asked into silence, and one the candidate waved away. A report counts
    // those, and readiness — which only ever hears about answers — cannot.
    expect(OUTCOMES).toHaveLength(5);
    expect(OUTCOMES).toContain('unanswered');
    expect(OUTCOMES).toContain('skipped');
  });
});

describe('the report’s figures', () => {
  it('lists the six of spec §7 step 9, in the order it lists them', () => {
    const figures = describeReportFigures(report());

    expect(figures.map((figure) => figure.label)).toEqual([
      'Time spent',
      'Questions put to you',
      'Answers something was learned from',
      'Answers waiting for you to look at',
      'Examples of how you speak, added',
      'Notes filed as things you know',
    ]);
    expect(value(figures, 'Time spent')).toBe('18 minutes 42 seconds');
    expect(value(figures, 'Questions put to you')).toBe('16');
    expect(value(figures, 'Examples of how you speak, added')).toBe('13');
    expect(value(figures, 'Notes filed as things you know')).toBe('9');
  });

  it('shows the overlapping two as they are, never as a split of the questions', () => {
    // "Taught something" and "safe to file without somebody looking" are
    // different questions about the same answer, so the two can and do overlap.
    // Here they come to more than the questions asked, which is allowed.
    const figures = describeReportFigures(report({ questions: 16, usable: 14, needsReview: 5 }));

    expect(value(figures, 'Answers something was learned from')).toBe('14');
    expect(value(figures, 'Answers waiting for you to look at')).toBe('5');
    // And nothing anywhere is a remainder computed from the three.
    expect(figures.map((figure) => figure.value)).not.toContain('-3');
    expect(REPORT_OVERLAP_NOTE).toContain('will not add up');
  });

  it('says nothing about answer length when there were no answers', () => {
    // The backend reports a mean over an empty list as zero, and "your answers
    // ran about 0 seconds" is a finding about a person rather than the absence
    // of one.
    expect(describeAnswerShape(report({ averageAnswerMs: 0, averageWords: 0 }))).toBeNull();
    expect(describeAnswerShape(report())).toBe(
      'Your answers ran about 1 minute 2 seconds each and came to about 118 words.',
    );
  });

  it('puts the rung beside every subject it names, never the percentage alone', () => {
    expect(describeReportStanding(readiness({ category: 'leadership', readiness: 0.41, level: 'starting' }))).toBe(
      'Leadership — Starting, 41% learned.',
    );
  });

  it('says which session it is about, in days rather than a date', () => {
    expect(describeReportWhen(report(), NOW)).toBe('One question at a time, today.');
    expect(describeReportWhen(report(), NOW + 86_400_000)).toBe(
      'One question at a time, yesterday.',
    );
    expect(describeReportWhen(report(), NOW + 4 * 86_400_000)).toBe(
      'One question at a time, 4 days ago.',
    );
    expect(describeReportWhen(report(), NOW + 70 * 86_400_000)).toBe(
      'One question at a time, about 2 months ago.',
    );
  });
});

describe('what the session changed', () => {
  it('says plainly when nothing moved, rather than showing a number that did not', () => {
    // The one thing this screen must not do. A profile that is where it was
    // reads identically to one that has just been taught a great deal, and the
    // difference is the whole reason somebody is looking at this card.
    expect(describeProfileChange(snapshot(), snapshot())).toEqual([NOTHING_LEARNED_NOTE]);
    expect(NOTHING_LEARNED_NOTE).toContain('Nothing about how you speak moved this time');
  });

  it('counts the examples the session actually added', () => {
    expect(describeProfileChange(snapshot(), snapshot({ sampleCount: 23 }))[0]).toBe(
      '13 more answers are being kept as examples of how you speak.',
    );
    expect(describeProfileChange(snapshot(), snapshot({ sampleCount: 11 }))[0]).toBe(
      'One more answer is being kept as an example of how you speak.',
    );
    // A profile that lost samples mid-session does not report a negative as a
    // huge positive, and it is not counted as a gain either.
    expect(describeProfileChange(snapshot(), snapshot({ sampleCount: 4 }))).toEqual([
      NOTHING_LEARNED_NOTE,
    ]);
  });

  it('says when the rung moved, in both directions', () => {
    expect(describeProfileChange(snapshot(), snapshot({ level: 'strong' }))).toContain(
      'How much of how you speak has been learned moved from Basic to Strong.',
    );

    const back = describeProfileChange(snapshot({ level: 'strong' }), snapshot());
    expect(back[0]).toContain('now reads Basic, where it read Strong before');
  });

  it('says when the typical answer or the way you come across shifted', () => {
    expect(describeProfileChange(snapshot(), snapshot({ preferredSentences: [1, 1] }))).toContain(
      'Your typical answer now reads as 1 sentence, where before this it read as 3–5 sentences.',
    );
    expect(describeProfileChange(snapshot(), snapshot({ tone: 'executive_concise' }))).toContain(
      'You now come across as concise: the conclusion first, then the reason for it, where before this you came across as professional, but conversational.',
    );
  });

  it('treats a pace measured for the first time as news, and an unchanged one as nothing', () => {
    expect(describeProfileChange(snapshot(), snapshot({ pace: pace() }))).toContain(
      'How fast you speak was measured for the first time: about 140 words a minute.',
    );
    expect(
      describeProfileChange(
        snapshot({ pace: pace() }),
        snapshot({ pace: pace({ wordsPerMinute: 165 }) }),
      ),
    ).toContain('You spoke at about 165 words a minute, where this had you at about 140 before.');
    // The same reading twice is not a change, and a pace built from nothing is
    // four zeroes rather than a standstill.
    expect(describeProfileChange(snapshot({ pace: pace() }), snapshot({ pace: pace() }))).toEqual([
      NOTHING_LEARNED_NOTE,
    ]);
    expect(
      describeProfileChange(snapshot(), snapshot({ pace: pace({ samples: 0 }) })),
    ).toEqual([NOTHING_LEARNED_NOTE]);
  });
});

describe('a report that does not exist', () => {
  it('reads as no session having finished, rather than as a failure', () => {
    // `null` is what the backend answers on a fresh install and after a session
    // that never reached the write. It is an ordinary state, so it must not
    // reach the screen as an error and must not reach it as an empty report.
    expect(reportState(true, null)).toBe('none');
    expect(NO_REPORT_NOTE).toContain('No training session has finished yet');
    expect(NO_REPORT_NOTE.toLowerCase()).not.toContain('error');
    expect(NO_REPORT_NOTE.toLowerCase()).not.toContain('failed');
  });

  it('is told apart from one that has not been asked for yet', () => {
    // The two look identical on screen and mean opposite things.
    expect(reportState(false, null)).toBe('loading');
    expect(reportState(true, report())).toBe('ready');
    expect(REPORT_LOADING_NOTE).not.toBe(NO_REPORT_NOTE);
  });

  it('offers only the past sessions that actually wrote one', () => {
    const all = [
      sessionRef({ id: 'monday' }),
      sessionRef({ id: 'tuesday', hasReport: false }),
      sessionRef({ id: 'wednesday' }),
    ];

    expect(reportableSessions(all).map((entry) => entry.id)).toEqual(['monday', 'wednesday']);
    // Order is the backend's — newest first — rather than a second opinion.
    expect(reportableSessions(all)).toEqual([all[0], all[2]]);
  });

  it('names a past session by what it was and roughly when', () => {
    expect(describeSessionChoice(sessionRef(), NOW + 3 * 86_400_000)).toBe(
      'One question at a time, 3 days ago',
    );
  });
});

describe('the numbers about the machinery', () => {
  it('reports a stage nothing exercised as absent, never as nought milliseconds', () => {
    // `docs/BENCHMARKS.md`'s rule at the one place it is visible. Zero reads as
    // "instant", which is the best possible number for something that never ran.
    const figures = describeSystemMetrics(unmeasured());

    expect(value(figures, 'Pairing latency')).toBe(NOT_MEASURED);
    expect(value(figures, 'Harvest duration')).toBe(NOT_MEASURED);
    expect(value(figures, 'Pair analysis')).toBe(NOT_MEASURED);
    expect(value(figures, 'Profile rebuild')).toBe(NOT_MEASURED);
    expect(value(figures, 'Ambiguous-speaker rate')).toBe(NOT_MEASURED);
    // A counter is a different thing: nothing failed is a real answer.
    expect(value(figures, 'Training-store failures')).toBe('0');
  });

  it('keeps nought apart from absent', () => {
    expect(describeMeasurement(null)).toBe(NOT_MEASURED);
    expect(describeMeasurement(0)).toBe('0 ms');
    expect(describeMeasurement(41_000)).toBe('41000 ms');
    expect(describeRate(null)).toBe(NOT_MEASURED);
    expect(describeRate(0)).toBe('0%');
    expect(describeRate(0.08)).toBe('8%');
  });

  it('reports what a measured stage measured', () => {
    const figures = describeSystemMetrics(system());

    expect(value(figures, 'Pairing latency')).toBe('900 ms');
    expect(value(figures, 'Profile rebuild')).toBe('12 ms');
    expect(value(figures, 'Ambiguous-speaker rate')).toBe('8%');
  });

  it('reports a session with no answers in it as unmeasured rather than as perfect', () => {
    const figures = describeSessionMetrics(
      session({
        reviewRate: null,
        averageAnswerMs: null,
        averageWords: null,
        pairingConfidence: null,
      }),
    );

    expect(value(figures, 'Review rate')).toBe(NOT_MEASURED);
    expect(value(figures, 'Average answer duration')).toBe(NOT_MEASURED);
    expect(value(figures, 'Average word count')).toBe(NOT_MEASURED);
    expect(value(figures, 'Pairing confidence')).toBe(NOT_MEASURED);
    // The counts are still counts, and zero of them is a real answer.
    expect(value(figures, 'Questions attempted')).toBe('16');
  });

  it('says where the subjects stand without naming anybody’s ability', () => {
    expect(describeCoverage([])).toBe('Nothing has been measured yet.');
    expect(describeCoverage([readiness(), readiness({ stale: true, shortfall: 'stale' })])).toBe(
      '2 subjects measured, 1 with something missing, 1 not added to for a while.',
    );
  });
});

describe('the status ladder', () => {
  it('travels with the profile confidence on the diagnostics readout', () => {
    expect(value(describeVoiceMetrics(voice()), 'Profile confidence')).toBe('78% (Usable)');
  });

  it('travels with the confidence a calibration ends on', () => {
    const withLadder = describeCalibrationOutcome(calibration(), 'usable');
    expect(withLadder[withLadder.length - 1]).toBe(
      'How much of your speaking style has been learned so far: 78%, which reads as Usable.',
    );
  });

  it('shows the figure alone rather than inventing a rung nothing has sent', () => {
    // The thresholds are configuration this renderer cannot see, so a rung
    // worked out here would be one that disagrees with the subject rows the
    // first time somebody retunes them.
    const without = describeCalibrationOutcome(calibration());
    expect(without[without.length - 1]).toBe(
      'How much of your speaking style has been learned so far: 78%.',
    );
  });

  it('describes every tone the backend can send', () => {
    expect(TONES).toHaveLength(5);
    for (const tone of TONES) expect(voiceToneDescription(tone).trim()).not.toBe('');
  });
});

describe('the words themselves', () => {
  it('describes none of what the candidate reads in the machine’s own words', () => {
    for (const line of candidateStrings()) {
      for (const word of MACHINE_WORDS) {
        expect(line.toLowerCase()).not.toContain(word);
      }
    }
  });

  it('grades nobody, anywhere in it — the report or the diagnostics', () => {
    // Spec §18's first line: these exist to improve the system, not to grade
    // the human. One word of appraisal in any of them turns a report of what
    // happened into a mark for the person it happened to.
    for (const line of everyString()) {
      expect(line).not.toMatch(GRADING);
    }
  });

  it('says once, at the top of the report, that none of it is a mark', () => {
    expect(REPORT_NOTE).toBe(
      'This is what the session did, not how you did. Nothing here is a mark, and there is nothing in it to pass or fail.',
    );
    expect(METRICS_NOTE).toBe(
      'These are here to show whether this application is working, not to say anything about the person using it. They are counts of what it did and how long it took.',
    );
  });

  it('presents the next steps as the plan already on screen, not a second one', () => {
    expect(REPORT_NEXT_NOTE).toContain('It is one plan rather than a second one');
    expect(REPORT_NOTHING_NEXT_NOTE).toContain('There is nothing to recommend after this one');
  });
});
