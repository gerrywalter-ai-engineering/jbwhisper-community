/**
 * GPT-Live 1.2 voice settings: voice pickers with OpenAI's whole voice table
 * grouped by language, reply timing (`speech_eagerness`) for the answering
 * side, and the transport.
 */

import { useEffect, useState, type JSX } from 'react';

import { Hint } from './Hint';
import { t, tMaybe, type StringKey } from '../lib/i18n';
import { api } from '../lib/ipc';
import {
  LIVE_TRANSPORTS,
  LIVE_VOICE_TABLE,
  SPEECH_EAGERNESS,
  groupVoicesByLanguage,
  voiceLabel,
  type LiveConfig,
  type LiveVoiceInfo,
  type SpeechEagerness,
} from '../lib/types';

/** The 1.2 defaults, for configs written before the keys existed. The
 * interviewer and drill values belong to Training (JBWhisper Pro); they are
 * kept so a configuration file reads the same in both editions. */
export const EAGERNESS_DEFAULTS = {
  interviewer_eagerness: 'low',
  answerer_eagerness: 'high',
  drill_eagerness: 'high',
} as const satisfies Record<string, SpeechEagerness>;

type EagernessKey = keyof typeof EAGERNESS_DEFAULTS;

/** Community Edition: only the Practice answerer runs on GPT-Live. */
const EAGERNESS_ROWS: readonly { key: EagernessKey; label: StringKey }[] = [
  { key: 'answerer_eagerness', label: 'eagerness.answerer' },
];

/** The backend's voice list, or the built-in copy of the same table. */
export function useLiveVoices(): readonly LiveVoiceInfo[] {
  const [voices, setVoices] = useState<readonly LiveVoiceInfo[]>(LIVE_VOICE_TABLE);
  useEffect(() => {
    let cancelled = false;
    void api
      .liveVoices()
      .then((list) => {
        if (!cancelled && Array.isArray(list) && list.length > 0) setVoices(list);
      })
      .catch(() => {
        // An older backend: the built-in table.
      });
    return () => {
      cancelled = true;
    };
  }, []);
  return voices;
}

export function VoiceSelect({
  value,
  voices,
  disabled,
  onChange,
}: {
  value: string;
  voices: readonly LiveVoiceInfo[];
  disabled: boolean;
  onChange: (voice: string) => void;
}): JSX.Element {
  const known = voices.some((voice) => voice.id === value);
  return (
    <select value={value} disabled={disabled} onChange={(event) => onChange(event.target.value)}>
      {!known && value !== '' ? (
        <option value={value}>{value}</option>
      ) : null}
      {groupVoicesByLanguage(voices).map((group) => (
        <optgroup key={group.language} label={tMaybe(`lang.${group.language}`, group.language)}>
          {group.voices.map((voice) => (
            <option key={voice.id} value={voice.id}>
              {voiceLabel(voice)}
            </option>
          ))}
        </optgroup>
      ))}
    </select>
  );
}

export function LiveTimingSettings({
  live,
  onSave,
}: {
  live: LiveConfig;
  onSave: (patch: Partial<LiveConfig>) => void;
}): JSX.Element {
  const transport = live.transport ?? 'webrtc';
  return (
    <div className="audio">
      <div className="asks">
        <span className="asks__label">
          {t('eagerness.label')} <Hint label={t('eagerness.label')}>{t('eagerness.hint')}</Hint>
        </span>
      </div>
      {EAGERNESS_ROWS.map((row) => (
        <label key={row.key} className="select">
          <span>{t(row.label)}</span>
          <select
            value={live[row.key] ?? EAGERNESS_DEFAULTS[row.key]}
            onChange={(event) => onSave({ [row.key]: event.target.value as SpeechEagerness })}
          >
            {SPEECH_EAGERNESS.map((level) => (
              <option key={level} value={level}>
                {t(`eagerness.${level}`)}
              </option>
            ))}
          </select>
        </label>
      ))}
      <label className="select">
        <span>
          {t('transport.label')} <Hint label={t('transport.label')}>{t('transport.hint')}</Hint>
        </span>
        <select value={transport} onChange={(event) => onSave({ transport: event.target.value as typeof transport })}>
          {LIVE_TRANSPORTS.map((option) => (
            <option key={option} value={option}>
              {t(`transport.${option}`)}
            </option>
          ))}
        </select>
      </label>
    </div>
  );
}
