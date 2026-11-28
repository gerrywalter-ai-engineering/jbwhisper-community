import { describe, expect, it } from 'vitest';

import { accountLabels, gateView, isUnlocked, type AuthState, type AuthStatus } from './types';

function status(state: AuthState, extra: Partial<AuthStatus> = {}): AuthStatus {
  return {
    state,
    account: null,
    emailVerified: false,
    message: null,
    canPersist: true,
    isAdmin: false,
    ...extra,
  };
}

describe('the sign-in gate', () => {
  it('shows nothing at all until the launch check-in answers', () => {
    // Not a spinner, not the app, not the sign-in page. Either wrong screen
    // flashing past is worse than a moment of nothing.
    expect(gateView(null)).toBe('waiting');
  });

  it('opens the app only when signed in', () => {
    expect(gateView(status('signedIn'))).toBe('app');
    expect(isUnlocked(status('signedIn'))).toBe(true);
  });

  it('holds every other state at the gate', () => {
    for (const state of ['signedOut', 'signingIn', 'unreachable'] as const) {
      expect(gateView(status(state))).toBe('gate');
      expect(isUnlocked(status(state))).toBe(false);
    }
  });

  it('treats an unreachable account service as locked, not as signed out', () => {
    // The distinction is the whole reason `unreachable` exists: the user did
    // nothing wrong and the useful action is Retry, but they are still not in.
    const unreachable = status('unreachable', {
      account: { email: 'ada@example.com', displayName: null },
      message: "Couldn't reach the account service.",
    });

    expect(gateView(unreachable)).toBe('gate');
    expect(isUnlocked(unreachable)).toBe(false);
    // The account survives so the gate can say whose session it is retrying.
    expect(unreachable.account?.email).toBe('ada@example.com');
  });

  it('never carries anything token-shaped across the boundary', () => {
    const keys = Object.keys(status('signedIn'));
    for (const forbidden of ['accessToken', 'idToken', 'refreshToken', 'token', 'nonce']) {
      expect(keys).not.toContain(forbidden);
    }
  });
});

describe('the account strip', () => {
  it('shows the name above the address when they differ', () => {
    expect(accountLabels({ email: 'ada@example.com', displayName: 'Ada Lovelace' })).toEqual({
      primary: 'Ada Lovelace',
      secondary: 'ada@example.com',
    });
  });

  it('shows the address alone when there is no name', () => {
    expect(accountLabels({ email: 'ada@example.com', displayName: null })).toEqual({
      primary: 'ada@example.com',
      secondary: null,
    });
  });

  it('does not print the address twice when the name IS the address', () => {
    // Keycloak returns exactly this for a profile with no first or last name.
    expect(accountLabels({ email: 'ada@example.com', displayName: 'ada@example.com' })).toEqual({
      primary: 'ada@example.com',
      secondary: null,
    });
  });

  it('treats a blank name as no name', () => {
    expect(accountLabels({ email: 'ada@example.com', displayName: '   ' })).toEqual({
      primary: 'ada@example.com',
      secondary: null,
    });
  });
});
