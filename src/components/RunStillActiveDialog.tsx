/**
 * "Your interview is still running."
 *
 * Two moments ask the same question. The idle watchdog: something has been
 * listening for a whole idle window and nothing was heard or answered — a
 * capture left on, a Live interviewer nobody is answering. And the start
 * safeguard: somebody pressed Start interview while an older run is still up,
 * which used to either fail or quietly stack the two.
 *
 * Either way the dialog says what is running, in plain words, and offers to
 * stop all of it in one press. Stopping is the primary action because a run
 * nobody is using is the one that keeps the microphone open and the meter on.
 */

import type { JSX } from 'react';

import interviewArt from '../assets/art/interview.webp';
import { formatIdle, type IdleRunNotice } from '../lib/runWatchdog';

interface RunStillActiveDialogProps {
  /** `idle`: the watchdog fired. `start`: a new interview would stack on this. */
  mode: 'idle' | 'start';
  notice: IdleRunNotice;
  busy: boolean;
  error: string | null;
  onStop: () => void;
  /** Idle: keep running (snooze). Start: cancel the start. */
  onKeep: () => void;
}

export function RunStillActiveDialog({
  mode,
  notice,
  busy,
  error,
  onStop,
  onKeep,
}: RunStillActiveDialogProps): JSX.Element {
  const idle = mode === 'idle';

  return (
    <div
      className="modal"
      role="alertdialog"
      aria-modal="true"
      aria-label={idle ? notice.title : 'Something is already running'}
    >
      <div className="modal__panel modal__panel--art run-alert">
        <img className="modal__art" src={interviewArt} alt="" width={640} height={640} />
        <div className="modal__body">
          <h2>{idle ? notice.title : 'Something is already running'}</h2>

          <p className="note">
            {idle
              ? `Nothing has been heard or answered for ${formatIdle(notice.idleMs)}.`
              : 'Stop it before the new interview starts, so the two do not run on top of each other.'}
          </p>

          <ul className="run-alert__list">
            {notice.running.map((line) => (
              <li key={line}>
                <span className="dot dot--warn" aria-hidden="true" />
                {line}
              </li>
            ))}
          </ul>

          {error ? <p className="banner banner--error">{error}</p> : null}

          <div className="modal__actions">
            <button type="button" className="ghost" onClick={onKeep} disabled={busy}>
              {idle ? 'Keep running' : 'Cancel'}
            </button>
            <button type="button" className="primary" onClick={onStop} disabled={busy} autoFocus>
              {busy ? 'Stopping…' : idle ? 'Stop the run' : 'Stop it and continue'}
            </button>
          </div>

          <p className="note modal__later">
            {idle
              ? 'Stopping ends the Live interviewer, training, the interview, transcription and capture, in that order.'
              : 'Stopping ends everything listed above, then the interview set-up opens.'}
          </p>
        </div>
      </div>
    </div>
  );
}
