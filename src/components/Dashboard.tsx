/**
 * One place a person manages their own setup: their vault, their API keys,
 * their plan.
 *
 * Gated twice over. It renders nothing without a signed-in session **and** an
 * active plan, and every command behind it is gated again in Rust — a settings
 * surface guarded only by not rendering it is guarded by nothing.
 *
 * The two things it holds are the two most personal in the application, and
 * neither leaves this machine:
 *
 * - **The vault** is a folder on this disk. There is no account to connect and
 *   no credential to hand over: Obsidian stores a vault as ordinary files, so
 *   pointing at the folder *is* the integration. Anything else would be asking
 *   for credentials to a service that has no such thing.
 * - **The API keys** go to Windows Credential Manager, encrypted under this
 *   user's logon secret. They are never sent anywhere, never written to
 *   configuration, and never read back — the field below can set a key or clear
 *   one, and cannot show it.
 */

import { useCallback, useEffect, useState, type JSX } from 'react';
import { open } from '@tauri-apps/plugin-dialog';

import { api, describeError } from '../lib/ipc';
import type { AuthStatus, CredentialStatus, Provider, VaultStatus } from '../lib/types';
import { accountLabels } from '../lib/types';
import type { BillingController } from '../lib/useBilling';
import { usePlanGuard } from '../lib/planGuard';
import { BillingPanel } from './BillingPanel';
import { ProviderKeysCard } from './ProviderKeysCard';
import { COMMUNITY, communityApi } from '../lib/edition';
import { ProLock } from './EntitlementStrip';

const PROVIDERS: { id: Provider; label: string; help: string }[] = [
  {
    id: 'openai',
    label: 'OpenAI',
    help: 'Used for answers, understanding and embeddings, depending on your model routing.',
  },
  {
    id: 'openrouter',
    label: 'OpenRouter',
    help: 'An alternative route to many models. Optional if OpenAI covers every role.',
  },
];

export interface DashboardProps {
  auth: AuthStatus | null;
  billing: BillingController;
  onError: (message: string | null) => void;
}

export function Dashboard({ auth, billing, onError }: DashboardProps): JSX.Element {
  const { hasPlan } = usePlanGuard();
  const signedIn = auth?.state === 'signedIn';

  if (!signedIn) {
    return (
      <p className="note">
        Sign in to manage your vault and your keys.
      </p>
    );
  }

  return (
    <div className="dashboard">
      <AccountCard auth={auth} />
      {hasPlan ? (
        <>
          {COMMUNITY ? (
            <ProLock
              feature="Your vault"
              detail="Point JBWhisper at your Obsidian vault so answers are grounded in your own notes."
            />
          ) : (
            <VaultCard onError={onError} />
          )}
          {/* One keys card, not two. An administrator used to get a second
              top-level section titled "SecondBrain's provider keys" directly
              under their own — two headings a paragraph apart, both about
              keys, one of them about somebody else's. It read as a duplicate
              rather than as a different job. The shared keys are now folded
              into this card, behind a closed disclosure. */}
          <KeysCard onError={onError} admin={auth?.isAdmin ?? false} />
        </>
      ) : (
        <LockedCard billing={billing} />
      )}
    </div>
  );
}

/** Who you are. Read-only: the account itself lives on the account service. */
function AccountCard({ auth }: { auth: AuthStatus | null }): JSX.Element {
  const labels = auth?.account ? accountLabels(auth.account) : null;
  return (
    <section className="dash-card" aria-labelledby="dash-account">
      <h3 id="dash-account" className="dash-card__title">
        Account
      </h3>
      <p className="dash-card__lead">{labels?.primary ?? 'Signed in'}</p>
      {labels?.secondary ? <p className="note">{labels.secondary}</p> : null}
      {COMMUNITY ? (
        <p className="note">
          No account needed: your own OpenAI or OpenRouter key below pays for the AI, straight to the provider.
          JBWhisper Pro comes with the Essentials plan on JobBlynt.{' '}
          <button type="button" className="ent-link" onClick={() => void communityApi.openPro()}>
            Get JBWhisper Pro
          </button>
        </p>
      ) : (
        <p className="note">
          {auth?.emailVerified
            ? 'Email confirmed.'
            : 'Email not confirmed yet — check your inbox.'}
        </p>
      )}
    </section>
  );
}

/**
 * Shown in place of the settings when there is no plan.
 *
 * Not an error and not a dead end: the chooser is right here, and choosing
 * unlocks the rest of the page in place.
 */
function LockedCard({ billing }: { billing: BillingController }): JSX.Element {
  return (
    <section className="dash-card dash-card--locked" aria-labelledby="dash-locked">
      <h3 id="dash-locked" className="dash-card__title">
        Choose a plan to continue
      </h3>
      <p className="note">
        Your vault and your API keys are set up here. Both need an active plan.
      </p>
      <BillingPanel billing={billing} />
    </section>
  );
}

/**
 * The vault folder.
 *
 * A picker rather than a text field as the primary control — somebody typing a
 * Windows path by hand gets it wrong, and the failure ("no notes found") looks
 * like the application rather than the typo it is. The path is still shown, so
 * it is obvious which folder is attached.
 */
function VaultCard({ onError }: { onError: (message: string | null) => void }): JSX.Element {
  const [status, setStatus] = useState<VaultStatus | null>(null);
  const [busy, setBusy] = useState(false);

  const load = useCallback(() => {
    api
      .vaultStatus()
      .then(setStatus)
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [onError]);

  useEffect(load, [load]);

  const choose = useCallback(async () => {
    const picked = await open({ directory: true, multiple: false, title: 'Choose your vault' });
    if (typeof picked !== 'string') return;
    setBusy(true);
    onError(null);
    try {
      setStatus(await api.setVaultPath(picked));
    } catch (raw) {
      onError(describeError(raw));
    } finally {
      setBusy(false);
    }
  }, [onError]);

  const detach = useCallback(async () => {
    setBusy(true);
    onError(null);
    try {
      setStatus(await api.setVaultPath(null));
    } catch (raw) {
      onError(describeError(raw));
    } finally {
      setBusy(false);
    }
  }, [onError]);

  const attached = Boolean(status?.path);

  return (
    <section className="dash-card" aria-labelledby="dash-vault">
      <h3 id="dash-vault" className="dash-card__title">
        Your vault
      </h3>
      <p className="note">
        An Obsidian vault is an ordinary folder of Markdown files. Point at the
        folder and this application reads it directly — there is no account to
        connect and nothing to upload. It stays on this computer.
      </p>

      {attached ? (
        <p className="dash-card__value mono">{status?.path}</p>
      ) : (
        <p className="dash-card__lead">No vault attached yet</p>
      )}

      {status ? (
        <p className="note">
          {status.stats.files} note{status.stats.files === 1 ? '' : 's'} indexed ·{' '}
          {status.stats.chunks} passage{status.stats.chunks === 1 ? '' : 's'} searchable
        </p>
      ) : null}

      <div className="dash-card__actions">
        <button type="button" onClick={() => void choose()} disabled={busy}>
          {attached ? 'Choose a different folder' : 'Choose folder'}
        </button>
        {attached ? (
          <button type="button" onClick={() => void detach()} disabled={busy}>
            Detach
          </button>
        ) : null}
      </div>
    </section>
  );
}

/**
 * API keys.
 *
 * Set-or-clear only. The field never shows an existing key, because reading one
 * back out of Credential Manager into the renderer would put it somewhere it
 * does not need to be — and there is no reason to see a key you already set.
 *
 * An administrator also gets the shared keys every account runs on, but *in*
 * this card and closed by default rather than as a second section beside it.
 * They are a different job — operating the product rather than setting up your
 * own copy — and one that is done rarely, so it should be findable without
 * being in the way of the thing people actually came here for.
 */
function KeysCard({
  onError,
  admin,
}: {
  onError: (message: string | null) => void;
  admin: boolean;
}): JSX.Element {
  const [statuses, setStatuses] = useState<CredentialStatus[]>([]);
  // An account-level fact the backend already decided, reported per provider
  // because that is the shape the status list has. Reading it from the first
  // entry rather than recomputing it keeps one answer rather than two.
  const ownKeysAllowed = statuses[0]?.ownKeyAllowed ?? false;
  const prefersOwn = statuses[0]?.prefersOwnKeys ?? false;
  const [switching, setSwitching] = useState(false);
  const [vaultAvailable, setVaultAvailable] = useState(true);
  const [drafts, setDrafts] = useState<Partial<Record<Provider, string>>>({});
  const [busy, setBusy] = useState<Provider | null>(null);

  const load = useCallback(() => {
    api
      .credentialStatus()
      .then(setStatuses)
      .catch((raw: unknown) => onError(describeError(raw)));
    api.credentialVaultAvailable().then(setVaultAvailable).catch(() => setVaultAvailable(false));
  }, [onError]);

  useEffect(load, [load]);

  const choose = useCallback(
    async (prefer: boolean) => {
      setSwitching(true);
      onError(null);
      try {
        setStatuses(await api.setPreferOwnProviderKeys(prefer));
      } catch (raw) {
        onError(describeError(raw));
        // Re-read rather than trusting the toggle we just failed to move.
        load();
      } finally {
        setSwitching(false);
      }
    },
    [load, onError],
  );

  const save = useCallback(
    async (provider: Provider) => {
      const key = (drafts[provider] ?? '').trim();
      if (!key) return;
      setBusy(provider);
      onError(null);
      try {
        await api.storeCredential(provider, key);
        // Cleared immediately: a key sitting in React state is a key in a heap
        // dump, and it has already been handed to the only thing that needs it.
        setDrafts((previous) => ({ ...previous, [provider]: '' }));
        load();
      } catch (raw) {
        onError(describeError(raw));
      } finally {
        setBusy(null);
      }
    },
    [drafts, load, onError],
  );

  const clear = useCallback(
    async (provider: Provider) => {
      setBusy(provider);
      onError(null);
      try {
        await api.removeCredential(provider);
        load();
      } catch (raw) {
        onError(describeError(raw));
      } finally {
        setBusy(null);
      }
    },
    [load, onError],
  );

  return (
    <section className="dash-card" aria-labelledby="dash-keys">
      <h3 id="dash-keys" className="dash-card__title">
        Your API keys
      </h3>
      {COMMUNITY ? (
        <p className="note">
          JBWhisper Community runs on <strong>your own</strong> OpenAI or OpenRouter key. Paste at least one
          below: it goes straight to Windows Credential Manager on this PC and is only ever sent to that provider.
          Agent 02&rsquo;s voice and the live transcription need an OpenAI key; OpenRouter covers the written
          answers. Included AI comes with JBWhisper Pro.
        </p>
      ) : (
      <p className="note">
        JBWhisper runs on JobBlynt&rsquo;s keys within your plan&rsquo;s included
        allowance. Your own OpenAI or OpenRouter key is checked once with a
        small request, stored encrypted by JobBlynt and shown back only as a
        fingerprint. It is used when the included allowance is used up, or
        whenever you choose &ldquo;Mine&rdquo; below.
      </p>
      )}

      {/* The rule, said once at the top rather than repeated per provider.
          Both plans start on JBWhisper's models — a shipped installer carries
          no key, so there is nothing else to start on. Lifetime may switch. */}
      {COMMUNITY ? null : ownKeysAllowed ? (
        <fieldset className="key-choice">
          <legend>Which keys to use</legend>
          <label className="key-choice__option">
            <input
              type="radio"
              name="provider-keys"
              checked={!prefersOwn}
              disabled={switching}
              onChange={() => void choose(false)}
            />
            <span>
              <strong>JBWhisper&rsquo;s</strong>
              <span className="note">
                Included with your plan, within its allowance. Nothing to set
                up, and no provider bill of your own.
              </span>
            </span>
          </label>
          <label className="key-choice__option">
            <input
              type="radio"
              name="provider-keys"
              checked={prefersOwn}
              disabled={switching}
              onChange={() => void choose(true)}
            />
            <span>
              <strong>Mine</strong>
              <span className="note">
                Billed to your own provider account. Any provider you have not
                set a key for keeps using JBWhisper&rsquo;s, so nothing breaks
                halfway.
              </span>
            </span>
          </label>
        </fieldset>
      ) : (
        <p className="note">
          Your own keys come with the Essentials and Premium plans. Until then
          JBWhisper runs only on what your plan includes.
        </p>
      )}

      {vaultAvailable ? null : (
        <p className="dash-card__warn" role="alert">
          This build has no credential store, so a key entered here would not
          survive a restart.
        </p>
      )}

      <ul className="key-list">
        {PROVIDERS.map((provider) => {
          const status = statuses.find((entry) => entry.provider === provider.id);
          const configured = status?.configured ?? false;
          // Held by this account, whether or not it is the one in use.
          const hasOwn = status?.hasOwnKey ?? false;
          const usingOwn =
            status?.source === 'credential_manager' || (status?.source === 'hosted' && hasOwn && prefersOwn);
          const inputId = `key-${provider.id}`;
          return (
            <li key={provider.id} className="key">
              <div className="key__head">
                <label htmlFor={inputId} className="key__name">
                  {provider.label}
                </label>
                <span className={`pill ${configured ? 'pill--ok' : 'pill--muted'}`}>
                  {usingOwn ? 'your key' : configured ? 'included' : 'not set'}
                  {/* "included" covers both the leased key and a development
                      .env, because the difference does not change anything the
                      reader can act on. */}
                </span>
              </div>
              <p className="note">{provider.help}</p>
              {/* The state worth naming: a key that is stored and not being
                  used. Without this it reads as though it had been lost. */}
              {hasOwn && !usingOwn ? (
                <p className="note">
                  {ownKeysAllowed
                    ? 'Your key is saved. It takes over when your plan’s included allowance is used — or choose “Mine” above to use it now.'
                    : 'Your key is saved and not in use on this plan. It stays saved, and is used again on Essentials or Premium.'}
                </p>
              ) : null}
              <div className="key__row">
                <input
                  id={inputId}
                  type="password"
                  autoComplete="off"
                  spellCheck={false}
                  placeholder={configured ? 'Replace this key' : 'Paste your key'}
                  disabled={!ownKeysAllowed}
                  value={drafts[provider.id] ?? ''}
                  onChange={(event) =>
                    setDrafts((previous) => ({ ...previous, [provider.id]: event.target.value }))
                  }
                  onKeyDown={(event) => {
                    if (event.key === 'Enter') void save(provider.id);
                  }}
                />
                <button
                  type="button"
                  onClick={() => void save(provider.id)}
                  disabled={
                    !ownKeysAllowed ||
                    busy === provider.id ||
                    !(drafts[provider.id] ?? '').trim()
                  }
                >
                  Save
                </button>
                {hasOwn ? (
                  <button
                    type="button"
                    onClick={() => void clear(provider.id)}
                    disabled={busy === provider.id}
                  >
                    Remove
                  </button>
                ) : null}
              </div>
            </li>
          );
        })}
      </ul>

      {/* Absent rather than disabled for everybody else. A greyed-out control
          for an action somebody can never take is an invitation to wonder what
          they are missing. The role is checked again in Rust and a third time
          in the billing service. */}
      {admin ? <ProviderKeysCard onError={onError} /> : null}
    </section>
  );
}
