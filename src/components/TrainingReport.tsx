/**
 * What a training session came to — spec §7 step 9.
 *
 * The shape the specification lays out: how long and how much, then the
 * subjects with the most behind them, then the ones worth an evening, then
 * where the voice profile stands. Two things are added to that, because the
 * worked example implies both and neither survives being left implicit.
 *
 * **What changed.** "Current confidence 78%" is a fact about the profile, not
 * about the session — it reads the same whether the last twenty minutes taught
 * anything or nothing at all. So the profile section says what *moved*: how
 * many more examples there are, whether the rung went up, whether the typical
 * answer or the pace shifted. A session that moved none of them says so in
 * words rather than showing an unchanged number as though it were progress.
 *
 * **What to do next.** The planner already answers that on the Today's-session
 * card, and `nextActions` is that same plan run again with this session's
 * answers in it. It is rendered here as a continuation of that card and says so,
 * because two recommendations on one tab are two things to disagree.
 *
 * Nothing here is a mark. Spec §18 opens by saying these numbers exist to
 * improve the system rather than to grade the person, and there is a test that
 * sweeps every sentence on this screen for a word of appraisal.
 */

import type { JSX } from 'react';
import { About } from './About';

import type { TrainingReport as Report, TrainingSessionRef } from '../lib/types';
import {
  NO_REPORT_NOTE,
  REPORT_LOADING_NOTE,
  REPORT_NEXT_HEADING,
  REPORT_NEXT_NOTE,
  REPORT_NOTE,
  REPORT_NOTHING_NEXT_NOTE,
  REPORT_OVERLAP_NOTE,
  REPORT_PROFILE_HEADING,
  REPORT_STRONGEST_HEADING,
  REPORT_WEAKEST_HEADING,
  describeAnswerShape,
  describePlanItem,
  describeProfileChange,
  describeReportFigures,
  describeReportStanding,
  describeReportWhen,
  describeSessionChoice,
  selectionReasonLabel,
} from '../lib/types';
import { reportState } from '../lib/useReport';

interface TrainingReportProps {
  /** The report on screen. `null` when there is none — see `loaded`. */
  report: Report | null;
  /** Whether an answer has come back at all. Before it has, there is no news. */
  loaded: boolean;
  /** Past sessions that wrote a report, newest first. */
  sessions: readonly TrainingSessionRef[];
  /** Which one is being shown. `null` means whichever finished last. */
  selected: string | null;
  busy: boolean;
  /** Open one session's report, or the last that finished when omitted. */
  onLoad: (session?: string) => void;
}

export function TrainingReport({
  report,
  loaded,
  sessions,
  selected,
  busy,
  onLoad,
}: TrainingReportProps): JSX.Element {
  const state = reportState(loaded, report);
  // Read once for the whole card, so two lines cannot disagree about what day
  // it is halfway down it.
  const now = Date.now();

  return (
    <div className="tool-console">
      <h3>What that session came to</h3>
      <About>
        <p className="note">{REPORT_NOTE}</p>
      </About>

      {sessions.length === 0 ? null : (
        <div className="audio__bar">
          <label className="select">
            <span>Which session</span>
            <select
              value={selected ?? ''}
              disabled={busy}
              onChange={(event) => {
                const chosen = event.target.value;
                onLoad(chosen === '' ? undefined : chosen);
              }}
            >
              <option value="">The one that finished last</option>
              {sessions.map((session) => (
                <option key={session.id} value={session.id}>
                  {describeSessionChoice(session, now)}
                </option>
              ))}
            </select>
          </label>
          {/* The picker cannot re-choose what is already chosen, and the report
              somebody wants is usually the one written a moment ago. */}
          <button
            type="button"
            className="toggle"
            disabled={busy}
            onClick={() => onLoad(selected ?? undefined)}
          >
            Check again
          </button>
        </div>
      )}

      {state === 'loading' ? <p className="note">{REPORT_LOADING_NOTE}</p> : null}
      {state === 'none' ? <p className="note">{NO_REPORT_NOTE}</p> : null}

      {report === null || state !== 'ready' ? null : (
        <>
          <p className="note mono">{describeReportWhen(report, now)}</p>

          {/* The two-column readout spec §7 step 9 draws, in its own grid
              rather than the `facts` one: that grid truncates from the left for
              file paths, which is exactly wrong for a count. */}
          <dl className="report__figures">
            {describeReportFigures(report).map((figure) => (
              <Figure key={figure.label} label={figure.label} value={figure.value} />
            ))}
          </dl>

          {/* Said where somebody would try to add the middle two together and
              find they do not come to the number above them. */}
          <p className="note">{REPORT_OVERLAP_NOTE}</p>

          <Shape report={report} />

          {report.strongest.length === 0 ? null : (
            <>
              <p className="note">{REPORT_STRONGEST_HEADING}</p>
              <ul className="hits">
                {report.strongest.map((entry) => (
                  <li key={entry.category}>
                    <p>{describeReportStanding(entry)}</p>
                  </li>
                ))}
              </ul>
            </>
          )}

          {report.weakest.length === 0 ? null : (
            <>
              <p className="note">{REPORT_WEAKEST_HEADING}</p>
              <ul className="hits">
                {report.weakest.map((entry) => (
                  <li key={entry.category}>
                    <p>{describeReportStanding(entry)}</p>
                  </li>
                ))}
              </ul>
            </>
          )}

          <p className="note">{REPORT_PROFILE_HEADING}</p>
          <ul className="hits">
            {describeProfileChange(report.profileBefore, report.profileAfter).map((line) => (
              <li key={line}>
                <p>{line}</p>
              </li>
            ))}
          </ul>

          <p className="note">{REPORT_NEXT_HEADING}</p>
          {report.nextActions.length === 0 ? (
            <p className="note">{REPORT_NOTHING_NEXT_NOTE}</p>
          ) : (
            <>
              <ol className="plan">
                {report.nextActions.map((item, index) => (
                  <li key={`${item.category}-${index}`} className="plan__item">
                    <span className="plan__what">{describePlanItem(item)}</span>
                    <span className="note">Why: {selectionReasonLabel(item.reason)}.</span>
                  </li>
                ))}
              </ol>
              <p className="note">{REPORT_NEXT_NOTE}</p>
            </>
          )}
        </>
      )}
    </div>
  );
}

/** One row of the two-column readout. A fragment, so the grid stays a grid. */
export function Figure({ label, value }: { label: string; value: string }): JSX.Element {
  return (
    <>
      <dt>{label}</dt>
      <dd className="mono">{value}</dd>
    </>
  );
}

/**
 * How long the answers ran and how much was in them.
 *
 * Its own component only so that a session nobody answered anything in renders
 * nothing at all here: the backend reports a mean over an empty list as zero,
 * and "your answers ran about 0 seconds" is a finding about a person rather
 * than the absence of one.
 */
function Shape({ report }: { report: Report }): JSX.Element | null {
  const line = describeAnswerShape(report);
  if (line === null) return null;

  return <p className="note">{line}</p>;
}
