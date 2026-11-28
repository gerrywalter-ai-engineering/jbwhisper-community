/**
 * Looking at what is in the Second Brain, and at what search cannot reach yet.
 *
 * The counts panel says 53 notes, 135 chunks, 117 embedded. Those numbers are
 * honest but they are not actionable: "18 pending" tells somebody that part of
 * their vault is invisible to semantic search without telling them which part,
 * or letting them do anything about it. These two dialogs are the list behind
 * each number.
 *
 * Both are filtered the same way, by the note's top folder — the category the
 * ingest side files things under — and by a substring of the title or path. One
 * filter model for both, because they are the same list seen twice.
 *
 * The pending dialog is where vault text is sent to the embedding provider, and
 * that is the one place vault content leaves the machine. So it shows what
 * would be sent, in words, and sends only what was ticked.
 */

import { useCallback, useEffect, useMemo, useState, type JSX } from 'react';
import { createPortal } from 'react-dom';

import { api, describeError } from '../lib/ipc';
import { useDialog } from '../lib/useDialog';
import type { PendingReport, VaultNote } from '../lib/types';

/** Which notes the vault browser shows: everything, or one side of the line. */
type Coverage = 'all' | 'embedded' | 'pending';

/** A note, as much of one as the filter needs to see. */
interface Filterable {
  title: string;
  path: string;
  category: string;
}

/**
 * Does a note survive the filter row? `null` for `category` means no filter.
 *
 * Both dialogs filter the same way on purpose — they are the same list seen
 * twice, and a vault browser that matched on path while the pending dialog
 * matched on title would teach two meanings for one box.
 *
 * The query matches the path as well as the title because somebody who filed a
 * note under `Reference` looks for it by where they put it at least as often as
 * by what they called it.
 */
export function matches(note: Filterable, query: string, category: string | null): boolean {
  if (category !== null && note.category !== category) return false;

  const wanted = query.trim().toLowerCase();
  if (!wanted) return true;

  return note.title.toLowerCase().includes(wanted) || note.path.toLowerCase().includes(wanted);
}

// --- what is in the vault ----------------------------------------------------

export function VaultNotesDialog({
  onClose,
  onError,
}: {
  onClose: () => void;
  onError: (message: string | null) => void;
}): JSX.Element {
  const ref = useDialog(onClose);
  const [notes, setNotes] = useState<VaultNote[] | null>(null);
  const [query, setQuery] = useState('');
  const [category, setCategory] = useState<string | null>(null);
  const [coverage, setCoverage] = useState<Coverage>('all');

  const load = useCallback(() => {
    api
      .vaultNotes()
      .then(setNotes)
      .catch((raw: unknown) => {
        setNotes([]);
        onError(describeError(raw));
      });
  }, [onError]);

  useEffect(load, [load]);

  const categories = useMemo(() => countByCategory(notes ?? []), [notes]);

  const shown = useMemo(
    () =>
      (notes ?? []).filter((note) => {
        if (coverage === 'embedded' && note.embeddedChunks < note.chunks) return false;
        if (coverage === 'pending' && note.embeddedChunks >= note.chunks) return false;
        return matches(note, query, category);
      }),
    [notes, query, category, coverage],
  );

  const grouped = useMemo(() => groupByCategory(shown), [shown]);
  const shownChunks = shown.reduce((total, note) => total + note.chunks, 0);

  return (
    <Overlay onClose={onClose}>
      <div
        className="modal__panel modal__panel--wide"
        role="dialog"
        aria-modal="true"
        aria-labelledby="vault-notes-title"
        ref={ref}
        onMouseDown={(event) => event.stopPropagation()}
      >
        <div className="browse__head">
          <h4 id="vault-notes-title">In the Second Brain</h4>
          <button type="button" className="ghost" onClick={load}>
            refresh
          </button>
        </div>

        <Filters
          query={query}
          onQuery={setQuery}
          category={category}
          onCategory={setCategory}
          categories={categories}
          placeholder="Filter by title or path"
        >
          {/* Coverage is the question the counts panel raises and cannot
              answer: which of these notes can semantic search actually find. */}
          <div className="browse__coverage" role="group" aria-label="Coverage">
            {(['all', 'embedded', 'pending'] as const).map((option) => (
              <button
                key={option}
                type="button"
                className={coverage === option ? 'chip chip--on' : 'chip'}
                onClick={() => setCoverage(option)}
              >
                {COVERAGE_LABEL[option]}
              </button>
            ))}
          </div>
        </Filters>

        {notes === null ? (
          <p className="note">Reading the index…</p>
        ) : notes.length === 0 ? (
          <p className="note">
            Nothing is indexed yet. Add a document, or point the app at a vault that has some.
          </p>
        ) : shown.length === 0 ? (
          <p className="note">No note matches that filter.</p>
        ) : (
          <div className="browse__list">
            {grouped.map(([name, group]) => (
              <section key={name} className="browse__group">
                <h5>
                  {name}
                  <span className="note"> {group.length}</span>
                </h5>
                <ul>
                  {group.map((note) => (
                    <li key={note.path}>
                      <div className="browse__note">
                        <strong>{note.title}</strong>
                        <span className="browse__path mono">{note.path}</span>
                      </div>
                      <span className="browse__facts mono">
                        {note.chunks} chunks
                        {note.embeddedChunks < note.chunks ? (
                          <span className="ingest__lag">
                            {' '}
                            · {note.chunks - note.embeddedChunks} pending
                          </span>
                        ) : (
                          <span className="browse__ok"> · searchable</span>
                        )}
                        <span className="note"> · {formatWhen(note.modifiedAt)}</span>
                      </span>
                    </li>
                  ))}
                </ul>
              </section>
            ))}
          </div>
        )}

        <div className="modal__actions">
          <span className="note browse__total">
            {shown.length} of {notes?.length ?? 0} notes · {shownChunks} chunks
          </span>
          <button type="button" className="primary" onClick={onClose}>
            Close
          </button>
        </div>
      </div>
    </Overlay>
  );
}

const COVERAGE_LABEL: Record<Coverage, string> = {
  all: 'All',
  embedded: 'Searchable',
  pending: 'Pending',
};

// --- what semantic search cannot reach yet -----------------------------------

export function PendingDialog({
  onClose,
  onChanged,
  onError,
}: {
  onClose: () => void;
  /** Called after anything was embedded or removed, so the counts catch up. */
  onChanged: () => void;
  onError: (message: string | null) => void;
}): JSX.Element {
  const ref = useDialog(onClose);
  const [report, setReport] = useState<PendingReport | null>(null);
  const [chosen, setChosen] = useState<Set<string>>(new Set());
  const [query, setQuery] = useState('');
  const [category, setCategory] = useState<string | null>(null);
  const [busy, setBusy] = useState<'embedding' | 'removing' | null>(null);
  const [confirmRemoval, setConfirmRemoval] = useState(false);
  const [outcome, setOutcome] = useState<string | null>(null);

  const load = useCallback(() => {
    api
      .pendingEmbeddings()
      .then((next) => {
        setReport(next);
        // A note that is no longer pending must not stay ticked: the next
        // submit would ask the provider for work that is already done.
        const live = new Set(next.notes.map((note) => note.path));
        setChosen((previous) => new Set([...previous].filter((path) => live.has(path))));
      })
      .catch((raw: unknown) => {
        setReport(null);
        onError(describeError(raw));
      });
  }, [onError]);

  useEffect(load, [load]);

  const categories = useMemo(() => countByCategory(report?.notes ?? []), [report]);

  const shown = useMemo(
    () => (report?.notes ?? []).filter((note) => matches(note, query, category)),
    [report, query, category],
  );

  const toggle = useCallback((path: string) => {
    setChosen((previous) => {
      const next = new Set(previous);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });
    setConfirmRemoval(false);
  }, []);

  // Select-all acts on what is on screen, not on the whole vault. Ticking a box
  // you cannot see is how somebody deletes a folder they were not looking at.
  const allShownChosen = shown.length > 0 && shown.every((note) => chosen.has(note.path));
  const toggleShown = useCallback(() => {
    setChosen((previous) => {
      const next = new Set(previous);
      if (shown.every((note) => next.has(note.path))) {
        for (const note of shown) next.delete(note.path);
      } else {
        for (const note of shown) next.add(note.path);
      }
      return next;
    });
    setConfirmRemoval(false);
  }, [shown]);

  const chosenNotes = (report?.notes ?? []).filter((note) => chosen.has(note.path));
  const chosenChunks = chosenNotes.reduce((total, note) => total + note.pendingChunks, 0);

  const submit = useCallback(() => {
    const paths = [...chosen];
    if (paths.length === 0) return;
    setBusy('embedding');
    setOutcome(null);
    onError(null);

    api
      .embedNotes(paths)
      .then((result) => {
        setOutcome(
          result.embedded === 0
            ? 'Nothing was left to embed.'
            : `${result.embedded} ${
                result.embedded === 1 ? 'chunk is' : 'chunks are'
              } now in semantic search.`,
        );
        onChanged();
        load();
      })
      .catch((raw: unknown) => onError(describeError(raw)))
      .finally(() => setBusy(null));
  }, [chosen, load, onChanged, onError]);

  const remove = useCallback(() => {
    const paths = [...chosen];
    if (paths.length === 0) return;
    setBusy('removing');
    setOutcome(null);
    onError(null);

    api
      .deleteVaultNotes(paths)
      .then(() => {
        setOutcome(`${paths.length} ${paths.length === 1 ? 'note' : 'notes'} removed.`);
        setChosen(new Set());
        onChanged();
        load();
      })
      .catch((raw: unknown) => onError(describeError(raw)))
      .finally(() => {
        setBusy(null);
        setConfirmRemoval(false);
      });
  }, [chosen, load, onChanged, onError]);

  return (
    <Overlay onClose={onClose}>
      <div
        className="modal__panel modal__panel--wide"
        role="dialog"
        aria-modal="true"
        aria-labelledby="pending-title"
        ref={ref}
        onMouseDown={(event) => event.stopPropagation()}
      >
        <div className="browse__head">
          <h4 id="pending-title">Waiting for semantic search</h4>
          <button type="button" className="ghost" onClick={load} disabled={busy !== null}>
            refresh
          </button>
        </div>

        <p className="note">
          Keyword search already finds these. Semantic search does not, until their text has
          been embedded by <code>{report?.model ?? 'the embedding model'}</code>, which means
          sending it to{' '}
          {report ? (PROVIDER_NAME[report.provider] ?? report.provider) : 'the provider'}.
          Submit what you want searchable; remove what should not be in the vault at all.
        </p>

        {report && !report.embeddingAvailable ? (
          <p className="banner banner--error">
            There is no key for that provider, so nothing can be embedded yet. Add one in
            Settings and these notes will go in.
          </p>
        ) : null}

        {outcome ? <p className="browse__outcome">{outcome}</p> : null}

        <Filters
          query={query}
          onQuery={setQuery}
          category={category}
          onCategory={setCategory}
          categories={categories}
          placeholder="Filter by title or path"
        >
          <button
            type="button"
            className="chip"
            onClick={toggleShown}
            disabled={shown.length === 0}
          >
            {allShownChosen ? 'Clear these' : 'Select these'}
          </button>
        </Filters>

        {report === null ? (
          <p className="note">Reading the index…</p>
        ) : report.notes.length === 0 ? (
          <p className="note">
            Nothing is pending. Every chunk in the vault is embedded, and semantic search
            covers all of it.
          </p>
        ) : shown.length === 0 ? (
          <p className="note">No pending note matches that filter.</p>
        ) : (
          <ul className="pending__list">
            {shown.map((note) => (
              <li key={note.path} className={chosen.has(note.path) ? 'pending--on' : undefined}>
                <label>
                  <input
                    type="checkbox"
                    checked={chosen.has(note.path)}
                    onChange={() => toggle(note.path)}
                    disabled={busy !== null}
                  />
                  <span className="pending__body">
                    <span className="pending__head">
                      <strong>{note.title}</strong>
                      <span className="chip chip--flat">{note.category}</span>
                      <span className="ingest__lag mono">
                        {note.pendingChunks} of {note.chunks} pending
                      </span>
                    </span>
                    <span className="browse__path mono">{note.path}</span>
                    {note.sample ? <span className="pending__sample">{note.sample}</span> : null}
                  </span>
                </label>
              </li>
            ))}
          </ul>
        )}

        <div className="modal__actions pending__actions">
          <span className="note browse__total">
            {chosen.size === 0
              ? `${report?.totalPending ?? 0} chunks pending across ${
                  report?.notes.length ?? 0
                } notes`
              : `${chosen.size} ${
                  chosen.size === 1 ? 'note' : 'notes'
                } · ${chosenChunks} chunks selected`}
          </span>

          {/* Removal deletes the file, because the index is derived from the
              folder and anything less comes back on the next scan. Two clicks. */}
          {confirmRemoval ? (
            <>
              <button
                type="button"
                className="ghost"
                onClick={() => setConfirmRemoval(false)}
                disabled={busy !== null}
              >
                keep them
              </button>
              <button
                type="button"
                className="primary primary--stop"
                onClick={remove}
                disabled={busy !== null}
              >
                {busy === 'removing' ? 'Removing…' : `Delete ${chosen.size} from disk`}
              </button>
            </>
          ) : (
            <button
              type="button"
              className="ghost"
              onClick={() => setConfirmRemoval(true)}
              disabled={chosen.size === 0 || busy !== null}
            >
              remove from vault
            </button>
          )}

          <button
            type="button"
            className="primary"
            onClick={submit}
            disabled={
              chosen.size === 0 ||
              busy !== null ||
              confirmRemoval ||
              report?.embeddingAvailable === false
            }
          >
            {busy === 'embedding' ? 'Embedding…' : 'Submit to search'}
          </button>
        </div>

        {confirmRemoval ? (
          <p className="note modal__later">
            This deletes {chosen.size === 1 ? 'that note' : `those ${chosen.size} notes`} from
            the vault folder on disk. It cannot be undone from here.
          </p>
        ) : null}
      </div>
    </Overlay>
  );
}

/** Provider ids are wire values; these are what a person calls them. */
const PROVIDER_NAME: Record<string, string> = {
  openAi: 'OpenAI',
  openai: 'OpenAI',
  anthropic: 'Anthropic',
  google: 'Google',
  local: 'the local model',
};

// --- shared pieces -----------------------------------------------------------

/**
 * The dimmed backdrop, rendered on `document.body` rather than where it is
 * written.
 *
 * `position: fixed` resolves against the viewport only while no ancestor has a
 * transform, filter or backdrop-filter; any of those makes that ancestor the
 * containing block instead. Every panel in this window sits inside `.card`,
 * which sets `backdrop-filter: blur(12px)`. Left in place, the dialog therefore
 * centres itself inside the "Add to the Second Brain" card rather than on the
 * screen, and how far off that looks depends on where the card happens to fall
 * at the current window size — so it drifts with the resolution.
 *
 * A portal moves it out of the card, and `inset: 0` means the viewport again at
 * any size. The alternative was dropping the blur from every card in the
 * window, which is a large change to make for one dialog's sake.
 */
function Overlay({
  onClose,
  children,
}: {
  onClose: () => void;
  children: JSX.Element;
}): JSX.Element {
  return createPortal(
    <div className="modal" onMouseDown={onClose}>
      {children}
    </div>,
    document.body,
  );
}

/**
 * The filter row both dialogs use.
 *
 * Categories are chips rather than a dropdown: the count beside each one is
 * half the answer to "what is in here", and a closed dropdown hides it.
 */
function Filters({
  query,
  onQuery,
  category,
  onCategory,
  categories,
  placeholder,
  children,
}: {
  query: string;
  onQuery: (value: string) => void;
  category: string | null;
  onCategory: (value: string | null) => void;
  categories: [string, number][];
  placeholder: string;
  children?: JSX.Element | null;
}): JSX.Element {
  const total = categories.reduce((sum, [, count]) => sum + count, 0);

  return (
    <div className="browse__filters">
      <input
        type="search"
        className="browse__search"
        value={query}
        placeholder={placeholder}
        onChange={(event) => onQuery(event.target.value)}
      />
      <div className="browse__chips" role="group" aria-label="Category">
        <button
          type="button"
          className={category === null ? 'chip chip--on' : 'chip'}
          onClick={() => onCategory(null)}
        >
          All <span className="chip__count">{total}</span>
        </button>
        {categories.map(([name, count]) => (
          <button
            key={name}
            type="button"
            className={category === name ? 'chip chip--on' : 'chip'}
            onClick={() => onCategory(name)}
          >
            {name} <span className="chip__count">{count}</span>
          </button>
        ))}
      </div>
      {children}
    </div>
  );
}

/** Categories with how many notes are in each, in name order. */
export function countByCategory(notes: { category: string }[]): [string, number][] {
  const counts = new Map<string, number>();
  for (const note of notes) {
    counts.set(note.category, (counts.get(note.category) ?? 0) + 1);
  }
  return [...counts].sort(([a], [b]) => a.localeCompare(b));
}

function groupByCategory(notes: VaultNote[]): [string, VaultNote[]][] {
  const groups = new Map<string, VaultNote[]>();
  for (const note of notes) {
    const group = groups.get(note.category);
    if (group) group.push(note);
    else groups.set(note.category, [note]);
  }
  return [...groups].sort(([a], [b]) => a.localeCompare(b));
}

/**
 * When a note was last touched.
 *
 * The indexer records modification time as seconds since the epoch, as a
 * string. Older rows and tests carry an ISO timestamp instead, so both are
 * accepted, and anything else is shown as it was stored rather than as
 * "Invalid Date".
 */
export function formatWhen(stored: string): string {
  const raw = stored.trim();
  if (!raw) return 'unknown';

  const when = /^\d+$/.test(raw) ? new Date(Number(raw) * 1000) : new Date(raw);
  if (Number.isNaN(when.getTime())) return raw;

  return when.toLocaleDateString(undefined, {
    year: 'numeric',
    month: 'short',
    day: 'numeric',
  });
}
