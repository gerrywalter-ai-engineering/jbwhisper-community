/**
 * The Candidate Voice Profile as one thing.
 *
 * Mirrors `useTraining`: one place that knows the command names, one busy flag,
 * and every mutation returning the fresh summary so the panel never has to
 * guess what changed.
 *
 * The examples list is fetched lazily. It is the only part that carries the
 * candidate's actual sentences, and most of the time nobody is looking at it —
 * loading it on every status poll would put a person's answers through the IPC
 * boundary once a second for a panel that is showing them a percentage.
 */

import { useCallback, useEffect, useState } from 'react';

import { api, describeError } from './ipc';
import type { AnswerLength, AnswerVoice, VoiceExample, VoiceProfileSummary } from './types';

/**
 * What the panel shows before the backend has answered.
 *
 * `available: false` on purpose: until the backend says the feature is on, the
 * panel shows nothing rather than a section of zeroes that might be real.
 */
const UNKNOWN: VoiceProfileSummary = {
  enabled: false,
  available: false,
  language: 'en',
  tone: 'conversational_professional',
  toneDescription: '',
  confidence: 0,
  confidenceLevel: 'not_trained',
  directness: 0.5,
  formality: 0.5,
  technicalDensity: 0.5,
  sampleCount: 0,
  approvedSampleCount: 0,
  pendingSamples: 0,
  preferredSentences: 4,
  preferredSentenceWords: 16,
  categories: [],
  explanationPatterns: [],
  preferredPhrases: [],
  ready: false,
  answerVoice: 'neutral',
  answerLength: 'as_measured',
  pace: null,
  lastUpdatedAtMs: 0,
};

export interface Voice {
  profile: VoiceProfileSummary;
  /** `null` until the review list has been opened. */
  examples: VoiceExample[] | null;
  busy: boolean;
  refresh: () => void;
  loadExamples: () => void;
  setEnabled: (enabled: boolean) => void;
  setAnswerVoice: (voice: AnswerVoice | null) => void;
  setAnswerLength: (length: AnswerLength) => void;
  rebuild: () => void;
  reset: () => void;
  trainFromSession: () => void;
  setApproved: (id: string, approved: boolean) => void;
  remove: (id: string) => void;
}

export function useVoice(onError: (message: string | null) => void): Voice {
  const [profile, setProfile] = useState<VoiceProfileSummary>(UNKNOWN);
  const [examples, setExamples] = useState<VoiceExample[] | null>(null);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(() => {
    void api
      .voiceProfile()
      .then(setProfile)
      .catch(() => {
        // Signed out, or the feature is off. Neither is worth an error banner
        // on a panel somebody opened to look at something else.
      });
  }, []);

  useEffect(refresh, [refresh]);

  const loadExamples = useCallback(() => {
    void api
      .voiceExamples()
      .then(setExamples)
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [onError]);

  /**
   * Run a mutation, take its fresh summary, and re-read the examples if they
   * are on screen.
   *
   * Every voice command returns the summary precisely so this can be one
   * function: a panel that mutated and then polled would show the old numbers
   * for a second, which on a "Rebuild profile" button reads as nothing having
   * happened.
   */
  const run = useCallback(
    (action: () => Promise<VoiceProfileSummary>) => {
      setBusy(true);
      onError(null);
      void action()
        .then((next) => {
          setProfile(next);
          if (examples !== null) loadExamples();
        })
        .catch((raw: unknown) => onError(describeError(raw)))
        .finally(() => setBusy(false));
    },
    [onError, examples, loadExamples],
  );

  return {
    profile,
    examples,
    busy,
    refresh,
    loadExamples,
    setEnabled: useCallback(
      (enabled: boolean) => run(() => api.setVoiceEnabled(enabled)),
      [run],
    ),
    setAnswerVoice: useCallback(
      (voice: AnswerVoice | null) => run(() => api.setAnswerVoice(voice)),
      [run],
    ),
    setAnswerLength: useCallback(
      (length: AnswerLength) => run(() => api.setAnswerLength(length)),
      [run],
    ),
    rebuild: useCallback(() => run(() => api.rebuildVoiceProfile()), [run]),
    reset: useCallback(() => run(() => api.resetVoiceProfile()), [run]),
    trainFromSession: useCallback(() => run(() => api.trainVoiceFromSession()), [run]),
    setApproved: useCallback(
      (id: string, approved: boolean) => run(() => api.setVoiceSampleApproved(id, approved)),
      [run],
    ),
    remove: useCallback((id: string) => run(() => api.deleteVoiceSample(id)), [run]),
  };
}
