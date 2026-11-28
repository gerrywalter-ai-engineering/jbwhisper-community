"""Talk to a running worker like the avatar window does, and measure the sync.

  python selftest.py ws://127.0.0.1:8765 --answers 3

Sends answers the way GPT-Live does (faster than real time, in chunks), with
a pause between them. For each answer it measures what the person will feel:
how long the voice waits for the answer's first video frame (the window holds
GPT-Live's audio exactly that long), and whether the answer's video keeps up
at the frame rate. Exits non-zero when the worker misbehaves.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import sys
import time

import numpy as np
import websockets

RATE = 16000


def answer_audio(seconds: float) -> np.ndarray:
    """A voiced test signal with a syllable rhythm."""
    t = np.arange(int(seconds * RATE)) / RATE
    envelope = 0.5 * (1 + np.sin(2 * np.pi * 3 * t))
    return (0.3 * envelope * np.sin(2 * np.pi * 180 * t)).astype(np.float32)


async def run(url: str, answers: int, answer_seconds: float) -> int:
    async with websockets.connect(url, max_size=2**22) as ws:
        ready = json.loads(await ws.recv())
        assert ready.get("type") == "ready", ready
        await ws.send(json.dumps({"type": "hello", "sample_rate": RATE}))
        fps = ready["fps"]
        starts: list[tuple[int, int, float]] = []  # (first sample, end sample, sent at)
        frames = 0
        speech: dict[int, list[float]] = {}  # answer index -> speech frame arrival times
        first_frame: dict[int, float] = {}
        done = asyncio.Event()

        async def send() -> None:
            sample = 0
            for _ in range(answers):
                audio = answer_audio(answer_seconds)
                starts.append((sample, sample + len(audio), time.perf_counter()))
                # GPT-Live delivers faster than real time: 100 ms chunks every 40 ms.
                for start in range(0, len(audio), 1600):
                    await ws.send((audio[start : start + 1600] * 32767).astype("<i2").tobytes())
                    await asyncio.sleep(0.04)
                sample += len(audio)
                await asyncio.sleep(answer_seconds + 1.0)  # played out, then a pause
            done.set()

        sender = asyncio.create_task(send())
        started = time.perf_counter()
        while not (done.is_set() and time.perf_counter() - started > 1):
            try:
                message = await asyncio.wait_for(ws.recv(), timeout=5)
            except asyncio.TimeoutError:
                break
            if isinstance(message, str):
                continue
            assert message[8:10] == b"\xff\xd8", "frame is not a JPEG"
            frames += 1
            value = int.from_bytes(message[:8], "little")
            if value == 0:
                continue  # idle frame
            offset = value - 1
            for index, (first, end, _) in enumerate(starts):
                if first <= offset < end:
                    speech.setdefault(index, []).append(time.perf_counter())
                    first_frame.setdefault(index, time.perf_counter())
            if done.is_set():
                break
        await sender
        elapsed = time.perf_counter() - started

        print(f"engine={ready.get('engine')} {ready['width']}x{ready['height']} target {fps} fps")
        print(f"overall fps={frames / elapsed:.1f}")
        ok = frames / elapsed >= fps * 0.85
        waits = []
        for index, (first, end, sent_at) in enumerate(starts):
            arrivals = speech.get(index, [])
            expected = (end - first) / RATE * fps
            if not arrivals:
                print(f"answer {index + 1}: NO speech frames")
                ok = False
                continue
            wait = (first_frame[index] - sent_at) * 1000
            waits.append(wait)
            span = arrivals[-1] - arrivals[0]
            video_fps = (len(arrivals) - 1) / span if span > 0 else 0
            covered = len(arrivals) / expected
            print(
                f"answer {index + 1}: voice waits {wait:.0f} ms for video, "
                f"{len(arrivals)}/{expected:.0f} frames ({covered:.0%}), video {video_fps:.1f} fps"
            )
            ok = ok and covered >= 0.95 and video_fps >= fps * 0.85
        if waits:
            print(f"voice wait median {np.median(waits):.0f} ms, max {max(waits):.0f} ms")
        print("PASS" if ok else "FAIL")
        return 0 if ok else 1


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("url", nargs="?", default="ws://127.0.0.1:8765")
    parser.add_argument("--answers", type=int, default=3)
    parser.add_argument("--seconds", type=float, default=2.0, help="length of each answer")
    args = parser.parse_args()
    sys.exit(asyncio.run(run(args.url, args.answers, args.seconds)))
