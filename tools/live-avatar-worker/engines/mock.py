"""A CPU test face driven by loudness: proves the whole pipeline for free.

No model, no GPU. The mouth follows the audio's loudness per frame and the
eyes blink while idle, so latency, pacing, SKIP and reconnects can all be
measured before any GPU is involved.
"""

from __future__ import annotations

import io
import math
import random
import time

import numpy as np
from PIL import Image, ImageDraw


class MockEngine:
    width = 512
    height = 512
    window_frames = 4  # 160 ms at 25 fps: short, so the mock adds little latency
    first_window_frames = 2

    def __init__(self, args) -> None:
        self.fps = args.fps
        self.samples_per_frame = 16000 // self.fps
        self.next_blink = time.time() + 2.5
        self.blink_until = 0.0

    def _frame(self, openness: float, blinking: bool) -> bytes:
        image = Image.new("RGB", (self.width, self.height), (16, 21, 28))
        draw = ImageDraw.Draw(image)
        cx, cy, r = self.width // 2, self.height // 2, 170
        sway = int(math.sin(time.time() * 1.3) * 4)
        draw.ellipse((cx - 140 + sway, cy - r, cx + 140 + sway, cy + r), fill=(233, 199, 168))
        for side in (-1, 1):
            ex, ey = cx + side * 55 + sway, cy - 35
            if blinking:
                draw.rectangle((ex - 18, ey - 2, ex + 18, ey + 2), fill=(43, 47, 54))
            else:
                draw.ellipse((ex - 12, ey - 15, ex + 12, ey + 15), fill=(43, 47, 54))
        mouth = max(3, int(40 * openness))
        draw.ellipse((cx - 38 + sway, cy + 75 - mouth, cx + 38 + sway, cy + 75 + mouth), fill=(122, 42, 46))
        draw.text((12, 12), "mock worker", fill=(147, 161, 177))
        buffer = io.BytesIO()
        image.save(buffer, format="JPEG", quality=80)
        return buffer.getvalue()

    def speak(self, samples: np.ndarray, start=None, replica=0, left=None, right=None, enhance=None) -> list[bytes]:
        # The mock records the enhancement it was asked for (tests read it).
        self.last_enhance = enhance
        frames = []
        for start in range(0, len(samples), self.samples_per_frame):
            piece = samples[start : start + self.samples_per_frame]
            level = float(np.sqrt(np.mean(piece**2))) if len(piece) else 0.0
            openness = 0.0 if level < 0.012 else min(1.0, ((level - 0.012) / 0.18) ** 0.7)
            frames.append(self._frame(openness, False))
        return frames

    def frames_for(self, samples: int) -> int:
        """How many frames a window of `samples` 16 kHz samples renders."""
        return samples * self.fps // 16000

    def idle(self) -> bytes:
        now = time.time()
        if now > self.next_blink:
            self.blink_until = now + 0.14
            self.next_blink = now + 2.5 + random.random() * 3.5
        return self._frame(0.0, now < self.blink_until)

    def idle_at(self, position: int, quality=None) -> bytes:
        return self.idle()

    def idle_cycle(self) -> int:
        """The mock's idle face has no fixed cycle: the window keeps nothing."""
        return 0
