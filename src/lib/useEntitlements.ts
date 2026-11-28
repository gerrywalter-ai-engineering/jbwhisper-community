/**
 * What the signed-in JobBlynt account may do, as the server decided it.
 *
 * The renderer shows this and nothing more: every decision that matters is
 * taken again in Rust and on the server. The snapshot arrives by event whenever
 * the backend fetches one, the running metered sessions tick down locally
 * between heartbeats (display only — the server's count is the one that is
 * charged), and a session the server ended leaves a notice until dismissed.
 */
import { useCallback, useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';

import { api } from './ipc';
import type { EntitlementSession, EntitlementSnapshot, EntitlementStopped } from './types';

export interface EntitlementsState {
  snapshot: EntitlementSnapshot | null;
  sessions: Record<string, EntitlementSession>;
  stopped: EntitlementStopped | null;
  warning: EntitlementSession | null;
  dismiss: () => void;
  refresh: () => void;
}

export function useEntitlements(signedIn: boolean): EntitlementsState {
  const [snapshot, setSnapshot] = useState<EntitlementSnapshot | null>(null);
  const [sessions, setSessions] = useState<Record<string, EntitlementSession>>({});
  const [stopped, setStopped] = useState<EntitlementStopped | null>(null);
  const [warning, setWarning] = useState<EntitlementSession | null>(null);

  const refresh = useCallback(() => {
    api
      .entitlementsRefresh()
      .then((status) => {
        setSnapshot(status.snapshot);
        setSessions(Object.fromEntries(status.sessions.map((s) => [s.feature, s])));
      })
      .catch(() => undefined);
  }, []);

  useEffect(() => {
    if (!signedIn) {
      setSnapshot(null);
      setSessions({});
      return undefined;
    }
    api
      .entitlementsStatus()
      .then((status) => {
        setSnapshot(status.snapshot);
        setSessions(Object.fromEntries(status.sessions.map((s) => [s.feature, s])));
        if (!status.snapshot) refresh();
      })
      .catch(() => undefined);
    const unlisten = [
      listen<EntitlementSnapshot | null>('entitlements://changed', (event) => setSnapshot(event.payload)),
      listen<EntitlementSession>('entitlements://session', (event) => {
        setSessions((previous) => ({ ...previous, [event.payload.feature]: event.payload }));
        if (event.payload.warn != null) setWarning(event.payload);
      }),
      listen<EntitlementStopped>('entitlements://stopped', (event) => {
        setStopped(event.payload);
        setWarning(null);
        setSessions((previous) => {
          const next = { ...previous };
          delete next[event.payload.feature];
          return next;
        });
      }),
    ];
    return () => {
      unlisten.forEach((promise) => void promise.then((stop) => stop()));
    };
  }, [signedIn, refresh]);

  // Between heartbeats the remaining time counts down on screen. The server's
  // own count replaces it at the next beat.
  useEffect(() => {
    const running = Object.values(sessions).some((s) => s.remainingSeconds != null && !s.unlimited);
    if (!running) return undefined;
    const timer = window.setInterval(() => {
      setSessions((previous) =>
        Object.fromEntries(
          Object.entries(previous).map(([key, s]) => [
            key,
            s.remainingSeconds != null && !s.unlimited ? { ...s, remainingSeconds: Math.max(0, s.remainingSeconds - 1) } : s,
          ]),
        ),
      );
    }, 1000);
    return () => window.clearInterval(timer);
  }, [Object.keys(sessions).join(','), Object.values(sessions).some((s) => s.remainingSeconds != null)]);

  const dismiss = useCallback(() => {
    setStopped(null);
    setWarning(null);
  }, []);

  return { snapshot, sessions, stopped, warning, dismiss, refresh };
}

/** `12:43` for seconds; hours when there are any. */
export function clock(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = String(s % 60).padStart(2, '0');
  return h ? `${h}:${String(m).padStart(2, '0')}:${r}` : `${m}:${r}`;
}
