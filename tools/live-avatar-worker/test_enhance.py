"""Tests for the experimental lip-sync enhancement (no GPU, no MuseTalk).

  python -m pytest test_enhance.py      (or: python test_enhance.py)

Checks the image steps on synthetic faces, the feature smoothing, and the
worker protocol against the mock engine: off stays the unchanged path, on is
applied from the next window and reported back.
"""

from __future__ import annotations

import asyncio
import json
import os
import socket
import subprocess
import sys
import time

import cv2
import numpy as np

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

from engines.musetalk_engine import enhance_face, smooth_chunks  # noqa: E402


def _texture(size: int = 200, seed: int = 1) -> np.ndarray:
    rng = np.random.default_rng(seed)
    base = np.full((size, size, 3), 150, np.float32)
    base += rng.normal(0, 18, (size, size, 3))  # fine skin/stubble texture
    return np.clip(base, 0, 255).astype(np.uint8)


def _sharpness(image: np.ndarray) -> float:
    return float(cv2.Laplacian(cv2.cvtColor(image, cv2.COLOR_BGR2GRAY), cv2.CV_64F).var())


def test_detail_restores_texture_where_the_face_matches() -> None:
    real = _texture()
    generated = cv2.GaussianBlur(real, (0, 0), 2.5)  # MuseTalk's soft face
    out = enhance_face(generated, real, detail=True, crisp=False)
    assert _sharpness(out) > _sharpness(generated) * 3
    # Close to the real frame again.
    assert np.abs(out.astype(int) - real.astype(int)).mean() < np.abs(generated.astype(int) - real.astype(int)).mean()


def test_detail_leaves_a_changed_mouth_alone() -> None:
    real = _texture()
    generated = cv2.GaussianBlur(real, (0, 0), 2.5)
    # The generated mouth is open (dark) where the real frame has closed lips.
    generated[80:120, 60:140] = 30
    out = enhance_face(generated, real, detail=True, crisp=False)
    mouth = out[90:110, 75:125].astype(int)
    # No texture of the real (closed) mouth shows through the open one.
    assert np.abs(mouth - 30).mean() < 6


def test_crisp_sharpens() -> None:
    soft = cv2.GaussianBlur(_texture(), (0, 0), 1.5)
    assert _sharpness(enhance_face(soft, soft, detail=False, crisp=True)) > _sharpness(soft) * 1.5


def test_enhance_face_is_fast_enough() -> None:
    real = _texture(320)
    generated = cv2.GaussianBlur(real, (0, 0), 2.5)
    started = time.perf_counter()
    for _ in range(20):
        enhance_face(generated, real, detail=True, crisp=True)
    per_frame = (time.perf_counter() - started) / 20 * 1000
    # Kaggle's CPUs are slower than this PC's; frames run on all cores in parallel.
    assert per_frame < 25, per_frame


def test_smoothing_is_short_and_keeps_the_ends() -> None:
    chunks = [np.full(4, float(value)) for value in (0, 0, 10, 0, 0)]
    out = smooth_chunks(chunks)
    assert len(out) == 5
    assert out[0][0] == 0 and out[-1][0] == 0
    assert out[2][0] == 5 and out[1][0] == 2.5 and out[3][0] == 2.5
    assert smooth_chunks(chunks[:2]) == chunks[:2]


def _free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return probe.getsockname()[1]


def test_worker_reports_the_enhancement_and_keeps_streaming() -> None:
    import websockets

    port = _free_port()
    worker = subprocess.Popen(
        [sys.executable, os.path.join(HERE, "server.py"), "--engine", "mock", "--port", str(port), "--fps", "20"],
        cwd=HERE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    try:
        for line in worker.stdout:
            if "JBW_WORKER_READY" in line:
                break

        async def run() -> tuple[list[dict], int]:
            states: list[dict] = []
            frames = 0
            async with websockets.connect(f"ws://127.0.0.1:{port}") as ws:
                await ws.send(json.dumps({"type": "hello", "sample_rate": 16000}))
                await ws.send(json.dumps({"type": "enhance", "on": True,
                                          "parts": {"sharp": True, "detail": True, "crisp": True, "smooth": False}}))
                tone = (np.sin(np.arange(16000) / 16000 * 2 * np.pi * 220) * 0.3 * 32767).astype("<i2")
                await ws.send(json.dumps({"type": "answer", "sample": 0, "lead_ms": 200}))
                await ws.send(tone.tobytes())
                await ws.send(json.dumps({"type": "enhance", "on": False, "parts": {}}))
                deadline = time.time() + 3
                while time.time() < deadline:
                    try:
                        message = await asyncio.wait_for(ws.recv(), timeout=0.5)
                    except asyncio.TimeoutError:
                        continue
                    if isinstance(message, bytes):
                        frames += 1
                    else:
                        data = json.loads(message)
                        if data.get("type") == "enhance_state":
                            states.append(data)
            return states, frames

        states, frames = asyncio.run(run())
        assert states[0]["on"] is True
        assert states[0]["applied"] == {"sharp": True, "detail": True, "crisp": True, "smooth": False}
        assert states[-1]["on"] is False
        assert all(value is False for value in states[-1]["applied"].values())
        assert frames > 20  # idle and speech frames kept coming
    finally:
        worker.terminate()
        worker.wait(timeout=10)


def test_own_voice_text_is_spoken_sentence_by_sentence() -> None:
    from tts_service import pieces_of

    text = "Ja. Bei der Telekom habe ich ein Team geleitet. Das war spannend! Und Sie?"
    pieces = pieces_of(text)
    # A tiny first piece ("Ja.") joins the next sentence; the rest stay apart.
    assert pieces[0].startswith("Ja. Bei der Telekom")
    assert any(piece.startswith("Das war spannend!") for piece in pieces)  # short ones join their neighbour
    assert "".join(pieces).replace(" ", "") == text.replace(" ", "")


def test_worker_without_a_voice_service_says_so() -> None:
    import websockets

    port = _free_port()
    worker = subprocess.Popen(
        [sys.executable, os.path.join(HERE, "server.py"), "--engine", "mock", "--port", str(port), "--fps", "20"],
        cwd=HERE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    try:
        for line in worker.stdout:
            if "JBW_WORKER_READY" in line:
                break

        async def run() -> dict:
            async with websockets.connect(f"ws://127.0.0.1:{port}") as ws:
                await ws.send(json.dumps({"type": "hello", "sample_rate": 16000}))
                await ws.send(json.dumps({"type": "say", "id": 1, "lang": "de", "text": "Hallo."}))
                while True:
                    message = await asyncio.wait_for(ws.recv(), timeout=3)
                    if isinstance(message, str) and json.loads(message).get("type") == "voice_state":
                        return json.loads(message)

        state = asyncio.run(run())
        assert state["state"] == "off"
    finally:
        worker.terminate()
        worker.wait(timeout=10)


if __name__ == "__main__":
    for name, test in list(globals().items()):
        if name.startswith("test_") and callable(test):
            test()
            print("ok", name)
