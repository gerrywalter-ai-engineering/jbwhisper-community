"""Prepare a MuseTalk 1.5 avatar from a video of you, without mmpose.

MuseTalk's own preparation (scripts/realtime_inference.py, preparation: True)
needs mmpose/mmcv only for 68 face landmarks per frame (DWPose keypoints
23..90). The pip package `face-alignment` returns the same 68-point layout,
so this reproduces MuseTalk's preparation exactly - same bbox formula, same
latents, masks and files - with dependencies that install anywhere.

Run from the MuseTalk checkout (it loads ./models):

  python prepare_avatar.py --video /path/me.mp4 --avatar-id me

Writes results/v15/avatars/<id>/: latents.pt, coords.pkl, mask_coords.pkl,
full_imgs/NNNNNNNN.png, mask/NNNNNNNN.png - what engines/musetalk_engine.py
loads.
"""

from __future__ import annotations

import argparse
import os
import pickle
import sys
import time

import cv2
import numpy as np
import torch


def allow_legacy_checkpoints(torch) -> None:
    """PyTorch 2.6 made torch.load weights_only=True by default, which refuses
    MuseTalk's and face-parsing's legacy checkpoints. They come from the
    projects' own download locations, so they load the way they were saved."""
    original = torch.load

    def load(*args, **kwargs):
        kwargs.setdefault("weights_only", False)
        return original(*args, **kwargs)

    torch.load = load


def log(message: str) -> None:
    print(f"[prepare] {message}", flush=True)


def read_video(path: str, max_seconds: float, max_height: int) -> tuple[list[np.ndarray], float]:
    capture = cv2.VideoCapture(path)
    fps = capture.get(cv2.CAP_PROP_FPS) or 25.0
    frames: list[np.ndarray] = []
    limit = int(max_seconds * fps)
    while len(frames) < limit:
        ok, frame = capture.read()
        if not ok:
            break
        if frame.shape[0] > max_height:
            scale = max_height / frame.shape[0]
            frame = cv2.resize(frame, (int(frame.shape[1] * scale) // 2 * 2, max_height), interpolation=cv2.INTER_AREA)
        frames.append(frame)
    capture.release()
    if not frames:
        raise SystemExit(f"no frames could be read from {path}")
    return frames, fps


def face_box(landmarks: np.ndarray, detected: np.ndarray | None, bbox_shift: int) -> tuple[int, int, int, int] | None:
    """MuseTalk's get_landmark_and_bbox, for one frame's 68 landmarks."""
    lm = landmarks.astype(np.int32)
    half_face = lm[29].copy()
    if bbox_shift != 0:
        half_face[1] = bbox_shift + half_face[1]
    half_face_dist = np.max(lm[:, 1]) - half_face[1]
    upper = max(0, half_face[1] - half_face_dist)
    x1, y1, x2, y2 = int(np.min(lm[:, 0])), int(upper), int(np.max(lm[:, 0])), int(np.max(lm[:, 1]))
    if y2 - y1 <= 0 or x2 - x1 <= 0 or x1 < 0:
        if detected is None:
            return None
        return tuple(int(v) for v in detected[:4])  # type: ignore[return-value]
    return x1, y1, x2, y2


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--video", required=True)
    parser.add_argument("--avatar-id", default="me")
    parser.add_argument("--bbox-shift", type=int, default=0)
    parser.add_argument("--extra-margin", type=int, default=10)
    parser.add_argument("--max-seconds", type=float, default=60.0, help="frames used for the idle cycle")
    parser.add_argument("--max-height", type=int, default=720)
    args = parser.parse_args()

    sys.path.insert(0, os.getcwd())
    allow_legacy_checkpoints(torch)
    import face_alignment

    from musetalk.utils.blending import get_image_prepare_material
    from musetalk.utils.face_parsing import FaceParsing
    from musetalk.utils.utils import load_all_model

    device = "cuda" if torch.cuda.is_available() else "cpu"
    base = f"./results/v15/avatars/{args.avatar_id}"
    os.makedirs(f"{base}/full_imgs", exist_ok=True)
    os.makedirs(f"{base}/mask", exist_ok=True)

    started = time.time()
    frames, fps = read_video(args.video, args.max_seconds, args.max_height)
    log(f"{len(frames)} frames at {fps:.1f} fps, {frames[0].shape[1]}x{frames[0].shape[0]}")

    landmarks_type = getattr(face_alignment.LandmarksType, "TWO_D", None) or face_alignment.LandmarksType._2D
    aligner = face_alignment.FaceAlignment(landmarks_type, device=device, flip_input=False)
    coords: list[tuple[int, int, int, int] | None] = []
    for index, frame in enumerate(frames):
        rgb = cv2.cvtColor(frame, cv2.COLOR_BGR2RGB)
        found = aligner.get_landmarks_from_image(rgb, return_bboxes=True)
        landmarks, _, boxes = found if isinstance(found, tuple) else (found, None, None)
        if not landmarks:
            coords.append(None)
            continue
        box = face_box(np.asarray(landmarks[0]), None if not boxes else np.asarray(boxes[0]), args.bbox_shift)
        coords.append(box)
        if index % 100 == 0:
            log(f"landmarks {index}/{len(frames)}")
    kept = [(frame, box) for frame, box in zip(frames, coords) if box is not None]
    if len(kept) < 10:
        raise SystemExit("too few frames with a detectable face: record facing the camera, in good light")
    log(f"face found in {len(kept)}/{len(frames)} frames")
    del aligner
    torch.cuda.empty_cache()

    vae, _, _ = load_all_model(device=device)
    frame_list: list[np.ndarray] = []
    coord_list: list[list[int]] = []
    latents = []
    for frame, (x1, y1, x2, y2) in kept:
        y2 = min(y2 + args.extra_margin, frame.shape[0])  # MuseTalk 1.5
        crop = cv2.resize(frame[y1:y2, x1:x2], (256, 256), interpolation=cv2.INTER_LANCZOS4)
        latents.append(vae.get_latents_for_unet(crop))
        frame_list.append(frame)
        coord_list.append([x1, y1, x2, y2])
    log(f"latents for {len(latents)} frames")

    # The idle cycle runs forward then backward, so it never jumps.
    frame_cycle = frame_list + frame_list[::-1]
    coord_cycle = coord_list + coord_list[::-1]
    latent_cycle = latents + latents[::-1]

    parsing = FaceParsing(left_cheek_width=90, right_cheek_width=90)
    mask_coords = []
    for index, frame in enumerate(frame_cycle):
        cv2.imwrite(f"{base}/full_imgs/{index:08d}.png", frame)
        mask, crop_box = get_image_prepare_material(frame, coord_cycle[index], fp=parsing, mode="jaw")
        cv2.imwrite(f"{base}/mask/{index:08d}.png", mask)
        mask_coords.append(crop_box)
    with open(f"{base}/coords.pkl", "wb") as handle:
        pickle.dump(coord_cycle, handle)
    with open(f"{base}/mask_coords.pkl", "wb") as handle:
        pickle.dump(mask_coords, handle)
    torch.save(latent_cycle, f"{base}/latents.pt")
    log(f"avatar '{args.avatar_id}' ready: {len(frame_cycle)} frames in the cycle, {time.time() - started:.0f} s")


if __name__ == "__main__":
    main()
