/**
 * Whether you still sound like the profile — spec §9.8.
 *
 * A status readout with one action on it, and the action is only there on the
 * one state that calls for it. Three things this screen exists to keep true.
 *
 * **It describes, it does not judge.** Somebody who has spent six months on a
 * different kind of work speaks differently about it, and that is a fact about
 * the six months. Every sentence here is about two sets of answers rather than
 * about the person who gave them.
 *
 * **"Not enough to tell" reads as not enough to tell.** It is the state on the
 * day this is installed, and it is the one that would be easiest to soften into
 * "stable" — which would be the application claiming to have checked something
 * it has not. So it says there is nothing to compare, says what would change
 * that, and is given no list of findings underneath it, because it has none.
 *
 * **The finding and the fix are in one place.** When the comparison says the
 * stored style no longer describes how somebody has been speaking, the button
 * that acts on it is on this card, beside the sentence that said so — not two
 * cards further down under a heading about profiles.
 */

import { About } from './About';
import type { JSX } from 'react';

import type { DriftReport, DriftState } from '../lib/types';
import {
  DRIFT_LOADING_NOTE,
  DRIFT_NOTE,
  DRIFT_NOTHING_MEASURED,
  DRIFT_REBUILD_LABEL,
  DRIFT_REBUILD_NOTE,
  MEASUREMENT_NOTE,
  describeDrift,
  describeDriftBasis,
  describeDriftCorrections,
  describeDriftSince,
  driftOffersRebuild,
  driftStateLabel,
  driftStateMeaning,
} from '../lib/types';
import { canRebuildForDrift } from '../lib/useDrift';

/**
 * The pill each state wears.
 *
 * Nothing here is red, for the reason nothing on the readiness ladder is:
 * speaking differently from how you spoke in March is not a failure. The one
 * state with something to do about it wears the warning pill, which is the
 * codebase's "this wants your attention" rather than "this is wrong".
 */
const DRIFT_PILLS: Record<DriftState, string> = {
  stable: 'pill--ok',
  minor_drift: 'pill--muted',
  update_recommended: 'pill--warning',
  insufficient_recent_data: 'pill--muted',
};

interface VoiceDriftProps {
  /** The comparison, or `null` until the first answer has come back. */
  report: DriftReport | null;
  busy: boolean;
  onRefresh: () => void;
  /** Learn the style again from everything kept. Offered on one state only. */
  onRebuild: () => void;
}

export function VoiceDrift({ report, busy, onRefresh, onRebuild }: VoiceDriftProps): JSX.Element {
  // Read once for the card, so two lines cannot disagree about what day it is.
  const now = Date.now();
  const lines = report === null ? [] : describeDrift(report);
  const since = report === null ? null : describeDriftSince(report, now);
  // How much of this the person did on purpose — spec §9.7. A change somebody
  // made by rewording their own answers is a different finding from one that
  // fell out of what they happened to be asked.
  const deliberate = report === null ? null : describeDriftCorrections(report);

  return (
    <div className="tool-console">
      <h3>How you have been sounding lately</h3>

      {report === null ? (
        <p className="note">{DRIFT_LOADING_NOTE}</p>
      ) : (
        <>
          <div className="audio__bar">
            <span className={`pill ${DRIFT_PILLS[report.state]}`}>
              {driftStateLabel(report.state)}
            </span>
            <span className="note">{describeDriftBasis(report)}</span>
          </div>

          <p className="note" role="status">
            {driftStateMeaning(report.state)}
          </p>

          {since === null ? null : <p className="note">{since}</p>}
          {deliberate === null ? null : <p className="note">{deliberate}</p>}

          {/* A state with nothing to compare has no findings, and is given
              none: a list here would read as though something had been
              measured. A state that did compare and found nothing worth a
              sentence says that, rather than showing an empty list. */}
          {report.state === 'insufficient_recent_data' ? null : lines.length === 0 ? (
            <p className="note">{DRIFT_NOTHING_MEASURED}</p>
          ) : (
            <>
              <ul className="hits">
                {lines.map((line) => (
                  <li key={line}>
                    <p>{line}</p>
                  </li>
                ))}
              </ul>
            </>
          )}
        </>
      )}

      <div className="audio__bar">
        {/* The remedy, beside the finding. Present only where it is the
            answer — offering it under "still sounds like you" would be
            offering a cure for something the card has just said is not
            happening. */}
        {report !== null && driftOffersRebuild(report.state) ? (
          <button
            type="button"
            className="primary"
            onClick={onRebuild}
            disabled={!canRebuildForDrift(report, busy)}
          >
            {DRIFT_REBUILD_LABEL}
          </button>
        ) : null}
        <button type="button" className="toggle" onClick={onRefresh} disabled={busy}>
          Check again
        </button>
      </div>

      {/* The reasoning, kept but out of the way of the finding and its remedy. */}
      <About>
        <p className="note">{DRIFT_NOTE}</p>
        {report !== null && report.state !== 'insufficient_recent_data' && lines.length > 0 ? (
          <p className="note">{MEASUREMENT_NOTE}</p>
        ) : null}
        {report !== null && driftOffersRebuild(report.state) ? (
          <p className="note">{DRIFT_REBUILD_NOTE}</p>
        ) : null}
      </About>
    </div>
  );
}
