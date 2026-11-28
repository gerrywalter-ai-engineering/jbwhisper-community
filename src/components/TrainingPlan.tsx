/**
 * Today's recommended session — spec §9.1.
 *
 * What to train, in what order, how many questions each, why each one is on the
 * list, and how long the whole thing will take. Built from what each subject
 * already has behind it, which is why it sits directly under the readiness
 * ladder: it is the same information turned into an evening's work.
 *
 * The one thing this screen must not do is promise an outcome. The projected
 * figure is the readiness arithmetic run again over answers that have not
 * happened yet — it says what the same measurement would come to if those
 * answers land the way the ones already given did. That caveat is on the screen
 * rather than in this comment, because the person reading the two percentages
 * is the person who needs it.
 */

import { useState, type JSX } from 'react';
import { About } from './About';

import type { TrainingPlan as Plan } from '../lib/types';
import {
  EMPTY_PLAN_NOTE,
  PLAN_DRIFT_NOTE,
  PROJECTION_NOTE,
  driftOffersRebuild,
  describePlanItem,
  describePlanLength,
  describePlanProjection,
  describePlanRole,
  selectionReasonLabel,
} from '../lib/types';

interface TrainingPlanProps {
  /** `null` until one has been worked out. Not the same as an empty plan. */
  plan: Plan | null;
  busy: boolean;
  /** Work it out again, optionally against a named job. */
  onReload: (role?: string) => void;
}

export function TrainingPlan({ plan, busy, onReload }: TrainingPlanProps): JSX.Element {
  // Local until it is applied. The plan is re-read whenever the session moves,
  // and a re-render arriving mid-sentence must not take the job title back out
  // of the box.
  const [role, setRole] = useState('');

  return (
    <div className="tool-console">
      <h3>Today’s recommended session</h3>
      <About>
        <p className="note">
          Worked out from what each subject already has behind it. It is a suggestion for one
          sitting rather than a target: twenty or thirty varied answers spread over several
          evenings are worth more than one long forced session.
        </p>
      </About>

      <div className="audio__bar">
        <label className="select">
          <span>The job you are training for</span>
          <input
            className="text-input"
            value={role}
            placeholder="Senior backend engineer"
            disabled={busy}
            onChange={(event) => setRole(event.target.value)}
          />
        </label>
        <button
          type="button"
          className="toggle"
          disabled={busy}
          onClick={() => {
            const named = role.trim();
            onReload(named === '' ? undefined : named);
          }}
        >
          Plan again
        </button>
      </div>

      {plan === null ? (
        <p className="note">Working out what would be worth doing today…</p>
      ) : (
        <>
          <p className="note">{describePlanRole(plan)}</p>

          {/* A plan built because the profile stopped describing the person is
              a different plan from one built because a subject is thin, and it
              is the same list of rows either way. This is the only thing that
              tells the two apart. */}
          {plan.drift !== null && driftOffersRebuild(plan.drift) ? (
            <p className="note">{PLAN_DRIFT_NOTE}</p>
          ) : null}

          {plan.items.length === 0 ? (
            <p className="note">{EMPTY_PLAN_NOTE}</p>
          ) : (
            <>
              <ol className="plan">
                {plan.items.map((item, index) => (
                  <li key={`${item.category}-${index}`} className="plan__item">
                    <span className="plan__what">{describePlanItem(item)}</span>
                    {/* Nobody is asked to spend twenty minutes on a subject
                        without being told why it came up. */}
                    <span className="note">Why: {selectionReasonLabel(item.reason)}.</span>
                  </li>
                ))}
              </ol>

              <p className="note">{describePlanLength(plan)}</p>
            </>
          )}

          <ul className="hits">
            {describePlanProjection(plan).map((line) => (
              <li key={line}>
                <p>{line}</p>
              </li>
            ))}
          </ul>

          <p className="note">{PROJECTION_NOTE}</p>
        </>
      )}
    </div>
  );
}
