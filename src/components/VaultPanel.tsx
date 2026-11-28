/**
 * The Second Brain: which folder is indexed, and what the model can pull out
 * of it.
 *
 * The tool console at the bottom runs a real tool call through the same path
 * the model uses. That is how this phase's acceptance criterion is checked
 * without waiting for a model to decide to call something — and it is also the
 * quickest way to see that a traversal is refused.
 */

import { useCallback, useEffect, useState, type JSX } from 'react';

import { api, describeError } from '../lib/ipc';
import type { ScoredChunk, ToolOutcome, VaultStatus } from '../lib/types';

interface VaultPanelProps {
  onError: (message: string | null) => void;
}

export function VaultPanel({ onError }: VaultPanelProps): JSX.Element {
  const [status, setStatus] = useState<VaultStatus | null>(null);
  const [path, setPath] = useState('');
  const [busy, setBusy] = useState(false);

  const [query, setQuery] = useState('');
  const [hits, setHits] = useState<ScoredChunk[] | null>(null);

  const [toolName, setToolName] = useState('search_vault');
  const [toolArgs, setToolArgs] = useState('{ "query": "performance", "limit": 3 }');
  const [outcome, setOutcome] = useState<ToolOutcome | null>(null);

  const load = useCallback(() => {
    void api
      .vaultStatus()
      .then((next) => {
        setStatus(next);
        setPath((current) => current || (next.path ?? ''));
      })
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [onError]);

  useEffect(load, [load]);

  const attach = useCallback(() => {
    setBusy(true);
    onError(null);
    api
      .setVaultPath(path.trim() === '' ? null : path.trim())
      .then(setStatus)
      .catch((raw: unknown) => onError(describeError(raw)))
      .finally(() => setBusy(false));
  }, [path, onError]);

  const rescan = useCallback(() => {
    setBusy(true);
    onError(null);
    api
      .rescanVault()
      .then(setStatus)
      .catch((raw: unknown) => onError(describeError(raw)))
      .finally(() => setBusy(false));
  }, [onError]);

  const search = useCallback(() => {
    if (query.trim() === '') return;
    onError(null);
    api
      .searchVault(query.trim(), 8)
      .then(setHits)
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [query, onError]);

  const runTool = useCallback(() => {
    onError(null);
    let parsed: Record<string, unknown>;
    try {
      parsed = JSON.parse(toolArgs || '{}') as Record<string, unknown>;
    } catch {
      onError('The tool arguments are not valid JSON.');
      return;
    }
    api
      .runTool(toolName, parsed)
      .then(setOutcome)
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [toolName, toolArgs, onError]);

  return (
    <div className="audio">
      <label className="select">
        <span>Obsidian vault folder</span>
        <div className="audio__bar">
          <input
            className="text-input"
            value={path}
            placeholder="C:\Users\you\Documents\SecondBrain_aiinterviewer"
            onChange={(event) => setPath(event.target.value)}
          />
          <button type="button" className="primary" onClick={attach} disabled={busy}>
            {status?.configured ? 'Change' : 'Attach'}
          </button>
        </div>
      </label>

      <p className="note">
        {status?.configured
          ? `${status.stats.files} notes · ${status.stats.chunks} sections · ${status.stats.embeddedChunks} embedded`
          : 'No vault attached yet. Nothing is read from anywhere else — only the folder you choose here.'}
      </p>

      {status?.configured ? <p className="note">{status.name ?? "Vault"} / {status.environment ?? "test"} / <span className="mono">{status.vaultId}</span></p> : null}

      {status?.lastError ? <p className="source__problem">{status.lastError}</p> : null}

      {status?.configured ? (
        <div className="audio__bar">
          <button type="button" className="toggle" onClick={rescan} disabled={busy || status.scanning}>
            {status.scanning ? 'Scanning…' : 'Rescan'}
          </button>
          {status.lastScan ? (
            <span className="note mono">
              last scan: {status.lastScan.indexed} indexed · {status.lastScan.unchanged} unchanged ·{' '}
              {status.lastScan.removed} removed · {status.lastScan.skipped} skipped
            </span>
          ) : null}
        </div>
      ) : null}

      <div className="tool-console">
        <h3>Search</h3>
        <div className="audio__bar">
          <input
            className="text-input"
            value={query}
            placeholder="allocator, rollout, retry semantics…"
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter') search();
            }}
          />
          <button type="button" className="toggle" onClick={search}>
            Search
          </button>
        </div>

        {hits ? (
          hits.length === 0 ? (
            <p className="note">Nothing matched. An empty vault returns nothing, which is correct.</p>
          ) : (
            <ol className="hits">
              {hits.map((hit) => (
                <li key={hit.id}>
                  <span className="mono muted">
                    {hit.path}
                    {hit.headingPath.length > 0 ? ` > ${hit.headingPath.join(' > ')}` : ''}
                  </span>
                  <p>{hit.text.slice(0, 240)}</p>
                </li>
              ))}
            </ol>
          )
        ) : null}
      </div>

      <div className="tool-console">
        <h3>Tool console</h3>
        <p className="note">
          Runs a real tool call through the same path the model uses. Try{' '}
          <code>get_note</code> with <code>{'{ "path": "../secrets.txt" }'}</code> — it is refused.
        </p>
        <div className="audio__bar">
          <input
            className="text-input text-input--narrow"
            value={toolName}
            onChange={(event) => setToolName(event.target.value)}
          />
          <input
            className="text-input"
            value={toolArgs}
            onChange={(event) => setToolArgs(event.target.value)}
          />
          <button type="button" className="toggle" onClick={runTool}>
            Run
          </button>
        </div>

        {outcome ? (
          <div className={`outcome ${outcome.ok ? '' : 'outcome--bad'}`}>
            <span className="note mono">
              {outcome.ok ? 'ok' : 'refused'} · {outcome.items} item
              {outcome.items === 1 ? '' : 's'} · {outcome.elapsedMs} ms
            </span>
            <pre>{outcome.content}</pre>
          </div>
        ) : null}
      </div>
    </div>
  );
}
