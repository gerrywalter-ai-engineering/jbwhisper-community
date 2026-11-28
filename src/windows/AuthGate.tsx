/**
 * The gate around the main window.
 *
 * Only the main window is gated. The ticker and answer overlays are children of
 * a running session, and putting a login form on a transparent, always-on-top
 * overlay in the middle of an interview would be the worst possible place for
 * one.
 *
 * While the status is unknown this renders nothing — not a spinner, not the
 * app, not the gate. The check-in usually answers in well under a second, and a
 * flash of the wrong screen in either direction is worse than a moment of
 * nothing: a signed-in user should never see a sign-in page they did not need,
 * and a signed-out one should never see the app they are not yet allowed into.
 */

import type { JSX, ReactNode } from 'react';

import { AuthPanel } from '../components/AuthPanel';
import { useAuth } from '../lib/useAuth';
import { gateView } from '../lib/types';

export interface AuthGateProps {
  children: ReactNode;
}

export function AuthGate({ children }: AuthGateProps): JSX.Element | null {
  const auth = useAuth();
  const view = gateView(auth.status);

  if (view === 'waiting' || auth.status === null) return null;
  if (view === 'app') return <>{children}</>;

  return (
    <AuthPanel
      status={auth.status}
      busy={auth.busy}
      onSignIn={auth.signIn}
      onSignUp={auth.signUp}
      onCancel={auth.cancel}
      onRetry={auth.retry}
      onSignOut={auth.signOut}
    />
  );
}
