/**
 * The end-of-session report, and a past one — spec §7 step 9.
 *
 * Mirrors `useGuided` and `useCalibration`: one place that knows the command
 * names, one busy flag, and failures surfaced rather than swallowed.
 *
 * The report is **loaded rather than pushed**. Tab panels in this application
 * unmount when somebody looks at another tab, so a report handed over at the
 * moment a session stopped would be gone by the time anybody went to read it.
 * This re-reads on mount, re-reads when a session stops, and can be pointed at
 * any past session that actually wrote one.
 *
 * The decisions are exported as plain functions above the hook, because what
 * they decide — which sessions can be opened at all, and whether an empty
 * screen is still loading or genuinely has nothing to show — is the interesting
 * part, and neither needs a running backend to check.
 */

import { useCallback, useEffect, useRef, useState } from 'react';

import { api, describeError } from './ipc';
import type { TrainingReport, TrainingSessionRef } from './types';

/**
 * The sessions there is actually a report for.
 *
 * A session that crashed, or one still running, has none — and the backend does
 * not reconstruct one, because the readiness and the plan inside a report are
 * statements about a moment that has passed. Offering those in the picker would
 * be offering a row that answers `null` when it is chosen.
 *
 * Order is left alone: the backend lists them newest first, and re-sorting here
 * would be a second opinion about which one is most recent.
 */
export function reportableSessions(
  sessions: readonly TrainingSessionRef[],
): TrainingSessionRef[] {
  return sessions.filter((session) => session.hasReport);
}

/**
 * What the panel should be showing.
 *
 * The distinction this exists to keep is between "still asking" and "asked, and
 * there is nothing" — they look identical on screen and mean opposite things.
 * A `null` report is an ordinary answer rather than a failure, so it must read
 * as a plain statement that no session has finished yet, never as an error and
 * never as an empty report with zeroes in it.
 */
export type ReportState = 'loading' | 'none' | 'ready';

export function reportState(loaded: boolean, report: TrainingReport | null): ReportState {
  if (!loaded) return 'loading';
  return report === null ? 'none' : 'ready';
}

export interface Report {
  /** The report on screen, or `null` when there is none to show. */
  report: TrainingReport | null;
  /** Past sessions that have a report, newest first. */
  sessions: TrainingSessionRef[];
  /** Which one is being shown. `null` means "whichever finished last". */
  selected: string | null;
  /** Whether an answer has come back at all yet. */
  loaded: boolean;
  busy: boolean;
  /** Show one session's report, or the last that finished when omitted. */
  load: (session?: string) => void;
}

/**
 * @param onError  where a failure is shown.
 * @param active  whether a training session is running. The report exists at
 *   the moment one stops, so the transition from running to stopped is what
 *   triggers the re-read — the panel does not have to be open for it, and does
 *   not have to be told twice if it is.
 */
export function useReport(onError: (message: string | null) => void, active: boolean): Report {
  const [report, setReport] = useState<TrainingReport | null>(null);
  const [sessions, setSessions] = useState<TrainingSessionRef[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [busy, setBusy] = useState(false);

  const load = useCallback(
    (session?: string) => {
      setBusy(true);
      setSelected(session ?? null);
      void api
        .trainingReport(session)
        .then((next) => {
          setReport(next);
          // Set even when the answer is `null`: that is the answer, and until
          // it arrives the panel must not claim there is nothing to show.
          setLoaded(true);
        })
        .catch((raw: unknown) => onError(describeError(raw)))
        .finally(() => setBusy(false));
    },
    [onError],
  );

  const refreshSessions = useCallback(() => {
    void api
      .trainingSessions()
      .then((all) => setSessions(reportableSessions(all)))
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [onError]);

  useEffect(() => {
    load();
  }, [load]);

  useEffect(refreshSessions, [refreshSessions]);

  // A session finishing is the moment its report is written. Watching the
  // transition rather than the flag keeps a panel that mounts mid-session from
  // reading the previous sitting's report as though it were this one's.
  const wasActive = useRef(active);
  useEffect(() => {
    const stopped = wasActive.current && !active;
    wasActive.current = active;
    if (!stopped) return;

    load();
    refreshSessions();
  }, [active, load, refreshSessions]);

  return { report, sessions, selected, loaded, busy, load };
}
