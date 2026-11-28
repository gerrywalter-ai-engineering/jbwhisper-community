/**
 * The product's own provider keys, and the button that rotates them.
 *
 * Administrators only, and absent rather than disabled for everybody else — a
 * greyed-out control for an action somebody can never take is an invitation to
 * wonder what they are missing.
 *
 * Rendered as a closed disclosure *inside* the "Your API keys" card rather than
 * as a card beside it. Two sibling sections both headed with the word "keys"
 * read as one thing said twice, and the reader has to work out which of them
 * their own key goes in. These are somebody else's keys and a rarer job, so
 * they nest under the card they are a footnote to.
 *
 * This screen is not the gate. `isAdmin` decides whether it renders; Rust
 * checks the role again before calling, and the billing service checks it a
 * third time from the verified access token before writing anything. A renderer
 * that lied here would reach a refusal, not a privilege.
 *
 * # What these keys are
 *
 * These are the defaults every account runs on: pay-as-you-go stays on them
 * because the metered minute is buying them, and Lifetime starts on them and
 * may switch to its own. A shipped installer carries none — a key inside one is
 * a key every customer already has — so the billing service leases them out an
 * hour at a time.
 *
 * That is what makes rotation cheap enough to do routinely. No desktop stores a
 * key, so replacing one is a single write: every client picks the new one up
 * within the hour, and the old one keeps working through a grace window so
 * nobody is cut off in the middle of an interview.
 */

import { useCallback, useEffect, useState, type JSX } from 'react';

import { api, describeError } from '../lib/ipc';
import type { Provider, ProviderKeyRecord } from '../lib/types';

const ROTATABLE: { id: Provider; label: string }[] = [
  { id: 'openai', label: 'OpenAI' },
  { id: 'openrouter', label: 'OpenRouter' },
];

/** What each state means for the person who has to act on it. */
const STATE_COPY: Record<ProviderKeyRecord['state'], string> = {
  current: 'in use',
  retiring: 'still honoured',
  retired: 'safe to delete',
};

export interface ProviderKeysCardProps {
  onError: (message: string | null) => void;
}

export function ProviderKeysCard({ onError }: ProviderKeysCardProps): JSX.Element {
  const [records, setRecords] = useState<ProviderKeyRecord[]>([]);
  const [drafts, setDrafts] = useState<Partial<Record<Provider, string>>>({});
  const [busy, setBusy] = useState<Provider | null>(null);
  const [confirming, setConfirming] = useState<Provider | null>(null);
  const [unavailable, setUnavailable] = useState<string | null>(null);

  const load = useCallback(() => {
    api
      .providerKeys()
      .then((next) => {
        setRecords(next);
        setUnavailable(null);
      })
      .catch((raw: unknown) => {
        // Reported in place rather than as a global error. A deployment with no
        // sealing secret configured is a valid one, and this card saying so is
        // more useful than a banner over the whole screen.
        setUnavailable(describeError(raw));
      });
  }, []);

  useEffect(load, [load]);

  const rotate = useCallback(
    async (provider: Provider) => {
      const key = (drafts[provider] ?? '').trim();
      if (!key) return;
      setBusy(provider);
      onError(null);
      try {
        await api.rotateProviderKey(provider, key);
        // Cleared immediately. A live credential sitting in a text field after
        // it has been used is a live credential on somebody's screen.
        setDrafts((current) => ({ ...current, [provider]: '' }));
        setConfirming(null);
        load();
      } catch (raw) {
        onError(describeError(raw));
      } finally {
        setBusy(null);
      }
    },
    [drafts, load, onError],
  );

  return (
    // A disclosure inside the keys card rather than a card of its own. This
    // used to be a second top-level section immediately under "Your API keys",
    // and two headings a paragraph apart, both about keys, read as the same
    // thing said twice. Closed by default: an administrator rotates a shared
    // key a handful of times a year and sets up their own machine once.
    <details className="key-admin">
      <summary className="key-admin__summary">
        <span className="key-admin__title">JBWhisper&rsquo;s shared keys</span>
        <span className="pill pill--muted">administrator</span>
      </summary>

      <p className="note">
        The models every account runs on by default &mdash; not yours, and not
        used by this machine unless you chose JBWhisper&rsquo;s above. Held by
        the billing service and leased to each desktop for an hour at a time, so
        no installer carries a key and nothing stores one on disk.
      </p>

      {unavailable ? (
        <p className="dash-card__warn" role="alert">
          {unavailable}
        </p>
      ) : null}

      <ol className="key-history">
        {records.length === 0 && !unavailable ? (
          <li className="note">
            No keys installed yet. Until one is, no account has models to run
            on unless it brings its own.
          </li>
        ) : null}
        {records.map((record) => (
          <li key={`${record.provider}-${record.version}`} className="key-history__row">
            <span className="key-history__name">
              {record.provider} v{record.version}
            </span>
            {/* The last four characters, which is what an operator matches
                against the provider's own dashboard when deciding which key to
                delete. Nothing else about the key ever leaves the service. */}
            <code className="key-history__hint">&hellip;{record.hint}</code>
            <span className={`pill pill--${record.state === 'current' ? 'ok' : 'muted'}`}>
              {STATE_COPY[record.state]}
            </span>
          </li>
        ))}
      </ol>

      <ul className="key-list">
        {ROTATABLE.map((provider) => {
          const inputId = `rotate-${provider.id}`;
          const draft = (drafts[provider.id] ?? '').trim();
          const isConfirming = confirming === provider.id;
          return (
            <li key={provider.id} className="key">
              <div className="key__head">
                <label htmlFor={inputId} className="key__name">
                  Replace the {provider.label} key
                </label>
              </div>
              <div className="key__row">
                <input
                  id={inputId}
                  type="password"
                  autoComplete="off"
                  spellCheck={false}
                  placeholder={`New ${provider.label} key`}
                  value={drafts[provider.id] ?? ''}
                  onChange={(event) => {
                    setConfirming(null);
                    setDrafts((current) => ({
                      ...current,
                      [provider.id]: event.target.value,
                    }));
                  }}
                />
                {/* Two presses, because this one is hard to undo in the way
                    that matters: the key it replaces starts a grace-window
                    clock the moment this succeeds. */}
                {isConfirming ? (
                  <>
                    <button
                      type="button"
                      className="danger"
                      disabled={busy === provider.id}
                      onClick={() => void rotate(provider.id)}
                    >
                      {busy === provider.id ? 'Rotating…' : 'Confirm rotation'}
                    </button>
                    <button
                      type="button"
                      className="link"
                      disabled={busy === provider.id}
                      onClick={() => setConfirming(null)}
                    >
                      Cancel
                    </button>
                  </>
                ) : (
                  <button
                    type="button"
                    disabled={busy !== null || draft.length === 0}
                    onClick={() => setConfirming(provider.id)}
                  >
                    Rotate
                  </button>
                )}
              </div>
              {isConfirming ? (
                <p className="note">
                  Every desktop moves to this key within the hour. The one it
                  replaces keeps working for two hours, so nobody is cut off
                  mid-interview &mdash; wait for it to read &ldquo;safe to
                  delete&rdquo; above before removing it at {provider.label}.
                </p>
              ) : null}
            </li>
          );
        })}
      </ul>

      <p className="note">
        Create the replacement at the provider first, rotate here, then delete
        the old one once it reads &ldquo;safe to delete&rdquo;. Nothing needs
        redeploying and nobody has to reinstall.
      </p>
    </details>
  );
}
