"""Experimental "my own voice": speaks Agent 02's answer TEXT in the person's own
voice, for the avatar worker to lip-sync.

Only the person's own reference recordings (one per language, with their
transcript) make the voice - never any GPT-Live audio (design rule,
2026-11-23). Text comes from the answer model; GPT-Live's Agent 02 stays quiet.

Fun-CosyVoice3-0.5B (FunAudioLLM/CosyVoice, Apache-2.0 code and weights;
German and English among its 9 languages), zero-shot from the reference.

Runs as its own process with its own packages (CosyVoice pins versions that
MuseTalk's environment must not get), started by server.py on the first own-
voice request. It talks to the worker over a local multiprocessing connection:

  worker -> service  ("ref", lang, transcript, audio_bytes)   a voice sample (wav/flac bytes)
                     ("say", id, lang, text)                  speak this (appended to answer `id`)
                     ("cancel", id)                           drop what is not spoken yet
  service -> worker  ("ready", info)                          model loaded
                     ("warm", lang)                           that voice is warmed up: fast now
                     ("audio", id, pcm16_24k_bytes)           speech as it is made
                     ("done", id)                             everything asked for `id` is spoken
                     ("error", message)

  python tts_service.py --cosyvoice-dir D --model-dir M --port 8766 --authkey K
"""

from __future__ import annotations

import argparse
import os
import queue
import re
import sys
import tempfile
import threading
import time
import traceback
from multiprocessing.connection import Listener

import numpy as np

# Sentences are spoken one by one: the first is heard while the rest are made.
SENTENCE_END = re.compile(r"(?<=[.!?…])\s+|(?<=[:;])\s+(?=[A-ZÄÖÜ])")
# A very short first piece (a greeting word) is joined with the next one.
MIN_PIECE_CHARS = 25
# vLLM and TensorRT tune themselves on their first calls: the first two
# sentences took 15 s and 11 s to their first sound on a T4, later ones
# 1.5-1.9 s (bench 2026-11-23). These are spoken once, silently, per voice
# before it counts as ready.
WARM_UP = {
    "de": ["Ja, gerne, das erkläre ich Ihnen.", "In meinem letzten Projekt habe ich ein Team geleitet und die Architektur verantwortet.",
           "Das war eine spannende Zeit."],
    "en": ["Yes, happy to explain that.", "In my last project I led a team and was responsible for the architecture.",
           "That was an exciting time."],
}
WARM_UP_JOB = -1


def pieces_of(text: str) -> list[str]:
    """`text` cut into sentences, with tiny ones joined to their neighbour."""
    parts = [part.strip() for part in SENTENCE_END.split(text.strip()) if part.strip()]
    out: list[str] = []
    for part in parts:
        if out and len(out[-1]) < MIN_PIECE_CHARS:
            out[-1] = f"{out[-1]} {part}"
        else:
            out.append(part)
    return out


class Voice:
    def __init__(self, cosyvoice_dir: str, model_dir: str, fp16: bool, vllm: bool = False, trt: bool = False) -> None:
        sys.path.insert(0, cosyvoice_dir)
        sys.path.insert(0, os.path.join(cosyvoice_dir, "third_party", "Matcha-TTS"))
        if vllm:
            # CosyVoice's own vLLM path (it caps vLLM at 20 % of the GPU's
            # memory, so MuseTalk keeps its share).
            from vllm import ModelRegistry

            from cosyvoice.vllm.cosyvoice2 import CosyVoice2ForCausalLM

            ModelRegistry.register_model("CosyVoice2ForCausalLM", CosyVoice2ForCausalLM)
        from cosyvoice.cli.cosyvoice import AutoModel

        started = time.time()
        options = {"fp16": fp16}
        if vllm:
            options["load_vllm"] = True
        if trt:
            options["load_trt"] = True
        self.model = AutoModel(model_dir=model_dir, **options)
        self.sample_rate = self.model.sample_rate  # 24000
        self.refs: dict[str, tuple[str, str]] = {}  # lang -> (transcript, wav path)
        self.load_seconds = time.time() - started

    def set_ref(self, lang: str, transcript: str, audio: bytes) -> None:
        suffix = ".flac" if audio[:4] == b"fLaC" else ".wav"
        path = os.path.join(tempfile.gettempdir(), f"jbw-voice-{lang}{suffix}")
        with open(path, "wb") as handle:
            handle.write(audio)
        self.refs[lang] = (transcript, path)
        # Prepared once (speech tokens, spectrogram and speaker profile of the
        # sample): every answer then starts without re-reading 13 s of audio.
        self.model.add_zero_shot_spk("You are a helpful assistant.<|endofprompt|>" + transcript, path, lang)

    def speak(self, lang: str, text: str, cancelled):
        """24 kHz PCM16 pieces of `text` in the person's `lang` voice."""
        if lang not in self.refs:
            lang = next(iter(self.refs))
        for out in self.model.inference_zero_shot(text, "", "", zero_shot_spk_id=lang, stream=True, text_frontend=False):
            if cancelled():
                return
            speech = out["tts_speech"].squeeze(0).float().cpu().numpy()
            yield (np.clip(speech, -1, 1) * 32767).astype("<i2").tobytes()


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--cosyvoice-dir", required=True)
    parser.add_argument("--model-dir", required=True)
    parser.add_argument("--port", type=int, default=8766)
    parser.add_argument("--authkey", required=True)
    parser.add_argument("--fp32", action="store_true")
    parser.add_argument("--vllm", action="store_true", help="CosyVoice's vLLM path for its language model")
    parser.add_argument("--trt", action="store_true", help="CosyVoice's TensorRT path for its flow decoder")
    args = parser.parse_args()

    listener = Listener(("127.0.0.1", args.port), authkey=args.authkey.encode())
    print("JBW_TTS_LISTENING", flush=True)
    conn = listener.accept()
    send_lock = threading.Lock()

    def send(message) -> None:
        with send_lock:
            conn.send(message)

    try:
        voice = Voice(args.cosyvoice_dir, args.model_dir, fp16=not args.fp32, vllm=args.vllm, trt=args.trt)
    except Exception as error:  # noqa: BLE001
        send(("error", f"voice model did not load: {error}"))
        traceback.print_exc()
        return
    send(("ready", {"load_seconds": round(voice.load_seconds, 1), "sample_rate": voice.sample_rate}))

    jobs: queue.Queue = queue.Queue()
    cancelled_ids: set[int] = set()

    def worker() -> None:
        while True:
            job_id, lang, text = jobs.get()
            if job_id == WARM_UP_JOB:
                started = time.time()
                try:
                    for sentence in WARM_UP.get(lang, WARM_UP["en"]):
                        for _ in voice.speak(lang, sentence, lambda: False):
                            pass
                    print(f"voice {lang} warmed up in {time.time() - started:.1f} s", flush=True)
                    send(("warm", lang))
                except Exception as error:  # noqa: BLE001
                    traceback.print_exc()
                    send(("error", f"warming up failed: {error}"))
                continue
            if job_id in cancelled_ids:
                continue
            try:
                for piece in pieces_of(text):
                    for pcm in voice.speak(lang, piece, lambda: job_id in cancelled_ids):
                        send(("audio", job_id, pcm))
                    if job_id in cancelled_ids:
                        break
                if jobs.empty() or job_id in cancelled_ids:
                    send(("done", job_id))
            except Exception as error:  # noqa: BLE001
                traceback.print_exc()
                send(("error", f"speaking failed: {error}"))

    threading.Thread(target=worker, daemon=True).start()
    while True:
        try:
            message = conn.recv()
        except (EOFError, OSError):
            return
        kind = message[0]
        if kind == "ref":
            _, lang, transcript, audio = message
            voice.set_ref(lang, transcript, audio)
            jobs.put((WARM_UP_JOB, lang, ""))
        elif kind == "say":
            _, job_id, lang, text = message
            cancelled_ids.discard(job_id)
            jobs.put((job_id, lang, text))
        elif kind == "cancel":
            cancelled_ids.add(message[1])


if __name__ == "__main__":
    main()
