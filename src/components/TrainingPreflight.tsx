/**
 * The preflight readout — spec §7 step 1.
 *
 * This is the screen that tells somebody why they cannot start, so it is a
 * status readout and not a form: one row per check, what it is called, how it
 * came out, the value behind it, and underneath it the one sentence saying what
 * to go and do about it.
 *
 * The backend sends a reason code. Every sentence here comes from the tables in
 * `types.ts`, because "input level below threshold" is a true thing to log and
 * a useless thing to put in front of somebody who is interviewing on Thursday.
 */

import type { JSX } from 'react';
import { About } from './About';

import type { PreflightState, TrainingPreflight as Preflight } from '../lib/types';
import {
  preflightCheckLabel,
  preflightProblemMessage,
  preflightStateLabel,
} from '../lib/types';
import { preflightSummary } from '../lib/useCalibration';

/**
 * The pill each state wears.
 *
 * Colour is the second signal and never the only one — the word is in the pill,
 * so the row reads the same to somebody who cannot see the difference between
 * the green one and the amber one.
 */
const STATE_PILLS: Record<PreflightState, string> = {
  ready: 'pill--ok',
  warning: 'pill--muted',
  blocked: 'pill--warning',
  unknown: 'pill--muted',
};

interface TrainingPreflightProps {
  /** `null` until the checks have been read. Not the same as nothing wrong. */
  preflight: Preflight | null;
  busy: boolean;
  onCheck: () => void;
}

export function TrainingPreflight({
  preflight,
  busy,
  onCheck,
}: TrainingPreflightProps): JSX.Element {
  return (
    <div className="tool-console">
      <h3>Before you start</h3>
      <About>
        <p className="note">
          What has to be working before a training session is worth your time. All of it is
          checked on this machine, and none of it is sent anywhere.
        </p>
      </About>

      {/* Spoken as it changes: this is the line that says whether the person
          can start, and it is the one that moves when they fix something. */}
      <p className="note" role="status">
        {preflightSummary(preflight)}
      </p>

      {preflight === null ? null : (
        <ul className="preflight">
          {preflight.checks.map((check) => (
            <li key={check.id} className="preflight__row">
              <span className="preflight__name">{preflightCheckLabel(check.id)}</span>
              <span className={`pill ${STATE_PILLS[check.state]}`}>
                {preflightStateLabel(check.state)}
              </span>
              {/* The value the check actually read: a device name, a language,
                  a level. Beside the state rather than instead of it, because
                  "Ready" and "Blue Yeti" answer two different questions. */}
              <span className="note mono">{check.detail ?? ''}</span>
              {check.problem === null ? null : (
                <p className="source__problem">{preflightProblemMessage(check.problem)}</p>
              )}
            </li>
          ))}
        </ul>
      )}

      <div className="audio__bar">
        <button type="button" className="toggle" onClick={onCheck} disabled={busy}>
          Check again
        </button>
      </div>
    </div>
  );
}
