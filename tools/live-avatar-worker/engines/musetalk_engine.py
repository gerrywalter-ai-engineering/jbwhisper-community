"""MuseTalk 1.5 as a streaming engine.

Built on the functions MuseTalk's own ``scripts/realtime_inference.py`` uses
(checked against TMElyralab/MuseTalk main, 2026-11-20): ``load_all_model``,
``AudioProcessor.get_audio_feature`` / ``get_whisper_chunk``, ``unet.model``,
``vae.decode_latents`` and ``get_image_blending``.

The avatar is prepared ONCE from a video of the person, by
kaggle/prepare_avatar.py (MuseTalk's own preparation, without mmpose). That writes
``results/v15/avatars/<id>/`` with ``latents.pt``, ``coords.pkl``,
``mask_coords.pkl``, ``full_imgs/`` and ``mask/``. This engine only loads it.

Streaming: audio arrives in windows (``window_frames`` frames of audio). Each
window goes through Whisper and the UNet as one batch; the person's own
recorded frames continue cycling, so idle is real footage of them and speech
is blended over the same cycle without a jump.

Status: written against MuseTalk's API, not yet run end to end on a GPU.
The first notebook run is the test (docs/live-avatar.md, step 8).
"""

from __future__ import annotations

import copy
import glob
import os
import pickle
import sys
import tempfile
import wave

import cv2
import numpy as np


# The idle cycle used: this many seconds of the prepared video, forward and back.
CYCLE_SECONDS = 20
VIDEO_FPS = 30  # the recording's rate; the cycle only needs to be roughly this long

# The square around the face: this many times the face box (head, hair, neck).
FACE_MARGIN = 2.0
OUTPUT_SIZE = 512


def _read_pack(path: str):
    """Frames (cut to the face square), masks and (left, top, side) from
    avatar.pack - the format kaggle/pack_avatar.py writes."""
    import json

    with open(path, "rb") as handle:
        length = int.from_bytes(handle.read(8), "little")
        header = json.loads(handle.read(length))
        data = handle.read()
    view = memoryview(data)
    frames = [cv2.imdecode(np.frombuffer(view[o:o + n], np.uint8), cv2.IMREAD_COLOR) for o, n in header["frames"]]
    masks = [cv2.imdecode(np.frombuffer(view[o:o + n], np.uint8), cv2.IMREAD_COLOR) for o, n in header["masks"]]
    return frames, masks, tuple(header["square"])


JPEG_QUALITY = 82
# Experimental lip-sync enhancement ("crisp" part): the face is sent sharper.
JPEG_QUALITY_CRISP = 90


def _jpeg(frame: np.ndarray, quality: int = JPEG_QUALITY) -> bytes:
    ok, encoded = cv2.imencode(".jpg", frame, [cv2.IMWRITE_JPEG_QUALITY, quality])
    if not ok:
        raise RuntimeError("could not encode a frame")
    return encoded.tobytes()


def enhance_face(generated: np.ndarray, original: np.ndarray, detail: bool, crisp: bool) -> np.ndarray:
    """The experimental enhancement of one generated face, already scaled to its
    box in the person's frame (both BGR uint8, same size).

    MuseTalk generates the face at 256x256 and its decoder softens it: skin,
    stubble and the lip edge come out blurred (MuseTalk's README names the
    resolution limit). Two cheap, CPU-only steps:

    - detail: where the generated face matches the person's real frame at
      this moment (cheeks, chin, skin around the mouth), its fine texture is
      taken from the real frame. Where they differ (the moving lips, an open
      mouth) the generated face stays as it is, so no old lips show through.
    - crisp: a light unsharp mask on the generated face.
    """
    face = generated.astype(np.float32)
    if detail:
        real = original.astype(np.float32)
        real_low = cv2.GaussianBlur(real, (0, 0), 2.0)
        face_low = cv2.GaussianBlur(face, (0, 0), 2.0)
        # How alike the two are, per pixel (0..1): coarse structure only.
        difference = np.abs(real_low - face_low).mean(axis=2)
        weight = np.exp(-((difference / 10.0) ** 2))
        weight = cv2.GaussianBlur(weight, (0, 0), 3.0)[..., None]
        face = face + weight * ((real - real_low) - (face - face_low))
    if crisp:
        face = face + 0.6 * (face - cv2.GaussianBlur(face, (0, 0), 1.2))
    return np.clip(face, 0, 255).astype(np.uint8)


def smooth_chunks(chunks: list) -> list:
    """The experimental "smooth" part: each frame's audio features averaged
    with its neighbours' (1-2-1), against MuseTalk's single-frame lip flicker
    (its README: "some jitter as the current pipeline adopts single-frame
    generation"). Short on purpose: a long average makes the mouth look slow."""
    if len(chunks) < 3:
        return chunks
    out = [chunks[0]]
    for index in range(1, len(chunks) - 1):
        out.append(chunks[index - 1] * 0.25 + chunks[index] * 0.5 + chunks[index + 1] * 0.25)
    out.append(chunks[-1])
    return out


class MuseTalkEngine:
    window_frames = 8  # 320 ms at 25 fps: one UNet batch per window, low latency
    # An answer's first frames as early as possible: 2 frames (0.1 s of voice)
    # render in about half the time of 4 (2026-11-25: sub-1 s goal).
    first_window_frames = 2

    def __init__(self, args) -> None:
        root = os.path.abspath(args.musetalk_dir)
        if not os.path.isdir(root):
            raise SystemExit(f"MuseTalk checkout not found at {root}")
        sys.path.insert(0, root)
        os.chdir(root)  # MuseTalk resolves its model paths relative to itself

        import torch
        from transformers import WhisperModel

        # PyTorch 2.6 refuses MuseTalk's legacy checkpoints by default.
        original_load = torch.load

        def load(*args, **kwargs):
            kwargs.setdefault("weights_only", False)
            return original_load(*args, **kwargs)

        torch.load = load

        from musetalk.utils.audio_processor import AudioProcessor
        from musetalk.utils.blending import get_image_blending
        from musetalk.utils.utils import load_all_model

        # Not MuseTalk's read_imgs: its module loads mmpose, which only the
        # preparation needed (and prepare_avatar.py does without it).
        def read_imgs(paths: list[str]) -> list[np.ndarray]:
            return [cv2.imread(path) for path in paths]

        self.torch = torch
        self.blend = get_image_blending
        self.fps = args.fps
        self.vae_kind = getattr(args, "vae", "tiny")
        # One GPU batch per window by default: bigger batches use a T4 better.
        self.batch_size = args.batch_size or max(args.window_frames or self.window_frames, 8)
        # One model replica per GPU: Kaggle's "GPU T4 x2" gives two, and one
        # T4 renders MuseTalk at ~14 fps (measured) - half of real time.
        count = torch.cuda.device_count()
        only = getattr(args, "only_device", None)
        if getattr(args, "no_models", False):
            devices = []
        elif only is not None:
            devices = [torch.device(f"cuda:{only}")]
        else:
            devices = [torch.device(f"cuda:{i}") for i in range(count)] or [torch.device("cpu")]
        if devices and devices[0].type != "cuda":
            print("warning: no GPU - MuseTalk will be far slower than real time")
        self.device = devices[0] if devices else torch.device("cpu")
        self.replicas = []
        for device in devices:
            vae, unet, pe = load_all_model(
                unet_model_path="./models/musetalkV15/unet.pth",
                vae_type="sd-vae",
                unet_config="./models/musetalkV15/musetalk.json",
                device=device,
            )
            if device.type == "cuda":
                pe = pe.half()
                vae.vae = vae.vae.half()
                unet.model = unet.model.half()
            pe = pe.to(device)
            vae.vae = vae.vae.to(device)
            unet.model = unet.model.to(device)
            dtype = unet.model.dtype
            whisper = WhisperModel.from_pretrained("./models/whisper").to(device=device, dtype=dtype).eval()
            whisper.requires_grad_(False)
            # The decoder is most of a frame's GPU time: sd-vae-ft-mse turns
            # every 32x32 latent back into a 256x256 face with a large conv
            # net. TAESD decodes the same (SD1) latent space at a fraction of
            # the cost; the face is blended into the real frame anyway.
            tiny = None
            if self.vae_kind == "tiny" and device.type == "cuda":
                from diffusers import AutoencoderTiny

                tiny = AutoencoderTiny.from_pretrained("./models/taesd", torch_dtype=dtype).to(device).eval()
                tiny = tiny.to(memory_format=torch.channels_last)
            if device.type == "cuda":
                # NHWC lets the T4's tensor cores run the convolutions.
                unet.model = unet.model.to(memory_format=torch.channels_last)
            self.replicas.append({
                "device": device, "vae": vae, "unet": unet, "pe": pe, "whisper": whisper, "tiny": tiny,
                "dtype": dtype, "timesteps": torch.tensor([0], device=device),
            })
        print(f"MuseTalk on {len(self.replicas)} device(s): {[str(d) for d in devices]}", flush=True)
        self.weight_dtype = self.replicas[0]["dtype"] if self.replicas else torch.float32
        self.audio_processor = AudioProcessor(feature_extractor_path="./models/whisper")
        # Every GPU batch is padded to batch_size (see speak), so the shapes
        # never change and cuDNN can tune its kernels once at warm-up.
        torch.backends.cudnn.benchmark = True

        base = f"./results/v15/avatars/{args.avatar_id}"
        if not os.path.exists(f"{base}/latents.pt"):
            raise SystemExit(
                f"avatar '{args.avatar_id}' is not prepared: run MuseTalk's realtime_inference "
                "with preparation: True first (README.md, 'Prepare your avatar')"
            )
        self.latents = torch.load(f"{base}/latents.pt")
        with open(f"{base}/coords.pkl", "rb") as handle:
            self.coords = pickle.load(handle)
        with open(f"{base}/mask_coords.pkl", "rb") as handle:
            self.mask_coords = pickle.load(handle)

        def numbered(folder: str) -> list[str]:
            files = glob.glob(os.path.join(folder, "*.[jpJP][pnPN]*[gG]"))
            return sorted(files, key=lambda path: int(os.path.splitext(os.path.basename(path))[0]))

        packed = f"{base}/avatar.pack"
        if os.path.exists(packed):
            # One file (pack_avatar.py): every frame already cut to the face
            # square. Reads in seconds where thousands of small files took
            # minutes, so the whole prepared video is used.
            import time as clock

            loading = clock.perf_counter()
            self.frames, self.masks, (left, top, side) = _read_pack(packed)
            self.coords = [
                [int(box[0]) - left, int(box[1]) - top, int(box[2]) - left, int(box[3]) - top] for box in self.coords
            ]
            self.mask_coords = [
                [int(box[0]) - left, int(box[1]) - top, int(box[2]) - left, int(box[3]) - top]
                for box in self.mask_coords
            ]
            self.view = (0, 0, side, side)
            self.width = self.height = OUTPUT_SIZE
            print(
                f"avatar pack: {len(self.frames)} frames, square {side}px, "
                f"{clock.perf_counter() - loading:.1f} s",
                flush=True,
            )
        else:
            frame_paths = numbered(f"{base}/full_imgs")
            mask_paths = numbered(f"{base}/mask")
            # The prepared cycle is the video forward then backward. Only its first
            # CYCLE_SECONDS are used (forward, then the same back): a minute of
            # video is 7,200 files, and reading them from Kaggle's dataset storage
            # in every GPU process took many minutes (measured).
            half = len(frame_paths) // 2
            keep = min(half, int(CYCLE_SECONDS * VIDEO_FPS))
            order = list(range(keep)) + list(range(keep - 1, -1, -1))
            frame_paths = [frame_paths[i] for i in order]
            mask_paths = [mask_paths[i] for i in order]
            self.latents = [self.latents[i] for i in order]
            self.coords = [self.coords[i] for i in order]
            self.mask_coords = [self.mask_coords[i] for i in order]
            self.masks = read_imgs(mask_paths)
            # The avatar window shows a face, not a body: every frame is cropped to
            # a square around the face area of the whole cycle (with room for the
            # head and some shoulders) and sent at OUTPUT_SIZE. A full-body video
            # otherwise shows the moving mouth too small to see.
            frame_height, frame_width = cv2.imread(frame_paths[0]).shape[:2]
            boxes = np.array([[int(v) for v in box] for box in self.coords])
            x1, y1 = boxes[:, 0].min(), boxes[:, 1].min()
            x2, y2 = boxes[:, 2].max(), boxes[:, 3].max()
            side = int(max(x2 - x1, y2 - y1) * FACE_MARGIN)
            side = min(side, frame_width, frame_height)
            centre_x, centre_y = (x1 + x2) // 2, (y1 + y2) // 2 - int(0.08 * side)
            left = int(min(max(centre_x - side // 2, 0), frame_width - side))
            top = int(min(max(centre_y - side // 2, 0), frame_height - side))
            self.view = (left, top, left + side, top + side)
            self.width = self.height = OUTPUT_SIZE
            # Everything from here on works inside that square only: frames are
            # cut to it once, and the face and mask boxes move with them. Blending
            # a 1280x720 frame cost ~435 ms a window on Kaggle's CPUs (measured)
            # and slowed the GPU threads down with it.
            # Cut while loading: 3,600 full 720p frames are ~10 GB, and with one
            # process per GPU three copies ran Kaggle out of memory (measured).
            self.frames = [cv2.imread(path)[top:top + side, left:left + side].copy() for path in frame_paths]
            self.coords = [
                [int(box[0]) - left, int(box[1]) - top, int(box[2]) - left, int(box[3]) - top] for box in self.coords
            ]
            self.mask_coords = [
                [int(box[0]) - left, int(box[1]) - top, int(box[2]) - left, int(box[3]) - top] for box in self.mask_coords
            ]
            self.view = (0, 0, side, side)
            print(f"face view {self.view} of {frame_width}x{frame_height}, sent at {OUTPUT_SIZE}px", flush=True)
        self.index = 0  # position in the person's frame cycle, shared by idle and speech
        self.idle_cache: dict[int, bytes] = {}
        # Blending and JPEG run in parallel on the CPU cores.
        from concurrent.futures import ThreadPoolExecutor

        self.pool = ThreadPoolExecutor(max_workers=max(2, (os.cpu_count() or 4)))
        self.timings: dict[str, float] = {}
        # Self-check: the fast decoder must give the same face as the full one.
        # A failing check is reported, never fatal.
        for model in self.replicas if self.latents and self.latents[0].shape[1] == 8 else []:
            if model.get("tiny") is None:
                continue
            with torch.no_grad():
                # The prepared latents are the UNet's input: masked face and
                # reference face stacked (8 channels). The reference half is a
                # plain face latent, which both decoders take.
                latent = self.latents[0][:, 4:].to(device=model["device"], dtype=model["dtype"])
                fast = self._decode(model, latent).astype(np.float32)
                full = model["vae"].decode_latents(latent.to(dtype=model["vae"].vae.dtype)).astype(np.float32)
            print(
                f"decoder check on {model['device']}: TAESD vs full VAE mean pixel difference "
                f"{float(np.abs(fast - full).mean()):.1f} of 255",
                flush=True,
            )

    def _shown(self, frame: np.ndarray, quality: int = JPEG_QUALITY) -> bytes:
        left, top, right, bottom = self.view
        face = frame[top:bottom, left:right]
        return _jpeg(cv2.resize(face, (OUTPUT_SIZE, OUTPUT_SIZE), interpolation=cv2.INTER_AREA), quality)

    def idle(self) -> bytes:
        frame = self.idle_at(self.index)
        self.index += 1
        return frame

    def idle_cycle(self) -> int:
        """How many positions the idle face loops over (the window keeps them)."""
        return len(self.frames)

    def idle_at(self, position: int, quality: int | None = None) -> bytes:
        """The person's own frame at `position`, encoded once and kept: the
        idle face costs no crop, resize or JPEG after the first loop. With the
        enhancement's crisp part, at its higher quality (cached apart), so the
        idle and the speaking face look alike."""
        quality = quality or JPEG_QUALITY
        key = position % len(self.frames)
        cache_key = key if quality == JPEG_QUALITY else (key, quality)
        cached = self.idle_cache.get(cache_key)
        if cached is None:
            cached = self.idle_cache[cache_key] = self._shown(self.frames[key], quality)
        return cached

    def _finish(self, position: int, face: np.ndarray, enhance: dict | None = None) -> bytes:
        x1, y1, x2, y2 = (int(v) for v in self.coords[position % len(self.coords)])
        original = self.frames[position % len(self.frames)]
        if enhance:
            # The experimental enhancement (off: the unchanged path below).
            crisp = bool(enhance.get("crisp"))
            quality = JPEG_QUALITY_CRISP if crisp else JPEG_QUALITY
            try:
                face = cv2.resize(
                    face.astype(np.uint8), (x2 - x1, y2 - y1),
                    interpolation=cv2.INTER_LANCZOS4 if crisp else cv2.INTER_LINEAR,
                )
            except cv2.error:
                return self._shown(original, quality)
            if enhance.get("detail") or crisp:
                region = original[y1:y2, x1:x2]
                if region.shape[:2] == face.shape[:2]:
                    face = enhance_face(face, region, bool(enhance.get("detail")), crisp)
            combined = self.blend(
                original, face, [x1, y1, x2, y2],
                self.masks[position % len(self.masks)],
                self.mask_coords[position % len(self.mask_coords)],
            )
            return self._shown(combined, quality)
        try:
            face = cv2.resize(face.astype(np.uint8), (x2 - x1, y2 - y1))
        except cv2.error:
            return self._shown(original)
        # MuseTalk's own blending (measured: ~10 ms a 720p frame, not the
        # bottleneck); frames run in parallel on the CPU cores.
        combined = self.blend(
            original, face, [x1, y1, x2, y2],
            self.masks[position % len(self.masks)],
            self.mask_coords[position % len(self.mask_coords)],
        )
        return self._shown(combined)

    def _time(self, stage: str, started: float) -> float:
        import time

        now = time.perf_counter()
        # A smoothed per-window cost of each stage, for the worker's stats.
        self.timings[stage] = round(self.timings.get(stage, 0) * 0.7 + (now - started) * 1000 * 0.3, 1)
        return now

    def frames_for(self, samples: int) -> int:
        """How many frames a window of `samples` 16 kHz samples renders."""
        return samples * self.fps // 16000

    def _decode(self, model: dict, predicted, full: bool = False) -> np.ndarray:
        """UNet latents (SD-scaled) to BGR uint8 faces, as MuseTalk's
        decode_latents returns them. `full`: MuseTalk's own sd-vae decoder
        even when TAESD is loaded (the enhancement's "sharp" part)."""
        torch = self.torch
        tiny = model.get("tiny")
        if tiny is None or full:
            return model["vae"].decode_latents(predicted.to(dtype=model["vae"].vae.dtype))
        # AutoencoderTiny takes the latents as the UNet produces them (its
        # scaling factor is 1) and returns [-1, 1] like AutoencoderKL.
        image = tiny.decode(predicted.to(dtype=tiny.dtype).contiguous(memory_format=torch.channels_last)).sample
        image = (image / 2 + 0.5).clamp(0, 1)
        image = (image.permute(0, 2, 3, 1).float() * 255).round().to(torch.uint8).cpu().numpy()
        return image[..., ::-1]

    def speak(
        self,
        samples: np.ndarray,
        start: int | None = None,
        replica: int = 0,
        left: np.ndarray | None = None,
        right: np.ndarray | None = None,
        enhance: dict | None = None,
    ) -> list[bytes]:
        """Frames for `samples`. `left`/`right` are the audio around them
        (a whole number of frames on the left): the features see it, so the
        first and last mouth shapes of a window are right, but it renders no
        frames of its own. `enhance`: the experimental lip-sync enhancement
        parts for this window (None: off, the unchanged path)."""
        import time

        torch = self.torch
        model = self.replicas[replica % len(self.replicas)]
        mark = time.perf_counter()
        count = self.frames_for(len(samples))
        left = np.zeros(0, dtype=np.float32) if left is None else left
        right = np.zeros(0, dtype=np.float32) if right is None else right
        skip = len(left) * self.fps // 16000
        samples = np.concatenate([left, samples, right])
        # MuseTalk's feature extractor reads a file; a temp WAV keeps us on its API.
        with tempfile.NamedTemporaryFile(suffix=".wav", delete=False) as handle:
            path = handle.name
        try:
            with wave.open(path, "wb") as out:
                out.setnchannels(1)
                out.setsampwidth(2)
                out.setframerate(16000)
                out.writeframes((np.clip(samples, -1, 1) * 32767).astype("<i2").tobytes())
            features, length = self.audio_processor.get_audio_feature(path, weight_dtype=model["dtype"])
            chunks = self.audio_processor.get_whisper_chunk(
                features, model["device"], model["dtype"], model["whisper"], length,
                fps=self.fps, audio_padding_length_left=2, audio_padding_length_right=2,
            )
        finally:
            os.unlink(path)
        mark = self._time("audio_ms", mark)

        if enhance and enhance.get("smooth"):
            # Smoothed over the whole context, so the window's edges see their
            # real neighbours.
            chunks = smooth_chunks(list(chunks))
        chunks = list(chunks[skip : skip + count])
        while chunks and len(chunks) < count:
            chunks.append(chunks[-1])
        count = len(chunks)
        if start is None:
            start = self.index
        cycle = len(self.latents)
        faces: list[tuple[int, np.ndarray]] = []
        cuda = model["device"].type == "cuda"
        unet_s = decode_s = 0.0
        with torch.no_grad():
            for batch_start in range(0, count, self.batch_size):
                batch = list(range(batch_start, min(count, batch_start + self.batch_size)))
                # Padded to batch_size with the last frame: one shape for the
                # whole session (cuDNN tuned once); the extra outputs are dropped.
                padded = batch + [batch[-1]] * (self.batch_size - len(batch))
                whisper_batch = torch.stack([chunks[i] for i in padded]).to(model["device"])
                latent_batch = torch.cat(
                    [self.latents[(start + i) % cycle] for i in padded], dim=0
                ).to(device=model["device"], dtype=model["dtype"])
                if cuda:
                    latent_batch = latent_batch.contiguous(memory_format=torch.channels_last)
                step = time.perf_counter()
                audio_features = model["pe"](whisper_batch)
                predicted = model["unet"].model(
                    latent_batch, model["timesteps"], encoder_hidden_states=audio_features
                ).sample
                if cuda:
                    torch.cuda.synchronize(model["device"])
                unet_s += time.perf_counter() - step
                step = time.perf_counter()
                recon = self._decode(model, predicted, bool(enhance and enhance.get("sharp")))[: len(batch)]
                decode_s += time.perf_counter() - step
                faces.extend((start + offset, face) for offset, face in zip(batch, recon))
        mark = self._time("gpu_ms", mark)
        self.timings["unet_ms"] = round(self.timings.get("unet_ms", 0) * 0.7 + unet_s * 300, 1)
        self.timings["decode_ms"] = round(self.timings.get("decode_ms", 0) * 0.7 + decode_s * 300, 1)
        frames = list(self.pool.map(lambda item: self._finish(*item, enhance), faces))
        self._time("blend_jpeg_ms", mark)
        self.index = max(self.index, start + count)
        return frames


def _replica_main(args, device_index: int, conn) -> None:
    """One GPU's own process: its model, its avatar data, its blending.

    Threads for two GPUs in one process shared one interpreter lock with the
    blending threads, and the two GPUs slowed each other down (measured on
    Kaggle: 64-87 ms a frame per GPU instead of ~64).
    """
    args.only_device = device_index
    engine = MuseTalkEngine(args)
    conn.send(("ready", engine.width, engine.height))
    while True:
        message = conn.recv()
        if message is None:
            break
        samples, start, left, right, enhance = (tuple(message) + (None, None, None))[:5]
        frames = engine.speak(samples, start, 0, left, right, enhance)
        conn.send((frames, engine.timings))


class MultiProcessEngine:
    """MuseTalk on every GPU, one process each, behind the engine interface.

    The worker hands windows out in turn (replica = window number); each
    replica process renders and blends its window and returns the JPEGs. This
    process only keeps the avatar frames for the idle face.
    """

    def __init__(self, args, gpus: int) -> None:
        import copy as copy_module
        import multiprocessing
        import threading

        context = multiprocessing.get_context("spawn")
        self.conns = []
        self.processes = []
        for index in range(gpus):
            parent, child = context.Pipe()
            process = context.Process(
                target=_replica_main, args=(copy_module.copy(args), index, child), daemon=True
            )
            process.start()
            self.conns.append(parent)
            self.processes.append(process)
        self.locks = [threading.Lock() for _ in range(gpus)]
        idle_args = copy_module.copy(args)
        idle_args.no_models = True
        self.base = MuseTalkEngine(idle_args)
        for conn in self.conns:
            _, self.width, self.height = conn.recv()
        self.replicas = [None] * gpus
        self.fps = args.fps
        self.window_frames = self.base.window_frames
        self.first_window_frames = self.base.first_window_frames
        self.index = 0
        self.timings: dict[str, float] = {}
        print(f"MuseTalk in {gpus} GPU processes", flush=True)

    def frames_for(self, samples: int) -> int:
        return samples * self.fps // 16000

    def speak(
        self,
        samples: np.ndarray,
        start: int | None = None,
        replica: int = 0,
        left: np.ndarray | None = None,
        right: np.ndarray | None = None,
        enhance: dict | None = None,
    ) -> list[bytes]:
        if start is None:
            start = self.index
        index = replica % len(self.conns)
        with self.locks[index]:
            self.conns[index].send((samples, start, left, right, enhance))
            frames, timings = self.conns[index].recv()
        self.timings = timings
        self.index = max(self.index, start + len(frames))
        return frames

    def idle(self) -> bytes:
        self.base.index = self.index
        frame = self.base.idle()
        self.index = self.base.index
        return frame

    def idle_at(self, position: int, quality: int | None = None) -> bytes:
        return self.base.idle_at(position, quality)

    def idle_cycle(self) -> int:
        return self.base.idle_cycle()
