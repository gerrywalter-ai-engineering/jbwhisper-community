"""The worker's side of the experimental "my own voice" (see tts_service.py).

Starts the voice service once (its own Python environment, prepared by
kaggle/kernel.py in the background after the worker is up), hands it the
person's voice samples and Agent 02's answer text, and passes the speech it
makes back to the session that asked, on the event loop.
"""

from __future__ import annotations

import asyncio
import json
import logging
import os
import secrets
import subprocess
import threading
import time
from multiprocessing.connection import Client

log = logging.getLogger("avatar-worker")
PORT = 8766


class OwnVoice:
    """One voice service per worker (one avatar window at a time)."""

    def __init__(self, tts_dir: str) -> None:
        self.tts_dir = tts_dir
        self.state = "off"  # off | preparing | starting | ready | error
        self.detail = ""
        self.conn = None
        self.process = None
        self.lock = threading.Lock()
        self.listener = None  # (loop, callback(kind, *args))
        self.refs: dict[str, tuple[str, bytes]] = {}

    # -- set-up -------------------------------------------------------------

    def setup(self) -> dict | None:
        """The prepared environment (kernel.py writes READY), or None."""
        marker = os.path.join(self.tts_dir, "READY")
        if not os.path.exists(marker):
            failed = os.path.join(self.tts_dir, "FAILED")
            if os.path.exists(failed):
                self.state, self.detail = "error", open(failed, encoding="utf-8").read()[:300]
            else:
                self.state, self.detail = "preparing", "your voice is being prepared on the GPU (a few minutes after start)"
            return None
        return json.load(open(marker, encoding="utf-8"))

    def watch(self) -> None:
        """Load the voice as soon as it is prepared (kernel.py writes READY in
        the background), without waiting for a window to ask: it is loaded
        by the time JBWhisper connects. A failed preparation is reported."""
        def follow() -> None:
            while True:
                with self.lock:
                    if self.state not in ("off", "preparing"):
                        return
                    before = self.state
                    paths = self.setup()
                    if paths is not None:
                        self.state, self.detail = "starting", "loading your voice model"
                        log.info("own voice prepared: loading it")
                        threading.Thread(target=self._start, args=(paths,), daemon=True).start()
                        self._emit("state", self.state, self.detail)
                        return
                    if self.state == "error":
                        log.warning("own voice: %s", self.detail)
                        self._emit("state", self.state, self.detail)
                        return
                    if before != self.state:
                        self._emit("state", self.state, self.detail)
                time.sleep(5)

        threading.Thread(target=follow, daemon=True).start()

    def ensure_started(self) -> str:
        """Start the service if it can be started; returns the state."""
        with self.lock:
            if self.state in ("starting", "ready"):
                return self.state
            paths = self.setup()
            if paths is None:
                return self.state
            self.state, self.detail = "starting", "loading your voice model"
            threading.Thread(target=self._start, args=(paths,), daemon=True).start()
            return self.state

    def _start(self, paths: dict) -> None:
        if self.process is not None and self.process.poll() is None:
            self.process.kill()
        authkey = secrets.token_hex(16)
        env = dict(os.environ, CUDA_VISIBLE_DEVICES=str(paths.get("gpu", 0)))
        self.process = subprocess.Popen(
            [paths["python"], paths["service"], "--cosyvoice-dir", paths["cosyvoice"], "--model-dir", paths["model"],
             "--port", str(PORT), "--authkey", authkey, *paths.get("flags", [])],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
        )
        for line in self.process.stdout:
            if "JBW_TTS_LISTENING" in line:
                break
            log.info("voice service: %s", line.rstrip()[:200])
        try:
            self.conn = Client(("127.0.0.1", PORT), authkey=authkey.encode())
        except OSError as error:
            self._set("error", f"voice service did not answer: {error}")
            return
        threading.Thread(target=self._log_rest, daemon=True).start()
        for lang, (transcript, audio) in self.refs.items():
            self.conn.send(("ref", lang, transcript, audio))
        self._read()

    def _log_rest(self) -> None:
        for line in self.process.stdout:
            if line.strip():
                log.info("voice service: %s", line.rstrip()[:200])

    def _read(self) -> None:
        while True:
            try:
                message = self.conn.recv()
            except (EOFError, OSError):
                # Forgotten, so the next request starts it again instead of
                # writing into a dead pipe (that ended the avatar window's
                # session every few seconds, 2026-11-23).
                self.conn = None
                self._set("error", "the voice service stopped")
                return
            kind = message[0]
            if kind == "ready":
                # Loaded; it counts as ready once a voice is warmed up (its
                # first sentences are slow while vLLM and TensorRT tune).
                self._set("starting", f"loaded in {message[1].get('load_seconds')} s - warming up your voice")
            elif kind == "warm":
                self._set("ready", f"your {message[1].upper()} voice is warmed up")
            elif kind == "error":
                log.warning("voice service: %s", message[1])
                if self.state != "ready":
                    self._set("error", message[1])
                else:
                    self._emit("error", message[1])
            else:
                self._emit(*message)

    def _set(self, state: str, detail: str) -> None:
        self.state, self.detail = state, detail
        log.info("own voice %s: %s", state, detail)
        self._emit("state", state, detail)

    def _emit(self, kind: str, *args) -> None:
        listener = self.listener
        if listener:
            loop, callback = listener
            loop.call_soon_threadsafe(callback, kind, *args)

    # -- use ----------------------------------------------------------------

    def _send(self, message) -> bool:
        """To the service; a dead service is forgotten, never an error for
        the avatar window's session."""
        conn = self.conn
        if conn is None:
            return False
        try:
            conn.send(message)
            return True
        except (OSError, EOFError, ValueError):
            self.conn = None
            self._set("error", "the voice service stopped")
            return False

    def set_ref(self, lang: str, transcript: str, audio: bytes) -> None:
        self.refs[lang] = (transcript, audio)
        self._send(("ref", lang, transcript, audio))

    def say(self, job_id: int, lang: str, text: str) -> bool:
        if self.state != "ready":
            return False
        return self._send(("say", job_id, lang, text))

    def cancel(self, job_id: int) -> None:
        self._send(("cancel", job_id))
