/**
 * The sign-in state, as one thing.
 *
 * Mirrors `useTraining`: one place that knows the command names, and a state
 * kept current by the backend's own events rather than by polling for changes
 * it already announced.
 *
 * The status starts as `null`, which means *not yet known* rather than *signed
 * out*. The gate renders nothing at all in that state — see `AuthGate` — so a
 * user who is already signed in never sees the sign-in page flash past on the
 * way to their app, and a signed-out user never sees the app flash past on the
 * way to the gate.
 */

import { useCallback, useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';

import { AUTH_STATUS_EVENT, api, describeError } from './ipc';
import type { AuthStatus } from './types';

export interface AuthController {
  /** `null` until the first answer arrives. */
  status: AuthStatus | null;
  /** True while a button's own request is in flight. */
  busy: boolean;
  signIn: () => void;
  signUp: () => void;
  cancel: () => void;
  signOut: () => void;
  retry: () => void;
}

export function useAuth(): AuthController {
  const [status, setStatus] = useState<AuthStatus | null>(null);
  const [busy, setBusy] = useState(false);
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  // Seed from the backend, then follow its events.
  //
  // The subscription is established before the first read, so a transition that
  // lands between the two is not missed — the opposite order has a window where
  // a fast sign-in completes and the UI never hears about it.
  useEffect(() => {
    let unlisten: (() => void) | null = null;
    let cancelled = false;

    void listen<AuthStatus>(AUTH_STATUS_EVENT, (event) => {
      if (!cancelled) setStatus(event.payload);
    }).then((stop) => {
      if (cancelled) {
        stop();
        return;
      }
      unlisten = stop;
    });

    api
      .authStatus()
      .then((initial) => {
        if (!cancelled) setStatus(initial);
      })
      .catch((error: unknown) => {
        if (cancelled) return;
        // A gate that cannot ask the backend anything must not silently show
        // the app. Failing closed, with the reason, is the only safe reading.
        setStatus({
          state: 'signedOut',
          account: null,
          emailVerified: false,
          message: describeError(error),
          canPersist: false,
          // Failing closed means failing closed on privilege too. A gate that
          // could not reach the backend must not leave an administrator screen
          // on the last thing it knew.
          isAdmin: false,
        });
      });

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  /**
   * Run one command, and take its answer.
   *
   * Every auth command returns the resulting status, so the UI updates even if
   * the event is what would normally carry it. A failure is folded into the
   * status as a message rather than thrown, because the gate has nowhere to
   * throw to — it *is* the error surface.
   */
  const run = useCallback((action: () => Promise<AuthStatus>) => {
    setBusy(true);
    action()
      .then((next) => {
        if (mounted.current) setStatus(next);
      })
      .catch((error: unknown) => {
        if (!mounted.current) return;
        setStatus((current) => ({
          state: current?.state === 'signedIn' ? 'signedIn' : 'signedOut',
          account: current?.account ?? null,
          emailVerified: current?.emailVerified ?? false,
          message: describeError(error),
          canPersist: current?.canPersist ?? false,
          isAdmin: false,
        }));
      })
      .finally(() => {
        if (mounted.current) setBusy(false);
      });
  }, []);

  return {
    status,
    busy,
    signIn: useCallback(() => run(api.authSignIn), [run]),
    signUp: useCallback(() => run(api.authSignUp), [run]),
    cancel: useCallback(() => run(api.authCancel), [run]),
    signOut: useCallback(() => run(api.authSignOut), [run]),
    retry: useCallback(() => run(api.authRetry), [run]),
  };
}
