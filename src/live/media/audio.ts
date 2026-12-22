/**
 * The browser side of the PCM bridge (spec 01): one 24 kHz AudioContext for
 * every role, a player worklet per role that turns `live-pcm-in` into the
 * peer connection's audio track, and an output stage that plays GPT-Live's
 * voice on the chosen device and/or taps it back to Rust as PCM16.
 *
 * The input track is not a microphone: no echo cancellation, noise
 * suppression or gain control is ever applied to it.
 */

import type { LiveMediaOpen } from './contract';
import { resolveSinkId } from './devices';
import { CHUNK_20_MS, PCM_RATE, PcmChunker, resampleLinear } from './pcm';

export const WORKLET_URL = '/live-media/pcm-worklets.js';

let shared: { context: AudioContext; ready: Promise<void> } | null = null;

/** The one context, with the worklets loaded. Recreated if it was closed. */
async function sharedContext(): Promise<AudioContext> {
  if (!shared || shared.context.state === 'closed') {
    const context = new AudioContext({ sampleRate: PCM_RATE, latencyHint: 'interactive' });
    shared = { context, ready: context.audioWorklet.addModule(WORKLET_URL) };
  }
  await shared.ready;
  // Autoplay policy may start it suspended; it must run for the track to carry sound.
  if (shared.context.state === 'suspended') {
    await shared.context.resume().catch(() => undefined);
  }
  return shared.context;
}

/** Resume after a user gesture, for a context the autoplay policy held back. */
export function resumeAudio(): void {
  if (shared && shared.context.state === 'suspended') void shared.context.resume().catch(() => undefined);
}

export interface PcmInput {
  track: MediaStreamTrack;
  stream: MediaStream;
  push(samples: Float32Array): void;
  close(): void;
}

/** The audio GPT-Live hears, fed from Rust. */
export async function createPcmInput(): Promise<PcmInput> {
  const context = await sharedContext();
  const player = new AudioWorkletNode(context, 'jbw-pcm-player', {
    numberOfInputs: 0,
    numberOfOutputs: 1,
    outputChannelCount: [1],
    processorOptions: { maxQueueSeconds: 0.5 },
  });
  const destination = context.createMediaStreamDestination();
  destination.channelCount = 1;
  player.connect(destination);
  const [track] = destination.stream.getAudioTracks();
  if (!track) throw new Error('no audio track from the PCM bridge');
  return {
    track,
    stream: destination.stream,
    push(samples) {
      player.port.postMessage(samples, [samples.buffer]);
    },
    close() {
      player.port.postMessage('flush');
      player.disconnect();
      track.stop();
    },
  };
}

export interface PcmOutput {
  close(): void;
}

/**
 * GPT-Live's voice: played on the chosen device when `playOutput`, tapped as
 * 20 ms PCM16 chunks when `tapOutput`.
 *
 * The element is attached even when nothing should be heard: Chromium only
 * pulls a remote WebRTC track through Web Audio while a media element holds
 * it, so a tap-only role gets a muted element.
 */
export async function createPcmOutput(
  stream: MediaStream,
  open: LiveMediaOpen,
  onPcm: (base64: string) => void,
  onWarning: (detail: string) => void,
): Promise<PcmOutput> {
  const element = new Audio();
  element.autoplay = true;
  element.srcObject = stream;
  element.muted = !open.playOutput;

  if (open.playOutput && open.outputDevice) {
    try {
      const devices = await navigator.mediaDevices.enumerateDevices();
      const sink = resolveSinkId(open.outputDevice, devices);
      if (sink === null) {
        onWarning(`output device not found: ${open.outputDevice}; playing on the default output`);
      } else {
        await (element as HTMLAudioElement & { setSinkId(id: string): Promise<void> }).setSinkId(sink);
      }
    } catch (raw) {
      onWarning(`setSinkId failed: ${String(raw)}`);
    }
  }
  void element.play().catch(() => onWarning('audio playback was blocked until the next click'));

  let tap: { node: AudioWorkletNode; source: MediaStreamAudioSourceNode; chunker: PcmChunker } | null = null;
  if (open.tapOutput) {
    const context = await sharedContext();
    const source = context.createMediaStreamSource(stream);
    const node = new AudioWorkletNode(context, 'jbw-pcm-tap', {
      numberOfInputs: 1,
      numberOfOutputs: 0,
      processorOptions: { frames: CHUNK_20_MS },
    });
    const chunker = new PcmChunker(CHUNK_20_MS, onPcm);
    node.port.onmessage = (event: MessageEvent<Float32Array>) => {
      const block = event.data;
      chunker.push(context.sampleRate === PCM_RATE ? block : resampleLinear(block, context.sampleRate, PCM_RATE));
    };
    source.connect(node);
    tap = { node, source, chunker };
  }

  return {
    close() {
      if (tap) {
        tap.source.disconnect();
        tap.node.port.onmessage = null;
        tap.node.disconnect();
        tap.chunker.reset();
      }
      element.pause();
      element.srcObject = null;
    },
  };
}
