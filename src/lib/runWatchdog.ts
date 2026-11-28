/**
 * The run watchdog: notices that something is still running while nothing is
 * happening, and says so.
 *
 * A capture left on after an interview, a Live interviewer nobody is answering,
 * a training session whose microphone only hears the fan: each one keeps
 * listening and keeps a meter running. "Nothing is happening" means no
 * committed transcript line from any source and no question or answer activity
 * for a whole idle window. An answer that is still streaming, or the Live
 * interviewer's agents talking, is activity, never idleness.
 *
 * Pure on purpose. The hook (`useRunWatchdog`) gathers the signals; every
 * decision about what to show is made here, where a test can reach it.
 */

import type { AudioSource } from './types';

/** Three minutes without anything heard or answered. */
export const DEFAULT_IDLE_MS = 3 * 60_000;

/** Everything that can be left running, as the backend reads it in one go. */
export interface ActiveRuns {
  /** Audio capture: Devices "Start capture", or opened by anything above it. */
  audio: boolean;
  /** The sources actually capturing. */
  sources: AudioSource[];
  /** Realtime transcription: overlay "Start listening". */
  transcription: boolean;
  /** The interview (understanding, or GPT-Live answering it). */
  interview: boolean;
  /** The Live interviewer training duplex. */
  duplex: boolean;
  /** A training session. */
  training: boolean;
  /** An answer is being written right now. */
  answering: boolean;
}

export const NO_RUNS: ActiveRuns = {
  audio: false,
  sources: [],
  transcription: false,
  interview: false,
  duplex: false,
  training: false,
  answering: false,
};

/** What the dialog and the ticker say. Mirrors `IdleRunNotice` in ipc.rs. */
export interface IdleRunNotice {
  title: string;
  /** One line per thing that is running. */
  running: string[];
  /** How long nothing has happened. */
  idleMs: number;
}

export interface WatchdogInput {
  runs: ActiveRuns;
  /** When anything relevant last happened (or the run began), in ms. */
  lastActivityAt: number;
  /** An answer is streaming, as far as the events say. */
  answerStreaming: boolean;
  /** When the Live interviewer's agents last spoke, or null. */
  agentsSpokeAt: number | null;
  /** "Keep running" was chosen; quiet until this moment. */
  snoozedUntil: number | null;
  now: number;
  idleMs: number;
}

export interface WatchdogDecision {
  show: boolean;
  notice: IdleRunNotice | null;
}

/** Agents count as talking for this long after their last fragment. */
export const AGENTS_TALKING_MS = 8_000;

/** Whether anything at all is running that the watchdog guards. */
export function anyRunning(runs: ActiveRuns): boolean {
  return runs.audio || runs.transcription || runs.interview || runs.duplex || runs.training;
}

/**
 * A key that changes whenever a run starts or stops, so the hook can treat a
 * change in what is running as a fresh start of the idle clock.
 */
export function runsKey(runs: ActiveRuns): string {
  return [runs.audio, runs.transcription, runs.interview, runs.duplex, runs.training]
    .map((on) => (on ? '1' : '0'))
    .join('');
}

/**
 * Whether a committed transcript line is something somebody said.
 *
 * Noise sometimes commits as a line of punctuation or an empty string; that
 * is the microphone hearing the room, not input.
 */
export function isMeaningfulLine(text: string | null | undefined): boolean {
  return !!text && /[\p{L}\p{N}]/u.test(text);
}

/** Decide whether the "still running" notice should be on screen. */
export function decideWatchdog(input: WatchdogInput): WatchdogDecision {
  const hidden: WatchdogDecision = { show: false, notice: null };
  const { runs, now } = input;

  if (!anyRunning(runs)) return hidden;
  // Something is being said or written right now: that is the opposite of idle.
  if (runs.answering || input.answerStreaming) return hidden;
  if (input.agentsSpokeAt !== null && now - input.agentsSpokeAt < AGENTS_TALKING_MS) return hidden;
  if (input.snoozedUntil !== null && now < input.snoozedUntil) return hidden;

  const idle = now - input.lastActivityAt;
  if (idle < input.idleMs) return hidden;

  return { show: true, notice: describeIdleRun(runs, idle) };
}

/** The notice for what is running, idle for `idleMs`. */
export function describeIdleRun(runs: ActiveRuns, idleMs: number): IdleRunNotice {
  return { title: runTitle(runs), running: describeRuns(runs), idleMs };
}

/** The heading: the most important thing that is running. */
export function runTitle(runs: ActiveRuns): string {
  if (runs.interview) return 'Your interview is still running';
  if (runs.duplex) return 'The Live interviewer is still running';
  if (runs.training) return 'A training session is still running';
  if (runs.transcription) return 'Listening is still running';
  return 'Audio capture is still running';
}

/** One plain line per thing that is running, most important first. */
export function describeRuns(runs: ActiveRuns): string[] {
  const lines: string[] = [];
  if (runs.interview) lines.push('An interview session is running');
  if (runs.duplex) lines.push('Live interviewer is running');
  if (runs.training) lines.push('A training session is running');
  if (runs.transcription) lines.push('Speech is being transcribed');
  if (runs.audio) lines.push(describeCapture(runs.sources));
  return lines;
}

const SOURCE_NAMES: Record<AudioSource, string> = {
  microphone: 'Microphone',
  system: 'system audio',
  aux: 'the second input',
};

/** "Microphone and system audio are being captured", and its variants. */
export function describeCapture(sources: readonly AudioSource[]): string {
  const order: AudioSource[] = ['microphone', 'system', 'aux'];
  const names = order.filter((source) => sources.includes(source)).map((s) => SOURCE_NAMES[s]);
  if (names.length === 0) return 'Audio is being captured';

  const capitalised = names.map((name, index) =>
    index === 0 ? name.charAt(0).toUpperCase() + name.slice(1) : name,
  );
  const joined =
    capitalised.length === 1
      ? capitalised[0]
      : `${capitalised.slice(0, -1).join(', ')} and ${capitalised[capitalised.length - 1]}`;
  return `${joined} ${names.length === 1 ? 'is' : 'are'} being captured`;
}

/** "3 min", "4 min 30 s", "45 s". */
export function formatIdle(ms: number): string {
  const total = Math.max(0, Math.round(ms / 1000));
  if (total < 60) return `${total} s`;
  const minutes = Math.floor(total / 60);
  const seconds = total % 60;
  return seconds === 0 ? `${minutes} min` : `${minutes} min ${seconds} s`;
}

/**
 * What would be stacked under a new interview.
 *
 * Starting an interview while a training duplex, a training session or a
 * capture is still up used to either fail or quietly run both. The start
 * safeguard asks first; this says what it would be asking about. An interview
 * already running is included too: a second Start must not stack on it.
 */
export function runsBlockingInterview(runs: ActiveRuns): string[] {
  return anyRunning(runs) ? describeRuns(runs) : [];
}

/**
 * Whether everything running is a leftover rather than a session: audio
 * capture or listening that an earlier session left on, with no interview,
 * Live interviewer, training or answer behind it. Starting an interview stops
 * these quietly instead of asking — there is nothing of the person's to lose,
 * and "already running" for a run nobody started is a dialog people learn to
 * click through.
 */
export function onlyLeftovers(runs: ActiveRuns): boolean {
  return (
    anyRunning(runs) && !runs.interview && !runs.duplex && !runs.training && !runs.answering
  );
}

/** Read the configured idle window, falling back to the default. */
export function idleWindowMs(minutes: number | null | undefined): number {
  if (typeof minutes !== 'number' || !Number.isFinite(minutes) || minutes <= 0) {
    return DEFAULT_IDLE_MS;
  }
  return Math.round(minutes * 60_000);
}
