/**
 * "Keep this interview?"
 *
 * Shown when capture stops, because that is the only moment somebody is
 * thinking about the interview they just had. Asking later means never asking.
 *
 * It asks rather than assumes. An interview may have gone badly, or be about
 * something the candidate does not want in their notes, and a vault that files
 * things without permission is a vault people become wary of putting anything
 * in.
 *
 * It also says what it would keep — lines, questions, answers — because
 * "save session?" with no numbers is a dialog people dismiss on reflex.
 */

import { useCallback, useState, type JSX } from 'react';

import keepArt from '../assets/art/keep.webp';
import { api, describeError } from '../lib/ipc';
import type { ArchivedInterview, Ingested, SessionSummary } from '../lib/types';

interface KeepSessionDialogProps {
  session: SessionSummary;
  onDone: (ingested: Ingested | null) => void;
  onError: (message: string | null) => void;
}

export function KeepSessionDialog({
  session,
  onDone,
  onError,
}: KeepSessionDialogProps): JSX.Element {
  const [busy, setBusy] = useState(false);
  // The archive is offered alongside filing rather than instead of it: they
  // keep different things, and somebody may reasonably want either or both.
  const [archived, setArchived] = useState<ArchivedInterview | null>(null);
  const [archiving, setArchiving] = useState(false);

  const archive = useCallback(() => {
    setArchiving(true);
    onError(null);

    api
      .archiveInterview(session.path)
      .then(setArchived)
      .catch((raw: unknown) => onError(describeError(raw)))
      .finally(() => setArchiving(false));
  }, [session.path, onError]);

  const keep = useCallback(() => {
    setBusy(true);
    onError(null);

    api
      .ingestSession(session.path)
      .then((ingested) => onDone(ingested))
      .catch((raw: unknown) => {
        onError(describeError(raw));
        setBusy(false);
      });
  }, [session.path, onDone, onError]);

  return (
    <div className="modal" role="dialog" aria-modal="true" aria-label="Keep this interview">
      <div className="modal__panel modal__panel--art">
        <img className="modal__art" src={keepArt} alt="" width={640} height={640} />
        <div className="modal__body">
        <h2>Keep this interview in your Second Brain?</h2>

        <p className="note">
          The questions you were asked and the answers you gave become notes in the
          vault, searchable in your next interview.
        </p>

        <dl className="modal__facts">
          <div>
            <dt>Transcript</dt>
            <dd className="mono">{session.transcriptLines} lines</dd>
          </div>
          <div>
            <dt>Questions</dt>
            <dd className="mono">{session.questions}</dd>
          </div>
          <div>
            <dt>Answers</dt>
            <dd className="mono">{session.answers}</dd>
          </div>
          <div>
            <dt>Length</dt>
            <dd className="mono">{minutes(session.durationMs)}</dd>
          </div>
        </dl>

        {/* Said plainly: this is the one place the whole interview leaves the
            machine in one piece, and somebody deciding should know that. */}
        <p className="note">
          Writing it up sends the transcript to the configured answer model once.
          The note itself stays on this machine.
        </p>

        {/* What an archive is, in the one sentence that distinguishes it from
            the vault: it keeps the interview, not the answers. */}
        <p className="note">
          Saving a copy keeps the transcript — and the audio, if you recorded any —
          under your account, with its own id. Nothing is sent anywhere.
        </p>

        {archived ? (
          <p className="note modal__archived">
            Saved as <span className="mono">{archived.id}</span> — {archived.transcriptLines}{' '}
            lines{archived.audioFiles > 0 ? `, ${archived.audioFiles} audio files` : ', no audio'}.
          </p>
        ) : null}

        <div className="modal__actions">
          <button type="button" className="ghost" onClick={() => onDone(null)} disabled={busy}>
            Not this one
          </button>
          <button
            type="button"
            className="ghost"
            onClick={archive}
            disabled={busy || archiving || archived !== null}
            title="Keep the transcript and audio under your account. Separate from the vault."
          >
            {archiving ? 'Saving…' : archived ? 'Saved' : 'Save a copy'}
          </button>
          <button type="button" className="primary" onClick={keep} disabled={busy}>
            {busy ? 'Writing it up…' : 'Keep it'}
          </button>
        </div>

        <p className="note modal__later">
          Declining keeps the session log on disk either way. You can add it later
          from the Second Brain panel.
        </p>
        </div>
      </div>
    </div>
  );
}

function minutes(ms: number): string {
  const total = Math.round(ms / 1000);
  if (total < 60) return `${total}s`;

  const mins = Math.floor(total / 60);
  const seconds = total % 60;
  return `${mins}m ${seconds}s`;
}
