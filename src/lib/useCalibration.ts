/**
 * Calibration as one thing.
 *
 * Mirrors `useTraining` and `useVoice`: one place that knows the command names,
 * one busy flag, and failures surfaced rather than swallowed.
 *
 * The state of the run is re-read on mount rather than kept here. Tab panels in
 * this application unmount when somebody looks at another tab, and a
 * calibration session outlives the panel — so a remount has to re-attach to the
 * passage already on screen instead of offering to start a second run over the
 * top of it.
 */

import { listen } from '@tauri-apps/api/event';
import { useCallback, useEffect, useState } from 'react';

import { api, describeError } from './ipc';
import type {
  CalibrationKind,
  CalibrationScript,
  CalibrationStep,
  CalibrationSummary,
  PreflightCheck,
  TrainingPreflight,
} from './types';

/**
 * The checks that stop a session rather than warn about it.
 *
 * A check that is `blocking` and anything other than `ready` counts, `unknown`
 * included: "we could not tell whether your microphone works" is not a reason
 * to let somebody spend eight minutes reading into a dead one.
 */
export function blockingChecks(preflight: TrainingPreflight | null): PreflightCheck[] {
  if (!preflight) return [];
  return preflight.checks.filter((check) => check.blocking && check.state !== 'ready');
}

/**
 * Whether Start should do anything.
 *
 * Both the backend's own verdict and the checks it based it on have to agree.
 * They are computed in the same place and should never disagree; if they ever
 * do, the honest reading is the pessimistic one — the failure this guards
 * against is a session that records nothing and says it went fine.
 *
 * A preflight that has not been read yet is not a pass. Nothing has been
 * checked, and the panel says so instead of offering a button.
 */
export function canStartCalibration(
  preflight: TrainingPreflight | null,
  busy: boolean,
  running: boolean,
): boolean {
  if (busy || running) return false;
  if (!preflight) return false;
  return preflight.ready && blockingChecks(preflight).length === 0;
}

/**
 * The one line at the top of the readout.
 *
 * Somebody who cannot start should be able to learn that without reading six
 * rows, and somebody who can should not have to infer it from the absence of
 * anything red.
 */
export function preflightSummary(preflight: TrainingPreflight | null): string {
  if (!preflight) return 'Checking your microphone, your speech input and where this is kept…';
  if (preflight.ready) return 'Everything is ready. You can start whenever you like.';

  const blockers = blockingChecks(preflight).length;
  if (blockers === 0) return 'Not everything is ready yet. Have a look at the rows below.';

  return `${blockers} thing${blockers === 1 ? '' : 's'} to sort out before you can start.`;
}

export interface Calibration {
  /** `null` until the checks have been read. Not a pass. */
  preflight: TrainingPreflight | null;
  /** The passage on screen, or `null` when nothing is running. */
  step: CalibrationStep | null;
  /**
   * What the last finished run came to. `null` until one has been.
   *
   * Kept after the session ends rather than shown once and lost: it is the
   * only place the final passage's measurement exists, and it is what somebody
   * comes back to the tab to look at.
   */
  summary: CalibrationSummary | null;
  /** The passages of the chosen kind, for saying how long this will take. */
  scripts: CalibrationScript[];
  /** Which calibration the next run is. Follows the running one after a remount. */
  kind: CalibrationKind;
  busy: boolean;
  setKind: (kind: CalibrationKind) => void;
  start: () => void;
  advance: () => void;
  stop: () => void;
  /** Run the checks again, for somebody who has just plugged a microphone in. */
  check: () => void;
}

/**
 * @param onError  where a failure is shown.
 * @param onChanged  called after anything that moves the session, so whoever
 *   holds the training status re-reads it. Starting a calibration starts a
 *   training session, and the strip above the tabs shows that it is running.
 */
export function useCalibration(
  onError: (message: string | null) => void,
  onChanged: () => void,
): Calibration {
  const [preflight, setPreflight] = useState<TrainingPreflight | null>(null);
  const [step, setStep] = useState<CalibrationStep | null>(null);
  const [summary, setSummary] = useState<CalibrationSummary | null>(null);
  const [scripts, setScripts] = useState<CalibrationScript[]>([]);
  const [kind, setKind] = useState<CalibrationKind>('reading');
  const [busy, setBusy] = useState(false);

  const check = useCallback(() => {
    void api
      .trainingPreflight()
      .then(setPreflight)
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [onError]);

  useEffect(check, [check]);

  // The check reads which providers are usable, and right after sign-in that
  // changes: the JobBlynt gateway route arrives with the first entitlements.
  // Check again then, so "Speech input: not ready" is never a stale answer.
  useEffect(() => {
    const unlisten = listen('entitlements://changed', () => check());
    return () => {
      void unlisten.then((stop) => stop());
    };
  }, [check]);

  // Re-attach to a run that is already going, and to the last one that
  // finished. Both, because a panel that unmounted between the last passage and
  // somebody coming back to read what it measured would have thrown the result
  // away — and that result is the whole reason they did it.
  //
  // The kind follows what is on screen rather than the picker: the run in
  // progress if there is one, otherwise the run they have just finished, so the
  // passages named underneath are the ones they actually read.
  useEffect(() => {
    void Promise.all([api.calibrationState(), api.calibrationSummary()])
      .then(([current, latest]) => {
        setStep(current);
        setSummary(latest);

        const running = current?.script.kind ?? latest?.kind;
        if (running) setKind(running);
      })
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [onError]);

  // What the chosen kind is made of. Fixed material, so this is read when the
  // choice changes and not on any of the polling the panel does.
  useEffect(() => {
    void api
      .calibrationScripts(kind)
      .then(setScripts)
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [kind, onError]);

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
    preflight,
    step,
    summary,
    scripts,
    kind,
    busy,
    setKind,
    start: useCallback(() => {
      run(async () => {
        await api.startCalibration(kind);
        // The start returns the session, not the passage. One more read, so the
        // first passage is on screen rather than a running session with nothing
        // to read in it.
        setStep(await api.calibrationState());
      });
    }, [run, kind]),
    advance: useCallback(() => {
      run(async () => {
        // `null` is the end of the run, not a failure — and it is the moment
        // the last passage's measurement becomes readable anywhere.
        const next = await api.calibrationAdvance();
        setStep(next);
        if (next === null) setSummary(await api.calibrationSummary());
      });
    }, [run]),
    stop: useCallback(() => {
      run(async () => {
        await api.stopTraining();
        setStep(null);
        // Stopping part way through still finished a session, and what it did
        // measure is still what somebody wants to see.
        setSummary(await api.calibrationSummary());
      });
    }, [run]),
    check,
  };
}
