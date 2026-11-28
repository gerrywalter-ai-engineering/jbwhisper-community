/**
 * JobBlynt interview training, on the Practise stage.
 *
 * A job is prepared in JobBlynt (its description, fit review, evidence, the tailored resume the candidate
 * applied with, cover letter, gaps and recruiter concerns), and the training time for it is bought there or
 * included with Premium. Here the candidate picks the job, says which mode this is — Practice or Training,
 * never a real interview — and Agent 01 interviews them out loud for that job. The minutes are the same ones Monica uses in the browser:
 * JobBlynt's server counts them, only while training is live, and keeps what is left after a pause.
 *
 * The countdown on screen is a display between the server's readings; the server's count is the one charged.
 */
import { useCallback, useEffect, useMemo, useState, type JSX } from 'react';
import { listen } from '@tauri-apps/api/event';

import { api, describeError } from '../lib/ipc';
import type { JobblyntTrainingJob, JobblyntTrainingJobs, JobblyntTrainingView, TrainingMode } from '../lib/types';

const LEDGER_EVENT = 'jobblynt-training://meter';
const TRANSCRIPT_EVENT = 'live://transcript';
const STATUS_EVENT = 'live://status';
const LIVE = ['ACTIVE', 'PENDING'];

/** What a start is doing right now, from the interviewer's connection state. Nothing is charged in any of them. */
export function startingLine(phase: string): string {
  switch (phase) {
    case 'connecting':
      return 'Connecting to Agent 01… No training time is used yet.';
    case 'live':
      return 'Connected. The clock starts with Agent 01’s first words…';
    case 'stopping':
    case 'stopped':
      return 'Cancelling… No training time was used.';
    case 'failed':
      return 'Agent 01 could not connect.';
    default:
      return 'Preparing the interview for this job… No training time is used yet.';
  }
}

/** 20:00, 07:34, 60:00 — minutes and seconds, the way a training clock reads. */
export function trainingClock(seconds: number): string {
  const s = Math.max(0, Math.floor(seconds || 0));
  return `${String(Math.floor(s / 60)).padStart(2, '0')}:${String(s % 60).padStart(2, '0')}`;
}

function until(iso: string): string {
  const date = new Date(iso);
  return Number.isNaN(date.getTime())
    ? ''
    : date.toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' });
}

const creditName = (source: string, type: string) =>
  source === 'PREMIUM_INCLUDED' ? 'Premium HR Training' : type === 'FULL' ? 'Full Training' : 'HR Training';

interface Props {
  /** A training that is not JobBlynt's is running: this panel waits. */
  otherTrainingActive: boolean;
  /** The mode JBWhisper runs the session in, so the matching practice panel opens with the questions. */
  onStarted: (mode: TrainingMode) => void;
}

export function JobblyntTraining({ otherTrainingActive, onStarted }: Props): JSX.Element {
  const [data, setData] = useState<JobblyntTrainingJobs | null>(null);
  const [view, setView] = useState<JobblyntTrainingView | null>(null);
  const [synced, setSynced] = useState(Date.now());
  const [jobKey, setJobKey] = useState('');
  const [creditId, setCreditId] = useState('');
  const [mode, setMode] = useState<'PRACTICE' | 'TRAINING'>('PRACTICE');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [, tick] = useState(0);
  const [lines, setLines] = useState<{ speaker: string; text: string }[]>([]);
  const [starting, setStarting] = useState(false);
  const [phase, setPhase] = useState('');

  const load = useCallback(async () => {
    try {
      const next = await api.jobblyntTrainingJobs();
      setData(next);
      setError('');
    } catch (e) {
      setError(describeError(e));
    }
  }, []);

  useEffect(() => {
    void load();
    api.jobblyntTrainingStatus().then((v) => { if (v) { setView(v); setSynced(Date.now()); } }).catch(() => undefined);
    const unlisten = listen<JobblyntTrainingView>(LEDGER_EVENT, (event) => {
      setView(event.payload);
      setSynced(Date.now());
      if (!LIVE.includes(event.payload.status)) void load();
    });
    // The interview as it happens: Agent 01's questions, and what the candidate said where it is transcribed.
    const transcript = listen<{ mode: string; speaker: string; text: string }>(TRANSCRIPT_EVENT, (event) => {
      const { mode, speaker, text } = event.payload;
      if (mode !== 'duplex' || !text.trim()) return;
      setLines((previous) => {
        const last = previous[previous.length - 1];
        const next = last && last.speaker === speaker
          ? [...previous.slice(0, -1), { speaker, text: `${last.text}${text}` }]
          : [...previous, { speaker, text }];
        return next.slice(-4);
      });
    });
    // Where a start has got to. Starting takes a few seconds (two connections, then Agent 01's first words), and a
    // button that only says "Starting…" for that long reads as a hang.
    const status = listen<{ mode: string; state: string }>(STATUS_EVENT, (event) => {
      if (event.payload.mode === 'duplex') setPhase(event.payload.state);
    });
    return () => {
      void unlisten.then((stop) => stop());
      void transcript.then((stop) => stop());
      void status.then((stop) => stop());
    };
  }, [load]);

  const running = !!view && view.status === 'ACTIVE';
  useEffect(() => {
    if (!running) return undefined;
    const timer = window.setInterval(() => tick((n) => n + 1), 1000);
    return () => window.clearInterval(timer);
  }, [running]);

  const jobs = useMemo(() => data?.jobs ?? [], [data]);
  const job: JobblyntTrainingJob | undefined = useMemo(() => jobs.find((j) => j.jobKey === jobKey) ?? jobs[0], [jobs, jobKey]);
  const usable = (job?.credits ?? []).filter((c) => c.usable).sort((a, b) => Date.parse(a.expiresAt) - Date.parse(b.expiresAt));
  const credit = usable.find((c) => c.id === creditId) ?? usable[0];

  const start = async (takeOver = false) => {
    if (!job || !credit) return;
    setBusy(true);
    setStarting(true);
    setPhase('');
    setError('');
    setLines([]);
    try {
      const started = await api.jobblyntTrainingStart(job.jobKey, credit.id, mode, takeOver);
      setView(started);
      setSynced(Date.now());
      onStarted(mode === 'TRAINING' ? 'live' : 'simulation');
    } catch (e) {
      const message = describeError(e);
      if (/already running/i.test(message) && !takeOver && window.confirm(`${message}\n\nContinue here instead? That training stops at its last saved second.`)) {
        setBusy(false);
        setStarting(false);
        return start(true);
      }
      setError(message);
    } finally {
      setBusy(false);
      setStarting(false);
    }
  };

  // Cancel a start that is still connecting. Ending takes the interviewer down, which ends the start's wait at once;
  // the armed session is cancelled uncharged by the start itself.
  const cancelStart = () => {
    setPhase('stopping');
    api.jobblyntTrainingEnd().catch((e: unknown) => setError(describeError(e)));
  };

  const stop = async (kind: 'pause' | 'end') => {
    setBusy(true);
    try {
      const last = kind === 'pause' ? await api.jobblyntTrainingPause() : await api.jobblyntTrainingEnd();
      if (last) { setView(last); setSynced(Date.now()); }
      await load();
    } catch (e) {
      setError(describeError(e));
    } finally {
      setBusy(false);
    }
  };

  const remaining = view
    ? Math.max(0, view.remainingSeconds - (running ? Math.floor((Date.now() - synced) / 1000) : 0))
    : 0;
  const stopped = view && !LIVE.includes(view.status) ? view : null;

  return (
    <section className="featured featured--open jbt" aria-labelledby="jbt-title">
      <div className="featured__head">
        <div className="featured__text">
          <span className="featured__badge">JobBlynt</span>
          <h3 className="featured__title" id="jbt-title">Interview training for a job</h3>
          <p className="featured__line">
            Train for a job you prepared in JobBlynt, with the same minutes Monica uses. Only live training counts.
          </p>
        </div>
        {!running ? (
          <button type="button" className="secondary" disabled={busy} onClick={() => void load()}>
            Refresh
          </button>
        ) : null}
      </div>

      <div className="featured__body">
        {running && view ? (
          <div className="jbt-live" aria-live="polite">
            <span className="jbt-k">Training time</span>
            <div className="jbt-clock">
              {trainingClock(remaining)}
              <small>remaining</small>
            </div>
            <p className="jbt-line">
              Agent 01 is interviewing you for {view.title} ·{' '}
              {view.complianceMode === 'TRAINING' ? 'Training mode' : 'Practice mode'}. Answer out loud. Pause any
              time — your remaining time is saved.
            </p>
            {lines.length > 0 ? (
              <div className="jbt-lines" aria-label="The interview so far">
                {lines.map((line, index) => (
                  <p key={index}>
                    <b>{line.speaker === 'interviewer' ? 'Agent 01' : 'You'}</b> {line.text.slice(-280)}
                  </p>
                ))}
              </div>
            ) : null}
            <div className="jbt-actions">
              <button type="button" className="primary" disabled={busy} onClick={() => void stop('pause')}>
                Pause
              </button>
              <button type="button" className="secondary" disabled={busy} onClick={() => void stop('end')}>
                End for now
              </button>
            </div>
          </div>
        ) : (
          <>
            {stopped && stopped.status !== 'CANCELLED' ? (
              <div className={`jbt-stopped ${stopped.remainingSeconds <= 0 ? 'jbt-stopped--zero' : ''}`}>
                <span className="jbt-k">
                  {stopped.remainingSeconds <= 0
                    ? 'Your training time has been used'
                    : stopped.status === 'PAUSED'
                      ? 'Training paused'
                      : 'Training stopped'}
                </span>
                <div className="jbt-clock">
                  {trainingClock(stopped.remainingSeconds)}
                  <small>remaining</small>
                </div>
                <p className="jbt-line">
                  {stopped.message ??
                    (stopped.remainingSeconds <= 0
                      ? 'Book another training for this job in JobBlynt to continue. Nothing is charged or renewed automatically.'
                      : 'Your remaining time is saved.')}
                </p>
              </div>
            ) : null}

            {data && jobs.length === 0 ? (
              <p className="jbt-line">
                No job is prepared yet. In JobBlynt, open a tailored resume, choose Interview, and prepare the
                interview training — preparing uses no training time.
              </p>
            ) : null}

            {jobs.length > 0 ? (
              <div className="jbt-form">
                <label className="jbt-field">
                  <span>Job</span>
                  <select value={job?.jobKey ?? ''} onChange={(e) => { setJobKey(e.target.value); setCreditId(''); }} disabled={busy}>
                    {jobs.map((j) => (
                      <option key={j.jobKey} value={j.jobKey}>
                        {[j.title, j.company].filter(Boolean).join(' · ') || j.jobKey} — {trainingClock(j.remainingSeconds)} left
                      </option>
                    ))}
                  </select>
                </label>
                {usable.length > 1 ? (
                  <label className="jbt-field">
                    <span>Training time</span>
                    <select value={credit?.id ?? ''} onChange={(e) => setCreditId(e.target.value)} disabled={busy}>
                      {usable.map((c) => (
                        <option key={c.id} value={c.id}>
                          {creditName(c.source, c.trainingType)} — {trainingClock(c.remainingSeconds)} left, until {until(c.expiresAt)}
                        </option>
                      ))}
                    </select>
                  </label>
                ) : credit ? (
                  <p className="jbt-line">
                    {creditName(credit.source, credit.trainingType)}: <b>{trainingClock(credit.remainingSeconds)}</b> remaining,
                    available until {until(credit.expiresAt)}.
                  </p>
                ) : (
                  <p className="jbt-line">
                    No training time is left for this job. Book HR or Full training for it in JobBlynt — nothing renews
                    automatically.
                  </p>
                )}

                <fieldset className="jbt-modes" disabled={busy}>
                  <legend>Compliance mode</legend>
                  <label className={`jbt-mode ${mode === 'PRACTICE' ? 'jbt-mode--on' : ''}`}>
                    <input type="radio" name="jbt-mode" checked={mode === 'PRACTICE'} onChange={() => setMode('PRACTICE')} />
                    <span><b>Practice</b> Private interview preparation: Agent 01 interviews you out loud for this job, with follow-up questions.</span>
                  </label>
                  <label className={`jbt-mode ${mode === 'TRAINING' ? 'jbt-mode--on' : ''}`}>
                    <input type="radio" name="jbt-mode" checked={mode === 'TRAINING'} onChange={() => setMode('TRAINING')} />
                    <span><b>Training</b> The same spoken interview; you answer, and JBWhisper captures and evaluates your answers.</span>
                  </label>
                  <p className="jbt-note">
                    Restricted Live and Verified AI Live are for real interviews and never use training time. JBWhisper
                    never assumes an employer allows AI help.
                  </p>
                </fieldset>

                <div className="jbt-actions">
                  <button
                    type="button"
                    className="primary"
                    disabled={busy || !credit || otherTrainingActive}
                    onClick={() => void start()}
                  >
                    {busy ? 'Starting…' : stopped && stopped.remainingSeconds > 0 ? 'Continue Interview' : 'Start Interview'}
                  </button>
                  {starting ? (
                    <button type="button" className="secondary" disabled={phase === 'stopping'} onClick={cancelStart}>
                      Cancel
                    </button>
                  ) : null}
                  {otherTrainingActive ? <span className="jbt-note">Stop the training that is running first.</span> : null}
                </div>
                {starting ? (
                  <p className="jbt-note" role="status" aria-live="polite">
                    {startingLine(phase)}
                  </p>
                ) : null}
                <p className="jbt-note">
                  The clock starts when Agent 01 starts speaking, not while connecting. Agent 01 speaks on your default
                  output, or on the output chosen for Agent 01 in Devices. Headphones work best; your microphone is not
                  heard while Agent 01 is speaking.
                </p>
              </div>
            ) : null}
          </>
        )}
        {error ? <p className="notice notice-error" role="alert">{error}</p> : null}
      </div>
    </section>
  );
}
