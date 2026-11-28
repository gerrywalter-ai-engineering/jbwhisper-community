import { describe, expect, it } from 'vitest';

import {
  ANSWER_VOICES,
  answerVoiceHint,
  answerVoiceLabel,
  isCandidateAuthored,
  voiceSourceLabel,
  voiceSourceNote,
  type AnswerVoice,
  type VoiceSampleSource,
} from './types';

/** Every source the backend can send. Kept here so a new one fails the test. */
const SOURCES: readonly VoiceSampleSource[] = [
  'spoken_training',
  'harvested_interview',
  'user_edited_answer',
  'imported_sample',
  'paraphrase_calibration',
  'reading_calibration',
  'explicitly_approved_generated_answer',
];

/**
 * The two whose words the candidate did not choose.
 *
 * A generated answer was written by this application; a reading passage shipped
 * with it. Different origins, same consequence — see `phases.md`, D2.
 */
const NOT_THEIR_WORDS: readonly VoiceSampleSource[] = [
  'explicitly_approved_generated_answer',
  'reading_calibration',
];

describe('answer voice', () => {
  it('offers the neutral voice first', () => {
    // The order is the offer, and the safest option leads it: Neutral is what
    // this application did before voice existed.
    expect(ANSWER_VOICES[0]).toBe('neutral');
  });

  it('names and explains every voice it offers', () => {
    for (const voice of ANSWER_VOICES) {
      expect(answerVoiceLabel(voice)).toBeTruthy();
      expect(answerVoiceHint(voice)).toBeTruthy();
    }
  });

  it('says that the presets ignore the learned profile', () => {
    // Somebody choosing Executive concise is choosing a register, not a
    // half-strength version of their own voice, and the dialog has to say so
    // or the choice is misleading.
    for (const preset of ['executive_concise', 'technical_detailed'] as AnswerVoice[]) {
      expect(answerVoiceHint(preset)).toContain('Ignores your profile');
    }
  });

  it('says that the neutral voice sends nothing about how you speak', () => {
    expect(answerVoiceHint('neutral')).toContain('Nothing about how you speak is sent');
  });
});

describe('voice sample sources', () => {
  it('labels every source the backend can send', () => {
    for (const source of SOURCES) {
      expect(voiceSourceLabel(source)).toBeTruthy();
    }
  });

  // Was "tells the candidate's own words apart from generated text". Generated
  // text is no longer the only thing that fails it: a reading passage is the
  // candidate's delivery of sentences this application handed them, so the
  // words are not theirs either, and the profile weighs it accordingly.
  it('tells the candidate’s own words apart from everything else', () => {
    // The whole basis of the profile being *theirs*, and it is not visible from
    // the sample text itself — which is why the review list shows it.
    for (const source of SOURCES) {
      expect(isCandidateAuthored(source)).toBe(!NOT_THEIR_WORDS.includes(source));
    }
  });

  it('says plainly where a sample came from', () => {
    expect(voiceSourceLabel('explicitly_approved_generated_answer')).toContain('generated');
    expect(voiceSourceLabel('spoken_training')).toContain('you said');
    expect(voiceSourceLabel('reading_calibration')).toBe('you read this aloud');
    expect(voiceSourceLabel('paraphrase_calibration')).toBe(
      'you explained this in your own words',
    );
  });

  it('explains every source at the length somebody hovering wants', () => {
    for (const source of SOURCES) {
      expect(voiceSourceNote(source)).toBeTruthy();
    }
  });

  it('says of a read passage that it teaches delivery and is not evidence', () => {
    // The failure this guards against is a sample described as somebody's own
    // words when it is a passage we gave them to read.
    const note = voiceSourceNote('reading_calibration');
    expect(note).toContain('teaches your pace and delivery and nothing else');
    expect(note).toContain('the words were not yours');
    expect(note).toContain('nothing here is evidence of anything');
    expect(voiceSourceNote('paraphrase_calibration')).toContain('Your own words');
  });
});
