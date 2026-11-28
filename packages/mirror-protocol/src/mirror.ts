/**
 * The whole mirrored view, as a fold over wire frames.
 *
 * This is the single entry point the Android app uses. It exists so that the
 * phone's correctness is a property of `ticker.ts` and `answers.ts` — the same
 * modules the desktop overlays use — rather than of a second hand-written
 * event handler that happens to agree with them today.
 *
 * The discipline that makes a mirror trustworthy over a flaky network: never
 * render across a gap you cannot prove is contiguous. A snapshot therefore
 * *replaces* the view rather than merging into it, and a sequence gap is
 * reported to the caller so it can ask for one.
 */

import type { AnswerBlock } from './answers.ts';
import { onDelta, onDone, onError, onStarted } from './answers.ts';
import {
  EMPTY_TICKER,
  onAttributionCorrection,
  onFinal,
  onPartial,
  onSessionState,
  onStatus,
} from './ticker.ts';
import type { TickerState } from './ticker.ts';
import { isMirrorFrame, type AnyFrame, type ByeReason, type MirrorFrame } from './wire.ts';

export interface MirrorState {
  ticker: TickerState;
  answers: AnswerBlock[];
  /** Identifies the server run. A change means sequence numbers restarted. */
  runId: string | null;
  /** The newest sequence number folded, for reconnecting with `?since=`. */
  lastSeq: number | null;
  /** False when the desktop's compliance gate refuses to mirror this session. */
  mirroringAllowed: boolean;
  deniedReason: string | null;
  /** Set when the server said goodbye, with its reason. */
  bye: ByeReason | null;
}

export const EMPTY_MIRROR: MirrorState = {
  ticker: EMPTY_TICKER,
  answers: [],
  runId: null,
  lastSeq: null,
  mirroringAllowed: false,
  deniedReason: null,
  bye: null,
};

/**
 * Would folding this frame skip one?
 *
 * True when the frame is not the immediate successor of the last one folded, or
 * when it belongs to a different run. Either way the view cannot be trusted and
 * the caller must reconnect for a snapshot.
 *
 * `hello` and `snapshot` are exempt: they are how a run begins or is rebuilt.
 */
export function hasGap(state: MirrorState, frame: AnyFrame): boolean {
  // `bye` is exempt for a different reason than the other two. A greeting and a
  // snapshot are exempt because they *describe* the stream rather than extend
  // it. A goodbye is exempt because it *ends* it: there is nothing after it for
  // a hole to be in, so "out of sequence" is not a meaningful thing to say
  // about one.
  //
  // Getting this wrong is not cosmetic. A goodbye misread as a gap makes the
  // client reconnect — straight back into the state it was just told to leave,
  // where it is greeted and dismissed again. On a session the desktop has not
  // authorised, that is a refusal screen flickering twice a second, forever.
  if (frame.t === 'hello' || frame.t === 'snapshot' || frame.t === 'bye') return false;
  if (state.lastSeq === null) return true;
  return frame.seq !== state.lastSeq + 1;
}

function foldMirrorFrame(state: MirrorState, frame: MirrorFrame): MirrorState {
  switch (frame.t) {
    case 'stt.partial':
      return { ...state, ticker: onPartial(state.ticker, frame.p) };
    case 'stt.final':
      return { ...state, ticker: onFinal(state.ticker, frame.p) };
    case 'stt.attribution':
      return { ...state, ticker: onAttributionCorrection(state.ticker, frame.p) };
    case 'stt.status':
      return { ...state, ticker: onStatus(state.ticker, frame.p) };
    case 'session.state':
      return { ...state, ticker: onSessionState(state.ticker, frame.p) };
    case 'answer.started':
      return {
        ...state,
        answers: onStarted(state.answers, { ...frame.p, model: '' }),
      };
    case 'answer.delta':
      return {
        ...state,
        answers: onDelta(state.answers, {
          version: frame.p.version,
          variant: frame.p.variant ?? 'original',
          text: frame.p.text,
        }),
      };
    case 'answer.done':
      return {
        ...state,
        answers: onDone(state.answers, { ...frame.p, totalMs: null }),
      };
    case 'answer.error':
      return { ...state, answers: onError(state.answers, frame.p) };
  }
}

/**
 * Fold one frame into the view.
 *
 * Sequence numbers are tracked for every frame including heartbeats, because
 * the server assigns them to everything it sends and a client that skipped
 * counting them would compute the wrong `?since=` after a drop.
 */
export function foldFrame(state: MirrorState, frame: AnyFrame): MirrorState {
  if (frame.t === 'hello') {
    // A new run invalidates everything held from the previous one.
    const sameRun = state.runId === frame.p.runId;
    return {
      // `lastSeq` is deliberately not set from the greeting. Its envelope
      // carries a sentinel `0` rather than a position in the stream — the
      // greeting is sent before the server decides what to send next, so it
      // cannot have one. Folding that 0 in makes every following frame look
      // discontinuous, which is how a goodbye came to be read as a gap.
      //
      // The spread above already carries the right value: the previous
      // `lastSeq` when the run is unchanged, and `null` when it is not,
      // because a new run restarts the numbering.
      ...(sameRun ? state : EMPTY_MIRROR),
      runId: frame.p.runId,
      mirroringAllowed: frame.p.mirroringAllowed,
      deniedReason: frame.p.deniedReason,
      bye: null,
    };
  }

  if (frame.t === 'snapshot') {
    // Replace, never merge. The point of a snapshot is that whatever was on
    // screen could not be proved current.
    let rebuilt: MirrorState = {
      ...state,
      ticker: EMPTY_TICKER,
      answers: [],
      lastSeq: frame.seq,
      bye: null,
    };
    for (const inner of frame.p.frames) {
      rebuilt = foldMirrorFrame(rebuilt, inner);
    }
    return rebuilt;
  }

  if (frame.t === 'bye') {
    return { ...state, lastSeq: frame.seq, bye: frame.p.reason };
  }

  if (frame.t === 'ping' || frame.t === 'pong') {
    return { ...state, lastSeq: frame.seq };
  }

  if (!isMirrorFrame(frame)) return state;
  return { ...foldMirrorFrame(state, frame), lastSeq: frame.seq };
}

/** Fold a run of frames in order. */
export function foldFrames(state: MirrorState, frames: readonly AnyFrame[]): MirrorState {
  return frames.reduce(foldFrame, state);
}
