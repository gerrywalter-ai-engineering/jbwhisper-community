/**
 * Guided training as one thing — spec §6, §7 steps 2-4, §9.1 and §12.
 *
 * Mirrors `useCalibration` and `useTraining`: one place that knows the command
 * names, one busy flag, and failures surfaced rather than swallowed.
 *
 * The question on screen is re-read on mount rather than kept here. Tab panels
 * in this application unmount when somebody looks at another tab, and a guided
 * session outlives the panel — so a remount has to re-attach to the question
 * already asked instead of offering to ask a second one over the top of it.
 *
 * The decisions are exported as plain functions above the hook, because what
 * they decide — which subject to read first, whether anything needs training at
 * all, whether the button should do anything — is the interesting part, and
 * none of it needs a running backend to check.
 */

import { useCallback, useEffect, useState } from 'react';

import { api, describeError } from './ipc';
import { VOICE_CATEGORIES } from './types';
import type { CategoryReadiness, TrainingPlan, TrainingQuestion } from './types';

/**
 * The subjects in the order they should be read: least learned first.
 *
 * The list is a prompt to do something, so what needs doing goes at the top.
 * Ties fall back to the order spec §5 lists the subjects in, so a fresh install
 * — where everything is at zero — reads as the specification's list rather than
 * as whatever order the backend happened to serialise them in.
 */
export function byLeastLearned(entries: readonly CategoryReadiness[]): CategoryReadiness[] {
  const order = new Map(VOICE_CATEGORIES.map((category, index) => [category, index]));

  return [...entries].sort((left, right) => {
    if (left.readiness !== right.readiness) return left.readiness - right.readiness;
    return (order.get(left.category) ?? 0) - (order.get(right.category) ?? 0);
  });
}

/**
 * The subjects with something missing.
 *
 * A shortfall or a subject gone stale, because both mean the same thing to the
 * person reading: there is something here worth an evening.
 */
export function needsTraining(entries: readonly CategoryReadiness[]): CategoryReadiness[] {
  return entries.filter((entry) => entry.shortfall !== null || entry.stale);
}

/**
 * The one line at the top of the readout.
 *
 * The same job `preflightSummary` does: somebody should be able to learn where
 * they stand without reading nine rows, and somebody with nothing to do should
 * be told that rather than left to infer it from nine rows of good news.
 *
 * An empty list is not "nothing to train". Nothing has been read yet, and the
 * line says so.
 */
export function readinessSummary(entries: readonly CategoryReadiness[]): string {
  if (entries.length === 0) return 'Reading how much has been learned in each subject…';

  const missing = needsTraining(entries).length;
  if (missing === 0) {
    return 'Every subject has enough behind it. There is nothing that needs training right now.';
  }

  return `${missing} of ${entries.length} subjects could do with more training.`;
}

/**
 * Keep a question this session has already put on screen.
 *
 * A simulation follows up on what was just said, and a follow-up that does not
 * say what it follows is only a question with a strange amount of context in
 * it. The backend names the question it follows by its id, so the renderer has
 * to have kept the question that id belongs to.
 *
 * Appended in the order they were asked, and a question arriving twice — which
 * it does, every time a remount re-reads the one on screen — replaces itself
 * rather than lengthening the list.
 */
export function rememberQuestion(
  history: readonly TrainingQuestion[],
  question: TrainingQuestion,
): TrainingQuestion[] {
  const index = history.findIndex((asked) => asked.id === question.id);
  if (index < 0) return [...history, question];

  const next = [...history];
  next[index] = question;
  return next;
}

/**
 * The wording of the question this one follows, where it is still known.
 *
 * `null` covers both "this does not follow anything" and "it does, and the
 * question it follows was asked before this panel was looking". They are told
 * apart by the caller, which has the follow-up id; the sentence for the second
 * says so honestly rather than naming the wrong question.
 */
export function followedQuestion(
  history: readonly TrainingQuestion[],
  id: string | null,
): string | null {
  if (id === null) return null;
  return history.find((asked) => asked.id === id)?.question ?? null;
}

/**
 * Whether asking for a question should do anything.
 *
 * A question can only be put to somebody inside a running guided session: it is
 * the session that is listening for the answer, so a question asked outside one
 * would be answered into a microphone nothing is reading.
 */
export function canAskQuestion(running: boolean, busy: boolean): boolean {
  return running && !busy;
}

export interface Guided {
  /** Where each subject stands. Empty until the backend has answered. */
  readiness: CategoryReadiness[];
  /** Today's recommended session, or `null` before one has been worked out. */
  plan: TrainingPlan | null;
  /** The question on screen, or `null` when there is none. */
  question: TrainingQuestion | null;
  /**
   * The questions this panel has already put on screen, in order.
   *
   * Only for saying what a follow-up follows. It starts empty on a remount,
   * which costs a simulation the wording of the question it names and nothing
   * else — the honest short sentence is used in its place.
   */
  history: TrainingQuestion[];
  /**
   * The last attempt to get a question failed, and none is coming.
   *
   * Its own flag rather than an absent question, because the two look the same
   * on screen and mean opposite things: one is waiting to be asked for, the
   * other needs somebody to press Try again.
   */
  questionFailed: boolean;
  busy: boolean;
  next: () => void;
  skip: () => void;
  /**
   * Read the question a running session is waiting on.
   *
   * For the moment a session starts with the panel already on screen: the
   * opening question is armed by the start rather than by a press here.
   */
  refreshQuestion: () => void;
  refreshReadiness: () => void;
  loadPlan: (role?: string) => void;
}

/**
 * @param onError  where a failure is shown.
 * @param onChanged  called after anything that moves the session, so whoever
 *   holds the training status re-reads it. Asking a question is the session
 *   starting to listen for an answer, and the strip above the tabs shows that.
 */
export function useGuided(
  onError: (message: string | null) => void,
  onChanged: () => void,
): Guided {
  const [readiness, setReadiness] = useState<CategoryReadiness[]>([]);
  const [plan, setPlan] = useState<TrainingPlan | null>(null);
  const [question, setQuestion] = useState<TrainingQuestion | null>(null);
  const [history, setHistory] = useState<TrainingQuestion[]>([]);
  const [questionFailed, setQuestionFailed] = useState(false);
  const [busy, setBusy] = useState(false);

  const refreshReadiness = useCallback(() => {
    void api
      .categoryReadiness()
      .then(setReadiness)
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [onError]);

  useEffect(refreshReadiness, [refreshReadiness]);

  const loadPlan = useCallback(
    (role?: string) => {
      void api
        .trainingPlan(role)
        .then(setPlan)
        .catch((raw: unknown) => onError(describeError(raw)));
    },
    [onError],
  );

  // Planned against interviewing in general on the way in. Somebody who has a
  // particular job in mind says so and it is worked out again; somebody who
  // does not should still find a recommendation on the card rather than a
  // button asking them to produce one.
  useEffect(() => {
    loadPlan();
  }, [loadPlan]);

  // Re-attach to a session already running. Without this a remount would show
  // no question while one is on the table, and offer to ask a second — and the
  // answer being spoken would belong to neither.
  //
  // Read on mount, and again whenever a session starts: the opening question is
  // armed by the start itself, so a panel that was already on screen when
  // somebody pressed Start would otherwise sit there offering to ask a first
  // question over the top of the one already waiting for an answer.
  const refreshQuestion = useCallback(() => {
    void api
      .guidedState()
      .then((current) => {
        setQuestion(current);
        if (current !== null) {
          setQuestionFailed(false);
          setHistory((previous) => rememberQuestion(previous, current));
        }
      })
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [onError]);

  useEffect(refreshQuestion, [refreshQuestion]);

  /**
   * Ask for a question, and say plainly when none could be written.
   *
   * The questions come from a model, so there is no list to fall back on: a
   * failure clears the screen and raises the flag rather than leaving the
   * previous question up, which would read as one having arrived.
   */
  const ask = useCallback(
    (action: () => Promise<TrainingQuestion>) => {
      setBusy(true);
      onError(null);
      void action()
        .then((next) => {
          setQuestion(next);
          setQuestionFailed(false);
          setHistory((previous) => rememberQuestion(previous, next));
        })
        .catch((raw: unknown) => {
          setQuestion(null);
          setQuestionFailed(true);
          onError(describeError(raw));
        })
        .finally(() => {
          setBusy(false);
          onChanged();
        });
    },
    [onError, onChanged],
  );

  return {
    readiness,
    plan,
    question,
    history,
    questionFailed,
    busy,
    next: useCallback(() => {
      ask(() => api.nextTrainingQuestion());
    }, [ask]),
    skip: useCallback(() => {
      ask(() => api.skipTrainingQuestion());
    }, [ask]),
    refreshQuestion,
    refreshReadiness,
    loadPlan,
  };
}
