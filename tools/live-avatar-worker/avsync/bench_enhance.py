"""Bench for the experimental lip-sync enhancement: the same captured GPT-Live
answer, played to one worker once per setting, compared frame by frame.

  python bench_enhance.py <wss://worker> <captured.json> <out dir>

For each setting (off, on, on with "smooth") it records every speech frame
with its 16 kHz offset, the worker's stats and enhance_state, and the gaps
between received frames. Then it finds the mouth area (where the face moves
most while speaking), measures sharpness there (variance of the Laplacian)
and writes report.json plus side-by-side pictures of the same moments.
"""

from __future__ import annotations

import asyncio
import base64
import json
import os
import sys
import time

import cv2
import numpy as np
import websockets

SETTINGS = [
    ("off", {"on": False, "parts": {}}),
    # The default since the first bench ("sharp" needs 263 % of real time on T4 x2).
    ("on", {"on": True, "parts": {"sharp": False, "detail": True, "crisp": True, "smooth": False}}),
    ("on-smooth", {"on": True, "parts": {"sharp": False, "detail": True, "crisp": True, "smooth": True}}),
]


def load_answer(path: str) -> list[tuple[float, bytes]]:
    """The capture's chunks as (ms, 16 kHz PCM16) - GPT-Live sends 24 kHz."""
    capture = json.load(open(path, encoding="utf-8"))
    chunks = []
    for chunk in capture["chunks"]:
        pcm = np.frombuffer(base64.b64decode(chunk["pcm"]), dtype="<i2").astype(np.float32)
        n = int(len(pcm) * 16000 / 24000)
        resampled = np.interp(np.linspace(0, len(pcm) - 1, n), np.arange(len(pcm)), pcm)
        chunks.append((chunk["t"], resampled.astype("<i2").tobytes()))
    return chunks


async def play(ws, chunks, setting: dict, base_sample: int) -> dict:
    """One answer with one setting; returns its frames and the worker's reports."""
    frames: dict[int, bytes] = {}
    received: list[float] = []
    stats: list[dict] = []
    states: list[dict] = []
    done = asyncio.Event()

    async def reader() -> None:
        async for message in ws:
            if isinstance(message, bytes):
                received.append(time.perf_counter())
                offset = int.from_bytes(message[:8], "little")
                if offset > 0:
                    frames[offset - 1 - base_sample] = message[8:]
            else:
                data = json.loads(message)
                if data.get("type") == "stats":
                    stats.append(data)
                elif data.get("type") == "enhance_state":
                    states.append(data)
            if done.is_set():
                return

    task = asyncio.create_task(reader())
    await ws.send(json.dumps({"type": "enhance", **setting}))
    await asyncio.sleep(1.5)
    await ws.send(json.dumps({"type": "answer", "sample": base_sample, "lead_ms": 1500}))
    start = time.perf_counter()
    first = chunks[0][0]
    sent = 0
    for at, pcm in chunks:
        delay = start + (at - first) / 1000 - time.perf_counter()
        if delay > 0:
            await asyncio.sleep(delay)
        await ws.send(pcm)
        sent += len(pcm) // 2
    # Silence after it, as GPT-Live streams it, while the last frames come.
    silence = np.zeros(1600, dtype="<i2").tobytes()
    for _ in range(40):
        await ws.send(silence)
        sent += 1600
        await asyncio.sleep(0.1)
    done.set()
    await asyncio.sleep(0.3)
    task.cancel()
    gaps = np.diff(received) * 1000 if len(received) > 1 else np.zeros(0)
    return {
        "frames": frames, "stats": stats, "states": states, "sent": sent,
        "gaps_over_150": int((gaps > 150).sum()), "max_gap_ms": float(gaps.max()) if len(gaps) else 0.0,
    }


def mouth_box(frames: list[np.ndarray]) -> tuple[int, int, int, int]:
    """Where the face changes most while speaking, below the eyes: the mouth
    and jaw. (Over the whole frame the glasses won: reflections and head
    movement vary more than the lips - the first bench measured the eyes.)"""
    stack = np.stack([cv2.cvtColor(frame, cv2.COLOR_BGR2GRAY).astype(np.float32) for frame in frames])
    spread = cv2.GaussianBlur(stack.std(axis=0), (0, 0), 6)
    h, w = spread.shape
    lower = np.zeros_like(spread)
    lower[int(h * 0.5) : int(h * 0.85), int(w * 0.25) : int(w * 0.75)] = 1
    spread = spread * lower
    mask = (spread > np.percentile(spread, 97)).astype(np.uint8)
    count, labels, boxes, _ = cv2.connectedComponentsWithStats(mask)
    if count < 2:
        h, w = spread.shape
        return w // 3, h // 2, 2 * w // 3, 3 * h // 4
    biggest = 1 + int(np.argmax(boxes[1:, cv2.CC_STAT_AREA]))
    x, y, w, h = boxes[biggest, :4]
    pad = 10
    return int(max(0, x - pad)), int(max(0, y - pad)), int(x + w + pad), int(y + h + pad)


def sharpness(frame: np.ndarray, box: tuple[int, int, int, int]) -> float:
    x1, y1, x2, y2 = box
    gray = cv2.cvtColor(frame[y1:y2, x1:x2], cv2.COLOR_BGR2GRAY)
    return float(cv2.Laplacian(gray, cv2.CV_64F).var())


async def main(url: str, capture: str, out: str) -> None:
    os.makedirs(out, exist_ok=True)
    chunks = load_answer(capture)
    results: dict[str, dict] = {}
    async with websockets.connect(url, max_size=2**23) as ws:
        await ws.send(json.dumps({"type": "hello", "sample_rate": 16000}))
        await asyncio.sleep(3)
        base = 0
        for name, setting in SETTINGS:
            results[name] = await play(ws, chunks, setting, base)
            base += results[name]["sent"]
            print(f"{name}: {len(results[name]['frames'])} speech frames", flush=True)
        await ws.send(json.dumps({"type": "enhance", "on": False, "parts": {}}))

    decoded = {
        name: {offset: cv2.imdecode(np.frombuffer(jpeg, np.uint8), cv2.IMREAD_COLOR)
               for offset, jpeg in result["frames"].items()}
        for name, result in results.items()
    }
    common = sorted(set.intersection(*(set(frames) for frames in decoded.values())))
    box = mouth_box([decoded["off"][offset] for offset in common[:: max(1, len(common) // 120)]])
    report: dict[str, object] = {"mouth_box": box, "common_frames": len(common)}
    for name, result in results.items():
        values = [sharpness(decoded[name][offset], box) for offset in common]
        last = result["stats"][-1] if result["stats"] else {}
        report[name] = {
            "speech_frames": len(result["frames"]),
            "mouth_sharpness_median": round(float(np.median(values)), 1) if values else None,
            "gaps_over_150ms": result["gaps_over_150"],
            "max_gap_ms": round(result["max_gap_ms"]),
            "render_ms_avg": last.get("render_ms_avg"),
            "stages": last.get("stages"),
            "enhance_applied": (result["states"][-1]["applied"] if result["states"] else None),
            "enhance_reason": (result["states"][-1].get("reason") if result["states"] else None),
            "jpeg_kb_median": round(float(np.median([len(j) for j in result["frames"].values()])) / 1024, 1)
            if result["frames"] else None,
        }
    json.dump(report, open(os.path.join(out, "report.json"), "w"), indent=1)
    print(json.dumps(report, indent=1))
    # The same moments side by side: off | on | on without sharp.
    for index, offset in enumerate(common[len(common) // 5 :: max(1, len(common) // 5)][:4]):
        row = [decoded[name][offset] for name, _ in SETTINGS]
        x1, y1, x2, y2 = box
        crops = [cv2.resize(frame[y1:y2, x1:x2], None, fx=2, fy=2, interpolation=cv2.INTER_NEAREST) for frame in row]
        cv2.imwrite(os.path.join(out, f"compare-{index}.png"), np.hstack(row))
        cv2.imwrite(os.path.join(out, f"compare-mouth-{index}.png"), np.hstack(crops))


if __name__ == "__main__":
    asyncio.run(main(sys.argv[1], sys.argv[2], sys.argv[3]))
