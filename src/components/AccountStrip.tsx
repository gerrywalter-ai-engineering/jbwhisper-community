/**
 * Who is signed in, and the way out.
 *
 * Deliberately small: the email, whether it is verified, and Sign out. This is
 * not an account portal, and everything else about the account belongs on the
 * account service's own pages rather than smuggled into an interview tool.
 */

import type { JSX } from 'react';

import { accountLabels, type AuthStatus } from '../lib/types';
import { COMMUNITY } from '../lib/edition';

export interface AccountStripProps {
  status: AuthStatus | null;
  busy: boolean;
  onSignOut: () => void;
}

export function AccountStrip({ status, busy, onSignOut }: AccountStripProps): JSX.Element | null {
  if (!status?.account) return null;

  const { primary, secondary } = accountLabels(status.account);

  return (
    <div className="account-strip">
      <div className="account-identity">
        <span className="account-name">{primary}</span>
        {secondary ? <span className="account-email">{secondary}</span> : null}
      </div>

      {status.emailVerified ? (
        <span className="account-badge" title="Email address confirmed">
          Verified
        </span>
      ) : null}

      {COMMUNITY ? null : (
        <button type="button" className="account-signout" onClick={onSignOut} disabled={busy}>
          {busy ? 'Signing out…' : 'Sign out'}
        </button>
      )}
    </div>
  );
}
