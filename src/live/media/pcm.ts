/**
 * The PCM bridge's arithmetic: base64 PCM16 mono 24 kHz in and out.
 *
 * Pure functions only, so the chunk sizes Rust relies on (20 ms in, 20–40 ms
 * out) are pinned by tests rather than by whatever the audio thread happens to
 * hand over. The AudioWorklets in `public/live-media/` only move samples; every
 * conversion is here.
 */

/** The bridge's one sample rate (spec 01, PCM bridge). */
export const PCM_RATE = 24_000;
/** 20 ms at 24 kHz. */
export const CHUNK_20_MS = 480;
/** 40 ms at 24 kHz: the most one `live_output_pcm` call may carry. */
export const CHUNK_40_MS = 960;

/** Little-endian PCM16 bytes → samples in -1..1. */
export function pcm16ToFloat(bytes: Uint8Array): Float32Array {
  const count = Math.floor(bytes.length / 2);
  const out = new Float32Array(count);
  const view = new DataView(bytes.buffer, bytes.byteOffset, count * 2);
  for (let i = 0; i < count; i += 1) {
    out[i] = view.getInt16(i * 2, true) / 0x8000;
  }
  return out;
}

/** Samples in -1..1 → little-endian PCM16 bytes, clipped rather than wrapped. */
export function floatToPcm16(samples: Float32Array): Uint8Array {
  const out = new Uint8Array(samples.length * 2);
  const view = new DataView(out.buffer);
  for (let i = 0; i < samples.length; i += 1) {
    const s = Math.max(-1, Math.min(1, samples[i] ?? 0));
    view.setInt16(i * 2, s < 0 ? Math.round(s * 0x8000) : Math.round(s * 0x7fff), true);
  }
  return out;
}

export function base64ToBytes(base64: string): Uint8Array {
  const binary = atob(base64);
  const out = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) out[i] = binary.charCodeAt(i);
  return out;
}

export function bytesToBase64(bytes: Uint8Array): string {
  // In slices: String.fromCharCode with a whole second of audio as arguments
  // overflows the call stack.
  let binary = '';
  const step = 0x8000;
  for (let i = 0; i < bytes.length; i += step) {
    binary += String.fromCharCode(...bytes.subarray(i, i + step));
  }
  return btoa(binary);
}

/** A `live-pcm-in` payload → samples for the player worklet. */
export function decodePcmChunk(base64: string): Float32Array {
  return pcm16ToFloat(base64ToBytes(base64));
}

/**
 * Linear resampling, for a tap whose context could not run at 24 kHz.
 * Good enough for speech going to an avatar or a recording; never used on the
 * path GPT-Live hears.
 */
export function resampleLinear(input: Float32Array, fromRate: number, toRate: number): Float32Array {
  if (fromRate === toRate || input.length === 0) return input.slice();
  const ratio = fromRate / toRate;
  const length = Math.floor(input.length / ratio);
  const out = new Float32Array(length);
  for (let i = 0; i < length; i += 1) {
    const position = i * ratio;
    const left = Math.floor(position);
    const right = Math.min(left + 1, input.length - 1);
    const fraction = position - left;
    out[i] = (input[left] ?? 0) * (1 - fraction) + (input[right] ?? 0) * fraction;
  }
  return out;
}

/**
 * Collects whatever block size the audio thread delivers (128 frames, usually)
 * and hands out base64 PCM16 chunks of exactly `chunkSamples` each.
 */
export class PcmChunker {
  private readonly buffer: Float32Array;
  private filled = 0;

  constructor(
    private readonly chunkSamples: number = CHUNK_20_MS,
    private readonly emit: (base64: string) => void,
  ) {
    if (chunkSamples < CHUNK_20_MS || chunkSamples > CHUNK_40_MS) {
      throw new RangeError(`chunk must be 20–40 ms (${CHUNK_20_MS}–${CHUNK_40_MS} samples)`);
    }
    this.buffer = new Float32Array(chunkSamples);
  }

  push(samples: Float32Array): void {
    let offset = 0;
    while (offset < samples.length) {
      const take = Math.min(this.chunkSamples - this.filled, samples.length - offset);
      this.buffer.set(samples.subarray(offset, offset + take), this.filled);
      this.filled += take;
      offset += take;
      if (this.filled === this.chunkSamples) {
        this.emit(bytesToBase64(floatToPcm16(this.buffer)));
        this.filled = 0;
      }
    }
  }

  /** Samples held back, waiting for a full chunk. */
  get pending(): number {
    return this.filled;
  }

  /** Drop what is held: the stream ended, and half a chunk is not worth sending. */
  reset(): void {
    this.filled = 0;
  }
}
