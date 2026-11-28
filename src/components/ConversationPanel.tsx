/**
 * What the conversation model currently believes.
 *
 * Everything shown here is a model's reading, not a rule's. The distinction
 * that matters most in this panel is between "no reading yet" and "the model
 * says there is no question" — they look similar and mean opposite things, so
 * they are worded differently.
 */

import { useCallback, useEffect, useRef, useState, type JSX } from 'react';
import { listen } from '@tauri-apps/api/event';

import {
  CONVERSATION_ERROR_EVENT,
  CONVERSATION_STATE_EVENT,
  api,
  describeError,
} from '../lib/ipc';
import { usePlanGuard } from '../lib/planGuard';
import {
  CONTEXT_NEEDS,
  intentLabel,
  questionStatusLabel,
  type ConversationTelemetry,
  type VersionedState,
} from '../lib/types';

/// How often to check while nothing is running. Understanding is started from
/// the Start interview button and from a global hotkey too, so this panel has
/// to keep looking even when it believes there is nothing to look at.
const IDLE_POLL = 2000;

interface ConversationPanelProps {
  onError: (message: string | null) => void;
}

export function ConversationPanel({ onError }: ConversationPanelProps): JSX.Element {
  const [telemetry, setTelemetry] = useState<ConversationTelemetry | null>(null);
  const [reading, setReading] = useState<VersionedState | null>(null);
  const [failure, setFailure] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const running = telemetry?.running ?? false;

  const loadTelemetry = useCallback(() => {
    void api
      .conversationTelemetry()
      .then((next) => {
        setTelemetry(next);
        // Only adopt the polled reading if nothing newer arrived by event.
        setReading((previous) =>
          previous && next.state && previous.version > next.state.version ? previous : next.state,
        );
      })
      .catch(() => {
        // Diagnostics are a nicety; a failed poll should not raise an alarm.
      });
  }, []);

  useEffect(() => {
    loadTelemetry();
  }, [loadTelemetry]);

  useEffect(() => {
    const subscriptions = [
      listen<VersionedState>(CONVERSATION_STATE_EVENT, (event) => {
        // Readings can overtake each other; the newest version wins.
        setReading((previous) =>
          previous && previous.version > event.payload.version ? previous : event.payload,
        );
        setFailure(null);
      }),
      listen<string>(CONVERSATION_ERROR_EVENT, (event) => {
        setFailure(event.payload);
      }),
    ];

    return () => {
      for (const subscription of subscriptions) {
        void subscription.then((unlisten) => {
          unlisten();
        });
      }
    };
  }, []);

  // Polling has to continue while this looks idle, because "idle" is exactly
  // the state that is wrong when understanding was started somewhere else —
  // the Start interview button, a global hotkey, the ticker. Stopping the poll
  // when `running` is false meant this panel could only ever learn that a run
  // ended, never that one began, and the button sat on "Start" through a live
  // interview.
  const pollRef = useRef<number | null>(null);
  useEffect(() => {
    pollRef.current = window.setInterval(loadTelemetry, running ? 2000 : IDLE_POLL);
    return () => {
      if (pollRef.current !== null) window.clearInterval(pollRef.current);
      pollRef.current = null;
    };
  }, [running, loadTelemetry]);

  const { requirePlan, interceptNoPlan } = usePlanGuard();

  const run = useCallback(() => {
    setBusy(true);
    onError(null);
    const action = running ? api.stopConversation() : api.startConversation();
    action
      .then(loadTelemetry)
      .catch((raw: unknown) => {
        // The backend gates independently. If it refused for want of a plan,
        // that is a dialog and a retry, not an error message.
        if (interceptNoPlan(raw, run)) return;
        onError(describeError(raw));
      })
      .finally(() => setBusy(false));
  }, [running, loadTelemetry, onError, interceptNoPlan]);

  const toggle = useCallback(() => {
    // Stopping never needs a plan, and must not: somebody whose plan lapses
    // mid-session still has to be able to stop.
    if (running) {
      run();
      return;
    }
    requirePlan(run);
  }, [running, run, requirePlan]);

  return (
    <div className="audio">
      <div className="audio__bar">
        <button
          type="button"
          className={`primary ${running ? 'primary--stop' : ''}`}
          onClick={toggle}
          disabled={busy}
        >
          {running ? 'Stop understanding' : 'Start understanding'}
        </button>
        <span className="note">
          {running
            ? `${telemetry?.evaluations ?? 0} readings · ${telemetry?.cancelled ?? 0} superseded · ${telemetry?.lastLatencyMs ?? 0} ms`
            : 'A model reads the transcript continuously and decides what answering would take. Start interview above brings this up with the rest of the loop.'}
        </span>
      </div>

      {failure ? <p className="source__problem">{failure}</p> : null}

      {reading ? <Reading reading={reading} /> : <Waiting running={running} />}
    </div>
  );
}

function Waiting({ running }: { running: boolean }): JSX.Element {
  return (
    <p className="note">
      {running
        ? 'Listening. Nothing has been said yet for the model to read.'
        : 'No reading yet — which is not the same as the model saying there is no question.'}
    </p>
  );
}

function Reading({ reading }: { reading: VersionedState }): JSX.Element {
  const question = reading.active_question?.trim();

  return (
    <div className="reading">
      <div className="reading__head">
        <span className={`speech ${reading.question_status === 'complete' ? 'speech--on' : ''}`}>
          {questionStatusLabel(reading.question_status)}
        </span>
        <span className="tag">{intentLabel(reading.intent)}</span>
        <span className="tag">{reading.complexity}</span>
        <span className="muted mono reading__version">v{reading.version}</span>
      </div>

      <p className={`reading__question ${question ? '' : 'muted'}`}>
        {question ?? 'The model does not see a question right now.'}
      </p>

      {reading.topics.length > 0 ? (
        <div className="reading__topics">
          {reading.topics.map((topic) => (
            <span key={topic} className="topic">
              {topic}
            </span>
          ))}
        </div>
      ) : null}

      <ul className="flags">
        {CONTEXT_NEEDS.map(({ key, label }) => (
          <li key={key}>
            <span className={`dot ${reading[key] ? 'dot--ok' : 'dot--off'}`} aria-hidden="true" />
            {label}
          </li>
        ))}
      </ul>

      <p className="note mono">
        {reading.model} · {reading.provider} · {reading.latencyMs} ms
        {reading.usedFallback ? ' · fallback' : ''}
      </p>
    </div>
  );
}
