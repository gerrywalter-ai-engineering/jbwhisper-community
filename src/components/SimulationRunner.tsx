/**
 * The interview simulation — spec §4.3.
 *
 * Guided training is a lesson: one question, a pause, a look at what it
 * captured, the next question. A simulation is not. It keeps going, it asks
 * about what you have just said, and nothing is reviewed until the end. That is
 * the closest thing here to the real conversation, and it is also the mode most
 * likely to catch somebody out — so what is different about it is on the screen
 * before it starts rather than discovered when the second question arrives
 * while they are still thinking about the first.
 *
 * A follow-up says what it follows. Being asked "and how did that scale?" with
 * no idea which answer it is about is the one thing a real interviewer never
 * does, because they are looking at you and you both know. Where the question
 * it follows is still known, it is quoted; where it is not, the honest short
 * sentence is used instead of a guess.
 *
 * The question comes from a model and there is no list to fall back on, so a
 * failure to write one is shown and the screen offers to try again — the same
 * rule, and the same words, as guided training.
 */

import type { JSX } from 'react';
import { About } from './About';

import type { TrainingQuestion } from '../lib/types';
import {
  QUESTION_FAILED_NOTE,
  SIMULATION_DIFFERENCES,
  SIMULATION_NOTE,
  SIMULATION_REVIEW_NOTE,
  describeCapturedSoFar,
  describeFollowUp,
  difficultyLabel,
  trainingModeLabel,
  voiceCategoryLabel,
} from '../lib/types';
import { canAskQuestion, followedQuestion } from '../lib/useGuided';

interface SimulationRunnerProps {
  /** The question on screen, or `null` when there is none. */
  question: TrainingQuestion | null;
  /** The questions this session has already asked, for naming a follow-up. */
  history: readonly TrainingQuestion[];
  /** The last attempt failed. No question is coming without another press. */
  questionFailed: boolean;
  /** Whether a simulation is running now. */
  running: boolean;
  busy: boolean;
  /** Answers this session has recorded, for the confirmation after each one. */
  captured: number;
  /** Words heard in the answer being given right now. */
  answerWords: number;
  onNext: () => void;
  onSkip: () => void;
}

export function SimulationRunner({
  question,
  history,
  questionFailed,
  running,
  busy,
  captured,
  answerWords,
  onNext,
  onSkip,
}: SimulationRunnerProps): JSX.Element {
  const canAsk = canAskQuestion(running, busy);
  const recorded = describeCapturedSoFar(captured);
  const followsId = question?.followUpTo ?? null;

  return (
    <div className="tool-console">
      <h3>Mock interview</h3>
      <About>
        <p className="note">{SIMULATION_NOTE}</p>
      </About>

      <p className="note">What is different about it:</p>
      <ul className="hits">
        {SIMULATION_DIFFERENCES.map((line) => (
          <li key={line}>
            <p>{line}</p>
          </li>
        ))}
      </ul>

      {running ? null : (
        <p className="note">
          A mock interview is not running. Choose “{trainingModeLabel('simulation')}” under
          Training Mode below, then press Start training.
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
          <p className="note">The interview has not started yet.</p>
          <div className="audio__bar">
            <button type="button" className="primary" onClick={onNext} disabled={!canAsk}>
              Begin the interview
            </button>
          </div>
        </>
      ) : null}

      {running && question !== null ? (
        <>
          <p className="note mono">
            {voiceCategoryLabel(question.category)} · {difficultyLabel(question.difficulty)}
          </p>

          {followsId === null ? null : (
            <p className="note">{describeFollowUp(followedQuestion(history, followsId))}</p>
          )}

          <p className="guided__question">{question.question}</p>

          <div className="audio__bar">
            <button type="button" className="primary" onClick={onNext} disabled={!canAsk}>
              Next question
            </button>
            <button type="button" className="toggle" onClick={onSkip} disabled={!canAsk}>
              Move on from this one
            </button>
            <span className="note">
              Answer it out loud. The next one comes as soon as you press the button.
            </span>
          </div>
        </>
      ) : null}

      {running && answerWords > 0 ? (
        <p className="note" role="status">
          Listening — {answerWords} {answerWords === 1 ? 'word' : 'words'} so far.
        </p>
      ) : null}

      {recorded === null ? null : (
        <p className="note" role="status">
          {recorded}
        </p>
      )}

      {/* Said while it runs rather than only at the end: the thing somebody
          wants to know mid-interview is where all this is going, and the answer
          is that it is going nowhere until they have looked at it. */}
      {running ? <p className="note">{SIMULATION_REVIEW_NOTE}</p> : null}
    </div>
  );
}
