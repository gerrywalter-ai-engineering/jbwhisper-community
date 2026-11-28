/**
 * The interview session as one thing.
 *
 * The backend has always cascaded — starting understanding starts transcription,
 * which starts capture — but the UI used to expose three equal-looking start
 * buttons, so pressing the first one gave you a system that reported itself as
 * running while doing nothing at all. That is the failure this hook exists to
 * remove: one lifecycle, started and stopped as a unit.
 *
 * The individual engines are still controllable; they live in the diagnostics
 * section now, for deliberately running capture without spending transcription
 * credits.
 */

import { useCallback, useEffect, useRef, useState } from 'react';

import { api, describeError } from './ipc';
import type { SessionSummary } from './types';

/** How far the loop has actually come up. */
export interface SessionStages {
  audio: boolean;
  transcription: boolean;
  understanding: boolean;
}

/**
 * Why a stage that is running might still not be doing anything.
 *
 * "Started" and "working" are different, and the chain used to show only the
 * first — so a transcription manager whose sockets were all failing looked
 * identical to one producing text.
 */
export interface SessionHealth {
  /** A transcription session has actually reached `ready`. */
  transcriptionReady: boolean;
  /** Committed transcript segments so far. Zero for a while is normal. */
  segments: number;
  /** Readings the conversation model has produced. */
  readings: number;
  /**
   * Answers actually generated.
   *
   * The Answer lamp used to read `segments`, so it lit up and counted as soon
   * as anybody said anything — including when the answer path had produced
   * nothing at all and could not. A stage lamp that reports a different stage
   * is worse than a dark one: it sends you looking anywhere but at the fault.
   */
  answers: number;
  /** An answer is being written right now. */
  answering: boolean;
  /** The last thing that went wrong, from whichever engine reported it. */
  problem: string | null;
}

export interface Session {
  /** True once every stage is up. */
  running: boolean;
  /** True while any stage is up — including a half-started one. */
  partial: boolean;
  stages: SessionStages;
  health: SessionHealth;
  busy: boolean;
  start: () => void;
  stop: () => void;
  /**
   * The interview that just finished, once, so it can be offered to the vault.
   *
   * Read before the engines are stopped: the session is closed on the way down
   * and there would be nothing to describe afterwards.
   */
  finished: SessionSummary | null;
  dismissFinished: () => void;
  /**
   * Read the interview about to end, so it can be offered to the vault, when
   * something other than `stop` is about to end it (stopping every run).
   */
  captureFinished: () => Promise<void>;
  /** Re-read the stage states now. */
  refresh: () => void;
}

/** How often the stages are re-read while anything is running. */
const POLL_MS = 1_000;

export function useSession(onError: (message: string | null) => void): Session {
  const [stages, setStages] = useState<SessionStages>({
    audio: false,
    transcription: false,
    understanding: false,
  });
  const [busy, setBusy] = useState(false);
  const [finished, setFinished] = useState<SessionSummary | null>(null);
  const [health, setHealth] = useState<SessionHealth>({
    transcriptionReady: false,
    segments: 0,
    readings: 0,
    answers: 0,
    answering: false,
    problem: null,
  });

  const refresh = useCallback(() => {
    void Promise.all([
      api.audioTelemetry().catch(() => null),
      api.transcriptionTelemetry().catch(() => null),
      api.conversationTelemetry().catch(() => null),
      api.answerTelemetry().catch(() => null),
    ]).then(([audio, transcription, understanding, answering]) => {
      setStages({
        audio: audio?.running ?? false,
        transcription: transcription?.running ?? false,
        understanding: understanding?.running ?? false,
      });

      const sources = transcription?.sources ?? [];
      setHealth({
        // Running is not the same as connected. A manager whose every socket
        // failed reports `running` exactly like a healthy one.
        transcriptionReady: sources.some((source) => source.state === 'ready'),
        segments: transcription?.segments ?? 0,
        readings: understanding?.evaluations ?? 0,
        answers: answering?.answers ?? 0,
        answering: answering?.generating ?? false,
        problem:
          understanding?.lastError ??
          // The answer path reports its own failures; without this a provider
          // error during generation was invisible on the strip.
          answering?.lastError ??
          sources.find((source) => source.message)?.message ??
          null,
      });
    });
  }, []);

  useEffect(refresh, [refresh]);

  const anyRunning = stages.audio || stages.transcription || stages.understanding;

  const pollRef = useRef<number | null>(null);
  useEffect(() => {
    if (!anyRunning) {
      if (pollRef.current !== null) window.clearInterval(pollRef.current);
      pollRef.current = null;
      return;
    }

    pollRef.current = window.setInterval(refresh, POLL_MS);
    return () => {
      if (pollRef.current !== null) window.clearInterval(pollRef.current);
      pollRef.current = null;
    };
  }, [anyRunning, refresh]);

  const start = useCallback(() => {
    setBusy(true);
    onError(null);

    // One call: the backend starts transcription and capture beneath it.
    api
      .startConversation()
      .catch((raw: unknown) => onError(describeError(raw)))
      .finally(() => {
        setBusy(false);
        refresh();
      });
  }, [onError, refresh]);

  const captureFinished = useCallback(
    () =>
      api
        .currentSession()
        .then((session) => setFinished(session?.worthSaving ? session : null))
        .catch(() => setFinished(null)),
    [],
  );

  const stop = useCallback(() => {
    setBusy(true);
    onError(null);

    // Asked for before anything is torn down. Stopping closes the session, and
    // there would be nothing left to describe.
    void api
      .currentSession()
      .then((session) => {
        // Somebody who pressed start and stop has nothing worth filing, and
        // offering it would train them to dismiss the dialog.
        setFinished(session?.worthSaving ? session : null);
      })
      .catch(() => setFinished(null));

    // Top down, so nothing is left reading a transcript that stopped growing.
    // Each is awaited rather than fired together: stopping capture first would
    // leave the transcription sockets uploading silence.
    void api
      .stopConversation()
      .then(() => api.stopTranscription())
      .then(() => api.stopAudio())
      .catch((raw: unknown) => onError(describeError(raw)))
      .finally(() => {
        setBusy(false);
        refresh();
      });
  }, [onError, refresh]);

  return {
    running: stages.audio && stages.transcription && stages.understanding,
    partial: anyRunning,
    stages,
    health,
    busy,
    start,
    stop,
    refresh,
    captureFinished,
    finished,
    dismissFinished: () => setFinished(null),
  };
}
