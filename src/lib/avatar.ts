/**
 * Experimental live avatar: the types, IPC calls and audio helpers shared by
 * the Practice dialog and the avatar window. See docs/live-avatar.md.
 */

import { invoke } from '@tauri-apps/api/core';

export type AvatarProvider = 'photo' | 'simli' | 'musetalk';

/** Where the MuseTalk worker runs. */
export type MusetalkHost = 'kaggle' | 'colab' | 'local' | 'custom';

export interface AvatarSettings {
  provider: AvatarProvider;
  photo_path?: string | null;
  simli_face_id: string;
  /** The worker address for Colab and custom hosts. */
  worker_url: string;
  musetalk_host: MusetalkHost;
  /** The prepared MuseTalk avatar (your own face). */
  musetalk_avatar_id: string;
  /** The Kaggle notebook running the worker, `user/slug`. */
  kaggle_kernel: string;
  worker_delay_ms: number;
  /** Also offer the avatar as a system camera ("JBWhisper Avatar"). */
  camera: boolean;
  /** Experimental: the MuseTalk lip-sync enhancement (off: unchanged avatar). */
  enhance: boolean;
  /** Which parts the enhancement uses. */
  enhance_parts: EnhanceParts;
  /**
   * Experimental (MuseTalk, Training): Agent 02's answers in your own voice -
   * the answer text, voiced from your own recordings, lip-synced by MuseTalk.
   * GPT-Live's Agent 02 stays quiet. Off: GPT-Live as before.
   */
  own_voice: boolean;
  /** Audio-file test: the interviewer's questions, one each. */
  test_questions?: string[];
  /** Audio-file test: seconds of silence after each question. */
  test_pause_secs?: number;
}

/** Progress and result of the audio-file test. */
export interface AudioTestProgress {
  stage: 'preparing' | 'waiting' | 'running' | 'done' | 'failed';
  text: string;
  passed: boolean | null;
}

export const AVATAR_AUDIO_TEST_EVENT = 'avatar://audio-test';

/** One of your voice samples (your own recording and what it says). */
export interface VoiceSample {
  lang: string;
  text: string;
  /** The recording (flac or wav), base64. */
  audio: string;
}

/** The worker's own-voice service, as it reports it. */
export interface VoiceState {
  state: 'off' | 'preparing' | 'starting' | 'ready' | 'error';
  detail: string;
}

/** An answer to speak in your own voice. */
export interface SayPayload {
  id: number;
  lang: string;
  text: string;
}

/** Own-voice speech from the worker: 16 kHz offset flag in the frame header (bit 62). */
export const WORKER_AUDIO_FLAG_HIGH = 1 << 30;

/**
 * A binary worker message: a frame (JPEG) or own-voice speech (PCM16 24 kHz).
 * The 16 kHz offset is read from two 32-bit halves - one 64-bit number would
 * lose the low bits next to the flag.
 */
export function splitWorkerMessage(
  data: ArrayBuffer,
): { kind: 'frame' | 'audio'; sample: number; body: Uint8Array<ArrayBuffer> } | null {
  if (data.byteLength < 9) return null;
  const view = new DataView(data);
  const low = view.getUint32(0, true);
  const high = view.getUint32(4, true);
  const audio = (high & WORKER_AUDIO_FLAG_HIGH) !== 0;
  const sample = (high & ~WORKER_AUDIO_FLAG_HIGH) * 2 ** 32 + low;
  return { kind: audio ? 'audio' : 'frame', sample, body: new Uint8Array(data, 8) };
}

/** The experimental lip-sync enhancement's parts (MuseTalk only). */
export interface EnhanceParts {
  /** MuseTalk's own full face decoder: sharper; dropped by the worker when the GPUs can't keep up. */
  sharp: boolean;
  /** Skin and stubble texture from the real frame where the face matches. */
  detail: boolean;
  /** Sharper scaling, light sharpening, higher JPEG quality. */
  crisp: boolean;
  /** Less lip flicker between frames. */
  smooth: boolean;
}

// "sharp" off: MuseTalk's full decoder needs 263 % of real time on Kaggle's T4 x2 (bench 2026-11-22).
export const DEFAULT_ENHANCE_PARTS: EnhanceParts = { sharp: false, detail: true, crisp: true, smooth: false };

/** One part as the worker really applies it. */
export type AppliedPart = boolean | 'limited';

/** What the worker reports it applies (`enhance_state`). */
export interface EnhanceState {
  on: boolean;
  applied: Record<keyof EnhanceParts, AppliedPart>;
  reason: string;
}

/** The parts the enhancement offers, worded for people. */
export const ENHANCE_PART_INFO: { id: keyof EnhanceParts; label: string; hint: string }[] = [
  {
    id: 'sharp',
    label: 'Full decoder (faster GPUs only)',
    hint: "MuseTalk's own full face decoder. Too slow for Kaggle's free T4s (measured: 2.6 times real time) - turned off by itself there. For a faster GPU of your own.",
  },
  {
    id: 'detail',
    label: 'Skin detail',
    hint: 'Skin and stubble around the mouth keep the texture of your real video, where the face has not moved.',
  },
  { id: 'crisp', label: 'Crisp picture', hint: 'Sharper scaling, a light sharpening and a higher image quality (about 45 % sharper mouth with skin detail, measured).' },
  { id: 'smooth', label: 'Smoother lips', hint: 'Less flicker of the lips between frames. The lip sync stays the same.' },
];

/** How the enhancement chip and status read: off, on, or limited by the worker. */
export function enhanceLevel(on: boolean, state: EnhanceState | null): 'off' | 'on' | 'limited' {
  if (!on) return 'off';
  if (state && Object.values(state.applied).some((part) => part === 'limited')) return 'limited';
  return 'on';
}

/** A short line naming what the worker applies, e.g. "sharp, detail, crisp". */
export function describeEnhance(state: EnhanceState | null): string {
  if (!state || !state.on) return 'off';
  const parts = ENHANCE_PART_INFO.filter((part) => state.applied[part.id])
    .map((part) => (state.applied[part.id] === 'limited' ? `${part.id} (limited)` : part.id));
  return parts.length ? parts.join(', ') : 'no parts chosen';
}

/** The "JBWhisper Avatar" system camera. */
export interface CameraStatus {
  registered: boolean;
  running: boolean;
  /** An app (Teams, Zoom, ...) has the camera open. */
  inUse: boolean;
  frames: number;
  error: string | null;
}

export interface AvatarStatus {
  active: boolean;
  /** The MuseTalk worker's address for the chosen host; null when unknown. */
  musetalkUrl: string | null;
  settings: AvatarSettings;
  simliKeyStored: boolean;
}

export interface SimliSession {
  sessionToken: string;
  iceServers: RTCIceServer[];
}

export const AVATAR_AUDIO_EVENT = 'avatar://audio';
export const AVATAR_BARGE_EVENT = 'avatar://barge';
export const AVATAR_LISTENING_EVENT = 'avatar://listening';
export const AVATAR_ACTIVE_EVENT = 'avatar://active';
export const AVATAR_SETTINGS_EVENT = 'avatar://settings';
/** The Kaggle worker's phase changed (JBWhisper starts it itself). */
export const AVATAR_WORKER_EVENT = 'avatar://worker';
/** The experimental lip-sync enhancement changed (never a reconnect). */
export const AVATAR_ENHANCE_EVENT = 'avatar://enhance';
/** The own-voice switch changed (payload: AvatarStatus). */
export const AVATAR_OWN_VOICE_EVENT = 'avatar://own-voice';
/** An answer to speak in your own voice (payload: SayPayload). */
export const AVATAR_SAY_EVENT = 'avatar://say';
export const AVATAR_OPENER_CLIP_EVENT = 'avatar://opener-clip';
export const AVATAR_OPENER_PLAY_EVENT = 'avatar://opener-play';
/** Stop the own-voice answer being spoken. */
export const AVATAR_SAY_CANCEL_EVENT = 'avatar://say-cancel';
/** The avatar window passes on its worker's voice state (`VoiceState | null`). */
export const AVATAR_VOICE_STATE_EVENT = 'avatar://voice-state';
/** The avatar window passes on what its worker applies (`EnhanceState | null`). */
export const AVATAR_ENHANCE_STATE_EVENT = 'avatar://enhance-state';

/**
 * The Kaggle worker JBWhisper runs: `off`/`failed` (red), `starting`
 * (orange), `ready` (address known; green once the window is connected).
 */
export interface WorkerStatus {
  phase: 'off' | 'starting' | 'ready' | 'failed';
  detail: string;
}

export interface AvatarAudioPayload {
  /** base64 PCM16 little-endian mono. */
  pcm: string;
  rate: number;
}

/** Community Edition: MuseTalk on your own Kaggle GPU is the only avatar. */
const COMMUNITY_AVATAR = true;

const ALL_AVATAR_PROVIDERS: readonly { id: AvatarProvider; label: string; hint: string }[] = [
  {
    id: 'photo',
    label: 'Photo (offline, free)',
    hint: 'Animates your portrait from the voice. No account, no GPU, nothing leaves this PC.',
  },
  {
    id: 'simli',
    label: 'Simli (free plan, your key)',
    hint: 'Real-time lip-sync video from Simli, with a Simli face. Uses your own key and its free minutes.',
  },
  {
    id: 'musetalk',
    label: 'MuseTalk (your own face, open source)',
    hint: 'Your own face from a short video of you, lip-synced by MuseTalk on a GPU you choose below.',
  },
];

const ALL_MUSETALK_HOSTS: readonly { id: MusetalkHost; label: string; hint: string }[] = [
  {
    id: 'kaggle',
    label: 'Kaggle (free GPU)',
    hint: 'About 30 free GPU hours a week. Started from this PC with the Kaggle starter; its address arrives here by itself.',
  },
  {
    id: 'colab',
    label: 'Google Colab (free GPU)',
    hint: 'Free T4 when available. Run notebook.ipynb and paste the wss:// address it prints.',
  },
  {
    id: 'local',
    label: 'This PC',
    hint: 'Needs an NVIDIA GPU for MuseTalk; without one only the test face (mock) runs. ws://127.0.0.1:8765.',
  },
  {
    id: 'custom',
    label: 'Own server / cloud GPU',
    hint: 'RunPod, Vast.ai, Modal or any machine running the worker. Paste its ws:// or wss:// address.',
  },
];

export const AVATAR_PROVIDERS = COMMUNITY_AVATAR
  ? ALL_AVATAR_PROVIDERS.filter((option) => option.id === 'musetalk')
  : ALL_AVATAR_PROVIDERS;

export const MUSETALK_HOSTS = COMMUNITY_AVATAR
  ? ALL_MUSETALK_HOSTS.filter((option) => option.id === 'kaggle')
  : ALL_MUSETALK_HOSTS;

export const avatarApi = {
  status: () => invoke<AvatarStatus>('avatar_status'),
  setActive: (active: boolean) => invoke<AvatarStatus>('set_avatar_active', { active }),
  closeWindow: () => invoke<void>('close_avatar_window'),
  setSettings: (settings: AvatarSettings) =>
    invoke<AvatarStatus>('set_avatar_settings', { settings }),
  setSimliKey: (key: string) => invoke<AvatarStatus>('set_avatar_simli_key', { key }),
  setEnhance: (enhance: boolean, parts: EnhanceParts) =>
    invoke<AvatarStatus>('set_avatar_enhance', { enhance, parts }),
  setOwnVoice: (enabled: boolean) => invoke<AvatarStatus>('set_avatar_own_voice', { enabled }),
  voiceSamples: () => invoke<VoiceSample[]>('avatar_voice_samples'),
  ownVoiceReady: (ready: boolean, state?: string, detail?: string) =>
    invoke<void>('avatar_own_voice_ready', { ready, state: state ?? null, detail: detail ?? null }),
  /** Own-voice speech (PCM16 LE 24 kHz) for Agent 01 to hear - raw IPC body. */
  ownVoiceAudio: (pcm: Uint8Array) => invoke<void>('avatar_own_voice_audio', pcm),
  windowState: (connected: boolean) => invoke<void>('avatar_window_state', { connected }),
  runAudioTest: () => invoke<void>('run_avatar_audio_test'),
  simliSession: () => invoke<SimliSession>('avatar_simli_session'),
  photo: () => invoke<string | null>('avatar_photo'),
  /** How much GPT-Live audio the window still has to play (held or sounding). */
  voiceRemaining: (ms: number) => invoke<void>('avatar_voice_remaining', { ms }),
  cameraStatus: () => invoke<CameraStatus>('avatar_camera_status'),
  workerStatus: () => invoke<WorkerStatus>('avatar_worker_status'),
  startWorker: () => invoke<WorkerStatus>('start_avatar_worker'),
  setCamera: (enabled: boolean) => invoke<CameraStatus>('set_avatar_camera', { enabled }),
  /** One shown frame as JPEG bytes (sent as the raw IPC body). */
  cameraFrame: (jpeg: Uint8Array) => invoke<void>('avatar_camera_frame', jpeg),
};

/** Mono samples on a plain (not shared) buffer, as WebAudio wants them. */
export type Samples = Float32Array<ArrayBuffer>;

/** base64 PCM16 LE → Float32 samples in [-1, 1]. */
export function decodePcm16(base64: string): Samples {
  const binary = atob(base64);
  const samples = new Float32Array(Math.floor(binary.length / 2));
  for (let i = 0; i < samples.length; i += 1) {
    let value = binary.charCodeAt(2 * i) | (binary.charCodeAt(2 * i + 1) << 8);
    if (value >= 0x8000) value -= 0x10000;
    samples[i] = value / 0x8000;
  }
  return samples;
}

/**
 * Linear resampling, enough for speech going into a lip-sync model
 * (24 kHz GPT-Live → 16 kHz Simli/MuseTalk).
 */
export function resample(input: Samples, from: number, to: number): Samples {
  if (from === to || input.length === 0) return input;
  const ratio = from / to;
  const length = Math.max(1, Math.floor(input.length / ratio));
  const output = new Float32Array(length);
  for (let i = 0; i < length; i += 1) {
    const position = i * ratio;
    const index = Math.floor(position);
    const next = Math.min(index + 1, input.length - 1);
    const fraction = position - index;
    output[i] = (input[index] ?? 0) * (1 - fraction) + (input[next] ?? 0) * fraction;
  }
  return output;
}

/** Float32 → PCM16 LE bytes. */
export function encodePcm16(samples: Float32Array): Uint8Array {
  const bytes = new Uint8Array(samples.length * 2);
  const view = new DataView(bytes.buffer);
  for (let i = 0; i < samples.length; i += 1) {
    const clamped = Math.max(-1, Math.min(1, samples[i] ?? 0));
    view.setInt16(2 * i, clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff, true);
  }
  return bytes;
}

/** Root-mean-square loudness of a frame. */
export function rms(samples: ArrayLike<number>): number {
  if (samples.length === 0) return 0;
  let sum = 0;
  for (let i = 0; i < samples.length; i += 1) {
    const value = samples[i] ?? 0;
    sum += value * value;
  }
  return Math.sqrt(sum / samples.length);
}

/**
 * How far the mouth opens for a loudness, 0..1: a noise floor so breathing
 * keeps it shut, and a soft ceiling so shouting does not unhinge the jaw.
 */
export function mouthOpenness(level: number): number {
  const floor = 0.012;
  if (level <= floor) return 0;
  return Math.min(1, Math.pow((level - floor) / 0.18, 0.7));
}

/** Smooth towards a target: fast to open, slower to close, like a real jaw. */
export function smoothMouth(current: number, target: number): number {
  const rate = target > current ? 0.55 : 0.25;
  return current + (target - current) * rate;
}

/** A worker frame: 8-byte LE sample offset, then a JPEG. */
export function splitWorkerFrame(
  data: ArrayBuffer,
): { sample: number; jpeg: Uint8Array<ArrayBuffer> } | null {
  if (data.byteLength < 9) return null;
  const view = new DataView(data);
  const low = view.getUint32(0, true);
  const high = view.getUint32(4, true);
  return { sample: high * 2 ** 32 + low, jpeg: new Uint8Array(data, 8) };
}

/** Avatar states, as the spec names them. */
export type AvatarState = 'idle' | 'listening' | 'speaking' | 'interrupted' | 'connecting' | 'error';

/** The worker link as a traffic light. */
export type Link = 'offline' | 'connecting' | 'connected';

/**
 * Red, orange or green for a MuseTalk worker: green only when this window's
 * own connection is up (the worker said ready), orange while Kaggle starts the
 * worker or the window connects, red when no worker runs or it failed.
 */
export function workerLink(
  state: AvatarState,
  worker: WorkerStatus | null,
  kaggle: boolean,
  hasUrl: boolean,
): Link {
  if (state !== 'connecting' && state !== 'error') return 'connected';
  if (!kaggle || !worker) return hasUrl ? 'connecting' : 'offline';
  if (worker.phase === 'starting' || worker.phase === 'ready') return 'connecting';
  return 'offline';
}

/**
 * How long a provider takes from an answer's first audio to its first video,
 * learned from what it actually did. Used as the fallback wait when the
 * provider gives no signal for an answer, so the voice is never held longer
 * than the video usually needs.
 */
export class VideoLatency {
  private estimate: number;

  constructor(
    private readonly initialMs: number,
    private readonly maxMs: number,
  ) {
    this.estimate = Math.min(initialMs, maxMs);
  }

  /** One measured delay. Outliers above the ceiling are ignored. */
  observe(ms: number): void {
    if (!Number.isFinite(ms) || ms < 0 || ms > this.maxMs) return;
    this.estimate = this.estimate * 0.6 + ms * 0.4;
  }

  /** The current estimate, in ms. */
  get value(): number {
    return Math.round(this.estimate);
  }

  /** How long to wait for a signal before playing anyway. */
  fallbackMs(): number {
    return Math.min(this.maxMs, Math.round(this.estimate) + 300);
  }

  reset(): void {
    this.estimate = Math.min(this.initialMs, this.maxMs);
  }
}

/**
 * How much later `voice` is than `echo`, in grid steps: two loudness curves
 * of the same audio on one time grid. Searches `minLag..maxLag` steps and
 * returns the best shift with its normalised correlation (-1..1), or null
 * when either curve is too flat to tell.
 */
export function envelopeLag(
  voice: readonly number[],
  echo: readonly number[],
  minLag: number,
  maxLag: number,
): { lag: number; correlation: number } | null {
  // Pearson correlation of exactly the overlapping samples at each shift, so
  // the score stays within -1..1 whatever the windows' lengths.
  let best: { lag: number; correlation: number } | null = null;
  for (let lag = minLag; lag <= maxLag; lag += 1) {
    let n = 0;
    let sumA = 0;
    let sumB = 0;
    for (let i = 0; i < echo.length; i += 1) {
      const k = i + lag;
      if (k < 0 || k >= voice.length) continue;
      sumA += voice[k]!;
      sumB += echo[i]!;
      n += 1;
    }
    if (n < echo.length / 2) continue;
    const meanA = sumA / n;
    const meanB = sumB / n;
    let cov = 0;
    let varA = 0;
    let varB = 0;
    for (let i = 0; i < echo.length; i += 1) {
      const k = i + lag;
      if (k < 0 || k >= voice.length) continue;
      const da = voice[k]! - meanA;
      const db = echo[i]! - meanB;
      cov += da * db;
      varA += da * da;
      varB += db * db;
    }
    // Too flat to tell (silence on either side).
    if (varA < 1e-8 * n || varB < 1e-8 * n) continue;
    const correlation = cov / Math.sqrt(varA * varB);
    if (!best || correlation > best.correlation) best = { lag, correlation };
  }
  return best;
}

/**
 * One real-time timeline for GPT-Live's audio, feeding both the voice and the
 * avatar provider from the same blocks, so they can never drift apart.
 *
 * GPT-Live delivers in real time but with jitter (chunks up to ~370 ms late
 * were measured). Chunks are queued; `pull(now)` returns exactly the audio
 * that is due by `now` after a small start buffer, padding with silence when
 * GPT-Live is late (both sides then slip together). Delay built up that way
 * is won back only by dropping queued silence, never speech.
 */
export class PacedTimeline {
  private queue: Samples[] = [];
  private queued = 0;
  private startAt: number | null = null;
  private pulled = 0;
  private starvedSince: number | null = null;

  constructor(
    private readonly rate: number,
    private readonly bufferMs: number,
    /** Delay beyond the buffer that is won back by dropping silence. */
    private readonly slackMs: number,
    private readonly silence = 0.01,
  ) {}

  push(samples: Samples, now: number): void {
    if (samples.length === 0) return;
    this.queue.push(samples);
    this.queued += samples.length;
    if (this.startAt === null) {
      this.startAt = now + this.bufferMs;
      this.pulled = 0;
    }
  }

  /** Audio due by `now`, or null when nothing is due yet. */
  pull(now: number): Samples | null {
    if (this.startAt === null || now < this.startAt) return null;
    const due = Math.floor(((now - this.startAt) * this.rate) / 1000) - this.pulled;
    if (due <= 0) return null;
    this.catchUp();
    const block = new Float32Array(due);
    let filled = 0;
    while (filled < due && this.queue.length) {
      const head = this.queue[0]!;
      const take = Math.min(head.length, due - filled);
      block.set(head.subarray(0, take), filled);
      filled += take;
      if (take === head.length) this.queue.shift();
      else this.queue[0] = head.subarray(take);
    }
    this.queued -= filled;
    this.pulled += due;
    // Nothing arriving any more (the session paused): stop and rebuffer on
    // the next push instead of padding silence forever.
    if (filled < due) {
      this.starvedSince ??= now;
      if (now - this.starvedSince > 1000) {
        this.startAt = null;
        this.starvedSince = null;
      }
    } else {
      this.starvedSince = null;
    }
    return block;
  }

  /** How much audio waits, in ms. */
  queuedMs(): number {
    return (this.queued / this.rate) * 1000;
  }

  clear(): void {
    this.queue = [];
    this.queued = 0;
  }

  private catchUp(): void {
    let excess = this.queued - ((this.bufferMs + this.slackMs) * this.rate) / 1000;
    // Oldest silence first, wherever it waits: a pause gets shorter on both
    // sides at once, and no spoken chunk is ever dropped.
    for (let i = 0; excess > 0 && i < this.queue.length - 1; ) {
      const candidate = this.queue[i]!;
      if (rms(candidate) < this.silence) {
        this.queue.splice(i, 1);
        this.queued -= candidate.length;
        excess -= candidate.length;
      } else {
        i += 1;
      }
    }
  }
}
