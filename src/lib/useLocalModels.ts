/**
 * Local runtime status, polled once for the whole window.
 *
 * The header light and the setup panel want the same answer, and two
 * independent polls would double the probes and let the two disagree for a
 * beat. One owner, shared downward — the same reason the session and training
 * state live in `MainWindow` rather than inside the panels that show them.
 */

import { useCallback, useEffect, useRef, useState } from 'react';

import { api } from './ipc';
import { anyLocalReady, type LocalProviderStatus } from './types';

/** How often to re-probe. Cheap: the probe is metadata only. */
const POLL_MS = 5_000;

export interface LocalModelsController {
  statuses: LocalProviderStatus[];
  /** Whether anything local is connected *and* usable on this plan. */
  ready: boolean;
  refresh: () => void;
}

export function useLocalModels(enabled: boolean): LocalModelsController {
  const [statuses, setStatuses] = useState<LocalProviderStatus[]>([]);
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const refresh = useCallback(() => {
    if (!enabled) return;
    void api
      .localProviders()
      .then((next) => {
        if (mounted.current) setStatuses(next);
      })
      .catch(() => {
        // A failed probe means the same thing as an unreachable runtime, and
        // the lamp already says that. An error banner would be noise.
        if (mounted.current) setStatuses([]);
      });
  }, [enabled]);

  useEffect(() => {
    refresh();
    if (!enabled) return undefined;
    const timer = window.setInterval(refresh, POLL_MS);
    return () => window.clearInterval(timer);
  }, [enabled, refresh]);

  return { statuses, ready: anyLocalReady(statuses), refresh };
}
