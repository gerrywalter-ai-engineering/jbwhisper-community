/**
 * Adding things to the Second Brain.
 *
 * Two ways in, and they land in the same place. A document somebody uploads and
 * an interview that just finished both become an ordinary note in the vault,
 * indexed by the same indexer — there is no second store.
 *
 * The counts after every ingest are the point. "Added" on its own does not tell
 * you whether retrieval can actually find it; files and chunks do, and the
 * embedded count says whether semantic search covers it yet.
 *
 * Two of those counts are questions, so they are buttons as well as figures:
 * "53 notes" invites "which ones", and "18 pending" invites "which ones, and
 * can I do something about it". A number that raises a question it cannot
 * answer is a number somebody learns to ignore.
 *
 * A count that opens something is not discoverable on its own, though — it
 * looks exactly like the number it replaced, which is the point of it and also
 * the problem with it. So the same two lists have named buttons in the bar, and
 * the pending one is there even at nothing pending: "is any of my vault missing
 * from search" is a question worth being able to ask and hear no to. Both open
 * a list in [`VaultDialogs`].
 */

import { useCallback, useEffect, useState, type JSX } from 'react';
import { open } from '@tauri-apps/plugin-dialog';
import { listen } from '@tauri-apps/api/event';

import { api, describeError } from '../lib/ipc';
import type { Ingested, RecoverableSession, VaultStatus } from '../lib/types';
import { PendingDialog, VaultNotesDialog } from './VaultDialogs';

/** What the picker will accept, matching what the backend can read. */
const FILTERS = [
  {
    name: 'Documents and images',
    extensions: ['pdf', 'docx', 'md', 'markdown', 'txt', 'text', 'csv', 'log', 'png', 'jpg', 'jpeg', 'webp'],
  },
];

interface IngestPanelProps {
  onError: (message: string | null) => void;
}

export function IngestPanel({ onError }: IngestPanelProps): JSX.Element {
  const [status, setStatus] = useState<VaultStatus | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [added, setAdded] = useState<Ingested[]>([]);
  const [imports, setImports] = useState<Array<{ document_id: string; original_filename: string; status: string; error: string | null; warnings: string[] }>>([]);
  const [sessions, setSessions] = useState<RecoverableSession[]>([]);
  const [browsing, setBrowsing] = useState(false);
  const [reviewingPending, setReviewingPending] = useState(false);

  const refresh = useCallback(() => {
    void api.vaultStatus().then(setStatus).catch(() => {
      // The vault panel above reports a broken vault; this one need not shout.
    });
    void api.documentImports().then(setImports).catch(() => {});
    void api.recoverableSessions().then(setSessions).catch(() => {});
  }, []);

  useEffect(refresh, [refresh]);

  // Dropping a file on the window is the natural gesture, and Tauri gives real
  // paths for it — an HTML file input would not.
  useEffect(() => {
    const subscription = listen<{ paths?: string[] }>('tauri://drag-drop', (event) => {
      const paths = event.payload.paths ?? [];
      if (paths.length > 0) void ingestAll(paths);
    });

    return () => {
      void subscription.then((unlisten) => {
        unlisten();
      });
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const ingestAll = useCallback(
    async (paths: string[]) => {
      onError(null);

      for (const path of paths) {
        setBusy(path);
        try {
          const ingested = await api.ingestDocument(path);
          setAdded((previous) => [ingested, ...previous].slice(0, 8));
        } catch (raw) {
          // One bad file must not abandon the rest of a multi-file drop.
          onError(`${shortName(path)}: ${describeError(raw)}`);
        }
      }

      setBusy(null);
      refresh();
    },
    [onError, refresh],
  );

  const pick = useCallback(() => {
    void open({ multiple: true, filters: FILTERS })
      .then((chosen) => {
        if (!chosen) return;
        return ingestAll(Array.isArray(chosen) ? chosen : [chosen]);
      })
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [ingestAll, onError]);

  const keepSession = useCallback(
    (path: string) => {
      setBusy(path);
      onError(null);

      void api
        .ingestSession(path)
        .then((ingested) => setAdded((previous) => [ingested, ...previous].slice(0, 8)))
        .catch((raw: unknown) => onError(describeError(raw)))
        .finally(() => {
          setBusy(null);
          refresh();
        });
    },
    [onError, refresh],
  );

  const stats = status?.stats;
  const ready = status?.configured ?? false;
  // Chunks the index holds that semantic search cannot yet reach.
  const pending = stats ? Math.max(0, stats.chunks - stats.embeddedChunks) : 0;

  return (
    <div className="ingest">
      <div className="audio__bar ingest__bar">
        <button type="button" className="primary" onClick={pick} disabled={!ready || busy !== null}>
          {busy ? 'Reading…' : 'Add documents'}
        </button>
        <button
          type="button"
          className="secondary"
          onClick={() => setBrowsing(true)}
          disabled={!ready}
        >
          Browse vault
        </button>
        <button
          type="button"
          className={pending > 0 ? 'secondary secondary--warn' : 'secondary'}
          onClick={() => setReviewingPending(true)}
          disabled={!ready}
        >
          Pending{pending > 0 ? ` · ${pending}` : ''}
        </button>
        <span className="note">
          {ready
            ? 'PDF, Word (.docx), text, Markdown and images. Or drop them on this window.'
            : 'Choose a vault above first — there is nowhere to put a note yet.'}
        </span>
      </div>

      {/* The counts. "Added" alone does not tell you retrieval can find it. */}
      <dl className="ingest__counts">
        <div>
          <dt>Notes in the vault</dt>
          <dd className="mono">
            <button
              type="button"
              className="ingest__count-open"
              onClick={() => setBrowsing(true)}
              disabled={!ready}
              title="See everything that is in the Second Brain"
            >
              {stats?.files ?? 0}
            </button>
          </dd>
        </div>
        <div>
          <dt>Searchable chunks</dt>
          <dd className="mono">{stats?.chunks ?? 0}</dd>
        </div>
        <div>
          <dt>Embedded for semantic search</dt>
          <dd className="mono">
            {stats?.embeddedChunks ?? 0}{' '}
            {pending > 0 ? (
              <button
                type="button"
                className="ingest__lag ingest__count-open"
                onClick={() => setReviewingPending(true)}
                disabled={!ready}
                title="See what semantic search cannot reach yet"
              >
                · {pending} pending
              </button>
            ) : null}
          </dd>
        </div>
      </dl>

      {busy ? <p className="note">Reading {shortName(busy)} and preserving its complete content…</p> : null}

      {imports.length > 0 ? (
        <div className="ingest__added">
          <h3>Document processing</h3>
          <ul>{imports.map((item) => (
            <li key={item.document_id}>
              <strong>{item.original_filename}</strong>
              <p className="note">{item.status === 'ready' ? 'Ready for keyword and semantic search' : item.status === 'embedding_pending' || item.status === 'indexed' ? 'Keyword indexed; semantic embeddings pending' : item.status === 'failed' ? 'Import failed ? add the same file again to retry safely' : `Processing state: ${item.status}. Add the same file again to resume.`}</p>
              {item.error ? <p role="alert">{item.error}</p> : null}
              {item.warnings.map((warning) => <p className="note" key={warning}>{warning}</p>)}
            </li>
          ))}</ul>
        </div>
      ) : null}

      {added.length > 0 ? (
        <div className="ingest__added">
          <h3>Just added</h3>
          <ul>
            {added.map((item) => (
              <li key={`${item.path}-${item.bytes}`}>
                <strong>{item.title}</strong>
                <span className="ingest__where mono">{item.path}</span>
                {item.summary ? <p className="note">{item.summary}</p> : null}
                <p className="note mono">
                  {item.vaultFiles} notes · {item.vaultChunks} chunks · {item.embeddedChunks} embedded
                </p>
              </li>
            ))}
          </ul>
        </div>
      ) : null}

      {/* Offered, never automatic. An interview may have gone badly, or be
          about something somebody does not want in their notes. */}
      {sessions.length > 0 ? (
        <div className="ingest__sessions">
          <h3>Interviews not yet in the Second Brain</h3>
          <ul>
            {sessions.slice(0, 5).map((session) => (
              <li key={session.path}>
                <div>
                  <strong>{session.name}</strong>
                  <span className="note">
                    {' '}
                    {session.transcriptLines} lines · {session.questions} questions ·{' '}
                    {session.answers} answers
                  </span>
                </div>
                <button
                  type="button"
                  className="ghost"
                  onClick={() => keepSession(session.path)}
                  disabled={!ready || busy !== null}
                >
                  keep
                </button>
              </li>
            ))}
          </ul>
        </div>
      ) : null}

      {browsing ? (
        <VaultNotesDialog onClose={() => setBrowsing(false)} onError={onError} />
      ) : null}

      {reviewingPending ? (
        <PendingDialog
          onClose={() => setReviewingPending(false)}
          onChanged={refresh}
          onError={onError}
        />
      ) : null}
    </div>
  );
}

function shortName(path: string): string {
  const parts = path.split(/[\\/]/);
  return parts[parts.length - 1] ?? path;
}
