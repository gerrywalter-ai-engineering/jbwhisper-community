import { describe, expect, it } from 'vitest';

import {
  ANSWER_ENGINES,
  AGENT_FEEDS,
  DUPLEX_CANDIDATES,
  LIVE_SETUPS,
  LIVE_VOICES,
  answerEngineHint,
  answerEngineLabel,
  agentFeedLabel,
  appendLiveTranscript,
  describeGrounding,
  groundingWithinTarget,
  INTERVIEW_ROLES,
  LIVE_VOICE_OPTIONS,
  LIVE_VOICE_TABLE,
  groupVoicesByLanguage,
  voiceLabel,
  duplexCandidateHint,
  duplexCandidateLabel,
  duplexSpeakerLabel,
  liveHearsNothing,
  type LiveTelemetry,
  type LiveTranscript,
} from './types';

const line = (speaker: LiveTranscript['speaker'], text: string): LiveTranscript => ({
  mode: 'duplex',
  speaker,
  text,
});

describe('JB-Live transcript', () => {
  it('joins fragments from one speaker exactly as received', () => {
    let lines = appendLiveTranscript([], line('interviewer', 'Tell me'));
    lines = appendLiveTranscript(lines, line('interviewer', ' about it.'));
    expect(lines).toEqual([line('interviewer', 'Tell me about it.')]);
  });

  it('starts a new line when the speaker changes', () => {
    let lines = appendLiveTranscript([], line('interviewer', 'Why?'));
    lines = appendLiveTranscript(lines, line('candidate', 'Because'));
    lines = appendLiveTranscript(lines, line('interviewer', 'Go on.'));
    expect(lines.map((entry) => entry.speaker)).toEqual(['interviewer', 'candidate', 'interviewer']);
  });

  it('keeps only the most recent lines', () => {
    let lines: LiveTranscript[] = [];
    for (let index = 0; index < 10; index += 1) {
      lines = appendLiveTranscript(lines, line(index % 2 ? 'candidate' : 'interviewer', `${index}`), 4);
    }
    expect(lines).toHaveLength(4);
    expect(lines[3]?.text).toBe('9');
  });
});

describe('answer engine choice', () => {
  it('offers the classic pipeline first, so it stays the default', () => {
    expect(ANSWER_ENGINES[0]).toBe('classic');
    expect(ANSWER_ENGINES).toContain('gpt_live');
  });

  it('labels and explains both engines', () => {
    expect(answerEngineLabel('gpt_live')).toContain('JB-Live');
    expect(answerEngineHint('gpt_live')).toContain('vault');
    expect(answerEngineLabel('classic')).toContain('Classic');
  });

  it('lists the documented default voice', () => {
    expect(LIVE_VOICES).toContain('marin');
  });
});

describe('JB-Live setups', () => {
  const byId = (id: string) => LIVE_SETUPS.find((setup) => setup.id === id);

  it('covers the interview both ways round', () => {
    expect(byId('interview')?.questionsFrom).toBe('system');
    expect(byId('practice')?.questionsFrom).toBe('microphone');
    expect(byId('interview')?.answerEngine).toBe('gpt_live');
  });

  it('offers only the interview setups: training is chosen on its own card', () => {
    expect(LIVE_SETUPS.map((setup) => setup.id)).toEqual(['interview', 'practice']);
    expect(DUPLEX_CANDIDATES[0]).toBe('microphone');
  });

  it('labels every place an agent can speak into', () => {
    expect(AGENT_FEEDS.map(agentFeedLabel)).toEqual(['System audio', 'Microphone', 'Nothing']);
  });

  it('names duplex speakers for the mode they came from', () => {
    expect(duplexSpeakerLabel('interviewer', 'gpt_live')).toBe('Agent 01');
    expect(duplexSpeakerLabel('candidate', 'gpt_live')).toBe('Agent 02');
    expect(duplexSpeakerLabel('candidate', 'microphone')).toBe('You');
    for (const candidate of DUPLEX_CANDIDATES) {
      expect(duplexCandidateLabel(candidate)).not.toBe('');
      expect(duplexCandidateHint(candidate)).not.toBe('');
    }
  });
});

describe('a deaf JB-Live session', () => {
  const telemetry = (overrides: Partial<LiveTelemetry>): LiveTelemetry => ({
    answerEngine: 'gpt_live',
    interviewRunning: true,
    duplexRunning: false,
    duplexCandidate: null,
    ownsAnswers: true,
    answers: 0,
    delegations: 0,
    audioChunks: 500,
    audioShed: 0,
    duplexThroughApp: false,
    heardChars: 0,
    listeningTo: 'system',
    groundings: 0,
    lastGrounding: null,
    lastStatus: null,
    ...overrides,
  });

  it('is flagged once audio has flowed and nothing was heard', () => {
    expect(liveHearsNothing(telemetry({}))).toBe(true);
  });

  it('is not flagged before enough audio, after a word, or when not running', () => {
    expect(liveHearsNothing(telemetry({ audioChunks: 10 }))).toBe(false);
    expect(liveHearsNothing(telemetry({ heardChars: 5 }))).toBe(false);
    expect(liveHearsNothing(telemetry({ interviewRunning: false }))).toBe(false);
    expect(liveHearsNothing(null)).toBe(false);
  });
});

describe('grounding the answerer', () => {
  const grounding = {
    query: 'kafka redpanda migration',
    mode: 'hybrid' as const,
    grounded: true,
    excerpts: 2,
    elapsedMs: 212,
  };

  it('says in one line what was found, how and how fast', () => {
    expect(describeGrounding(grounding)).toBe(
      'Grounded in 2 notes · hybrid · 212 ms · kafka redpanda migration',
    );
    expect(describeGrounding({ ...grounding, grounded: false, excerpts: 0, mode: 'keyword' })).toBe(
      'No matching notes · keyword · 212 ms · kafka redpanda migration',
    );
    expect(describeGrounding({ ...grounding, mode: 'skipped' })).toBe('Notes not searched');
    expect(describeGrounding(null)).toBeNull();
  });

  it('checks a grounding against the 300 ms target', () => {
    expect(groundingWithinTarget(grounding, 300)).toBe(true);
    expect(groundingWithinTarget({ ...grounding, elapsedMs: 640 }, 300)).toBe(false);
  });
});

describe('voices and roles', () => {
  it('describes every voice and keeps the default first', () => {
    expect(LIVE_VOICE_OPTIONS[0]?.id).toBe('marin');
    for (const voice of LIVE_VOICE_OPTIONS) {
      // "Compás" is `compas`: the label keeps the accent, the API name does not.
      const plain = voice.label.normalize('NFD').replace(/\p{Diacritic}/gu, '').toLowerCase();
      expect(plain).toContain(voice.id);
    }
    expect(new Set(LIVE_VOICE_OPTIONS.map((voice) => voice.id)).size).toBe(
      LIVE_VOICE_OPTIONS.length,
    );
  });

  it('lists OpenAI\'s whole voice table plus the default, grouped by language', () => {
    expect(LIVE_VOICE_TABLE).toHaveLength(39);
    const groups = groupVoicesByLanguage(LIVE_VOICE_TABLE);
    expect(groups.map((group) => group.language)).toEqual([
      'Standard',
      'Arabic',
      'English',
      'Portuguese',
      'Spanish',
      'German',
      'French',
      'Hindi',
      'Japanese',
      'Korean',
      'Mandarin Chinese',
      'Turkish',
    ]);
    expect(groups.find((group) => group.language === 'German')?.voices.map((voice) => voice.id)).toEqual([
      'nuri',
      'juni',
      'flitz',
    ]);
    expect(voiceLabel(LIVE_VOICE_TABLE.find((voice) => voice.id === 'gleam')!)).toBe(
      'Gleam · North American, feminine',
    );
  });

  it('offers software engineering roles to interview for', () => {
    expect(INTERVIEW_ROLES).toContain('Software engineer');
  });
});
