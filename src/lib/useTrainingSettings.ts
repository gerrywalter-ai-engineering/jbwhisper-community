/**
 * The trainer's settings — spec §14.
 *
 * `[training]` has carried the auto-save threshold, the answer minimum, the
 * settle timer, the warm-up count, the audio switch and the retention window
 * since before this work started, and none of them had a control. This is the
 * control, and it is deliberately a small part of that section: the folder
 * names, the speaker-confidence gate and the readiness thresholds are not
 * offered, because a person cannot tell from a screen what lowering the speaker
 * gate would let through.
 *
 * A save is read, change, write. It re-reads the configuration immediately
 * before writing rather than editing the copy this hook loaded, so a setting
 * changed on another panel between mount and save survives — the whole file
 * crosses `set_config`, and a stale copy of it would quietly put back whatever
 * somebody had just changed elsewhere.
 *
 * The decisions are exported as plain functions above the hook: the clamps and
 * the merge are the interesting part, they are the part that can write a
 * configuration the backend refuses, and none of them needs a running backend
 * to check.
 */

import { useCallback, useEffect, useState } from 'react';

import { api, describeError } from './ipc';
import type { AppConfig } from './types';

/**
 * The part of `[training]` and `[voice]` a person is offered, in the renderer's
 * own casing.
 *
 * A view rather than the config section itself. What is on this screen and what
 * is in the file are different lists on purpose, and a single shape for both
 * would make it a one-line change to expose the ones that are missing from it.
 */
export interface TrainingSettings {
  /** At or above this, a captured pair is filed without anybody looking. */
  autoSaveConfidence: number;
  /** Microphone silence that ends an answer. */
  answerSettleMs: number;
  /** Shorter answers than this are never filed on their own. */
  minAnswerWords: number;
  /** Easy openers at the start of a guided session. */
  warmUpQuestions: number;
  /**
   * Whether a captured answer may be written to the vault at all.
   *
   * Here because it is what the evidence tick falls back to. A session may
   * overrule it for itself through `TrainingOptions.captureEvidence`, so the
   * tick shows the session's answer where there is one and this where there
   * is not.
   */
  captureEvidence: boolean;
  /** Whether the audio of a training answer is kept. Off by default. */
  retainRawAudio: boolean;
  /** Days a finished session is kept. `0` keeps everything. */
  sessionRetentionDays: number;
}

/** What the panel shows before the configuration has been read. */
export const UNKNOWN_SETTINGS: TrainingSettings = {
  autoSaveConfidence: 0.75,
  answerSettleMs: 2_500,
  minAnswerWords: 8,
  warmUpQuestions: 1,
  captureEvidence: true,
  retainRawAudio: false,
  sessionRetentionDays: 0,
};

/**
 * The bounds each control may reach.
 *
 * Narrower than the backend's own validation, which only refuses the values
 * that cannot work at all. A settle timer of a fifth of a second passes
 * validation and closes an answer every time somebody draws breath, and a
 * screen that can be dragged to it is a screen that will be.
 */
export function clampAutoSave(confidence: number): number {
  if (!Number.isFinite(confidence)) return UNKNOWN_SETTINGS.autoSaveConfidence;
  // Rounded to whole percentage points, because that is what the control reads
  // in and a threshold of 0.7499999 would show as 75% and behave as 74%.
  return Math.round(Math.min(0.99, Math.max(0.5, confidence)) * 100) / 100;
}

export function clampSettleMs(ms: number): number {
  if (!Number.isFinite(ms)) return UNKNOWN_SETTINGS.answerSettleMs;
  return Math.round(Math.min(10_000, Math.max(1_000, ms)) / 100) * 100;
}

export function clampMinWords(words: number): number {
  if (!Number.isFinite(words)) return UNKNOWN_SETTINGS.minAnswerWords;
  return Math.round(Math.min(50, Math.max(1, words)));
}

export function clampWarmUps(count: number): number {
  if (!Number.isFinite(count)) return UNKNOWN_SETTINGS.warmUpQuestions;
  return Math.round(Math.min(3, Math.max(0, count)));
}

export function clampRetentionDays(days: number): number {
  if (!Number.isFinite(days)) return UNKNOWN_SETTINGS.sessionRetentionDays;
  return Math.round(Math.min(3_650, Math.max(0, days)));
}

/** The settings a configuration is currently carrying. */
export function trainingSettings(config: AppConfig): TrainingSettings {
  return {
    autoSaveConfidence: config.training.auto_save_confidence,
    answerSettleMs: config.training.answer_settle_ms,
    minAnswerWords: config.training.min_answer_words,
    warmUpQuestions: config.training.warm_up_questions,
    captureEvidence: config.training.capture_evidence,
    retainRawAudio: config.training.retain_raw_audio,
    sessionRetentionDays: config.training.session_retention_days,
  };
}

/**
 * A configuration with one or more of those settings changed.
 *
 * Every field goes through its clamp on the way in, including the ones the
 * caller did not touch: a configuration file edited by hand can already be
 * outside these bounds, and a save that wrote it straight back would make this
 * screen the thing that confirmed it.
 *
 * The rest of the configuration is carried through untouched. `set_config`
 * takes the whole file, so anything dropped here is a setting somebody loses.
 */
export function applyTrainingSettings(
  config: AppConfig,
  patch: Partial<TrainingSettings>,
): AppConfig {
  const next = { ...trainingSettings(config), ...patch };

  return {
    ...config,
    training: {
      ...config.training,
      auto_save_confidence: clampAutoSave(next.autoSaveConfidence),
      answer_settle_ms: clampSettleMs(next.answerSettleMs),
      min_answer_words: clampMinWords(next.minAnswerWords),
      warm_up_questions: clampWarmUps(next.warmUpQuestions),
      capture_evidence: next.captureEvidence,
      retain_raw_audio: next.retainRawAudio,
      session_retention_days: clampRetentionDays(next.sessionRetentionDays),
    },
  };
}

export interface Settings {
  /**
   * What is set now. The defaults until the configuration has been read —
   * these are controls rather than readings, and an empty control is not a
   * state anybody can act on.
   */
  settings: TrainingSettings;
  /** Whether the configuration has actually answered yet. */
  loaded: boolean;
  busy: boolean;
  save: (patch: Partial<TrainingSettings>) => void;
}

export function useTrainingSettings(onError: (message: string | null) => void): Settings {
  const [settings, setSettings] = useState<TrainingSettings>(UNKNOWN_SETTINGS);
  const [loaded, setLoaded] = useState(false);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    void api
      .getConfig()
      .then((config) => {
        setSettings(trainingSettings(config));
        setLoaded(true);
      })
      .catch(() => {
        // Signed out, or the configuration is unreadable. The controls stay on
        // their defaults and say they have not been read; an error banner on a
        // card somebody has not touched helps nobody.
      });
  }, []);

  const save = useCallback(
    (patch: Partial<TrainingSettings>) => {
      setBusy(true);
      onError(null);
      // Nothing moves on screen until the write comes back, the way every
      // other mutation in this application behaves. A control that showed the
      // new value and then silently kept the old one is the one failure this
      // screen must not have: the settings it holds decide what is filed
      // without anybody looking at it.
      void api
        .getConfig()
        .then((config) => api.setConfig(applyTrainingSettings(config, patch)))
        .then((saved) => {
          setSettings(trainingSettings(saved));
          setLoaded(true);
        })
        .catch((raw: unknown) => onError(describeError(raw)))
        .finally(() => setBusy(false));
    },
    [onError],
  );

  return { settings, loaded, busy, save };
}
