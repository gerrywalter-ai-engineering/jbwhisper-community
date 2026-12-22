/**
 * One role's WebRTC peer connection — spec 01, "Wire flow" steps 2, 4 and 6.
 *
 *   live-media-open → audio input track (PCM bridge)
 *                   → video transceiver, sendonly, always (video can start later)
 *                   → data channel "oai-events", before the offer
 *                   → offer, ICE gathered → invoke live_webrtc_offer
 *                   → setRemoteDescription(answer)
 *   live-media-close → close
 *
 * The renderer never sends `session.start` (the HTTP request in Rust started
 * the session) and never sends anything else on the data channel either: all
 * commands go over Rust's sideband. Of the channel's messages only
 * `session.started` is read, for the status light.
 *
 * Every browser object comes from a `PeerEnvironment`, so the whole flow runs
 * under vitest with fakes.
 */

import { errorText, type LiveMediaOpen, type LiveRole, type MediaCommands } from './contract';
import type { SenderLike } from './video';

/** The parts of RTCPeerConnection used here. */
export interface PeerLike {
  addTrack(track: MediaStreamTrack, ...streams: MediaStream[]): unknown;
  addTransceiver(kind: 'video', init: { direction: 'sendonly' }): TransceiverLike;
  createDataChannel(label: string): ChannelLike;
  createOffer(): Promise<{ type: string; sdp?: string }>;
  setLocalDescription(description: { type: string; sdp?: string }): Promise<void>;
  setRemoteDescription(description: { type: 'answer'; sdp: string }): Promise<void>;
  readonly localDescription: { sdp: string } | null;
  readonly iceGatheringState: string;
  readonly connectionState: string;
  addEventListener(type: string, listener: (event: unknown) => void): void;
  removeEventListener(type: string, listener: (event: unknown) => void): void;
  close(): void;
}

export interface TransceiverLike {
  readonly sender: SenderLike;
  setCodecPreferences?(codecs: unknown[]): void;
}

export interface ChannelLike {
  addEventListener(type: 'message' | 'close', listener: (event: { data?: unknown }) => void): void;
  send(data: string): void;
  close(): void;
}

export interface InputLike {
  track: MediaStreamTrack;
  stream: MediaStream;
  push(samples: Float32Array): void;
  close(): void;
}

export interface OutputLike {
  close(): void;
}

export interface PeerEnvironment {
  createPeer(): PeerLike;
  createInput(): Promise<InputLike>;
  createOutput(stream: MediaStream, open: LiveMediaOpen, onPcm: (base64: string) => void): Promise<OutputLike>;
  /** Moves H.264 first in the video codec list when the browser allows it. */
  preferH264?(transceiver: TransceiverLike): void;
  commands: MediaCommands;
  /** How long to wait for ICE gathering (official example: 10 s). */
  iceTimeoutMs?: number;
  warn?(detail: string): void;
}

export type PeerPhase = 'connecting' | 'negotiated' | 'connected' | 'failed' | 'closed';

export interface PeerStatus {
  phase: PeerPhase;
  sessionId: string | null;
  /** `session.started` seen on the data channel. */
  started: boolean;
  detail: string | null;
}

export class RolePeer {
  private peer: PeerLike | null = null;
  private input: InputLike | null = null;
  private output: OutputLike | null = null;
  private channel: ChannelLike | null = null;
  private transceiver: TransceiverLike | null = null;
  private closing = false;
  private reported: 'connected' | 'failed' | 'closed' | null = null;
  private status: PeerStatus = { phase: 'connecting', sessionId: null, started: false, detail: null };

  constructor(
    readonly role: LiveRole,
    private readonly open: LiveMediaOpen,
    private readonly env: PeerEnvironment,
    private readonly onStatus: (status: PeerStatus) => void,
  ) {}

  get snapshot(): PeerStatus {
    return this.status;
  }

  /** The video sender, once the answer is in. */
  get videoSender(): SenderLike | null {
    return this.status.phase === 'negotiated' || this.status.phase === 'connected'
      ? (this.transceiver?.sender ?? null)
      : null;
  }

  /** Steps 2–4. Resolves when the answer is set, or after reporting `failed`. */
  async connect(): Promise<boolean> {
    const { env, role } = this;
    try {
      const input = await env.createInput();
      if (this.closing) {
        input.close();
        return false;
      }
      this.input = input;

      const peer = env.createPeer();
      this.peer = peer;
      peer.addEventListener('track', (event) => this.onTrack(event));
      peer.addEventListener('connectionstatechange', () => this.onConnectionState());

      peer.addTrack(input.track, input.stream);
      // Always, so video can start later without a new session.
      const transceiver = peer.addTransceiver('video', { direction: 'sendonly' });
      this.transceiver = transceiver;
      env.preferH264?.(transceiver);

      // Before the offer — required by the official example.
      const channel = peer.createDataChannel('oai-events');
      this.channel = channel;
      channel.addEventListener('message', (event) => this.onChannelMessage(event.data));
      channel.addEventListener('close', () => {
        if (!this.closing && this.reported !== 'failed') this.report('closed', 'data channel closed');
      });

      const offer = await peer.createOffer();
      await peer.setLocalDescription(offer);
      await waitForIce(peer, env.iceTimeoutMs ?? 10_000);
      if (this.closing) return false;

      const sdp = peer.localDescription?.sdp;
      if (!sdp) throw new Error('missing local SDP offer');
      const answer = await env.commands.webrtcOffer(role, sdp);
      if (this.closing) return false;
      if (!answer || typeof answer.sdpAnswer !== 'string' || answer.sdpAnswer === '') {
        throw new Error('live_webrtc_offer returned no SDP answer');
      }
      await peer.setRemoteDescription({ type: 'answer', sdp: answer.sdpAnswer });
      if (this.closing) return false;

      this.update({ phase: peer.connectionState === 'connected' ? 'connected' : 'negotiated', sessionId: answer.sessionId ?? null });
      if (peer.connectionState === 'connected') this.report('connected');
      return true;
    } catch (raw) {
      if (this.closing) return false;
      this.fail(errorText(raw));
      return false;
    }
  }

  /** A `live-pcm-in` chunk, decoded. Dropped until the input exists. */
  push(samples: Float32Array): void {
    this.input?.push(samples);
  }

  /** Step 6, on `live-media-close`. Rust already knows; nothing is reported. */
  close(): void {
    if (this.closing) return;
    this.closing = true;
    this.teardown();
    this.update({ phase: 'closed' });
  }

  private fail(detail: string): void {
    this.update({ phase: 'failed', detail });
    this.report('failed', detail);
    this.closing = true;
    this.teardown();
  }

  private teardown(): void {
    try {
      this.channel?.close();
    } catch {
      // Already closed.
    }
    this.output?.close();
    this.input?.close();
    this.peer?.close();
    this.channel = null;
    this.output = null;
    this.input = null;
    this.peer = null;
    this.transceiver = null;
  }

  private onTrack(event: unknown): void {
    const { track, streams } = event as { track?: MediaStreamTrack; streams?: readonly MediaStream[] };
    if (!track || track.kind !== 'audio' || this.output || this.closing) return;
    const stream = streams?.[0] ?? new MediaStream([track]);
    void this.env
      .createOutput(stream, this.open, (pcm) => {
        if (this.open.tapOutput && !this.closing) {
          void this.env.commands.outputPcm(this.role, pcm).catch(() => undefined);
        }
      })
      .then((output) => {
        if (this.closing) output.close();
        else this.output = output;
      })
      .catch((raw: unknown) => this.env.warn?.(`output: ${errorText(raw)}`));
  }

  private onConnectionState(): void {
    const state = this.peer?.connectionState;
    if (this.closing || !state) return;
    if (state === 'connected') {
      this.update({ phase: 'connected' });
      this.report('connected');
    } else if (state === 'failed') {
      this.fail('peer connection failed');
    }
  }

  private onChannelMessage(data: unknown): void {
    if (typeof data !== 'string') return;
    try {
      const event = JSON.parse(data) as { type?: unknown };
      if (event.type === 'session.started') this.update({ started: true });
    } catch {
      // Not ours to parse; Rust reads every event over the sideband.
    }
  }

  private report(state: 'connected' | 'failed' | 'closed', detail?: string): void {
    if (this.reported === state || this.reported === 'failed') return;
    this.reported = state;
    void this.env.commands.mediaState(this.role, state, detail).catch(() => {
      // Rust may be gone (app closing); nothing else to tell.
    });
  }

  private update(patch: Partial<PeerStatus>): void {
    this.status = { ...this.status, ...patch };
    this.onStatus(this.status);
  }
}

/** Resolves when ICE gathering is complete; rejects after `timeoutMs`. */
export function waitForIce(peer: PeerLike, timeoutMs: number): Promise<void> {
  if (peer.iceGatheringState === 'complete') return Promise.resolve();
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => {
      peer.removeEventListener('icegatheringstatechange', onState);
      reject(new Error('timed out while gathering ICE candidates'));
    }, timeoutMs);
    function onState(): void {
      if (peer.iceGatheringState !== 'complete') return;
      clearTimeout(timer);
      peer.removeEventListener('icegatheringstatechange', onState);
      resolve();
    }
    peer.addEventListener('icegatheringstatechange', onState);
  });
}

/** Browser implementation of `preferH264` (official guide: H.264 video in the offer). */
export function preferH264(transceiver: TransceiverLike): void {
  const capabilities = typeof RTCRtpSender !== 'undefined' ? RTCRtpSender.getCapabilities?.('video') : null;
  if (!capabilities || !transceiver.setCodecPreferences) return;
  const codecs = capabilities.codecs;
  const h264 = codecs.filter((codec) => codec.mimeType.toLowerCase() === 'video/h264');
  if (h264.length === 0) return;
  const rest = codecs.filter((codec) => codec.mimeType.toLowerCase() !== 'video/h264');
  try {
    transceiver.setCodecPreferences([...h264, ...rest]);
  } catch {
    // Keep the browser's order.
  }
}
