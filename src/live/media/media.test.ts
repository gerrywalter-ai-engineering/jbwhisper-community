import { describe, expect, it, vi } from 'vitest';

import { mediaCommands, type Invoker, type LiveMediaOpen, type VideoVerdict } from './contract';
import { resolveSinkId } from './devices';
import { LiveMediaManager, type ManagerDependencies } from './manager';
import {
  CHUNK_20_MS,
  CHUNK_40_MS,
  PcmChunker,
  base64ToBytes,
  bytesToBase64,
  decodePcmChunk,
  floatToPcm16,
  pcm16ToFloat,
  resampleLinear,
} from './pcm';
import { RolePeer, type ChannelLike, type PeerEnvironment, type PeerLike, type TransceiverLike } from './peer';
import { displaySourceOf, usefulLabel } from './sources';
import {
  REASON_NOT_ALLOWED,
  VideoController,
  type AcquiredVideo,
  type SenderLike,
  type TrackLike,
  type VideoState,
} from './video';

// --- fakes -------------------------------------------------------------------

type Call = { command: string; args: Record<string, unknown> | undefined };

function fakeInvoker(overrides: Record<string, (args: Record<string, unknown> | undefined) => unknown> = {}) {
  const calls: Call[] = [];
  const invoker: Invoker = <T,>(command: string, args?: Record<string, unknown>): Promise<T> => {
    calls.push({ command, args });
    const handler = overrides[command];
    if (handler) {
      try {
        return Promise.resolve(handler(args) as T);
      } catch (raw) {
        return Promise.reject(raw instanceof Error ? raw : new Error(String(raw)));
      }
    }
    if (command === 'live_webrtc_offer') {
      return Promise.resolve({ sessionId: 'live_123', sdpAnswer: 'answer-sdp' } as T);
    }
    if (command === 'live_video_state') return Promise.resolve({ allowed: true } as T);
    return Promise.resolve(undefined as T);
  };
  return { calls, invoker };
}

class FakeChannel implements ChannelLike {
  sent: string[] = [];
  closed = false;
  private listeners: Record<string, ((event: { data?: unknown }) => void)[]> = {};
  addEventListener(type: 'message' | 'close', listener: (event: { data?: unknown }) => void): void {
    (this.listeners[type] ??= []).push(listener);
  }
  send(data: string): void {
    this.sent.push(data);
  }
  close(): void {
    this.closed = true;
  }
  fire(type: 'message' | 'close', data?: unknown): void {
    for (const listener of this.listeners[type] ?? []) listener({ data });
  }
}

class FakeSender implements SenderLike {
  tracks: (TrackLike | null)[] = [];
  fail = false;
  replaceTrack(track: TrackLike | null): Promise<void> {
    this.tracks.push(track);
    return this.fail && track ? Promise.reject(new Error('replace failed')) : Promise.resolve();
  }
}

class FakePeer implements PeerLike {
  log: string[] = [];
  channel = new FakeChannel();
  sender = new FakeSender();
  localDescription: { sdp: string } | null = null;
  iceGatheringState = 'complete';
  connectionState = 'new';
  remote: { type: string; sdp: string } | null = null;
  closed = false;
  private listeners: Record<string, ((event: unknown) => void)[]> = {};
  addTrack(): unknown {
    this.log.push('addTrack');
    return {};
  }
  addTransceiver(kind: 'video', init: { direction: 'sendonly' }): TransceiverLike {
    this.log.push(`addTransceiver:${kind}:${init.direction}`);
    return { sender: this.sender };
  }
  createDataChannel(label: string): ChannelLike {
    this.log.push(`createDataChannel:${label}`);
    return this.channel;
  }
  createOffer(): Promise<{ type: string; sdp?: string }> {
    this.log.push('createOffer');
    return Promise.resolve({ type: 'offer', sdp: 'offer-sdp' });
  }
  setLocalDescription(description: { type: string; sdp?: string }): Promise<void> {
    this.log.push('setLocalDescription');
    this.localDescription = { sdp: description.sdp ?? '' };
    return Promise.resolve();
  }
  setRemoteDescription(description: { type: 'answer'; sdp: string }): Promise<void> {
    this.log.push('setRemoteDescription');
    this.remote = description;
    return Promise.resolve();
  }
  addEventListener(type: string, listener: (event: unknown) => void): void {
    (this.listeners[type] ??= []).push(listener);
  }
  removeEventListener(type: string, listener: (event: unknown) => void): void {
    this.listeners[type] = (this.listeners[type] ?? []).filter((l) => l !== listener);
  }
  close(): void {
    this.closed = true;
  }
  fire(type: string, event: unknown = {}): void {
    for (const listener of this.listeners[type] ?? []) listener(event);
  }
}

class FakeTrack implements TrackLike {
  label: string;
  readyState: 'live' | 'ended' = 'live';
  stopped = false;
  private listeners: (() => void)[] = [];
  constructor(label = 'fake track') {
    this.label = label;
  }
  stop(): void {
    this.stopped = true;
    this.readyState = 'ended';
  }
  addEventListener(_type: 'ended', listener: () => void): void {
    this.listeners.push(listener);
  }
  removeEventListener(_type: 'ended', listener: () => void): void {
    this.listeners = this.listeners.filter((l) => l !== listener);
  }
  end(): void {
    this.readyState = 'ended';
    for (const listener of [...this.listeners]) listener();
  }
}

function fakeInput() {
  const pushed: Float32Array[] = [];
  return {
    pushed,
    input: {
      track: { kind: 'audio' } as unknown as MediaStreamTrack,
      stream: {} as MediaStream,
      push: (samples: Float32Array) => pushed.push(samples),
      close: vi.fn(),
    },
  };
}

const OPEN: LiveMediaOpen = {
  role: 'agent01',
  inputDevice: 'pcm',
  playOutput: true,
  tapOutput: false,
  videoAllowed: ['camera', 'window', 'screen', 'canvas'],
};

function environment(peer: FakePeer, invoker: Invoker, extra: Partial<PeerEnvironment> = {}): PeerEnvironment {
  const { input } = fakeInput();
  return {
    createPeer: () => peer,
    createInput: () => Promise.resolve(input),
    createOutput: () => Promise.resolve({ close: vi.fn() }),
    commands: mediaCommands(invoker),
    iceTimeoutMs: 50,
    ...extra,
  };
}

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

// --- contract flow -----------------------------------------------------------

describe('WebRTC contract flow', () => {
  it('builds the offer with audio, a sendonly video transceiver and oai-events, then invokes live_webrtc_offer and sets the answer', async () => {
    const peer = new FakePeer();
    const { calls, invoker } = fakeInvoker();
    const statuses: string[] = [];
    const role = new RolePeer('agent01', OPEN, environment(peer, invoker), (s) => statuses.push(s.phase));

    expect(await role.connect()).toBe(true);

    expect(peer.log).toEqual([
      'addTrack',
      'addTransceiver:video:sendonly',
      'createDataChannel:oai-events',
      'createOffer',
      'setLocalDescription',
      'setRemoteDescription',
    ]);
    expect(calls[0]).toEqual({ command: 'live_webrtc_offer', args: { role: 'agent01', sdp: 'offer-sdp' } });
    expect(peer.remote).toEqual({ type: 'answer', sdp: 'answer-sdp' });
    expect(role.snapshot.sessionId).toBe('live_123');
    expect(role.videoSender).toBe(peer.sender);
    expect(statuses.at(-1)).toBe('negotiated');
  });

  it('never sends session.start or anything else on the data channel', async () => {
    const peer = new FakePeer();
    const { calls, invoker } = fakeInvoker();
    const role = new RolePeer('interview', { ...OPEN, role: 'interview' }, environment(peer, invoker), () => undefined);
    await role.connect();
    peer.channel.fire('message', JSON.stringify({ type: 'session.started', session: { id: 'live_123' } }));
    peer.fire('connectionstatechange');

    expect(peer.channel.sent).toEqual([]);
    expect(calls.map((call) => call.command)).not.toContain('session.start');
    expect(JSON.stringify(calls)).not.toContain('session.start');
    expect(role.snapshot.started).toBe(true);
  });

  it('reports connected once the peer connects, exactly once', async () => {
    const peer = new FakePeer();
    const { calls, invoker } = fakeInvoker();
    const role = new RolePeer('agent02', { ...OPEN, role: 'agent02' }, environment(peer, invoker), () => undefined);
    await role.connect();
    peer.connectionState = 'connected';
    peer.fire('connectionstatechange');
    peer.fire('connectionstatechange');
    await flush();

    const states = calls.filter((call) => call.command === 'live_media_state');
    expect(states).toEqual([{ command: 'live_media_state', args: { role: 'agent02', state: 'connected' } }]);
  });

  it('reports failed with a detail when the offer is refused, and closes the peer', async () => {
    const peer = new FakePeer();
    const { calls, invoker } = fakeInvoker({
      live_webrtc_offer: () => {
        throw new Error('offer refused');
      },
    });
    const role = new RolePeer('agent01', OPEN, environment(peer, invoker), () => undefined);

    expect(await role.connect()).toBe(false);
    await flush();

    expect(calls.at(-1)).toEqual({
      command: 'live_media_state',
      args: { role: 'agent01', state: 'failed', detail: 'offer refused' },
    });
    expect(peer.closed).toBe(true);
    expect(role.snapshot.phase).toBe('failed');
  });

  it('reports failed when the command does not exist yet (Rust side missing)', async () => {
    const peer = new FakePeer();
    const { calls, invoker } = fakeInvoker({
      live_webrtc_offer: () => {
        throw new Error('command live_webrtc_offer not found');
      },
    });
    const role = new RolePeer('agent01', OPEN, environment(peer, invoker), () => undefined);
    await role.connect();
    await flush();
    expect(calls.at(-1)?.args).toMatchObject({ state: 'failed', detail: 'command live_webrtc_offer not found' });
  });

  it('fails when ICE gathering never completes', async () => {
    const peer = new FakePeer();
    peer.iceGatheringState = 'gathering';
    const { calls, invoker } = fakeInvoker();
    const role = new RolePeer('agent01', OPEN, environment(peer, invoker), () => undefined);
    expect(await role.connect()).toBe(false);
    expect(calls.map((call) => call.command)).not.toContain('live_webrtc_offer');
    await flush();
    expect(calls.at(-1)?.args).toMatchObject({ state: 'failed' });
  });

  it('closing on live-media-close reports nothing and tears the peer down', async () => {
    const peer = new FakePeer();
    const { calls, invoker } = fakeInvoker();
    const role = new RolePeer('agent01', OPEN, environment(peer, invoker), () => undefined);
    await role.connect();
    role.close();
    peer.channel.fire('close');
    await flush();
    expect(peer.closed).toBe(true);
    expect(calls.filter((call) => call.command === 'live_media_state')).toEqual([]);
  });

  it('reports closed when the data channel closes on its own', async () => {
    const peer = new FakePeer();
    const { calls, invoker } = fakeInvoker();
    const role = new RolePeer('agent01', OPEN, environment(peer, invoker), () => undefined);
    await role.connect();
    peer.channel.fire('close');
    await flush();
    expect(calls.at(-1)?.args).toMatchObject({ state: 'closed' });
  });

  it('taps output PCM to live_output_pcm only when tapOutput is set', async () => {
    for (const tapOutput of [false, true]) {
      const peer = new FakePeer();
      const { calls, invoker } = fakeInvoker();
      let send: ((pcm: string) => void) | null = null;
      const env = environment(peer, invoker, {
        createOutput: (_stream, _open, onPcm) => {
          send = onPcm;
          return Promise.resolve({ close: vi.fn() });
        },
      });
      const role = new RolePeer('agent02', { ...OPEN, role: 'agent02', tapOutput }, env, () => undefined);
      await role.connect();
      peer.fire('track', { track: { kind: 'audio' }, streams: [{}] });
      await flush();
      (send as ((pcm: string) => void) | null)?.('AAAA');
      await flush();
      const sent = calls.filter((call) => call.command === 'live_output_pcm');
      expect(sent).toEqual(tapOutput ? [{ command: 'live_output_pcm', args: { role: 'agent02', pcm: 'AAAA' } }] : []);
    }
  });
});

// --- PCM ---------------------------------------------------------------------

describe('PCM bridge', () => {
  it('round-trips PCM16 through base64', () => {
    const samples = new Float32Array([0, 0.5, -0.5, 1, -1]);
    const back = decodePcmChunk(bytesToBase64(floatToPcm16(samples)));
    expect(back.length).toBe(5);
    for (let i = 0; i < samples.length; i += 1) expect(back[i]).toBeCloseTo(samples[i] ?? 0, 3);
  });

  it('clips instead of wrapping', () => {
    const bytes = floatToPcm16(new Float32Array([2, -2]));
    const view = new DataView(bytes.buffer);
    expect(view.getInt16(0, true)).toBe(32767);
    expect(view.getInt16(2, true)).toBe(-32768);
  });

  it('decodes little-endian PCM16', () => {
    const out = pcm16ToFloat(new Uint8Array([0x00, 0x40, 0x00, 0xc0]));
    expect(Array.from(out)).toEqual([0.5, -0.5]);
  });

  it('chunks 128-frame worklet blocks into exact 20 ms chunks', () => {
    const chunks: string[] = [];
    const chunker = new PcmChunker(CHUNK_20_MS, (base64) => chunks.push(base64));
    for (let i = 0; i < 10; i += 1) chunker.push(new Float32Array(128).fill(0.1));
    // 1280 samples = 2 chunks of 480, 320 held back.
    expect(chunks).toHaveLength(2);
    expect(chunker.pending).toBe(320);
    for (const chunk of chunks) expect(base64ToBytes(chunk).length).toBe(CHUNK_20_MS * 2);
  });

  it('keeps sample order across chunk boundaries', () => {
    const chunks: Float32Array[] = [];
    const chunker = new PcmChunker(CHUNK_20_MS, (base64) => chunks.push(decodePcmChunk(base64)));
    const ramp = new Float32Array(CHUNK_20_MS * 2).map((_, i) => (i % 100) / 200);
    chunker.push(ramp.subarray(0, 300));
    chunker.push(ramp.subarray(300));
    expect(chunks).toHaveLength(2);
    expect(chunks[1]?.[0]).toBeCloseTo(ramp[CHUNK_20_MS] ?? 0, 3);
  });

  it('only allows 20–40 ms chunks', () => {
    expect(() => new PcmChunker(100, () => undefined)).toThrow(RangeError);
    expect(() => new PcmChunker(CHUNK_40_MS + 1, () => undefined)).toThrow(RangeError);
    expect(() => new PcmChunker(CHUNK_40_MS, () => undefined)).not.toThrow();
  });

  it('resamples 48 kHz to 24 kHz at half the length', () => {
    expect(resampleLinear(new Float32Array(960), 48_000, 24_000).length).toBe(480);
  });
});

describe('output device', () => {
  const devices = [
    { deviceId: 'default', label: 'Default - Speakers (Realtek(R) Audio)', kind: 'audiooutput' },
    { deviceId: 'abc', label: 'Speakers (Realtek(R) Audio)', kind: 'audiooutput' },
    { deviceId: 'def', label: 'Line (Steinberg UR22C)', kind: 'audiooutput' },
    { deviceId: 'mic', label: 'Microphone (UR22C)', kind: 'audioinput' },
  ];
  it('maps a Windows label to the real device, not the default alias', () => {
    expect(resolveSinkId('Speakers (Realtek(R) Audio)', devices)).toBe('abc');
    expect(resolveSinkId('Steinberg UR22C', devices)).toBe('def');
  });
  it('uses the default output for no label or an unknown one', () => {
    expect(resolveSinkId(undefined, devices)).toBeNull();
    expect(resolveSinkId('Nothing like it', devices)).toBeNull();
  });
});

// --- video state machine ------------------------------------------------------

function videoRig(verdict: VideoVerdict | (() => Promise<VideoVerdict>) = { allowed: true }) {
  const sender = new FakeSender();
  const states: VideoState[] = [];
  const log: string[] = [];
  const videoState = vi.fn((_role: string, source: string, active: boolean) => {
    log.push(`video_state:${source}:${active}`);
    return typeof verdict === 'function' ? verdict() : Promise.resolve(verdict);
  });
  const originalReplace = sender.replaceTrack.bind(sender);
  sender.replaceTrack = (track) => {
    log.push(track ? 'replaceTrack(track)' : 'replaceTrack(null)');
    return originalReplace(track);
  };
  const controller = new VideoController({ role: 'agent02', videoState, onChange: (s) => states.push(s) });
  controller.attach(sender, ['camera', 'window', 'screen', 'canvas']);
  return { controller, sender, states, log, videoState };
}

const acquiredTrack = (source: AcquiredVideo['source'], track = new FakeTrack()) => ({
  track,
  acquire: () => Promise.resolve({ source, track, stream: null }),
});

describe('video state machine', () => {
  it('allowed: asks live_video_state before replaceTrack(track) and goes live', async () => {
    const { controller, log, states } = videoRig();
    const { acquire, track } = acquiredTrack('camera', new FakeTrack('USB Camera'));
    const state = await controller.start('camera', acquire);
    expect(state.phase).toBe('live');
    expect(state.label).toBe('USB Camera');
    expect(log).toEqual(['video_state:camera:true', 'replaceTrack(track)']);
    expect(states.map((s) => s.phase)).toEqual(['acquiring', 'checking', 'live']);
    expect(track.stopped).toBe(false);
  });

  it('denied: stops the track, never attaches it, keeps Rust’s reason', async () => {
    const { controller, log } = videoRig({ allowed: false, reason: 'restricted_live' });
    const { acquire, track } = acquiredTrack('window');
    const state = await controller.start('window', acquire);
    expect(state).toMatchObject({ phase: 'denied', reason: 'restricted_live' });
    expect(track.stopped).toBe(true);
    expect(log).toEqual(['video_state:window:true']);
  });

  it('a failing live_video_state counts as denied', async () => {
    const { controller, sender } = videoRig(() => Promise.reject(new Error('command not found')));
    const { acquire, track } = acquiredTrack('camera');
    const state = await controller.start('camera', acquire);
    expect(state.phase).toBe('denied');
    expect(state.reason).toContain('command not found');
    expect(sender.tracks).toEqual([]);
    expect(track.stopped).toBe(true);
  });

  it('a source Rust did not allow at open never opens a picker', async () => {
    const { controller } = videoRig();
    controller.attach(new FakeSender(), ['canvas']);
    const acquire = vi.fn();
    const state = await controller.start('camera', acquire);
    expect(acquire).not.toHaveBeenCalled();
    expect(state).toMatchObject({ phase: 'denied', reason: REASON_NOT_ALLOWED });
  });

  it('a window request that comes back as a disallowed screen is refused', async () => {
    const { controller } = videoRig();
    controller.attach(new FakeSender(), ['window']);
    const { acquire, track } = acquiredTrack('screen');
    const state = await controller.start('window', acquire);
    expect(state.phase).toBe('denied');
    expect(track.stopped).toBe(true);
  });

  it('stop: replaceTrack(null), stop the track, then live_video_state(false)', async () => {
    const { controller, log } = videoRig();
    const { acquire, track } = acquiredTrack('canvas');
    await controller.start('canvas', acquire);
    log.length = 0;
    const state = await controller.stop();
    expect(state.phase).toBe('off');
    expect(log).toEqual(['replaceTrack(null)', 'video_state:canvas:false']);
    expect(track.stopped).toBe(true);
  });

  it('revoked: stops at once and says why', async () => {
    const { controller, log, states } = videoRig();
    const { acquire, track } = acquiredTrack('screen');
    await controller.start('screen', acquire);
    log.length = 0;
    const pending = controller.revoke('mode changed to Restricted Live');
    // The indicator goes out before anything is awaited.
    expect(states.at(-1)).toMatchObject({ phase: 'revoked', reason: 'mode changed to Restricted Live' });
    await pending;
    expect(log[0]).toBe('replaceTrack(null)');
    expect(track.stopped).toBe(true);
    expect(controller.allowedSources).toEqual([]);
  });

  it('revoke during the check: the late track is stopped and never sent', async () => {
    let release: (verdict: VideoVerdict) => void = () => undefined;
    const { controller, sender, videoState } = videoRig(
      () => new Promise<VideoVerdict>((resolve) => (release = resolve)),
    );
    const { acquire, track } = acquiredTrack('camera');
    const started = controller.start('camera', acquire);
    await flush();
    void controller.revoke('compliance');
    release({ allowed: true });
    await started;
    expect(sender.tracks).toEqual([]);
    expect(track.stopped).toBe(true);
    expect(controller.snapshot.phase).toBe('revoked');
    // Rust had said yes, so it is told the source is not active.
    expect(videoState).toHaveBeenLastCalledWith('agent02', 'camera', false);
  });

  it('track ended (shared window closed): detaches and reports', async () => {
    const { controller, log } = videoRig();
    const track = new FakeTrack();
    await controller.start('window', () => Promise.resolve({ source: 'window', track, stream: null }));
    log.length = 0;
    track.end();
    await flush();
    expect(controller.snapshot.phase).toBe('ended');
    expect(log).toEqual(['replaceTrack(null)', 'video_state:window:false']);
  });

  it('a cancelled picker is an error state without a session change', async () => {
    const { controller, videoState } = videoRig();
    const cancelled = Object.assign(new Error('Permission denied'), { name: 'NotAllowedError' });
    const state = await controller.start('window', () => Promise.reject(cancelled));
    expect(state).toMatchObject({ phase: 'error', reason: 'cancelled' });
    expect(videoState).not.toHaveBeenCalled();
  });

  it('switching sources reports the old one inactive before asking for the new one', async () => {
    const { controller, log } = videoRig();
    const first = acquiredTrack('camera');
    await controller.start('camera', first.acquire);
    log.length = 0;
    const second = acquiredTrack('canvas');
    await controller.start('canvas', second.acquire);
    expect(log).toEqual([
      'replaceTrack(null)',
      'video_state:camera:false',
      'video_state:canvas:true',
      'replaceTrack(track)',
    ]);
    expect(first.track.stopped).toBe(true);
  });

  it('without a connection there is no video', async () => {
    const controller = new VideoController({
      role: 'agent01',
      videoState: () => Promise.resolve({ allowed: true }),
      onChange: () => undefined,
    });
    const acquire = vi.fn();
    expect((await controller.start('camera', acquire)).reason).toBe('no_connection');
    expect(acquire).not.toHaveBeenCalled();
  });
});

describe('video sources', () => {
  it('reads the real display surface', () => {
    expect(displaySourceOf('monitor', 'window')).toBe('screen');
    expect(displaySourceOf('window', 'screen')).toBe('window');
    expect(displaySourceOf(undefined, 'screen')).toBe('screen');
  });
  it('hides Chromium’s internal display labels', () => {
    expect(usefulLabel('window:1234:0')).toBeNull();
    expect(usefulLabel('screen:0:0')).toBeNull();
    expect(usefulLabel('Visual Studio Code')).toBe('Visual Studio Code');
  });
});

// --- manager -------------------------------------------------------------------

function managerRig() {
  const peers: FakePeer[] = [];
  const { calls, invoker } = fakeInvoker();
  const inputs: ReturnType<typeof fakeInput>[] = [];
  const handlers = new Map<string, (event: { payload: unknown }) => void>();
  const displayTrack = new FakeTrack('Editor');
  const deps: ManagerDependencies = {
    commands: mediaCommands(invoker),
    environment: {
      createPeer: () => {
        const peer = new FakePeer();
        peers.push(peer);
        return peer;
      },
      createInput: () => {
        const input = fakeInput();
        inputs.push(input);
        return Promise.resolve(input.input);
      },
      createOutput: () => Promise.resolve({ close: vi.fn() }),
      iceTimeoutMs: 50,
    },
    listen: (<T,>(event: string, handler: (event: { payload: T }) => void) => {
      handlers.set(event, handler as (event: { payload: unknown }) => void);
      return Promise.resolve(() => handlers.delete(event));
    }),
    broadcast: vi.fn(),
    acquireCamera: vi.fn(() => Promise.resolve({ source: 'camera' as const, track: new FakeTrack(), stream: null })),
    acquireDisplay: vi.fn(() => Promise.resolve({ source: 'window' as const, track: displayTrack, stream: null })),
    acquireCanvas: vi.fn(() => Promise.resolve({ source: 'canvas' as const, track: new FakeTrack(), stream: null })),
    warn: vi.fn(),
  };
  const manager = new LiveMediaManager(deps);
  return { manager, deps, peers, calls, inputs, handlers, displayTrack };
}

describe('media manager', () => {
  it('opens a peer per role on live-media-open and routes live-pcm-in to it', async () => {
    const { manager, handlers, peers, inputs } = managerRig();
    await manager.start();
    handlers.get('live-media-open')?.({ payload: { ...OPEN, role: 'agent02' } });
    await flush();
    await flush();
    expect(peers).toHaveLength(1);
    expect(manager.getSnapshot().agent02.open).toBe(true);

    const chunk = bytesToBase64(floatToPcm16(new Float32Array(CHUNK_20_MS)));
    handlers.get('live-pcm-in')?.({ payload: { role: 'agent02', pcm: chunk } });
    handlers.get('live-pcm-in')?.({ payload: { role: 'agent01', pcm: chunk } });
    expect(inputs[0]?.pushed).toHaveLength(1);
    expect(inputs[0]?.pushed[0]?.length).toBe(CHUNK_20_MS);
  });

  it('closes on live-media-close and stops shared video', async () => {
    const { manager, handlers, peers } = managerRig();
    await manager.start();
    handlers.get('live-media-open')?.({ payload: OPEN });
    await flush();
    await flush();
    await manager.startVideo('agent01', 'camera');
    expect(manager.getSnapshot().agent01.video.phase).toBe('live');
    handlers.get('live-media-close')?.({ payload: { role: 'agent01' } });
    expect(peers[0]?.closed).toBe(true);
    expect(manager.getSnapshot().agent01).toMatchObject({ open: false, video: { phase: 'off' } });
  });

  it('live-video-revoke stops the role’s video at once', async () => {
    const { manager, handlers, peers } = managerRig();
    await manager.start();
    handlers.get('live-media-open')?.({ payload: OPEN });
    await flush();
    await flush();
    await manager.startVideo('agent01', 'canvas', { canvas: {} as HTMLCanvasElement });
    handlers.get('live-video-revoke')?.({ payload: { role: 'agent01', reason: 'restricted' } });
    expect(manager.getSnapshot().agent01.video).toMatchObject({ phase: 'revoked', reason: 'restricted' });
    await flush();
    expect(peers[0]?.sender.tracks.at(-1)).toBeNull();
  });

  it('the start dialog’s window choice opens the picker at once and shares when the session opens', async () => {
    const { manager, handlers, deps, peers, displayTrack } = managerRig();
    await manager.start();
    manager.armVideoOnOpen('interview', 'window');
    expect(deps.acquireDisplay).toHaveBeenCalledTimes(1); // inside the Start click
    expect(manager.getSnapshot().interview.pending).toBe('window');

    handlers.get('live-media-open')?.({ payload: { ...OPEN, role: 'interview', videoAllowed: ['window', 'screen'] } });
    for (let i = 0; i < 6; i += 1) await flush();
    expect(manager.getSnapshot().interview.video.phase).toBe('live');
    expect(peers[0]?.sender.tracks).toEqual([displayTrack]);
  });

  it('a pending whiteboard waits for its canvas', async () => {
    const { manager, handlers, deps } = managerRig();
    await manager.start();
    manager.armVideoOnOpen('interview', 'canvas');
    handlers.get('live-media-open')?.({ payload: { ...OPEN, role: 'interview', videoAllowed: ['canvas'] } });
    for (let i = 0; i < 4; i += 1) await flush();
    expect(deps.acquireCanvas).not.toHaveBeenCalled();
    manager.registerCanvas('interview', {} as HTMLCanvasElement);
    for (let i = 0; i < 4; i += 1) await flush();
    expect(deps.acquireCanvas).toHaveBeenCalledTimes(1);
    expect(manager.getSnapshot().interview.video.phase).toBe('live');
  });

  it('overlays can stop a role’s video', async () => {
    const { manager, handlers } = managerRig();
    await manager.start();
    handlers.get('live-media-open')?.({ payload: OPEN });
    await flush();
    await flush();
    await manager.startVideo('agent01', 'camera');
    handlers.get('live-media://ui-command')?.({ payload: { action: 'stop', role: 'agent01' } });
    await flush();
    expect(manager.getSnapshot().agent01.video.phase).toBe('off');
  });
});
