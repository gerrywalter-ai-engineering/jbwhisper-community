/**
 * The sign-in / sign-up page.
 *
 * Two buttons rather than two pages, because both do the same thing: hand the
 * system browser an authorization request and wait for the callback. Sign-up is
 * that flow entered at the registration form, so there is one code path and the
 * two entry points cannot drift apart.
 *
 * The promise on this screen is the product's whole premise, so it is stated
 * here rather than buried in a settings tab: an account decides who may open
 * the app, and nothing about an interview is ever sent anywhere.
 */

import type { JSX } from 'react';

import browserArt from '../assets/art/browser.webp';
import offlineArt from '../assets/art/offline.webp';
import startArt from '../assets/art/start.webp';
import mark from '../assets/jbwhisper.svg';
import type { AuthStatus } from '../lib/types';

export interface AuthPanelProps {
  status: AuthStatus;
  busy: boolean;
  onSignIn: () => void;
  onSignUp: () => void;
  onCancel: () => void;
  onRetry: () => void;
  onSignOut: () => void;
}

export function AuthPanel({
  status,
  busy,
  onSignIn,
  onSignUp,
  onCancel,
  onRetry,
  onSignOut,
}: AuthPanelProps): JSX.Element {
  const pending = status.state === 'signingIn';
  const unreachable = status.state === 'unreachable';

  // The picture follows the state, so it says what is happening before a word
  // is read: the app, waiting on the browser, or not able to reach the server.
  const art = pending ? browserArt : unreachable ? offlineArt : startArt;

  return (
    <main className="auth-gate" aria-labelledby="auth-title">
      <div className="auth-art" aria-hidden="true">
        <img src={art} alt="" width={640} height={640} />
      </div>
      <section className="auth-card">
        <div className="auth-brand">
          <img src={mark} alt="" width={40} height={40} />
          <div>
            <p className="auth-brand__name">JBWhisper</p>
            <p className="auth-brand__family">by JobBlynt</p>
          </div>
        </div>

        <h1 id="auth-title" className="auth-title">
          {unreachable
            ? 'We cannot reach the sign-in server'
            : 'Go into the interview with your own notes behind you'}
        </h1>

        <p className="auth-promise">
          Sign in with your JobBlynt account. JBWhisper comes with the Essentials and Premium plans,
          and your interviews stay on this computer.
        </p>

        {pending ? (
          <div className="auth-pending">
            <p className="auth-waiting" role="status">
              <span className="auth-spinner" aria-hidden="true" />
              Waiting for your browser…
            </p>
            {/* Creating an account goes out through the user's inbox, and the
                app has to still be here when they click the link. Saying so is
                the difference between waiting and closing the window. */}
            <p className="auth-hint">
              Finish in the page that just opened, then come back here. If you are creating an
              account, confirm your email address first — leave this window open while you do.
            </p>
            {/* A sign-in that can only be escaped by killing the process is a
                bug, so this is never hidden while one is pending. */}
            <button type="button" className="auth-secondary" onClick={onCancel} disabled={busy}>
              Cancel
            </button>
          </div>
        ) : unreachable ? (
          <div className="auth-actions">
            {/* The most common failure by far — it is every launch on a bad
                connection — so it gets the affordance that actually helps:
                retry in place, no restart, no signing in again. */}
            <button
              type="button"
              className="auth-primary"
              onClick={onRetry}
              disabled={busy}
              autoFocus
            >
              {busy ? 'Trying again…' : 'Retry'}
            </button>
            <button type="button" className="auth-link" onClick={onSignOut} disabled={busy}>
              Sign in as someone else
            </button>
          </div>
        ) : (
          <div className="auth-actions">
            <button
              type="button"
              className="auth-primary"
              onClick={onSignIn}
              disabled={busy}
              autoFocus
            >
              Sign in with JobBlynt
            </button>
            <button type="button" className="auth-secondary" onClick={onSignUp} disabled={busy}>
              Create account
            </button>
          </div>
        )}

        {status.message ? (
          <p className="auth-message" role="alert">
            {status.message}
          </p>
        ) : null}

        {!pending && !unreachable ? (
          <p className="auth-footnote">
            Opens in your browser, so this app never sees your password.
          </p>
        ) : null}

        {status.canPersist ? null : (
          <p className="auth-footnote auth-footnote-warn">
            This build cannot save your session, so you will be asked to sign in each time.
          </p>
        )}
      </section>
    </main>
  );
}
