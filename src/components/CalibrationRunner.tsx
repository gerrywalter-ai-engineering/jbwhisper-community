/**
 * Voice calibration — spec §4.5, §4.6 and §13 phase B.
 *
 * One passage at a time, large enough to read aloud from across a desk, with
 * what to do with it above it and what the last one measured underneath.
 *
 * Two things this screen exists to keep true.
 *
 * The first is the promise of D2: a passage read here can never become
 * something the candidate knows. That is enforced in one function in the
 * backend, and it is written on this screen because somebody reading our
 * sentences into a microphone should be able to see it rather than be told it
 * in a specification they will never open.
 *
 * The second is that a measurement is not a verdict. Spec §4.1 is explicit:
 * "You spoke at about 140 words a minute" is a reading, "you speak too slowly"
 * is an opinion about a person, and this application does not have those.
 */

import type { JSX } from 'react';
import { About } from './About';
import { Hint } from './Hint';

import type {
  CalibrationKind,
  CalibrationResult,
  CalibrationScript,
  CalibrationStep,
  CalibrationSummary,
  ReadinessLevel,
} from '../lib/types';
import {
  CALIBRATION_KINDS,
  MEASUREMENT_NOTE,
  SILENT_READING_NOTE,
  calibrationInstruction,
  calibrationKindHint,
  calibrationKindLabel,
  calibrationLength,
  calibrationPassageTitle,
  calibrationProgress,
  calibrationSafetyNote,
  describeCalibrationOutcome,
  describeCalibrationPassage,
  describeCalibrationResult,
  describeCalibrationSummary,
  describeSpeechPace,
} from '../lib/types';

interface CalibrationRunnerProps {
  kind: CalibrationKind;
  /** The passages of the chosen kind, for saying what this will involve. */
  scripts: readonly CalibrationScript[];
  /** The passage on screen. `null` while nothing is running, and at the end. */
  step: CalibrationStep | null;
  /** What the last finished run came to, or `null` before there has been one. */
  summary: CalibrationSummary | null;
  /** Whether a calibration session is running now. */
  running: boolean;
  busy: boolean;
  /** Whether the checks above allow a start. */
  canStart: boolean;
  /**
   * Where the profile stands on the ladder of spec §12.
   *
   * `null` before the backend has said. The rung goes beside the percentage the
   * readout ends on, and it is sent rather than worked out here: the thresholds
   * are configuration a renderer cannot see.
   */
  profileLevel: ReadinessLevel | null;
  onKind: (kind: CalibrationKind) => void;
  onStart: () => void;
  onAdvance: () => void;
  onStop: () => void;
}

export function CalibrationRunner({
  kind,
  scripts,
  step,
  summary,
  running,
  busy,
  canStart,
  profileLevel,
  onKind,
  onStart,
  onAdvance,
  onStop,
}: CalibrationRunnerProps): JSX.Element {
  const last = step === null ? null : step.previous;
  const finalPassage = step !== null && step.index + 1 >= step.total;
  // What is actually running, which is the passage on screen rather than what
  // the picker says. A remount re-reads the run, and the two agree — but the
  // screen describing one calibration while somebody is doing the other is not
  // a failure worth leaving to that.
  const current = step === null ? kind : step.script.kind;

  return (
    <div className="tool-console">
      <h3>Voice calibration</h3>
      <About>
        <p className="note">
          How you speak, learned before you have answered a single interview question. You read
          what is on the screen and we listen to the pace, the pauses and the shape of your
          sentences. The words are ours, so nothing you read here is ever kept as something you
          know.
        </p>
      </About>

      {running ? null : (
        <>
          <fieldset className="training__modes">
            <legend className="note">Which calibration</legend>
            {CALIBRATION_KINDS.map((option) => (
              <label
                key={option}
                className={`training__mode ${kind === option ? 'training__mode--on' : ''}`}
              >
                <input
                  type="radio"
                  name="calibration-kind"
                  value={option}
                  checked={kind === option}
                  disabled={busy}
                  onChange={() => onKind(option)}
                />
                <span className="training__mode-name">
                  {calibrationKindLabel(option)}{' '}
                  <Hint label={`About ${calibrationKindLabel(option)}`}>
                    {calibrationKindHint(option)}
                  </Hint>
                </span>
              </label>
            ))}
          </fieldset>

          {scripts.length === 0 ? (
            <p className="note">Reading which passages this build ships with…</p>
          ) : (
            <p className="note">
              {scripts.length} {kind === 'reading' ? 'passages' : 'exercises'} ·{' '}
              {calibrationLength(scripts)}{' '}
              <Hint label="About stopping early">
                You can stop part way through; what you have already done still counts.
              </Hint>
            </p>
          )}

          <div className="audio__bar">
            <button
              type="button"
              className="primary"
              onClick={onStart}
              disabled={busy || !canStart || scripts.length === 0}
            >
              Start calibration
            </button>
            {canStart ? null : (
              <span className="note">
                Fix the microphone check first.
              </span>
            )}
          </div>

          {summary === null ? null : (
            <Finished
              summary={summary}
              scripts={scripts}
              heading="Your last calibration"
              profileLevel={profileLevel}
            />
          )}
        </>
      )}

      {running && step !== null ? (
        <>
          <p className="note mono">
            {calibrationProgress(step)} · {step.script.title}
          </p>

          {/* A reading is told what to do with the passage before it appears;
              a paraphrase is told first of all not to say it out loud, and
              what to do with it after it has been read. */}
          {current === 'reading' ? (
            <p className="calibration__ask">{calibrationInstruction(step.script)}</p>
          ) : (
            <p className="calibration__ask">{SILENT_READING_NOTE}</p>
          )}

          <p className="calibration__script">{step.script.text}</p>

          {current === 'paraphrase' ? (
            <p className="calibration__ask">{calibrationInstruction(step.script)}</p>
          ) : null}

          <div className="audio__bar">
            <button type="button" className="primary" onClick={onAdvance} disabled={busy}>
              {finalPassage
                ? 'Finish'
                : current === 'reading'
                  ? 'Next passage'
                  : 'Next exercise'}
            </button>
            <button type="button" className="toggle" onClick={onStop} disabled={busy}>
              Stop
            </button>
            <Hint label="How this works">
              Press the button when you have finished speaking; there is no rush.{' '}
              {calibrationSafetyNote(current)}
            </Hint>
          </div>

          {last === null ? null : <Measured result={last} kind={current} />}
        </>
      ) : null}

      {running && step === null ? (
        <>
          <p className="calibration__ask">That is the last one. Here is what it measured.</p>

          {summary === null ? (
            <p className="note">Working out what that came to…</p>
          ) : (
            <Finished
              summary={summary}
              scripts={scripts}
              heading="What your calibration measured"
              profileLevel={profileLevel}
            />
          )}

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
 * What the passage before this one measured.
 *
 * Shown between passages rather than saved for the end: somebody who has just
 * heard themselves read a paragraph is the right audience for what it sounded
 * like, and five readings with no feedback until the end is a form, not a
 * conversation.
 */
function Measured({
  result,
  kind,
}: {
  result: CalibrationResult;
  kind: CalibrationKind;
}): JSX.Element {
  return (
    <div className="tool-console">
      <h3>
        {kind === 'reading' ? 'What the last passage measured' : 'What the last one measured'}
      </h3>
      <ul className="hits">
        {describeCalibrationResult(result, kind).map((line) => (
          <li key={line}>
            <p>{line}</p>
          </li>
        ))}
      </ul>

      {result.patterns.length === 0 ? null : (
        <>
          <p className="note">What changed between the passage and how you said it:</p>
          <ul className="hits">
            {result.patterns.map((pattern) => (
              <li key={pattern}>
                <p>{pattern}</p>
              </li>
            ))}
          </ul>
        </>
      )}

      <p className="note">{MEASUREMENT_NOTE}</p>
    </div>
  );
}


/**
 * What a whole calibration came to.
 *
 * The first moment somebody sees that any of this did something — spec §4.1
 * and §13 phase B. So it shows the work (every passage, and what each one
 * measured), what it adds up to (the pace that went into the profile), and
 * what it produced (samples kept, and how far the profile has got), rather
 * than a single percentage that asks to be taken on trust.
 *
 * It stays on screen after the session ends. Somebody who leaves the tab and
 * comes back is usually coming back for exactly this.
 */
function Finished({
  summary,
  scripts,
  heading,
  profileLevel,
}: {
  summary: CalibrationSummary;
  scripts: readonly CalibrationScript[];
  heading: string;
  profileLevel: ReadinessLevel | null;
}): JSX.Element {
  const pace = summary.pace === null ? [] : describeSpeechPace(summary.pace);

  return (
    <div className="tool-console">
      <h3>{heading}</h3>

      <ul className="hits">
        {describeCalibrationSummary(summary).map((line) => (
          <li key={line}>
            <p>{line}</p>
          </li>
        ))}
      </ul>

      {summary.results.length === 0 ? null : (
        <>
          <p className="note">
            {summary.kind === 'reading' ? 'Passage by passage' : 'One at a time'}:
          </p>
          <ul className="hits">
            {summary.results.map((result, index) => (
              <li key={`${result.scriptId}-${index}`}>
                <span className="mono muted">
                  {calibrationPassageTitle(scripts, result.scriptId, index, summary.kind)}
                </span>
                <p>{describeCalibrationPassage(result, summary.kind)}</p>
              </li>
            ))}
          </ul>
        </>
      )}

      {pace.length === 0 ? null : (
        <>
          <p className="note">What that adds up to:</p>
          <ul className="hits">
            {pace.map((line) => (
              <li key={line}>
                <p>{line}</p>
              </li>
            ))}
          </ul>
        </>
      )}

      <ul className="hits">
        {describeCalibrationOutcome(summary, profileLevel).map((line) => (
          <li key={line}>
            <p>{line}</p>
          </li>
        ))}
      </ul>

      {/* Said again here, at the one moment somebody is being shown what this
          produced. It is the point at which "so what does it now have on me"
          is the natural next thought. */}
      <p className="note">{calibrationSafetyNote(summary.kind)}</p>
      <p className="note">{MEASUREMENT_NOTE}</p>
    </div>
  );
}
