import { describe, expect, it } from 'vitest';

import {
  AGENTS_TALKING_MS,
  DEFAULT_IDLE_MS,
  NO_RUNS,
  anyRunning,
  decideWatchdog,
  describeCapture,
  describeRuns,
  formatIdle,
  idleWindowMs,
  isMeaningfulLine,
  onlyLeftovers,
  runTitle,
  runsBlockingInterview,
  runsKey,
  type ActiveRuns,
  type WatchdogInput,
} from './runWatchdog';

const START = 1_000_000;
const IDLE = DEFAULT_IDLE_MS;

const capture: ActiveRuns = { ...NO_RUNS, audio: true, sources: ['microphone', 'system'] };

function input(overrides: Partial<WatchdogInput> = {}): WatchdogInput {
  return {
    runs: capture,
    lastActivityAt: START,
    answerStreaming: false,
    agentsSpokeAt: null,
    snoozedUntil: null,
    now: START,
    idleMs: IDLE,
    ...overrides,
  };
}

describe('decideWatchdog', () => {
  it('fires once the idle window has passed with nothing heard', () => {
    const decision = decideWatchdog(input({ now: START + IDLE }));
    expect(decision.show).toBe(true);
    expect(decision.notice?.idleMs).toBe(IDLE);
    expect(decision.notice?.running).toContain('Microphone and system audio are being captured');
  });

  it('does not fire before the idle window has passed', () => {
    expect(decideWatchdog(input({ now: START + IDLE - 1 })).show).toBe(false);
    expect(decideWatchdog(input({ now: START })).show).toBe(false);
  });

  it('resets on any activity', () => {
    // Activity a minute ago: the window counts from there, not from the start.
    const recent = START + IDLE;
    expect(decideWatchdog(input({ now: recent, lastActivityAt: recent - 60_000 })).show).toBe(false);
    expect(decideWatchdog(input({ now: recent + IDLE - 60_000, lastActivityAt: recent - 60_000 })).show).toBe(
      true,
    );
  });

  it('never fires while an answer is streaming', () => {
    const late = START + IDLE * 3;
    expect(decideWatchdog(input({ now: late, answerStreaming: true })).show).toBe(false);
    expect(decideWatchdog(input({ now: late, runs: { ...capture, answering: true } })).show).toBe(false);
  });

  it('never fires while the Live interviewer agents are talking', () => {
    const late = START + IDLE * 3;
    const duplex = { ...capture, duplex: true };
    expect(
      decideWatchdog(input({ now: late, runs: duplex, agentsSpokeAt: late - 1_000 })).show,
    ).toBe(false);
    // Quiet for longer than the talking grace, and idle: it fires.
    expect(
      decideWatchdog(input({ now: late, runs: duplex, agentsSpokeAt: late - AGENTS_TALKING_MS })).show,
    ).toBe(true);
  });

  it('stays quiet while snoozed and comes back after another idle window', () => {
    const fired = START + IDLE;
    const snoozedUntil = fired + IDLE;
    expect(decideWatchdog(input({ now: fired + 1_000, snoozedUntil })).show).toBe(false);
    expect(decideWatchdog(input({ now: snoozedUntil - 1, snoozedUntil })).show).toBe(false);
    expect(decideWatchdog(input({ now: snoozedUntil, snoozedUntil })).show).toBe(true);
  });

  it('never fires when nothing is running', () => {
    const decision = decideWatchdog(input({ runs: NO_RUNS, now: START + IDLE * 10 }));
    expect(decision).toEqual({ show: false, notice: null });
    // An answer flag alone is not a run.
    expect(decideWatchdog(input({ runs: { ...NO_RUNS, answering: true }, now: START + IDLE * 10 })).show).toBe(
      false,
    );
  });
});

describe('describing what is running', () => {
  it('describes each kind of run', () => {
    expect(describeRuns({ ...NO_RUNS, interview: true })).toEqual(['An interview session is running']);
    expect(describeRuns({ ...NO_RUNS, duplex: true })).toEqual(['Live interviewer is running']);
    expect(describeRuns({ ...NO_RUNS, training: true })).toEqual(['A training session is running']);
    expect(describeRuns({ ...NO_RUNS, transcription: true })).toEqual(['Speech is being transcribed']);
    expect(describeRuns(capture)).toEqual(['Microphone and system audio are being captured']);
    expect(describeRuns(NO_RUNS)).toEqual([]);
  });

  it('lists everything, most important first', () => {
    const all: ActiveRuns = {
      ...capture,
      interview: true,
      duplex: true,
      training: true,
      transcription: true,
    };
    expect(describeRuns(all)).toEqual([
      'An interview session is running',
      'Live interviewer is running',
      'A training session is running',
      'Speech is being transcribed',
      'Microphone and system audio are being captured',
    ]);
  });

  it('names the sources being captured', () => {
    expect(describeCapture(['microphone'])).toBe('Microphone is being captured');
    expect(describeCapture(['system'])).toBe('System audio is being captured');
    expect(describeCapture(['system', 'microphone'])).toBe('Microphone and system audio are being captured');
    expect(describeCapture(['aux', 'system', 'microphone'])).toBe(
      'Microphone, system audio and the second input are being captured',
    );
    expect(describeCapture([])).toBe('Audio is being captured');
  });

  it('titles the notice after the most important run', () => {
    expect(runTitle({ ...capture, interview: true, duplex: true })).toBe('Your interview is still running');
    expect(runTitle({ ...capture, duplex: true })).toBe('The Live interviewer is still running');
    expect(runTitle({ ...capture, training: true })).toBe('A training session is still running');
    expect(runTitle({ ...capture, transcription: true })).toBe('Listening is still running');
    expect(runTitle(capture)).toBe('Audio capture is still running');
  });

  it('formats how long nothing happened', () => {
    expect(formatIdle(45_000)).toBe('45 s');
    expect(formatIdle(180_000)).toBe('3 min');
    expect(formatIdle(270_000)).toBe('4 min 30 s');
  });
});

describe('signals', () => {
  it('counts only lines with words as input, not noise', () => {
    expect(isMeaningfulLine('Tell me about yourself')).toBe(true);
    expect(isMeaningfulLine('Grüße')).toBe(true);
    expect(isMeaningfulLine('42')).toBe(true);
    expect(isMeaningfulLine('...')).toBe(false);
    expect(isMeaningfulLine('  ')).toBe(false);
    expect(isMeaningfulLine('')).toBe(false);
    expect(isMeaningfulLine(null)).toBe(false);
  });

  it('changes the run key whenever a run starts or stops, not when an answer streams', () => {
    expect(runsKey(capture)).not.toBe(runsKey(NO_RUNS));
    expect(runsKey({ ...capture, duplex: true })).not.toBe(runsKey(capture));
    expect(runsKey({ ...capture, answering: true })).toBe(runsKey(capture));
  });

  it('knows when anything runs', () => {
    expect(anyRunning(NO_RUNS)).toBe(false);
    for (const key of ['audio', 'transcription', 'interview', 'duplex', 'training'] as const) {
      expect(anyRunning({ ...NO_RUNS, [key]: true })).toBe(true);
    }
  });

  it('reads the idle window, defaulting to three minutes', () => {
    expect(idleWindowMs(null)).toBe(180_000);
    expect(idleWindowMs(Number.NaN)).toBe(180_000);
    expect(idleWindowMs(0)).toBe(180_000);
    expect(idleWindowMs(5)).toBe(300_000);
  });
});

describe('the start safeguard', () => {
  it('lists an older run that a new interview would stack on', () => {
    expect(runsBlockingInterview({ ...NO_RUNS, duplex: true })).toEqual(['Live interviewer is running']);
    expect(runsBlockingInterview(capture)).toEqual(['Microphone and system audio are being captured']);
  });

  it('lets an interview start when nothing is running', () => {
    expect(runsBlockingInterview(NO_RUNS)).toEqual([]);
  });
});

describe('starting an interview over leftovers', () => {
  it('stops capture or listening left on by an earlier session without asking', () => {
    expect(onlyLeftovers(capture)).toBe(true);
    expect(onlyLeftovers({ ...NO_RUNS, transcription: true })).toBe(true);
  });

  it('still asks when a real session is running', () => {
    expect(onlyLeftovers({ ...capture, interview: true })).toBe(false);
    expect(onlyLeftovers({ ...capture, duplex: true })).toBe(false);
    expect(onlyLeftovers({ ...NO_RUNS, training: true })).toBe(false);
    expect(onlyLeftovers({ ...capture, answering: true })).toBe(false);
  });

  it('has nothing to stop when nothing runs', () => {
    expect(onlyLeftovers(NO_RUNS)).toBe(false);
  });
});