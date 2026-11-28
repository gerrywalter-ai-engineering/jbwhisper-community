/**
 * Experimental live avatar renderers: GPT-Live's voice with the provider's
 * video, synchronised. Kept apart from the window so the same code can be
 * driven by a test harness in a real browser (tools/live-avatar-worker/avsync).
 */

import {
  type AvatarState,
  type EnhanceParts,
  type EnhanceState,
  type Samples,
  type SayPayload,
  type VoiceSample,
  type VoiceState,
  splitWorkerMessage,
  type SimliSession,
  avatarApi,
  encodePcm16,
  mouthOpenness,
  resample,
  rms,
  smoothMouth,
  envelopeLag,
  PacedTimeline,
  VideoLatency,
} from '../lib/avatar';

/** What every renderer offers the window. */
export interface Renderer {
  /** One chunk of Agent 02's voice at `rate` Hz. */
  push(samples: Samples, rate: number): void;
  /** Drop whatever has not been spoken yet. */
  interrupt(): void;
  /** The question just ended: say the opener now (the answer follows it). */
  opener?(samples: Samples, rate: number): void;
  close(): void;
  /**
   * Agent 02's voice is held or sounding. The window never replaces a
   * renderer while it is: that would cut the voice mid-sentence.
   */
  busy?(): boolean;
  /**
   * Experimental (MuseTalk worker only): the lip-sync enhancement, passed to
   * the worker over the running connection. It applies from the next window;
   * nothing reconnects and the voice is untouched.
   */
  setEnhance?(on: boolean, parts: EnhanceParts): void;
  /**
   * Experimental own voice (MuseTalk worker only): your voice samples for the
   * worker's voice service, and Agent 02's answer text to speak with them.
   */
  setOwnVoice?(on: boolean, samples: VoiceSample[]): void;
  say?(payload: SayPayload): void;
  cancelSay?(): void;
}

/** Little-endian PCM16 bytes to samples in [-1, 1]. */
function pcm16Samples(bytes: Uint8Array): Samples {
  const copy = new Uint8Array(bytes.byteLength - (bytes.byteLength % 2));
  copy.set(bytes.subarray(0, copy.byteLength));
  const ints = new Int16Array(copy.buffer);
  const out = new Float32Array(ints.length);
  for (let index = 0; index < ints.length; index += 1) out[index] = ints[index]! / 32768;
  return out;
}

export interface Stats {
  chunks: number;
  queuedMs: number;
  fps: number;
  latencyMs: number | null;
}

export const EMPTY_STATS: Stats = { chunks: 0, queuedMs: 0, fps: 0, latencyMs: null };

// ---------------------------------------------------------------------------
// Playback shared by the photo and worker renderers
// ---------------------------------------------------------------------------

/**
 * Feeds the frames the window shows to the "JBWhisper Avatar" system camera.
 * Never queues: while one frame is on its way the next is skipped, so a slow
 * moment can only cost a repeated frame in the camera, never a growing delay.
 */
export class CameraFeed {
  enabled = false;
  private busy = false;
  private lastCanvas = 0;

  sendJpeg(jpeg: Uint8Array): void {
    if (!this.enabled || this.busy) return;
    this.busy = true;
    void avatarApi
      .cameraFrame(jpeg)
      .catch(() => undefined)
      .finally(() => {
        this.busy = false;
      });
  }

  /** A canvas, at most ~30 times a second. */
  sendCanvas(canvas: HTMLCanvasElement): void {
    const now = performance.now();
    if (!this.enabled || this.busy || now - this.lastCanvas < 33) return;
    this.lastCanvas = now;
    this.busy = true;
    canvas.toBlob(
      (blob) => {
        if (!blob) {
          this.busy = false;
          return;
        }
        void blob
          .arrayBuffer()
          .then((buffer) => avatarApi.cameraFrame(new Uint8Array(buffer)))
          .catch(() => undefined)
          .finally(() => {
            this.busy = false;
          });
      },
      'image/jpeg',
      0.9,
    );
  }
}

/** The one feed of this window (its renderers come and go with the settings). */
export const cameraFeed = new CameraFeed();

/** Below this loudness a GPT-Live chunk is silence (it streams silence too). */
const SPEECH_LEVEL = 0.01;

/** Whether a chunk of GPT-Live audio is only its streamed silence. */
export function isSilence(samples: Samples): boolean {
  return rms(samples) < SPEECH_LEVEL;
}

/**
 * Test hook: told when an answer is held and when its audio is scheduled to
 * start (AudioContext time). Unset in the app.
 */
export let PLAYBACK_OBSERVER: {
  held: (at: number) => void;
  released: (at: number) => void;
  /** A video frame reached the screen at `t` (performance clock). */
  shown?: (t: number, frame: CanvasImageSource) => void;
  /** The voice's total slip since the answer started changed. */
  slipped?: (seconds: number) => void;
  /** Simli: how late the canvas now shows the video, in ms. */
  videoDelay?: (ms: number) => void;
  /** Worker: a speech frame was shown at `shownAt`; the voice reaches its sample at `dueAt`. */
  frameShown?: (shownAt: number, dueAt: number) => void;
  /** The voice was held for `ms` to let a stalled face catch up. */
  paused?: (ms: number) => void;
  /** Worker: the network stalled and a kept idle frame was shown at `t`. */
  idleFilled?: (t: number) => void;
  /** Simli: one re-alignment measurement (voice minus face, ms). */
  measured?: (offsetMs: number, correlation: number) => void;
} | null = null;

export function observePlayback(observer: typeof PLAYBACK_OBSERVER): void {
  PLAYBACK_OBSERVER = observer;
}

/** Every open audio context, so one click can unlock them all. */
const CONTEXTS = new Set<AudioContext>();

/** WebView2 may hold audio until the window is clicked once. */
export function anySuspended(): boolean {
  for (const context of CONTEXTS) if (context.state === 'suspended') return true;
  return false;
}

export function resumeAll(): void {
  for (const context of CONTEXTS) void context.resume();
}

/**
 * Gapless playback of GPT-Live's own audio, with an analyser on the output.
 *
 * The voice is always GPT-Live's real audio, unchanged; a provider only ever
 * gets it as the reference for its video. With a sync gate the first audio of
 * each answer is held until the provider shows the matching video
 * (`release`), then the whole answer plays from its first sample, so voice and
 * face start together. A fallback timer releases it anyway, so the voice is
 * never lost when a provider stays silent.
 */
export class VoicePlayer {
  readonly context = new AudioContext();
  readonly analyser: AnalyserNode;
  private next = 0;
  /**
   * When the last scheduled chunk with speech in it ends (AudioContext clock).
   * GPT-Live streams silence between answers without end; scheduled behind an
   * answer it kept `next` ahead of the clock for good, and the backend's echo
   * guard, told the voice never ended, dropped every question (2026-11-23).
   */
  private voicedEnd = 0;
  /** Every scheduled buffer with its start time (AudioContext clock). */
  private sources = new Map<AudioBufferSourceNode, { buffer: AudioBuffer; start: number }>();
  private held: { samples: Samples; rate: number }[] = [];
  private fallback: number | undefined;
  /** True while an answer's first audio waits for its video. */
  gated = false;
  /** The opener ("Hmm") is sounding until here (AudioContext clock). */
  private openerEnd = 0;
  /** An opener was said: the next answer is held and follows it. */
  private openerPending = false;
  /**
   * Seconds of silence the player had to insert since the answer started
   * (GPT-Live chunks that arrived after the previous one had finished). The
   * voice is that much later than its own timeline, so video shown by
   * timestamp adds it too.
   */
  slipSeconds = 0;
  private reportedAt = 0;

  constructor(
    private readonly gate: {
      /** A new answer began and is being held. */
      onHold: () => void;
      /** How long to wait for the video before playing anyway, in ms. */
      fallbackMs: () => number;
      /**
       * The held answer starts to sound at `startPerf` (performance clock),
       * whatever released it: its first frame, or the fallback timer.
       */
      onRelease?: (startPerf: number) => void;
    } | null = null,
  ) {
    this.analyser = this.context.createAnalyser();
    this.analyser.fftSize = 1024;
    this.analyser.connect(this.context.destination);
    CONTEXTS.add(this.context);
  }

  push(samples: Samples, rate: number): void {
    if (this.context.state === 'suspended') void this.context.resume();
    if (this.gated) {
      this.held.push({ samples, rate });
    } else if (this.gate && (!this.speaking() || this.openerPending)) {
      // GPT-Live streams silence between answers. Silence while nothing plays
      // is not played (the provider still gets it, so its video stays real
      // time); an answer begins with its first spoken chunk.
      if (rms(samples) < SPEECH_LEVEL) {
        this.report(false);
        return;
      }
      // A new answer: hold it until its video is there.
      this.openerPending = false;
      this.gated = true;
      PLAYBACK_OBSERVER?.held(this.context.currentTime);
      this.held.push({ samples, rate });
      this.gate.onHold();
      this.fallback = window.setTimeout(() => this.release(), this.gate.fallbackMs());
    } else {
      this.schedule(samples, rate, this.context.currentTime + 0.03);
    }
    this.report(false);
  }

  /**
   * Tell the backend how long the voice still lasts (held audio included,
   * plus the longest it may still wait), so its echo guard keeps the
   * interviewer's capture closed exactly while Agent 02 is heard.
   */
  private report(now: boolean): void {
    const time = performance.now();
    if (!now && time - this.reportedAt < 100) return;
    this.reportedAt = time;
    const waiting = this.gated && this.gate ? this.gate.fallbackMs() : 0;
    void avatarApi.voiceRemaining(Math.round(this.voicedMs() + waiting)).catch(() => undefined);
  }

  /**
   * The video for the held answer is on screen (or will be in `leadSeconds`):
   * play the answer from its start. Returns when its first sample will be
   * heard, on the `performance.now()` clock, or null when nothing was held.
   */
  release(leadSeconds = 0): number | null {
    window.clearTimeout(this.fallback);
    if (!this.gated) return null;
    this.gated = false;
    this.slipSeconds = 0;
    const now = this.context.currentTime;
    // After an opener, the answer starts where the opener ends.
    const at = Math.max(now + Math.max(0.01, leadSeconds), this.openerEnd);
    PLAYBACK_OBSERVER?.released(at);
    this.next = 0;
    for (const chunk of this.held.splice(0)) this.schedule(chunk.samples, chunk.rate, at);
    this.report(true);
    const output = (this.context.outputLatency || 0) + (this.context.baseLatency || 0);
    const startPerf = performance.now() + (at - now + output) * 1000;
    this.gate?.onRelease?.(startPerf);
    return startPerf;
  }

  private schedule(samples: Samples, rate: number, earliest: number): void {
    const buffer = this.context.createBuffer(1, samples.length, rate);
    buffer.copyToChannel(samples, 0);
    const source = this.context.createBufferSource();
    source.buffer = buffer;
    source.connect(this.analyser);
    const start = Math.max(earliest, this.next);
    // A chunk that came after the previous one ended leaves a gap.
    if (this.next > 0 && start > this.next) {
      this.slipSeconds += start - this.next;
      PLAYBACK_OBSERVER?.slipped?.(this.slipSeconds);
    }
    source.start(start);
    this.next = start + buffer.duration;
    if (rms(samples) >= SPEECH_LEVEL) this.voicedEnd = Math.max(this.voicedEnd, this.next);
    this.track(source, buffer, start);
  }

  /** How long speech is still to be heard: held audio plus scheduled speech. */
  voicedMs(): number {
    const held = this.held.reduce((sum, chunk) => sum + chunk.samples.length / chunk.rate, 0);
    return Math.max(0, (this.voicedEnd - this.context.currentTime) * 1000) + held * 1000;
  }

  queuedMs(): number {
    const held = this.held.reduce((sum, chunk) => sum + chunk.samples.length / chunk.rate, 0);
    return Math.max(0, (this.next - this.context.currentTime + held) * 1000);
  }

  speaking(): boolean {
    return this.gated || this.next > this.context.currentTime;
  }

  /**
   * Hold the voice for `ms`: the audio clock stops, every scheduled sample
   * keeps its place and continues afterwards. Used when the face fell behind
   * (a provider stall): nothing of GPT-Live's audio is cut or altered.
   */
  pause(ms: number): void {
    // Not by suspending the context: that would also stop the echo meter
    // living on it. Every queued buffer is rescheduled `ms` later; the one
    // playing now continues from the exact sample it stopped at.
    const now = this.context.currentTime;
    const resumeAt = now + ms / 1000;
    const queued = [...this.sources.entries()];
    this.sources.clear();
    for (const [source, { buffer, start }] of queued) {
      const end = start + buffer.duration;
      if (end <= now) continue;
      source.onended = null;
      try {
        source.stop();
      } catch {
        // Already ended.
      }
      const offset = Math.max(0, now - start);
      const replacement = this.context.createBufferSource();
      replacement.buffer = buffer;
      replacement.connect(this.analyser);
      const at = offset > 0 ? resumeAt : start + ms / 1000;
      replacement.start(at, offset);
      this.track(replacement, buffer, at - offset);
    }
    if (this.next > now) this.next += ms / 1000;
    if (this.voicedEnd > now) this.voicedEnd += ms / 1000;
    this.report(true);
    PLAYBACK_OBSERVER?.paused?.(ms);
  }

  private track(source: AudioBufferSourceNode, buffer: AudioBuffer, start: number): void {
    this.sources.set(source, { buffer, start });
    source.onended = () => this.sources.delete(source);
  }

  /**
   * Say the opener at once, unless an answer already sounds or waits. The
   * next answer is held for its video as always and starts after it.
   */
  playOpener(samples: Samples, rate: number): boolean {
    if (this.gated || this.next > this.context.currentTime + 0.05) return false;
    if (this.context.state === 'suspended') void this.context.resume();
    this.next = 0;
    this.schedule(samples, rate, this.context.currentTime + 0.02);
    this.openerEnd = this.next;
    this.openerPending = Boolean(this.gate);
    this.report(true);
    return true;
  }

  interrupt(): void {
    this.openerEnd = 0;
    this.openerPending = false;
    window.clearTimeout(this.fallback);
    this.held = [];
    this.gated = false;
    for (const source of this.sources.keys()) {
      try {
        source.stop();
      } catch {
        // Already ended.
      }
    }
    this.sources.clear();
    this.next = 0;
    this.voicedEnd = 0;
    this.report(true);
  }

  level(): number {
    const data = new Float32Array(this.analyser.fftSize);
    this.analyser.getFloatTimeDomainData(data);
    return rms(data);
  }

  close(): void {
    this.interrupt();
    CONTEXTS.delete(this.context);
    void this.context.close();
  }
}

// ---------------------------------------------------------------------------
// Photo puppet
// ---------------------------------------------------------------------------

export function startPhoto(
  canvas: HTMLCanvasElement,
  photo: HTMLImageElement | null,
  mouth: { x: number; y: number },
  onStats: (update: Partial<Stats>) => void,
  onSpeaking: (speaking: boolean) => void,
): Renderer {
  const player = new VoicePlayer();
  const context = canvas.getContext('2d');
  let open = 0;
  let frame = 0;
  let frames = 0;
  let fpsAt = performance.now();
  let blinkUntil = 0;
  let nextBlink = performance.now() + 2500;
  let wasSpeaking = false;
  let running = true;

  const draw = (time: number) => {
    if (!running || !context) return;
    const width = canvas.width;
    const height = canvas.height;
    open = smoothMouth(open, mouthOpenness(player.level()));
    const speaking = player.speaking();
    if (speaking !== wasSpeaking) {
      wasSpeaking = speaking;
      onSpeaking(speaking);
    }
    if (time > nextBlink) {
      blinkUntil = time + 140;
      nextBlink = time + 2500 + Math.random() * 3500;
    }
    const blinking = time < blinkUntil;
    // Breathing and a slow sway, so the face is never a still.
    const breathe = 1 + Math.sin(time / 1600) * 0.006;
    const sway = Math.sin(time / 2300) * 0.008 + (speaking ? Math.sin(time / 380) * 0.006 : 0);

    context.save();
    context.fillStyle = '#10151c';
    context.fillRect(0, 0, width, height);
    context.translate(width / 2, height / 2);
    context.rotate(sway);
    context.scale(breathe, breathe);
    context.translate(-width / 2, -height / 2);

    if (photo) {
      drawPhoto(context, photo, width, height, mouth, open);
    } else {
      drawFace(context, width, height, open, blinking);
    }
    context.restore();
    cameraFeed.sendCanvas(canvas);

    frames += 1;
    if (time - fpsAt >= 1000) {
      onStats({ fps: frames, queuedMs: Math.round(player.queuedMs()) });
      frames = 0;
      fpsAt = time;
    }
    frame = requestAnimationFrame(draw);
  };
  frame = requestAnimationFrame(draw);

  return {
    push: (samples, rate) => player.push(samples, rate),
    interrupt: () => player.interrupt(),
    opener: (samples, rate) => {
      if (player.speaking()) player.interrupt();
      player.playOpener(samples, rate);
    },
    busy: () => player.speaking(),
    close: () => {
      running = false;
      cancelAnimationFrame(frame);
      player.close();
    },
  };
}

/**
 * The portrait, cover-fitted, with a jaw drop: everything below the mouth
 * line slides down by the openness and the gap is the mouth's inside.
 */
function drawPhoto(
  context: CanvasRenderingContext2D,
  photo: HTMLImageElement,
  width: number,
  height: number,
  mouth: { x: number; y: number },
  open: number,
): void {
  const scale = Math.max(width / photo.naturalWidth, height / photo.naturalHeight);
  const drawWidth = photo.naturalWidth * scale;
  const drawHeight = photo.naturalHeight * scale;
  const left = (width - drawWidth) / 2;
  const top = (height - drawHeight) / 2;
  context.drawImage(photo, left, top, drawWidth, drawHeight);
  if (open < 0.02) return;

  const mouthX = left + mouth.x * drawWidth;
  const mouthY = top + mouth.y * drawHeight;
  const mouthWidth = drawWidth * 0.13;
  const drop = open * drawHeight * 0.028;
  const jawHeight = drawHeight * 0.14;

  // Mouth inside.
  context.fillStyle = 'rgba(40, 12, 14, 0.92)';
  context.beginPath();
  context.ellipse(mouthX, mouthY + drop / 2, mouthWidth / 2, Math.max(1, drop / 2 + 1), 0, 0, Math.PI * 2);
  context.fill();

  // Jaw: the strip under the mouth line, moved down, feathered at the sides.
  const sourceX = mouthX - mouthWidth;
  const sx = (sourceX - left) / scale;
  const sy = (mouthY - top) / scale;
  const sw = (mouthWidth * 2) / scale;
  const sh = jawHeight / scale;
  context.save();
  context.beginPath();
  context.ellipse(mouthX, mouthY + drop + jawHeight / 2, mouthWidth, jawHeight / 2 + 2, 0, 0, Math.PI * 2);
  context.clip();
  context.drawImage(photo, sx, sy, sw, sh, sourceX, mouthY + drop, mouthWidth * 2, jawHeight);
  context.restore();
}

/** Without a portrait: a plain drawn face, so the pipeline can be tested. */
function drawFace(
  context: CanvasRenderingContext2D,
  width: number,
  height: number,
  open: number,
  blinking: boolean,
): void {
  const cx = width / 2;
  const cy = height / 2;
  const r = Math.min(width, height) * 0.32;
  context.fillStyle = '#e9c7a8';
  context.beginPath();
  context.ellipse(cx, cy, r * 0.82, r, 0, 0, Math.PI * 2);
  context.fill();
  context.fillStyle = '#2b2f36';
  for (const side of [-1, 1]) {
    const ex = cx + side * r * 0.32;
    const ey = cy - r * 0.2;
    context.beginPath();
    if (blinking) {
      context.fillRect(ex - r * 0.1, ey - 1, r * 0.2, 3);
    } else {
      context.ellipse(ex, ey, r * 0.07, r * 0.09, 0, 0, Math.PI * 2);
      context.fill();
    }
  }
  context.fillStyle = '#7a2a2e';
  context.beginPath();
  context.ellipse(cx, cy + r * 0.45, r * 0.22, Math.max(2, r * 0.18 * open), 0, 0, Math.PI * 2);
  context.fill();
}

// ---------------------------------------------------------------------------
// Simli
// ---------------------------------------------------------------------------

/**
 * The longest GPT-Live's voice waits for Simli's face before playing anyway.
 * Simli usually signals within a second; past this something is wrong and the
 * answer must still be heard.
 */
export const SIMLI_MAX_WAIT_MS = 2500;

/**
 * Simli's usual time from an answer's first audio to its face speaking,
 * including the paced timeline's buffer: measured 1.0-1.4 s. The fallback
 * waits this plus 300 ms on the first answer, then the learned value.
 */
const SIMLI_FIRST_ESTIMATE_MS = 1600;

/**
 * GPT-Live audio kept in hand on the Simli path, like the worker's: GPT-Live
 * sometimes delivers a chunk a few hundred ms late, and Simli's own buffer
 * rides that out while a voice with no buffer would fall behind its face.
 * The video is shown this much later too.
 */
export const SIMLI_JITTER_SECONDS = 0.06;

/** The paced timeline's start buffer and the delay it may build before winning it back. */
export const SIMLI_TIMELINE_BUFFER_MS = 100;
const SIMLI_TIMELINE_SLACK_MS = 150;

/** Simli renders 16 kHz audio into video; it never speaks for us. */
export async function startSimli(
  video: HTMLVideoElement,
  screen: HTMLCanvasElement,
  onState: (state: AvatarState, detail?: string) => void,
  onStats: (update: Partial<Stats>) => void,
  onSpeaking: (speaking: boolean) => void,
  maxWaitMs: number,
  getSession: () => Promise<SimliSession> = () => avatarApi.simliSession(),
): Promise<Renderer> {
  const session = await getSession();
  const url = new URL('wss://api.simli.ai/compose/webrtc/p2p');
  url.searchParams.set('session_token', session.sessionToken);
  url.searchParams.set('enableSFU', 'true');
  const ws = new WebSocket(url);
  const pc = new RTCPeerConnection({ iceServers: session.iceServers });
  // Simli's audio track is received (its protocol wants the transceiver) but
  // never played: the voice is GPT-Live's own, played by this window in sync.
  pc.addTransceiver('audio', { direction: 'recvonly' });
  const videoTransceiver = pc.addTransceiver('video', { direction: 'recvonly' });
  // Lowest latency: ask WebRTC to keep as little video buffered as it can.
  const receiver = videoTransceiver.receiver as RTCRtpReceiver & {
    jitterBufferTarget?: number | null;
    playoutDelayHint?: number;
  };
  try {
    receiver.jitterBufferTarget = 0;
  } catch {
    try {
      receiver.playoutDelayHint = 0;
    } catch {
      // Not supported: the browser's default buffering.
    }
  }
  // Simli's returned audio is our GPT-Live audio, played out by WebRTC in
  // lip sync with its video. It is never heard: it is only the clock that
  // says when the face on screen starts speaking.
  let echo: AnalyserNode | null = null;
  let echoElement: HTMLAudioElement | null = null;
  pc.addEventListener('track', (event) => {
    const stream = event.streams[0];
    if (!stream) return;
    if (event.track.kind === 'video') {
      video.srcObject = stream;
      return;
    }
    // Chromium only feeds a remote track to WebAudio while a media element
    // plays it; muted, so nothing of Simli's is ever audible.
    echoElement = new Audio();
    echoElement.muted = true;
    echoElement.srcObject = stream;
    void echoElement.play().catch(() => undefined);
    echo = player.context.createAnalyser();
    echo.fftSize = 256;
    player.context.createMediaStreamSource(new MediaStream([event.track])).connect(echo);
  });

  const latency = new VideoLatency(SIMLI_FIRST_ESTIMATE_MS, maxWaitMs);
  let heldAt = 0;
  const player = new VoicePlayer({
    onHold: () => {
      heldAt = performance.now();
    },
    fallbackMs: () => latency.fallbackMs(),
  });

  let started = false;
  const pending: Uint8Array[] = [];
  let closed = false;

  ws.addEventListener('message', (message: MessageEvent<string>) => {
    const data = message.data;
    if (typeof data !== 'string') return;
    if (data.startsWith('{')) {
      const parsed = JSON.parse(data) as { type?: string; sdp?: string };
      if (parsed.type === 'answer' && parsed.sdp) {
        void pc.setRemoteDescription({ type: 'answer', sdp: parsed.sdp });
      }
    } else if (data === 'START') {
      started = true;
      onState('idle');
      for (const chunk of pending.splice(0)) ws.send(chunk);
    } else if (data === 'SPEAK') {
      // Simli has started rendering speech. Measured: its video reaches the
      // screen ~0.4 s later, so this is not the moment to start the voice;
      // the echo below is.
      onSpeaking(true);
    } else if (data === 'SILENT') {
      onSpeaking(player.speaking());
    } else if (data === 'STOP') {
      onState('error', 'Simli ended the session');
    } else if (/^(ERROR|RATE LIMIT|STOP REASON|CLIENT NOT CONNECTED)/.test(data)) {
      onState('error', data);
    }
  });
  ws.addEventListener('close', () => {
    if (!closed) onState('error', 'Simli disconnected');
  });

  // The video buffer, measured once a second for the release lead.
  interface InboundVideo {
    type?: string;
    kind?: string;
    jitterBufferDelay?: number;
    jitterBufferEmittedCount?: number;
    framesPerSecond?: number;
  }
  // Simli's video, shown on the canvas exactly as late as GPT-Live's voice
  // reaches the speaker after the echo: the jitter buffer, the audio device's
  // own latency, and any gap a late GPT-Live chunk forced into the voice.
  // Echo and video are in lip sync, so face and voice reach the person
  // together.
  const outputMs = () =>
    ((player.context.outputLatency || 0) + (player.context.baseLatency || 0)) * 1000;
  /** Where the delay starts for each answer: what the release schedules. */
  const startDelayMs = () => SIMLI_JITTER_SECONDS * 1000 + outputMs();
  let videoDelayMs = startDelayMs();
  const presentDelayMs = () => videoDelayMs;
  const pendingFrames: { due: number; bitmap: ImageBitmap }[] = [];
  let videoClosed = false;
  const onVideoFrame = (_now: number, meta: VideoFrameCallbackMetadata) => {
    if (videoClosed) return;
    const due = meta.expectedDisplayTime + presentDelayMs();
    void createImageBitmap(video)
      .then((bitmap) => {
        if (videoClosed) bitmap.close();
        else pendingFrames.push({ due, bitmap });
      })
      .catch(() => undefined);
    video.requestVideoFrameCallback(onVideoFrame);
  };
  video.requestVideoFrameCallback(onVideoFrame);
  const screenContext = screen.getContext('2d');
  let drawLoop = 0;
  const draw = (now: number) => {
    if (videoClosed) return;
    let latest: { due: number; bitmap: ImageBitmap } | undefined;
    while (pendingFrames.length && pendingFrames[0]!.due <= now + 8) {
      latest?.bitmap.close();
      latest = pendingFrames.shift();
    }
    if (latest && screenContext) {
      if (screen.width !== latest.bitmap.width) screen.width = latest.bitmap.width;
      if (screen.height !== latest.bitmap.height) screen.height = latest.bitmap.height;
      screenContext.drawImage(latest.bitmap, 0, 0);
      cameraFeed.sendCanvas(screen);
      PLAYBACK_OBSERVER?.shown?.(now, latest.bitmap);
      latest.bitmap.close();
    }
    drawLoop = requestAnimationFrame(draw);
  };
  drawLoop = requestAnimationFrame(draw);

  // The voice starts the moment Simli's lip-synced echo turns to speech: that
  // is when its mouth moves on screen.
  const echoData = new Float32Array(256);
  const echoTimer = window.setInterval(() => {
    if (!player.gated || !echo) return;
    echo.getFloatTimeDomainData(echoData);
    if (rms(echoData) < SPEECH_LEVEL) return;
    latency.observe(performance.now() - heldAt);
    player.release(SIMLI_JITTER_SECONDS);
    videoDelayMs = startDelayMs();
    PLAYBACK_OBSERVER?.videoDelay?.(videoDelayMs);
    onStats({ latencyMs: latency.value });
  }, 5);

  // One paced timeline feeds Simli and the voice with the same blocks, so a
  // late GPT-Live chunk delays both alike and Simli gets steady real-time
  // input with nothing to catch up on.
  const timeline = new PacedTimeline(24000, SIMLI_TIMELINE_BUFFER_MS, SIMLI_TIMELINE_SLACK_MS);
  const pacer = window.setInterval(() => {
    const block = timeline.pull(performance.now());
    if (!block) return;
    // The reference goes to Simli at once; the voice waits for its face.
    const bytes = encodePcm16(resample(block, 24000, 16000));
    if (started && ws.readyState === WebSocket.OPEN) ws.send(bytes);
    else pending.push(bytes);
    player.push(block, 24000);
  }, 10);

  // Simli keeps its own timeline short (it trims silence to stay low-latency),
  // so its face drifts ahead of GPT-Live's voice over an answer — measured
  // ~300 ms after four seconds. Twice a second the last two seconds of the
  // real voice (as heard) are matched against Simli's echo (as its video is
  // timed), and the canvas delay follows the measured offset, at most 40 ms a
  // step so the face never jumps. The voice itself is never touched.
  const GRID_MS = 10;
  const voiceGrid = new Map<number, number>();
  const echoGrid = new Map<number, number>();
  const levelData = new Float32Array(256);
  const meter = (analyser: AnalyserNode) => {
    analyser.getFloatTimeDomainData(levelData);
    return rms(levelData);
  };
  const envelopeTimer = window.setInterval(() => {
    if (!echo) return;
    const now = performance.now();
    // The voice is heard after the device latency; the echo is where Simli's
    // video stands now.
    voiceGrid.set(Math.round((now + outputMs()) / GRID_MS), meter(player.analyser));
    echoGrid.set(Math.round(now / GRID_MS), meter(echo));
    const oldest = Math.round((now - 4000) / GRID_MS);
    for (const grid of [voiceGrid, echoGrid]) {
      for (const slot of grid.keys()) {
        if (slot < oldest) grid.delete(slot);
        else break;
      }
    }
  }, GRID_MS);
  let quietUntil = 0;
  // The previous confident measurement: nothing is corrected on one alone.
  let previous: number | null = null;
  // A voice pause waiting for the next quiet moment, so it falls between words.
  let pendingHold: { ms: number; since: number } | null = null;
  const realignTimer = window.setInterval(() => {
    const now = performance.now();
    if (pendingHold) {
      const quiet = meter(player.analyser) < SPEECH_LEVEL;
      if (quiet || now - pendingHold.since > 1000) {
        player.pause(pendingHold.ms);
        videoDelayMs = startDelayMs();
        PLAYBACK_OBSERVER?.videoDelay?.(videoDelayMs);
        // The windows still hold the stall; let them pass.
        quietUntil = now + pendingHold.ms + 1600 + 400;
        pendingHold = null;
      }
      return;
    }
    if (player.gated || !player.speaking()) return;
    // The echo window ends 400 ms back, so the voice window (heard time,
    // known up to now + the device latency) covers lags from -1 s (the face
    // fell behind) to +400 ms (the face is early).
    const echoEnd = Math.round((now - 400) / GRID_MS);
    const echoStart = echoEnd - 1200 / GRID_MS;
    const read = (grid: Map<number, number>, from: number, to: number) => {
      const values: number[] = [];
      let last = 0;
      for (let slot = from; slot < to; slot += 1) {
        last = grid.get(slot) ?? last;
        values.push(last);
      }
      return values;
    };
    const echoWindow = read(echoGrid, echoStart, echoEnd);
    const voiceWindow = read(voiceGrid, echoStart - 100, echoEnd + 40);
    // Index lag 100 is "aligned": the voice window starts 100 slots earlier.
    const found = envelopeLag(voiceWindow, echoWindow, 0, 140);
    if (found) PLAYBACK_OBSERVER?.measured?.((found.lag - 100) * GRID_MS, found.correlation);
    if (!found || found.correlation < 0.65 || now < quietUntil) {
      previous = null;
      return;
    }
    const target = (found.lag - 100) * GRID_MS;
    // Two measurements in a row must agree before anything changes.
    const confirmed = previous !== null && Math.abs(previous - target) <= 80;
    previous = target;
    if (!confirmed) return;
    previous = null;
    if (target < -100) {
      // Simli stalled and its face is behind the voice. A late face cannot be
      // shown earlier, so the voice waits for it — exactly the stall plus the
      // small delay the canvas normally keeps — at the next quiet moment.
      pendingHold = { ms: -target + startDelayMs(), since: now };
      return;
    }
    if (Math.abs(target - videoDelayMs) <= 60) return;
    videoDelayMs = Math.max(0, target);
    PLAYBACK_OBSERVER?.videoDelay?.(videoDelayMs);
    quietUntil = now + 1600;
  }, 250);

  const statsTimer = window.setInterval(() => {
    void receiver.getStats().then((report) => {
      report.forEach((entry: InboundVideo) => {
        if (entry.type === 'inbound-rtp' && entry.kind === 'video' && entry.jitterBufferEmittedCount) {
          onStats({
            fps: Math.round(entry.framesPerSecond ?? 0),
            queuedMs: Math.round(player.queuedMs()),
          });
        }
      });
    });
  }, 1000);

  await pc.setLocalDescription(await pc.createOffer());
  // Simli takes no trickled candidates: wait for gathering, at most 2 s.
  await new Promise<void>((resolve) => {
    if (pc.iceGatheringState === 'complete') return resolve();
    const timer = setTimeout(resolve, 2000);
    pc.addEventListener('icegatheringstatechange', () => {
      if (pc.iceGatheringState === 'complete') {
        clearTimeout(timer);
        resolve();
      }
    });
  });
  await new Promise<void>((resolve, reject) => {
    if (ws.readyState === WebSocket.OPEN) return resolve();
    ws.addEventListener('open', () => resolve(), { once: true });
    ws.addEventListener('error', () => reject(new Error('Simli WebSocket failed')), { once: true });
  });
  const local = pc.localDescription;
  if (local) ws.send(JSON.stringify({ type: local.type, sdp: local.sdp }));

  return {
    push: (samples, rate) => {
      timeline.push(resample(samples, rate, 24000), performance.now());
    },
    busy: () => player.speaking(),
    interrupt: () => {
      pending.length = 0;
      timeline.clear();
      player.interrupt();
      if (ws.readyState === WebSocket.OPEN) ws.send('SKIP');
    },
    close: () => {
      closed = true;
      window.clearInterval(statsTimer);
      window.clearInterval(echoTimer);
      window.clearInterval(pacer);
      window.clearInterval(envelopeTimer);
      window.clearInterval(realignTimer);
      videoClosed = true;
      cancelAnimationFrame(drawLoop);
      for (const frame of pendingFrames.splice(0)) frame.bitmap.close();
      if (echoElement) echoElement.srcObject = null;
      try {
        if (ws.readyState === WebSocket.OPEN) ws.send('DONE');
      } catch {
        // Closing anyway.
      }
      ws.close();
      pc.close();
      player.close();
    },
  };
}

// ---------------------------------------------------------------------------
// Worker (mock / MuseTalk)
// ---------------------------------------------------------------------------

/**
 * How much GPT-Live audio the worker path keeps in hand before the voice
 * starts. GPT-Live sometimes delivers a chunk a few hundred ms late; without a
 * little buffer that is a stutter in the voice. The first frame is held just as
 * long, so face and voice still start together.
 */
export const WORKER_JITTER_SECONDS = 0.1;

/**
 * The idle face is shown when no speech frame was on screen for this long
 * (two frames at 20 fps, so one late frame does not flash the quiet face) ...
 */
export const IDLE_AFTER_SPEECH_MS = 100;
/** ... and none is due within this long. */
export const IDLE_GUARD_MS = 75;

/**
 * Idle frames carry IDLE_FLAG + their place in the worker's idle cycle. The
 * window keeps every one, and when the network stalls (from Kaggle ~0.5 s
 * every 10-20 s, 2026-11-24) it goes on showing the cycle by itself - the
 * worker's idle clock is wall time, so its next frame continues in step.
 */
export const WORKER_IDLE_FLAG = 2 ** 52;

/** The most extra lead the worker path adds to keep every frame on time. */
export const WORKER_MAX_EXTRA_LEAD_MS = 1500;

export async function startWorker(
  workerUrl: string,
  maxWaitMs: number,
  image: HTMLImageElement,
  onState: (state: AvatarState, detail?: string) => void,
  onStats: (update: Partial<Stats>) => void,
  onSpeaking: (speaking: boolean) => void,
  enhance: { on: boolean; parts: EnhanceParts } | null = null,
  onEnhance: (state: EnhanceState) => void = () => undefined,
  ownVoice: { on: boolean; samples: VoiceSample[] } | null = null,
  onVoiceState: (state: VoiceState) => void = () => undefined,
): Promise<Renderer> {
  // A remote worker (a Kaggle GPU through a tunnel) takes ~0.8 s to its first
  // frame (measured 2026-11-20); start from 1.2 s and learn.
  const latency = new VideoLatency(1200, Math.max(2500, maxWaitMs));
  let firstFrameSeen = true;
  // Speech frames waiting for the voice to reach them.
  const queue: { sample: number; url: string; jpeg: Uint8Array }[] = [];
  // The 16 kHz offset where the held answer starts, and when it was held.
  let heldSample = 0;
  let heldAt = 0;
  let sent = 0;
  // Once released: sample `anchorSample` is heard at `anchorTime` (perf clock).
  let anchorSample = 0;
  let anchorTime = 0;
  let anchored = false;
  // When a speech frame was last put on screen. The idle face fills every
  // moment no speech frame is due: the hold at an answer's start (waiting for
  // the video, the jitter and the lead used to freeze the picture 1-2 s),
  // pauses the worker does not render, and the end of an answer. The worker
  // keeps idle and speech on one clock, so the switch never jumps.
  let lastSpeechShownAt = Number.NEGATIVE_INFINITY;
  // Tells the worker where an answer starts and when its first frame will
  // show, so that frame continues the idle motion (no jump at the switch).
  let announce: ((sample: number, leadMs: number) => void) | null = null;
  // Own voice: the speech comes from the worker with the 16 kHz offset its
  // frames carry. While it is being pushed, an answer that starts holds at
  // that offset, and the worker - which made the speech - already knows where
  // the answer starts (no announcement).
  let voiceOffset: number | null = null;
  const drop = () => {
    for (const frame of queue.splice(0)) URL.revokeObjectURL(frame.url);
  };
  // How late this answer's frames were shown (ms), and the extra lead the
  // next answer gets so its frames arrive before the voice reaches them.
  // Frames that arrive late are all due at once and only the newest can be
  // shown - the picture drops to a few frames a second (seen live: ~5 fps).
  let lateness: number[] = [];
  // Low latency first (2026-11-24: a 600 ms start and a 1.5 s cap made the
  // voice 1.5-1.8 s later than GPT-Live spoke); late frames still raise it.
  let extraLeadMs = 300;
  const learnLead = () => {
    if (lateness.length < 5) return;
    const sorted = [...lateness].sort((x, y) => x - y);
    // p90 again (2026-11-25): with p75 and a 300 ms cap the lead could not
    // grow to what real-time audio needs, frames came late and were skipped -
    // the lips moved at ~10 fps. Network stalls are now covered by the mirror
    // connection, so they no longer push the lead up.
    const p90 = sorted[Math.floor(sorted.length * 0.9)] ?? 0;
    // Late frames raise the lead by what was missing; on-time answers bring
    // it down slowly, towards the least the worker needs.
    extraLeadMs = p90 > 20 ? Math.min(WORKER_MAX_EXTRA_LEAD_MS, extraLeadMs + p90) : Math.max(0, extraLeadMs - 50);
    lateness = [];
  };
  const player = new VoicePlayer({
    onHold: () => {
      learnLead();
      heldSample = voiceOffset ?? sent;
      heldAt = performance.now();
      anchored = false;
      firstFrameSeen = false;
      drop();
      if (voiceOffset !== null) return;
      // Its first frame shows after the worker's latency, the jitter buffer
      // and the learned lead - the same sum the release below uses.
      announce?.(heldSample, latency.value + WORKER_JITTER_SECONDS * 1000 + extraLeadMs);
    },
    fallbackMs: () => latency.fallbackMs() + extraLeadMs,
    // Whatever started the voice (the first frame, or the fallback when the
    // worker was slow), every frame of the answer is shown when the voice
    // reaches its sample. A fallback release used to leave the answer
    // unanchored, and all its frames were dropped: only the idle face moved.
    onRelease: (startPerf) => {
      anchorSample = heldSample;
      anchorTime = startPerf;
      anchored = true;
      onStats({ latencyMs: Math.round(startPerf - heldAt) });
    },
  });
  const ws = new WebSocket(workerUrl);
  ws.binaryType = 'arraybuffer';
  let shown: string | null = null;
  let shownAt = 0;
  // The idle cycle, kept: position -> frame (never revoked while running).
  const idleCache = new Map<number, { url: string; jpeg: Uint8Array }>();
  const cachedUrls = new Set<string>();
  let idleCycle = 0;
  let workerFps = 20;
  let lastIdle: { pos: number; at: number } | null = null;
  let filledPos = -1;
  let frames = 0;
  let fpsAt = performance.now();
  let closed = false;
  let wasSpeaking = false;

  const show = (url: string, jpeg: Uint8Array) => {
    image.src = url;
    cameraFeed.sendJpeg(jpeg);
    if (shown && shown !== url && !cachedUrls.has(shown)) URL.revokeObjectURL(shown);
    shown = url;
    shownAt = performance.now();
    frames += 1;
  };
  /** When the voice reaches 16 kHz sample `sample`, on the perf clock. */
  const due = (sample: number) =>
    anchorTime + ((sample - anchorSample) / 16000 + player.slipSeconds) * 1000;

  // Each frame shows when the voice reaches its sample; older ones are skipped.
  let raf = 0;
  const present = () => {
    if (closed) return;
    const now = performance.now();
    if (anchored) {
      let latest: { sample: number; url: string; jpeg: Uint8Array } | undefined;
      while (queue.length && due(queue[0]!.sample) <= now + 8) {
        if (latest) URL.revokeObjectURL(latest.url);
        latest = queue.shift();
      }
      if (latest) {
        show(latest.url, latest.jpeg);
        lastSpeechShownAt = now;
        PLAYBACK_OBSERVER?.frameShown?.(now, due(latest.sample));
        lateness.push(now - due(latest.sample));
      }
    }
    // The network stalled: the idle face goes on from the kept cycle.
    const frameMs = 1000 / workerFps;
    if (idleCycle > 0 && lastIdle && now - shownAt > frameMs * 1.6 && now - lastSpeechShownAt > IDLE_AFTER_SPEECH_MS) {
      const next = queue[0];
      const speechDue = anchored && next !== undefined && due(next.sample) <= now + IDLE_GUARD_MS;
      const pos = (lastIdle.pos + Math.round((now - lastIdle.at) / frameMs)) % idleCycle;
      const kept = idleCache.get(pos);
      if (!speechDue && kept && pos !== filledPos) {
        filledPos = pos;
        show(kept.url, kept.jpeg);
        PLAYBACK_OBSERVER?.idleFilled?.(now);
      }
    }
    const speaking = player.speaking();
    if (speaking !== wasSpeaking) {
      wasSpeaking = speaking;
      onSpeaking(speaking);
    }
    if (now - fpsAt >= 1000) {
      onStats({ fps: frames, queuedMs: Math.round(player.queuedMs()) });
      frames = 0;
      fpsAt = now;
    }
    raf = requestAnimationFrame(present);
  };
  raf = requestAnimationFrame(present);

  // The same frames on a second connection (see the worker's MIRRORS): the
  // first copy to arrive is used, the other dropped by its header.
  const seen = new Map<string, number>();
  const firstCopy = (data: ArrayBuffer): boolean => {
    if (data.byteLength < 8) return true;
    const view = new DataView(data);
    const key = `${view.getUint32(4, true)}:${view.getUint32(0, true)}`;
    const now = performance.now();
    const at = seen.get(key);
    if (at !== undefined && now - at < 3000) return false;
    seen.set(key, now);
    if (seen.size > 4000) {
      for (const [old, when] of seen) if (now - when > 3000) seen.delete(old);
    }
    return true;
  };
  const onWorkerMessage = (message: MessageEvent<ArrayBuffer | string>) => {
    if (typeof message.data !== 'string' && !firstCopy(message.data)) return;
    if (typeof message.data === 'string') {
      const parsed = JSON.parse(message.data) as { type?: string; message?: string };
      if (parsed.type === 'ready') {
        const ready = parsed as { idle_frames?: number; fps?: number };
        idleCycle = ready.idle_frames ?? 0;
        if (ready.fps) workerFps = ready.fps;
        onState('idle');
      }
      else if (parsed.type === 'error') onState('error', parsed.message);
      else if (parsed.type === 'enhance_state') onEnhance(parsed as unknown as EnhanceState);
      else if (parsed.type === 'voice_state') onVoiceState(parsed as unknown as VoiceState);
      return;
    }
    const piece = splitWorkerMessage(message.data);
    if (!piece) return;
    if (piece.kind === 'audio') {
      // Own voice: play it like Agent 02's voice (held for its first frame),
      // and pass it on so Agent 01 hears the answer.
      voiceOffset = piece.sample;
      player.push(pcm16Samples(piece.body), 24000);
      voiceOffset = null;
      void avatarApi.ownVoiceAudio(piece.body.slice()).catch(() => undefined);
      return;
    }
    const frame = { sample: piece.sample, jpeg: piece.body };
    const url = URL.createObjectURL(new Blob([frame.jpeg], { type: 'image/jpeg' }));
    // Speech frames carry their 16 kHz offset + 1; idle frames carry 0, or
    // IDLE_FLAG + their place in the idle cycle (then they are kept).
    if (frame.sample === 0 || frame.sample >= WORKER_IDLE_FLAG) {
      const now = performance.now();
      let idleUrl = url;
      if (frame.sample >= WORKER_IDLE_FLAG && idleCycle > 0) {
        const pos = frame.sample - WORKER_IDLE_FLAG;
        lastIdle = { pos, at: now };
        filledPos = -1;
        const kept = idleCache.get(pos);
        if (kept) {
          URL.revokeObjectURL(url);
          idleUrl = kept.url;
        } else {
          idleCache.set(pos, { url, jpeg: frame.jpeg });
          cachedUrls.add(url);
        }
      }
      // The quiet face, whenever no speech frame is on screen or about to be.
      const next = queue[0];
      const speechDue = anchored && next !== undefined && due(next.sample) <= now + IDLE_GUARD_MS;
      if (now - lastSpeechShownAt > IDLE_AFTER_SPEECH_MS && !speechDue) show(idleUrl, frame.jpeg);
      else if (!cachedUrls.has(idleUrl)) URL.revokeObjectURL(idleUrl);
      return;
    }
    const sample = frame.sample - 1;
    if (!firstFrameSeen && sample >= heldSample) {
      // How long the worker took to its first frame, for the next answer's
      // wait - learned even when the fallback already started the voice.
      firstFrameSeen = true;
      latency.observe(performance.now() - heldAt);
    }
    if (player.gated && sample >= heldSample) {
      // The answer's first frame is here: the voice starts after the jitter
      // buffer, and this frame shows at that same moment (onRelease anchors).
      player.release(WORKER_JITTER_SECONDS + extraLeadMs / 1000);
    }
    if (anchored && sample >= anchorSample) queue.push({ sample, url, jpeg: frame.jpeg });
    else URL.revokeObjectURL(url);
  };
  ws.addEventListener('message', onWorkerMessage);
  let mirror: WebSocket | null = null;
  const openMirror = () => {
    if (closed) return;
    try {
      const url = workerUrl + (workerUrl.includes('?') ? '&' : '?') + 'mirror=1';
      const socket = new WebSocket(url);
      socket.binaryType = 'arraybuffer';
      socket.addEventListener('message', (message: MessageEvent<ArrayBuffer | string>) => {
        if (typeof message.data !== 'string') onWorkerMessage(message);
      });
      socket.addEventListener('close', () => {
        if (mirror === socket) mirror = null;
        if (!closed) window.setTimeout(openMirror, 2000);
      });
      mirror = socket;
    } catch {
      // Without a mirror the main connection carries everything, as before.
    }
  };
  ws.addEventListener('close', () => {
    if (closed) return;
    // A held answer is not kept waiting for frames that cannot come now:
    // the voice plays at once (GPT-Live's audio is never lost to the face).
    if (player.gated) player.release(0);
    onState('error', 'The worker disconnected');
  });
  await new Promise<void>((resolve, reject) => {
    ws.addEventListener('open', () => resolve(), { once: true });
    ws.addEventListener('error', () => reject(new Error(`No worker at ${workerUrl}`)), {
      once: true,
    });
  });
  ws.send(JSON.stringify({ type: 'hello', sample_rate: 16000 }));
  openMirror();
  const sendEnhance = (on: boolean, parts: EnhanceParts) => {
    if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ type: 'enhance', on, parts }));
  };
  // Off is what a worker starts with: nothing is sent then, so a session
  // without the enhancement talks to the worker exactly as before.
  if (enhance?.on) sendEnhance(true, enhance.parts);
  const sendVoice = (on: boolean, samples: VoiceSample[]) => {
    if (!on || ws.readyState !== WebSocket.OPEN) return;
    for (const sample of samples) {
      ws.send(JSON.stringify({ type: 'voice_ref', lang: sample.lang, text: sample.text, audio: sample.audio }));
    }
  };
  // Own voice off: nothing is sent, the worker never starts its voice service.
  if (ownVoice?.on) sendVoice(true, ownVoice.samples);
  announce = (sample, leadMs) => {
    if (ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: 'answer', sample, lead_ms: Math.round(leadMs) }));
    }
  };

  return {
    push: (samples, rate) => {
      // Held first, so a new answer's start offset is the one sent next.
      player.push(samples, rate);
      const resampled = resample(samples, rate, 16000);
      if (ws.readyState === WebSocket.OPEN) {
        ws.send(encodePcm16(resampled));
        sent += resampled.length;
      }
    },
    busy: () => player.speaking(),
    opener: (samples, rate) => {
      // A new question ended: an answer still sounding stops (barge-in), then
      // the opener. Only queued GPT-Live silence is cleared locally: a SKIP for
      // it made the worker drop its renders, and the next answer's voice
      // started on the fallback timer with no lip frames (2026-11-25).
      if (player.speaking()) {
        const voiced = player.voicedMs() > 50;
        player.interrupt();
        if (voiced) {
          anchored = false;
          lastSpeechShownAt = Number.NEGATIVE_INFINITY;
          drop();
          if (ws.readyState === WebSocket.OPEN) ws.send('SKIP');
        }
      }
      player.playOpener(samples, rate);
    },
    setEnhance: sendEnhance,
    setOwnVoice: sendVoice,
    say: (payload) => {
      if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ type: 'say', ...payload }));
    },
    cancelSay: () => {
      player.interrupt();
      if (ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify({ type: 'voice_cancel' }));
    },
    interrupt: () => {
      player.interrupt();
      anchored = false;
      lastSpeechShownAt = Number.NEGATIVE_INFINITY;
      drop();
      if (ws.readyState === WebSocket.OPEN) ws.send('SKIP');
    },
    close: () => {
      closed = true;
      cancelAnimationFrame(raf);
      ws.close();
      mirror?.close();
      player.close();
      drop();
      if (shown && !cachedUrls.has(shown)) URL.revokeObjectURL(shown);
      for (const kept of cachedUrls) URL.revokeObjectURL(kept);
      cachedUrls.clear();
      idleCache.clear();
    },
  };
}
