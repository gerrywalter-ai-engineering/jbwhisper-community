/**
 * Your training data — spec §11.3 and §14, acceptance criteria 12 and 17.
 *
 * The last line of the specification's trainer action list is *Reset Training
 * Data*, and criterion 12 asks that a user be able to approve, reject, edit,
 * remove, rebuild, export, import, disable and reset. The first five have been
 * on the review and voice cards since phase 4. The rest are here.
 *
 * Three things this card exists to keep true.
 *
 * **Nothing is destroyed without saying what goes.** Every button that cannot
 * be taken back is armed by a first click that puts the sentence describing
 * what it will delete on screen, and does it on a second. That is the pattern
 * the vault dialog already uses for deleting notes, and it is used here for the
 * same reason: a modal that appears and is dismissed teaches somebody to
 * dismiss it, whereas a sentence that appears where the button was gets read.
 *
 * **An export is text, and it says so.** Nothing is written to disk on
 * somebody's behalf and nothing leaves the machine. The copy appears in a box
 * they can read, copy and check — which also means they can see exactly what
 * they would be handing over before they hand it anywhere.
 *
 * **What is kept is decided here too.** The retention window and the audio
 * switch of §11.3 live beside the delete buttons rather than under settings,
 * because "how long is this kept" and "how do I get rid of it" are the same
 * question asked twice.
 */

import { useCallback, useState, type JSX } from 'react';
import { About } from './About';

import type { DestructiveAction, TrainingImport, TrainingSessionRef } from '../lib/types';
import {
  DATA_NOTE,
  EXPORT_COPIED,
  EXPORT_HOW,
  EXPORT_TRAINING_NOTE,
  EXPORT_VOICE_NOTE,
  IMPORT_HOW,
  KEEP_IT,
  NO_SESSIONS_NOTE,
  RAW_AUDIO_LABEL,
  RAW_AUDIO_NOTE,
  RETENTION_NOTE,
  RUNNING_NOTE,
  canImport,
  describeImport,
  describeRetention,
  describeStoredSession,
  destructiveActionConfirm,
  destructiveActionEffect,
  destructiveActionLabel,
} from '../lib/types';
import type { Exported } from '../lib/useTrainingData';
import { deletableSessions, hasSomethingToDelete } from '../lib/useTrainingData';
import type { TrainingSettings } from '../lib/useTrainingSettings';
import { clampRetentionDays } from '../lib/useTrainingSettings';

/**
 * Which irreversible thing is armed, if any.
 *
 * One at a time, and keyed by the row rather than by the action, so arming the
 * Delete on one session does not arm it on all of them. `null` is the ordinary
 * state and the state everything returns to after anything happens.
 */
type Armed = string | null;

const RESET = 'reset';
const IMPORT_TRAINING = 'import-training';
const IMPORT_VOICE = 'import-voice';

function sessionKey(id: string): string {
  return `session:${id}`;
}

interface TrainingDataProps {
  sessions: readonly TrainingSessionRef[];
  /** The copy on screen, or `null` when nothing has been exported. */
  exported: Exported | null;
  copied: boolean;
  /** What the last import did, or `null` before one. */
  imported: TrainingImport | null;
  settings: TrainingSettings;
  /**
   * Whether a training session is running.
   *
   * The backend refuses an import, a delete and a reset while one is: all three
   * rewrite files an open transcript is appending to. Refused here as well, so
   * that it reads as timing rather than as a broken button.
   */
  running: boolean;
  busy: boolean;
  onExportTraining: () => void;
  onExportVoice: () => void;
  onCopy: () => void;
  onClearExport: () => void;
  onImportTraining: (text: string) => void;
  onImportVoice: (text: string) => void;
  onDeleteSession: (id: string) => void;
  onReset: () => void;
  onSettings: (patch: Partial<TrainingSettings>) => void;
}

export function TrainingData(props: TrainingDataProps): JSX.Element {
  const {
    sessions,
    exported,
    copied,
    imported,
    settings,
    running,
    busy,
    onExportTraining,
    onExportVoice,
    onCopy,
    onClearExport,
    onImportTraining,
    onImportVoice,
    onDeleteSession,
    onReset,
    onSettings,
  } = props;

  const [armed, setArmed] = useState<Armed>(null);
  const [pasted, setPasted] = useState('');
  const disarm = useCallback(() => setArmed(null), []);
  // Read once for the card, so two rows cannot disagree about what day it is.
  const now = Date.now();
  const deletable = deletableSessions(sessions);
  // Everything that writes to the training directory, in one flag.
  const locked = busy || running;

  return (
    <div className="tool-console">
      <h3>What is kept, and how to be rid of it</h3>
      <About>
        <p className="note">{DATA_NOTE}</p>
      </About>

      {running ? <p className="source__problem">{RUNNING_NOTE}</p> : null}

      {/* --- how long, and how much ------------------------------------- */}

      <label className="field data__field">
        <span>Keep a finished session for</span>
        <input
          type="number"
          min={0}
          max={3650}
          step={1}
          value={settings.sessionRetentionDays}
          disabled={busy}
          onChange={(event) =>
            onSettings({ sessionRetentionDays: clampRetentionDays(event.target.valueAsNumber) })
          }
        />
      </label>
      <p className="note">
        {describeRetention(settings.sessionRetentionDays)} {RETENTION_NOTE}
      </p>

      <label className="choice">
        <input
          type="checkbox"
          checked={settings.retainRawAudio}
          disabled={busy}
          onChange={() => onSettings({ retainRawAudio: !settings.retainRawAudio })}
        />
        <span>
          {RAW_AUDIO_LABEL}
          <small>{RAW_AUDIO_NOTE}</small>
        </span>
      </label>

      {/* --- taking a copy out ------------------------------------------- */}

      <div className="tool-console">
        <h3>Take a copy</h3>
        <p className="note">{EXPORT_TRAINING_NOTE}</p>
        <p className="note">{EXPORT_VOICE_NOTE}</p>

        <div className="audio__bar">
          <button
            type="button"
            className="toggle"
            onClick={onExportTraining}
            disabled={busy || sessions.length === 0}
          >
            Copy out my sessions
          </button>
          <button type="button" className="toggle" onClick={onExportVoice} disabled={busy}>
            Copy out my speaking style
          </button>
        </div>

        {exported === null ? null : (
          <>
            <textarea
              className="data__copy"
              readOnly
              value={exported.text}
              aria-label={
                exported.kind === 'training'
                  ? 'A copy of your training sessions'
                  : 'A copy of your speaking style'
              }
            />
            <div className="audio__bar">
              <button type="button" className="toggle" onClick={onCopy} disabled={busy}>
                Copy to the clipboard
              </button>
              <button type="button" className="ghost" onClick={onClearExport} disabled={busy}>
                Take it off the screen
              </button>
            </div>
            <p className="note">{copied ? EXPORT_COPIED : EXPORT_HOW}</p>
          </>
        )}
      </div>

      {/* --- putting one back -------------------------------------------- */}

      <div className="tool-console">
        <h3>Put a copy back</h3>
        <p className="note">{IMPORT_HOW}</p>
        <textarea
          className="data__copy"
          value={pasted}
          disabled={busy}
          aria-label="A copy you took earlier"
          onChange={(event) => {
            setPasted(event.target.value);
            // Changing what would be imported disarms whichever import was
            // armed: the sentence on screen was about the other text.
            if (armed === IMPORT_TRAINING || armed === IMPORT_VOICE) setArmed(null);
          }}
        />

        <div className="audio__bar">
          <Danger
            action="import_training_data"
            armed={armed === IMPORT_TRAINING}
            busy={locked}
            enabled={canImport(pasted)}
            onArm={() => setArmed(IMPORT_TRAINING)}
            onCancel={disarm}
            onConfirm={() => {
              disarm();
              onImportTraining(pasted);
              setPasted('');
            }}
          />
          <Danger
            action="import_voice_profile"
            armed={armed === IMPORT_VOICE}
            busy={locked}
            enabled={canImport(pasted)}
            onArm={() => setArmed(IMPORT_VOICE)}
            onCancel={disarm}
            onConfirm={() => {
              disarm();
              onImportVoice(pasted);
              setPasted('');
            }}
          />
        </div>

        {armed === IMPORT_TRAINING ? <Effect action="import_training_data" /> : null}
        {armed === IMPORT_VOICE ? <Effect action="import_voice_profile" /> : null}

        {/* What it actually did, including the part that did not happen: an
            archive of sittings a newer build wrote imports none of them and
            raises nothing, and this is the only place that would show. */}
        {imported === null ? null : (
          <p className="note" role="status">
            {describeImport(imported)}
          </p>
        )}
      </div>

      {/* --- getting rid of it -------------------------------------------- */}

      <div className="tool-console">
        <h3>Delete</h3>

        {sessions.length === 0 ? (
          <p className="note">{NO_SESSIONS_NOTE}</p>
        ) : (
          <ul className="hits">
            {deletable.map((session) => (
              <li key={session.id}>
                <p>{describeStoredSession(session, now)}</p>
                <div className="audio__bar">
                  <Danger
                    action="delete_training_session"
                    armed={armed === sessionKey(session.id)}
                    busy={locked}
                    enabled
                    onArm={() => setArmed(sessionKey(session.id))}
                    onCancel={disarm}
                    onConfirm={() => {
                      disarm();
                      onDeleteSession(session.id);
                    }}
                  />
                </div>
                {armed === sessionKey(session.id) ? (
                  <Effect action="delete_training_session" />
                ) : null}
              </li>
            ))}
          </ul>
        )}

        {/* A session still running is not offered a Delete: it is being
            written to, and the thing that ends it is Stop. */}
        {sessions.length > deletable.length ? (
          <p className="note">
            One session is still running and is not listed. Stop it first, and it can be
            deleted like any other.
          </p>
        ) : null}

        {hasSomethingToDelete(sessions) ? (
          <>
            <div className="audio__bar">
              <Danger
                action="reset_training_data"
                armed={armed === RESET}
                busy={locked}
                enabled
                stop
                onArm={() => setArmed(RESET)}
                onCancel={disarm}
                onConfirm={() => {
                  disarm();
                  onReset();
                }}
              />
            </div>
            {armed === RESET ? <Effect action="reset_training_data" /> : null}
          </>
        ) : null}
      </div>
    </div>
  );
}

/**
 * A button that cannot be taken back, and the two clicks it takes.
 *
 * The first click arms it and puts {@link Effect} on screen beside it; the
 * second does the thing. `window.confirm` would do the same job in one line and
 * is used elsewhere in this application for exactly one action — resetting the
 * voice profile — but a dialog that steals focus is a dialog somebody learns to
 * dismiss, and this card has six of these on it.
 */
function Danger({
  action,
  armed,
  busy,
  enabled,
  stop = false,
  onArm,
  onCancel,
  onConfirm,
}: {
  action: DestructiveAction;
  armed: boolean;
  busy: boolean;
  /** Whether there is anything for it to act on at all. */
  enabled: boolean;
  /** Whether this is the one that takes everything, and wears the stop colour. */
  stop?: boolean;
  onArm: () => void;
  onCancel: () => void;
  onConfirm: () => void;
}): JSX.Element {
  if (!armed) {
    return (
      <button
        type="button"
        className="ghost"
        onClick={onArm}
        disabled={busy || !enabled}
      >
        {destructiveActionLabel(action)}
      </button>
    );
  }

  return (
    <>
      <button type="button" className="ghost" onClick={onCancel} disabled={busy}>
        {KEEP_IT}
      </button>
      <button
        type="button"
        className={stop ? 'primary primary--stop' : 'primary'}
        onClick={onConfirm}
        disabled={busy}
      >
        {destructiveActionConfirm(action)}
      </button>
    </>
  );
}

/** What the armed button will take with it, in the slot the button was in. */
function Effect({ action }: { action: DestructiveAction }): JSX.Element {
  return <p className="source__problem">{destructiveActionEffect(action)}</p>;
}
