/*
 * AudioWorklet processors for the GPT-Live WebRTC PCM bridge (spec
 * update-gpt-1.2_01, "PCM bridge"). Served from the app itself, so the
 * content security policy's script-src 'self' covers it.
 *
 * jbw-pcm-player: plays Float32 chunks posted on its port (the decoded
 *   `live-pcm-in` audio) into its output, which feeds a
 *   MediaStreamAudioDestinationNode — that track is what GPT-Live hears.
 *   Underruns play silence; more than `maxQueueSeconds` queued drops the
 *   oldest audio so the peer never drifts behind real time.
 *
 * jbw-pcm-tap: mixes its input to mono and posts Float32 blocks of
 *   `frames` samples (20 ms at 24 kHz by default) to the main thread, which
 *   turns them into PCM16 for `live_output_pcm`.
 *
 * Conversions live in src/live/media/pcm.ts; this file only moves samples.
 */

class JbwPcmPlayer extends AudioWorkletProcessor {
  constructor(options) {
    super();
    const seconds = (options && options.processorOptions && options.processorOptions.maxQueueSeconds) || 0.5;
    this.maxQueued = Math.max(1, Math.round(seconds * sampleRate));
    this.queue = [];
    this.offset = 0;
    this.queued = 0;
    this.port.onmessage = (event) => {
      const data = event.data;
      if (data === 'flush') {
        this.queue = [];
        this.offset = 0;
        this.queued = 0;
        return;
      }
      if (!(data instanceof Float32Array) || data.length === 0) return;
      this.queue.push(data);
      this.queued += data.length;
      while (this.queued > this.maxQueued && this.queue.length > 1) {
        const dropped = this.queue.shift();
        this.queued -= dropped.length - this.offset;
        this.offset = 0;
      }
    };
  }

  process(_inputs, outputs) {
    const output = outputs[0];
    if (!output || output.length === 0) return true;
    const channel = output[0];
    let written = 0;
    while (written < channel.length && this.queue.length > 0) {
      const head = this.queue[0];
      const take = Math.min(channel.length - written, head.length - this.offset);
      channel.set(head.subarray(this.offset, this.offset + take), written);
      written += take;
      this.offset += take;
      this.queued -= take;
      if (this.offset >= head.length) {
        this.queue.shift();
        this.offset = 0;
      }
    }
    if (written < channel.length) channel.fill(0, written);
    for (let c = 1; c < output.length; c += 1) output[c].set(channel);
    return true;
  }
}

class JbwPcmTap extends AudioWorkletProcessor {
  constructor(options) {
    super();
    const frames = (options && options.processorOptions && options.processorOptions.frames) || 480;
    this.frames = frames;
    this.buffer = new Float32Array(frames);
    this.filled = 0;
  }

  process(inputs) {
    const input = inputs[0];
    if (!input || input.length === 0) return true;
    const length = input[0].length;
    const channels = input.length;
    for (let i = 0; i < length; i += 1) {
      let sum = 0;
      for (let c = 0; c < channels; c += 1) sum += input[c][i];
      this.buffer[this.filled] = sum / channels;
      this.filled += 1;
      if (this.filled === this.frames) {
        const block = this.buffer;
        this.port.postMessage(block, [block.buffer]);
        this.buffer = new Float32Array(this.frames);
        this.filled = 0;
      }
    }
    return true;
  }
}

registerProcessor('jbw-pcm-player', JbwPcmPlayer);
registerProcessor('jbw-pcm-tap', JbwPcmTap);
