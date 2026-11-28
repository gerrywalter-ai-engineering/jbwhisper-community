/**
 * A drill as one thing — spec §9.4, §9.5 and §9.6.
 *
 * Mirrors `useCalibration` and `useGuided`: one place that knows the command
 * names, one busy flag, and failures surfaced rather than swallowed.
 *
 * The step on screen is re-read on mount rather than kept here. Tab panels in
 * this application unmount when somebody looks at another tab, and a drill
 * outlives the panel — so a remount has to re-attach to the answer already
 * being given instead of offering to start a second run over the top of it.
 *
 * The measurements are folded in as they arrive rather than asked for at the
 * end, because there is nothing to ask: each step carries the reading of the
 * answer before it, and a concision drill is only interesting with all three
 * side by side. The decisions are exported as plain functions above the hook,
 * and none of them needs a running backend to check.
 */

import { useCallback, useEffect, useState } from 'react';

import { api, describeError } from './ipc';
import type { DrillKind, DrillResult, DrillStep, DrillSummary } from './types';

/**
 * Fold one measurement into what the run has measured so far.
 *
 * Keyed on the answer it belongs to, so the same reading arriving twice — which
 * it does, every time a remount re-reads the step it was carried on — replaces
 * it rather than adding a second copy. Kept in the order the answers were
 * given, which is the order the comparison at the end reads in.
 */
export function applyDrillResult(
  results: readonly DrillResult[],
  incoming: DrillResult,
): DrillResult[] {
  const index = results.findIndex((result) => result.step === incoming.step);
  if (index < 0) return [...results, incoming].sort((left, right) => left.step - right.step);

  const next = [...results];
  next[index] = incoming;
  return next;
}

/** The same, for a step that may or may not be carrying one. */
export function applyDrillStep(
  results: readonly DrillResult[],
  step: DrillStep | null,
): DrillResult[] {
  if (step === null || step.previous === null) return [...results];
  return applyDrillResult(results, step.previous);
}

/**
 * Fold everything the finished run measured into what was seen going past.
 *
 * The summary is the authority — it is read from the session file and holds
 * every answer including the last, which no step ever carried. Folding rather
 * than replacing keeps a reading that arrived on a step but has not reached
 * the file yet, which is the state between an answer closing and the next
 * command returning.
 */
export function applyDrillSummary(
  results: readonly DrillResult[],
  summary: DrillSummary | null,
): DrillResult[] {
  if (summary === null) return [...results];
  return summary.results.reduce<DrillResult[]>(applyDrillResult, [...results]);
}

/**
 * Whether Start should do anything.
 *
 * A drill starts a session of its own, so nothing else may be running: the
 * session that is running would be the one collecting the audio. A preflight
 * that has not passed is the caller's business — the same check calibration
 * makes, made in the same place.
 */
export function canStartDrill(running: boolean, busy: boolean): boolean {
  return !running && !busy;
}

/**
 * Whether moving on should do anything.
 *
 * Only inside a running drill with a step on screen: it closes the answer being
 * given, and there is no answer being given outside one.
 */
export function canAdvanceDrill(running: boolean, busy: boolean, step: DrillStep | null): boolean {
  return running && !busy && step !== null;
}

/**
 * The question a drill will work over, from what somebody typed.
 *
 * Blank means "you choose", which crosses as `null` and leaves the choice to
 * the backend. Whitespace is blank: a space bar pressed in an empty box is not
 * a question.
 */
export function drillQuestion(typed: string): string | undefined {
  const asked = typed.trim();
  return asked.length === 0 ? undefined : asked;
}

export interface Drill {
  /** Which drill the next run is. Follows the running one after a remount. */
  kind: DrillKind;
  /** The question to work over, or blank to let the backend choose one. */
  question: string;
  /** The answer on screen, or `null` when nothing is running. */
  step: DrillStep | null;
  /**
   * What each answer of the run measured, in the order they were given.
   *
   * Accumulated here because nothing else holds them: a step carries the
   * reading of the answer before it, so the run's own comparison exists only if
   * somebody keeps the readings as they go past.
   */
  results: DrillResult[];
  /**
   * How many answers the run asked for, remembered from the last step seen.
   *
   * `0` before one has been. It outlives the step so that the end of the run
   * can say how many of the answers have a measurement beside them.
   */
  total: number;
  /** What the last finished or abandoned run came to. `null` before any. */
  summary: DrillSummary | null;
  busy: boolean;
  setKind: (kind: DrillKind) => void;
  setQuestion: (question: string) => void;
  start: () => void;
  next: () => void;
  stop: () => void;
}

/**
 * @param onError  where a failure is shown.
 * @param onChanged  called after anything that moves the session, so whoever
 *   holds the training status re-reads it. Starting a drill starts a training
 *   session, and the strip above the tabs shows that it is running.
 */
export function useDrill(
  onError: (message: string | null) => void,
  onChanged: () => void,
): Drill {
  const [kind, setKind] = useState<DrillKind>('concision');
  const [question, setQuestion] = useState('');
  const [step, setStep] = useState<DrillStep | null>(null);
  const [results, setResults] = useState<DrillResult[]>([]);
  const [total, setTotal] = useState(0);
  const [summary, setSummary] = useState<DrillSummary | null>(null);
  const [busy, setBusy] = useState(false);

  /** One place that takes a step, so nothing forgets to keep its measurement. */
  const receive = useCallback((next: DrillStep | null) => {
    setStep(next);
    setResults((previous) => applyDrillStep(previous, next));
    if (next !== null) {
      setTotal(next.total);
      setKind(next.kind);
    }
  }, []);

  /**
   * Take what the finished run measured.
   *
   * The last answer's reading exists only here, so this is what turns a
   * concision drill's comparison from two answers into the three it is about.
   * It also carries the run across a remount after it has ended, which is when
   * somebody is most likely to want to look at it.
   */
  const receiveSummary = useCallback((next: DrillSummary | null) => {
    setSummary(next);
    setResults((previous) => applyDrillSummary(previous, next));
    if (next !== null) {
      setTotal((previous) => Math.max(previous, next.steps.length));
    }
  }, []);

  // Re-attach to a run that is already going. Without this a remount would show
  // nothing while an answer is being given, and offer to start a second drill
  // over the top of it.
  useEffect(() => {
    void Promise.all([api.drillState(), api.drillSummary()])
      .then(([running, last]) => {
        receive(running);
        receiveSummary(last);
      })
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [receive, receiveSummary, onError]);

  /** Run a command, surface its failure, and tell the session it moved. */
  const run = useCallback(
    (action: () => Promise<unknown>) => {
      setBusy(true);
      onError(null);
      void action()
        .catch((raw: unknown) => onError(describeError(raw)))
        .finally(() => {
          setBusy(false);
          onChanged();
        });
    },
    [onError, onChanged],
  );

  return {
    kind,
    question,
    step,
    results,
    total,
    summary,
    busy,
    setKind,
    setQuestion,
    start: useCallback(() => {
      run(async () => {
        // A new run measures nothing yet, and last week's readings under this
        // week's question would be a comparison of two different things.
        setResults([]);
        setTotal(0);
        setSummary(null);
        await api.startDrill(kind, drillQuestion(question));
        // The start returns the session, not the question. One more read, so
        // the first answer is on screen rather than a running drill with
        // nothing in it.
        receive(await api.drillState());
      });
    }, [run, receive, kind, question]),
    next: useCallback(() => {
      run(async () => {
        // `null` is the end of the run rather than a failure: the step that
        // ends it comes back empty and the backend stops the session with it.
        // The last answer's measurement travels on no step, so the summary is
        // read at that point — it is written to the session file on every
        // advance, and it is the only place that reading exists.
        const next = await api.drillStep();
        receive(next);
        if (next === null) receiveSummary(await api.drillSummary());
      });
    }, [run, receive, receiveSummary]),
    stop: useCallback(() => {
      run(async () => {
        await api.stopTraining();
        setStep(null);
        // Abandoned half way is still a run, and the answers already given are
        // still measured. Reading it here is what puts them on screen.
        receiveSummary(await api.drillSummary());
      });
    }, [run, receiveSummary]),
  };
}
