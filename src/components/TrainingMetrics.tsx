/**
 * The numbers behind the training loop — spec §18.
 *
 * On the Diagnostics tab, beside the latency table, and deliberately not beside
 * the candidate's session. §18 opens by saying these exist to improve the
 * system rather than to grade the human, and the surest way to break that is to
 * put a review rate and a pairing confidence next to somebody's answers.
 *
 * Four groups, answering four different questions: what the last sitting
 * produced, what the profile is made of, where every subject stands, and what
 * the machinery cost to run.
 *
 * The one rule that governs the last group is `docs/BENCHMARKS.md`'s: **a
 * measurement that was never taken is absent, never zero.** Nought milliseconds
 * reads as instant, which is the opposite of never measured, so an unexercised
 * stage says so in words. The store-failure count is the exception and is meant
 * to be — nothing failed is a real answer.
 */

import type { JSX } from 'react';

import type { ReportFigure, TrainingMetrics as Metrics } from '../lib/types';
import {
  METRICS_NOTE,
  describeCoverage,
  describeReportStanding,
  describeSessionMetrics,
  describeSystemMetrics,
  describeVoiceMetrics,
} from '../lib/types';
import { byLeastLearned } from '../lib/useGuided';
import { Figure } from './TrainingReport';

interface TrainingMetricsProps {
  /** `null` until the backend has answered. Not the same as nothing measured. */
  metrics: Metrics | null;
}

export function TrainingMetrics({ metrics }: TrainingMetricsProps): JSX.Element {
  return (
    <div className="tool-console">
      <h3>Training</h3>
      <p className="note">{METRICS_NOTE}</p>

      {metrics === null ? (
        <p className="note">Reading what training has measured so far…</p>
      ) : (
        <>
          <Group heading="The last session" figures={describeSessionMetrics(metrics.session)} />
          <Group heading="The voice profile" figures={describeVoiceMetrics(metrics.voice)} />

          <p className="note">Coverage</p>
          <p className="note">{describeCoverage(metrics.coverage)}</p>
          {metrics.coverage.length === 0 ? null : (
            <ul className="hits">
              {byLeastLearned(metrics.coverage).map((entry) => (
                <li key={entry.category}>
                  <p>{describeReportStanding(entry)}</p>
                </li>
              ))}
            </ul>
          )}

          <Group heading="The machinery" figures={describeSystemMetrics(metrics.system)} />
        </>
      )}
    </div>
  );
}

function Group({
  heading,
  figures,
}: {
  heading: string;
  figures: readonly ReportFigure[];
}): JSX.Element {
  return (
    <>
      <p className="note">{heading}</p>
      <dl className="report__figures">
        {figures.map((figure) => (
          <Figure key={figure.label} label={figure.label} value={figure.value} />
        ))}
      </dl>
    </>
  );
}
