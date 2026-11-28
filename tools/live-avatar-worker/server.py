"""JBWhisper live avatar worker (experimental).

A WebSocket server the JBWhisper avatar window streams Agent 02's voice to,
answering with lip-synced JPEG frames. One continuous session per connection:
idle frames keep coming between answers, so the face never freezes.

Protocol (see docs/live-avatar.md):
  client -> server  text  {"type": "hello", "sample_rate": 16000}
                    binary PCM16 LE mono 16 kHz
                    text  "SKIP"   drop audio not yet rendered
                    text  {"type": "answer", "sample": n, "lead_ms": ms}
                           an answer starts at 16 kHz offset n and its
                           first frame shows ~ms from now (the window's
                           hold): its face continues the idle motion there
                    text  {"type": "shutdown", "token": t}
                           JBWhisper closed: the worker stops at once (only
                           with the run's own --stop-token), so the Kaggle
                           run ends and frees its GPU
                    text  {"type": "enhance", "on": bool, "parts": {"sharp", "detail",
                           "crisp", "smooth": bool}}  experimental lip-sync
                           enhancement, applied from the next window (never
                           mid-window); off is the unchanged path
                    text  {"type": "voice_ref", "lang": "de"|"en", "text": transcript,
                           "audio": base64 wav/flac}   experimental own voice:
                           the person's own voice sample (never GPT-Live audio)
                    text  {"type": "say", "id": n, "lang": .., "text": ..}  speak
                           Agent 02's answer text in the person's voice; the
                           speech is lip-synced here and sent to the window
                    text  {"type": "voice_cancel"}  drop what is not spoken yet
  server -> client  text  {"type": "ready", "fps": .., "width": .., "height": .., "engine": ..}
                    binary 8-byte LE value + JPEG: the frame's 16 kHz sample
                           offset + 1 for speech, 0 for an idle frame
                    text  {"type": "stats", ...} every few seconds
                    binary 8-byte LE (16 kHz offset | 1<<62) + PCM16 24 kHz mono:
                           own-voice speech, to play; its frames carry the
                           same offsets as any speech frame
                    text  {"type": "voice_state", "state": .., "detail": ..}
                    text  {"type": "enhance_state", "on": .., "applied": {..}, "reason": ..}
                           what the worker really applies (e.g. "sharp" limited
                           when the GPUs cannot keep real time with it)

Run:
  python server.py --engine mock                 # CPU, any machine, free
  python server.py --engine musetalk --avatar-id me --musetalk-dir ../MuseTalk
"""

from __future__ import annotations

import argparse
import asyncio
import gc
import json
import logging
import time

import numpy as np
import websockets

from engines import load_engine
from own_voice import OwnVoice

log = logging.getLogger("avatar-worker")
SAMPLE_RATE = 16000
# Garbage collection pauses: the longest full collection since the last stats
# message (seconds). The face stopped for ~0.5 s every 11-22 s on Kaggle
# (2026-11-24); gen-2 collections over the engine's many objects fit that.
GC_MAX = [0.0]
_gc_started = [0.0]


def _gc_timer(phase: str, info: dict) -> None:
    if info.get("generation") != 2:
        return
    if phase == "start":
        _gc_started[0] = time.perf_counter()
    else:
        GC_MAX[0] = max(GC_MAX[0], time.perf_counter() - _gc_started[0])


gc.callbacks.append(_gc_timer)

# Idle frames carry their place in the idle cycle: IDLE_FLAG | position. The
# window keeps them and goes on showing the cycle by itself when the network
# stalls (~0.5 s every 10-20 s from Kaggle, 2026-11-24), so the face never
# freezes; the worker's idle clock is wall time, so it resumes in step.
# Mirror connections (`?mirror=1`): a second WebSocket from the same window.
# Every frame of the session goes out on both; the window takes whichever
# arrives first. One TCP connection stalling on a lost packet (~0.5 s every
# 10-20 s from Kaggle, 2026-11-24) then no longer stops the face.
MIRRORS: set = set()

IDLE_FLAG = 1 << 52  # below 2**53: exact as a JavaScript number

SILENCE_LEVEL = 0.01  # the same speech threshold the avatar window uses
# What renders as a quiet face: only real silence. GPT-Live streams exact zeros
# between answers, but its conversational voice has syllables under 0.01 RMS
# in a short window - rendered as idle, the mouth stayed shut mid-sentence
# (2026-11-25: lips in only 33-64 of 100 speech seconds).
RENDER_SILENCE_LEVEL = 0.001
# Audio on each side of a window that its features see but that renders no
# frames: MuseTalk reads ±2 feature steps around every frame, and a window cut
# out alone guessed its first and last mouth shapes blind (a small stumble at
# every window edge, every 0.6 s).
CONTEXT_SAMPLES = 3200  # 0.2 s
# The avatar's motion follows the clock, not a counter: idle and speech frames
# are taken from the same place in the person's video at the same moment, so
# the face never jumps when an answer starts or ends.
CLOCK_START = time.perf_counter()
# A pause inside an answer (between sentences, its last breath) is filled with
# the person's own idle frames at the right moments, scheduled with the voice
# like speech frames: no GPU work, and the face never stands still while the
# voice pauses. Longer silence is the gap between answers: skipped.
PAUSE_FILL_SAMPLES = 2 * SAMPLE_RATE
# Experimental lip-sync enhancement parts and what a new session starts with.
ENHANCE_PARTS = ("sharp", "detail", "crisp", "smooth")
# "sharp" (MuseTalk's full decoder) costs GPU time: a window may use at most
# this share of the time its GPU has for it (windows take turns between the
# GPUs), or "sharp" is switched off - the voice and the frame rate come first.
SHARP_BUDGET = 0.85
# A limited "sharp" is tried again at an answer's start, at most this often.
SHARP_RETRY_SECONDS = 60.0
# Own-voice speech sent to the window: its 16 kHz offset carries this flag.
AUDIO_FLAG = 1 << 62
# Own-voice speech after this long a pause starts a new answer.
VOICE_ANSWER_GAP = 1.0
# The window shows an answer's first frame about this long after its speech
# reaches it (its hold for the video, plus the jitter buffer).
VOICE_FIRST_FRAME_LEAD = 1.0
OWN_VOICE: OwnVoice | None = None


class Session:
    """One connected avatar window."""

    def __init__(self, ws, engine, fps: int, stop_token: str = "", on_shutdown=None) -> None:
        self.ws = ws
        self.stop_token = stop_token
        self.on_shutdown = on_shutdown
        self.engine = engine
        self.fps = fps
        cycle = getattr(engine, "idle_cycle", None)
        self.idle_cycle = int(cycle()) if callable(cycle) else 0
        self.samples_per_frame = SAMPLE_RATE // fps
        self.pending = np.zeros(0, dtype=np.float32)  # audio not yet rendered
        self.pending_offset = 0  # sample offset of pending[0]
        self.received = 0
        self.last_audio = 0.0
        self.frames: asyncio.Queue[tuple[int, bytes]] = asyncio.Queue()
        self.generation = 0  # bumped by SKIP; stale renders are dropped
        self.answer_restart = False
        self.sent = 0
        self.render_ms: list[float] = []
        self.history = np.zeros(0, dtype=np.float32)  # audio just before pending[0]
        # (sample offset, video position) where the current answer starts.
        self.origin: tuple[int, int] | None = None
        self.last_speech_end = 0  # sample offset after the last spoken window
        # Until then the window still shows the idle face (its hold): idle
        # frames keep coming even while speech frames are sent ahead.
        self.speech_shows_at = 0.0
        # The experimental lip-sync enhancement this window asked for (off
        # until it says otherwise: then everything runs as before).
        self.enhance_on = False
        self.enhance_parts = {part: False for part in ENHANCE_PARTS}
        self.sharp_limited_at: float | None = None
        self.sharp_loads: list[float] = []
        self.enhance_reason = ""
        self.enhance_changed = False
        # Experimental own voice: the answer being spoken, and when its last
        # speech came from the voice service.
        self.voice_job = 0
        self.voice_last_audio = 0.0
        if OWN_VOICE is not None:
            OWN_VOICE.listener = (asyncio.get_event_loop(), self.on_voice)

    def voice_state(self) -> dict:
        if OWN_VOICE is None:
            return {"type": "voice_state", "state": "off", "detail": "this worker has no voice service"}
        return {"type": "voice_state", "state": OWN_VOICE.state, "detail": OWN_VOICE.detail}

    def on_voice(self, kind: str, *args) -> None:
        """A message from the voice service, on the event loop."""
        if kind == "state":
            asyncio.ensure_future(self.ws.send(json.dumps(self.voice_state())))
        elif kind == "audio":
            job_id, pcm24 = args
            if job_id != self.voice_job:
                return
            self.voice_audio(pcm24)
        elif kind == "error":
            asyncio.ensure_future(self.ws.send(json.dumps({"type": "voice_state", "state": "error", "detail": args[0]})))

    def voice_audio(self, pcm24: bytes) -> None:
        """Own-voice speech: rendered like any answer audio, and sent to the
        window with the offset its frames will carry."""
        from scipy.signal import resample_poly

        speech24 = np.frombuffer(pcm24, dtype="<i2").astype(np.float32) / 32768.0
        samples = resample_poly(speech24, 2, 3).astype(np.float32)  # 24 kHz -> 16 kHz
        now = time.perf_counter()
        offset = self.received
        if now - self.voice_last_audio > VOICE_ANSWER_GAP:
            # A new answer: its face continues the idle motion where the
            # window will show the first frame.
            self.origin = (offset, self.position(now + VOICE_FIRST_FRAME_LEAD))
            self.speech_shows_at = now + VOICE_FIRST_FRAME_LEAD
        self.voice_last_audio = now
        if not len(self.pending):
            self.pending_offset = offset
        self.pending = np.concatenate([self.pending, samples])
        self.received += len(samples)
        self.last_audio = now
        header = (offset | AUDIO_FLAG).to_bytes(8, "little")
        asyncio.ensure_future(self.ws.send(header + pcm24))
        for mirror in list(MIRRORS):
            asyncio.ensure_future(_send_quietly(mirror, header + pcm24))

    def enhance_for_window(self) -> dict | None:
        """The parts a window cut now renders with; None while off."""
        if not self.enhance_on:
            return None
        parts = dict(self.enhance_parts)
        if self.sharp_limited_at is not None:
            parts["sharp"] = False
        return parts if any(parts.values()) else None

    def idle_quality(self) -> int | None:
        """The idle face looks like the enhanced speaking face (JPEG quality)."""
        parts = self.enhance_for_window()
        return 90 if parts and parts.get("crisp") else None

    def enhance_state(self) -> dict:
        applied: dict[str, object] = {}
        for part in ENHANCE_PARTS:
            wanted = self.enhance_on and self.enhance_parts.get(part, False)
            applied[part] = "limited" if wanted and part == "sharp" and self.sharp_limited_at is not None else wanted
        return {"type": "enhance_state", "on": self.enhance_on, "applied": applied, "reason": self.enhance_reason}

    def sharp_load(self, ratio: float) -> None:
        """A window rendered with "sharp" used `ratio` of its GPU's time."""
        self.sharp_loads = (self.sharp_loads + [ratio])[-3:]
        if self.sharp_limited_at is None and sum(load > SHARP_BUDGET for load in self.sharp_loads) >= 2:
            self.sharp_limited_at = time.perf_counter()
            self.enhance_reason = f"sharp: the GPUs need {max(self.sharp_loads):.0%} of real time with it"
            self.enhance_changed = True
            log.info("enhancement: %s - sharp switched off", self.enhance_reason)

    def position(self, at: float) -> int:
        """Where in the person's video the face is at perf time `at`."""
        return int((at - CLOCK_START) * self.fps)

    async def receive(self) -> None:
        async for message in self.ws:
            if isinstance(message, str):
                if message == "SKIP":
                    self.answer_restart = True
                    self.generation += 1
                    self.pending_offset = self.received
                    self.pending = np.zeros(0, dtype=np.float32)
                    while not self.frames.empty():
                        self.frames.get_nowait()
                    self.origin = None
                    self.speech_shows_at = 0.0
                    if OWN_VOICE is not None:
                        # Interrupted: the own voice stops too.
                        OWN_VOICE.cancel(self.voice_job)
                        self.voice_job += 1_000_000
                    continue
                data = json.loads(message)
                if data.get("type") == "hello" and data.get("sample_rate") != SAMPLE_RATE:
                    await self.ws.send(json.dumps({"type": "error", "message": "send 16 kHz PCM16"}))
                elif data.get("type") == "shutdown":
                    if self.stop_token and data.get("token") == self.stop_token and self.on_shutdown:
                        log.info("JBWhisper closed: stopping the worker")
                        self.on_shutdown()
                elif data.get("type") == "answer":
                    lead = min(max(float(data.get("lead_ms", 1000)), 0.0), 5000.0) / 1000
                    now = time.perf_counter()
                    self.origin = (int(data.get("sample", self.received)), self.position(now + lead))
                    self.speech_shows_at = now + lead
                    if self.sharp_limited_at is not None and now - self.sharp_limited_at > SHARP_RETRY_SECONDS:
                        # Try "sharp" again with this answer.
                        self.sharp_limited_at = None
                        self.sharp_loads = []
                        self.enhance_reason = ""
                        self.enhance_changed = True
                elif data.get("type") == "voice_ref" and OWN_VOICE is not None:
                    import base64

                    OWN_VOICE.set_ref(str(data.get("lang", "de")), str(data.get("text", "")),
                                      base64.b64decode(data.get("audio", "")))
                    OWN_VOICE.ensure_started()
                    await self.ws.send(json.dumps(self.voice_state()))
                elif data.get("type") == "say":
                    job_id = int(data.get("id", 0))
                    if job_id != self.voice_job:
                        if OWN_VOICE is not None:
                            OWN_VOICE.cancel(self.voice_job)
                        self.voice_job = job_id
                    if OWN_VOICE is None or not OWN_VOICE.say(job_id, str(data.get("lang", "de")), str(data.get("text", ""))):
                        if OWN_VOICE is not None:
                            OWN_VOICE.ensure_started()
                        await self.ws.send(json.dumps(self.voice_state()))
                elif data.get("type") == "voice_cancel":
                    if OWN_VOICE is not None:
                        OWN_VOICE.cancel(self.voice_job)
                    self.voice_job += 1_000_000  # whatever still comes for it is dropped
                elif data.get("type") == "enhance":
                    parts = data.get("parts") if isinstance(data.get("parts"), dict) else {}
                    self.enhance_on = bool(data.get("on"))
                    self.enhance_parts = {part: bool(parts.get(part, False)) for part in ENHANCE_PARTS}
                    log.info("enhancement %s %s", "on" if self.enhance_on else "off", self.enhance_parts)
                    await self.ws.send(json.dumps(self.enhance_state()))
                continue
            samples = np.frombuffer(message, dtype="<i2").astype(np.float32) / 32768.0
            self.pending = np.concatenate([self.pending, samples])
            self.received += len(samples)
            self.last_audio = time.perf_counter()

    async def render(self) -> None:
        """Turn pending audio into frames, a window at a time, off the event loop.

        With several model replicas (one per GPU) consecutive windows render
        in parallel; their frames still go out in order.
        """
        regular = self.engine.window_frames * self.samples_per_frame
        # An answer's first window is short: its first frame is what the
        # client holds the voice for, so it comes as early as possible.
        first = min(regular, getattr(self.engine, "first_window_frames", 4) * self.samples_per_frame)
        parallel = len(getattr(self.engine, "replicas", [None]))
        inflight: list[tuple[asyncio.Task, int, int]] = []
        turn = 0
        # The short first window only once per answer: on the direct route the
        # voice arrives in real time, the worker catches up after every window,
        # and "first window whenever caught up" rendered 2-frame windows all
        # through the answer - too slow, so the lips fell behind and stuttered.
        answer_start = True
        while True:
            # Hand finished windows on, in order.
            while inflight and inflight[0][0].done():
                task, offset, generation = inflight.pop(0)
                frames = task.result()
                if generation == self.generation:
                    for index, jpeg in enumerate(frames):
                        await self.frames.put((offset + index * self.samples_per_frame + 1, jpeg))
            busy = len(inflight) >= parallel
            if self.answer_restart:  # interrupted (SKIP): a new answer comes
                self.answer_restart = False
                answer_start = True
            window = first if answer_start and self.frames.empty() and not inflight else regular
            # A full window as soon as it is there; whatever is left once the
            # voice has paused briefly (an answer's last words).
            if not busy and len(self.pending) >= window:
                take = window
            elif not busy and len(self.pending) and time.perf_counter() - self.last_audio > 0.15:
                take = len(self.pending)
            else:
                await asyncio.sleep(0.005)
                continue
            chunk, offset = self.pending[:take], self.pending_offset
            # The neighbours this window's features see: what came before, and
            # whatever of the next audio is already here (never waited for).
            left = self.history[-CONTEXT_SAMPLES:]
            left = left[len(left) % self.samples_per_frame:]
            right = self.pending[take : take + CONTEXT_SAMPLES].copy()
            self.pending = self.pending[take:]
            self.pending_offset += take
            self.history = np.concatenate([self.history, chunk])[-CONTEXT_SAMPLES:]
            # GPT-Live streams silence between (and before) answers. Rendering
            # it only queues frames the next answer would wait behind; idle
            # frames already show a quiet face.
            silent = float(np.sqrt(np.mean(chunk**2))) < RENDER_SILENCE_LEVEL
            # Silence ends an answer: the next one starts with a short window.
            answer_start = silent
            if silent:
                if (
                    self.origin is not None
                    and self.last_speech_end >= self.origin[0]
                    and offset - self.last_speech_end < PAUSE_FILL_SAMPLES
                ):
                    start = self.origin[1] + (offset - self.origin[0]) // self.samples_per_frame
                    count = self.engine.frames_for(take)
                    idle_at = self.engine.idle_at
                    quality = self.idle_quality()
                    if quality is None:
                        job = asyncio.to_thread(lambda s=start, n=count: [idle_at(s + i) for i in range(n)])
                    else:
                        job = asyncio.to_thread(lambda s=start, n=count, q=quality: [idle_at(s + i, q) for i in range(n)])
                    inflight.append((asyncio.create_task(job), offset, self.generation))
                continue
            # The answer's face starts where the idle face will be when the
            # window shows it, and then runs on frame by frame with the audio.
            # A window that sent no "answer" (older JBWhisper) gets one second.
            if (
                self.origin is None
                or offset + take <= self.origin[0]
                or offset - self.last_speech_end > 2 * SAMPLE_RATE
                and self.origin[0] < self.last_speech_end
            ):
                self.origin = (offset, self.position(time.perf_counter() + 1.0))
            start = self.origin[1] + (offset - self.origin[0]) // self.samples_per_frame
            self.last_speech_end = offset + take
            enhance = self.enhance_for_window()
            if enhance is None:
                job = asyncio.to_thread(self.engine.speak, chunk, start, turn, left, right)
            else:
                job = asyncio.to_thread(self.engine.speak, chunk, start, turn, left, right, enhance)
            turn += 1
            started = time.perf_counter()
            task = asyncio.create_task(job)
            task.add_done_callback(lambda _t, s=started: self.render_ms.append((time.perf_counter() - s) * 1000))
            if enhance and enhance.get("sharp"):
                # The GPU time this window may use: its own length, times the
                # GPUs taking turns.
                budget = take / SAMPLE_RATE * max(1, parallel)
                task.add_done_callback(
                    lambda _t, s=started, b=budget: self.sharp_load((time.perf_counter() - s) / b)
                )
            inflight.append((task, offset, self.generation))

    async def stream(self) -> None:
        """Speech frames go out the moment they are rendered; idle frames keep
        a steady 1/fps clock when nothing is spoken.

        The avatar window shows every speech frame when the voice reaches its
        sample, so sending early costs nothing. Pacing speech frames here
        instead kept every delay in this queue for the rest of the answer
        (measured: frames seconds behind the voice with the GPUs ahead).
        """
        interval = 1.0 / self.fps
        next_idle = time.perf_counter()
        last_stats = next_idle
        last_send = next_idle
        max_gap = 0.0
        while True:
            try:
                offset, jpeg = await asyncio.wait_for(
                    self.frames.get(), timeout=max(0.0, next_idle - time.perf_counter())
                )
                # While an answer shows, no idle frame comes between. Before
                # that (the window's hold, speech frames sent ahead) the window
                # still shows the idle face, so idle frames keep their clock.
                if time.perf_counter() >= self.speech_shows_at:
                    next_idle = time.perf_counter() + interval * 3
            except asyncio.TimeoutError:
                quality = self.idle_quality()
                position = self.position(time.perf_counter())
                cycle = self.idle_cycle
                tag = IDLE_FLAG | (position % cycle) if cycle else 0
                if quality is None:
                    offset, jpeg = tag, self.engine.idle_at(position)
                else:
                    offset, jpeg = tag, self.engine.idle_at(position, quality)
                next_idle += interval
                if time.perf_counter() - next_idle > 1.0:  # far behind: resync, don't burst
                    next_idle = time.perf_counter() + interval
            data = int(offset).to_bytes(8, "little") + jpeg
            await self.ws.send(data)
            for mirror in list(MIRRORS):
                asyncio.create_task(_send_quietly(mirror, data))
            self.sent += 1
            sent_at = time.perf_counter()
            max_gap = max(max_gap, sent_at - last_send)
            last_send = sent_at
            if self.enhance_changed:
                self.enhance_changed = False
                await self.ws.send(json.dumps(self.enhance_state()))
            now = time.perf_counter()
            if now - last_stats > 5:
                last_stats = now
                recent = self.render_ms[-20:]
                await self.ws.send(json.dumps({
                    "type": "stats",
                    "frames_sent": self.sent,
                    "queued_frames": self.frames.qsize(),
                    "render_ms_avg": round(sum(recent) / len(recent), 1) if recent else None,
                    "window_frames": self.engine.window_frames,
                    "gpus": len(getattr(self.engine, "replicas", [None])),
                    "stages": getattr(self.engine, "timings", None),
                    "enhance": self.enhance_state()["applied"] if self.enhance_on else None,
                    # Where a pause comes from: the worker (a long send gap here,
                    # a long collection) or the tunnel (neither).
                    "max_send_gap_ms": round(max_gap * 1000),
                    "gc2_max_ms": round(GC_MAX[0] * 1000),
                }))
                max_gap = 0.0
                GC_MAX[0] = 0.0


async def _send_quietly(ws, data: bytes) -> None:
    """A mirror that closed or lags is only a mirror: nothing breaks."""
    try:
        await ws.send(data)
    except Exception:  # noqa: BLE001 - a lost mirror is fine
        MIRRORS.discard(ws)


async def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--engine", choices=["mock", "musetalk"], default="mock")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8765)
    parser.add_argument("--fps", type=int, default=25)
    parser.add_argument("--avatar-id", default="me", help="musetalk: prepared avatar id")
    parser.add_argument("--musetalk-dir", default="../MuseTalk", help="musetalk: repository checkout")
    parser.add_argument("--batch-size", type=int, default=0, help="GPU batch (0: the window size)")
    parser.add_argument("--window-frames", type=int, default=0, help="frames rendered per window (0: engine default)")
    parser.add_argument("--vae", choices=["tiny", "full"], default="tiny",
                        help="face decoder: TAESD (fast) or MuseTalk's sd-vae-ft-mse")
    parser.add_argument("--idle-minutes", type=float, default=0,
                        help="stop when no avatar window was connected for this long (0: never)")
    parser.add_argument("--max-minutes", type=float, default=0,
                        help="stop after this long whatever happens (0: never); free GPU time is limited")
    parser.add_argument("--tts-dir", default="",
                        help="experimental own voice: where kernel.py prepares the voice service (empty: none)")
    parser.add_argument("--stop-token", default="",
                        help="a {'type': 'shutdown'} message with this token stops the worker (empty: never)")
    args = parser.parse_args()
    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")

    global OWN_VOICE
    if args.tts_dir:
        OWN_VOICE = OwnVoice(args.tts_dir)
        OWN_VOICE.watch()
    engine = load_engine(args)
    if args.window_frames:
        engine.window_frames = args.window_frames
    # Warm up before the first answer: the first render pays for model and
    # kernel start-up (seconds on a GPU), and the voice would wait for it.
    warm = time.perf_counter()
    per_frame = SAMPLE_RATE // args.fps
    sizes = {engine.window_frames, getattr(engine, "first_window_frames", engine.window_frames)}
    for replica in range(len(getattr(engine, "replicas", [None]))):
        for frames in sizes:
            silent = np.zeros(frames * per_frame, dtype=np.float32)
            if hasattr(engine, "replicas"):
                engine.speak(silent, 0, replica)
                # The enhancement's paths too (MuseTalk's full decoder tunes its
                # kernels once): switching it on mid-interview never stalls.
                engine.speak(silent, 0, replica, None, None, {part: True for part in ENHANCE_PARTS})
            else:
                engine.speak(silent)
    engine.idle()
    log.info(
        "engine %s ready: %dx%d, warm-up %.0f ms",
        args.engine, engine.width, engine.height, (time.perf_counter() - warm) * 1000,
    )
    # Everything loaded so far (models, avatar pack) lives for the whole run:
    # moved out of the collector's reach, a full collection no longer walks it.
    gc.collect()
    gc.freeze()
    logging.info("gc frozen: %d objects kept out of collections", gc.get_freeze_count())

    connected = 0
    last_seen = time.monotonic()
    started = time.monotonic()
    shutdown = asyncio.Event()

    async def handle(ws) -> None:
        nonlocal connected, last_seen
        request = getattr(ws, "request", None)
        path = getattr(request, "path", None) or getattr(ws, "path", "") or ""
        if "mirror=1" in path:
            MIRRORS.add(ws)
            log.info("mirror connection open (%d)", len(MIRRORS))
            try:
                await ws.wait_closed()
            finally:
                MIRRORS.discard(ws)
            return
        connected += 1
        session = Session(ws, engine, args.fps, args.stop_token, shutdown.set)
        await ws.send(json.dumps({
            "type": "ready", "fps": args.fps, "width": engine.width,
            "height": engine.height, "engine": args.engine, "idle_frames": session.idle_cycle,
        }))
        tasks = [asyncio.create_task(job()) for job in (session.receive, session.render, session.stream)]
        try:
            done, _ = await asyncio.wait(tasks, return_when=asyncio.FIRST_COMPLETED)
            for task in done:
                if task.exception() and not isinstance(task.exception(), websockets.ConnectionClosed):
                    log.error("session ended: %r", task.exception())
        finally:
            for task in tasks:
                task.cancel()
        log.info("window disconnected after %d frames", session.sent)
        connected -= 1
        last_seen = time.monotonic()

    async with websockets.serve(handle, args.host, args.port, max_size=2**22):
        log.info("listening on ws://%s:%d", args.host, args.port)
        print("JBW_WORKER_READY", flush=True)
        # Free GPUs are counted in hours: stop when idle or past the limit.
        while True:
            try:
                await asyncio.wait_for(shutdown.wait(), timeout=10)
                log.info("stopped by JBWhisper")
                break
            except asyncio.TimeoutError:
                pass
            now = time.monotonic()
            if args.max_minutes and now - started > args.max_minutes * 60:
                log.info("max run time reached, stopping")
                break
            if args.idle_minutes and connected == 0 and now - last_seen > args.idle_minutes * 60:
                log.info("no avatar window for %.0f minutes, stopping", args.idle_minutes)
                break


if __name__ == "__main__":
    asyncio.run(main())
