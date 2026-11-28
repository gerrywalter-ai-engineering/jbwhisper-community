/**
 * The trainer's controls — spec §14.
 *
 * "A trainer or coach should be able to run a session without knowing the
 * implementation." Everything here therefore says what it changes about the
 * session rather than which field it sets, and everything here can be left
 * alone: an untouched panel starts exactly the session this application started
 * before any of these controls existed.
 *
 * Three things this screen exists to keep true.
 *
 * **A control that does nothing says so.** Interruptions only happen in a mock
 * interview — a challenge changes what a session *is*, so a guided one cannot
 * be talked into one by a tick. The switch is still shown outside a simulation,
 * disabled and saying why, because a tick that silently has no effect is how
 * somebody comes to believe the whole panel is decorative.
 *
 * **The dangerous settings are not here.** The speaker-confidence gate, the
 * readiness thresholds and the vault folder names are all in the same
 * configuration section and none of them is offered. Nobody can tell from a
 * screen what lowering the speaker gate would let through, and a setting like
 * that is better absent than present.
 *
 * **Two lifetimes, said out loud.** The choices at the top are for the next
 * session. The four under "How answers are captured" are written to the
 * configuration and stay, so they are behind a fold with a sentence saying as
 * much.
 */

import type { JSX } from 'react';

import type { TrainingMode, TrainingOptions, VoiceCategory } from '../lib/types';
import {
  ANY_CATEGORY,
  ANY_DIFFICULTY,
  AUTO_SAVE_HINT,
  AUTO_SAVE_LABEL,
  CAPTURE_EVIDENCE_HINT,
  CAPTURE_EVIDENCE_LABEL,
  CAPTURE_SETTINGS_HEADING,
  CAPTURE_SETTINGS_NOTE,
  CATEGORY_LABEL,
  DIFFICULTY_LABEL,
  DIFFICULTY_LEVELS,
  FOLLOW_UPS_HINT,
  FOLLOW_UPS_LABEL,
  INTERRUPTIONS_HINT,
  INTERRUPTIONS_LABEL,
  MIN_WORDS_HINT,
  MIN_WORDS_LABEL,
  ROLE_HINT,
  ROLE_LABEL,
  SESSION_LENGTH_NOTE,
  SETTLE_HINT,
  SETTLE_LABEL,
  TRAINER_NOTE,
  VOICE_CATEGORIES,
  WARM_UPS_HINT,
  WARM_UPS_LABEL,
  describeAutoSave,
  describeMinWords,
  describeSettle,
  describeWarmUps,
  difficultyLabel,
  voiceCategoryLabel,
} from '../lib/types';
import {
  flagValue,
  followUpsByDefault,
  interruptionsApply,
  withCategory,
  withDifficulty,
  withFlag,
  withRole,
} from '../lib/useTraining';
import type { TrainingSettings } from '../lib/useTrainingSettings';
import { clampAutoSave, clampMinWords, clampSettleMs, clampWarmUps } from '../lib/useTrainingSettings';

interface TrainerControlsProps {
  /** The mode the next session will run in. Two switches depend on it. */
  mode: TrainingMode;
  options: TrainingOptions;
  onOptions: (options: TrainingOptions) => void;
  /** The settings that outlive one session. */
  settings: TrainingSettings;
  onSettings: (patch: Partial<TrainingSettings>) => void;
  /** Whether the session choices can be changed — not while one is running. */
  disabled: boolean;
  /** Whether the stored settings are mid-write. */
  settingsBusy: boolean;
}

export function TrainerControls({
  mode,
  options,
  onOptions,
  settings,
  onSettings,
  disabled,
  settingsBusy,
}: TrainerControlsProps): JSX.Element {
  const interruptions = interruptionsApply(mode);

  return (
    <div className="trainer">
      <p className="note">{TRAINER_NOTE}</p>

      <label className="field">
        <span>{ROLE_LABEL}</span>
        <input
          type="text"
          value={options.role ?? ''}
          placeholder="Senior backend engineer"
          disabled={disabled}
          onChange={(event) => onOptions(withRole(options, event.target.value))}
        />
      </label>
      <p className="note">{ROLE_HINT}</p>

      <div className="trainer__row">
        <label className="select">
          <span>{CATEGORY_LABEL}</span>
          <select
            value={options.category ?? ''}
            disabled={disabled}
            onChange={(event) => {
              const chosen = event.target.value;
              onOptions(withCategory(options, chosen === '' ? null : chosen));
            }}
          >
            <option value="">{ANY_CATEGORY}</option>
            {VOICE_CATEGORIES.map((category) => (
              // The label rather than the code, because the backend reads a
              // folder name here and works the subject out from it — the same
              // reading a vault folder gets.
              <option key={category} value={label(category)}>
                {label(category)}
              </option>
            ))}
          </select>
        </label>

        <label className="select">
          <span>{DIFFICULTY_LABEL}</span>
          <select
            value={options.difficulty ?? ''}
            disabled={disabled}
            onChange={(event) => {
              const chosen = event.target.value;
              onOptions(withDifficulty(options, chosen === '' ? null : Number(chosen)));
            }}
          >
            <option value="">{ANY_DIFFICULTY}</option>
            {DIFFICULTY_LEVELS.map((level) => (
              // Named for the shape of the question rather than "level 4",
              // which in front of somebody about to answer reads as a grade
              // for the answer they have not given yet.
              <option key={level} value={level}>
                {difficultyLabel(level)}
              </option>
            ))}
          </select>
        </label>
      </div>

      <label className="choice">
        <input
          type="checkbox"
          checked={flagValue(options, 'allowFollowUps', followUpsByDefault(mode))}
          disabled={disabled}
          onChange={(event) =>
            onOptions(withFlag(options, 'allowFollowUps', event.target.checked))
          }
        />
        <span>
          {FOLLOW_UPS_LABEL}
          <small>{FOLLOW_UPS_HINT}</small>
        </span>
      </label>

      <label className="choice">
        <input
          type="checkbox"
          checked={interruptions && flagValue(options, 'allowInterruptions', true)}
          disabled={disabled || !interruptions}
          onChange={(event) =>
            onOptions(withFlag(options, 'allowInterruptions', event.target.checked))
          }
        />
        <span>
          {INTERRUPTIONS_LABEL}
          <small>
            {INTERRUPTIONS_HINT}
            {interruptions
              ? ''
              : ' Only a mock interview does this — a guided session asks one question at a time whatever this says.'}
          </small>
        </span>
      </label>

      <label className="choice">
        <input
          type="checkbox"
          checked={flagValue(options, 'captureEvidence', settings.captureEvidence)}
          disabled={disabled}
          onChange={(event) =>
            onOptions(withFlag(options, 'captureEvidence', event.target.checked))
          }
        />
        <span>
          {CAPTURE_EVIDENCE_LABEL}
          <small>{CAPTURE_EVIDENCE_HINT}</small>
        </span>
      </label>

      <p className="note">{SESSION_LENGTH_NOTE}</p>

      {/* Behind a fold because these outlive the session, and somebody setting
          up tonight's practice does not need them. */}
      <details className="training__transcript">
        <summary className="note">{CAPTURE_SETTINGS_HEADING}</summary>
        <p className="note">{CAPTURE_SETTINGS_NOTE}</p>

        <label className="slider">
          <span>{AUTO_SAVE_LABEL}</span>
          <input
            type="range"
            min={50}
            max={99}
            step={1}
            value={Math.round(settings.autoSaveConfidence * 100)}
            disabled={settingsBusy}
            onChange={(event) =>
              onSettings({ autoSaveConfidence: clampAutoSave(event.target.valueAsNumber / 100) })
            }
          />
        </label>
        <p className="note">
          {describeAutoSave(settings.autoSaveConfidence)} {AUTO_SAVE_HINT}
        </p>

        <label className="slider">
          <span>{SETTLE_LABEL}</span>
          <input
            type="range"
            min={1000}
            max={10000}
            step={100}
            value={settings.answerSettleMs}
            disabled={settingsBusy}
            onChange={(event) =>
              onSettings({ answerSettleMs: clampSettleMs(event.target.valueAsNumber) })
            }
          />
        </label>
        <p className="note">
          {describeSettle(settings.answerSettleMs)} {SETTLE_HINT}
        </p>

        <div className="trainer__row">
          <label className="field">
            <span>{MIN_WORDS_LABEL}</span>
            <input
              type="number"
              min={1}
              max={50}
              step={1}
              value={settings.minAnswerWords}
              disabled={settingsBusy}
              onChange={(event) =>
                onSettings({ minAnswerWords: clampMinWords(event.target.valueAsNumber) })
              }
            />
          </label>

          <label className="field">
            <span>{WARM_UPS_LABEL}</span>
            <input
              type="number"
              min={0}
              max={3}
              step={1}
              value={settings.warmUpQuestions}
              disabled={settingsBusy}
              onChange={(event) =>
                onSettings({ warmUpQuestions: clampWarmUps(event.target.valueAsNumber) })
              }
            />
          </label>
        </div>
        <p className="note">
          {describeMinWords(settings.minAnswerWords)} {MIN_WORDS_HINT}
        </p>
        <p className="note">
          {describeWarmUps(settings.warmUpQuestions)} {WARM_UPS_HINT}
        </p>
      </details>
    </div>
  );
}

/** The subject's name, which is also the value the backend reads it back from. */
function label(category: VoiceCategory): string {
  return voiceCategoryLabel(category);
}
