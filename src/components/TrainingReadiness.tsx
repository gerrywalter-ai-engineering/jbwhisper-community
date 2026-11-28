/**
 * The category readiness ladder — spec §6 and §12.
 *
 * A status readout, not a form: one row per subject, what it is called, how far
 * it has got, how much has been learned, what that was built on, and — when
 * something is missing — the sentence saying what to go and do about it.
 *
 * Two things this screen exists to keep true.
 *
 * The first is that a percentage here is a reading about the application and
 * never a mark for the person. "System design 42%" a week before an interview
 * is a sentence somebody will read as a verdict on themselves unless it is made
 * plain that it is not one, so it is made plain twice: in the note at the top,
 * and in the words each rung of the ladder is given.
 *
 * The second is that a row saying something is missing must also say what to do
 * about it. A number that has stopped moving with no explanation is how
 * somebody decides the feature is broken rather than that nobody has answered a
 * leadership question since March.
 */

import { About } from './About';
import type { JSX } from 'react';

import type { CategoryReadiness, ReadinessLevel } from '../lib/types';
import {
  READINESS_NOTE,
  STALE_NOTE,
  describeCategorySamples,
  describeLastTrained,
  describeShortfall,
  readinessLevelLabel,
  readinessLevelMeaning,
  readinessPercent,
  voiceCategoryLabel,
} from '../lib/types';
import { byLeastLearned, readinessSummary } from '../lib/useGuided';

/**
 * The pill each rung wears.
 *
 * Nothing here is red, and that is deliberate rather than an oversight. A
 * subject with nothing in it is a subject nobody has trained yet, which is a
 * fact about the calendar; colouring it as a failure would be this application
 * telling somebody off for not having used it.
 *
 * Colour is the second signal in any case — the name of the rung is in the
 * pill, so the row reads the same to somebody who cannot tell the green one
 * from the grey one.
 */
const LEVEL_PILLS: Record<ReadinessLevel, string> = {
  not_trained: 'pill--muted',
  starting: 'pill--muted',
  basic: 'pill--muted',
  usable: 'pill--ok',
  strong: 'pill--ok',
  well_calibrated: 'pill--ok',
};

interface TrainingReadinessProps {
  /** Empty until the backend has answered. Not the same as nothing to train. */
  readiness: readonly CategoryReadiness[];
  busy: boolean;
  onRefresh: () => void;
}

export function TrainingReadiness({
  readiness,
  busy,
  onRefresh,
}: TrainingReadinessProps): JSX.Element {
  const rows = byLeastLearned(readiness);
  // Read once for the whole list, so two rows cannot disagree about what day it
  // is halfway down the panel.
  const now = Date.now();

  return (
    <div className="tool-console">

      {/* Spoken as it changes: this is the line that says whether there is
          anything worth doing tonight, and it is the one that moves. */}
      <p className="note" role="status">
        {readinessSummary(readiness)}
      </p>

      {rows.length === 0 ? null : (
        <ul className="readiness">
          {rows.map((entry) => {
            const percent = readinessPercent(entry.readiness);
            const name = voiceCategoryLabel(entry.category);
            const shortfall = describeShortfall(entry);

            return (
              <li key={entry.category} className="readiness__row">
                <span className="readiness__name">{name}</span>
                <span className={`pill ${LEVEL_PILLS[entry.level]}`}>
                  {readinessLevelLabel(entry.level)}
                </span>
                <span
                  className="meter__track readiness__track"
                  role="meter"
                  aria-valuenow={percent}
                  aria-valuemin={0}
                  aria-valuemax={100}
                  aria-label={`${name}: how much of the way you answer has been learned`}
                >
                  <span className="meter__fill" style={{ width: `${percent}%` }} />
                </span>
                <span className="meter__value mono">{percent}%</span>

                <p className="note readiness__detail">
                  {readinessLevelMeaning(entry.level)} {describeCategorySamples(entry)}{' '}
                  {describeLastTrained(entry, now)}
                </p>

                {entry.stale ? <p className="note readiness__detail">{STALE_NOTE}</p> : null}

                {/* What is missing, and what to do about it. The same slot the
                    preflight readout puts its one actionable sentence in. */}
                {shortfall === null ? null : (
                  <p className="note readiness__detail readiness__next">{shortfall}</p>
                )}
              </li>
            );
          })}
        </ul>
      )}

      <div className="audio__bar">
        <button type="button" className="toggle" onClick={onRefresh} disabled={busy}>
          Check again
        </button>
      </div>
      {/* Each subject is learned on its own: sounding like yourself about system
          design says nothing about how you talk about a team. */}
      <About>
        <p className="note">Each subject is learned on its own. {READINESS_NOTE}</p>
      </About>
    </div>
  );
}
