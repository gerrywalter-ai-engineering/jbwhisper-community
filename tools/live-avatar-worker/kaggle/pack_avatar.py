"""Pack a prepared MuseTalk avatar into one file the worker reads in seconds.

A prepared avatar is thousands of small files (one JPEG frame and one PNG
mask per cycle frame). Kaggle's dataset storage reads many small files very
slowly - with one process per GPU the worker took many minutes to start. This
writes, next to the avatar's latents.pt / coords.pkl / mask_coords.pkl:

  avatar.pack   8-byte LE header length, JSON header, then the blobs:
                every frame cut to the face square (JPEG 95) and every mask
                (PNG, as prepared); the header holds the square and offsets.

  python pack_avatar.py E:\\jbw-avatar-tools\\cache\\avatar_me.tar  E:\\jbw-avatar-tools\\cache\\me
  python pack_avatar.py /kaggle/temp/MuseTalk/results/v15/avatars/me  /kaggle/working/me

Only numpy and OpenCV are needed (no torch): latents.pt is copied as it is.
"""

from __future__ import annotations

import io
import json
import os
import pickle
import sys
import tarfile

import cv2
import numpy as np

# The same square as engines/musetalk_engine.py: this many times the face box.
FACE_MARGIN = 2.0


def face_square(coords: list, width: int, height: int) -> tuple[int, int, int]:
    """(left, top, side) of the square around the face area of the cycle."""
    boxes = np.array([[int(v) for v in box] for box in coords])
    x1, y1 = boxes[:, 0].min(), boxes[:, 1].min()
    x2, y2 = boxes[:, 2].max(), boxes[:, 3].max()
    side = min(int(max(x2 - x1, y2 - y1) * FACE_MARGIN), width, height)
    centre_x, centre_y = (x1 + x2) // 2, (y1 + y2) // 2 - int(0.08 * side)
    left = int(min(max(centre_x - side // 2, 0), width - side))
    top = int(min(max(centre_y - side // 2, 0), height - side))
    return left, top, side


class Source:
    """A prepared avatar as a folder or as the tar the Kaggle run saves."""

    def __init__(self, path: str) -> None:
        self.tar = tarfile.open(path) if os.path.isfile(path) else None
        self.root = path
        if self.tar:
            names = self.tar.getnames()
            self.prefix = names[0].split("/")[0] + "/"
            self.names = names
        else:
            self.prefix = ""
            self.names = []
            for folder, _, files in os.walk(path):
                for name in files:
                    self.names.append(os.path.relpath(os.path.join(folder, name), path).replace(os.sep, "/"))

    def read(self, name: str) -> bytes:
        if self.tar:
            return self.tar.extractfile(self.prefix + name).read()
        with open(os.path.join(self.root, name), "rb") as handle:
            return handle.read()

    def numbered(self, folder: str) -> list[str]:
        found = []
        for name in self.names:
            name = name[len(self.prefix):] if name.startswith(self.prefix) else name
            if name.startswith(folder + "/") and name.rsplit(".", 1)[-1].lower() in ("jpg", "jpeg", "png"):
                found.append(name)
        return sorted(found, key=lambda n: int(os.path.splitext(os.path.basename(n))[0]))


def pack(source_path: str, target: str) -> None:
    source = Source(source_path)
    os.makedirs(target, exist_ok=True)
    coords = pickle.loads(source.read("coords.pkl"))
    frames = source.numbered("full_imgs")
    masks = source.numbered("mask")
    first = cv2.imdecode(np.frombuffer(source.read(frames[0]), np.uint8), cv2.IMREAD_COLOR)
    height, width = first.shape[:2]
    left, top, side = face_square(coords, width, height)
    header = {"version": 1, "square": [left, top, side], "source": [width, height], "frames": [], "masks": []}
    blobs = io.BytesIO()
    for index, name in enumerate(frames):
        frame = cv2.imdecode(np.frombuffer(source.read(name), np.uint8), cv2.IMREAD_COLOR)
        ok, jpeg = cv2.imencode(".jpg", frame[top:top + side, left:left + side], [cv2.IMWRITE_JPEG_QUALITY, 95])
        header["frames"].append([blobs.tell(), len(jpeg)])
        blobs.write(jpeg.tobytes())
        if index % 500 == 0:
            print(f"frames {index}/{len(frames)}", flush=True)
    for name in masks:
        data = source.read(name)
        header["masks"].append([blobs.tell(), len(data)])
        blobs.write(data)
    encoded = json.dumps(header).encode("utf-8")
    with open(os.path.join(target, "avatar.pack"), "wb") as out:
        out.write(len(encoded).to_bytes(8, "little"))
        out.write(encoded)
        out.write(blobs.getbuffer())
    for name in ("latents.pt", "coords.pkl", "mask_coords.pkl"):
        with open(os.path.join(target, name), "wb") as out:
            out.write(source.read(name))
    size = os.path.getsize(os.path.join(target, "avatar.pack")) / 1e6
    print(f"packed {len(frames)} frames and {len(masks)} masks, square {side}px at ({left},{top}): {size:.0f} MB")


def read_pack(path: str):
    """(frames cut to the square, masks, (left, top, side)) from avatar.pack."""
    with open(path, "rb") as handle:
        length = int.from_bytes(handle.read(8), "little")
        header = json.loads(handle.read(length))
        data = handle.read()
    view = memoryview(data)
    frames = [cv2.imdecode(np.frombuffer(view[o:o + n], np.uint8), cv2.IMREAD_COLOR) for o, n in header["frames"]]
    masks = [cv2.imdecode(np.frombuffer(view[o:o + n], np.uint8), cv2.IMREAD_COLOR) for o, n in header["masks"]]
    return frames, masks, tuple(header["square"])


if __name__ == "__main__":
    if len(sys.argv) != 3:
        raise SystemExit(__doc__)
    pack(sys.argv[1], sys.argv[2])
