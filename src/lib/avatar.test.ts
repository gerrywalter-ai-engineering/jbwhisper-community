import { describe, expect, it } from 'vitest';

import {
  AVATAR_PROVIDERS,
  WORKER_AUDIO_FLAG_HIGH,
  splitWorkerMessage,
  DEFAULT_ENHANCE_PARTS,
  describeEnhance,
  enhanceLevel,
  type EnhanceState,
  decodePcm16,
  encodePcm16,
  mouthOpenness,
  resample,
  rms,
  smoothMouth,
  splitWorkerFrame,
  workerLink,
  type WorkerStatus,
} from './avatar';

function base64(bytes: Uint8Array): string {
  let binary = '';
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}

describe('live avatar audio', () => {
  it('round-trips PCM16 through base64 the way the backend sends it', () => {
    const samples = new Float32Array([0, 0.5, -0.5, 0.999, -1]);
    const decoded = decodePcm16(base64(encodePcm16(samples)));
    expect(decoded.length).toBe(samples.length);
    for (let i = 0; i < samples.length; i += 1) {
      expect(decoded[i]).toBeCloseTo(samples[i] ?? 0, 3);
    }
  });

  it('resamples GPT-Live 24 kHz to the 16 kHz lip-sync models take', () => {
    const second = new Float32Array(24000).fill(0.25);
    const out = resample(second, 24000, 16000);
    expect(out.length).toBe(16000);
    expect(out[8000]).toBeCloseTo(0.25, 5);
    expect(resample(second, 24000, 24000)).toBe(second);
  });

  it('keeps the mouth shut on silence and open on speech', () => {
    expect(mouthOpenness(rms(new Float32Array(480)))).toBe(0);
    expect(mouthOpenness(0.2)).toBeGreaterThan(0.8);
    expect(mouthOpenness(5)).toBe(1);
    // Opens faster than it closes.
    expect(smoothMouth(0, 1)).toBeGreaterThan(1 - smoothMouth(1, 0));
  });

  it('reads the sample offset in front of a worker frame', () => {
    const buffer = new ArrayBuffer(12);
    const view = new DataView(buffer);
    view.setUint32(0, 32000, true);
    view.setUint32(4, 0, true);
    new Uint8Array(buffer, 8).set([0xff, 0xd8, 0xff, 0xe0]);
    const frame = splitWorkerFrame(buffer);
    expect(frame?.sample).toBe(32000);
    expect(Array.from(frame?.jpeg ?? [])).toEqual([0xff, 0xd8, 0xff, 0xe0]);
    expect(splitWorkerFrame(new ArrayBuffer(4))).toBeNull();
  });

  it('Community Edition: MuseTalk with your own face is the only avatar', () => {
    expect(AVATAR_PROVIDERS.map((provider) => provider.id)).toEqual(['musetalk']);
  });

  it('Community Edition: MuseTalk runs on your own Kaggle GPU only', async () => {
    const { MUSETALK_HOSTS } = await import('./avatar');
    expect(MUSETALK_HOSTS.map((host) => host.id)).toEqual(['kaggle']);
  });
});

describe('training avatar', () => {
  it('is offered only when a separate Agent 02 answers Agent 01', async () => {
    const { trainingAvatarAvailable } = await import('../components/LivePanel');
    expect(trainingAvatarAvailable('gpt_live')).toBe(true);
    expect(trainingAvatarAvailable('microphone')).toBe(false);
    expect(trainingAvatarAvailable('through_app')).toBe(false);
  });
});

describe('video latency', () => {
  it('learns how long the video takes and waits a little longer as fallback', async () => {
    const { VideoLatency } = await import('./avatar');
    const latency = new VideoLatency(900, 2000);
    expect(latency.value).toBe(900);
    for (let i = 0; i < 10; i += 1) latency.observe(400);
    expect(latency.value).toBeGreaterThan(390);
    expect(latency.value).toBeLessThan(420);
    expect(latency.fallbackMs()).toBe(latency.value + 300);
  });

  it('ignores outliers and never waits past the ceiling', async () => {
    const { VideoLatency } = await import('./avatar');
    const latency = new VideoLatency(1900, 2000);
    latency.observe(9000);
    latency.observe(-5);
    expect(latency.value).toBe(1900);
    expect(latency.fallbackMs()).toBe(2000);
  });
});

describe('envelope lag', () => {
  it('finds how far the voice runs behind its echo', async () => {
    const { envelopeLag } = await import('./avatar');
    const echo = Array.from({ length: 200 }, (_, i) => Math.max(0, Math.sin(i / 6)) * (i % 37 < 25 ? 1 : 0.1));
    const voice = [...Array(23).fill(0), ...echo].slice(0, 200);
    const found = envelopeLag(voice, echo, -10, 60);
    expect(found?.lag).toBe(23);
    expect(found?.correlation).toBeGreaterThan(0.9);
  });

  it('refuses to guess from silence', async () => {
    const { envelopeLag } = await import('./avatar');
    expect(envelopeLag(Array(100).fill(0), Array(100).fill(0), 0, 10)).toBeNull();
  });
});

describe('paced timeline', () => {
  const chunk = (value: number, n = 2400) => new Float32Array(n).fill(value);

  it('hands out exactly real time after the start buffer', async () => {
    const { PacedTimeline } = await import('./avatar');
    const timeline = new PacedTimeline(24000, 100, 150);
    timeline.push(chunk(0.5), 0);
    expect(timeline.pull(50)).toBeNull();
    expect(timeline.pull(150)?.length).toBe(1200); // 50 ms due
    expect(timeline.pull(200)?.length).toBe(1200);
  });

  it('pads silence when GPT-Live is late, then continues with the late audio', async () => {
    const { PacedTimeline } = await import('./avatar');
    const timeline = new PacedTimeline(24000, 0, 150);
    timeline.push(chunk(0.5), 0); // 100 ms
    const first = timeline.pull(150)!; // 150 ms due, only 100 ms there
    expect(first.length).toBe(3600);
    expect(first[3599]).toBe(0);
    timeline.push(chunk(0.7), 150);
    expect(timeline.pull(200)?.[0]).toBeCloseTo(0.7);
  });

  it('wins delay back by dropping silence, never speech', async () => {
    const { PacedTimeline } = await import('./avatar');
    const timeline = new PacedTimeline(24000, 0, 100);
    timeline.push(chunk(0.5), 0);
    for (let i = 0; i < 5; i += 1) timeline.push(chunk(0), 0); // 500 ms of silence
    timeline.push(chunk(0.6), 0);
    const block = timeline.pull(100)!; // 100 ms due
    expect(block[0]).toBeCloseTo(0.5);
    expect(timeline.queuedMs()).toBeLessThanOrEqual(200);
    // The speech after the silence is still there.
    const rest = timeline.pull(400)!;
    expect(Array.from(rest).some((v) => Math.abs(v - 0.6) < 1e-6)).toBe(true);
  });
});

const phase =(value: WorkerStatus['phase']): WorkerStatus => ({ phase: value, detail: '' });

describe('worker link (red / orange / green)', () => {
  it('is green as soon as the window is connected, whatever Kaggle reported', () => {
    expect(workerLink('idle', phase('starting'), true, true)).toBe('connected');
    expect(workerLink('speaking', null, false, true)).toBe('connected');
  });

  it('is orange while JBWhisper starts the Kaggle worker or the window connects', () => {
    expect(workerLink('connecting', phase('starting'), true, false)).toBe('connecting');
    expect(workerLink('connecting', phase('ready'), true, true)).toBe('connecting');
    // A new tunnel that does not answer yet: retried, still orange.
    expect(workerLink('error', phase('ready'), true, true)).toBe('connecting');
  });

  it('is red when no worker runs or Kaggle refused it', () => {
    expect(workerLink('connecting', phase('off'), true, false)).toBe('offline');
    expect(workerLink('error', phase('failed'), true, false)).toBe('offline');
    expect(workerLink('error', null, false, false)).toBe('offline');
  });
});

describe('lip-sync enhancement (experimental)', () => {
  const state = (applied: Partial<EnhanceState['applied']>, on = true): EnhanceState => ({
    on,
    applied: { sharp: false, detail: false, crisp: false, smooth: false, ...applied },
    reason: '',
  });

  it('is off by default, with the parts aimed at the blur', () => {
    expect(DEFAULT_ENHANCE_PARTS).toEqual({ sharp: false, detail: true, crisp: true, smooth: false });
  });

  it('reads off, on or limited from the choice and the worker report', () => {
    expect(enhanceLevel(false, state({ sharp: true }))).toBe('off');
    expect(enhanceLevel(true, null)).toBe('on');
    expect(enhanceLevel(true, state({ sharp: true, crisp: true }))).toBe('on');
    expect(enhanceLevel(true, state({ sharp: 'limited', crisp: true }))).toBe('limited');
  });

  it('names what the worker applies, never what was only asked for', () => {
    expect(describeEnhance(null)).toBe('off');
    expect(describeEnhance(state({}, false))).toBe('off');
    expect(describeEnhance(state({ sharp: 'limited', detail: true, crisp: true }))).toBe(
      'sharp (limited), detail, crisp',
    );
    expect(describeEnhance(state({}))).toBe('no parts chosen');
  });
});

describe('own voice (experimental)', () => {
  it('tells own-voice speech from frames by the flag in the header, keeping the full offset', () => {
    const header = (sample: number, audio: boolean) => {
      const buffer = new ArrayBuffer(12);
      const view = new DataView(buffer);
      view.setUint32(0, sample % 2 ** 32, true);
      view.setUint32(4, Math.floor(sample / 2 ** 32) | (audio ? WORKER_AUDIO_FLAG_HIGH : 0), true);
      return buffer;
    };
    const big = 5 * 2 ** 32 + 12345;
    expect(splitWorkerMessage(header(big, true))).toMatchObject({ kind: 'audio', sample: big });
    expect(splitWorkerMessage(header(big, false))).toMatchObject({ kind: 'frame', sample: big });
    expect(splitWorkerMessage(new ArrayBuffer(4))).toBeNull();
  });
});
