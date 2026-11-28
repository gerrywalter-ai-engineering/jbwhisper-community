/**
 * Audio engine controls.
 *
 * Three capture sources, each with its own device. The one that surprises
 * people is "system audio": the interviewer's voice is not arriving at a
 * microphone, it is being *played* by Teams or Meet, so it is captured from an
 * output endpoint in loopback.
 *
 * Capturing a source and answering it are different things, which is why the
 * question source is chosen here too. Only one source is read as the
 * interviewer; the rest are context. Somebody who spoke a question into their
 * own microphone and watched nothing happen had no way to find that out — the
 * transcript showed their words, every lamp was green, and the reason was a
 * comparison in the conversation engine.
 */

import { useCallback, useEffect, useRef, useState, type JSX } from 'react';
import { listen } from '@tauri-apps/api/event';

import {
  AUDIO_DEVICES_EVENT,
  AUDIO_LEVEL_EVENT,
  AUDIO_STATUS_EVENT,
  api,
  describeError,
} from '../lib/ipc';
import {
  AUDIO_SOURCES,
  audioSourceDirection,
  audioSourceHint,
  audioSourceLabel,
  type AppConfig,
  type AudioLevelEvent,
  type AudioSource,
  type AudioStatusEvent,
  type AudioTelemetry,
  type DeviceCatalogue,
  type SourceTelemetry,
} from '../lib/types';

/** Meter range. Below this the room is effectively silent. */
const FLOOR_DBFS = -60;

interface AudioPanelProps {
  config: AppConfig | null;
  onConfigChanged: () => void;
  onError: (message: string | null) => void;
}

export function AudioPanel({ config, onConfigChanged, onError }: AudioPanelProps): JSX.Element {
  const [devices, setDevices] = useState<DeviceCatalogue | null>(null);
  const [telemetry, setTelemetry] = useState<AudioTelemetry | null>(null);
  const [levels, setLevels] = useState<Partial<Record<AudioSource, AudioLevelEvent>>>({});
  const [status, setStatus] = useState<Partial<Record<AudioSource, AudioStatusEvent>>>({});
  const [busy, setBusy] = useState(false);

  const running = telemetry?.running ?? false;

  const loadDevices = useCallback(() => {
    void api
      .listAudioDevices()
      .then(setDevices)
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [onError]);

  const loadTelemetry = useCallback(() => {
    void api.audioTelemetry().then(setTelemetry).catch(() => {
      // Telemetry is a nicety; a failed poll should not raise an alarm.
    });
  }, []);

  useEffect(() => {
    loadDevices();
    loadTelemetry();
  }, [loadDevices, loadTelemetry]);

  // Levels arrive as events; everything else is polled.
  useEffect(() => {
    const subscriptions = [
      listen<AudioLevelEvent>(AUDIO_LEVEL_EVENT, (event) => {
        setLevels((previous) => ({ ...previous, [event.payload.source]: event.payload }));
      }),
      listen<DeviceCatalogue>(AUDIO_DEVICES_EVENT, (event) => {
        setDevices(event.payload);
      }),
      listen<AudioStatusEvent>(AUDIO_STATUS_EVENT, (event) => {
        setStatus((previous) => ({ ...previous, [event.payload.source]: event.payload }));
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

  const pollRef = useRef<number | null>(null);
  useEffect(() => {
    if (!running) {
      if (pollRef.current !== null) window.clearInterval(pollRef.current);
      pollRef.current = null;
      return;
    }
    pollRef.current = window.setInterval(loadTelemetry, 1000);
    return () => {
      if (pollRef.current !== null) window.clearInterval(pollRef.current);
      pollRef.current = null;
    };
  }, [running, loadTelemetry]);

  const toggleEngine = useCallback(() => {
    setBusy(true);
    onError(null);
    const action = running ? api.stopAudio() : api.startAudio();
    action
      .then(loadTelemetry)
      .catch((raw: unknown) => onError(describeError(raw)))
      .finally(() => setBusy(false));
  }, [running, loadTelemetry, onError]);

  const changeDevice = useCallback(
    (source: AudioSource, device: string | null) => {
      onError(null);
      api
        .setAudioDevice(source, device)
        .then(onConfigChanged)
        .catch((raw: unknown) => onError(describeError(raw)));
    },
    [onConfigChanged, onError],
  );

  const toggleSource = useCallback(
    (source: AudioSource, enabled: boolean) => {
      onError(null);
      api
        .setAudioSourceEnabled(source, enabled)
        .then(onConfigChanged)
        .catch((raw: unknown) => onError(describeError(raw)));
    },
    [onConfigChanged, onError],
  );

  const chooseQuestionSource = useCallback(
    (source: AudioSource) => {
      onError(null);
      api
        .setQuestionSource(source)
        .then(onConfigChanged)
        .catch((raw: unknown) => onError(describeError(raw)));
    },
    [onConfigChanged, onError],
  );

  const questionsFrom = config?.audio.questions_from ?? 'system';

  return (
    <div className="audio">
      <div className="audio__bar">
        <button
          type="button"
          className={`primary ${running ? 'primary--stop' : ''}`}
          onClick={toggleEngine}
          disabled={busy}
        >
          {running ? 'Stop capture' : 'Start capture'}
        </button>
        <span className="note">
          {running
            ? `${telemetry?.sampleRate ?? 0} Hz · ${telemetry?.frameMs ?? 0} ms frames · up ${formatUptime(telemetry?.uptimeMs ?? 0)}`
            : 'Idle. Sources start when capture does, and recover on their own if a device is unplugged.'}
        </span>
      </div>

      {/* Which source is the interviewer. One choice, because only one source
          can be: everything else in the transcript is context for the answer. */}
      <div className="asks">
        <span className="asks__label">Questions come from</span>
        <div className="asks__choices" role="group" aria-label="Question source">
          {AUDIO_SOURCES.map((source) => {
            const captured = isEnabled(config, source);
            return (
              <button
                key={source}
                type="button"
                className={questionsFrom === source ? 'chip chip--on' : 'chip'}
                onClick={() => chooseQuestionSource(source)}
                disabled={!captured || questionsFrom === source}
                title={
                  captured
                    ? audioSourceHint(source)
                    : `${audioSourceLabel(source)} is switched off, so no question could arrive on it.`
                }
              >
                {audioSourceLabel(source)}
              </button>
            );
          })}
        </div>
        <span className="note asks__hint">
          {questionsFrom === 'system'
            ? 'The interview default: whatever the machine plays is the interviewer, and your microphone is your answer. Practice mode keeps system audio as the interviewer too; there you choose whether you or Agent 02 answers.'
            : `${audioSourceLabel(questionsFrom)} is read as the interviewer, so you ask and it answers you.`}
        </span>
      </div>

      <div className="audio__sources">
        {AUDIO_SOURCES.map((source) => (
          <SourceRow
            key={source}
            source={source}
            enabled={isEnabled(config, source)}
            selected={selectedDevice(config, source)}
            devices={
              audioSourceDirection(source) === 'output'
                ? (devices?.outputs ?? [])
                : (devices?.inputs ?? [])
            }
            level={levels[source] ?? null}
            telemetry={telemetry?.sources.find((entry) => entry.source === source) ?? null}
            status={status[source] ?? null}
            onToggle={(enabled) => toggleSource(source, enabled)}
            onDevice={(device) => changeDevice(source, device)}
          />
        ))}
      </div>
    </div>
  );
}

interface SourceRowProps {
  source: AudioSource;
  enabled: boolean;
  selected: string | null;
  devices: { name: string; isDefault: boolean; sampleRate: number; channels: number }[];
  level: AudioLevelEvent | null;
  telemetry: SourceTelemetry | null;
  status: AudioStatusEvent | null;
  onToggle: (enabled: boolean) => void;
  onDevice: (device: string | null) => void;
}

function SourceRow({
  source,
  enabled,
  selected,
  devices,
  level,
  telemetry,
  status,
  onToggle,
  onDevice,
}: SourceRowProps): JSX.Element {
  const dbfs = level?.levelDbfs ?? FLOOR_DBFS;
  const speech = level?.speech ?? false;

  return (
    <div className={`source ${enabled ? '' : 'source--off'}`}>
      <div className="source__head">
        <button
          type="button"
          className={`toggle toggle--compact ${enabled ? 'toggle--on' : ''}`}
          onClick={() => onToggle(!enabled)}
        >
          {audioSourceLabel(source)}
        </button>
        <span className={`speech ${speech ? 'speech--on' : ''}`}>
          {speech ? 'speech' : 'silent'}
        </span>
      </div>

      <p className="note source__hint">{audioSourceHint(source)}</p>

      <Meter dbfs={dbfs} active={enabled} />

      <select
        value={selected ?? ''}
        disabled={!enabled}
        onChange={(event) => onDevice(event.target.value === '' ? null : event.target.value)}
      >
        <option value="">System default</option>
        {devices.map((device) => (
          <option key={device.name} value={device.name}>
            {device.name}
            {device.isDefault ? ' · default' : ''}
          </option>
        ))}
      </select>

      <dl className="source__stats">
        <dt>Format</dt>
        <dd className="mono">
          {telemetry?.deviceSampleRate
            ? `${telemetry.deviceSampleRate} Hz · ${telemetry.deviceChannels ?? '?'} ch`
            : '—'}
        </dd>
        <dt>Queue</dt>
        <dd className="mono">
          {telemetry ? `${telemetry.queueDepth} (peak ${telemetry.peakQueueDepth})` : '—'}
        </dd>
        <dt>Dropped</dt>
        <dd className={`mono ${telemetry && telemetry.droppedSamples > 0 ? 'bad' : ''}`}>
          {telemetry?.droppedSamples ?? 0}
        </dd>
        <dt>Process</dt>
        <dd className="mono">
          {telemetry
            ? `${telemetry.meanProcessUs.toFixed(0)} µs (peak ${telemetry.peakProcessUs.toFixed(0)})`
            : '—'}
        </dd>
        <dt>VAD</dt>
        <dd className={telemetry && vadIsDegraded(telemetry) ? 'mono bad' : 'mono'}>
          {telemetry
            ? `${vadBackendLabel(telemetry.vadActiveBackend)}${
                vadIsDegraded(telemetry) ? ' fallback' : ''
              }`
            : '-'}
        </dd>
        <dt>Spans</dt>
        <dd className="mono">
          {telemetry
            ? `${telemetry.speechStarted}/${telemetry.speechStopped}${
                telemetry.speechTruncated > 0 ? ` (${telemetry.speechTruncated} cut)` : ''
              }`
            : '-'}
        </dd>
      </dl>

      {status && status.state !== 'running' && status.message ? (
        <p className="source__problem">{status.message}</p>
      ) : null}
    </div>
  );
}

function Meter({ dbfs, active }: { dbfs: number; active: boolean }): JSX.Element {
  const fraction = Math.min(1, Math.max(0, (dbfs - FLOOR_DBFS) / -FLOOR_DBFS));
  return (
    <div className="meter" role="meter" aria-valuenow={Math.round(dbfs)} aria-valuemin={FLOOR_DBFS} aria-valuemax={0}>
      <div
        className="meter__fill"
        style={{ width: `${(active ? fraction : 0) * 100}%` }}
      />
      <span className="meter__value mono">{active ? `${dbfs.toFixed(0)} dB` : 'off'}</span>
    </div>
  );
}

function isEnabled(config: AppConfig | null, source: AudioSource): boolean {
  if (!config) return false;
  switch (source) {
    case 'system':
      return config.audio.capture_system;
    case 'microphone':
      return config.audio.capture_microphone;
    case 'aux':
      return config.audio.capture_aux;
  }
}

function selectedDevice(config: AppConfig | null, source: AudioSource): string | null {
  if (!config) return null;
  switch (source) {
    case 'system':
      return config.audio.system_device ?? null;
    case 'microphone':
      return config.audio.microphone_device ?? null;
    case 'aux':
      return config.audio.aux_device ?? null;
  }
}

function formatUptime(ms: number): string {
  const seconds = Math.floor(ms / 1000);
  const minutes = Math.floor(seconds / 60);
  if (minutes === 0) return `${seconds}s`;
  return `${minutes}m ${String(seconds % 60).padStart(2, '0')}s`;
}

function vadIsDegraded(telemetry: SourceTelemetry): boolean {
  return telemetry.vadConfiguredBackend !== telemetry.vadActiveBackend;
}

function vadBackendLabel(backend: SourceTelemetry['vadActiveBackend']): string {
  switch (backend) {
    case 'energy':
      return 'Energy';
    case 'disabled':
      return 'Disabled';
  }
}
