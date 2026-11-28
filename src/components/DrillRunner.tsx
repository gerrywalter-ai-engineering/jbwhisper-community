/**
 * Drills — spec §9.4, §9.5 and §9.6.
 *
 * The same shape as `CalibrationRunner` and `GuidedRunner`: one thing on screen
 * at a time, the question set large enough to answer without leaning in, the
 * constraint stated above it in plain words, where you are in the run, and one
 * button to move on.
 *
 * Three things this screen exists to keep true.
 *
 * A drill asks somebody to answer the same question three times, which is only
 * bearable if the reason is obvious. So each run says what it is for before it
 * starts, and every answer says what is different about this one — the shape to
 * aim at, who is listening, or what the interviewer is doing.
 *
 * A shape is not a deadline. The twenty, forty-five and ninety seconds of spec
 * §9.5 are a shape to aim at, and an answer that ran past one is a measurement
 * of how much room the answer wanted. Nothing on this screen may read as a
 * timer somebody failed.
 *
 * A challenge drill is not an opinion about the person. Spec §9.4 says so in as
 * many words, and this is the screen where it needs saying: being interrupted
 * and doubted by an application is unpleasant unless it is unmistakable what it
 * is for.
 *
 * The comparison is the point of a concision drill, so the three answers are
 * drawn together at the end rather than one at a time on the way past.
 */

import type { JSX } from 'react';
import { About } from './About';

import type { DrillKind, DrillResult, DrillStep } from '../lib/types';
import {
  CONCISION_NOTE,
  DEPTH_NOTE,
  DRILL_KINDS,
  MEASUREMENT_NOTE,
  describeConcisionComparison,
  describeDrillAnswer,
  describeDrillMeasurements,
  describeDrillResult,
  drillConstraint,
  drillConstraintDetail,
  drillKindHint,
  drillKindLabel,
  drillPressureLabel,
  drillProgress,
} from '../lib/types';
import { canAdvanceDrill, canStartDrill } from '../lib/useDrill';

interface DrillRunnerProps {
  kind: DrillKind;
  /** The question to work over. Blank leaves the choice to the backend. */
  question: string;
  /** The answer on screen. `null` while nothing is running, and at the end. */
  step: DrillStep | null;
  /** What each answer of the run measured, in the order they were given. */
  results: readonly DrillResult[];
  /** How many answers the run asked for. `0` before one has been seen. */
  total: number;
  /**
   * The question the last run worked over, when one has finished.
   *
   * Measurements with no question beside them are unreadable after a remount:
   * somebody coming back to the tab sees three timings and no way to tell what
   * they were three answers to.
   */
  lastQuestion: string | null;
  /** Whether a drill is running now. */
  running: boolean;
  busy: boolean;
  /** Whether the checks above allow a start. */
  canStart: boolean;
  /** Words heard in the answer being given right now. */
  answerWords: number;
  onKind: (kind: DrillKind) => void;
  onQuestion: (question: string) => void;
  onStart: () => void;
  onNext: () => void;
  onStop: () => void;
}

export function DrillRunner({
  kind,
  question,
  step,
  results,
  total,
  lastQuestion,
  running,
  busy,
  canStart,
  answerWords,
  onKind,
  onQuestion,
  onStart,
  onNext,
  onStop,
}: DrillRunnerProps): JSX.Element {
  // What is actually running, which is the answer on screen rather than what
  // the picker says. A remount re-reads the run and the two agree — but the
  // screen describing a concision drill while somebody is being interrupted is
  // not a failure worth leaving to that.
  const current = step?.kind ?? kind;
  const last = step === null ? null : step.previous;
  const finalAnswer = step !== null && step.index + 1 >= step.total;
  const missing = describeDrillMeasurements(results.length, total);
  // The backend stops the session on the step that ends the run — a finished
  // drill left running goes on paying to transcribe an empty room — so the
  // readout has to survive `running` going false underneath it. It is also what
  // somebody comes back to the tab to look at.
  const measured = results.length > 0;

  return (
    <div className="tool-console">
      <h3>Practice one question</h3>
      <About>
        <p className="note">
          One question, worked over several times, with something different asked of you each
          time. It is the same machinery as the rest of training — you answer out loud, and you
          look at every answer before any of it is kept.
        </p>
      </About>

      {running ? null : (
        <>
          <fieldset className="training__modes">
            <legend className="note">Which drill</legend>
            {DRILL_KINDS.map((option) => (
              <label
                key={option}
                className={`training__mode ${kind === option ? 'training__mode--on' : ''}`}
              >
                <input
                  type="radio"
                  name="drill-kind"
                  value={option}
                  checked={kind === option}
                  disabled={busy}
                  onChange={() => onKind(option)}
                />
                <span className="training__mode-name">{drillKindLabel(option)}</span>
                <span className="note">{drillKindHint(option)}</span>
              </label>
            ))}
          </fieldset>

          <label className="select">
            <span className="note">
              The question to work over. Leave it empty and one will be written for you, in the
              subject with the least behind it.
            </span>
            <textarea
              className="text-input"
              rows={2}
              value={question}
              disabled={busy}
              placeholder="The answer you always fumble"
              onChange={(event) => onQuestion(event.target.value)}
            />
          </label>

          <div className="audio__bar">
            <button
              type="button"
              className="primary"
              onClick={onStart}
              disabled={!canStart || !canStartDrill(running, busy)}
            >
              Start the drill
            </button>
            {canStart ? null : (
              <span className="note">
                Everything under “Before you start” has to be ready first.
              </span>
            )}
          </div>

          {measured ? (
            <Finished
              kind={current}
              results={results}
              missing={missing}
              heading="Your last drill"
              question={lastQuestion}
            />
          ) : null}
        </>
      )}

      {running && step !== null ? (
        <>
          <p className="note mono">
            {drillProgress(step)} · {drillKindLabel(step.kind)}
            {step.pressure === null ? '' : ` · ${drillPressureLabel(step.pressure)}`}
          </p>

          <p className="calibration__ask">{drillConstraint(step)}</p>

          <p className="guided__question">{step.question}</p>

          <p className="note">{drillConstraintDetail(step)}</p>

          <div className="audio__bar">
            <button
              type="button"
              className="primary"
              onClick={onNext}
              disabled={!canAdvanceDrill(running, busy, step)}
            >
              {finalAnswer ? 'Finish' : 'Next answer'}
            </button>
            <button type="button" className="toggle" onClick={onStop} disabled={busy}>
              Stop
            </button>
            <span className="note">
              Press the button when you have finished speaking — there is no countdown running.
            </span>
          </div>

          {answerWords > 0 ? (
            <p className="note" role="status">
              Listening — {answerWords} {answerWords === 1 ? 'word' : 'words'} so far.
            </p>
          ) : null}

          {last === null ? null : <Measured result={last} kind={current} />}
        </>
      ) : null}

      {running && step === null ? (
        <>
          <p className="calibration__ask">That is the last one. Here is what they measured.</p>
          <Finished
            kind={current}
            results={results}
            missing={missing}
            heading="The answers you gave"
          />
          <div className="audio__bar">
            <button type="button" className="primary" onClick={onStop} disabled={busy}>
              Done
            </button>
          </div>
        </>
      ) : null}
    </div>
  );
}

/**
 * What the answer before this one measured.
 *
 * Shown between answers rather than saved for the end, for the reason the
 * calibration readings are: somebody who has just given an answer is the right
 * audience for how long it ran. The line saying none of it is a mark goes
 * underneath every time it appears, and not once at the top of the panel where
 * it would scroll away.
 */
function Measured({ result, kind }: { result: DrillResult; kind: DrillKind }): JSX.Element {
  return (
    <div className="tool-console">
      <h3>What the last answer measured</h3>
      <ul className="hits">
        {describeDrillResult(result, kind).map((line) => (
          <li key={line}>
            <p>{line}</p>
          </li>
        ))}
      </ul>
      <p className="note">{MEASUREMENT_NOTE}</p>
    </div>
  );
}

/**
 * The whole run, once it has finished.
 *
 * A concision drill is the comparison — one answer at a time teaches nothing
 * about how the same person sounds at three lengths — so the answers are listed
 * together and the comparison drawn underneath them. The other two drills get
 * the list without the comparison: what changed between a recruiter and an
 * architect is the words, and this application does not have the words in front
 * of it here.
 */
function Finished({
  kind,
  results,
  missing,
  heading,
  question = null,
}: {
  kind: DrillKind;
  results: readonly DrillResult[];
  missing: string | null;
  heading: string;
  question?: string | null;
}): JSX.Element {
  return (
    <div className="tool-console">
      <h3>{heading}</h3>

      {question === null || question.length === 0 ? null : (
        <p className="note">The question you worked over: {question}</p>
      )}

      {results.length === 0 ? (
        <p className="note">
          Nothing was measured this time. The answers themselves are in the list below to be
          looked at, as they always are.
        </p>
      ) : (
        <ul className="hits">
          {results.map((result) => (
            <li key={result.step}>
              <span className="mono muted">Answer {result.step + 1}</span>
              <p>{describeDrillAnswer(result)}</p>
            </li>
          ))}
        </ul>
      )}

      {missing === null ? null : <p className="note">{missing}</p>}

      {kind === 'concision' && results.length > 0 ? (
        <>
          <p className="note">The same answer at each length:</p>
          <ul className="hits">
            {describeConcisionComparison(results).map((line) => (
              <li key={line}>
                <p>{line}</p>
              </li>
            ))}
          </ul>
        </>
      ) : null}

      {kind === 'depth' ? <p className="note">{DEPTH_NOTE}</p> : null}
      {kind === 'concision' ? <p className="note">{CONCISION_NOTE}</p> : null}
      <p className="note">{MEASUREMENT_NOTE}</p>
    </div>
  );
}
