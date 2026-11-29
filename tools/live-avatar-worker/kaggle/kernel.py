"""JBWhisper live avatar - MuseTalk worker on a free Kaggle GPU.

Pushed and started by start.py on the person's PC; never run by hand. Steps:
  1. installs MuseTalk 1.5 and the few packages it needs (no mmpose/mmcv),
  2. downloads the MuseTalk 1.5, sd-vae, whisper-tiny and face-parsing weights,
  3. prepares the person's avatar from avatar.mp4 in the kit dataset, or
     reuses a prepared one (avatar_<id>.tar), and saves it for next time,
  4. starts the worker (engine musetalk) and a free cloudflared tunnel, and
     prints JBW_WORKER_URL=wss://... for start.py to hand to JBWhisper,
  5. stops when no avatar window was connected for IDLE minutes, or after
     MAX minutes - free GPU hours are limited - and at once when JBWhisper
     closes: a "JBW_CANCEL <stop token>" line on the run's relay ends it at
     any step, also a run Kaggle only starts after JBWhisper is gone.
Every step prints a line starting with "JBW " so start.py can follow it.
"""

import glob
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import threading
import time
import urllib.request

AVATAR_ID = os.environ.get("JBW_AVATAR_ID", "me")
IDLE_MINUTES = os.environ.get("JBW_IDLE_MINUTES", "15")
MAX_MINUTES = os.environ.get("JBW_MAX_MINUTES", "120")
WORK = "/kaggle/working"
# How often the relay is read for JBWhisper's cancel line. ntfy.sh refills a
# visitor's requests at one per 5 s; 15 s leaves room for the progress lines.
CANCEL_CHECK_SECONDS = 15
# The worker and tunnel processes, ended with the run on a cancel.
CHILDREN: list = []
MUSETALK = "/kaggle/temp/MuseTalk"


def say(message: str) -> None:
    print(f"JBW {message}", flush=True)
    relay(f"JBW {message}")


def relay(message: str) -> None:
    """Kaggle's CLI shows a run's log only after it ends, so progress and the
    tunnel address also go to the run's own private ntfy.sh topic (random,
    made by start.py). Only these lines leave Kaggle."""
    url = os.environ.get("JBW_RELAY")
    if not url:
        return
    try:
        urllib.request.urlopen(urllib.request.Request(url, data=message.encode("utf-8"), method="POST"), timeout=10)
    except Exception:  # noqa: BLE001 - the relay is a convenience
        pass


def cancelled() -> bool:
    """Whether JBWhisper left this run's cancel line on its relay."""
    url = os.environ.get("JBW_RELAY")
    token = os.environ.get("JBW_STOP_TOKEN")
    if not url or not token:
        return False
    try:
        with urllib.request.urlopen(f"{url}/json?poll=1&since=all", timeout=10) as answer:
            body = answer.read().decode("utf-8", "replace")
    except Exception:  # noqa: BLE001 - asked again in a moment
        return False
    for raw in body.splitlines():
        try:
            event = json.loads(raw)
        except ValueError:
            continue
        if event.get("event") == "message" and event.get("message", "").strip() == f"JBW_CANCEL {token}":
            return True
    return False


def end_now() -> None:
    """JBWhisper closed: end the worker, the tunnel and this run (Kaggle
    frees the GPU when the script exits)."""
    for child in CHILDREN:
        try:
            child.kill()
        except Exception:  # noqa: BLE001
            pass
    print("JBW cancelled by JBWhisper", flush=True)
    relay("JBW_WORKER_STOPPED")
    os._exit(0)


def watch_for_cancel() -> None:
    """Checked once now (a run Kaggle started after JBWhisper closed ends
    before it installs anything), then in the background for the whole run."""
    if cancelled():
        end_now()

    def loop() -> None:
        while True:
            time.sleep(CANCEL_CHECK_SECONDS)
            if cancelled():
                end_now()

    threading.Thread(target=loop, daemon=True).start()


# Experimental own voice: where the voice service is prepared (server.py reads
# READY or FAILED there), and the voice model it uses (Apache-2.0).
TTS_DIR = "/kaggle/temp/tts"
VOICE_MODEL = "FunAudioLLM/Fun-CosyVoice3-0.5B-2512"
# vLLM + TensorRT + fp16: the only setup faster than real time on a T4
# (bench 2026-11-23: 0.63-0.95 x real time; without them 1.15-1.57 x).
# Installed first and on their own: all at once, pip backtracked through old
# lightning releases and landed on PyYAML 5.4.1, which does not build.
VOICE_ACCELERATION = (
    "vllm==0.11.0 transformers==4.57.1 tensorrt-cu12==10.13.3.9 tensorrt-cu12-bindings==10.13.3.9 "
    "tensorrt-cu12-libs==10.13.3.9"
)
VOICE_PACKAGES = (
    # torch pinned to vLLM's version: unpinned, this step pulled in torch 2.15
    # (CUDA 13) and vLLM no longer loaded (undefined symbol ncclCommResume).
    "torch==2.8.0 torchaudio==2.8.0 torchvision==0.23.0 'pyyaml>=6' lightning==2.2.4 conformer diffusers gdown hydra-core HyperPyYAML inflect librosa matplotlib "
    "modelscope omegaconf onnx onnxruntime-gpu openai-whisper pyarrow pyworld rich soundfile x-transformers wetext "
    "wget tiktoken"
)


def prepare_own_voice(code: str) -> None:
    """In the background, once the avatar runs: the voice service's own Python
    environment (system packages visible, CosyVoice's pinned versions only
    inside it - MuseTalk's environment stays as it is), CosyVoice's code and
    the voice model. The voice itself comes only from the person's own
    samples, sent later by JBWhisper."""
    import json as json_module

    os.makedirs(TTS_DIR, exist_ok=True)
    started = time.time()
    log_path = os.path.join(TTS_DIR, "setup.log")
    try:
        with open(log_path, "w", encoding="utf-8") as log_file:
            def quiet(command: str) -> None:
                subprocess.run(command, shell=True, check=True, stdout=log_file, stderr=subprocess.STDOUT)

            say(f"own voice 1/4: voice code ({shutil.disk_usage('/kaggle/temp').free // 2**30} GB free)")
            if not os.path.isdir("/kaggle/temp/CosyVoice"):
                quiet("git clone --depth 1 --recurse-submodules --shallow-submodules "
                      "https://github.com/FunAudioLLM/CosyVoice.git /kaggle/temp/CosyVoice")
            env = "/kaggle/temp/ttsenv"
            if not os.path.exists(f"{env}/bin/python"):
                # Kaggle's Python has no ensurepip: "python3 -m venv" failed
                # there every time (2026-11-23), so the own voice never came
                # up on Kaggle. The environment is made without pip; the
                # system's pip, visible through the system packages, installs
                # into it (outside packages are shadowed, never touched).
                shutil.rmtree(env, ignore_errors=True)
                quiet(f"{sys.executable} -m venv --without-pip --system-site-packages {env}")
            quiet(f"{env}/bin/python -m pip --version")
            say(f"own voice 2/4: vLLM and TensorRT ({time.time() - started:.0f} s)")
            quiet(f"{env}/bin/python -m pip install -q {VOICE_ACCELERATION}")
            say(f"own voice 3/4: voice packages ({time.time() - started:.0f} s)")
            quiet(f"{env}/bin/python -m pip install -q {VOICE_PACKAGES}")
        say(f"own voice 4/4: voice model ({time.time() - started:.0f} s)")
        from huggingface_hub import snapshot_download

        model = snapshot_download(VOICE_MODEL, local_dir="/kaggle/temp/cv3", allow_patterns=[
            "CosyVoice-BlankEN/*", "campplus.onnx", "config.json", "configuration.json", "cosyvoice3.yaml",
            "flow.pt", "hift.pt", "llm.pt", "speech_tokenizer_v3.onnx", "flow.decoder.estimator.fp32.onnx"])
        with open(os.path.join(TTS_DIR, "READY"), "w", encoding="utf-8") as handle:
            json_module.dump({"python": "/kaggle/temp/ttsenv/bin/python", "service": f"{code}/tts_service.py",
                              "cosyvoice": "/kaggle/temp/CosyVoice", "model": model, "gpu": 0,
                              "flags": ["--vllm", "--trt"]}, handle)
        say(f"own voice prepared in {time.time() - started:.0f} s")
    except Exception as error:  # noqa: BLE001 - the avatar runs on without it
        tail = open(log_path, encoding="utf-8", errors="replace").read()[-600:] if os.path.exists(log_path) else ""
        with open(os.path.join(TTS_DIR, "FAILED"), "w", encoding="utf-8") as handle:
            handle.write(f"{error} {tail}")
        print(f"JBW own voice could not be prepared: {error}\n{tail}", flush=True)
        relay(f"JBW worker: own voice could not be prepared: {error}"[:300])
        relay(f"JBW worker: own voice log: {' '.join(tail.split())[-400:]}")


def run(command: str, cwd: str | None = None) -> None:
    say(f"$ {command}")
    subprocess.run(command, shell=True, check=True, cwd=cwd)


def find_kit() -> str:
    # The kit JBWhisper uploads by itself carries only the avatar (video or
    # prepared) and a kit-<run>.txt marker; older kits carried server.py.
    found = glob.glob("/kaggle/input/**/kit-*.txt", recursive=True) or glob.glob(
        "/kaggle/input/**/server.py", recursive=True
    )
    if not found:
        raise SystemExit("JBW error: the jbw-live-avatar-kit dataset is not attached")
    return os.path.dirname(found[0])


def settings_from_kit(kit: str) -> None:
    """Older kits carried the run settings as KEY=value lines; the settings
    pushed with this notebook win."""
    path = os.path.join(kit, "run.env")
    if not os.path.exists(path):
        return
    for line in open(path, encoding="utf-8"):
        if "=" in line:
            key, value = line.strip().split("=", 1)
            os.environ.setdefault(key, value)


def download(url: str, target: str) -> None:
    os.makedirs(os.path.dirname(target), exist_ok=True)
    if not os.path.exists(target):
        urllib.request.urlretrieve(url, target)


def unpack_code(kit: str) -> str:
    """The worker code pushed with this notebook, or the kit's copy."""
    packed = globals().get("JBW_CODE")
    if not packed:
        return kit
    import base64

    target = "/kaggle/temp/jbw-code"
    for name, data in packed.items():
        path = os.path.join(target, name)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "wb") as handle:
            handle.write(base64.b64decode(data))
    return target


def main() -> None:
    started = time.time()
    watch_for_cancel()
    kit = find_kit()
    code = unpack_code(kit)
    settings_from_kit(kit)
    run_id = os.environ.get("JBW_RUN_ID")
    if run_id and not os.path.exists(os.path.join(kit, f"kit-{run_id}.txt")):
        raise SystemExit(
            "JBW error: Kaggle mounted an older version of the kit dataset; start again in a minute"
        )
    global AVATAR_ID, IDLE_MINUTES, MAX_MINUTES
    AVATAR_ID = os.environ.get("JBW_AVATAR_ID", AVATAR_ID)
    IDLE_MINUTES = os.environ.get("JBW_IDLE_MINUTES", IDLE_MINUTES)
    MAX_MINUTES = os.environ.get("JBW_MAX_MINUTES", MAX_MINUTES)
    say(f"step 1/5 kit at {kit}, avatar '{AVATAR_ID}'")
    import torch

    if not torch.cuda.is_available():
        say("error: this run got no GPU. Kaggle gives GPUs only to phone-verified accounts "
            "(kaggle.com → Settings → Phone verification), and only while weekly GPU quota is left.")
    else:
        say(f"GPU {torch.cuda.get_device_name(0)}")
    try:
        urllib.request.urlopen("https://github.com", timeout=10)
        say("internet ok")
    except Exception as error:  # noqa: BLE001
        raise SystemExit(f"JBW error: no internet in this run ({error}). Kaggle needs a phone-verified account for it.")
    # Errors reach the starter too, not only Kaggle's log.
    previous_hook = sys.excepthook

    def report(kind, value, trace):
        relay(f"JBW error: {kind.__name__}: {value}"[:500])
        previous_hook(kind, value, trace)

    sys.excepthook = report
    if not torch.cuda.is_available():
        raise SystemExit("JBW error: no GPU")

    # 1. MuseTalk and what it needs. Kaggle's torch/torchvision/transformers
    # stay as they are; diffusers is pinned to MuseTalk's version.
    if not os.path.isdir(MUSETALK):
        run(f"git clone --depth 1 https://github.com/TMElyralab/MuseTalk.git {MUSETALK}")
    run(
        f"{sys.executable} -m pip install -q diffusers==0.30.2 accelerate einops omegaconf "
        "librosa soundfile face-alignment websockets gdown huggingface_hub"
    )
    say("step 2/5 weights")
    from huggingface_hub import hf_hub_download

    models = os.path.join(MUSETALK, "models")
    for repo, files, folder in [
        ("TMElyralab/MuseTalk", ["musetalkV15/musetalk.json", "musetalkV15/unet.pth"], models),
        ("stabilityai/sd-vae-ft-mse", ["config.json", "diffusion_pytorch_model.bin", "diffusion_pytorch_model.safetensors"], f"{models}/sd-vae"),
        ("openai/whisper-tiny", ["config.json", "pytorch_model.bin", "preprocessor_config.json"], f"{models}/whisper"),
        # TAESD: the fast decoder for the same latent space (see the engine).
        ("madebyollin/taesd", ["config.json", "diffusion_pytorch_model.safetensors"], f"{models}/taesd"),
    ]:
        for name in files:
            hf_hub_download(repo, name, local_dir=folder)
    parse = f"{models}/face-parse-bisent"
    download("https://download.pytorch.org/models/resnet18-5c106cde.pth", f"{parse}/resnet18-5c106cde.pth")
    if not os.path.exists(f"{parse}/79999_iter.pth"):
        run(f"gdown --id 154JgKpzCPW82qINcVieuPH3fZ2e0P812 -O {parse}/79999_iter.pth")
    say(f"weights ready after {time.time() - started:.0f} s")

    # 3. The avatar: reuse a prepared one, or prepare it from the video once.
    avatar_dir = f"{MUSETALK}/results/v15/avatars/{AVATAR_ID}"
    prepared = os.path.join(kit, f"avatar_{AVATAR_ID}.tar")
    # Kaggle unpacks .tar files in a dataset: the prepared avatar usually
    # arrives as the folder avatar_<id>/<id>.
    unpacked = os.path.join(kit, f"avatar_{AVATAR_ID}", AVATAR_ID)
    if os.path.isdir(unpacked):
        import shutil

        say(f"step 3/5 reusing the prepared avatar '{AVATAR_ID}'")
        if os.path.islink(avatar_dir):
            os.unlink(avatar_dir)
        elif os.path.isdir(avatar_dir):
            shutil.rmtree(avatar_dir)
        os.makedirs(os.path.dirname(avatar_dir), exist_ok=True)
        # Linked, not copied: the worker only reads it, and copying 7,000
        # files out of the dataset took 13 minutes (measured).
        os.symlink(unpacked, avatar_dir)
    elif os.path.exists(prepared):
        say(f"step 3/5 reusing the prepared avatar {os.path.basename(prepared)}")
        os.makedirs(os.path.dirname(avatar_dir), exist_ok=True)
        with tarfile.open(prepared) as tar:
            tar.extractall(os.path.dirname(avatar_dir))
    else:
        videos = [p for p in glob.glob(os.path.join(kit, "avatar.*")) if not p.endswith(".tar")]
        if os.environ.get("JBW_SAMPLE_VIDEO") == "1":
            # Pipeline test: MuseTalk's own sample video, not the person's face.
            videos = sorted(glob.glob(f"{MUSETALK}/data/video/*.mp4"))
        if not videos:
            raise SystemExit("JBW error: no avatar video (avatar.mp4) and no prepared avatar in the kit")
        say(f"step 3/5 preparing avatar '{AVATAR_ID}' from {os.path.basename(videos[0])}")
        run(
            f"{sys.executable} {code}/prepare_avatar.py --video {videos[0]} --avatar-id {AVATAR_ID}",
            cwd=MUSETALK,
        )
        # Frames as JPEG (95): the PNGs of a minute of video are ~1 GB, too
        # much to download and upload again each run. Masks stay PNG (tiny).
        import cv2

        for png in glob.glob(f"{avatar_dir}/full_imgs/*.png"):
            cv2.imwrite(png[:-4] + ".jpg", cv2.imread(png), [cv2.IMWRITE_JPEG_QUALITY, 95])
            os.remove(png)
        # Saved as this run's output, packed (one file the worker reads in
        # seconds): JBWhisper downloads it after the run, keeps it on the PC
        # and uploads it instead of the video next time.
        packed = f"/kaggle/temp/pack/{AVATAR_ID}"  # not in the output: only the .tar is
        run(f"{sys.executable} {code}/pack_avatar.py {avatar_dir} {packed}")
        with tarfile.open(f"{WORK}/avatar_{AVATAR_ID}.tar", "w") as tar:
            tar.add(packed, arcname=AVATAR_ID)
        say(f"avatar saved for next time: avatar_{AVATAR_ID}.tar")

    # 4. Worker and tunnel.
    say("step 4/5 starting the worker")
    worker = subprocess.Popen(
        [
            sys.executable, f"{code}/server.py", "--engine", "musetalk", "--avatar-id", AVATAR_ID,
            "--musetalk-dir", MUSETALK, "--host", "0.0.0.0", "--port", "8765",
            "--idle-minutes", IDLE_MINUTES, "--max-minutes", MAX_MINUTES,
            # JBWhisper stops the run when it closes (see server.py).
            "--stop-token", os.environ.get("JBW_STOP_TOKEN", ""),
            # 20 fps (the minimum asked for) and 12-frame windows: a T4 needs
            # ~64 ms a frame in batches of 12 but ~78 ms in batches of 8, so two
            # GPUs run ~1.5x real time at 20 fps with 12 (measured 2026-11-20).
            "--fps", os.environ.get("JBW_FPS", "20"), "--window-frames", os.environ.get("JBW_WINDOW", "12"),
            "--vae", os.environ.get("JBW_VAE", "tiny"),
            # No own voice on Kaggle: loading the voice model on a T4 that
            # renders the face stalled the video (2026-11-24). GPT-Live speaks
            # here; the own voice runs on the own cloud GPU.
        ],
        cwd=code, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    CHILDREN.append(worker)
    for line in worker.stdout:
        print(line.rstrip(), flush=True)
        # The worker's own start-up facts reach the starter too.
        if any(key in line for key in ("decoder check", "avatar pack", "GPU processes", "ready:", "Error", "Traceback")):
            relay("JBW worker: " + line.strip()[:300])
        if "JBW_WORKER_READY" in line:
            break
        if worker.poll() is not None:
            raise SystemExit("JBW error: the worker stopped while starting")
    download(
        "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-linux-amd64",
        "/kaggle/temp/cloudflared",
    )
    os.chmod("/kaggle/temp/cloudflared", 0o755)
    tunnel = subprocess.Popen(
        ["/kaggle/temp/cloudflared", "tunnel", "--url", "http://localhost:8765", "--no-autoupdate"],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
    )
    CHILDREN.append(tunnel)
    for line in tunnel.stdout:
        found = re.search(r"https://[a-z0-9-]+\.trycloudflare\.com", line)
        if found:
            say(f"step 5/5 running after {time.time() - started:.0f} s")
            address = "JBW_WORKER_URL=" + found.group(0).replace("https://", "wss://")
            print(address, flush=True)
            relay(address)
            break

    # 5. Run until the worker stops itself (idle or max time).
    for line in worker.stdout:
        print(line.rstrip(), flush=True)
    worker.wait()
    tunnel.terminate()
    say(f"stopped after {(time.time() - started) / 60:.0f} minutes")
    print("JBW_WORKER_STOPPED", flush=True)
    relay("JBW_WORKER_STOPPED")


if __name__ == "__main__":
    main()
