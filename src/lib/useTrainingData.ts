/**
 * What training has kept, and what a person may do with it — spec §11.3, §14,
 * acceptance criteria 12 and 17.
 *
 * Mirrors `useReport` and `useDrift`: one place that knows the command names,
 * one busy flag, failures surfaced rather than swallowed. Both exports and both
 * imports go through here rather than through two panels, because they are the
 * same motion applied to two stores and a second pattern for the voice profile
 * would be a second thing to get wrong.
 *
 * An export is handed back as text rather than written to a file. Nothing in
 * this application writes to disk on somebody's behalf outside their own vault,
 * and a training export is a record of them talking — where it ends up is their
 * decision. The renderer shows it and copies it; it does not put it anywhere.
 *
 * The decisions are exported as plain functions above the hook, and none of
 * them needs a running backend to check.
 */

import { useCallback, useEffect, useState } from 'react';

import { api, describeError } from './ipc';
import type { TrainingImport, TrainingSessionRef } from './types';

/** Which store a copy came out of, so the box on screen can say what it is. */
export type ExportKind = 'training' | 'voice';

/** A copy, and what it is a copy of. */
export interface Exported {
  kind: ExportKind;
  text: string;
}

/**
 * The sessions there is any point offering a Delete beside.
 *
 * A session still running is not deletable: it is being written to, and the
 * only thing that ends it is Stop. Offering the button and having it fail would
 * teach somebody that Delete is unreliable rather than that this one is busy.
 */
export function deletableSessions(
  sessions: readonly TrainingSessionRef[],
): TrainingSessionRef[] {
  return sessions.filter((session) => session.endedAtMs !== null);
}

/**
 * Whether there is anything worth putting a Reset in front of.
 *
 * With nothing recorded, Reset is a button that deletes nothing and asks for a
 * confirmation first. The card says so in words instead.
 */
export function hasSomethingToDelete(sessions: readonly TrainingSessionRef[]): boolean {
  return sessions.length > 0;
}

export interface TrainingData {
  /** Every session on this machine, newest first, running ones included. */
  sessions: TrainingSessionRef[];
  /** The copy on screen, or `null` when nothing has been exported. */
  exported: Exported | null;
  /** Whether the copy on screen has been put on the clipboard. */
  copied: boolean;
  /**
   * What the last import did, or `null` before one.
   *
   * Kept because an import can quietly do less than it looks like it did: an
   * archive holding four sittings a newer build wrote imports none of them and
   * raises nothing, and the counts are the only way anybody would know.
   */
  imported: TrainingImport | null;
  busy: boolean;
  refresh: () => void;
  exportTraining: () => void;
  exportVoice: () => void;
  importTraining: (text: string) => void;
  importVoice: (text: string) => void;
  deleteSession: (id: string) => void;
  resetTraining: () => void;
  /** Put the copy on screen on the clipboard. */
  copy: () => void;
  /** Take the copy off the screen. It is somebody's own speech. */
  clearExport: () => void;
}

/**
 * @param onError  where a failure is shown.
 * @param onChanged  called after anything that changes what is stored, so
 *   whoever holds the review queue and the voice profile re-reads them. A reset
 *   can empty both, and a panel still showing what was there is a panel saying
 *   the delete did not work.
 */
export function useTrainingData(
  onError: (message: string | null) => void,
  onChanged: () => void,
): TrainingData {
  const [sessions, setSessions] = useState<TrainingSessionRef[]>([]);
  const [exported, setExported] = useState<Exported | null>(null);
  const [copied, setCopied] = useState(false);
  const [imported, setImported] = useState<TrainingImport | null>(null);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(() => {
    void api
      .trainingSessions()
      .then(setSessions)
      .catch(() => {
        // Signed out, or nothing has ever been recorded. Neither is worth an
        // error banner on a card somebody has not touched.
      });
  }, []);

  useEffect(refresh, [refresh]);

  /** Take a copy out of one of the two stores and put it on screen. */
  const takeCopy = useCallback(
    (kind: ExportKind, read: () => Promise<string>) => {
      setBusy(true);
      setCopied(false);
      onError(null);
      void read()
        .then((text) => setExported({ kind, text }))
        .catch((raw: unknown) => onError(describeError(raw)))
        .finally(() => setBusy(false));
    },
    [onError],
  );

  /** Run something that changes what is stored, then re-read everything. */
  const change = useCallback(
    (action: () => Promise<unknown>) => {
      setBusy(true);
      onError(null);
      void action()
        .catch((raw: unknown) => onError(describeError(raw)))
        .finally(() => {
          setBusy(false);
          refresh();
          onChanged();
        });
    },
    [onChanged, onError, refresh],
  );

  /** The import, which reports what it did rather than only whether it ran. */
  const runImport = useCallback(
    (text: string) => {
      setBusy(true);
      setImported(null);
      onError(null);
      void api
        .importTrainingData(text)
        .then(setImported)
        .catch((raw: unknown) => onError(describeError(raw)))
        .finally(() => {
          setBusy(false);
          refresh();
          onChanged();
        });
    },
    [onChanged, onError, refresh],
  );

  return {
    sessions,
    exported,
    copied,
    imported,
    busy,
    refresh,
    exportTraining: useCallback(
      () => takeCopy('training', () => api.exportTrainingData()),
      [takeCopy],
    ),
    exportVoice: useCallback(
      () => takeCopy('voice', () => api.exportVoiceProfile()),
      [takeCopy],
    ),
    importTraining: runImport,
    importVoice: useCallback(
      (text: string) => {
        setImported(null);
        change(() => api.importVoiceProfile(text));
      },
      [change],
    ),
    deleteSession: useCallback(
      (id: string) => change(() => api.deleteTrainingSession(id)),
      [change],
    ),
    resetTraining: useCallback(() => change(() => api.resetTrainingData()), [change]),
    copy: useCallback(() => {
      const text = exported?.text;
      if (text === undefined) return;
      // Guarded rather than assumed: the clipboard is not there in every
      // window this application can be opened in, and a copy that throws
      // would take the card down with it. The text is on screen either way.
      const clipboard = navigator.clipboard as Clipboard | undefined;
      if (clipboard === undefined) return;

      void clipboard
        .writeText(text)
        .then(() => setCopied(true))
        .catch((raw: unknown) => onError(describeError(raw)));
    }, [exported, onError]),
    clearExport: useCallback(() => {
      setExported(null);
      setCopied(false);
    }, []),
  };
}
