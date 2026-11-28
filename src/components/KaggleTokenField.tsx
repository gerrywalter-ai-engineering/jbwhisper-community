/**
 * Community Edition: the person's own Kaggle API token.
 *
 * The live avatar runs MuseTalk on a free Kaggle GPU in the person's own Kaggle
 * account. Until a token is saved, "Agent 02 answers with live avatar" stays
 * greyed out. The token goes straight to Windows Credential Manager; it is
 * never written to a file or shown again.
 */
import { useCallback, useEffect, useState, type JSX } from 'react';

import { communityApi, type CommunityStatus } from '../lib/edition';

export function KaggleTokenField({ onError }: { onError: (message: string | null) => void }): JSX.Element {
  const [status, setStatus] = useState<CommunityStatus | null>(null);
  const [draft, setDraft] = useState('');
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    communityApi.status().then(setStatus).catch(() => undefined);
  }, []);

  const run = useCallback(
    async (action: () => Promise<CommunityStatus>) => {
      setBusy(true);
      onError(null);
      try {
        setStatus(await action());
        setDraft('');
      } catch (error) {
        onError(String((error as { message?: string }).message ?? error));
      } finally {
        setBusy(false);
      }
    },
    [onError],
  );

  return (
    <fieldset className="kaggle-token">
      <legend>Your Kaggle API token</legend>
      {status?.kaggleReady ? (
        <p className="note">
          A Kaggle token is saved in Windows Credential Manager. The live avatar runs on your own free Kaggle GPU.{' '}
          <button type="button" className="ent-link" disabled={busy} onClick={() => void run(communityApi.removeKaggleToken)}>
            Remove it
          </button>
        </p>
      ) : (
        <>
          <p className="note">
            The live avatar runs on a free GPU in your own Kaggle account. Create a token at kaggle.com → Settings →
            API → &ldquo;Generate New Token&rdquo; and paste it here. Until then &ldquo;Agent 02 answers with live
            avatar&rdquo; stays greyed out.
          </p>
          <div className="row">
            <input
              type="password"
              autoComplete="off"
              spellCheck={false}
              placeholder="Kaggle API token"
              value={draft}
              onChange={(event) => setDraft(event.target.value)}
            />
            <button
              type="button"
              disabled={busy || !draft.trim()}
              onClick={() => void run(() => communityApi.setKaggleToken(draft))}
            >
              Save token
            </button>
          </div>
        </>
      )}
    </fieldset>
  );
}
