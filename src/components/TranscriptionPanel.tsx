/**
 * Realtime transcription controls and diagnostics.
 *
 * The two latency numbers here are the ones worth watching: silence broken to
 * words on screen, and last partial to the committed text. The target for the
 * first is roughly 200–500 ms when the network allows.
 */

import { useCallback, useEffect, useRef, useState, type JSX } from 'react';
import { listen } from '@tauri-apps/api/event';

import {
  CONVERSATION_CLEARED_EVENT,
  RUN_RESTORED_EVENT,
  STT_ATTRIBUTION_EVENT,
  STT_CLEARED_EVENT,
  STT_FINAL_EVENT,
  STT_PARTIAL_EVENT,
  api,
  describeError,
} from '../lib/ipc';
import {
  audioSourceLabel,
  transcriptAttributionDisplay,
  transcriptAttributionLabel,
  sessionStateLabel,
  type AudioSource,
  type SessionState,
  type SttTelemetry,
  type TranscriptPartial,
  type TranscriptSegment,
  type TranscriptionTelemetry,
} from '../lib/types';

/** Newest segments shown in the panel. */
const TRANSCRIPT_WINDOW = 12;

/// How often to check while nothing is running. Slower than the live cadence,
/// because this is only watching for a start that happened elsewhere, but not
/// so slow that the button lies about the state for long.
const IDLE_POLL = 1500;

interface TranscriptionPanelProps {
  onError: (message: string | null) => void;
}

export function TranscriptionPanel({ onError }: TranscriptionPanelProps): JSX.Element {
  const [telemetry, setTelemetry] = useState<TranscriptionTelemetry | null>(null);
  const [segments, setSegments] = useState<TranscriptSegment[]>([]);
  // The line still being spoken, per source. Without this the transcript looks
  // frozen through a long answer: nothing is committed until the speaker
  // pauses, so there is real text arriving and nowhere showing it.
  const [live, setLive] = useState<Partial<Record<AudioSource, TranscriptPartial>>>({});
  const [busy, setBusy] = useState(false);

  const running = telemetry?.running ?? false;

  // Sources with something still being said, oldest source order.
  const speaking = (Object.entries(live) as [AudioSource, TranscriptPartial][]).filter(
    ([, partial]) => partial.text.trim().length > 0,
  );

  const loadTelemetry = useCallback(() => {
    void api.transcriptionTelemetry().then(setTelemetry).catch(() => {
      // Diagnostics are a nicety; a failed poll should not raise an alarm.
    });
  }, []);

  useEffect(() => {
    loadTelemetry();
    void api
      .recentTranscript(TRANSCRIPT_WINDOW)
      .then(setSegments)
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [loadTelemetry, onError]);

  useEffect(() => {
    const subscriptions = [
      listen<TranscriptSegment>(STT_FINAL_EVENT, (event) => {
        setSegments((previous) => [...previous, event.payload].slice(-TRANSCRIPT_WINDOW));
        // Committed, so the live line for that source has been superseded.
        setLive((previous) => {
          const next = { ...previous };
          delete next[event.payload.source];
          return next;
        });
      }),
      listen<TranscriptSegment>(STT_ATTRIBUTION_EVENT, (event) => {
        setSegments((previous) =>
          previous.map((segment) => (segment.id === event.payload.id ? event.payload : segment)),
        );
      }),
      listen<TranscriptPartial>(STT_PARTIAL_EVENT, (event) => {
        setLive((previous) => ({ ...previous, [event.payload.source]: event.payload }));
      }),
      // A discarded interview leaves nothing to show. Both halves go: the
      // committed lines and whatever was mid-sentence when it was thrown away.
      listen(STT_CLEARED_EVENT, () => {
        setSegments([]);
        setLive({});
      }),
      // Cleared from the header. Display only: the store still holds every
      // segment, and a refresh would bring them all back.
      listen(CONVERSATION_CLEARED_EVENT, () => {
        setSegments([]);
        setLive({});
      }),
      // Undo of a Clear put the transcript back in the store: read it again.
      listen(RUN_RESTORED_EVENT, () => {
        void api
          .recentTranscript(TRANSCRIPT_WINDOW)
          .then(setSegments)
          .catch(() => {
            // The next committed line refreshes it anyway.
          });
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

  // Kept running while this looks idle. Capture starts from the Start
  // interview button and from a global hotkey as well as from here, and a poll
  // that only ran while `running` was already true could never observe the
  // transition into running — the button stayed on "Start transcription" with
  // a live microphone behind it.
  const pollRef = useRef<number | null>(null);
  useEffect(() => {
    pollRef.current = window.setInterval(loadTelemetry, running ? 1000 : IDLE_POLL);
    return () => {
      if (pollRef.current !== null) window.clearInterval(pollRef.current);
      pollRef.current = null;
    };
  }, [running, loadTelemetry]);

  const toggle = useCallback(() => {
    setBusy(true);
    onError(null);
    const action = running ? api.stopTranscription() : api.startTranscription();
    action
      .then(loadTelemetry)
      .catch((raw: unknown) => onError(describeError(raw)))
      .finally(() => setBusy(false));
  }, [running, loadTelemetry, onError]);

  return (
    <div className="audio">
      <div className="audio__bar">
        <button
          type="button"
          className={`primary ${running ? 'primary--stop' : ''}`}
          onClick={toggle}
          disabled={busy}
        >
          {running ? 'Stop transcription' : 'Start transcription'}
        </button>
        <span className="note">
          {running
            ? `${telemetry?.segments ?? 0} committed segment${telemetry?.segments === 1 ? '' : 's'}`
            : 'Diagnostics. Start interview above runs this as part of the loop.'}
        </span>
      </div>

      <div className="audio__sources">
        {(telemetry?.sources ?? []).map((source) => (
          <SessionCard key={source.source} telemetry={source} />
        ))}
        {telemetry && telemetry.sources.length === 0 ? (
          <p className="note">No session yet. Start transcription to open one per enabled source.</p>
        ) : null}
      </div>

      <div className="transcript">
        <h3>Transcript</h3>
        {segments.length === 0 && speaking.length === 0 ? (
          <p className="note">
            Nothing committed yet. Every line here comes from real inference on real audio.
          </p>
        ) : (
          <ol>
            {segments.map((segment) => (
              <li key={segment.id}>
                <AttributionChips segment={segment} />
                <span>{segment.text}</span>
              </li>
            ))}
            {speaking.map(([source, partial]) => (
              <li key={`live-${source}`} className="transcript__live">
                <AttributionChips segment={partial} />
                <span>
                  {partial.text}
                  <span className="transcript__cursor" aria-hidden="true" />
                </span>
              </li>
            ))}
          </ol>
        )}
      </div>
    </div>
  );
}

function AttributionChips({
  segment,
}: {
  segment: Pick<
    TranscriptSegment,
    'source' | 'speaker' | 'attributionPending' | 'overlapGroup'
  >;
}): JSX.Element {
  const display = transcriptAttributionDisplay(segment);
  return (
    <span className="transcript__meta" aria-label={transcriptAttributionLabel(segment)}>
      <span className={`transcript__source transcript__source--${segment.source}`}>
        {display.identity}
      </span>
      <span className="transcript__chip">{display.source}</span>
      {display.role ? <span className="transcript__chip">{display.role}</span> : null}
      {display.confidence ? <span className="transcript__chip mono">{display.confidence}</span> : null}
      <span className={`transcript__chip transcript__chip--${display.tone}`}>{display.status}</span>
    </span>
  );
}

function SessionCard({ telemetry }: { telemetry: SttTelemetry }): JSX.Element {
  return (
    <div className="source">
      <div className="source__head">
        <strong>{audioSourceLabel(telemetry.source)}</strong>
        <span className={`speech ${toneClass(telemetry.state)}`}>
          {sessionStateLabel(telemetry.state)}
        </span>
      </div>

      <p className="note source__hint mono">
        {telemetry.model ?? '—'}
        {telemetry.provider ? ` · ${telemetry.provider}` : ''}
      </p>

      <dl className="source__stats">
        <dt>Speech → text</dt>
        <dd className="mono">{telemetry.speechToPartialMs || '—'} ms</dd>
        <dt>Partial → final</dt>
        <dd className="mono">{telemetry.partialToFinalMs || '—'} ms</dd>
        <dt>Connect</dt>
        <dd className="mono">
          {telemetry.connectMs} ms
          {telemetry.reconnects > 0 ? ` · ${telemetry.reconnects} reconnect` : ''}
        </dd>
        <dt>Uploaded</dt>
        <dd className="mono">
          {telemetry.chunksSent} chunks · {formatBytes(telemetry.bytesSent)}
        </dd>
        <dt>Transcripts</dt>
        <dd className="mono">
          {telemetry.partials} partial · {telemetry.finals} final
        </dd>
        <dt>Shed</dt>
        <dd className={`mono ${telemetry.audioShed > 0 ? 'bad' : ''}`}>{telemetry.audioShed}</dd>
      </dl>

      {telemetry.message ? <p className="source__problem">{telemetry.message}</p> : null}
    </div>
  );
}

function toneClass(state: SessionState): string {
  if (state === 'ready') return 'speech--on';
  if (state === 'failed') return 'speech--bad';
  return '';
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(0)} KB`;
  return `${(bytes / 1024 / 1024).toFixed(1)} MB`;
}
