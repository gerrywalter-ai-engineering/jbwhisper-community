/**
 * The transport strip.
 *
 * Tabs hide things, and the one thing that must never be hidden during an
 * interview is whether the machine is actually hearing you. So the chain and
 * its meters sit above the tabs, always visible, whichever section is open.
 *
 * It is laid out like the top of a mixing desk on purpose. This is an
 * instrument, used by somebody who is about to speak and has no attention to
 * spare: lamps that are lit or dark, meters that move, one button. The rest of
 * the application can be a settings screen; this part has to be readable in the
 * half-second before you start talking.
 *
 * A lamp reports what is *working*, not what has been started — a transcription
 * manager whose every socket failed reports "running" exactly like a healthy
 * one, and a lamp that lies about that is worse than no lamp.
 */

import { useCallback, useEffect, useState, type JSX } from 'react';
import { listen } from '@tauri-apps/api/event';

import { AUDIO_LEVEL_EVENT, INTERVIEW_PAUSED_EVENT, api, describeError } from '../lib/ipc';
import { useSilence } from '../lib/useSilence';
import type { AudioLevelEvent, AudioSource, TrainingStatus } from '../lib/types';
import { audioSourceLabel, trainingModeLabel } from '../lib/types';
import type { Session } from '../lib/useSession';

/**
 * What training is actually doing right now, in one sentence.
 *
 * Exported because it is the only interesting logic in the strip and the states
 * it distinguishes — recording but capturing nothing, reading afterwards,
 * paused — are exactly the ones somebody would otherwise misread.
 */
export function describeTraining(training: TrainingStatus): string {
  if (training.harvesting) {
    return 'A model is reading the whole transcript and taking the questions and answers out of it.';
  }
  if (training.paused) {
    return 'Nothing is being captured until you resume.';
  }
  if (training.mode === 'transcript') {
    return `Recording the stream. Nothing is captured until you stop${
      training.captured > 0 ? `; ${training.captured} filed so far` : ''
    }.`;
  }
  // Calibration is the candidate speaking to be measured, not to be believed —
  // for a reading passage the words are not even theirs. Saying "capturing your
  // answers" here would tell somebody their reading was being filed as
  // something they know, which is the one thing it can never become.
  if (
    training.mode === 'reading_calibration' ||
    training.mode === 'paraphrase_calibration'
  ) {
    return `Learning how you speak. Nothing said here is kept as something you know${
      training.captured > 0 ? `; ${training.captured} recorded so far` : ''
    }.`;
  }
  const captured = training.captured > 0 ? `${training.captured} captured` : 'Listening';
  const pending = training.pending > 0 ? `, ${training.pending} awaiting review` : '';
  return `Capturing your answers instead of generating them. ${captured}${pending}.`;
}

/** Quietest level the meter shows. Below this the room is effectively silent. */
const FLOOR_DBFS = -60;

interface TransportProps {
  session: Session;
  /** Sources the configuration actually captures. */
  sources: readonly AudioSource[];
  /** Training Mode, so the strip can say when answers are not being generated. */
  training: TrainingStatus;
  /** Where a failed pause or clear is reported, rather than swallowed. */
  onError: (message: string | null) => void;
  /**
   * What Start does.
   *
   * Not `session.start` any more. An interview now begins by saying what it is
   * allowed to do, so the button opens that question and the owner of the
   * dialog starts the session once it has been answered. Stop is unchanged —
   * there is nothing to ask on the way out.
   */
  onStart: () => void;
}

export function Transport({
  session,
  sources,
  training,
  onStart,
  onError,
}: TransportProps): JSX.Element {
  const [levels, setLevels] = useState<Partial<Record<AudioSource, AudioLevelEvent>>>({});

  useEffect(() => {
    const subscription = listen<AudioLevelEvent>(AUDIO_LEVEL_EVENT, (event) => {
      setLevels((previous) => ({ ...previous, [event.payload.source]: event.payload }));
    });

    return () => {
      void subscription.then((unlisten) => {
        unlisten();
      });
    };
  }, []);

  const { stages, health } = session;
  // Held here rather than in the session hook: pausing changes nothing about
  // which stages are up, and threading it through the stage poller would make
  // a display flag look like part of the lifecycle.
  const [paused, setPaused] = useState(false);
  const [pausing, setPausing] = useState(false);

  useEffect(() => {
    // Ask once on mount, because a window opened mid-interview has no idea.
    void api.interviewPaused().then(setPaused).catch(() => {
      // Not knowing is the same as not paused, and an error banner about a
      // button state would be noise.
    });
    const subscription = listen<boolean>(INTERVIEW_PAUSED_EVENT, (event) => {
      setPaused(event.payload);
    });
    return () => {
      void subscription.then((unlisten) => {
        unlisten();
      });
    };
  }, []);

  const togglePause = useCallback(() => {
    setPausing(true);
    const change = paused ? api.resumeInterview() : api.pauseInterview();
    change
      .then(setPaused)
      .catch((raw: unknown) => onError(describeError(raw)))
      .finally(() => setPausing(false));
  }, [paused, onError]);

  // Clear removes the whole run: the answer field, the ticker and what the
  // interview kept in memory - not only the display. A running interview is
  // stopped first, once the person confirms it.
  const clearView = useCallback(() => {
    api
      .clearRun(false)
      .catch((raw: unknown) => {
        const message = describeError(raw);
        if (/still going/i.test(message)) {
          if (window.confirm('An interview is running. Stop it and clear everything?')) {
            return api.clearRun(true).then(() => undefined);
          }
          return undefined;
        }
        throw raw;
      })
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [onError]);
  // A source that is connected and hearing nothing is healthy by every measure
  // except the only one that matters.
  const silence = useSilence(sources as AudioSource[], stages.audio);

  return (
    <div className="transport">
      <button
        type="button"
        className={`transport__run ${session.partial ? 'transport__run--live' : ''}`}
        onClick={session.partial ? session.stop : onStart}
        disabled={session.busy}
        aria-label={session.partial ? 'Stop the interview' : 'Start the interview'}
      >
        <span className="transport__dot" aria-hidden="true" />
        {session.busy ? 'Working' : session.partial ? 'Stop' : 'Start interview'}
      </button>

      <div className="transport__secondary">
        {/* Only while something is running: pausing a stopped interview is not
            a state, and a live button that does nothing is worse than none. */}
        {session.partial ? (
          <button
            type="button"
            className={`transport__minor ${paused ? 'transport__minor--on' : ''}`}
            onClick={togglePause}
            disabled={pausing || session.busy}
            aria-pressed={paused}
            aria-label={paused ? 'Resume the interview' : 'Pause the interview'}
            title={
              paused
                ? 'Resume: audio starts reaching the provider again and questions are answered.'
                : 'Pause: no audio is sent, nothing is transcribed, nothing is answered. The session stays open.'
            }
          >
            {paused ? 'Resume' : 'Pause'}
          </button>
        ) : null}
        <button
          type="button"
          className="transport__minor"
          onClick={clearView}
          title="Clear the conversation from the screen. Nothing said is forgotten."
        >
          Clear
        </button>
      </div>

      <ol className="transport__chain">
        <Lamp label="Capture" on={stages.audio} />
        <Lamp
          label="Transcribe"
          on={stages.transcription && health.transcriptionReady}
          // Started but no socket is ready: the distinction the old chain hid.
          pending={stages.transcription && !health.transcriptionReady}
        />
        <Lamp label="Understand" on={stages.understanding} count={health.readings} />
        {/* In training the answer stage is deliberately idle, and a dark lamp
            there would read as a fault. It reports what is actually happening
            instead: pairs are being captured. */}
        {training.active ? (
          <Lamp label="Capture Q&A" on={!training.paused} count={training.captured} />
        ) : (
          <Lamp
            label="Answer"
            on={health.answering || health.answers > 0}
            pending={health.answering && health.answers === 0}
            count={health.answers}
          />
        )}
      </ol>

      <div className="transport__meters">
        {sources.length === 0 ? (
          <p className="transport__hint">No capture source is switched on.</p>
        ) : (
          sources.map((source) => (
            <Meter key={source} source={source} level={levels[source]} />
          ))
        )}
      </div>

      {/* Training changes what the application does with a question, so it must
          never be running without that being obvious. Above the tabs, in the
          strip that is always visible, for the same reason the meters are. */}
      {training.active || training.harvesting ? (
        <p className="transport__mode" role="status">
          <span className="transport__badge">
            {training.harvesting ? 'Reading transcript' : 'Training Mode'}
          </span>{' '}
          <strong>{trainingModeLabel(training.mode)}</strong>
          {training.paused ? ' — paused' : ''}.{' '}
          {describeTraining(training)}
        </p>
      ) : null}

      {silence.silent.length > 0 ? (
        <p className="transport__problem transport__problem--warn" role="status">
          <strong>{silence.silent.map(audioSourceLabel).join(' and ')} silent.</strong>{' '}
          Frames are arriving and every sample is zero. Check the device in
          Devices — a line input with nothing plugged in looks exactly like this.
        </p>
      ) : null}

      {health.problem ? (
        <p className="transport__problem" role="status">
          {health.problem}
        </p>
      ) : null}
    </div>
  );
}

/**
 * One stage of the chain.
 *
 * Three states, because two would collapse the useful distinction: dark means
 * stopped, amber means started but not yet doing anything, lit means working.
 */
function Lamp({
  label,
  on,
  pending = false,
  count,
}: {
  label: string;
  on: boolean;
  pending?: boolean;
  count?: number;
}): JSX.Element {
  const state = on ? 'on' : pending ? 'pending' : 'off';

  return (
    <li className={`lamp lamp--${state}`}>
      <span className="lamp__bulb" aria-hidden="true" />
      <span className="lamp__label">{label}</span>
      {on && count !== undefined && count > 0 ? (
        <span className="lamp__count mono">{count}</span>
      ) : null}
      <span className="visually-hidden">
        {on ? 'working' : pending ? 'starting' : 'stopped'}
      </span>
    </li>
  );
}

/** A level meter for one source, with its own reading in dB. */
function Meter({
  source,
  level,
}: {
  source: AudioSource;
  level: AudioLevelEvent | undefined;
}): JSX.Element {
  const dbfs = level?.levelDbfs ?? FLOOR_DBFS;
  const speech = level?.speech ?? false;
  const filled = Math.max(0, Math.min(100, ((dbfs - FLOOR_DBFS) / -FLOOR_DBFS) * 100));

  return (
    <div className={`meter ${speech ? 'meter--speech' : ''}`}>
      <span className="meter__name">{audioSourceLabel(source)}</span>
      <span
        className="meter__track"
        role="meter"
        aria-valuenow={Math.round(dbfs)}
        aria-valuemin={FLOOR_DBFS}
        aria-valuemax={0}
        aria-label={`${audioSourceLabel(source)} level`}
      >
        <span className="meter__fill" style={{ width: `${filled}%` }} />
      </span>
      <span className="meter__value mono">
        {dbfs <= FLOOR_DBFS ? '—' : `${Math.round(dbfs)} dB`}
      </span>
    </div>
  );
}
