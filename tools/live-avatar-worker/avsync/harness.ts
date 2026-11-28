/**
 * A/V sync harness: runs the app's own avatar renderers in a real browser,
 * feeds them a captured GPT-Live answer at its real chunk timing, and
 * measures when the voice really starts against when the avatar's mouth
 * really starts moving. Bundled by run.mjs; never shipped.
 */

import { decodePcm16, type SimliSession } from '../../../src/lib/avatar';
import {
  SIMLI_JITTER_SECONDS,
  SIMLI_MAX_WAIT_MS,
  type Renderer,
  observePlayback,
  startSimli,
  startWorker,
} from '../../../src/windows/avatarRenderers';

interface Chunk {
  t: number;
  pcm: string;
}

interface RunOptions {
  provider: 'simli' | 'worker';
  chunks: Chunk[];
  session?: SimliSession;
  workerUrl?: string;
  /** Where the mouth is, as fractions of the frame. */
  mouth: { x0: number; x1: number; y0: number; y1: number };
  /** How many answers to play in a row (a conversation; default 1). */
  answers?: number;
}

/**
 * What a person sees: every frame put on screen, how evenly, and whether the
 * head jumps (a whole-frame change far above the usual frame-to-frame one).
 */
function displayReport(shown: { t: number; whole: number }[], holds: number[], ends: number[]) {
  const gaps = shown.slice(1).map((s, i) => ({ at: s.t, gap: s.t - shown[i]!.t }));
  const inSpeech = (t: number) => holds.some((h, i) => t >= h && t <= (ends[i] ?? h));
  const speechGaps = gaps.filter((g) => inSpeech(g.at)).map((g) => g.gap);
  const sorted = (xs: number[]) => [...xs].sort((a, b) => a - b);
  const q = (xs: number[], p: number) => (xs.length ? Math.round(sorted(xs)[Math.floor(p * (xs.length - 1))]!) : null);
  // The longest stretch without a new frame from each hold to 3 s into it.
  const startFreezeMs = holds.map((h) => {
    const near = gaps.filter((g) => g.at >= h && g.at - g.gap <= h + 3000).map((g) => g.gap);
    return near.length ? Math.round(Math.max(...near)) : null;
  });
  // Frames on screen per second while each answer plays.
  const perSecond: number[] = [];
  holds.forEach((h, i) => {
    const end = ends[i] ?? h;
    for (let t = h; t + 1000 <= end; t += 1000) perSecond.push(shown.filter((s) => s.t >= t && s.t < t + 1000).length);
  });
  const wholes = shown.map((s) => s.whole).filter((w) => w > 0);
  const typical = q(wholes, 0.5) ?? 0;
  const jumps = shown.filter((s) => typical > 0 && s.whole > Math.max(typical * 4, 6)).map((s) => ({
    atMs: Math.round(s.t - (holds.filter((h) => h <= s.t).pop() ?? holds[0] ?? 0)),
    size: Number(s.whole.toFixed(1)),
  }));
  return {
    framesShown: shown.length,
    speechGapMs: { median: q(speechGaps, 0.5), p95: q(speechGaps, 0.95), max: q(speechGaps, 1) },
    speechGapsOver100ms: speechGaps.filter((g) => g > 100).length,
    startFreezeMs,
    speechFps: { min: perSecond.length ? Math.min(...perSecond) : null, median: q(perSecond, 0.5), perSecond },
    wholeFrameChangeTypical: Number(typical.toFixed(2)),
    jumps: jumps.slice(0, 20),
    jumpCount: jumps.length,
  };
}

interface Sample {
  t: number;
  motion: number;
}

const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/** Mean absolute luminance change in the mouth box between two frames. */
function motionMeter(width: number, height: number, mouth: RunOptions['mouth']) {
  const canvas = document.createElement('canvas');
  canvas.width = 64;
  canvas.height = 48;
  const context = canvas.getContext('2d', { willReadFrequently: true })!;
  let previous: Uint8ClampedArray | null = null;
  return (source: CanvasImageSource): number => {
    const sx = mouth.x0 * width;
    const sy = mouth.y0 * height;
    const sw = (mouth.x1 - mouth.x0) * width;
    const sh = (mouth.y1 - mouth.y0) * height;
    context.drawImage(source, sx, sy, sw, sh, 0, 0, 64, 48);
    const data = context.getImageData(0, 0, 64, 48).data;
    let sum = 0;
    if (previous) {
      for (let i = 0; i < data.length; i += 4) {
        const now = data[i]! * 0.3 + data[i + 1]! * 0.59 + data[i + 2]! * 0.11;
        const before = previous[i]! * 0.3 + previous[i + 1]! * 0.59 + previous[i + 2]! * 0.11;
        sum += Math.abs(now - before);
      }
    }
    previous = new Uint8ClampedArray(data);
    return sum / (64 * 48);
  };
}

/** First time after `from` where motion rises clearly above the idle level, for 3 frames. */
function onset(samples: Sample[], from: number): { t: number | null; idle: number; threshold: number } {
  const idleValues = samples.filter((s) => s.t < from && s.t > from - 3000).map((s) => s.motion).sort((a, b) => a - b);
  const idle = idleValues.length ? idleValues[Math.floor(idleValues.length * 0.9)]! : 0;
  const speechValues = samples.filter((s) => s.t >= from).map((s) => s.motion).sort((a, b) => a - b);
  const loud = speechValues.length ? speechValues[Math.floor(speechValues.length * 0.75)]! : 0;
  const threshold = Math.max(idle * 1.5, idle + (loud - idle) * 0.35, 0.3);
  const after = samples.filter((s) => s.t >= from - 1500);
  for (let i = 0; i + 2 < after.length; i += 1) {
    if (after[i]!.motion > threshold && after[i + 1]!.motion > threshold && after[i + 2]!.motion > threshold) {
      return { t: after[i]!.t, idle, threshold };
    }
  }
  return { t: null, idle, threshold };
}

/** Values of a time series on a 10 ms grid, linearly interpolated. */
function grid(series: Sample[], from: number, to: number): number[] {
  const out: number[] = [];
  let j = 0;
  for (let t = from; t < to; t += 10) {
    while (j + 1 < series.length && series[j + 1]!.t < t) j += 1;
    const a = series[j];
    const b = series[j + 1];
    if (!a) out.push(0);
    else if (!b || b.t === a.t) out.push(a.motion);
    else out.push(a.motion + ((b.motion - a.motion) * (t - a.t)) / (b.t - a.t));
  }
  return out;
}

function normalise(values: number[]): number[] {
  const mean = values.reduce((sum, v) => sum + v, 0) / values.length;
  const sd = Math.sqrt(values.reduce((sum, v) => sum + (v - mean) ** 2, 0) / values.length) || 1;
  return values.map((v) => (v - mean) / sd);
}

/**
 * The shift between mouth movement and the voice that matches best over the
 * whole answer. Mouth movement (frame difference) follows how fast the voice's
 * loudness changes, so it is compared with that.
 */
function crossCorrelationLag(video: Sample[], audio: Sample[], from: number) {
  const to = Math.min(video.at(-1)?.t ?? from, audio.at(-1)?.t ?? from);
  if (to - from < 2000) return { lagMs: null as number | null, correlation: 0 };
  const level = grid(audio, from, to);
  // Smooth the loudness over 40 ms (one frame), then take its rate of change.
  const smooth = level.map((_, i) => {
    const window = level.slice(Math.max(0, i - 2), i + 3);
    return window.reduce((sum, v) => sum + v, 0) / window.length;
  });
  const change = normalise(smooth.map((v, i) => Math.abs(v - (smooth[i - 4] ?? v))));
  const motion = normalise(grid(video, from, to));
  let best = { lagMs: 0 as number | null, correlation: -Infinity };
  for (let shift = -50; shift <= 50; shift += 1) {
    // shift > 0: the voice comes `shift * 10` ms after the mouth.
    let sum = 0;
    let n = 0;
    for (let i = 0; i < motion.length; i += 1) {
      const k = i + shift;
      if (k < 0 || k >= change.length) continue;
      sum += motion[i]! * change[k]!;
      n += 1;
    }
    const correlation = n ? sum / n : 0;
    if (correlation > best.correlation) best = { lagMs: shift * 10, correlation };
  }
  return best;
}

/** How much later `later` is than `earlier`: two loudness curves of one audio. */
function audioLag(later: Sample[], earlier: Sample[], from: number) {
  const to = Math.min(later.at(-1)?.t ?? from, earlier.at(-1)?.t ?? from);
  if (to - from < 2000) return { lagMs: null as number | null, correlation: 0 };
  const a = normalise(grid(later, from, to));
  const b = normalise(grid(earlier, from, to));
  let best = { lagMs: 0 as number | null, correlation: -Infinity };
  for (let shift = -100; shift <= 100; shift += 1) {
    // shift > 0: `later` comes `shift * 10` ms after `earlier`.
    let sum = 0;
    let n = 0;
    for (let i = 0; i < b.length; i += 1) {
      const k = i + shift;
      if (k < 0 || k >= a.length) continue;
      sum += b[i]! * a[k]!;
      n += 1;
    }
    const correlation = n ? sum / n : 0;
    if (correlation > best.correlation) best = { lagMs: shift * 10, correlation };
  }
  return best;
}

async function run(options: RunOptions) {
  const states: string[] = [];
  const holds: number[] = [];
  const ends: number[] = [];
  let heldAt = 0;
  let audioStart = 0;
  let audioContext: AudioContext | null = null;
  const OriginalContext = window.AudioContext;
  // Capture the renderer's AudioContext to read its real output latency.
  // Capture the renderer's AudioContext and the analyser its voice goes
  // through, to record what is really played and when.
  // The first analyser is the voice player's; Simli's echo meter comes next.
  let voiceAnalyser: AnalyserNode | null = null;
  let echoAnalyser: AnalyserNode | null = null;
  window.AudioContext = class extends OriginalContext {
    constructor(...args: ConstructorParameters<typeof AudioContext>) {
      super(...args);
      audioContext = this;
    }
    override createAnalyser(): AnalyserNode {
      const analyser = super.createAnalyser();
      if (!voiceAnalyser) voiceAnalyser = analyser;
      else echoAnalyser ??= analyser;
      return analyser;
    }
  } as typeof AudioContext;
  let currentSlip = 0;
  let currentVideoDelay: number | null = null;
  const videoDelays: number[] = [];
  const pauses: number[] = [];
  // Worker: how much later each speech frame was shown than the voice played its sample.
  const frameErrors: number[] = [];
  const events: string[] = [];
  let maxSlip = 0;
  const audioLevels: Sample[] = [];
  const echoLevels: Sample[] = [];
  let levelTimer = 0;
  const level = (analyser: AnalyserNode, context: AudioContext, extraMs: number): Sample => {
    const data = new Float32Array(analyser.fftSize);
    analyser.getFloatTimeDomainData(data);
    let sum = 0;
    for (const value of data) sum += value * value;
    // The analyser window is centred half its length back.
    const windowMs = (analyser.fftSize / context.sampleRate) * 500;
    return { t: performance.now() - windowMs + extraMs, motion: Math.sqrt(sum / data.length) };
  };
  const recordLevel = () => {
    if (audioContext) {
      const output = ((audioContext.outputLatency || 0) + (audioContext.baseLatency || 0)) * 1000;
      // Our voice: what reaches the speaker, so the device latency is added.
      if (voiceAnalyser) audioLevels.push(level(voiceAnalyser, audioContext, output));
      // Simli's echo is never played: it is the clock its video is synced to.
      // Placed where its video frame is shown: the canvas delay at that time.
      const delay = currentVideoDelay ?? (SIMLI_JITTER_SECONDS * 1000 + output);
      if (echoAnalyser) echoLevels.push(level(echoAnalyser, audioContext, delay));
    }
    levelTimer = window.setTimeout(recordLevel, 5);
  };
  recordLevel();
  observePlayback({
    shown: (t, frame) => shownHook?.(t, frame),
    frameShown: (shownAt, dueAt) => {
      frameErrors.push(shownAt - dueAt);
    },
    paused: (ms) => {
      pauses.push(Math.round(ms));
      events.push(`${Math.round(performance.now() - heldAt)} pause ${Math.round(ms)}`);
    },
    measured: (offset, correlation) => {
      events.push(`${Math.round(performance.now() - heldAt)} measured ${offset} (${correlation.toFixed(2)})`);
    },
    videoDelay: (ms) => {
      currentVideoDelay = ms;
      videoDelays.push(Math.round(ms));
      events.push(`${Math.round(performance.now() - heldAt)} delay ${Math.round(ms)}`);
    },
    slipped: (seconds) => {
      currentSlip = seconds;
      maxSlip = Math.max(maxSlip, seconds);
    },
    held: () => {
      heldAt = performance.now();
      holds.push(heldAt);
      currentSlip = 0;
    },
    released: (at) => {
      const context = audioContext!;
      const lead = (at - context.currentTime) * 1000;
      const output = ((context.outputLatency || 0) + (context.baseLatency || 0)) * 1000;
      audioStart = performance.now() + lead + output;
    },
  });

  const samples: Sample[] = [];
  const shownFrames: { t: number; whole: number }[] = [];
  const jumpShots: { atMs: number; before: string; after: string }[] = [];
  const thumb = document.createElement('canvas');
  thumb.width = 160;
  thumb.height = 160;
  let lastThumb = '';
  let snapshot = '';
  let shownHook: ((t: number, frame: CanvasImageSource) => void) | null = null;
  let renderer: Renderer;
  const onState = (state: string, detail?: string) => states.push(detail ? `${state}: ${detail}` : state);
  const onStats = () => undefined;
  const onSpeaking = () => undefined;

  if (options.provider === 'simli') {
    const video = document.createElement('video');
    video.muted = true;
    video.autoplay = true;
    video.playsInline = true;
    document.body.appendChild(video);
    const screen = document.createElement('canvas');
    document.body.appendChild(screen);
    let meter: ((source: CanvasImageSource) => number) | null = null;
    shownHook = (t, frame) => {
      if (!snapshot && screen.width > 16) snapshot = screen.toDataURL('image/jpeg', 0.8);
      meter ??= motionMeter(screen.width, screen.height, options.mouth);
      samples.push({ t, motion: meter(frame) });
    };
    renderer = await startSimli(video, screen, onState, onStats, onSpeaking, SIMLI_MAX_WAIT_MS, async () => options.session!);
    while (!samples.length) await wait(50);
  } else {
    const image = document.createElement('img');
    document.body.appendChild(image);
    renderer = await startWorker(
      options.workerUrl!,
      1500,
      image,
      onState,
      onStats,
      onSpeaking,
    );
    await wait(300);
    let meter: ((source: CanvasImageSource) => number) | null = null;
    let whole: ((source: CanvasImageSource) => number) | null = null;
    image.addEventListener('load', () => {
      meter ??= motionMeter(image.naturalWidth, image.naturalHeight, options.mouth);
      whole ??= motionMeter(image.naturalWidth, image.naturalHeight, { x0: 0, x1: 1, y0: 0, y1: 1 });
      // The frame is on screen at the next paint.
      requestAnimationFrame((t) => {
        samples.push({ t, motion: meter!(image) });
        const change = whole!(image);
        shownFrames.push({ t, whole: change });
        // Keep what a jump looked like: the frame before and the frame after.
        thumb.getContext('2d')!.drawImage(image, 0, 0, 160, 160);
        const now = thumb.toDataURL('image/jpeg', 0.7);
        if (change > 30 && jumpShots.length < 6) jumpShots.push({ atMs: Math.round(t - heldAt), before: lastThumb, after: now });
        lastThumb = now;
      });
    });
  }

  // Idle video before the answer, then the answer at GPT-Live's own timing
  // (several in a row with a pause between, like a conversation).
  await wait(2500);
  for (let answer = 0; answer < (options.answers ?? 1); answer += 1) {
    if (answer > 0) await wait(3000);
    const start = performance.now();
    for (const chunk of options.chunks) {
      const due = start + chunk.t - options.chunks[0]!.t;
      const delay = due - performance.now();
      if (delay > 0) await wait(delay);
      renderer.push(decodePcm16(chunk.pcm), 24000);
    }
    // The answer is over for the eye once its voice has played out.
    await wait(1200);
    ends.push(performance.now());
  }
  await wait(1500);
  window.clearTimeout(levelTimer);
  renderer.close();
  window.AudioContext = OriginalContext;

  const found = onset(samples, heldAt);
  const lag = crossCorrelationLag(samples, audioLevels, heldAt);
  // Voice against Simli's lip-synced echo: two copies of the same audio.
  const echoLag = echoLevels.length ? audioLag(audioLevels, echoLevels, heldAt) : null;
  const context = audioContext as AudioContext | null;
  void context;
  return {
    display: displayReport(shownFrames, holds, ends),
    jumpShots,
    states,
    frames: samples.length,
    voiceWaitMs: Math.round(audioStart - heldAt),
    outputLatencyMs: Math.round((((audioContext as AudioContext | null)?.outputLatency ?? 0) + ((audioContext as AudioContext | null)?.baseLatency ?? 0)) * 1000),
    videoOnsetAfterHoldMs: found.t === null ? null : Math.round(found.t - heldAt),
    onsetDifferenceMs: found.t === null ? null : Math.round(audioStart - found.t),
    // Over the whole answer: how much later the voice is than the face
    // (negative: the voice is early). Simli: voice against its lip-synced echo,
    // minus how late the canvas shows the video. Worker: voice against mouth
    // movement.
    syncErrorMs: echoLag ? echoLag.lagMs : lag.lagMs,
    correlation: Number((echoLag ? echoLag.correlation : lag.correlation).toFixed(2)),
    maxSlipMs: Math.round(maxSlip * 1000),
    voicePausesMs: pauses,
    frameVsVoiceMs: frameErrors.length
      ? (() => {
          const sorted = [...frameErrors].sort((a, b) => a - b);
          const at = (q: number) => Math.round(sorted[Math.floor(q * (sorted.length - 1))]!);
          return { frames: sorted.length, median: at(0.5), p10: at(0.1), p90: at(0.9), max: at(1) };
        })()
      : null,
    events,
    videoDelayRangeMs: videoDelays.length ? [Math.min(...videoDelays), Math.max(...videoDelays)] : null,
    mouthMotionLagMs: lag.lagMs,
    mouthMotionCorrelation: Number(lag.correlation.toFixed(2)),
    idleMotion: Number(found.idle.toFixed(2)),
    threshold: Number(found.threshold.toFixed(2)),
    snapshot,
    raw: {
      heldAt,
      audioStart,
      voice: audioLevels.map((x) => [Math.round(x.t - heldAt), Number(x.motion.toFixed(4))]),
      echo: echoLevels.map((x) => [Math.round(x.t - heldAt), Number(x.motion.toFixed(4))]),
    },
    series: samples.map((s) => [Math.round(s.t - heldAt), Number(s.motion.toFixed(2))]),
  };
}

(window as unknown as { runSync: typeof run }).runSync = run;
