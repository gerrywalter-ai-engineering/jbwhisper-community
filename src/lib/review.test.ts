/**
 * Reviewing a captured pair — spec §7 steps 5 and 6, §15 and §17.
 *
 * Nothing here renders a component. The decisions and the copy are pure
 * functions precisely so that what a trainer reads off a row can be asserted
 * rather than reviewed by eye, and every union is enumerated locally so that a
 * variant added to the backend arrives here as a failing test rather than as a
 * blank cell in front of somebody about to file evidence against their own
 * name.
 *
 * Three sentences are pinned word for word. Spec §15 writes them out in full,
 * they are the whole of what this phase owes the candidate's vocabulary, and a
 * paraphrase a year from now is exactly the kind of change that looks harmless
 * in a diff.
 *
 * The two sweeps phases 2 and 3 established run over everything this phase
 * writes as well: none of it is in the machine's own words, and none of it
 * grades the person.
 */

import { describe, expect, it } from 'vitest';

import { applyAnalysis } from './useTraining';
import {
  CONFIDENCE_TERMS,
  DO_NOT_LEARN_FROM_ANSWER,
  LEARN_FROM_ANSWER,
  NARROWED_DESTINATIONS,
  NOT_YOUR_VOICE,
  NO_BREAKDOWN_NOTE,
  OFFERED_DESTINATIONS,
  REASSIGN_NOTE,
  REASSIGN_TITLE,
  REVIEW_NOTE,
  SPEAKER_UNSURE,
  SPEAKERS,
  SURE_ENOUGH,
  TOO_SHORT_FOR_VOICE,
  VOICE_CATEGORIES,
  VOICE_EXCLUDED,
  VOICE_WEIGHT_BANDS,
  WEAK_TERM,
  WHY_THIS_NOTE,
  confidenceTermLabel,
  describeAnalysis,
  describeConfidence,
  destinationRefusal,
  notEvidenceReason,
  pairFacts,
  saveDestinationHint,
  saveDestinationLabel,
  saveRefusals,
  speakerLabel,
  speakerUnsure,
  strongestTerm,
  teachesVoice,
  termShare,
  tooShortToTeachVoice,
  voiceApproval,
  voiceCategoryLabel,
  voiceRefusal,
  voiceWeightBand,
  voiceWeightLabel,
  voiceWeightMeaning,
  weakestTerm,
  writesEvidence,
} from './types';
import type {
  CaptureKind,
  ConfidenceBreakdown,
  ConfidenceTerm,
  PairAnalysis,
  ReviewedPair,
  SaveDestination,
  Speaker,
  VoiceWeightBand,
} from './types';

/** Every kind a capture can be. Kept here so adding one fails the test. */
const CAPTURE_KINDS: readonly CaptureKind[] = [
  'interview',
  'warm_up',
  'reading_calibration',
  'paraphrase_calibration',
  'drill',
];

/** The two that can never become something the candidate knows — D2. */
const CALIBRATIONS: readonly CaptureKind[] = ['reading_calibration', 'paraphrase_calibration'];

/** Everybody an answer can be attributed to. Same reason. */
const WHO: readonly Speaker[] = ['candidate', 'interviewer', 'unknown'];

/** Every destination a save can be asked for. Same reason. */
const DESTINATIONS: readonly SaveDestination[] = [
  'auto',
  'evidence_only',
  'voice_only',
  'both',
];

/** The four terms behind a pair's confidence. Same reason. */
const TERMS: readonly ConfidenceTerm[] = [
  'reading',
  'completeness',
  'length',
  'uninterrupted',
];

/** Every band a voice weight can fall in. Same reason. */
const BANDS: readonly VoiceWeightBand[] = ['none', 'low', 'medium', 'high'];

/**
 * Words that name the machinery rather than what the person is doing.
 *
 * The list phases 2 and 3 swept their copy with, unchanged. Spec §15 gives the
 * first few as the exact phrasings to avoid — and this phase is the one that
 * owes those replacements, so the sweep matters more here than anywhere.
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

/** Language that grades the person rather than describing the recording. */
const GRADING = /too slow|too fast|poor|bad|weak|well done|score|out of ten/i;

/**
 * A reading of a pair that went well.
 *
 * The terms are *contributions* to the total, not scores out of one: the four
 * ceilings are 0.60, 0.15, 0.15 and 0.10, and they add up to `total`. Written
 * out here because a fixture that got that wrong would make every assertion
 * below agree with a renderer that shows a full mark as 10%.
 */
function breakdown(overrides: Partial<ConfidenceBreakdown> = {}): ConfidenceBreakdown {
  return { total: 0.91, reading: 0.51, completeness: 0.15, length: 0.15, uninterrupted: 0.1, ...overrides };
}

function analysis(overrides: Partial<PairAnalysis> = {}): PairAnalysis {
  return {
    addressesQuestion: true,
    complete: true,
    containsCandidateFacts: true,
    evidenceSuitable: true,
    voiceSuitable: true,
    speaker: 'candidate',
    speakerConfidence: 0.97,
    ambiguity: null,
    rationale: 'The answer names the service, the change and the outcome.',
    category: 'system_design',
    confidence: 0.9,
    ...overrides,
  };
}

function pair(overrides: Partial<ReviewedPair> = {}): ReviewedPair {
  return {
    id: 'tq_1',
    question: 'How did you cut the tail latency?',
    answer: 'We replaced the allocator and the p99 came down by half.',
    category: 'System Design',
    voiceCategory: 'system_design',
    tags: [],
    askedBy: 'Tom',
    startedAtMs: 1_000,
    endedAtMs: 4_000,
    confidence: 0.91,
    confidenceBreakdown: breakdown(),
    closeReason: 'settled',
    status: 'pending',
    reviewStatus: 'approved',
    vaultPath: null,
    indexed: false,
    transcript: [],
    edited: false,
    answeredByCandidate: true,
    captureKind: 'interview',
    speaker: 'candidate',
    speakerConfidence: 0.97,
    evidenceEligible: true,
    voiceEligible: true,
    voiceWeight: 1,
    voiceApproved: null,
    durationMs: 3_000,
    wordCount: 11,
    interrupted: false,
    normalizedAnswer: 'We replaced the allocator and the p99 came down by half.',
    originalQuestion: 'How did you cut the tail latency?',
    originalAnswer: 'We replaced the allocator and the p99 came down by half.',
    editHistory: [],
    analysis: null,
    ...overrides,
  };
}

/** One weight that lands in each band, for sweeping the copy behind them. */
const BAND_WEIGHTS: Record<VoiceWeightBand, number> = {
  none: 0,
  low: 0.6,
  medium: 0.7,
  high: 1,
};

/** Every sentence this phase can put in front of a candidate. */
function everyString(): string[] {
  return [
    LEARN_FROM_ANSWER,
    TOO_SHORT_FOR_VOICE,
    SPEAKER_UNSURE,
    NOT_YOUR_VOICE,
    REVIEW_NOTE,
    WHY_THIS_NOTE,
    REASSIGN_TITLE,
    REASSIGN_NOTE,
    ...TERMS.map((term) => confidenceTermLabel(term)),
    ...BANDS.map((band) => voiceWeightLabel(BAND_WEIGHTS[band])),
    ...BANDS.map((band) => voiceWeightMeaning(BAND_WEIGHTS[band])),
    ...DESTINATIONS.map((destination) => saveDestinationLabel(destination)),
    ...DESTINATIONS.map((destination) => saveDestinationHint(destination)),
    ...CAPTURE_KINDS.map((kind) => notEvidenceReason(kind)),
    ...pairFacts(pair()).flatMap((fact) => [fact.label, fact.value]),
    ...pairFacts(pair({ evidenceEligible: false, voiceEligible: false, voiceWeight: 0 })).flatMap(
      (fact) => [fact.label, fact.value],
    ),
    DO_NOT_LEARN_FROM_ANSWER,
    VOICE_EXCLUDED,
    NO_BREAKDOWN_NOTE,
    describeConfidence(breakdown()),
    describeConfidence(breakdown({ length: 0 })),
    describeConfidence(breakdown({ reading: 0.6 })),
    ...describeAnalysis(analysis()),
    ...describeAnalysis(
      analysis({
        addressesQuestion: false,
        complete: false,
        containsCandidateFacts: false,
        ambiguity: 'two voices arrive on the same line',
      }),
    ),
    ...VOICE_CATEGORIES.map((category) => voiceCategoryLabel(category)),
    voiceRefusal(pair({ answeredByCandidate: false, voiceEligible: false })) ?? '',
    voiceRefusal(pair({ voiceApproved: false, voiceEligible: false })) ?? '',
    voiceRefusal(pair({ confidenceBreakdown: breakdown({ length: 0 }) })) ?? '',
    voiceApproval(pair()).label,
    voiceApproval(pair({ voiceEligible: false, voiceApproved: false })).label,
  ];
}

describe('the three sentences spec §15 writes out', () => {
  it('says learn from this answer, rather than what learning from it does', () => {
    // Replaces "Create embedding and rebuild voice profile". The button that
    // creates one and rebuilds the other; the person pressing it is deciding
    // that this is an answer worth sounding like.
    expect(LEARN_FROM_ANSWER).toBe('Learn from this answer');
  });

  it('says an answer was too short, rather than that an admission failed', () => {
    expect(TOO_SHORT_FOR_VOICE).toBe('This answer was too short to teach your speaking style.');
  });

  it('says we are not sure who spoke, and asks for the one thing that fixes it', () => {
    // Replaces "Low diarization confidence". The only one of the three that
    // asks for something, which is why the speaker correction sits under it.
    expect(SPEAKER_UNSURE).toBe(
      'We are not sure who said this. Please review the speaker before saving it.',
    );
  });
});

describe('the readout of spec §7 step 6', () => {
  it('shows the six lines the specification prints, in that order', () => {
    expect(pairFacts(pair()).map((fact) => fact.label)).toEqual([
      'How sure we are',
      'How sure who spoke',
      'Subject',
      'Filed as something you know',
      'Teaches how you speak',
      'How much it teaches',
    ]);
  });

  it('reads a pair off the way the specification’s example does', () => {
    // "Pair confidence 91% / Speaker confidence 97% / Category System Design /
    // Evidence eligible Yes / Voice eligible Yes / Voice weight High", in the
    // words the rest of this surface uses.
    expect(pairFacts(pair()).map((fact) => fact.value)).toEqual([
      '91%',
      '97%',
      'System design',
      'Yes',
      'Yes',
      'High',
    ]);
  });

  it('names the subject from the nine, not from the folder it was filed in', () => {
    // The pair carries both: a vault folder in the vault's vocabulary, and the
    // subject readiness and the voice store count in. The readout shows the
    // second, because that is the one the correction control offers.
    const filed = pair({ category: 'Incident review', voiceCategory: 'experience' });
    expect(pairFacts(filed)[2]?.value).toBe('Experience and projects');
  });

  it('says No where the answer is no rather than leaving the row out', () => {
    const facts = pairFacts(
      pair({ evidenceEligible: false, voiceEligible: false, voiceWeight: 0 }),
    );
    expect(facts.map((fact) => fact.value)).toEqual([
      '91%',
      '97%',
      'System design',
      'No',
      'No',
      'None',
    ]);
  });

  it('rounds both percentages the way every other one here is rounded', () => {
    const facts = pairFacts(pair({ confidence: 0.749, speakerConfidence: 0.5 }));
    expect(facts[0]?.value).toBe('75%');
    expect(facts[1]?.value).toBe('50%');
  });
});

describe('how much a sample teaches', () => {
  it('bands every weight, and names every band', () => {
    expect(VOICE_WEIGHT_BANDS).toEqual(BANDS);
    for (const band of BANDS) {
      expect(voiceWeightLabel(BAND_WEIGHTS[band])).toBeTruthy();
      expect(voiceWeightMeaning(BAND_WEIGHTS[band]).length).toBeGreaterThan(30);
    }
  });

  it('puts each of the seven sources where the specification’s words put it', () => {
    // The weights the voice store gives its sources, banded. Somebody's own
    // spoken answer is High; something where either the words or the speaking
    // was not entirely theirs is Medium; wording this application produced is
    // Low.
    expect(voiceWeightBand(1)).toBe('high'); // spoken training
    expect(voiceWeightBand(0.95)).toBe('high'); // harvested interview
    expect(voiceWeightBand(0.9)).toBe('high'); // an answer they edited
    expect(voiceWeightBand(0.88)).toBe('medium'); // paraphrase calibration
    expect(voiceWeightBand(0.85)).toBe('medium'); // an imported sample
    expect(voiceWeightBand(0.7)).toBe('medium'); // reading calibration
    expect(voiceWeightBand(0.6)).toBe('low'); // generated text they approved
  });

  it('says None rather than Low for a sample that teaches nothing at all', () => {
    // Zero is not a small amount. A pair that cannot teach the voice at all
    // reading as "Low" is how somebody concludes it taught a little.
    expect(voiceWeightBand(0)).toBe('none');
    expect(voiceWeightBand(-1)).toBe('none');
    expect(voiceWeightLabel(0)).toBe('None');
  });

  it('shows the three words the specification shows', () => {
    expect(voiceWeightLabel(1)).toBe('High');
    expect(voiceWeightLabel(0.8)).toBe('Medium');
    expect(voiceWeightLabel(0.6)).toBe('Low');
  });
});

describe('why the system decided', () => {
  it('names the four terms behind the figure, in the order the contract lists them', () => {
    expect(CONFIDENCE_TERMS).toEqual(TERMS);
    for (const term of TERMS) {
      expect(confidenceTermLabel(term)).toBeTruthy();
    }
    expect(confidenceTermLabel('reading')).toBe('hearing the question right');
    expect(confidenceTermLabel('completeness')).toBe('the answer reaching its end');
    expect(confidenceTermLabel('length')).toBe('enough of it to learn from');
    expect(confidenceTermLabel('uninterrupted')).toBe('nobody talking over you');
  });

  it('reads every term against its own ceiling rather than against the total', () => {
    // The terms are contributions: hearing the question right is worth 0.60 and
    // not being talked over is worth 0.10. Shown raw, a full mark on the second
    // reads as 10% — a near-failure printed beside an answer nobody interrupted.
    const full = breakdown({ reading: 0.6 });
    for (const term of TERMS) {
      expect(termShare(full, term)).toBe(1);
    }
    expect(termShare(breakdown(), 'reading')).toBeCloseTo(0.85, 5);
    expect(termShare(breakdown({ uninterrupted: 0 }), 'uninterrupted')).toBe(0);
  });

  it('finds the term that is holding the figure down, and the one carrying it', () => {
    expect(weakestTerm(breakdown({ length: 0 }))).toBe('length');
    expect(weakestTerm(breakdown({ reading: 0.06 }))).toBe('reading');
    // Everything but reading is at its ceiling on an ordinary pair, so reading
    // is the one with anything left to give — and the tie above it goes to the
    // earliest term rather than to whichever was serialised first.
    expect(strongestTerm(breakdown())).toBe('completeness');
    expect(strongestTerm(breakdown({ completeness: 0, length: 0, uninterrupted: 0 }))).toBe(
      'reading',
    );
  });

  it('breaks a tie the same way every time', () => {
    // Declaration order, which is the order the specification lists them in.
    const flat = breakdown({ reading: 0.6 });
    expect(weakestTerm(flat)).toBe('reading');
    expect(strongestTerm(flat)).toBe('reading');
  });

  it('says what settled the figure rather than printing four numbers', () => {
    expect(describeConfidence(breakdown({ total: 0.76, length: 0 }))).toBe(
      '76% sure, and what holds it there is enough of it to learn from, at 0%. The rest of the reading is stronger than that.',
    );
    expect(describeConfidence(breakdown())).toBe(
      '91% sure. Most of that is the answer reaching its end; the least of it is hearing the question right, at 85%.',
    );
  });

  it('says so plainly when nothing in particular is holding it back', () => {
    expect(describeConfidence(breakdown({ total: 1, reading: 0.6 }))).toBe(
      '100% sure, with all four parts of the reading at 100%. Nothing in particular is holding it back.',
    );
  });

  it('has nothing to break down for a pair that was not paired as it happened', () => {
    // A harvested exchange carries a model's confidence in its own reading of a
    // transcript, which is one number and honestly one number. Four invented to
    // fill the row would have measured nothing.
    expect(pair({ confidenceBreakdown: null }).confidenceBreakdown).toBeNull();
    expect(NO_BREAKDOWN_NOTE).toContain('not paired as it happened');
  });
});

describe('an answer too short to teach a speaking style', () => {
  it('needs the length term to be both weak and the weakest of the four', () => {
    // The backend learns the voice silently and never fails a save over it, so
    // this sentence is the only place somebody is told it taught nothing.
    expect(tooShortToTeachVoice(pair({ confidenceBreakdown: breakdown({ length: 0 }) }))).toBe(
      true,
    );
    expect(
      tooShortToTeachVoice(pair({ confidenceBreakdown: breakdown({ length: 0.15 * WEAK_TERM }) })),
    ).toBe(true);
    expect(tooShortToTeachVoice(pair())).toBe(false);
  });

  it('does not blame the length for a pair that was talked over', () => {
    // A pair marked down for being cut off is not a pair that was too short,
    // and saying it was sends somebody off to fix the wrong thing.
    const interrupted = pair({
      confidenceBreakdown: breakdown({ completeness: 0, uninterrupted: 0 }),
    });
    expect(tooShortToTeachVoice(interrupted)).toBe(false);
    expect(voiceRefusal(interrupted)).toBeNull();
  });

  it('accuses nothing of being short when there is no reading to go on', () => {
    // Under-claiming on purpose: the pairing gate and the voice store's own
    // minimum are two different numbers and only the first crosses the wire.
    expect(tooShortToTeachVoice(pair({ confidenceBreakdown: null }))).toBe(false);
    expect(voiceRefusal(pair({ confidenceBreakdown: null }))).toBeNull();
  });

  it('names which of the three things went wrong, and nothing when none did', () => {
    // In the order they can be acted on: correct the speaker, press the button
    // again, and only then is length worth mentioning.
    expect(voiceRefusal(pair({ answeredByCandidate: false, voiceEligible: false }))).toBe(
      NOT_YOUR_VOICE,
    );
    expect(voiceRefusal(pair({ voiceApproved: false, voiceEligible: false }))).toBe(VOICE_EXCLUDED);
    expect(voiceRefusal(pair({ confidenceBreakdown: breakdown({ length: 0 }) }))).toBe(
      TOO_SHORT_FOR_VOICE,
    );
    expect(voiceRefusal(pair())).toBeNull();
  });
});

describe('approving an answer as a lesson in how somebody speaks', () => {
  it('offers the other direction on a pair that is already teaching one', () => {
    expect(voiceApproval(pair())).toEqual({
      label: DO_NOT_LEARN_FROM_ANSWER,
      approved: false,
      refusal: null,
    });
  });

  it('offers the spec words again on a pair somebody has excluded', () => {
    expect(voiceApproval(pair({ voiceEligible: false, voiceApproved: false }))).toEqual({
      label: LEARN_FROM_ANSWER,
      approved: true,
      refusal: null,
    });
  });

  it('says a yes would change nothing on words somebody else spoke', () => {
    // A reviewer's approval narrows and never widens: saying yes to the
    // interviewer's sentences does not make them the candidate's.
    expect(voiceApproval(pair({ answeredByCandidate: false, voiceEligible: false }))).toEqual({
      label: LEARN_FROM_ANSWER,
      approved: true,
      refusal: NOT_YOUR_VOICE,
    });
  });
});

describe('who was speaking', () => {
  it('offers everybody an answer can be attributed to', () => {
    expect(SPEAKERS).toEqual(WHO);
    for (const who of WHO) {
      expect(speakerLabel(who)).toBeTruthy();
    }
  });

  it('asks about a pair the backend could not attribute', () => {
    expect(speakerUnsure(pair({ speaker: 'unknown' }))).toBe(true);
  });

  it('asks about a pair it was not sure enough about', () => {
    expect(speakerUnsure(pair({ speakerConfidence: SURE_ENOUGH - 0.01 }))).toBe(true);
    expect(speakerUnsure(pair({ speakerConfidence: SURE_ENOUGH }))).toBe(false);
  });

  it('asks when the reading afterwards disagrees with what was recorded', () => {
    // The pairing that matters: an answer recorded as the candidate's that a
    // model reads as the interviewer's must not become something they claim.
    expect(speakerUnsure(pair({ analysis: analysis({ speaker: 'interviewer' }) }))).toBe(true);
    expect(speakerUnsure(pair({ analysis: analysis({ speakerConfidence: 0.4 }) }))).toBe(true);
  });

  it('leaves a settled pair alone, read or unread', () => {
    expect(speakerUnsure(pair())).toBe(false);
    expect(speakerUnsure(pair({ analysis: analysis() }))).toBe(false);
  });
});

describe('where a save goes', () => {
  it('names every destination for what it does to the candidate', () => {
    for (const destination of DESTINATIONS) {
      expect(saveDestinationLabel(destination)).toBeTruthy();
      expect(saveDestinationHint(destination).length).toBeGreaterThan(30);
    }

    expect(saveDestinationLabel('auto')).toBe('Save');
    expect(saveDestinationLabel('evidence_only')).toBe('Save only what I know');
    expect(saveDestinationLabel('voice_only')).toBe('Save only how I speak');
    expect(saveDestinationLabel('both')).toBe('Save both');
  });

  it('offers one obvious action and two narrowings, not four equal buttons', () => {
    // `auto` already keeps whatever the pair is allowed to become, which for an
    // ordinary answer is both — so `both` as a second button would be a choice
    // with nothing behind it. Somebody saving a normal answer should not be
    // asked to make a decision they do not have.
    expect(OFFERED_DESTINATIONS).toEqual(['auto', 'evidence_only', 'voice_only']);
    expect(NARROWED_DESTINATIONS).toEqual(['evidence_only', 'voice_only']);
    expect(OFFERED_DESTINATIONS).not.toContain('both');
  });

  it('mirrors which half of a save each destination asks for', () => {
    // The backend's `writes_evidence` and `teaches_voice`, written out per
    // destination on this side too: a destination that inherited an answer
    // rather than stating one is how a calibration finds a route to the vault.
    expect(DESTINATIONS.map((destination) => writesEvidence(destination))).toEqual([
      true,
      true,
      false,
      true,
    ]);
    expect(DESTINATIONS.map((destination) => teachesVoice(destination))).toEqual([
      true,
      false,
      true,
      true,
    ]);
  });

  it('refuses every destination that would file a calibration as knowledge', () => {
    // Acceptance criterion 3 and D2. Not at any confidence, not under any
    // destination, and Save is one of the ways it can be asked for.
    for (const kind of CALIBRATIONS) {
      const capture = pair({ captureKind: kind, evidenceEligible: false });
      for (const destination of DESTINATIONS) {
        const refusal = destinationRefusal(capture, destination);
        if (writesEvidence(destination)) {
          expect(refusal).toBe(notEvidenceReason(kind));
        } else {
          expect(refusal).toBeNull();
        }
      }
    }
  });

  it('says why in a sentence rather than failing silently', () => {
    for (const kind of CAPTURE_KINDS) {
      const reason = notEvidenceReason(kind);
      expect(reason.length).toBeGreaterThan(40);
      // What it is, then what can still be done with it. A refusal that only
      // says no reads as a bug rather than as the safety property it is.
      expect(reason).toContain('teach how you');
    }
    expect(notEvidenceReason('reading_calibration')).toContain('our sentences');
    expect(notEvidenceReason('warm_up')).toContain('warm-up');
  });

  it('refuses only the voice-only ask over a pair that will teach no voice', () => {
    // The asymmetry is the backend's: a save that also writes the vault has
    // done what was asked of it even when the voice half teaches nothing.
    const theirs = pair({
      speaker: 'interviewer',
      answeredByCandidate: false,
      voiceEligible: false,
      voiceWeight: 0,
    });
    expect(destinationRefusal(theirs, 'voice_only')).toBe(NOT_YOUR_VOICE);
    expect(destinationRefusal(theirs, 'auto')).toBeNull();
    expect(destinationRefusal(theirs, 'both')).toBeNull();

    // And it says which of the two it is, because they need opposite actions.
    const excluded = pair({ voiceEligible: false, voiceApproved: false });
    expect(destinationRefusal(excluded, 'voice_only')).toBe(VOICE_EXCLUDED);
  });

  it('refuses nothing on an ordinary answer', () => {
    for (const destination of DESTINATIONS) {
      expect(destinationRefusal(pair(), destination)).toBeNull();
    }
    expect(saveRefusals(pair())).toEqual([]);
  });

  it('says a refusal once, however many buttons it silences', () => {
    // Save and Save only what I know are refused by the same property of the
    // capture, and one sentence printed twice reads as two problems.
    const calibration = pair({ captureKind: 'reading_calibration', evidenceEligible: false });
    expect(saveRefusals(calibration)).toEqual([notEvidenceReason('reading_calibration')]);
  });
});

describe('the subject a pair is filed under', () => {
  it('offers all nine, and names every one of them', () => {
    // The correction picks from the nine the application counts in. A folder
    // name typed into a box would have to be guessed back into this list, and a
    // guess is how a pair lands under a subject nobody chose.
    expect(VOICE_CATEGORIES).toHaveLength(9);
    for (const category of VOICE_CATEGORIES) {
      expect(voiceCategoryLabel(category)).toBeTruthy();
      expect(pairFacts(pair({ voiceCategory: category }))[2]?.value).toBe(
        voiceCategoryLabel(category),
      );
    }
  });
});

describe('what the model found', () => {
  it('reports each finding both ways round', () => {
    expect(describeAnalysis(analysis())).toEqual([
      'The answer is a reply to the question it is filed under.',
      'It reached its end rather than stopping part-way.',
      'It has things in it about you that only you could have said.',
    ]);

    const negative = describeAnalysis(
      analysis({ addressesQuestion: false, complete: false, containsCandidateFacts: false }),
    );
    expect(negative).toHaveLength(3);
    expect(negative[0]).toContain('does not read as a reply');
    expect(negative[1]).toContain('stops part-way');
  });

  it('adds what is still unclear, when something is', () => {
    expect(describeAnalysis(analysis({ ambiguity: 'both voices arrive on one line' })).at(-1)).toBe(
      'Still unclear: both voices arrive on one line',
    );
    expect(describeAnalysis(analysis({ ambiguity: '   ' }))).toHaveLength(3);
  });
});

describe('a reading that arrives after the row does', () => {
  it('puts it on the pair that asked for it and leaves the rest alone', () => {
    const queue = [pair({ id: 'tq_1' }), pair({ id: 'tq_2' })];
    const read = applyAnalysis(queue, 'tq_2', analysis());

    expect(read[0]?.analysis).toBeNull();
    expect(read[1]?.analysis?.rationale).toBe(
      'The answer names the service, the change and the outcome.',
    );
    expect(read.map((entry) => entry.id)).toEqual(['tq_1', 'tq_2']);
  });

  it('keeps a pair that has not been read as unread', () => {
    // `null` is not nothing to say. It means nobody has read this one yet,
    // which is what the row has to say too.
    const queue = [pair({ id: 'tq_1', analysis: analysis() })];
    expect(applyAnalysis(queue, 'tq_1', null)[0]?.analysis).toBeNull();
  });

  it('does nothing for a pair that is no longer on the panel', () => {
    const queue = [pair({ id: 'tq_1' })];
    expect(applyAnalysis(queue, 'tq_9', analysis())).toEqual(queue);
  });

  it('does not mutate the queue it was given', () => {
    const queue = [pair({ id: 'tq_1' })];
    applyAnalysis(queue, 'tq_1', analysis());
    expect(queue[0]?.analysis).toBeNull();
  });
});

describe('the words themselves', () => {
  it('describes none of it in the machine’s own words', () => {
    // Spec §15, and this is the phase that owes it: the three sentences above
    // exist because "create embedding and rebuild voice profile" was what the
    // product said out loud.
    for (const line of everyString()) {
      for (const word of MACHINE_WORDS) {
        expect(line.toLowerCase()).not.toContain(word);
      }
    }
  });

  it('grades nobody, anywhere in it', () => {
    // A review row is where somebody looks at their own answer with a
    // percentage beside it. One word of appraisal here and the whole surface
    // is a test rather than a record.
    for (const line of everyString()) {
      expect(line).not.toMatch(GRADING);
    }
  });

  it('says once, at the top of the queue, that nothing is kept without a yes', () => {
    expect(REVIEW_NOTE).toBe(
      'Nothing here is kept until you say so. Each row shows what was worked out about it and what that was worked out from, so that you can disagree with any of it.',
    );
  });

  it('keeps what was captured, when the question on it is corrected', () => {
    // D8: `captured != preferred` has to stay reconstructable, and the dialog
    // is where somebody is told that changing this loses nothing.
    expect(REASSIGN_TITLE).toBe('Which question does this answer?');
    expect(REASSIGN_NOTE).toContain('exactly as it was said');
  });
});
