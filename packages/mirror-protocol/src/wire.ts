/**
 * The mirror wire protocol, version 1.
 *
 * `src-tauri/src/bridge/protocol.rs` is the authority for these shapes; this
 * file mirrors it, and `fixtures.test.ts` fails the build if the two disagree.
 *
 * Two rules shape everything here:
 *
 * * **Only what the overlays already display crosses the wire.** Provider
 *   names, model ids and latency numbers are operator telemetry. They are
 *   rendered on the desktop and stripped here, because a mirrored display has
 *   no use for them and they would leak the routing configuration onto a second
 *   device.
 * * **A snapshot is frames, not derived state.** The answer-block lifecycle has
 *   asymmetries that are easy to get subtly wrong (a grounded start never
 *   creates a block; an error does). Implementing them a second time in Rust to
 *   build snapshots would be implementing them a second time. Instead the
 *   server replays the frames that are still relevant and the client folds them
 *   with the same reducer it uses live.
 */

import type {
  AnswerDelta,
  AnswerMode,
  AnswerVariant,
  AudioSource,
  SessionState,
  TranscriptPartial,
  TranscriptSegment,
} from './domain.ts';

export const PROTOCOL_VERSION = 1;

/** The default port the desktop bridge listens on. Clear of the OAuth loopback. */
export const DEFAULT_BRIDGE_PORT = 7850;

/** How many frames the server keeps for replay after a reconnect. */
export const REPLAY_RING = 512;

/** Heartbeat interval and the silence after which a peer is considered gone. */
export const HEARTBEAT_MS = 10_000;
export const DEAD_PEER_MS = 30_000;

// --- payloads -------------------------------------------------------------------

export interface HelloPayload {
  /** Identifies one run of the server. A change means sequence numbers reset. */
  runId: string;
  appVersion: string;
  protocol: number;
  /** What the desktop calls this phone, so the phone can confirm it paired. */
  deviceLabel: string;
  /** False when the compliance gate refuses `MirrorSession`. */
  mirroringAllowed: boolean;
  deniedReason: string | null;
}

/**
 * Everything needed to rebuild the view from nothing.
 *
 * The frames are ordered as they must be folded, and carry no `snapshot` of
 * their own, so folding is the ordinary live path.
 */
export interface SnapshotPayload {
  frames: MirrorFrame[];
}

/** `SttStatusEvent` with provider and model removed. */
export interface SttStatusPayload {
  source: AudioSource;
  state: SessionState;
  message: string | null;
}

/**
 * The two fields of `VersionedState` the ticker reads, plus the two the mobile
 * status bar shows. The other ~16 belong to the main window and are not sent.
 */
export interface SessionStatePayload {
  version: number;
  currentSpeaker: string | null;
  interviewerCount: number;
  questionStatus: string;
  activeQuestion: string | null;
}

/** `AnswerStarted` with provider and model removed. */
export interface AnswerStartedPayload {
  version: number;
  variant: AnswerVariant;
  question: string;
  answerMode: AnswerMode;
  grounded: boolean;
}

/** `AnswerDone` with the timings removed. */
export interface AnswerDonePayload {
  version: number;
  variant: AnswerVariant;
  text: string;
}

export interface AnswerErrorPayload {
  version: number;
  variant: AnswerVariant;
  message: string;
}

export type ByeReason =
  | 'shutdown'
  | 'revoked'
  | 'not_authorised'
  | 'session_ended'
  | 'replaced';

export interface ByePayload {
  reason: ByeReason;
}

// --- envelope -------------------------------------------------------------------

interface Frame<T extends string, P> {
  /** Protocol version. A client that does not know it must refuse to render. */
  v: number;
  /** Monotonic within a run. Resets to 0 when `runId` changes. */
  seq: number;
  t: T;
  /** Server clock, milliseconds. Display only; never used for ordering. */
  ts: number;
  p: P;
}

export type HelloFrame = Frame<'hello', HelloPayload>;
export type SnapshotFrame = Frame<'snapshot', SnapshotPayload>;
export type SttPartialFrame = Frame<'stt.partial', TranscriptPartial>;
export type SttFinalFrame = Frame<'stt.final', TranscriptSegment>;
export type SttAttributionFrame = Frame<'stt.attribution', TranscriptSegment>;
export type SttStatusFrame = Frame<'stt.status', SttStatusPayload>;
export type SessionStateFrame = Frame<'session.state', SessionStatePayload>;
export type AnswerStartedFrame = Frame<'answer.started', AnswerStartedPayload>;
export type AnswerDeltaFrame = Frame<'answer.delta', AnswerDelta>;
export type AnswerDoneFrame = Frame<'answer.done', AnswerDonePayload>;
export type AnswerErrorFrame = Frame<'answer.error', AnswerErrorPayload>;
export type ByeFrame = Frame<'bye', ByePayload>;
export type PingFrame = Frame<'ping', Record<string, never>>;
export type PongFrame = Frame<'pong', Record<string, never>>;

/**
 * Frames that carry view content.
 *
 * Separated from the union below because a snapshot contains exactly these —
 * it cannot contain a `hello`, a nested `snapshot`, or a heartbeat.
 */
export type MirrorFrame =
  | SttPartialFrame
  | SttFinalFrame
  | SttAttributionFrame
  | SttStatusFrame
  | SessionStateFrame
  | AnswerStartedFrame
  | AnswerDeltaFrame
  | AnswerDoneFrame
  | AnswerErrorFrame;

export type AnyFrame =
  | HelloFrame
  | SnapshotFrame
  | MirrorFrame
  | ByeFrame
  | PingFrame
  | PongFrame;

export type FrameType = AnyFrame['t'];

// --- parsing --------------------------------------------------------------------

const MIRROR_FRAME_TYPES = new Set<string>([
  'stt.partial',
  'stt.final',
  'stt.attribution',
  'stt.status',
  'session.state',
  'answer.started',
  'answer.delta',
  'answer.done',
  'answer.error',
]);

const FRAME_TYPES = new Set<string>([
  ...MIRROR_FRAME_TYPES,
  'hello',
  'snapshot',
  'bye',
  'ping',
  'pong',
]);

export function isMirrorFrame(frame: AnyFrame): frame is MirrorFrame {
  return MIRROR_FRAME_TYPES.has(frame.t);
}

/**
 * Read one frame off the wire.
 *
 * Returns `null` rather than throwing, and the caller drops the frame. A phone
 * that has fallen behind a desktop upgrade will meet frame types it does not
 * know; refusing to render at all would be a worse failure than skipping one.
 * A version mismatch is the exception — that is checked before connecting.
 */
export function parseFrame(raw: string): AnyFrame | null {
  let value: unknown;
  try {
    value = JSON.parse(raw);
  } catch {
    return null;
  }
  if (typeof value !== 'object' || value === null) return null;

  const candidate = value as Partial<AnyFrame>;
  if (typeof candidate.v !== 'number') return null;
  if (typeof candidate.seq !== 'number') return null;
  if (typeof candidate.ts !== 'number') return null;
  if (typeof candidate.t !== 'string' || !FRAME_TYPES.has(candidate.t)) return null;
  if (typeof candidate.p !== 'object' || candidate.p === null) return null;

  return value as AnyFrame;
}
