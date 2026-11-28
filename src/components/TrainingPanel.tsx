/**
 * Starting a session — which kind, what it is asked to do, and Start.
 *
 * This card used to be the whole of Training Mode: the picker, the Start
 * button, and the queue of everything captured. The queue moved to
 * `CapturedAnswers` and the review of one pair moved to `PairReview` before it,
 * for the same reason each time. What starts a session and what you do with
 * what it captured are asked at opposite ends of an evening, and while they sat
 * in one card the Start button had to live below the guided runner it arms.
 *
 * What is left is one thing: the session about to be run. The mode, the
 * trainer's choices of spec §14, and the button. Which is also why the choices
 * are on this card rather than a card of their own — a setting for a session
 * belongs beside the button that starts it, not two headings away.
 */

import type { JSX } from 'react';

import { TrainerControls } from './TrainerControls';
import type {
  TrainingMode,
  TrainingModeInfo,
  TrainingOptions,
  TrainingStatus,
} from '../lib/types';
import { trainingModeHint, trainingModeLabel } from '../lib/types';
import type { TrainingSettings } from '../lib/useTrainingSettings';

interface TrainingPanelProps {
  status: TrainingStatus;
  busy: boolean;
  /**
   * The modes the backend will actually run, in the order it offered them.
   *
   * Not a list held here: a mode whose driver is not built yet must not be
   * startable by naming it, and only the backend knows which those are.
   */
  modes: readonly TrainingModeInfo[];
  mode: TrainingMode;
  onMode: (mode: TrainingMode) => void;
  /** What the next session is being asked to do — spec §14. */
  options: TrainingOptions;
  onOptions: (options: TrainingOptions) => void;
  /** The capture settings that outlive one session. */
  settings: TrainingSettings;
  onSettings: (patch: Partial<TrainingSettings>) => void;
  settingsBusy: boolean;
  onStart: () => void;
  onStop: () => void;
  onPause: () => void;
  onResume: () => void;
  /**
   * The mode is chosen elsewhere (the Practise tiles), so leave out the mode
   * list and the introduction, and fold the options away.
   */
  compact?: boolean;
}

export function TrainingPanel(props: TrainingPanelProps): JSX.Element {
  const {
    status,
    busy,
    modes,
    mode,
    onMode,
    options,
    onOptions,
    settings,
    onSettings,
    settingsBusy,
    onStart,
    onStop,
    onPause,
    onResume,
    compact = false,
  } = props;
  // While a session runs, the mode that matters is the one it is running in —
  // not whatever the selector happens to be showing.
  const active = status.active ? status.mode : mode;

  return (
    <div className="audio">
      {compact ? null : (
        <p className="note">
          Files what was asked and what was answered into your vault as your own knowledge,
          so a later interview can be grounded in it. While training runs, answers are
          captured rather than generated.
        </p>
      )}

      {compact ? null : (
      <div className="training__modes" role="radiogroup" aria-label="Training mode">
        {modes.length === 0 ? (
          <p className="note">Reading which kinds of training this build can run…</p>
        ) : (
          modes.map((option) => (
            // A mode this build cannot run yet is shown and not offered. Hiding
            // it would leave somebody looking for a mode they have been told
            // about with nothing to read; the backend says what it needs.
            <label
              key={option.mode}
              className={`training__mode ${active === option.mode ? 'training__mode--on' : ''}`}
            >
              <input
                type="radio"
                name="training-mode"
                value={option.mode}
                checked={active === option.mode}
                // Changing mode mid-session would leave the running one doing
                // something the label no longer describes.
                disabled={busy || status.active || !option.available}
                onChange={() => onMode(option.mode)}
              />
              <span className="training__mode-name">{trainingModeLabel(option.mode)}</span>
              <span className="note">
                {option.available
                  ? trainingModeHint(option.mode)
                  : (option.requires ?? trainingModeHint(option.mode))}
              </span>
            </label>
          ))
        )}
      </div>
      )}

      {/* The mode above decides which of these two switches do anything, so
          the controls read the running mode rather than the picker. Folded in
          the compact layout: the defaults are fine for most sessions. */}
      {compact ? (
        <details className="options">
          <summary className="options__summary">Options</summary>
          <TrainerControls
            mode={active}
            options={options}
            onOptions={onOptions}
            settings={settings}
            onSettings={onSettings}
            disabled={busy || status.active}
            settingsBusy={settingsBusy}
          />
        </details>
      ) : (
        <TrainerControls
          mode={active}
          options={options}
          onOptions={onOptions}
          settings={settings}
          onSettings={onSettings}
          disabled={busy || status.active}
          settingsBusy={settingsBusy}
        />
      )}

      <div className="audio__bar">
        {status.active ? (
          <>
            <button type="button" className="primary" onClick={onStop} disabled={busy}>
              {status.mode === 'transcript' ? 'Stop and read the transcript' : 'Stop training'}
            </button>
            {status.mode === 'live' ? (
              <button
                type="button"
                className="toggle"
                onClick={status.paused ? onResume : onPause}
                disabled={busy}
              >
                {status.paused ? 'Resume' : 'Pause'}
              </button>
            ) : null}
          </>
        ) : (
          <button
            type="button"
            className="primary"
            // Called rather than passed. The handler behind this one takes the
            // trainer's options as its first argument, and handing it to React
            // directly would call it with the click event instead.
            onClick={() => {
              onStart();
            }}
            disabled={busy || modes.length === 0}
          >
            Start training
          </button>
        )}

        {status.active ? (
          <span className="note">
            {status.paused ? 'Paused' : 'Running'} · {status.captured} captured ·{' '}
            {status.pending} to review
          </span>
        ) : compact ? null : (
          <span className="note mono">off</span>
        )}
      </div>

      {status.harvesting ? (
        <p className="note">
          Reading the transcript for questions and answers. This runs one model pass over
          the whole session, so it takes a moment — the entries appear below as they are
          filed.
        </p>
      ) : null}

      {status.active && status.mode === 'transcript' ? (
        <p className="note">
          Recording — <strong>{status.transcriptLines}</strong>{' '}
          {status.transcriptLines === 1 ? 'line' : 'lines'} transcribed so far. Nothing is
          captured until you stop; that is when the transcript is complete enough to read.
          {status.transcriptLines === 0
            ? ' If this stays at zero, nothing is being heard — check that Transcribe is lit in the strip above.'
            : ''}
        </p>
      ) : null}

      {status.awaiting ? (
        <p className="note">
          Listening for your answer to <strong>{status.awaiting}</strong> — {status.answerWords}{' '}
          {status.answerWords === 1 ? 'word' : 'words'} so far.
        </p>
      ) : null}

      {status.lastError ? <p className="source__problem">{status.lastError}</p> : null}
    </div>
  );
}
