"""Start the MuseTalk avatar worker on a free Kaggle GPU and connect JBWhisper.

  E:\\jbw-avatar-tools\\venv\\Scripts\\python.exe start.py --video C:\\path\\me.mp4
  E:\\jbw-avatar-tools\\venv\\Scripts\\python.exe start.py            (later runs: reuses your prepared avatar)

Needs the Kaggle CLI signed in (kaggle.json or KAGGLE_API_TOKEN) on an account
with a verified phone (Kaggle only gives GPU and internet to those).

What it does:
  1. builds the kit (worker code, MuseTalk preparation, your video or your
     already prepared avatar) and uploads it as your PRIVATE dataset
     <you>/jbw-live-avatar-kit,
  2. pushes kernel.py as your private notebook <you>/jbw-live-avatar on a
     T4 GPU with internet, capped at --max-minutes,
  3. follows its log; when the worker is up it writes the tunnel address to
     JBWhisper's data folder (avatar/kaggle-worker-url.txt), where the Live
     Avatar preferences (MuseTalk on Kaggle) pick it up by themselves,
  4. when the run ends (idle or max time) removes the address and keeps the
     prepared avatar locally, so the next run skips the preparation.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import secrets
import urllib.request
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
WORKER = HERE.parent
KIT_SLUG = "jbw-live-avatar-kit"
# Overridable for benches next to JBWhisper's own worker (a second notebook).
KERNEL_SLUG = os.environ.get("JBW_KERNEL_SLUG", "jbw-live-avatar")
DATA_DIR = Path(os.environ.get("APPDATA", "")) / "SecondBrain" / "AI Interviewer" / "data"
# A bench writes its address elsewhere, so JBWhisper's window never connects to it.
URL_FILE = Path(os.environ.get("JBW_URL_FILE", "")) if os.environ.get("JBW_URL_FILE") else DATA_DIR / "avatar" / "kaggle-worker-url.txt"
# A private topic per run on ntfy.sh: Kaggle's CLI shows logs only after a run.
RELAY = f"https://ntfy.sh/jbw-{secrets.token_hex(16)}"
# This run's kit: Kaggle mounts a new dataset version only some time after it
# reports "ready", so the kit carries a marker the notebook checks.
RUN_ID = secrets.token_hex(6)
CACHE = Path(os.environ.get("JBW_AVATAR_CACHE", r"E:\jbw-avatar-tools\cache"))


def kaggle(*args: str, check: bool = True) -> str:
    exe = Path(sys.executable).with_name("kaggle.exe")
    command = [str(exe) if exe.exists() else "kaggle", *args]
    done = subprocess.run(command, capture_output=True, text=True, encoding="utf-8", errors="replace")
    if check and done.returncode != 0:
        raise SystemExit(f"kaggle {' '.join(args)} failed:\n{done.stdout}\n{done.stderr}")
    return done.stdout + done.stderr


def username() -> str:
    token = Path.home() / ".kaggle" / "kaggle.json"
    if os.environ.get("KAGGLE_USERNAME"):
        return os.environ["KAGGLE_USERNAME"]
    if token.exists():
        return json.loads(token.read_text())["username"]
    out = kaggle("config", "view", check=False)
    for line in out.splitlines():
        if "username" in line.lower() and ":" in line:
            return line.split(":", 1)[1].strip()
    raise SystemExit("Kaggle is not signed in: put kaggle.json in %USERPROFILE%\\.kaggle (Kaggle → Settings → API)")


def build_kit(target: Path, user: str, args: argparse.Namespace) -> None:
    target.mkdir(parents=True, exist_ok=True)
    shutil.copy(WORKER / "server.py", target / "server.py")
    (target / "engines").mkdir(exist_ok=True)
    for name in ("__init__.py", "mock.py", "musetalk_engine.py"):
        shutil.copy(WORKER / "engines" / name, target / "engines" / name)
    shutil.copy(HERE / "prepare_avatar.py", target / "prepare_avatar.py")
    (target / "run.env").write_text(
        f"JBW_AVATAR_ID={args.avatar_id}\nJBW_IDLE_MINUTES={args.idle_minutes}\nJBW_MAX_MINUTES={args.max_minutes}\n"
        + ("JBW_SAMPLE_VIDEO=1\n" if args.sample else "")
        + f"JBW_RELAY={RELAY}\n",
        encoding="utf-8",
    )
    prepared = CACHE / f"avatar_{args.avatar_id}.tar"
    packed = CACHE / args.avatar_id / "avatar.pack"
    if not args.video and not args.sample and not packed.exists() and prepared.exists():
        # Pack it once: one file reads in seconds on Kaggle.
        subprocess.run([sys.executable, str(HERE / "pack_avatar.py"), str(prepared), str(packed.parent)], check=True)
    if packed.exists() and not args.video and not args.sample:
        # The layout Kaggle leaves an unpacked avatar in: avatar_<id>/<id>/.
        shutil.copytree(packed.parent, target / f"avatar_{args.avatar_id}" / args.avatar_id)
        print(f"using your packed avatar {packed}")
    elif args.sample:
        print("pipeline test with MuseTalk's own sample video (not your face)")
    elif args.video:
        shutil.copy(args.video, target / f"avatar{Path(args.video).suffix.lower()}")
        print(f"video: {args.video} (the avatar is prepared on Kaggle, once)")
    elif prepared.exists():
        shutil.copy(prepared, target / prepared.name)
        print(f"reusing your prepared avatar {prepared}")
    else:
        raise SystemExit("No video and no prepared avatar yet: run once with --video <your video>")
    # Every other avatar already prepared here stays in the kit too, so the
    # Live Avatar setting can switch between them without a new upload.
    for other in sorted(CACHE.glob("*/avatar.pack")):
        other_id = other.parent.name
        folder = target / f"avatar_{other_id}" / other_id
        if other_id != args.avatar_id and not folder.exists():
            shutil.copytree(other.parent, folder)
            print(f"keeping your prepared avatar '{other_id}' in the kit")
    (target / f"kit-{RUN_ID}.txt").write_text(RUN_ID, encoding="utf-8")
    (target / "dataset-metadata.json").write_text(
        json.dumps({"title": KIT_SLUG, "id": f"{user}/{KIT_SLUG}", "licenses": [{"name": "other"}]}),
        encoding="utf-8",
    )


def kit_updated(user: str) -> str:
    """The kit dataset's lastUpdated (UTC), from Kaggle's listing."""
    out = kaggle("datasets", "list", "--mine", "-v", "--search", KIT_SLUG, check=False)
    for line in out.splitlines():
        if line.startswith(f"{user}/{KIT_SLUG},"):
            return line.split(",")[3]
    return ""


def upload_kit(kit: Path, user: str) -> None:
    before = kit_updated(user)
    exists = "ready" in kaggle("datasets", "status", f"{user}/{KIT_SLUG}", check=False).lower()
    if exists:
        print("updating your private dataset", f"{user}/{KIT_SLUG}")
        kaggle("datasets", "version", "-p", str(kit), "-m", "JBWhisper avatar kit", "--dir-mode", "zip")
    else:
        print("creating your private dataset", f"{user}/{KIT_SLUG}")
        kaggle("datasets", "create", "-p", str(kit), "--dir-mode", "zip")
    # The new version counts once Kaggle lists a newer lastUpdated and calls
    # the dataset ready (its file list is paged, thousands of frames long).
    for _ in range(120):
        status = kaggle("datasets", "status", f"{user}/{KIT_SLUG}", check=False).strip().lower()
        updated = kit_updated(user)
        if "ready" in status and updated and updated != before:
            print(f"dataset version with this run's kit is ready ({updated} UTC)")
            time.sleep(20)  # and give the mount a moment more
            return
        time.sleep(5)
    raise SystemExit("this run's dataset version did not appear within 10 minutes")


def push_kernel(user: str, args: argparse.Namespace) -> None:
    folder = Path(tempfile.mkdtemp(prefix="jbw-kernel-"))
    settings = {
        "JBW_AVATAR_ID": args.avatar_id,
        "JBW_IDLE_MINUTES": str(args.idle_minutes),
        "JBW_MAX_MINUTES": str(args.max_minutes),
        "JBW_RELAY": RELAY,
        "JBW_RUN_ID": RUN_ID,
    }
    if args.sample:
        settings["JBW_SAMPLE_VIDEO"] = "1"
    if args.fps:
        settings["JBW_FPS"] = str(args.fps)
    if args.window:
        settings["JBW_WINDOW"] = str(args.window)
    if args.no_upload:
        # The kit already on Kaggle is used as it is: no marker to check.
        settings.pop("JBW_RUN_ID")
    # The run's settings travel in the notebook code itself, which is always
    # the pushed version (the dataset may still be mounted at an older one).
    head = "import os\n" + "".join(f"os.environ[{k!r}] = {v!r}\n" for k, v in settings.items())
    # The worker code travels in the notebook too (a few kB): the dataset then
    # only has to carry the avatar, and a code change needs no re-upload.
    import base64

    code = {
        "server.py": WORKER / "server.py",
        "own_voice.py": WORKER / "own_voice.py",
        "tts_service.py": WORKER / "tts_service.py",
        "engines/__init__.py": WORKER / "engines" / "__init__.py",
        "engines/mock.py": WORKER / "engines" / "mock.py",
        "engines/musetalk_engine.py": WORKER / "engines" / "musetalk_engine.py",
        "prepare_avatar.py": HERE / "prepare_avatar.py",
    }
    packed = {name: base64.b64encode(path.read_bytes()).decode("ascii") for name, path in code.items()}
    head += f"JBW_CODE = {packed!r}\n"
    (folder / "kernel.py").write_text(head + (HERE / "kernel.py").read_text(encoding="utf-8"), encoding="utf-8")
    (folder / "kernel-metadata.json").write_text(
        json.dumps(
            {
                "id": f"{user}/{KERNEL_SLUG}",
                "title": KERNEL_SLUG,
                "code_file": "kernel.py",
                "language": "python",
                "kernel_type": "script",
                "is_private": True,
                "enable_gpu": True,
                "enable_internet": True,
                "dataset_sources": [f"{user}/{KIT_SLUG}"],
                "competition_sources": [],
                "kernel_sources": [],
            }
        ),
        encoding="utf-8",
    )
    timeout = str((int(args.max_minutes) + 40) * 60)
    print(f"starting {user}/{KERNEL_SLUG} on a T4 GPU (stops after {args.max_minutes} min at the latest)")
    pushed = kaggle("kernels", "push", "-p", str(folder), "--accelerator", "NvidiaTeslaT4", "-t", timeout).strip()
    print(pushed)
    if "error" in pushed.lower():
        # e.g. "Maximum batch GPU session count of 2 reached": earlier runs
        # are still up (each stops after its idle minutes).
        raise SystemExit(f"Kaggle did not start the run: {pushed}")


def relay_lines(since: str) -> tuple[list[str], str]:
    """New messages on the run's relay topic."""
    try:
        with urllib.request.urlopen(f"{RELAY}/json?poll=1&since={since}", timeout=15) as response:
            lines, last = [], since
            for raw in response.read().decode("utf-8").splitlines():
                event = json.loads(raw)
                if event.get("event") == "message":
                    lines.append(event.get("message", ""))
                    last = event.get("id", last)
            return lines, last
    except Exception:  # noqa: BLE001 - try again next round
        return [], since


def follow(user: str, args: argparse.Namespace) -> None:
    kernel = f"{user}/{KERNEL_SLUG}"
    seen = 0
    since = "all"
    connected = False
    try:
        while True:
            time.sleep(5)
            status = kaggle("kernels", "status", kernel, check=False).lower()
            relayed, since = relay_lines(since)
            logs = kaggle("kernels", "logs", kernel, check=False) if "running" not in status else ""
            new = "\n".join(relayed) + "\n" + logs[seen:]
            seen = max(seen, len(logs))
            for line in new.splitlines():
                if "JBW" in line or "Error" in line or "Traceback" in line:
                    print("  kaggle:", line.strip()[:300])
                found = re.search(r"JBW_WORKER_URL=(wss://[a-z0-9-]+\.trycloudflare\.com)", line)
                if found:
                    url = found.group(1)
                    URL_FILE.parent.mkdir(parents=True, exist_ok=True)
                    URL_FILE.write_text(url, encoding="utf-8")
                    connected = True
                    print(f"\nREADY: JBWhisper connects to {url}\n"
                          "Live Avatar tab: MuseTalk → Kaggle. Then start Practice or Training with the avatar.\n"
                          f"The worker stops by itself after {args.idle_minutes} idle minutes "
                          f"or {args.max_minutes} minutes. Ctrl+C here only stops following.")
            if any(word in status for word in ("complete", "error", "cancel")):
                print("Kaggle run ended:", status.strip())
                break
    except KeyboardInterrupt:
        print("stopped following; the Kaggle run ends by itself (idle/max time)")
        return
    finally:
        if URL_FILE.exists():
            URL_FILE.unlink()
    # Keep the prepared avatar, so the next run skips the preparation.
    out = Path(tempfile.mkdtemp(prefix="jbw-output-"))
    kaggle("kernels", "output", kernel, "-p", str(out), check=False)
    for tar in out.glob("avatar_*.tar"):
        CACHE.mkdir(parents=True, exist_ok=True)
        shutil.move(str(tar), CACHE / tar.name)
        print(f"prepared avatar kept: {CACHE / tar.name}")
    if not connected:
        print("The worker never reported an address - see the log above.")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--video", help="a video of you, 30 s-5 min, face to the camera (first run)")
    parser.add_argument("--avatar-id", default="me")
    parser.add_argument("--sample", action="store_true",
                        help="pipeline test with MuseTalk's sample video instead of yours")
    parser.add_argument("--idle-minutes", type=int, default=15)
    parser.add_argument("--max-minutes", type=int, default=120)
    parser.add_argument("--follow-only", action="store_true", help="only follow a run already started")
    parser.add_argument("--no-upload", action="store_true",
                        help="reuse the kit already on Kaggle (code and avatar unchanged); only push the notebook")
    parser.add_argument("--fps", type=int, default=0, help="video frames per second (worker default 20)")
    parser.add_argument("--window", type=int, default=0, help="frames rendered per window (worker default)")
    parser.add_argument("--upload-only", action="store_true",
                        help="only build and upload the kit (e.g. after a new avatar was prepared); start no worker")
    args = parser.parse_args()

    if args.sample and args.avatar_id == "me":
        args.avatar_id = "sample"
    user = username()
    if not args.follow_only:
        if not args.no_upload:
            kit = Path(tempfile.mkdtemp(prefix="jbw-kit-"))
            build_kit(kit, user, args)
            upload_kit(kit, user)
        if args.upload_only:
            print("kit uploaded; JBWhisper starts the worker itself")
            return
        push_kernel(user, args)
    follow(user, args)


if __name__ == "__main__":
    main()
