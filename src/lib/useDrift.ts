/**
 * Whether the stored speaking style still matches the person — spec §9.8.
 *
 * Mirrors `useReport`: one place that knows the command names, one busy flag,
 * failures surfaced rather than swallowed, and a re-read when a training
 * session stops. The stop is the moment worth re-reading on — a session is
 * where the recent answers come from, so the reading taken before one started
 * is out of date the instant it ends.
 *
 * The rebuild lives here rather than being borrowed from `useVoice` for one
 * reason: the finding and the fix have to be in the same place on screen, and a
 * button that acted through another hook would leave this card showing the
 * finding it had just acted on. It calls the same command the voice card's
 * Rebuild does, and tells whoever owns the profile to re-read afterwards.
 *
 * The decisions are exported as plain functions above the hook, because what
 * they decide — whether an empty screen is still asking or has an answer, and
 * whether the rebuild should do anything — is the interesting part, and neither
 * needs a running backend to check.
 */

import { useCallback, useEffect, useRef, useState } from 'react';

import { api, describeError } from './ipc';
import type { DriftReport } from './types';
import { driftOffersRebuild } from './types';

/**
 * What the card should be showing.
 *
 * The same distinction `useReport` draws, and it matters more here: "still
 * asking" and "there is not enough to compare" look identical on screen and
 * mean opposite things. Neither of them may be shown as `stable`.
 */
export type DriftView = 'loading' | 'ready';

export function driftView(report: DriftReport | null): DriftView {
  return report === null ? 'loading' : 'ready';
}

/**
 * Whether the rebuild button should do anything.
 *
 * Only on the one state that recommends it. Offering it beside "still sounds
 * like you" would be offering somebody a remedy for a problem the card has just
 * told them they do not have.
 */
export function canRebuildForDrift(report: DriftReport | null, busy: boolean): boolean {
  if (report === null || busy) return false;
  return driftOffersRebuild(report.state);
}

export interface Drift {
  /** The comparison, or `null` until the first answer comes back. */
  report: DriftReport | null;
  busy: boolean;
  refresh: () => void;
  /** Learn the style again from every sample kept, then re-read this card. */
  rebuild: () => void;
}

/**
 * @param onError  where a failure is shown.
 * @param active  whether a training session is running. The recent answers this
 *   compares come out of one, so the transition from running to stopped is what
 *   triggers the re-read — the card does not have to be open for it.
 * @param onRebuilt  called after a rebuild, so whoever holds the voice profile
 *   re-reads it. The profile the voice card is showing is the one this just
 *   replaced.
 */
export function useDrift(
  onError: (message: string | null) => void,
  active: boolean,
  onRebuilt: () => void,
): Drift {
  const [report, setReport] = useState<DriftReport | null>(null);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(() => {
    setBusy(true);
    void api
      .voiceDrift()
      .then(setReport)
      .catch(() => {
        // Signed out, or voice learning is switched off. Neither is worth an
        // error banner on a card somebody scrolled past to reach something
        // else, and the card says nothing rather than claiming a state.
      })
      .finally(() => setBusy(false));
  }, []);

  useEffect(refresh, [refresh]);

  // A session ending is when the recent window changes. Watching the transition
  // rather than the flag keeps a card that mounts mid-session from re-reading
  // on every render for the length of it.
  const wasActive = useRef(active);
  useEffect(() => {
    const stopped = wasActive.current && !active;
    wasActive.current = active;
    if (stopped) refresh();
  }, [active, refresh]);

  const rebuild = useCallback(() => {
    setBusy(true);
    onError(null);
    void api
      .rebuildVoiceProfile()
      .then(() => {
        onRebuilt();
      })
      .catch((raw: unknown) => onError(describeError(raw)))
      .finally(() => {
        setBusy(false);
        refresh();
      });
  }, [onError, onRebuilt, refresh]);

  return { report, busy, refresh, rebuild };
}
