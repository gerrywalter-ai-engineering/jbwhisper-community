/**
 * Training Mode as one thing.
 *
 * Mirrors `useSession`: one lifecycle, one place that knows the command names,
 * and a queue that is kept current by the backend's own events rather than by
 * polling for changes it already told us about.
 *
 * The queue reducer is exported and pure, because the interesting behaviour is
 * in it — a pair arriving twice, a pair being replaced after an edit, a merge
 * that rejects its source — and none of that needs a running backend to check.
 */

import { useCallback, useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';

import { TRAINING_PAIR_EVENT, TRAINING_STATUS_EVENT, api, describeError } from './ipc';
import type {
  PairAnalysis,
  PairEdit,
  ReviewedPair,
  SaveDestination,
  Speaker,
  TrainingMode,
  TrainingModeInfo,
  TrainingOptions,
  TrainingStatus,
  VoiceCategory,
} from './types';

/** How often the status is re-read while training is running. */
const POLL_MS = 1_000;

const IDLE: TrainingStatus = {
  active: false,
  paused: false,
  mode: 'live',
  harvesting: false,
  session: null,
  elapsedMs: 0,
  captured: 0,
  saved: 0,
  pending: 0,
  rejected: 0,
  awaiting: null,
  answerWords: 0,
  transcriptLines: 0,
  lastError: null,
};

/**
 * Fold one pair into the queue.
 *
 * Identity is the pair's id, so the same exchange arriving again — which it
 * does, every time it is saved, edited or rejected — replaces the row rather
 * than adding a second copy of it. Order is capture order, and a replacement
 * keeps its original position so a row does not jump under the cursor while
 * somebody is reading it.
 */
export function applyPair(pairs: readonly ReviewedPair[], incoming: ReviewedPair): ReviewedPair[] {
  const index = pairs.findIndex((pair) => pair.id === incoming.id);
  if (index < 0) return [...pairs, incoming];

  const next = [...pairs];
  next[index] = incoming;
  return next;
}

/**
 * Fold a late-arriving analysis onto the pair it belongs to.
 *
 * Analysis is one model call made after the pair has already been published, so
 * a row can be on screen with nothing in it yet. This puts the reading onto the
 * row that asked for it without disturbing anything else about the pair —
 * including a local edit somebody is part-way through, which is why the answer
 * and the question are not touched here.
 *
 * A `null` reading is kept as `null` rather than dropped: it says the pair has
 * not been read, which is what the row needs to say too.
 */
export function applyAnalysis(
  pairs: readonly ReviewedPair[],
  id: string,
  analysis: PairAnalysis | null,
): ReviewedPair[] {
  const index = pairs.findIndex((pair) => pair.id === id);
  const found = pairs[index];
  if (index < 0 || found === undefined) return [...pairs];

  const next = [...pairs];
  next[index] = { ...found, analysis };
  return next;
}

/** Pairs still waiting for somebody to look at them. */
export function pendingPairs(pairs: readonly ReviewedPair[]): ReviewedPair[] {
  return pairs.filter((pair) => pair.status === 'pending');
}

/**
 * The mode Start should point at, given what the backend says it can run.
 *
 * Keeps the chosen one where it is available, and otherwise moves to the first
 * that is. The alternative is a picker showing nothing selected while Start
 * goes ahead with a mode this build has no driver for — a failure that looks
 * like the button not working.
 *
 * With nothing available at all it leaves the choice alone rather than
 * inventing one, because there is no honest answer and Start is disabled.
 */
export function availableMode(
  modes: readonly TrainingModeInfo[],
  current: TrainingMode,
): TrainingMode {
  if (modes.some((entry) => entry.mode === current && entry.available)) return current;
  return modes.find((entry) => entry.available)?.mode ?? current;
}

/**
 * The trainer's choices, changed one at a time — spec §14.
 *
 * Four small functions rather than one `withOption(key, value)`, because
 * `exactOptionalPropertyTypes` draws a line between a field that is absent and
 * a field that is present and `undefined`, and that line is exactly the one
 * that matters here: an absent category means "whichever subject needs it
 * most", and the backend is entitled to read it that way.
 *
 * So an emptied control removes the key rather than setting it to nothing.
 */
function without(options: TrainingOptions, key: keyof TrainingOptions): TrainingOptions {
  const next = { ...options };
  delete next[key];
  return next;
}

/** `null` hands the choice back to the session, which trains the weakest one. */
export function withCategory(options: TrainingOptions, category: string | null): TrainingOptions {
  if (category === null) return without(options, 'category');
  return { ...options, category };
}

/** `null` hands the choice back to the session, which pitches it where the
 *  questions have been landing. */
export function withDifficulty(
  options: TrainingOptions,
  difficulty: number | null,
): TrainingOptions {
  if (difficulty === null) return without(options, 'difficulty');
  return { ...options, difficulty };
}

/**
 * The job being trained for. A blank box is no role rather than a role called
 * nothing, and whitespace is blank: a space bar pressed in an empty field is
 * not a job title.
 */
export function withRole(options: TrainingOptions, role: string): TrainingOptions {
  const named = role.trim();
  if (named.length === 0) return without(options, 'role');
  return { ...options, role: named };
}

/** One of the three switches §14 lists. */
export type TrainingFlag = 'allowFollowUps' | 'allowInterruptions' | 'captureEvidence';

export function withFlag(
  options: TrainingOptions,
  flag: TrainingFlag,
  value: boolean,
): TrainingOptions {
  return { ...options, [flag]: value };
}

/**
 * What a switch is showing when nobody has touched it.
 *
 * Every one of these is `Option<bool>` on the far side, and absent means "do
 * whatever this mode does". Follow-ups and interruptions belong to the
 * simulation and are off elsewhere; keeping what you say as evidence is what
 * training is for and is on. The tick has to show something, and showing the
 * mode's own answer is the only one that does not lie about what will happen.
 */
export function flagValue(options: TrainingOptions, flag: TrainingFlag, fallback: boolean): boolean {
  return options[flag] ?? fallback;
}

/**
 * What follow-ups do when nobody has said.
 *
 * Mirrors `simulation::follow_ups_allowed`: on in a mock interview, because a
 * mock interview without follow-ups is a guided session with a different name,
 * and off everywhere else.
 */
export function followUpsByDefault(mode: TrainingMode): boolean {
  return mode === 'simulation';
}

/**
 * Whether the interruptions switch does anything in this mode.
 *
 * Mirrors `simulation::challenges_allowed`, which is simulation-only: a
 * challenge changes what the session *is*, so a guided session cannot be talked
 * into one by an option. The control is still shown outside a simulation, and
 * shown as doing nothing — a tick that silently has no effect is worse than a
 * disabled one that says why.
 */
export function interruptionsApply(mode: TrainingMode): boolean {
  return mode === 'simulation';
}

/** Whether the read numbered `asked` is still the newest thing known. */
export function isLatest(asked: number, newest: number): boolean {
  return asked === newest;
}

/** One command came back: how many are still out. Never below zero. */
export function settled(inFlight: number): number {
  return Math.max(0, inFlight - 1);
}

export interface Training {
  status: TrainingStatus;
  pairs: ReviewedPair[];
  busy: boolean;
  /**
   * Every mode, and whether this build can run it.
   *
   * Empty until the backend answers, which is why the panel says so rather
   * than drawing an empty picker.
   */
  modes: TrainingModeInfo[];
  /** The mode the next session will start in. */
  mode: TrainingMode;
  setMode: (mode: TrainingMode) => void;
  /**
   * What the next session is being asked to do — spec §14.
   *
   * Held here beside the mode, for the same reason: it is a choice made before
   * Start, and reading it back from a session that has not begun is not
   * possible. Empty is the ordinary state and starts exactly the session this
   * application started before any of these existed.
   */
  options: TrainingOptions;
  setOptions: (options: TrainingOptions) => void;
  /** Start, with the trainer's choices unless a caller overrules them. */
  start: (options?: TrainingOptions) => void;
  stop: () => void;
  pause: () => void;
  resume: () => void;
  /**
   * Keep a pair. `destination` narrows what it is kept as; omitting it keeps
   * whatever the pair is allowed to become, which is the ordinary case.
   */
  save: (id: string, destination?: SaveDestination) => void;
  update: (id: string, edit: PairEdit) => void;
  reject: (id: string) => void;
  merge: (into: string, from: string) => void;
  reassign: (id: string, question: string) => void;
  /** Correct who spoke an answer, before it becomes anything. */
  setSpeaker: (id: string, speaker: Speaker) => void;
  /** File it under a different one of the nine subjects. */
  setCategory: (id: string, category: VoiceCategory) => void;
  /** Say whether it may teach how the candidate speaks. */
  setVoiceApproved: (id: string, approved: boolean) => void;
  /** Ask again for the reading of a pair that had none when it arrived. */
  loadAnalysis: (id: string) => void;
  refresh: () => void;
}

export function useTraining(onError: (message: string | null) => void): Training {
  const [status, setStatus] = useState<TrainingStatus>(IDLE);
  const [pairs, setPairs] = useState<ReviewedPair[]>([]);
  const [busy, setBusy] = useState(false);
  const [modes, setModes] = useState<TrainingModeInfo[]>([]);
  // The mode the next session starts in. Held here rather than read back from
  // the status, so choosing a mode before pressing Start actually shows.
  const [mode, setMode] = useState<TrainingMode>('live');
  // The trainer's choices for the next session. Empty until somebody changes
  // one, which is what makes "start it and see" the shortest path through this
  // panel.
  const [options, setOptions] = useState<TrainingOptions>({});

  // Which modes exist, and which this build can run, cannot change while it is
  // running — so this is read once rather than on every refresh. A failure is
  // reported rather than swallowed: with no list there is nothing to start.
  useEffect(() => {
    void api
      .trainingModes()
      .then((available) => {
        setModes(available);
        // Never leave Start pointing at a mode this build cannot run.
        setMode((current) => availableMode(available, current));
      })
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [onError]);

  // Newest wins. A read asked for before an event, or before a later read, can
  // come back after it: applied then, it put a session that had just stopped
  // back on screen as running, until the next poll corrected it.
  const statusSeq = useRef(0);
  const pairsSeq = useRef(0);
  const refresh = useCallback(() => {
    const status = ++statusSeq.current;
    const captured = ++pairsSeq.current;
    void api
      .trainingStatus()
      .then((next) => {
        if (isLatest(status, statusSeq.current)) setStatus(next);
      })
      .catch(() => undefined);
    void api
      .trainingPairs()
      .then((next) => {
        if (isLatest(captured, pairsSeq.current)) setPairs(next);
      })
      .catch(() => undefined);
  }, []);

  useEffect(refresh, [refresh]);

  // The backend tells us what changed; polling only covers the counters that
  // move on their own, like elapsed time and the answer being collected now.
  useEffect(() => {
    const subscriptions = [
      listen<ReviewedPair>(TRAINING_PAIR_EVENT, (event) => {
        pairsSeq.current += 1;
        setPairs((previous) => applyPair(previous, event.payload));
      }),
      listen<TrainingStatus>(TRAINING_STATUS_EVENT, (event) => {
        statusSeq.current += 1;
        setStatus(event.payload);
      }),
    ];

    return () => {
      for (const subscription of subscriptions) {
        void subscription.then((unlisten) => {
          unlisten();
        });
      }
    };
  }, []);

  const pollRef = useRef<number | null>(null);
  useEffect(() => {
    if (!status.active) {
      if (pollRef.current !== null) window.clearInterval(pollRef.current);
      pollRef.current = null;
      return;
    }

    pollRef.current = window.setInterval(refresh, POLL_MS);
    return () => {
      if (pollRef.current !== null) window.clearInterval(pollRef.current);
      pollRef.current = null;
    };
  }, [status.active, refresh]);

  /**
   * Run a command, surface its failure, and re-read afterwards.
   *
   * Busy until the last command is back, counted rather than flagged: with a
   * flag, a quick one (keeping a pair) finishing while Stop was still running
   * re-enabled Start in the middle of the stop.
   */
  const inFlight = useRef(0);
  const run = useCallback(
    (action: () => Promise<unknown>) => {
      inFlight.current += 1;
      setBusy(true);
      onError(null);
      void action()
        .catch((raw: unknown) => onError(describeError(raw)))
        .finally(() => {
          inFlight.current = settled(inFlight.current);
          setBusy(inFlight.current > 0);
          refresh();
        });
    },
    [onError, refresh],
  );

  return {
    status,
    pairs,
    busy,
    modes,
    mode,
    setMode,
    options,
    setOptions,
    start: useCallback(
      (chosen?: TrainingOptions) =>
        run(() => api.startTraining(mode, undefined, chosen ?? options)),
      [run, mode, options],
    ),
    stop: useCallback(() => run(() => api.stopTraining()), [run]),
    pause: useCallback(() => run(() => api.pauseTraining()), [run]),
    resume: useCallback(() => run(() => api.resumeTraining()), [run]),
    save: useCallback(
      (id: string, destination?: SaveDestination) =>
        run(() => api.saveTrainingPair(id, destination)),
      [run],
    ),
    update: useCallback(
      (id: string, edit: PairEdit) => run(() => api.updateTrainingPair(id, edit)),
      [run],
    ),
    reject: useCallback((id: string) => run(() => api.rejectTrainingPair(id)), [run]),
    merge: useCallback(
      (into: string, from: string) => run(() => api.mergeTrainingPairs(into, from)),
      [run],
    ),
    reassign: useCallback(
      (id: string, question: string) => run(() => api.reassignTrainingPair(id, question)),
      [run],
    ),
    setSpeaker: useCallback(
      (id: string, speaker: Speaker) => run(() => api.setPairSpeaker(id, speaker)),
      [run],
    ),
    setCategory: useCallback(
      (id: string, category: VoiceCategory) => run(() => api.setPairCategory(id, category)),
      [run],
    ),
    setVoiceApproved: useCallback(
      (id: string, approved: boolean) => run(() => api.setPairVoiceApproved(id, approved)),
      [run],
    ),
    // A read rather than a change, so it folds the reading onto the row itself
    // instead of going through `run` and re-reading every pair: the row asked
    // this question, and nothing else on the panel moves because of it.
    loadAnalysis: useCallback(
      (id: string) => {
        void api
          .pairAnalysis(id)
          .then((analysis) => {
            setPairs((previous) => applyAnalysis(previous, id, analysis));
          })
          .catch((raw: unknown) => onError(describeError(raw)));
      },
      [onError],
    ),
    refresh,
  };
}
