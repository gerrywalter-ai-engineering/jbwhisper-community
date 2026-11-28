# `@mirror/protocol`

What the desktop overlays and the Android mirror both show, and the wire format between them.

## Why this exists

The ticker and the answer overlay are driven entirely by backend events. The Android app renders the same events. If it had its own copy of "what a partial does to the line" or "when a block is marked superseded", the two would agree on the day it was written and drift on the first change afterwards — and the drift would surface as a phone showing a spliced answer while somebody read it aloud in an interview.

So the logic lives here once, and both surfaces import it.

## Layout

| Module | What it owns |
|---|---|
| `domain.ts` | The vocabulary: `AudioSource`, `SessionState`, `AnswerVariant`, the event payload shapes, and the small predicates over them (`isSuperseded`, `clearsTheLine`, `isStaleAnswerVersion`) |
| `ticker.ts` | The ticker's state as a fold over transcription events, plus `summarise` |
| `answers.ts` | The answer stack as a fold over answer events, plus the presentation arithmetic (`splitFences`, `railTone`, `scrollTargetFor`) |
| `wire.ts` | The v1 frame envelope and payloads, and `parseFrame` |
| `mirror.ts` | The whole mirrored view as a fold over frames, with gap detection |

## The rules worth knowing

**Ticker.** A partial carries the whole line currently being spoken, not a delta — it is drawn after the settled tail and never advances it. Only a final advances the tail. A `failed`, `reconnecting` or `closed` socket clears its own source's line, because a sentence frozen mid-word looks exactly like one still being spoken.

**Answers.** Blocks are keyed by version. A grounded start never creates one; an error can. `superseded` is set only by an error whose message says so — a new answer starting never marks an older one superseded, because answers run in parallel and marking a live answer abandoned while its text was still arriving was a real bug. `done` clears `superseded`.

`answers.ts` states all eight rules in its module comment. They are the ones easy to reimplement wrongly, which is the whole argument for this package.

**Mirror.** Never render across a gap you cannot prove is contiguous. A snapshot *replaces* the view rather than merging into it, and a changed `runId` discards everything — a restarted server reuses sequence numbers from zero, and keeping the old view would splice two unrelated interviews together.

## Consumers

- **Desktop** — `tsconfig.json` and `vite.config.ts` alias `@mirror/protocol` to `src/index.ts`. `src/lib/types.ts` re-exports the domain types, so existing imports are unchanged.
- **Mobile** — Metro `watchFolders` plus `extraNodeModules`, so Expo compiles these sources directly.
- **Rust** — `src-tauri/src/bridge/protocol.rs` is the authority for the wire shapes. `fixtures/` holds one serialised sample of every frame type, emitted by a Rust test and parsed by a TypeScript one, so the two cannot drift silently.

## Tests

`npx vitest run packages` from the repo root. No build step: these are plain TypeScript sources compiled by whatever imports them.
