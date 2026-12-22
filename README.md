# JBWhisper Community Edition

**Open-source interview practice for Windows.** Play interview questions on your
system audio (a mock-interview video, a friend on a call, a question list read
aloud). JBWhisper hears each question and either helps you answer it on your
microphone or lets **Agent 02** answer it out loud. All AI calls go straight to
OpenAI or OpenRouter on **your own API key**: no account, no subscription.

> Want Training, Live interviews and Phone Connection? Those come with
> **JBWhisper Pro**, included in the **Essentials plan on JobBlynt**:
> **https://jobblynt.com/jobblynt/jbwhisper/**

---

## What the Community Edition includes

| Feature | Community | Pro (Essentials on JobBlynt) |
| --- | :---: | :---: |
| Interview Practice: you answer on the microphone, the answer is written on screen | ✅ | ✅ |
| Interview Practice: Agent 02 answers out loud (GPT-Live 1.2) | ✅ your OpenAI key | ✅ |
| Practice video: show Agent 02 your camera, a window, your screen or the whiteboard | ✅ your OpenAI key | ✅ |
| Agent 02 with live avatar: **your own face**, trained from a 1-minute video | ✅ on **your own free Kaggle GPU** | ✅ incl. own cloud GPU |
| Your own OpenAI / OpenRouter key | ✅ required | optional (AI included) |
| Answer voice | Neutral | ✅ all voices (My Voice, Executive, Technical) |
| Second Brain (your Obsidian vault grounds the answers) | Greyed out | ✅ |
| Local runtimes (Ollama, LM Studio, Lizard) | Greyed out | ✅ |
| Avatar extras: lip-sync enhancement, system camera, own voice | Greyed out | ✅ |
| Training, drills, calibration, the GPT-Live interviewer | Greyed out | ✅ |
| Restricted Live and Verified AI Live interviews | Greyed out | ✅ |
| Phone Connection (mirror to your phone) | Greyed out | ✅ |
| Own cloud GPU for the avatar | Not included | ✅ |

The greyed-out items stay visible in the app with a **Get JBWhisper Pro** button.
Going Pro: open **https://jobblynt.com/jobblynt/jbwhisper/**, switch to the paid
**Essentials** plan, and download JBWhisper Pro from your JobBlynt account.

## Install

1. Download `JBWhisper-Community_<version>_x64-setup.exe` from
   [Releases](https://github.com/gerrywalter-ai-engineering/jbwhisper-community/releases)
   and check it against `SHA256SUMS.txt`.
2. Run it. The installer is not code-signed yet, so Windows SmartScreen may warn:
   choose **More info → Run anyway**.
3. Start **JBWhisper Community**.

Windows 10/11 x64 only. WebView2 is installed by the setup if missing.

## First start

1. **Your setup → Keys:** paste an **OpenAI** key and/or an **OpenRouter** key.
   Keys go straight to Windows Credential Manager. They are never written to a
   file and never sent anywhere except the provider.
   - Agent 02's spoken answers (GPT-Live) and the live transcription need an
     **OpenAI** key: OpenRouter has no realtime voice.
   - An OpenRouter key covers the written answers.
2. **Devices:** choose the microphone (you) and the system-audio output the
   questions play on.
3. **Live → Start:** pick **Interview Practice** and who answers:
   - **Microphone, you answer:** JBWhisper writes a suggested answer on screen
     while you answer out loud.
   - **Agent 02 answers:** Agent 02 answers each question out loud.
   - **Agent 02 answers with live avatar:** unlocked once your avatar
     is set up (below).

### GPT-Live 1.2 and video (with your own OpenAI key)

Agent 02 runs on OpenAI's `gpt-live-1.2`. Sessions use WebRTC: the app window
carries audio and video, while the Rust core creates the session at
`https://api.openai.com/v1/live/sessions` and controls it over the sideband
`wss://api.openai.com/v1/live/sessions/{id}/attach`, both with **your own
OpenAI key** from Windows Credential Manager. The key never reaches the app
window. If WebRTC fails, the session falls back to the WebSocket by itself
(audio only).

**Show and ask in Practice:** while Practice runs with Agent 02 answering, the
**Let GPT-Live see** card on the Live tab shares your camera, a window, your
screen or JBWhisper's whiteboard, so you can ask about a document, code or a
slide. The ticker shows "GPT-Live sees: …" whenever frames are sent, and one
click stops it. Without an OpenAI key the card says *Add your own OpenAI key to
use video*.

- Cost: OpenAI bills your key directly, video $0.07/min, audio $0.05/min
  ([OpenAI pricing](https://developers.openai.com/api/docs/pricing)).
- Video exists only in Practice. Training and the Live interview modes are Pro.
- Nothing is stored at OpenAI by JBWhisper: sessions are created without `store`.
- GPT-Live may miss quick movements or misread small text; it is told to say so
  instead of guessing.

Details: [`docs/GPT_LIVE.md`](docs/GPT_LIVE.md).

### Your live avatar on your own Kaggle GPU (optional)

On the first start the avatar window opens with a step-by-step guide. **Nothing
has to be installed on your PC** — no Python, no Kaggle tools, no MuseTalk:

1. Create a free Kaggle account and verify your phone (Kaggle gives free GPUs,
   about 30 hours a week, to verified accounts).
2. Paste your Kaggle API token (kaggle.com → Settings → API → Generate New Token).
   It is kept in Windows Credential Manager.
3. Record a 1-minute video of yourself (face the camera, even light, mouth relaxed)
   and choose it.
4. JBWhisper uploads it to your **private** Kaggle dataset; a private notebook
   installs MuseTalk and its models on a free GPU and trains your avatar
   (about 25–30 minutes the first time, plus any wait for a free GPU at Kaggle).
5. Done. The prepared avatar is saved on your PC
   (`%APPDATA%\JBWhisper\Community\data\avatar\kaggle`) and uploaded instead of the
   video from then on, so later starts take only a few minutes.

To save your free GPU hours, JBWhisper ends the Kaggle run when it closes and
after 15 minutes without an interview; one click starts it again.

## Build from source

Requirements: Windows 10/11 x64, Node.js 22, Rust (stable, 1.82+), and the
[Tauri prerequisites](https://tauri.app/start/prerequisites/) (MSVC build tools, WebView2).

```powershell
git clone https://github.com/gerrywalter-ai-engineering/jbwhisper-community.git
cd jbwhisper-community
npm ci
npm run tauri dev          # run in development
npx tauri build            # installer in src-tauri\target\release\bundle\
```

A release build uses LTO and takes a while; `cargo build -j 2` keeps the machine usable.

## How it works

```
 system audio (questions) ─┐
                           ├─► WASAPI capture ─► VAD ─► realtime transcription (OpenAI)
 microphone (you) ─────────┘                                     │
                                                                 ▼
                         conversation intelligence: "is this a complete question?"
                                                                 │
                     Second Brain retrieval (local FTS5 + vectors over your vault)
                                                                 │
                 ┌───────────────────────────────────────────────┴──────────────┐
                 ▼                                                              ▼
     written answer on the overlay (you answer)          Agent 02 speaks it (GPT-Live)
                                                         └─► optional live avatar (MuseTalk on Kaggle)
```

- `src-tauri/` — Rust backend (Tauri 2): audio, transcription, retrieval, answers, avatar.
- `src-tauri/src/edition.rs` — what the Community Edition allows; every lock is enforced here, not only in the UI.
- `src/` — React renderer.
- `tools/live-avatar-worker/` — the MuseTalk worker and the Kaggle starter.
- `docs/` — engineering notes.

## Privacy

- No account, no telemetry. Settings, transcripts and the vault index stay in
  `%APPDATA%\JBWhisper\Community`.
- Audio and text you choose to process go to the AI provider whose key you saved
  (OpenAI / OpenRouter) and, for the avatar, to your own Kaggle notebook.

## Use it fairly

JBWhisper Community is for **practice**. Using AI assistance in a real interview
without the interviewer's permission may break the rules of the process you are
in. The Live interview modes (Pro) exist to make that permission explicit.

## Contributing

Issues and pull requests are welcome. Please keep Pro features out of this
repository: the Community/Pro split is decided in `src-tauri/src/edition.rs`.

## License

Apache License 2.0, see [LICENSE](LICENSE) and [NOTICE](NOTICE).
JBWhisper and JobBlynt are trademarks of Qendryx AI Solutions.
