/**
 * The ticker's state, as a fold over transcription events.
 *
 * Lifted out of `src/windows/Ticker.tsx` so the Android mirror runs the same
 * code rather than a second implementation of it. The rules that matter are
 * small and easy to get subtly wrong:
 *
 * * A partial carries the whole line currently being spoken, not a delta. It is
 *   drawn after the settled tail and never advances it.
 * * A final supersedes the partial it came from: it joins the settled tail, and
 *   the line then waits for whatever is said next.
 * * A dead or reconnecting socket clears its source's line. A sentence frozen
 *   mid-word looks exactly like a sentence still being spoken.
 */

import {
  clearsTheLine,
  sessionStateLabel,
  type AudioSource,
  type SessionState,
  type TranscriptAttributionFields,
  type TranscriptPartial,
  type TranscriptSegment,
} from './domain.ts';

/**
 * How much of the conversation the single line keeps behind the live words.
 *
 * Enough to read back a lost clause, short enough that scrolling to the newest
 * words stays instant. The expanded panel holds the full history.
 */
export const SPOKEN_TAIL = 600;

/** Committed lines kept for the expanded view. */
export const HISTORY = 60;

export interface Line extends TranscriptAttributionFields {
  /** Present only when the displayed turn is a committed segment. */
  segmentId?: number;
  source: AudioSource;
  /** What is drawn: the settled tail with the live sentence after it. */
  text: string;
  /** Sentences already committed. The live partial is appended to this. */
  settled: string;
}

/** Who is in the room, as understanding currently reads it. */
export interface Room {
  speaker: string | null;
  interviewers: number;
}

export interface TickerState {
  line: Line | null;
  history: TranscriptSegment[];
  states: Partial<Record<AudioSource, SessionState>>;
  room: Room;
}

export const EMPTY_TICKER: TickerState = {
  line: null,
  history: [],
  states: {},
  room: { speaker: null, interviewers: 0 },
};

/** Join two pieces of speech without doubling or losing the space between. */
export function joinSpoken(settled: string, next: string): string {
  const left = settled.trimEnd();
  const right = next.trimStart();
  if (!left) return right;
  if (!right) return left;
  return `${left} ${right}`;
}

/**
 * Keep the end of the tail, cut at a word boundary.
 *
 * Cutting mid-word would put half a word at the left edge, which reads as a
 * transcription error rather than a scroll position.
 */
export function trimToTail(spoken: string): string {
  if (spoken.length <= SPOKEN_TAIL) return spoken;
  const cut = spoken.slice(spoken.length - SPOKEN_TAIL);
  const boundary = cut.indexOf(' ');
  return boundary === -1 ? cut : cut.slice(boundary + 1);
}

// --- transitions ----------------------------------------------------------------

export function onPartial(
  state: TickerState,
  partial: Pick<TranscriptPartial, 'source' | 'text'> & TranscriptAttributionFields,
): TickerState {
  const settled = state.line?.settled ?? '';
  const attribution = {
    ...(partial.speaker ? { speaker: partial.speaker } : {}),
    ...(partial.overlapGroup !== undefined ? { overlapGroup: partial.overlapGroup } : {}),
    ...(partial.attributionPending !== undefined
      ? { attributionPending: partial.attributionPending }
      : {}),
    ...(partial.attributionRevision !== undefined
      ? { attributionRevision: partial.attributionRevision }
      : {}),
  };
  return {
    ...state,
    line: {
      source: partial.source,
      text: joinSpoken(settled, partial.text),
      settled,
      ...attribution,
    },
  };
}

export function onFinal(state: TickerState, segment: TranscriptSegment): TickerState {
  const settled = trimToTail(joinSpoken(state.line?.settled ?? '', segment.text));
  const attribution = {
    ...(segment.speaker ? { speaker: segment.speaker } : {}),
    ...(segment.overlapGroup !== undefined ? { overlapGroup: segment.overlapGroup } : {}),
    ...(segment.attributionPending !== undefined
      ? { attributionPending: segment.attributionPending }
      : {}),
    ...(segment.attributionRevision !== undefined
      ? { attributionRevision: segment.attributionRevision }
      : {}),
  };
  return {
    ...state,
    line: { source: segment.source, text: settled, settled, segmentId: segment.id, ...attribution },
    history: [...state.history, segment].slice(-HISTORY),
  };
}

/** Replace identity metadata without replaying or duplicating transcript text. */
export function onAttributionCorrection(
  state: TickerState,
  segment: TranscriptSegment,
): TickerState {
  const existing = state.history.find((item) => item.id === segment.id);
  if (!existing || (segment.attributionRevision ?? 0) <= (existing.attributionRevision ?? 0)) {
    return state;
  }
  // Correct the collapsed final too, but never relabel a newer live partial.
  const line = state.line?.segmentId === segment.id
    ? {
        source: state.line.source,
        text: state.line.text,
        settled: state.line.settled,
        segmentId: segment.id,
        ...(segment.speaker ? { speaker: segment.speaker } : {}),
        ...(segment.overlapGroup !== undefined ? { overlapGroup: segment.overlapGroup } : {}),
        ...(segment.attributionPending !== undefined
          ? { attributionPending: segment.attributionPending } : {}),
        attributionRevision: segment.attributionRevision ?? 0,
      }
    : state.line;
  return {
    ...state,
    line,
    history: state.history.map((existing) => (existing.id === segment.id ? segment : existing)),
  };
}

export function onStatus(
  state: TickerState,
  status: { source: AudioSource; state: SessionState },
): TickerState {
  const states = { ...state.states, [status.source]: status.state };
  // Half-recognised words from a dead socket are not current.
  const line =
    clearsTheLine(status.state) && state.line?.source === status.source ? null : state.line;
  return { ...state, states, line };
}

export function onSessionState(
  state: TickerState,
  reading: { currentSpeaker: string | null; interviewerCount: number },
): TickerState {
  return {
    ...state,
    room: {
      speaker: reading.currentSpeaker ?? state.room.speaker,
      // Never counts back down: an interviewer who has stopped talking is
      // still in the room, and a flickering count is worse than none.
      interviewers: Math.max(state.room.interviewers, reading.interviewerCount),
    },
  };
}

// --- presentation ---------------------------------------------------------------

export interface Status {
  label: string;
  detail: string;
  tone: 'normal' | 'bad';
}

/** One honest sentence about what the transcription sessions are doing. */
export function summarise(states: Partial<Record<AudioSource, SessionState>>): Status {
  const values = Object.values(states).filter((state): state is SessionState => Boolean(state));

  if (values.length === 0) {
    return {
      label: 'idle',
      detail: 'Not listening. Press Start interview in the main window.',
      tone: 'normal',
    };
  }
  if (values.includes('ready')) {
    return { label: 'listening', detail: 'Listening…', tone: 'normal' };
  }
  if (values.includes('connecting') || values.includes('reconnecting')) {
    return {
      label: sessionStateLabel(values.includes('connecting') ? 'connecting' : 'reconnecting'),
      detail: 'Connecting to the transcription provider…',
      tone: 'normal',
    };
  }
  if (values.includes('failed')) {
    return {
      label: 'failed',
      detail: 'Transcription failed — see the main window for the reason.',
      tone: 'bad',
    };
  }
  return { label: 'stopped', detail: 'Transcription stopped.', tone: 'normal' };
}
