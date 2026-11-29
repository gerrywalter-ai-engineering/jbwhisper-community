/**
 * Experimental: the live avatar window.
 *
 * Agent 02's outgoing voice arrives as `avatar://audio` (PCM16, 24 kHz) while
 * GPT-Live is still generating. This window plays it and moves a face in step,
 * with one of three renderers:
 *
 * - photo: the built-in puppet. Plays the voice through WebAudio and opens the
 *   mouth on the portrait from the same signal, so voice and lips share a clock.
 * - simli: Simli's real-time API (WebRTC). Simli plays the voice with its video.
 * - worker: a self-hosted worker (mock, or MuseTalk on a free GPU) returning
 *   JPEG frames; the voice is held back by the configured delay to meet them.
 *
 * One continuous session per window: the renderer stays up between answers and
 * idles (blinks, breathes) when nobody speaks.
 */

import { useCallback, useEffect, useRef, useState, type JSX, type MouseEvent } from 'react';
import { invoke } from '@tauri-apps/api/core';

import { AvatarVideoSetup } from '../components/AvatarVideoSetup';
import { COMMUNITY, communityApi } from '../lib/edition';
import { emit, listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';

import {
  AVATAR_AUDIO_EVENT,
  AVATAR_OPENER_CLIP_EVENT,
  AVATAR_OPENER_PLAY_EVENT,
  AVATAR_AUDIO_TEST_EVENT,
  type AudioTestProgress,
  AVATAR_BARGE_EVENT,
  AVATAR_ENHANCE_EVENT,
  AVATAR_ENHANCE_STATE_EVENT,
  AVATAR_OWN_VOICE_EVENT,
  AVATAR_SAY_CANCEL_EVENT,
  AVATAR_SAY_EVENT,
  AVATAR_VOICE_STATE_EVENT,
  DEFAULT_ENHANCE_PARTS,
  type SayPayload,
  type VoiceSample,
  type VoiceState,
  type EnhanceParts,
  type EnhanceState,
  describeEnhance,
  enhanceLevel,
  AVATAR_LISTENING_EVENT,
  AVATAR_SETTINGS_EVENT,
  AVATAR_WORKER_EVENT,
  type AvatarAudioPayload,
  type AvatarState,
  type AvatarStatus,
  type Link,
  type WorkerStatus,
  avatarApi,
  decodePcm16,
  workerLink,
} from '../lib/avatar';
import {
  EMPTY_STATS,
  type Renderer,
  SIMLI_MAX_WAIT_MS,
  type Stats,
  anySuspended,
  resumeAll,
  startPhoto,
  startSimli,
  startWorker,
  cameraFeed,
  isSilence,
  VoicePlayer,
} from './avatarRenderers';
import '../avatar.css';

/** Where the mouth sits on the portrait, per viewer (a convenience, not state). */
const MOUTH_KEY = 'jbw.avatar.mouth';

function loadMouth(): { x: number; y: number } {
  try {
    const raw = localStorage.getItem(MOUTH_KEY);
    if (raw) {
      const parsed = JSON.parse(raw) as { x: number; y: number };
      if (typeof parsed.x === 'number' && typeof parsed.y === 'number') return parsed;
    }
  } catch {
    // No storage: the default position.
  }
  return { x: 0.5, y: 0.7 };
}

function saveMouth(mouth: { x: number; y: number }): void {
  try {
    localStorage.setItem(MOUTH_KEY, JSON.stringify(mouth));
  } catch {
    // Not kept; it still applies for this window.
  }
}

/** How long the window waits before connecting to the worker again. */
const RECONNECT_MS = 4000;

/** Not an error: the Kaggle worker's address is not known yet. */
const WAITING = 'waiting-for-worker';

const LINK_LABEL: Record<Link, string> = {
  offline: 'Offline',
  connecting: 'Connecting',
  connected: 'Connected',
};

// ---------------------------------------------------------------------------
// The window
// ---------------------------------------------------------------------------

export function Avatar(): JSX.Element {
  const [status, setStatus] = useState<AvatarStatus | null>(null);
  const [state, setState] = useState<AvatarState>('connecting');
  const [detail, setDetail] = useState<string | null>(null);
  const [stats, setStats] = useState<Stats>(EMPTY_STATS);
  const [photo, setPhoto] = useState<HTMLImageElement | null>(null);
  const [mouth, setMouth] = useState(loadMouth);
  const [placingMouth, setPlacingMouth] = useState(false);
  const [generation, setGeneration] = useState(0);
  const [muted, setMuted] = useState(false);
  const [worker, setWorker] = useState<WorkerStatus | null>(null);
  // Community Edition: until the avatar is trained, this window is its guide.
  const [needsSetup, setNeedsSetup] = useState(COMMUNITY);
  useEffect(() => {
    if (!COMMUNITY) return undefined;
    const check = (): void => {
      void Promise.all([
        communityApi.status(),
        invoke<{ hasVideo: boolean; prepared: boolean; onKaggle: string }>('avatar_setup'),
      ])
        .then(([community, setup]) =>
          setNeedsSetup(!community.kaggleReady || !(setup.prepared || setup.onKaggle === 'prepared')),
        )
        .catch(() => undefined);
    };
    check();
    const timer = window.setInterval(check, 10000);
    return () => window.clearInterval(timer);
  }, []);
  // A reconnect asked for (the button, or a dropped worker connection), as
  // opposed to settings that were only announced again.
  const [reconnects, setReconnects] = useState(0);
  // Experimental lip-sync enhancement: what is chosen, and what the worker
  // reports it applies. Kept out of the renderer's dependencies on purpose:
  // switching it never rebuilds the connection.
  const [enhance, setEnhance] = useState<{ on: boolean; parts: EnhanceParts }>({
    on: false,
    parts: DEFAULT_ENHANCE_PARTS,
  });
  const [enhanceState, setEnhanceStateRaw] = useState<EnhanceState | null>(null);
  // The Live Avatar tab shows the same report.
  const setEnhanceState = useCallback((next: EnhanceState | null) => {
    setEnhanceStateRaw(next);
    void emit(AVATAR_ENHANCE_STATE_EVENT, next).catch(() => undefined);
  }, []);
  const enhanceRef = useRef(enhance);
  enhanceRef.current = enhance;
  // Experimental own voice: the switch, your voice samples (only your own
  // recordings), and the worker's voice service as it reports it.
  const [ownVoice, setOwnVoice] = useState(false);
  const [voiceState, setVoiceStateRaw] = useState<VoiceState | null>(null);
  const ownVoiceRef = useRef<{ on: boolean; samples: VoiceSample[] }>({ on: false, samples: [] });
  const setVoiceState = useCallback((next: VoiceState | null) => {
    setVoiceStateRaw(next);
    // The engine speaks in the own voice only while the worker's voice is ready.
    void avatarApi.ownVoiceReady(next?.state === 'ready', next?.state, next?.detail).catch(() => undefined);
    void emit(AVATAR_VOICE_STATE_EVENT, next).catch(() => undefined);
  }, []);
  const applyOwnVoice = useCallback((on: boolean) => {
    setOwnVoice(on);
    if (!on) {
      ownVoiceRef.current = { on: false, samples: [] };
      void avatarApi.ownVoiceReady(false).catch(() => undefined);
      return;
    }
    void avatarApi
      .voiceSamples()
      .then((samples) => {
        ownVoiceRef.current = { on: true, samples };
        if (samples.length === 0) {
          setVoiceState({ state: 'error', detail: 'no voice samples found (avatar/voices/de.flac, en.flac)' });
          return;
        }
        rendererRef.current?.setOwnVoice?.(true, samples);
      })
      .catch(() => undefined);
  }, [setVoiceState]);

  const canvasRef = useRef<HTMLCanvasElement>(null);
  const videoRef = useRef<HTMLVideoElement>(null);
  const simliRef = useRef<HTMLCanvasElement>(null);
  const frameRef = useRef<HTMLImageElement>(null);
  const rendererRef = useRef<Renderer | null>(null);
  const openerRef = useRef<{ samples: ReturnType<typeof decodePcm16>; rate: number } | null>(null);
  const statusRef = useRef<AvatarStatus | null>(null);
  statusRef.current = status;
  // Plays Agent 02's voice whenever no renderer can (connecting, worker
  // away): GPT-Live's audio is never dropped because the face is missing.
  const fallbackRef = useRef<VoicePlayer | null>(null);
  const interruptedTimer = useRef<number | undefined>(undefined);

  const report = useCallback((next: AvatarState, why?: string) => {
    setState(next);
    setDetail(why ?? null);
  }, []);
  const mergeStats = useCallback((update: Partial<Stats>) => {
    setStats((current) => ({ ...current, ...update }));
  }, []);
  const onSpeaking = useCallback((speaking: boolean) => {
    setState((current) =>
      current === 'error' || current === 'connecting' ? current : speaking ? 'speaking' : 'idle',
    );
  }, []);

  // Settings and portrait.
  useEffect(() => {
    void avatarApi.status().then((loaded) => {
      // The system camera gets every frame this window shows, when wanted.
      cameraFeed.enabled = loaded.settings.camera;
      setEnhance({
        on: Boolean(loaded.settings.enhance),
        parts: loaded.settings.enhance_parts ?? DEFAULT_ENHANCE_PARTS,
      });
      if (Boolean(loaded.settings.own_voice) !== ownVoiceRef.current.on) applyOwnVoice(Boolean(loaded.settings.own_voice));
      setStatus(loaded);
    });
  }, [generation, applyOwnVoice]);

  useEffect(() => {
    if (status?.settings.provider !== 'photo') return;
    let cancelled = false;
    void avatarApi
      .photo()
      .then((url) => {
        if (cancelled) return;
        if (!url) {
          setPhoto(null);
          return;
        }
        const image = new Image();
        image.onload = () => {
          if (!cancelled) setPhoto(image);
        };
        image.src = url;
      })
      .catch((error: unknown) => report('error', String((error as { message?: string }).message ?? error)));
    return () => {
      cancelled = true;
    };
  }, [status, report]);

  // What the renderer is built from. Settings announced again with the same
  // values (the Kaggle follower did so every 10 s) keep the running renderer:
  // rebuilding it cut Agent 02's voice and face every few seconds.
  const wanted = status
    ? [
        status.settings.provider,
        status.settings.musetalk_host,
        status.musetalkUrl ?? '',
        status.settings.worker_delay_ms,
        reconnects,
      ].join('|')
    : null;
  // A change waits until Agent 02 is silent: a renderer is never replaced
  // in the middle of an answer.
  const [applied, setApplied] = useState<string | null>(null);
  useEffect(() => {
    if (wanted === null || wanted === applied) return;
    let timer: number | undefined;
    const apply = () => {
      if (rendererRef.current?.busy?.() || fallbackRef.current?.speaking()) {
        timer = window.setTimeout(apply, 250);
        return;
      }
      setApplied(wanted);
    };
    apply();
    return () => window.clearTimeout(timer);
  }, [wanted, applied]);

  // The renderer: one continuous session until the settings change.
  useEffect(() => {
    const status = statusRef.current;
    if (!applied || !status) return;
    let cancelled = false;
    let renderer: Renderer | null = null;
    setStats(EMPTY_STATS);
    report('connecting');
    const provider = status.settings.provider;
    const begin = async (): Promise<Renderer> => {
      if (provider === 'simli') {
        if (!videoRef.current) throw new Error('video element missing');
        if (!simliRef.current) throw new Error('canvas missing');
        return startSimli(
          videoRef.current,
          simliRef.current,
          report,
          mergeStats,
          onSpeaking,
          SIMLI_MAX_WAIT_MS,
        );
      }
      if (provider === 'musetalk') {
        if (!frameRef.current) throw new Error('frame element missing');
        if (!status.musetalkUrl) {
          // Kaggle: JBWhisper is starting the worker; its address arrives as
          // a settings change, and this window connects then.
          throw new Error(
            status.settings.musetalk_host === 'kaggle'
              ? WAITING
              : 'No MuseTalk worker address is set in the Live Avatar preferences.',
          );
        }
        setEnhanceState(null);
        return startWorker(
          status.musetalkUrl,
          status.settings.worker_delay_ms,
          frameRef.current,
          report,
          mergeStats,
          onSpeaking,
          {
            on: Boolean(status.settings.enhance),
            parts: status.settings.enhance_parts ?? DEFAULT_ENHANCE_PARTS,
          },
          setEnhanceState,
          ownVoiceRef.current,
          setVoiceState,
        );
      }
      if (!canvasRef.current) throw new Error('canvas missing');
      const started = startPhoto(canvasRef.current, photo, mouth, mergeStats, onSpeaking);
      report('idle');
      return started;
    };
    begin()
      .then((started) => {
        if (cancelled) {
          started.close();
          return;
        }
        renderer = started;
        rendererRef.current = started;
      })
      .catch((error: unknown) => {
        if (cancelled) return;
        const why = String((error as { message?: string }).message ?? error);
        if (why === WAITING) report('connecting');
        else report('error', why);
      });
    return () => {
      cancelled = true;
      renderer?.close();
      rendererRef.current = null;
    };
  }, [applied, photo, mouth, report, mergeStats, onSpeaking, setEnhanceState, setVoiceState]);

  // Agent 02's voice, the interviewer, and the window's own close.
  useEffect(() => {
    const subscriptions = [
      listen<AvatarAudioPayload>(AVATAR_AUDIO_EVENT, (event) => {
        const samples = decodePcm16(event.payload.pcm);
        const renderer = rendererRef.current;
        const fallback = fallbackRef.current;
        const silent = isSilence(samples);
        if (renderer && !(fallback?.speaking() && !silent)) {
          renderer.push(samples, event.payload.rate);
        } else if (!silent || fallback?.speaking()) {
          // No face to show it with: the voice plays on its own, and an
          // answer it began finishes here before a renderer takes over.
          (fallbackRef.current ??= new VoicePlayer()).push(samples, event.payload.rate);
        }
        setStats((current) => ({ ...current, chunks: current.chunks + 1 }));
        setMuted(anySuspended());
      }),
      listen(AVATAR_LISTENING_EVENT, () => {
        setState((current) => (current === 'idle' ? 'listening' : current));
      }),
      listen(AVATAR_BARGE_EVENT, () => {
        rendererRef.current?.interrupt();
        setState('interrupted');
        window.clearTimeout(interruptedTimer.current);
        interruptedTimer.current = window.setTimeout(() => setState('listening'), 600);
      }),
      // The preferences changed in the main window: reconnect with them.
      listen(AVATAR_SETTINGS_EVENT, () => setGeneration((value) => value + 1)),
      // The enhancement changed (here or in the Live Avatar tab): passed to
      // the running worker, never a reconnect.
      // Own voice: switched in the Live Avatar tab; answers to speak.
      listen<AvatarStatus>(AVATAR_OWN_VOICE_EVENT, (event) => applyOwnVoice(Boolean(event.payload.settings.own_voice))),
      listen<SayPayload>(AVATAR_SAY_EVENT, (event) => rendererRef.current?.say?.(event.payload)),
      // The opener: GPT-Live's own "Hmm", kept, and said the moment a question ends.
      listen<AvatarAudioPayload>(AVATAR_OPENER_CLIP_EVENT, (event) => {
        openerRef.current = { samples: decodePcm16(event.payload.pcm), rate: event.payload.rate };
      }),
      listen(AVATAR_OPENER_PLAY_EVENT, () => {
        const clip = openerRef.current;
        if (clip) rendererRef.current?.opener?.(clip.samples, clip.rate);
      }),
      listen(AVATAR_SAY_CANCEL_EVENT, () => rendererRef.current?.cancelSay?.()),
      listen<AvatarStatus>(AVATAR_ENHANCE_EVENT, (event) => {
        const next = {
          on: Boolean(event.payload.settings.enhance),
          parts: event.payload.settings.enhance_parts ?? DEFAULT_ENHANCE_PARTS,
        };
        setEnhance(next);
        rendererRef.current?.setEnhance?.(next.on, next.parts);
      }),
      listen<WorkerStatus>(AVATAR_WORKER_EVENT, (event) => setWorker(event.payload)),
      // The person closed the window: the backend switches the avatar off and
      // closes it (it stays open in idle otherwise, for MuseTalk on Kaggle).
      getCurrentWindow().onCloseRequested(async (event) => {
        event.preventDefault();
        await avatarApi.closeWindow().catch(() => getCurrentWindow().destroy());
      }),
    ];
    return () => {
      for (const subscription of subscriptions) void subscription.then((unlisten) => unlisten());
      fallbackRef.current?.close();
      fallbackRef.current = null;
    };
  }, [applyOwnVoice]);

  useEffect(() => {
    void avatarApi.workerStatus().then(setWorker).catch(() => undefined);
  }, []);

  // A worker connection that drops (tunnel hiccup, worker restart) or fails
  // while the tunnel is still new is tried again by itself while a worker
  // address is known - no Reconnect click needed.
  useEffect(() => {
    if (status?.settings.provider !== 'musetalk' || !status.musetalkUrl || state !== 'error') return;
    const timer = window.setTimeout(() => {
      setGeneration((value) => value + 1);
      setReconnects((value) => value + 1);
    }, RECONNECT_MS);
    return () => window.clearTimeout(timer);
  }, [state, status]);

  const placeMouth = useCallback(
    (event: MouseEvent<HTMLCanvasElement>) => {
      if (!placingMouth || !photo || !canvasRef.current) return;
      const rect = canvasRef.current.getBoundingClientRect();
      // Canvas point → portrait fraction, through the same cover fit.
      const width = canvasRef.current.width;
      const height = canvasRef.current.height;
      const scale = Math.max(width / photo.naturalWidth, height / photo.naturalHeight);
      const drawWidth = photo.naturalWidth * scale;
      const drawHeight = photo.naturalHeight * scale;
      const x = ((event.clientX - rect.left) / rect.width) * width;
      const y = ((event.clientY - rect.top) / rect.height) * height;
      const next = {
        x: (x - (width - drawWidth) / 2) / drawWidth,
        y: (y - (height - drawHeight) / 2) / drawHeight,
      };
      setMouth(next);
      saveMouth(next);
      setPlacingMouth(false);
    },
    [placingMouth, photo],
  );

  const toggleEnhance = useCallback(() => {
    const current = enhanceRef.current;
    void avatarApi.setEnhance(!current.on, current.parts).catch(() => undefined);
  }, []);

  const provider = status?.settings.provider ?? 'photo';
  // The backend's audio test waits until the window is connected with video.
  const sessionUp = state === 'idle' || state === 'speaking';
  const [hadFrames, setHadFrames] = useState(false);
  useEffect(() => {
    if (!sessionUp) setHadFrames(false);
    else if (stats.fps > 0) setHadFrames(true);
  }, [sessionUp, stats.fps]);
  const connected = sessionUp && hadFrames;
  useEffect(() => {
    void avatarApi.windowState(connected).catch(() => undefined);
  }, [connected]);
  const [audioTest, setAudioTest] = useState<AudioTestProgress | null>(null);
  useEffect(() => {
    const unlisten = listen<AudioTestProgress>(AVATAR_AUDIO_TEST_EVENT, (event) => setAudioTest(event.payload));
    return () => {
      void unlisten.then((stop) => stop());
    };
  }, []);
  const level = enhanceLevel(enhance.on, enhanceState);
  const kaggle = provider === 'musetalk' && status?.settings.musetalk_host === 'kaggle';
  const link =
    provider === 'musetalk' ? workerLink(state, worker, kaggle, Boolean(status?.musetalkUrl)) : null;
  let linkDetail: string | null = null;
  if (link === 'connecting' || link === 'offline') {
    if (kaggle && worker) {
      linkDetail =
        worker.phase === 'ready' && state === 'error'
          ? `Worker ready - connecting again (${detail ?? 'no answer yet'})`
          : worker.detail;
    } else {
      linkDetail = link === 'connecting' ? 'Connecting to the worker…' : (detail ?? 'No worker running');
    }
  }

  return (
    <div
      className="avatar-window"
      onPointerDown={() => {
        resumeAll();
        setMuted(false);
      }}
    >
      <header className="avatar-head">
        <strong>Live Avatar</strong>
        {!COMMUNITY && <span className="avatar-badge">Experimental</span>}
        {link && (
          <span className={`avatar-link avatar-link-${link}`} title={linkDetail ?? 'Worker connected'}>
            <i aria-hidden="true" />
            {LINK_LABEL[link]}
          </span>
        )}
        {provider === 'musetalk' && (
          <button
            type="button"
            className={`avatar-enhance avatar-enhance-${level}`}
            aria-pressed={enhance.on && !COMMUNITY}
            disabled={COMMUNITY}
            title={
              COMMUNITY
                ? 'Lip-sync enhancement comes with JBWhisper Pro.'
                : enhance.on
                ? `Lip-sync enhancement (experimental): ${describeEnhance(enhanceState)}${
                    enhanceState?.reason ? ` - ${enhanceState.reason}` : ''
                  }. Click to switch off.`
                : 'Lip-sync enhancement (experimental) is off. Click to switch on.'
            }
            onClick={toggleEnhance}
          >
            Enhance
          </button>
        )}
        {provider === 'musetalk' && !COMMUNITY && (
          <button
            type="button"
            className={`avatar-voice${ownVoice && !kaggle ? ' avatar-voice-on' : ''}`}
            aria-pressed={ownVoice && !kaggle}
            aria-label="Own voice"
            disabled={kaggle}
            title={
              kaggle
                ? 'On Kaggle GPT-Live speaks (the own voice runs on your cloud GPU).'
                : ownVoice
                  ? `Own voice on (${voiceState?.state ?? 'connecting'}). Click to let GPT-Live speak.`
                  : 'Own voice off: GPT-Live speaks. Click to use your own voice.'
            }
            onClick={() => void avatarApi.setOwnVoice(!ownVoice).catch(() => undefined)}
          >
            <svg viewBox="0 0 24 24" width="14" height="14" aria-hidden="true">
              <rect x="9" y="3" width="6" height="11" rx="3" fill="none" stroke="currentColor" strokeWidth="2" />
              <path d="M5 11a7 7 0 0 0 14 0M12 18v3" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
            </svg>
          </button>
        )}
        {!link && <span className={`avatar-state avatar-state-${state}`}>{state}</span>}
        <button
          type="button"
          className="secondary"
          title="Change the avatar in JBWhisper → Live Avatar"
          onClick={() => {
            setGeneration((value) => value + 1);
            setReconnects((value) => value + 1);
          }}
        >
          Reconnect
        </button>
      </header>

      <div className="avatar-stage">
        <canvas
          ref={canvasRef}
          width={512}
          height={512}
          hidden={provider !== 'photo'}
          onClick={placeMouth}
          className={placingMouth ? 'avatar-placing' : undefined}
        />
        <video ref={videoRef} autoPlay playsInline muted hidden />
        <canvas ref={simliRef} width={512} height={512} hidden={provider !== 'simli'} />
        <img ref={frameRef} alt="" hidden={provider !== 'musetalk'} />
        {COMMUNITY && needsSetup && worker?.phase !== 'ready' && (
          <div className="avatar-guide">
            <AvatarVideoSetup compact />
          </div>
        )}
        {link && link !== 'connected' && !(COMMUNITY && needsSetup && worker?.phase !== 'ready') && (
          <div className={`avatar-waiting avatar-link-${link}`} role="status">
            <i aria-hidden="true" />
            <strong>{link === 'offline' ? 'Worker offline' : 'Connecting to your avatar'}</strong>
            <span>{linkDetail}</span>
            {kaggle && link === 'offline' && (
              <button
                type="button"
                className="secondary"
                onClick={() => void avatarApi.startWorker().then(setWorker).catch(() => undefined)}
              >
                Start the Kaggle worker
              </button>
            )}
          </div>
        )}
      </div>

      {muted && <p className="avatar-detail">Click this window once to let it play the voice.</p>}
      {audioTest && (
        <p className={`avatar-detail avatar-test-${audioTest.passed === null ? 'running' : audioTest.passed ? 'passed' : 'failed'}`}>
          Audio test: {audioTest.text}
        </p>
      )}
      {detail && !link && <p className="avatar-detail">{detail}</p>}

      <p className="avatar-stats">
        {stats.chunks} chunks · {stats.queuedMs} ms queued · {stats.fps} fps
        {stats.latencyMs !== null ? ` · voice waits ${stats.latencyMs} ms for video` : ''}
        {provider === 'musetalk' && enhance.on ? ` · enhanced: ${describeEnhance(enhanceState)}` : ''}
        {provider === 'musetalk' && kaggle ? ' · voice: GPT-Live' : ''}
        {provider === 'musetalk' && ownVoice && !kaggle ? ` · own voice: ${voiceState?.state ?? 'connecting'}` : ''}
      </p>

      {provider === 'photo' && photo && (
        <button type="button" className="secondary" onClick={() => setPlacingMouth(true)}>
          {placingMouth ? 'Click the centre of the mouth…' : 'Place the mouth'}
        </button>
      )}


    </div>
  );
}
