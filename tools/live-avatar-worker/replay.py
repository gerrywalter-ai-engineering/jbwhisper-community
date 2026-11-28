"""Replay a captured GPT-Live answer to a worker at its real timing.

  python replay.py <captured.json> [ws://127.0.0.1:8765]

Measures how long after the answer's first spoken chunk is sent the worker's
first speech frame for it arrives: the part of the voice's wait the worker
itself causes.
"""

from __future__ import annotations

import asyncio
import base64
import json
import sys
import time

import numpy as np
import websockets


def to16k(pcm24: bytes) -> np.ndarray:
    samples = np.frombuffer(pcm24, dtype="<i2").astype(np.float32) / 32768.0
    positions = np.arange(0, len(samples), 1.5)
    return np.interp(positions, np.arange(len(samples)), samples).astype(np.float32)


async def main(path: str, url: str) -> None:
    capture = json.load(open(path, encoding="utf-8"))
    async with websockets.connect(url, max_size=2**22) as ws:
        json.loads(await ws.recv())
        await ws.send(json.dumps({"type": "hello", "sample_rate": 16000}))
        sent = 0
        first_voiced: tuple[int, float] | None = None
        arrivals: list[tuple[int, float]] = []

        async def receive() -> None:
            async for message in ws:
                if isinstance(message, bytes):
                    value = int.from_bytes(message[:8], "little")
                    if value:
                        arrivals.append((value - 1, time.perf_counter()))

        listener = asyncio.create_task(receive())
        start = time.perf_counter()
        t0 = capture["chunks"][0]["t"]
        for chunk in capture["chunks"]:
            due = start + (chunk["t"] - t0) / 1000
            await asyncio.sleep(max(0.0, due - time.perf_counter()))
            audio = to16k(base64.b64decode(chunk["pcm"]))
            if first_voiced is None and float(np.sqrt(np.mean(audio**2))) >= 0.01:
                first_voiced = (sent, time.perf_counter())
            await ws.send((np.clip(audio, -1, 1) * 32767).astype("<i2").tobytes())
            sent += len(audio)
        await asyncio.sleep(1.0)
        listener.cancel()
        assert first_voiced is not None, "no speech in the capture"
        sample, at = first_voiced
        first = next(((s, t) for s, t in arrivals if s >= sample), None)
        print(f"speech frames: {len(arrivals)}")
        if first:
            print(f"first speech frame {first[0] - sample} samples after the first spoken chunk, "
                  f"{(first[1] - at) * 1000:.0f} ms after it was sent")


if __name__ == "__main__":
    asyncio.run(main(sys.argv[1], sys.argv[2] if len(sys.argv) > 2 else "ws://127.0.0.1:8765"))
