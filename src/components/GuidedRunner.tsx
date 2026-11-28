/**
 * Guided training — spec §7 steps 2 to 4.
 *
 * One question on the screen at a time, set large enough to read and answer
 * without leaning in, with the subject and the shape of the question above it
 * and the reason it was chosen underneath.
 *
 * Three things this screen exists to keep true.
 *
 * Nobody is asked something without being told why it came up. The backend
 * chooses by subject, staleness, variety and the job being trained for, and
 * every one of those choices is a sentence on the question itself.
 *
 * A warm-up says it is a warm-up. It teaches how somebody speaks and is never
 * filed as something they know, so a fumbled answer to one costs nothing — and
 * that is worth knowing before the answer rather than after it.
 *
 * A question that could not be written says so. The questions come from a
 * model and there is no list to fall back on, so the failure is shown and the
 * screen offers to try again. It never shows a placeholder, and it never leaves
 * something up that implies a question is on its way when none is.
 *
 * Looking at what was captured belongs to the review surface, not here. This
 * screen confirms an answer was recorded and gets out of the way.
 */

import type { JSX } from 'react';
import { About } from './About';

import type { TrainingQuestion } from '../lib/types';
import {
  QUESTION_FAILED_NOTE,
  WARM_UP_NOTE,
  describeCapturedSoFar,
  difficultyLabel,
  selectionReasonLabel,
  trainingModeLabel,
  voiceCategoryLabel,
} from '../lib/types';
import { canAskQuestion } from '../lib/useGuided';

interface GuidedRunnerProps {
  /** The question on screen, or `null` when there is none. */
  question: TrainingQuestion | null;
  /** The last attempt failed. No question is coming without another press. */
  questionFailed: boolean;
  /** Whether a guided session is running now. */
  running: boolean;
  busy: boolean;
  /** Answers this session has recorded, for the confirmation after each one. */
  captured: number;
  /** Words heard in the answer being given right now. */
  answerWords: number;
  onNext: () => void;
  onSkip: () => void;
}

export function GuidedRunner({
  question,
  questionFailed,
  running,
  busy,
  captured,
  answerWords,
  onNext,
  onSkip,
}: GuidedRunnerProps): JSX.Element {
  const canAsk = canAskQuestion(running, busy);
  const recorded = describeCapturedSoFar(captured);

  return (
    <div className="tool-console">
      <h3>Guided training</h3>
      <About>
        <p className="note">
          One interview question at a time, chosen for the subject that has the least behind it.
          You answer it out loud, in your own words and at your own pace, and then move on. Each
          answer waits for you to look at it before any of it is kept.
        </p>
      </About>

      {running ? null : (
        <p className="note">
          Guided training is not running. Choose “{trainingModeLabel('guided')}” under Training
          Mode below, then press Start training.
        </p>
      )}

      {running && questionFailed ? (
        <>
          <p className="source__problem">{QUESTION_FAILED_NOTE}</p>
          <div className="audio__bar">
            <button type="button" className="primary" onClick={onNext} disabled={!canAsk}>
              Try again
            </button>
          </div>
        </>
      ) : null}

      {running && !questionFailed && question === null ? (
        <>
          <p className="note">Nothing has been asked yet.</p>
          <div className="audio__bar">
            <button type="button" className="primary" onClick={onNext} disabled={!canAsk}>
              Ask the first question
            </button>
          </div>
        </>
      ) : null}

      {running && question !== null ? (
        <>
          <p className="note mono">
            {voiceCategoryLabel(question.category)} · {difficultyLabel(question.difficulty)}
          </p>

          <p className="guided__question">{question.question}</p>

          <p className="note">Why this one: {selectionReasonLabel(question.reason)}.</p>

          {question.reason === 'warm_up' ? <p className="note">{WARM_UP_NOTE}</p> : null}

          <div className="audio__bar">
            <button type="button" className="primary" onClick={onNext} disabled={!canAsk}>
              Next question
            </button>
            <button type="button" className="toggle" onClick={onSkip} disabled={!canAsk}>
              Skip this one
            </button>
            <span className="note">
              Answer it out loud, then press Next question. There is no time limit.
            </span>
          </div>
        </>
      ) : null}

      {running && answerWords > 0 ? (
        <p className="note" role="status">
          Listening — {answerWords} {answerWords === 1 ? 'word' : 'words'} so far.
        </p>
      ) : null}

      {/* The quiet confirmation of spec §7 step 4. It says the answer is
          recorded and stops there; reading it back is a job of its own, and
          interrupting a session to do it turns training into admin. */}
      {recorded === null ? null : (
        <p className="note" role="status">
          {recorded}
        </p>
      )}
    </div>
  );
}
