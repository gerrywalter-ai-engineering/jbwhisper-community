# Live avatar worker (experimental)

The self-hosted renderer behind JBWhisper's **Worker** avatar provider. JBWhisper's avatar window
streams Agent 02's voice here (PCM16, 16 kHz) and shows the lip-synced JPEG frames it sends back.
Protocol and architecture: [`docs/live-avatar.md`](../../docs/live-avatar.md).

Everything here is free to run: the mock runs on any CPU, MuseTalk runs on a free Colab or Kaggle GPU.

## 1. Mock, on this PC (no GPU)

```powershell
cd tools/live-avatar-worker
python -m pip install -r requirements.txt
python server.py --engine mock          # ws://127.0.0.1:8765
python selftest.py                      # in a second terminal: fps, latency, PASS/FAIL
```

In JBWhisper: Practice → **Agent 02 answers with live avatar** → avatar window → Settings →
**Worker**, URL `ws://127.0.0.1:8765` → Save and reconnect. GPT-Live's voice is held until the
answer's first frame is on screen, then plays in sync.

Measured on the dev PC (2026-11-20, `selftest.py --answers 5`): voice waits median 4 ms, max 18 ms for
the first video frame; every answer 100 % of its frames at 25 fps.

## 2. MuseTalk on a free GPU (Colab / Kaggle)

Open [`notebook.ipynb`](notebook.ipynb) in Colab (Runtime → T4 GPU) or Kaggle (Accelerator → GPU T4,
internet on) and run the cells in order. It:

1. clones [MuseTalk](https://github.com/TMElyralab/MuseTalk) (MIT) and downloads its v1.5 weights,
2. prepares your avatar once from your video (`avatar.mp4`, 2–5 min, 1080p, 30 fps, face to camera),
3. starts this worker with `--engine musetalk`,
4. opens a free [cloudflared](https://github.com/cloudflare/cloudflared) quick tunnel and prints a
   `wss://….trycloudflare.com` URL — paste it into the avatar window as the worker URL.

Free GPU time is not guaranteed: sessions end, quotas apply (Kaggle ~30 GPU h/week, Colab varies).
Nothing is kept between sessions unless you save `results/v15/avatars/<id>` to Drive / a dataset.

### Prepare your avatar (by hand)

From the MuseTalk checkout, with `configs/inference/realtime.yaml` pointing at your video:

```yaml
me:
  preparation: True
  bbox_shift: 0
  video_path: /content/avatar.mp4
  audio_clips:
    audio_0: data/audio/yongen.wav
```

```bash
python -m scripts.realtime_inference --version v15 \
  --unet_model_path models/musetalkV15/unet.pth --unet_config models/musetalkV15/musetalk.json \
  --inference_config configs/inference/realtime.yaml
```

That writes `results/v15/avatars/me/` (latents, coordinates, masks, frames). Then:

```bash
python server.py --engine musetalk --avatar-id me --musetalk-dir /content/MuseTalk --host 0.0.0.0
```

## Status

| Engine | State |
|---|---|
| `mock` | Runs; self-test passes locally |
| `musetalk` | Written against MuseTalk main's real-time API (2026-11-20); first GPU run is the test |

## Licences

MuseTalk code is MIT; its weights pull in Whisper (MIT), sd-vae (CreativeML OpenRAIL-M), DWPose and
face-parsing models — check each before any commercial use. Your own face and voice data stay on the
notebook you run; nothing is uploaded by this worker.
