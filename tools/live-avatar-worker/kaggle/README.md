# MuseTalk with your own face on a free Kaggle GPU

JBWhisper → **Live Avatar** tab → Provider **MuseTalk** → **Kaggle**. The voice stays GPT-Live's;
MuseTalk only makes your face speak in sync.

## Once

1. **Kaggle account** – kaggle.com, sign up, then **Settings → Phone verification** (Kaggle only gives GPU
   and internet to verified accounts).
2. **API token** – Kaggle → Settings → **API → Create New Token** downloads `kaggle.json`. Put it in
   `C:\Users\<you>\.kaggle\kaggle.json`.
3. **Tools** (already set up on the dev PC): `E:\jbw-avatar-tools\venv` with the Kaggle CLI.
4. **Your video** – 30 s to 5 min, face to the camera, good even light, no filters, mouth closed or
   relaxed most of the time, some natural blinking and small head movement. 720p or 1080p.

## Each time

```powershell
cd E:\SecondBrain-video-avatar\tools\live-avatar-worker\kaggle
E:\jbw-avatar-tools\venv\Scripts\python.exe start.py --video C:\path\me.mp4   # first run: prepares your avatar
E:\jbw-avatar-tools\venv\Scripts\python.exe start.py                          # later runs: reuses it
```

`start.py` uploads the kit as your **private** dataset `<you>/jbw-live-avatar-kit`, starts your **private**
notebook `<you>/jbw-live-avatar` on a T4, follows its log and, when it prints `READY`, JBWhisper's Live
Avatar tab already shows the worker address. Start Practice ("Agent 02 answers with live avatar") or
Training (Agent 02 as live avatar).

The worker stops by itself after 15 minutes without an avatar window, and after 120 minutes at the
latest (`--idle-minutes`, `--max-minutes`), so free GPU hours are not burnt. The prepared avatar is
downloaded to `E:\jbw-avatar-tools\cache` after the run, so the next run starts in minutes.

## What runs on Kaggle (`kernel.py`)

MuseTalk 1.5 from GitHub, its weights from Hugging Face (MuseTalk 1.5, sd-vae-ft-mse, whisper-tiny)
plus the face-parsing model, your avatar prepared by `prepare_avatar.py` (MuseTalk's own preparation,
with `face-alignment` instead of mmpose/mmcv, which do not install on Kaggle's PyTorch), the worker
(`server.py --engine musetalk`) and a free cloudflared quick tunnel.

First run: roughly 10–20 minutes (installs, weights, preparing the avatar). Later runs: a few minutes.

## Status

Written against MuseTalk main (checked 2026-11-20). The worker, sync and preferences are tested with
the mock engine and real GPT-Live audio; the MuseTalk engine itself is tested on the first Kaggle run.
