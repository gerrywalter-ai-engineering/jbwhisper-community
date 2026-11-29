/**
 * The Live Avatar preferences.
 *
 * Exactly one provider draws the avatar, and only the chosen one is used:
 * the offline photo, Simli (with its face), or MuseTalk (your own face) on the
 * GPU host chosen here. The voice is always GPT-Live's own audio; a provider
 * only makes the face. The avatar window reconnects by itself when these
 * change. See docs/live-avatar.md.
 */

import { useCallback, useEffect, useState, type JSX } from 'react';
import { listen } from '@tauri-apps/api/event';
import { open } from '@tauri-apps/plugin-dialog';

import {
  AVATAR_ENHANCE_EVENT,
  AVATAR_ENHANCE_STATE_EVENT,
  AVATAR_OWN_VOICE_EVENT,
  AVATAR_PROVIDERS,
  AVATAR_VOICE_STATE_EVENT,
  AVATAR_SETTINGS_EVENT,
  DEFAULT_ENHANCE_PARTS,
  ENHANCE_PART_INFO,
  MUSETALK_HOSTS,
  type AvatarSettings,
  type AvatarStatus,
  type CameraStatus,
  type EnhanceParts,
  type EnhanceState,
  type VoiceState,
  avatarApi,
  describeEnhance,
  enhanceLevel,
} from '../lib/avatar';
import { KaggleTokenField } from './KaggleTokenField';
import { AvatarVideoSetup } from './AvatarVideoSetup';
import { COMMUNITY } from '../lib/edition';

/** Community Edition: the tag on a JBWhisper Pro feature. */
function ProTag(): JSX.Element {
  return <span className="dialog-tag">Pro</span>;
}

export interface AvatarPreferencesProps {
  onError: (message: string | null) => void;
}

function message(error: unknown): string {
  return String((error as { message?: string }).message ?? error);
}

/** The enhancement's own fields of a settings object. */
function pick(settings: AvatarSettings): Pick<AvatarSettings, 'enhance' | 'enhance_parts'> {
  return { enhance: settings.enhance, enhance_parts: settings.enhance_parts };
}

export function AvatarPreferences({ onError }: AvatarPreferencesProps): JSX.Element {
  const [status, setStatus] = useState<AvatarStatus | null>(null);
  const [draft, setDraft] = useState<AvatarSettings | null>(null);
  const [simliKey, setSimliKey] = useState('');
  const [busy, setBusy] = useState(false);
  const [saved, setSaved] = useState(false);
  const [camera, setCamera] = useState<CameraStatus | null>(null);
  const [cameraBusy, setCameraBusy] = useState(false);
  // Experimental lip-sync enhancement: switched live (no Save needed), and
  // what the avatar window's worker reports it applies.
  const [enhanceBusy, setEnhanceBusy] = useState(false);
  const [enhanceState, setEnhanceState] = useState<EnhanceState | null>(null);
  // Experimental own voice: switched live; the worker's voice as reported.
  const [voiceBusy, setVoiceBusy] = useState(false);
  const [voiceState, setVoiceState] = useState<VoiceState | null>(null);
  const [voiceSamples, setVoiceSamples] = useState<string[] | null>(null);

  const load = useCallback(() => {
    void avatarApi
      .status()
      .then((loaded) => {
        setStatus(loaded);
        setDraft(loaded.settings);
      })
      .catch((error: unknown) => onError(message(error)));
  }, [onError]);

  useEffect(() => {
    load();
    // The Kaggle worker's address arrives while this is open.
    const subscription = listen<AvatarStatus>(AVATAR_SETTINGS_EVENT, (event) => {
      setStatus(event.payload);
    });
    // Switched in the avatar window too: both show the same setting.
    const enhanceSubscription = listen<AvatarStatus>(AVATAR_ENHANCE_EVENT, (event) => {
      const { enhance, enhance_parts } = event.payload.settings;
      setStatus((current) => (current ? { ...current, settings: { ...current.settings, enhance, enhance_parts } } : current));
      setDraft((current) => (current ? { ...current, enhance, enhance_parts } : current));
    });
    const stateSubscription = listen<EnhanceState | null>(AVATAR_ENHANCE_STATE_EVENT, (event) =>
      setEnhanceState(event.payload),
    );
    const voiceSubscription = listen<AvatarStatus>(AVATAR_OWN_VOICE_EVENT, (event) => {
      const { own_voice } = event.payload.settings;
      setDraft((current) => (current ? { ...current, own_voice } : current));
    });
    const voiceStateSubscription = listen<VoiceState | null>(AVATAR_VOICE_STATE_EVENT, (event) =>
      setVoiceState(event.payload),
    );
    void avatarApi
      .voiceSamples()
      .then((samples) => setVoiceSamples(samples.map((sample) => sample.lang.toUpperCase())))
      .catch(() => setVoiceSamples([]));
    void avatarApi.cameraStatus().then(setCamera).catch(() => undefined);
    const poll = window.setInterval(() => {
      void avatarApi.cameraStatus().then(setCamera).catch(() => undefined);
      void avatarApi
        .status()
        .then((loaded) => setStatus((current) => (current ? { ...current, musetalkUrl: loaded.musetalkUrl } : loaded)))
        .catch(() => undefined);
    }, 5000);
    return () => {
      window.clearInterval(poll);
      void subscription.then((unlisten) => unlisten());
      void enhanceSubscription.then((unlisten) => unlisten());
      void stateSubscription.then((unlisten) => unlisten());
      void voiceSubscription.then((unlisten) => unlisten());
      void voiceStateSubscription.then((unlisten) => unlisten());
    };
  }, [load]);

  const change = (patch: Partial<AvatarSettings>) => {
    setSaved(false);
    setDraft((current) => (current ? { ...current, ...patch } : current));
  };

  const save = useCallback(async () => {
    if (!draft) return;
    setBusy(true);
    onError(null);
    try {
      if (simliKey.trim()) {
        await avatarApi.setSimliKey(simliKey);
        setSimliKey('');
      }
      const next = await avatarApi.setSettings(draft);
      setStatus(next);
      setDraft(next.settings);
      setSaved(true);
    } catch (error) {
      onError(message(error));
    } finally {
      setBusy(false);
    }
  }, [draft, simliKey, onError]);

  const pickPhoto = useCallback(async () => {
    const picked = await open({
      multiple: false,
      filters: [{ name: 'Portrait', extensions: ['jpg', 'jpeg', 'png', 'webp'] }],
    });
    if (typeof picked === 'string') change({ photo_path: picked });
  }, []);

  const switchEnhance = (enhance: boolean, parts: EnhanceParts) => {
    setEnhanceBusy(true);
    onError(null);
    void avatarApi
      .setEnhance(enhance, parts)
      .then((next) => {
        setStatus((current) => (current ? { ...current, settings: { ...current.settings, ...pick(next.settings) } } : next));
        setDraft((current) => (current ? { ...current, ...pick(next.settings) } : current));
      })
      .catch((error: unknown) => onError(message(error)))
      .finally(() => setEnhanceBusy(false));
  };

  const switchOwnVoice = (enabled: boolean) => {
    setVoiceBusy(true);
    onError(null);
    void avatarApi
      .setOwnVoice(enabled)
      .then(() => setDraft((current) => (current ? { ...current, own_voice: enabled } : current)))
      .catch((error: unknown) => onError(message(error)))
      .finally(() => setVoiceBusy(false));
  };

  if (!draft || !status) return <p className="note">Loading the avatar preferences…</p>;

  const enhanceOn = Boolean(draft.enhance);
  const enhanceParts = draft.enhance_parts ?? DEFAULT_ENHANCE_PARTS;
  const enhanceNow = enhanceLevel(enhanceOn, enhanceState);

  const host = MUSETALK_HOSTS.find((option) => option.id === draft.musetalk_host);

  return (
    <div className="avatar-preferences">
      <p className="note">
        Used when Practice runs &ldquo;Agent 02 answers with live avatar&rdquo;. Agent 02&rsquo;s voice is
        GPT-Live&rsquo;s own; your avatar only makes the face, lip-synced by MuseTalk on your own free Kaggle GPU.
      </p>

      {COMMUNITY ? <AvatarVideoSetup onError={onError} /> : <KaggleTokenField onError={onError} />}

      <fieldset>
        <legend>Provider</legend>
        {AVATAR_PROVIDERS.map((option) => (
          <label key={option.id} className="choice">
            <input
              type="radio"
              name="avatar-provider"
              checked={draft.provider === option.id}
              onChange={() => change({ provider: option.id })}
            />
            <span>
              <strong>{option.label}</strong>
              <small>{option.hint}</small>
            </span>
          </label>
        ))}
      </fieldset>

      {draft.provider === 'photo' && (
        <fieldset>
          <legend>Photo</legend>
          <div className="avatar-field">
            <button type="button" className="secondary" onClick={() => void pickPhoto()}>
              Choose portrait…
            </button>
            <small>{draft.photo_path ?? 'No portrait: a drawn face is used.'}</small>
          </div>
        </fieldset>
      )}

      {draft.provider === 'simli' && (
        <fieldset>
          <legend>Simli</legend>
          <label className="avatar-field">
            <span>API key {status.simliKeyStored ? '(stored)' : '(not stored)'}</span>
            <input
              type="password"
              value={simliKey}
              placeholder={status.simliKeyStored ? 'Leave empty to keep the stored key' : 'From app.simli.com'}
              onChange={(event) => {
                setSaved(false);
                setSimliKey(event.target.value);
              }}
            />
          </label>
          <label className="avatar-field">
            <span>Face ID (from app.simli.com; checked with Simli when saved)</span>
            <input
              value={draft.simli_face_id}
              onChange={(event) => change({ simli_face_id: event.target.value })}
            />
          </label>
        </fieldset>
      )}

      {draft.provider === 'musetalk' && (
        <fieldset>
          <legend>MuseTalk</legend>
          <span className="avatar-field">
            <span>Where MuseTalk runs</span>
          </span>
          {MUSETALK_HOSTS.map((option) => (
            <label key={option.id} className="choice">
              <input
                type="radio"
                name="musetalk-host"
                checked={draft.musetalk_host === option.id}
                onChange={() => change({ musetalk_host: option.id })}
              />
              <span>
                <strong>{option.label}</strong>
                <small>{option.hint}</small>
              </span>
            </label>
          ))}

          {!COMMUNITY && (
          <label className="avatar-field">
            <span>Your avatar (the prepared face, from your video)</span>
            <input
              value={draft.musetalk_avatar_id}
              onChange={(event) => change({ musetalk_avatar_id: event.target.value })}
            />
          </label>
          )}

          {draft.musetalk_host === 'kaggle' && (
            <>
              {!COMMUNITY && (
              <label className="avatar-field">
                <span>Kaggle notebook (user/name)</span>
                <input
                  value={draft.kaggle_kernel}
                  placeholder="yourname/jbw-live-avatar"
                  onChange={(event) => change({ kaggle_kernel: event.target.value })}
                />
              </label>
              )}
              <p className="note">
                Worker address:{' '}
                {status.musetalkUrl ? (
                  <code>{status.musetalkUrl}</code>
                ) : (
                  'not running yet.'
                )}{' '}
                JBWhisper starts the worker on your Kaggle account by itself when it opens with this
                setting (about 4 minutes), and the Live Avatar window shows red, orange or green until your
                face is connected. Closing JBWhisper ends the worker at once, even while it is still queued.
              </p>
            </>
          )}

          {(draft.musetalk_host === 'colab' || draft.musetalk_host === 'custom') && (
            <label className="avatar-field">
              <span>Worker address</span>
              <input
                value={draft.worker_url}
                placeholder="wss://….trycloudflare.com"
                onChange={(event) => change({ worker_url: event.target.value })}
              />
            </label>
          )}

          {draft.musetalk_host === 'local' && (
            <p className="note">
              Worker address: <code>ws://127.0.0.1:8765</code> ({host?.hint})
            </p>
          )}

          <label className="avatar-field">
            <span>Longest wait for the video before the voice plays anyway (ms)</span>
            <input
              type="number"
              min={0}
              max={5000}
              value={draft.worker_delay_ms}
              onChange={(event) => change({ worker_delay_ms: Number(event.target.value) || 0 })}
            />
          </label>
        </fieldset>
      )}

      {draft.provider === 'musetalk' && (
        <fieldset className={`avatar-enhance-settings${COMMUNITY ? ' fieldset--locked' : ''}`} disabled={COMMUNITY}>
          <legend>
            Lip-sync enhancement {COMMUNITY ? <ProTag /> : <span className="dialog-tag">Experimental</span>}
          </legend>
          <label className="choice">
            <input
              type="checkbox"
              checked={enhanceOn && !COMMUNITY}
              disabled={enhanceBusy || COMMUNITY}
              onChange={(event) => switchEnhance(event.target.checked, enhanceParts)}
            />
            <span>
              <strong>Enhance the mouth: a sharper, more natural face</strong>
              <small>
                Applies live, also during an interview, from the next moment of video. The voice is never
                touched and nothing reconnects. Off, the avatar runs exactly as before. Also switchable in the
                avatar window (&ldquo;Enhance&rdquo;).
              </small>
            </span>
          </label>
          <details className="avatar-enhance-parts">
            <summary>Parts (advanced)</summary>
            {ENHANCE_PART_INFO.map((part) => (
              <label key={part.id} className="choice">
                <input
                  type="checkbox"
                  checked={enhanceParts[part.id]}
                  disabled={enhanceBusy}
                  onChange={(event) => switchEnhance(enhanceOn, { ...enhanceParts, [part.id]: event.target.checked })}
                />
                <span>
                  <strong>{part.label}</strong>
                  <small>{part.hint}</small>
                </span>
              </label>
            ))}
          </details>
          <p className="note">
            {!enhanceOn
              ? 'Off.'
              : !enhanceState
                ? 'On - applied as soon as the avatar window is connected to the worker.'
                : `Now: ${describeEnhance(enhanceState)}${enhanceNow === 'limited' && enhanceState.reason ? ` (${enhanceState.reason})` : ''}.`}
          </p>
        </fieldset>
      )}

      {draft.provider === 'musetalk' && (
        <fieldset className={`avatar-own-voice${COMMUNITY ? ' fieldset--locked' : ''}`} disabled={COMMUNITY}>
          <legend>
            Own voice {COMMUNITY ? <ProTag /> : <span className="dialog-tag">Experimental</span>}
          </legend>
          <label className="choice">
            <input
              type="checkbox"
              checked={Boolean(draft.own_voice) && !COMMUNITY}
              disabled={voiceBusy || COMMUNITY}
              onChange={(event) => switchOwnVoice(event.target.checked)}
            />
            <span>
              <strong>Use my own voice for Agent 02&rsquo;s answers</strong>
              <small>
                In Training, Agent 02&rsquo;s answers are spoken in your voice - the answer text, voiced only from
                your own recordings - and MuseTalk lip-syncs it. GPT-Live&rsquo;s Agent 02 stays quiet; Agent 01 asks
                as before. German answers use your German sample, English ones your English sample (on Auto: the
                language of the question). Counts from the next answer. Off: everything as before.
              </small>
            </span>
          </label>
          <p className="note">
            Voice samples:{' '}
            {voiceSamples === null
              ? 'checking…'
              : voiceSamples.length
                ? voiceSamples.join(', ')
                : 'none yet (avatar/voices/de.flac and en.flac with their transcripts)'}
            {draft.own_voice
              ? ` · Worker: ${
                  voiceState
                    ? voiceState.state === 'ready'
                      ? 'your voice is ready'
                      : `${voiceState.state} - ${voiceState.detail}`
                    : 'connecting…'
                }`
              : ''}
          </p>
        </fieldset>
      )}

      {draft.provider === 'musetalk' && (
        <fieldset>
          <legend>Audio-file test</legend>
          <label className="avatar-field">
            <span>Test questions (one per line, spoken as the interviewer; German ones in a German voice)</span>
            <textarea
              rows={4}
              value={(draft.test_questions ?? []).join('\n')}
              onChange={(event) => change({ test_questions: event.target.value.split('\n') })}
            />
          </label>
          <label className="avatar-field">
            <span>Pause after each question (seconds)</span>
            <input
              type="number"
              min={5}
              max={120}
              value={draft.test_pause_secs ?? 30}
              onChange={(event) => change({ test_pause_secs: Number(event.target.value) || 30 })}
            />
          </label>
          <p className="note">
            Start an interview in Practice with &ldquo;Agent 02 answers with live avatar&rdquo; and tick &ldquo;Test with
            recorded questions&rdquo;.
          </p>
        </fieldset>
      )}

      <fieldset className={COMMUNITY ? 'fieldset--locked' : undefined} disabled={COMMUNITY}>
        <legend>System camera {COMMUNITY && <ProTag />}</legend>
        <label className="choice">
          <input
            type="checkbox"
            checked={draft.camera && !COMMUNITY}
            disabled={cameraBusy || COMMUNITY}
            onChange={(event) => {
              const enabled = event.target.checked;
              setCameraBusy(true);
              onError(null);
              void avatarApi
                .setCamera(enabled)
                .then((next) => {
                  setCamera(next);
                  setDraft((current) => (current ? { ...current, camera: enabled } : current));
                })
                .catch((error: unknown) => onError(message(error)))
                .finally(() => setCameraBusy(false));
            }}
          />
          <span>
            <strong>Also as a camera for Teams, Zoom, Meet, &hellip;</strong>
            <small>
              Apps list it as &ldquo;JBWhisper Avatar (Windows Virtual Camera)&rdquo; while JBWhisper runs. The
              first time, Windows asks once for administrator approval to install it. Windows 11.
            </small>
          </span>
        </label>
        {camera && (
          <p className="note">
            {camera.running
              ? camera.inUse
                ? `Camera on and in use by an app - ${camera.frames} frames sent.`
                : 'Camera on - pick "JBWhisper Avatar" in the app; it shows the avatar while the avatar window runs.'
              : camera.registered
                ? 'Camera installed, currently off.'
                : 'Camera not installed yet.'}
            {camera.error ? ` ${camera.error}` : ''}
          </p>
        )}
      </fieldset>

      <div className="avatar-actions">
        <button type="button" className="primary" disabled={busy} onClick={() => void save()}>
          {busy ? 'Saving…' : 'Save'}
        </button>
        {saved && <span className="note">Saved. An open avatar window reconnects with it.</span>}
      </div>
    </div>
  );
}
