/**
 * Watches for a run left running with nothing happening, for the main window.
 *
 * Gathers the signals — what is running (one backend read, polled), and the
 * events that mean somebody said or answered something — and hands them to
 * `decideWatchdog`, which makes every decision. When the notice appears the
 * backend brings the main window forward and the ticker shows it too; when it
 * goes (activity, a stop, a snooze) both are cleared.
 */

import { useCallback, useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';

import {
  ANSWER_DELTA_EVENT,
  ANSWER_DONE_EVENT,
  ANSWER_ERROR_EVENT,
  ANSWER_STARTED_EVENT,
  CONVERSATION_STATE_EVENT,
  LIVE_TRANSCRIPT_EVENT,
  RUN_SNOOZED_EVENT,
  STT_FINAL_EVENT,
  TRAINING_PAIR_EVENT,
  api,
  describeError,
} from './ipc';
import {
  NO_RUNS,
  anyRunning,
  decideWatchdog,
  idleWindowMs,
  isMeaningfulLine,
  runsKey,
  type ActiveRuns,
  type IdleRunNotice,
} from './runWatchdog';
import type { TranscriptSegment, VersionedState } from './types';

/** How often what is running is re-read, and the decision re-made. */
const POLL_MS = 2_000;

/** Where an idle window other than three minutes can be set, in minutes. */
export const IDLE_MINUTES_KEY = 'jbwhisper.runWatchdog.idleMinutes';

function storedIdleMs(): number {
  try {
    const raw = window.localStorage.getItem(IDLE_MINUTES_KEY);
    return idleWindowMs(raw === null ? null : Number(raw));
  } catch {
    return idleWindowMs(null);
  }
}

export interface RunWatchdog {
  /** What is running, as last read. */
  runs: ActiveRuns;
  /** The idle notice, while it should be on screen. */
  notice: IdleRunNotice | null;
  /** Stopping everything is in progress. */
  stopping: boolean;
  error: string | null;
  /** Stop everything that is running. Resolves once the backend is done. */
  stopAll: () => Promise<boolean>;
  /** "Keep running": quiet for another idle window. */
  keepRunning: () => void;
  /** Re-read what is running now. */
  refresh: () => Promise<ActiveRuns>;
}

export function useRunWatchdog(options: {
  /** Called before anything is stopped (the interview summary must be read first). */
  beforeStop?: (runs: ActiveRuns) => Promise<void> | void;
  /** Called after everything stopped, so other hooks re-read their state. */
  afterStop?: () => void;
  enabled: boolean;
}): RunWatchdog {
  const { beforeStop, afterStop, enabled } = options;
  const [runs, setRuns] = useState<ActiveRuns>(NO_RUNS);
  const [notice, setNotice] = useState<IdleRunNotice | null>(null);
  const [stopping, setStopping] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const idleMs = useRef(storedIdleMs());
  const lastActivityAt = useRef(Date.now());
  const answerStreaming = useRef(false);
  const agentsSpokeAt = useRef<number | null>(null);
  const snoozedUntil = useRef<number | null>(null);
  const lastKey = useRef(runsKey(NO_RUNS));
  const runsRef = useRef<ActiveRuns>(NO_RUNS);
  const shown = useRef(false);

  const noteActivity = useCallback(() => {
    lastActivityAt.current = Date.now();
  }, []);

  const evaluate = useCallback((current: ActiveRuns) => {
    const now = Date.now();
    const decision = decideWatchdog({
      runs: current,
      lastActivityAt: lastActivityAt.current,
      answerStreaming: answerStreaming.current,
      agentsSpokeAt: agentsSpokeAt.current,
      snoozedUntil: snoozedUntil.current,
      now,
      idleMs: idleMs.current,
    });

    if (decision.show && !shown.current) {
      shown.current = true;
      // Announced once per appearance: the backend brings the main window
      // forward, and doing that every poll would fight the person for focus.
      void api.announceIdleRun(decision.notice).catch(() => undefined);
    } else if (!decision.show && shown.current) {
      shown.current = false;
      void api.announceIdleRun(null).catch(() => undefined);
    }
    setNotice(decision.notice);
  }, []);

  const refresh = useCallback(async () => {
    const current = await api.activeRuns().catch(() => runsRef.current);
    const key = runsKey(current);
    if (key !== lastKey.current) {
      // A run starting or stopping is a fresh start of the idle clock: the
      // window counts from the moment the current set of runs began.
      lastKey.current = key;
      lastActivityAt.current = Date.now();
      if (!anyRunning(current)) snoozedUntil.current = null;
    }
    runsRef.current = current;
    setRuns(current);
    evaluate(current);
    return current;
  }, [evaluate]);

  useEffect(() => {
    if (!enabled) return undefined;
    void refresh();
    const timer = window.setInterval(() => void refresh(), POLL_MS);
    return () => window.clearInterval(timer);
  }, [enabled, refresh]);

  useEffect(() => {
    if (!enabled) return undefined;
    const subscriptions = [
      listen<TranscriptSegment>(STT_FINAL_EVENT, (event) => {
        if (isMeaningfulLine(event.payload.text)) noteActivity();
      }),
      // The Live interviewer's agents (and GPT-Live hearing the interview).
      // Their words are activity, and while they talk the notice stays away.
      listen(LIVE_TRANSCRIPT_EVENT, () => {
        agentsSpokeAt.current = Date.now();
        noteActivity();
      }),
      listen<VersionedState>(CONVERSATION_STATE_EVENT, (event) => {
        if (event.payload.is_new_question) noteActivity();
      }),
      listen(ANSWER_STARTED_EVENT, () => {
        answerStreaming.current = true;
        noteActivity();
      }),
      listen(ANSWER_DELTA_EVENT, noteActivity),
      listen(ANSWER_DONE_EVENT, () => {
        answerStreaming.current = false;
        noteActivity();
      }),
      listen(ANSWER_ERROR_EVENT, () => {
        answerStreaming.current = false;
        noteActivity();
      }),
      listen(TRAINING_PAIR_EVENT, noteActivity),
      listen(RUN_SNOOZED_EVENT, () => {
        snoozedUntil.current = Date.now() + idleMs.current;
        evaluate(runsRef.current);
      }),
    ];
    return () => {
      for (const subscription of subscriptions) {
        void subscription.then((unlisten) => unlisten());
      }
    };
  }, [enabled, evaluate, noteActivity]);

  const keepRunning = useCallback(() => {
    snoozedUntil.current = Date.now() + idleMs.current;
    evaluate(runsRef.current);
  }, [evaluate]);

  const stopAll = useCallback(async () => {
    setStopping(true);
    setError(null);
    try {
      await beforeStop?.(runsRef.current);
      const after = await api.stopAllRuns();
      runsRef.current = after;
      setRuns(after);
      evaluate(after);
      return true;
    } catch (raw: unknown) {
      setError(describeError(raw));
      return false;
    } finally {
      setStopping(false);
      afterStop?.();
      void refresh();
    }
  }, [afterStop, beforeStop, evaluate, refresh]);

  return { runs, notice, stopping, error, stopAll, keepRunning, refresh };
}
