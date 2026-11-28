# Engineering notes

Conventions that are easy to get wrong and expensive to fix later.

## The two invariants

Everything below is downstream of these.

**Local-first.** Anything persistent — configuration, database, vector index,
vault, transcripts, recordings, screenshots — lives under one data directory on
the user's machine. Outbound traffic is limited to: streamed audio for the
selected STT provider, the current question, explicitly selected recent context,
explicitly selected evidence chunks, and a compressed screenshot when vision is
requested. Nothing else leaves. There is no server component.

**Real inference only.** No production code path may produce semantic output
without a model. That rules out canned questions, keyword classifiers used as
the final authority, static technology→answer maps, and "sample" responses
returned when a provider fails. A provider failure falls back to another *real*
model, and then to a visible error.

The practical test when reviewing a change: *if every provider were unreachable,
would this code still print something that looks like understanding?* If yes,
it is a bug.

## Where things live

```
src/                    React renderer. Draws and asks. Holds no secrets.
src-tauri/src/          Rust core. Everything else.
  config.rs             The whole configuration tree, and the only place a
                        model identifier appears.
  secrets.rs            Provider credentials. Never crosses IPC.
  paths.rs              The single data directory.
  logging.rs            Non-blocking tracing setup.
  state.rs              Shared state behind an async RwLock.
  ipc.rs                The complete command surface.
tools/                  Build-time generators (icons).
docs/                   These notes.
.agent/AiInterviewer_plan/  Plan, spec, phase list. The source of truth.
```

## Configuration

`config.toml` under the data directory. It is read at startup and rewritten
whenever the UI changes a setting.

- **No model name outside `config.rs`.** Capabilities ask the router for a
  `ModelRole` and take whatever comes back. A `grep` for a model identifier
  should only ever hit `config.rs::defaults`.
- **A malformed file is a startup error**, not a silent reset. Losing someone's
  model routing to a stray character is worse than refusing to start.
- **Enums serialise as plain strings** (`string_enum!`), because model roles are
  TOML table keys and TOML keys must be strings.
- **`validate()` runs before anything is persisted or published.** A rejected
  configuration leaves the running one untouched.

## Credentials

Read from `.env` in development, from Windows credential storage in production.

- No IPC command returns a key or anything derived from one. `credential_status`
  reports presence, the variable to set, and the base URL.
- `SecretStore`'s `Debug` implementation prints `<set>`/`<unset>`.
- `SecretStore::redact` runs over anything heading for a log or the outbound
  inspector.
- The renderer's ESLint config bans reaching for `process`.

## Overlay windows

The ticker and answer windows are created on demand, not at startup, so an
unused overlay costs nothing. Three details make them behave like an overlay
rather than an ordinary window:

- `transparent` + `decorations(false)`, so only the drawn glass is visible.
  The cost is that Windows no longer supplies a resize border, which is why the
  renderer draws its own grips and hands the drag back with
  `startResizeDragging`.
- `set_ignore_cursor_events` when locked. A locked overlay is click-through:
  the application underneath keeps the mouse. Nothing in the overlay is
  interactive in that state, which is why the hover controls hide themselves.
- **Native acrylic** for the blur. `backdrop-filter` inside a transparent
  window has nothing behind it to sample, so the glass has to come from the
  compositor. It is unavailable on some Windows builds and in some remote
  sessions; the overlay falls back to a flat translucent panel and logs at
  debug rather than failing.

Opacity is the exception — it is drawn by the renderer, because the compositor's
layered-window alpha would fight the acrylic.

Geometry is remembered **per display**, keyed by monitor name, so moving the
ticker to a second monitor and back restores where it used to sit on each.
Writes are debounced 400 ms and superseded events are dropped, so a drag
produces one config write rather than a hundred.

All three windows share one bundle and are told apart by the `?window=` query
parameter, which is also stamped onto `<html data-window>` so CSS can strip the
page background for the transparent ones.

## Audio

```
WASAPI device ─► capture callback ─► lock-free ring ─► drain task
                                                          │
                                      downmix ─► resample ─┤
                                                          ▼
                                         fixed frames ─► VAD ─► broadcast
```

- **The capture callback never blocks.** It converts samples and pushes them
  into an SPSC ring, and that is all. When the ring is full it drops the excess
  and counts it — a bounded, measurable failure that shows up in diagnostics,
  rather than a stall that makes the driver drop audio.
- **`cpal::Stream` is not `Send` on Windows.** WASAPI streams belong to the
  thread that created them, so each source owns a thread that builds the stream,
  starts it, and parks until told to stop.
- **System audio comes from an *output* device.** The interviewer's voice is
  being played by Teams or Meet, not recorded by a microphone. cpal's WASAPI
  backend sets `AUDCLNT_STREAMFLAGS_LOOPBACK` automatically when an input stream
  is opened on a render endpoint.
- **Resampling is rational, not adaptive.** 48 kHz → 16 kHz is 3:1 and 44.1 kHz
  → 16 kHz is 441:160, both exact. Integer phase arithmetic means no drift over
  a ninety-minute session. The windowed-sinc low-pass sits at the lower Nyquist,
  which is what stops a 15 kHz sibilant folding back into the middle of the
  speech band.
- **Timestamps are counted in samples**, not read off the wall clock, so they
  are sample-accurate, monotonic, immune to a late drain, and comparable across
  sources — each source records its offset from the same engine start.
- **VAD is signal processing and nothing more.** It may say somebody is
  speaking. It may not be asked whether that was a question, or whether the
  question has finished; those are semantic and they belong to a model.
- **One supervisor loop covers starting, stopping, device changes and
  recovery.** It reconciles what is running against what the configuration asks
  for every two seconds, which is also how hot-plug is noticed: cpal exposes no
  device-change notification, and polling is cheap enough for someone plugging
  in a headset.

### The `windows-core` pin

`cpal` requires `windows` and `windows-core` as two separate ranges that both
span `>=0.61, <=0.62` — a semver-incompatible boundary. Cargo is free to satisfy
them independently, and does: it unifies `windows` on 0.61 with Tauri, then picks
0.62 for `windows-core`. cpal's COM `#[implement]` macros then generate code
against 0.62's traits for interfaces that came from 0.61, and cpal fails to
compile inside its own backend. `src-tauri/Cargo.toml` names `windows-core` as a
direct dependency purely to force both onto the same generation.

## Transcription

One persistent WebSocket per source, held open for the whole session. Uploading
a temporary WAV per utterance would add seconds to a loop that has a few hundred
milliseconds, so the provider contract is a socket rather than a request.

- **Providers declare their sample rate**; the manager resamples to it. The
  OpenAI realtime API defines `pcm16` as 24 kHz, while the capture pipeline runs
  at 16 kHz — reusing the phase 2 resampler keeps that a detail of the provider
  rather than a constraint on capture.
- **The source travels with every event.** The interviewer and the candidate are
  separate transcripts, and merging them would make phase 4's job impossible.
  Which source is which is `audio.questions_from`; see *One source asks* below.
- **Deltas accumulate, completions replace.** The provider revises its own text,
  so a committed segment uses the completion rather than the concatenated
  deltas.
- **A dead socket clears its line.** Half-recognised words frozen mid-sentence
  look exactly like words still being spoken, so `failed`, `reconnecting` and
  `closed` all discard the live line rather than leaving it on screen.
- **Local VAD closes the turn.** The live transcription model does its own
  endpointing and rejects a `turn_detection` configuration outright, so the
  manager watches the falling edge of the VAD's speech state and sends
  `input_audio_buffer.commit`. This is the job phase 2's VAD exists for: it says
  *somebody stopped talking*, never *what they meant*.
- **OpenRouter is rejected for this role**, not silently downgraded. It proxies
  chat completions and has no realtime audio endpoint, so pointing `realtime_stt`
  at it is a configuration error worth reporting.
- **Reconnect tries the fallback model first**, then backs off exponentially to
  a ceiling. When every configured model fails the session reports `Failed` and
  the ticker says so — there is no offline path and no sample transcript.

The two latency numbers worth watching are *speech onset to first partial* (the
one a user feels; target roughly 200–500 ms when the network allows) and *last
partial to completion*. Both are in the transcription panel.

### The TLS provider

`tokio-tungstenite` enables `rustls` without selecting a crypto backend, and
`rustls` 0.23 refuses to guess: it *panics on first use* rather than failing
gracefully. Left alone, every outbound TLS connection would abort the thread
that opened it. `src-tauri/Cargo.toml` names `ring` and
`stt::install_crypto_provider` installs it during startup, before anything can
open a socket.

This is worth remembering as the clearest argument for the real-inference rule:
every unit test passed, clippy was clean, and the application would have failed
on its first connection for every user. Only a test that opened a real socket
found it.

### The GA session shape

The same real-inference test then found a second thing no mock could have: the
Realtime **beta** protocol has been retired. Sending `OpenAI-Beta:
realtime=v1` with a flat `transcription_session.update` earns a socket close
with `beta_api_shape_disabled`.

The GA shape nests the configuration and names the session type:

```json
{
  "type": "session.update",
  "session": {
    "type": "transcription",
    "audio": {
      "input": {
        "format": { "type": "audio/pcm", "rate": 24000 },
        "transcription": { "model": "gpt-live-transcribe" },
        "turn_detection": { "type": "server_vad", "silence_duration_ms": 500 }
      }
    }
  }
}
```

The connection is `wss://<base>/realtime?model=<model>` — no `intent` parameter
and no beta header, but the model is **required on the URL** as well as in the
session configuration; without it the handshake is refused with
`invalid_request_error.missing_model`. Audio append and the transcript
delta/completed event names are unchanged.

### The session kind is chosen at connect time

The endpoint serves two different kinds of session and the query string picks
which. Getting this wrong produces errors that each sound like a different
problem, so the sequence is worth recording:

| URL | Session update | Result |
| --- | --- | --- |
| `?intent=transcription` + beta header | `transcription_session.update` | `beta_api_shape_disabled` |
| no query | `session.update` (transcription) | `missing_model` |
| `?model=gpt-live-transcribe` | `session.update` (transcription) | `invalid_model` — that is a transcription model, not a session model |
| `?model=gpt-realtime-2.1` | `session.update` (transcription) | "passing a transcription session update to a realtime session is not allowed" |
| **`?intent=transcription`, no beta header** | **`session.update` (transcription)** | **works** |

So: `intent=transcription` asks for a transcription session, and the model to
transcribe with travels in `audio.input.transcription.model` rather than on the
URL. A `model` parameter would instead open a *conversational* session, which
then refuses the transcription configuration.

`openai.rs` pins the URL and the session nesting in unit tests, so a regression
to any of the four failing rows above fails locally rather than at an interview.

## Conversation intelligence

The first place a model decides what something *means*. Everything before it
moves signal around; this asks whether that was a question yet, and what
answering it would take.

- **No heuristic is the authority.** There is no keyword list, no question-mark
  rule, no topic dictionary. The model's reply is validated against a JSON
  schema and rejected if it does not fit — never patched up with defaults,
  because an invented `needs_rag: false` is indistinguishable from a real one by
  the time the retrieval planner reads it.
- **Debounce, cancel, version.** Deltas arrive many times a second, so a change
  waits out a short quiet period first; a newer transcript aborts the in-flight
  request rather than waiting for it; and every reading is numbered so a late
  reply carrying an old version is dropped instead of overwriting a newer one.
- **"No reading yet" is not "no question".** The engine returns `Option`, and
  the UI words the two cases differently. Collapsing them would let a silent
  failure look like a considered judgement.
- **Strict schemas need nullable, not absent.** Structured-output strict mode
  requires every property in `required` and `additionalProperties: false`, so an
  optional field is typed `["string", "null"]`.

`state_request` is public so the acceptance suite sends exactly the prompt,
schema and sampling settings that ship. A test against a paraphrased prompt
would prove nothing about the real one.

### One source asks; the rest are context

Exactly one capture source is read as the interviewer, and only that source
schedules an evaluation. Everything else is kept in the transcript and shown to
the model as context, but it cannot produce an answer. In an ordinary interview
that source is system audio — whatever the machine is playing is the person on
the call — and the exclusion is the point: the microphone carries the
candidate's answers, and generating an answer to those would be answering
themselves.

`audio.questions_from` chooses it, and pointing it at the microphone means you
ask and it answers you.

**`InterviewMode::Practice` selects that on its own.** Practice is a mock
interview or private preparation — nobody is being assessed — and somebody
preparing alone has no interviewer on the machine's output to hear, so system
audio would capture silence and answer nothing. That was a real report: the
compliance layer already had a mode called Practice, and the first person to
choose it was told they were practising while the engine listened to an empty
output device. Two things named practice, one of them doing nothing.

`questions_for` is the rule, and it overrides only the *default*. A mock
interview with a real person on the call is Practice too, so a deliberately
chosen source is kept, and the override never picks a source that is switched
off — that would trade one silent failure for another.

Three things follow from "exactly one", and each was a bug before it was a
rule.

- **One source governs one evaluation**, read once per iteration of the watcher
  rather than once per run. The revision counters are per source, so a source
  that changed mid-evaluation would compare two different sequences. Caching it
  for the whole run was worse: `publish` checks staleness against the live
  value, so after a mid-session change the watcher kept scheduling against the
  old source and every reading it produced was dropped as stale. The session did
  not fail, it just stopped answering. A change now cancels what is in flight
  and resets the counter, because the new source's numbering has nothing to do
  with the old one's.
- **`speaker_label` lives in `audio::frame` and nowhere else.** The mapping had
  three copies — the conversation engine, the context package, the answer
  orchestrator — and each would have had to learn about practice mode
  separately. The one that was missed would have shown the model a transcript
  in which nobody asked anything.
- **The choice is in the UI beside the sources**, because its failure mode is
  silent. A question spoken into the microphone is captured, transcribed, and
  shown on the ticker with every stage lamp green; the only evidence that it
  will never be answered is a comparison in the watcher. Nothing about that is
  discoverable from the outside, so the setting has to be.

### Personal context implies retrieval

The acceptance suite caught a prompt defect on its first run: asked "tell me
about a time you tracked down a performance problem", the model set
`needs_personal_context: true` but `needs_rag: false`. Reasonable in the
abstract — people remember their own stories — and wrong here. In this
application the candidate's history exists only in their vault, so that
combination hands the answer engine a personal question with no evidence and
invites it to invent one, which §14 of the spec forbids outright.

The prompt now says where that history lives, and the suite pins the behaviour.
Worth remembering as a pattern: the model cannot infer a constraint that exists
only in our architecture, so anything of that kind belongs in the prompt rather
than in a post-hoc correction of the model's answer.

## The vault index

```
vault folder ─► bounded walk ─► parse ─► chunk ─► hash
                                                   │
                          SQLite: files, chunks, FTS5
                                                   │
                                 changed chunks ─► embed ─► vectors
```

- **It reads your vault and nothing else.** `vault/sandbox.rs` checks every
  path against the vault root *on its canonical form*, so `..` segments,
  absolute paths, Windows drive-relative paths (`C:notes.md`) and symlinks
  pointing outside are all refused rather than followed. The walker also sets
  `follow_links(false)` and re-checks containment per file. Comparing the
  strings a caller supplied would catch the first of those and none of the rest.
- **Work is proportional to what changed.** Size and modification time rule out
  most files without a read; a content hash rules out the rest. Editing one note
  in a large vault costs one note's work, and only chunks whose text changed are
  re-embedded.
- **A chunk carries its heading trail.** "Deployment" under *Projects → Alpha →
  Incidents* means something different from "Deployment" under *Projects → Beta
  → Setup*. The trail is indexed too, so a query naming a project finds its
  sections even when the prose never repeats the name.
- **A fenced code block is never split**, even when it is larger than a chunk.
  Half a function reads as complete and is silently wrong. The unit test for
  this caught the implementation getting it wrong on the first run.
- **FTS queries are escaped.** A model writing `retry AND backoff`, `NEAR(...)`
  or a stray quote must not turn into a syntax error mid-interview, so every
  term is quoted and joined with `OR`; BM25 ranks the rest.
- **Scores are always higher-is-better.** SQLite's BM25 is negative-is-better,
  so it is flipped at the boundary rather than everywhere downstream.

### Embeddings leave the machine

This is the one exception to local-first, chosen deliberately. See
`vault/embed.rs`, which documents it at the top of the file, and the note in
`README.md`. Only changed chunks are sent, keyword search works with embedding
off, and `Embedder` is a one-method trait so a local model can replace it
without any caller changing.

## The tool server

The model never touches the filesystem. It asks for a search or a named note,
and `tools/` decides whether that is allowed, resolves it inside the vault
boundary, runs it under a timeout, and hands back text.

- **The published set is the whole surface.** No "run this query", no "read this
  file", no escape hatch. Every schema sets `additionalProperties: false` —
  there is a test asserting it for all of them, because an open schema is how a
  path argument reaches somewhere it is not sandboxed.
- **Arguments are validated locally.** The provider's schema enforcement is a
  convenience, not a guarantee; a call arrives as untrusted JSON either way.
- **Paths go through `VaultRoot::resolve`, never joined by hand.** `get_note`
  takes a path *from a model*, which is precisely the untrusted input the
  sandbox exists for.
- **Limits are clamped, not rejected.** A model asking for a thousand results
  misjudged rather than misbehaved, and failing the call costs an interview turn
  for nothing.
- **A refusal is a result, not an error.** "That note does not exist" is
  something the model can act on. Aborting the turn is not. `execute` never
  returns `Err`.
- **Tools run on a blocking thread under a timeout**, so file and SQLite reads
  stay off the async runtime and one slow tool cannot eat the answer's budget.

The Second Brain panel has a tool console that runs a real call through the same
path the model uses — the quickest way to see both that retrieval works and that
`get_note` with `../secrets.txt` is refused.

## Retrieval

```
question ─► planner (LLM) ─► queries
                │
                ▼
   FTS5 ──┐          ┌── vectors
          └─► fuse ──┘
                │
                ▼
        candidate pool ─► judge (LLM) ─► selected evidence
```

- **A model plans the search, not a rule.** There is no "questions starting with
  *tell me about* need the vault" heuristic, because that rule is wrong often
  enough to matter and its failures are invisible.
- **The queries are most of the value.** An interviewer says "that performance
  thing you mentioned"; the useful search is "inference latency regression", and
  only a model can write that. The prompt asks for searches written *for
  retrieval*, not copied from the question.
- **Both search modes run, and neither subsumes the other.** FTS5 finds the note
  containing `AUDCLNT_STREAMFLAGS_LOOPBACK`; vectors find the note about
  "capturing what the speakers play" when the query said "system audio".
- **Fusion uses rank, not score.** BM25 runs to double digits and cosine never
  exceeds 1; weighing them numerically would be arbitrary and the lexical list
  would always win. Reciprocal rank fusion rewards *agreement* between the two
  lists, and agreement is the signal. There is a test asserting equal ranks fuse
  to equal scores regardless of scale.
- **Merging several queries keeps the best score, never the sum.** Otherwise a
  model could inflate a weak chunk by asking the same thing three ways.
- **Ordering is stable**, ties broken by identifier — an unstable pool makes a
  flaky judge look like a flaky model.
- **Fused rank is never treated as relevance.** It says where to look. Whether a
  chunk matters is phase 9's judgement, made by a model.
- **Keyword-only is a correct mode.** With no embedding credential, semantic
  search is skipped, the reason is reported, and retrieval carries on.

### The judge and the loop

- **The loop exists for recovery.** A first search written from the
  interviewer's words often misses. The judge names what is missing, and that
  becomes the next search. Without it, one bad query means an ungrounded answer.
- **An invented identifier is dropped.** A judge naming a chunk it was never
  offered has hallucinated a citation; passing it on would have the answer cite
  a note that does not exist.
- **Selecting nothing is valid and the prompt says so**, otherwise a model pads
  its selection to look useful and the answer gets grounded in the wrong note.
- **Insufficient with no stated gap does not loop.** Otherwise the budget drains
  searching for nothing in particular.
- **Each pass judges the whole pool**, not just the newest results — evidence
  found earlier is still evidence.
- **Exhaustion is reported.** When the loop stops on budget rather than
  sufficiency, the answer engine is told, so it answers from what it has instead
  of filling the gap itself.
- **Every guardrail is about resources, never meaning.** Budgets cap how long
  the loop runs; they never decide whether evidence is good.

## Context fusion

The last place before the network where the local-first boundary is enforced in
practice.

- **Sources are labelled, never blended.** The model must be able to tell "the
  candidate's notes say X" from "you know X in general", because §14 forbids
  claiming personal experience nothing supports — and a model cannot honour that
  rule if it cannot see which is which.
- **An empty package says so out loud.** Silence reads as "nothing to report"
  and invites the model to fill the gap from imagination, so the absence of
  evidence is stated explicitly along with the instruction not to describe
  anything as the candidate's own work.
- **The budget truncates, it never fabricates.** Evidence that does not fit is
  dropped *whole* rather than trimmed — half a note reads as a complete claim and
  is silently wrong. The first chunk is kept even if it alone exceeds the
  budget, because sending nothing is worse.
- **Duplicates are counted once**, or one note looks like two independent
  sources.
- **Only the minimum useful context goes out**: the question, a few recent
  turns, and the chunks the judge selected. Never the whole vault, never the
  whole session.
- **Contradictions travel with the evidence**, so the answer does not average
  two incompatible claims into a confident wrong one.
- **Screen context does not ground a personal claim.** What is on screen is not
  the candidate's history, and `has_personal_evidence` reflects that.

## The answer engine

The end of the loop, and the only part a user reads aloud.

- **The grounding rule is stated in both directions.** The model may reason
  freely from what it knows — that is most of what makes an answer good — and
  may claim the *candidate's* experience only where evidence supports it. The
  prompt also says explicitly that an answer without a personal anecdote is
  fine, because without that a model reaches for a story it does not have.
- **A confident invented anecdote is the worst possible output.** It is fluent,
  plausible, and would be repeated aloud by someone who cannot check it. That is
  why `has_personal_evidence` travels to the overlay: the reader can see whether
  they are on their own memory.
- **Time to first sentence, not total time.** Answers stream, so the reader can
  begin the moment the first clause lands.
- **A newer question supersedes an older answer.** The version counter is
  claimed *before* retrieval starts, and the stream stops as soon as it notices
  it is stale — a stale answer shown as current is worse than no answer.
- **The same question is answered once.** The conversation model re-reads a
  finished question many times while nobody speaks; answering each would be
  expensive and would restart the stream under the reader's eyes.
- **Failure is visible.** When every configured model fails the overlay says so.
  No canned answer, no cached phrase, no "I'd approach this by…" filler — those
  would be read aloud too.

## The diagram that follows an answer

Some answers are about a shape — an architecture, an auth flow, a schema — and
the words are a linearisation of it. A second model call draws that shape, in
Mermaid, after the answer has already streamed. `answer/diagram.rs`.

- **It is never on the critical path, and never fails the caller.** The
  orchestrator spawns it and does not wait, immediately before it spawns the
  grounded review. Every path returns `None`: a missing diagram is an answer
  without a picture, which is what every answer used to be.
- **The model decides whether there is one, and usually there is not.** The
  catalogue of twenty-six kinds is offered as a menu with an explicit way to
  decline. An opinion, a definition, a story about a colleague: no diagram.
  Boxes drawn for one of those would be worse than nothing.
- **The kind is chosen by subject; the grammar follows from it.** Twenty-six
  kinds map onto nine Mermaid grammars. A model asked to choose between
  "Deployment Diagram" and "Auth Flow" picks by subject, which is the decision
  worth making; asked to choose between `flowchart` and `sequenceDiagram` it
  would pick by notation.
- **The source is not trusted.** It was written by a model that has just read
  transcript and vault notes. `sanitise` refuses `click` bindings, `%%{init:}%%`
  directives — which can set `securityLevel` and undo the renderer's own
  protection — and raw HTML, and it refuses a diagram whose opening token is not
  the grammar its kind declared. The renderer runs `securityLevel: 'strict'` as
  the second lock on the same door.
- **Mermaid is loaded on first use, never at startup.** It is the largest
  dependency in the application and most sessions never draw a diagram, so the
  import is dynamic and a test asserts it stays that way.
- **A diagram that will not parse falls back to its source.** `A --> B` is
  readable. Showing it beats an error box in a window somebody is reading from.
- **The phone does not get diagrams.** The block model carries the field so both
  ends agree on the shape, but the bridge does not send it; on the mirror it is
  always absent.

## Vision

- **The resize is the feature, not an optimisation.** A 4K screenshot is several
  megabytes and a few seconds of upload — the entire latency budget spent before
  the model has seen anything. Shrinking to a ~1280px long edge with Lanczos3
  keeps a monospace glyph readable while making the upload an order of magnitude
  cheaper, and readable code is the whole point.
- **An image already small is left alone**; upscaling adds bytes and no detail.
- **The prompt forbids tidying the code.** A bug the model "fixed" while reading
  is the bug the interviewer is asking about, so it transcribes literally or
  reports low confidence.
- **An unreadable screen is rejected, not guessed at.** Below the legibility
  threshold the user is told to zoom in, because answering from a guess about
  blurred text is worse than saying it could not be read.
- **Screenshot bytes never reach a log.** `Screenshot`'s `Debug` prints the
  metadata and omits the pixels.

## Multimodal fusion, coding, and session memory

- **The screen joins the same request as the notes.** "What's wrong with this
  code?" needs both — what is visible, and how this candidate has solved that
  kind of thing before. Screen analysis is not a separate feature with its own
  answer path.
- **A vision failure is not fatal.** Capture or analysis failing leaves the
  notes and the conversation to answer most of the question; saying nothing
  about the screen beats describing one nobody looked at.
- **The coding prompt names the boundaries** — empty input, single element,
  maximum, duplicates — rather than saying "handle edge cases", which produces
  nothing. It also forbids stubbing out the part being assessed and forbids
  asking a clarifying question, since nobody in a live interview can wait for
  one.
- **Coding runs slightly above zero temperature.** At exactly zero, models get
  stuck in a groove on problems that want a different shape of solution.
- **Session memory is JSONL, flushed per line.** An interview is long and a
  crash is exactly when the log matters most; one line per event means a
  truncated tail costs one event rather than the session. A malformed line is
  skipped on read, because recovering eighty-nine minutes of ninety beats
  recovering none.
- **Screenshot events record metadata only.** The pixels never reach the log.
- **`grounded` is recorded with every answer**, because whether a claim about
  the candidate's own work had evidence behind it is the one property worth
  auditing after the fact.

## Upgrades and recovery

The full picture is in [OPERATIONS.md](OPERATIONS.md). The decisions worth
knowing here:

- **Settings migrate; the index rebuilds.** A rebuilt index costs a rescan
  because its content is derived from the vault. A reset configuration costs
  somebody their model routing and vault path, and they find out mid-interview.
  That asymmetry is why one is allowed to start over and the other never is.
- **Migrations run on the raw TOML**, before serde has applied defaults over
  whatever the old field was called — which is exactly the information a
  migration needs.
- **A file from a newer build is refused with its version named.** Guessing at
  fields we do not know would quietly discard them.
- **A session log has no closing marker**, deliberately: writing one would make
  a crash indistinguishable from a session still running. Recovery reports what
  a log holds and lets the person decide.
- **Credentials belong in the OS vault, with the environment overriding it.** An
  explicitly exported key is somebody overriding for one run; a stored one
  quietly winning would be baffling.
- **An overlay on an unplugged display is drawn on nothing**, not hidden, so it
  cannot be dragged back. The layout is watched and stranded overlays are moved;
  one nudged deliberately half off an edge is left alone.

## Latency measurement

Eight stages, recorded on the live path rather than in a harness — see
[BENCHMARKS.md](BENCHMARKS.md).

- **Percentiles are nearest-rank**, so every figure is a duration some request
  genuinely took rather than an interpolation that invents its last digit.
- **The sample count travels with every percentile.** A p95 over six samples is
  the slowest of six, and the report says `too few samples` in those words.
- **Targets are targets, not thresholds that fail a build.** A missed number is
  information about this machine, this model and this network. What does fail is
  a stage that produced no measurement, which means it never ran.
- **A stage is recorded only on success.** A superseded question or a failed
  model call is a reliability number, not a latency one; letting them land here
  would report a timeout as how long the stage takes.
- **A `Timing` records on `finish`, never on drop**, for the same reason.
- **Measure in release.** The debug profile is a different program for anything
  compute-bound. This is written down because the suite's second finding was
  1.8 seconds of "slow resize" that was entirely the absence of optimisation.

## Provider reliability

Every failure mode has a different right answer, and treating them all as "retry
twice" is how an interview spends thirty seconds on a model that was never going
to reply.

- **A malformed reply is retried on the same model.** The model can produce the
  right shape; it just didn't, and another sample is cheaper than failing over.
- **A 5xx or a dropped connection backs off briefly, then retries.** Capped at
  two seconds — beyond that the fallback is the better move. No jitter: this is
  one desktop application making one request at a time, so there is no herd to
  spread out, and a predictable delay is easier to reason about against the
  answer's budget.
- **A rate limit is waited out only if the provider says how long and the wait
  is short.** Four seconds is the ceiling. A provider asking for sixty is
  telling us to use something else.
- **A bad key or an unknown model is never retried.** It burns an attempt on a
  certainty and delays the fallback that would have worked. The provider's own
  message is kept — "model `x` does not exist" is worth far more than "404".
- **Every failure still tries the fallback.** That is the specification's rule
  and `should_try_fallback` is deliberately a constant `true`, so nobody later
  decides a 401 should abort the chain.
- **Circuit breakers are per model, not per provider.** One bad model name must
  not disable a provider that works. Two consecutive model-level failures open
  one for twenty seconds; a success closes it immediately, because the cost of
  probing a recovered model too early is one request and the cost of probing it
  too late is a whole interview on the fallback.
- **Only failures that are about the model count against its breaker.** A
  rejected request or a reply in the wrong shape would happen on any model;
  holding those against this one would take a working model off the table for a
  bug in our own prompt.
- **Breakers reset when the configuration changes**, since the model that was
  failing may not even be configured any more.
- **An open breaker means "skip this model", never "reply without asking one".**
  When every candidate has failed, the caller gets an error naming what was
  tried and why. There is no canned semantic output anywhere in this path.
- **STT reconnects with its own exponential backoff** (phase 3), and falls back
  to the role's fallback model when a socket will not come up.

The transport behaviour is tested against a real local HTTP server in
`tests/provider_reliability.rs`. A 429 with a `Retry-After`, a 500 that clears
and a 404 that never will are all things that happen on the wire; a test that
stubbed out the transport would assert only that our own enum equals itself.

## Privacy and the outbound inspector

The question the inspector exists to answer is "which of my notes just left this
machine", so it records identity — note paths, chunk ids, whether a screenshot
went — rather than byte counts that could describe anything.

- **Provenance is declared at the point the context is assembled**, not
  reconstructed by parsing the prompt afterwards. Reading a prompt back to work
  out what went into it is how an inspector ends up confidently wrong. Every
  request builder carries a `with_provenance`, and `tests/provider_boundary.rs`
  checks that each still does.
- **The provider layer cannot reach the vault.** `src/llm` and `src/stt` may not
  import `crate::vault`, `crate::session` or `crate::recording`, and may not
  open files. That is what makes the inspector complete rather than optimistic:
  everything sent was put there by a caller who knew what it was. The rule is
  enforced against the source, because structural invariants decay quietly.
  `Provenance` itself is exempt — it is plain data, and holding a record of what
  someone else read is not a route to reading it.
- **The payload is not recorded by default.** Transcripts and private notes are
  exactly what this application handles, and a diagnostics buffer quietly
  accumulating them is its own privacy problem.
  `privacy.log_outbound_payloads` turns it on, and redaction still applies.
- **Redaction is a switch only because debugging an auth failure needs it off.**
  It is on by default and applies before anything reaches the inspector or a log.
- **The streaming answer engine records its own line.** It does not go through
  `LlmClient`, and the answer is the request most worth inspecting — it is the
  one that carries the notes. Both share one `Inspector` so the diagnostics are
  one list rather than two halves of one.
- **A screenshot and a description of one are recorded differently.** One sends
  pixels, the other sends a sentence written from them, and the difference
  matters to anyone deciding whether this is acceptable.

## Recording

Everything stays on this machine. Nothing in `recording/` talks to a provider.

- **Segments are raw PCM, not WAV.** A WAV states its own length in a header at
  the front, which is precisely what a crash ruins: the samples are on disk, the
  header still says the file is empty, and no player will open it. Raw PCM has
  no header to be wrong about. The header is written exactly once, at merge
  time, when the length is already known.
- **The manifest is append-only JSONL**, for the same reason the session log is.
- **Merging reads; it never consumes.** An interrupted merge can simply be run
  again, and a merge that produced something odd can be compared against its
  inputs.
- **Recovery is the ordinary path plus one step.** Segments on disk that the
  manifest never recorded — the tail a crash leaves — are picked up by filename
  and merged anyway. Refusing real audio because a log line is missing would be
  the wrong trade. An empty segment is skipped: that is the one the crash caught
  mid-open, and there is nothing in it.
- **Raw segments are never deleted automatically.** `cleanup` refuses without an
  explicit confirmation, refuses before a merge exists, and refuses when the
  merge did not validate. They are the only copy of an interview that cannot be
  recorded twice; the WAV is the derived artefact.
- **Recording taps the audio broadcast** rather than opening its own capture, so
  a recording is exactly what the system heard and there is no second WASAPI
  client competing with the one that has a hard deadline. The consequence is
  that recordings are speech-grade mono at the pipeline rate, not a studio
  master — the right trade for reviewing what was said.
- **Screen recording writes a frame sequence, not a video.** Encoding H.264
  would mean carrying a codec this application does not otherwise need, to
  produce a file nobody watches end to end. The frames are the same JPEGs the
  vision path already produces, timestamped, which answers the question the
  recording is actually for: what was on screen when this was said.
- **Dropped audio frames are counted as failures.** A recording with a silent
  gap that reports success is the worst possible outcome.

## Errors

One type, `AppError`, serialising as `{ kind, message }`. `kind` is stable and
machine-readable so the UI branches on it rather than on message text. New
variants need a new arm in `AppError::kind` and in the TypeScript `BackendError`
union.

## Latency rules

- **A capture callback never blocks.** No network, no disk, no lock that a
  network or disk operation can hold. Audio goes into a bounded queue and a
  separate task drains it.
- **Logging is non-blocking** for the same reason.
- **Stale work is cancelled, not displayed.** When the question changes
  materially, in-flight retrieval and generation are abandoned. Superseded
  results are dropped even in trivial places — see `useAsync`.

### Speculative retrieval

Search starts while the interviewer is still speaking, so the notes are usually
already on the table when the question ends.

- **Speculation only ever pre-warms.** It never answers, never renders, never
  commits. A wrong guess costs one local search. The real loop still runs on the
  finished question — the warm pool just joins the pool the judge sees on the
  first pass, and a first pass with more evidence in front of it is more often
  sufficient. Avoiding the *second* search is where the time is won.
- **It runs the plain hybrid search, not the planned loop.** There is no
  finished question to plan for, and calling a model on half a sentence would
  spend the budget this is meant to protect.
- **Claims prevent a stampede.** The conversation model re-reads a forming
  question every few hundred milliseconds; without `Speculation::claim`, one
  hesitant sentence launches a dozen identical searches.
- **Matching is word overlap, not prefix.** The model tidies "so could you walk
  me through the—" into "Could you describe your inference runtime?", so the
  strings differ at the start while meaning the same thing. Common words are
  stripped first, or every question overlaps every other.
- **`take_for` consumes the pool whether or not it is used.** Leaving a stale
  one behind is how a previous question's notes end up in this answer.
- **The hit rate is exposed over IPC** (`speculation_stats`). If it is low the
  feature is doing work for nothing, and that should be visible rather than
  guessed at.

## Escalation and deliberation

- **Escalation routes on semantic judgements; it does not make them.** Every
  input is something a model already concluded — the complexity rating, the
  answer mode, the judge's verdict on contradictions. Local code decides only
  *how much is spent*, never what the answer says.
- **Thin evidence escalates**, but only when the plan wanted evidence. A
  question that never needed the vault is not hard for having found nothing.
- **Reasons are reported even when the flag is off**, so the diagnostics show
  what would have happened.
- **Deliberation is off by default.** It roughly triples cost and latency, so it
  needs both `multi_model_deliberation` and `Complexity::High`.
- **Drafts come from two different roles** (`deep_reasoning` and
  `interview_answer`). Asking one model twice mostly produces the same answer in
  different words, which is the expensive way to learn nothing.
- **Only the adjudication is streamed.** The reader sees text arriving rather
  than a long blank pause. With fewer than two drafts there is nothing to choose
  between, so it falls back to the ordinary single-model answer.
- **The adjudicator returns an answer, never a critique** — the result is read
  aloud, and so a review of the candidates would be read aloud too.

## Testing

- Unit tests may mock the filesystem, the database, provider transport and the
  tool executor.
- Semantic features are only *accepted* against real inference: real audio, real
  model, real local tool execution. A passing test over mocked JSON is not
  evidence that an AI feature works. Those live in the acceptance suite and are
  ignored by default — see [ACCEPTANCE.md](ACCEPTANCE.md) for what each one
  proves and how to run it.
- **Transport behaviour is tested against a real socket too**, not a mocked
  client — `tests/provider_reliability.rs` runs a local HTTP server, because a
  429 with a `Retry-After` is something that happens on the wire.
- **Structural invariants are tested against the source.**
  `tests/provider_boundary.rs` checks that the provider layer cannot reach the
  vault, because that kind of rule decays quietly when somebody adds one
  convenient import.
- **A skipped acceptance test prints `SKIPPED:` and passes.** Read the output,
  not just the exit code: with no credential configured the whole suite is
  green and has proved nothing.

### Source-aware audio Phase 0

The frozen before-state, fixture topology, and ownership map live in
[`../enhancements/vad/phase0/ARCHITECTURE.md`](../enhancements/vad/phase0/ARCHITECTURE.md).
`tests/vad_phase0.rs` executes the Draft 2020-12 fixture contracts, exact
cross-artifact comparisons, WAV/hash checks, and deterministic energy-VAD
baseline without changing production runtime behavior.

### Speaker attribution Phase 1

Speaker identity is a separate axis from `AudioSource`. The transport says how
audio reached the process; it never identifies a person. `speaker::types` owns
the serializable identity, role, method, confidence, and independent attribution
revision contracts. STT and session payloads add these values only as optional,
defaulted fields, so old JSON remains readable and unattributed production runs
emit the old payload bytes.

An attribution correction replaces metadata on the existing transcript segment
while preserving its id, text, timestamps, and text/source revisions. Prompt
renderers use `[speaker_2, system, interviewer]` when attribution exists. The
explicit `degraded_source_label` and `degraded_session_source_label` adapters
retain the historical labels when it does not; those strings never create a
typed Candidate attribution. `TestGroundTruth` is compiled only for unit tests
or the `test-audio` feature and is absent from normal config, IPC, and mirror
protocol types. No embeddings or voiceprint representation exists in Phase 1.

The Phase 1 verification gate on 2026-09-05 passed the full Rust
all-targets/all-features Clippy command with warnings denied, the required
hard-guardrail/compliance/recording recovery integrations, and the focused
VAD/mirror/candidate grounding integration batch.

### VAD Phase 2 foundation

`audio::vad` keeps the public `Vad` import stable while keeping the
implementation intentionally simple: energy hysteresis plus the speech-span
lifecycle. There is no neural VAD backend in the minimal accepted scope, and no
model file, ONNX runtime, or fallback-to-energy path is required.

`SpeechSegmenter` is a post-frame component for pre-roll, monotonic span events,
bounded chunks, logical turn IDs, and truncated shutdown closure. The audio
drain now feeds each source's framed VAD decisions through one segmenter and
emits renderer-safe `audio://speech-started`, `audio://speech-updated`, and
`audio://speech-stopped` summaries after frame publication remains independent.
Active spans are closed as truncated when the drain exits. STT still receives
the continuous source frame stream and still commits from frame-level speech
state; the span lifecycle is observable but not yet the STT alignment boundary.

### Speaker Identity Out Of Scope

The minimal VAD implementation does not ship speaker enrollment, speaker
embedding, diarization, acoustic clustering, speaker alignment, or role
resolution helpers. The remaining `speaker` module is only a compatibility
surface for transcript/source attribution fields that already flow through STT,
session, mirror, training, and context DTOs. It must not be treated as identity
inference.

### Role-Aware Routing Phase 6 Foundation

`conversation::routing::QuestionRoutingPolicy` is the first boundary that treats
speaker role as the question source. With attribution, sufficiently confident
Interviewer speech may route from any capture source, while Candidate, Host,
Unknown, and low-confidence roles do not trigger live answers. Without
attribution, the historical `questions_from` source remains the degraded
fallback. Practice mode is the only explicit candidate-routing exception.

Training pairs now carry review state. Low role confidence or unresolved overlap
marks a pair as review-required and blocks automatic save, but the transcript
evidence trail is retained. Host, Interviewer, and Unknown speech still cannot
enter the candidate answer text. The live conversation watcher still needs to
adopt the routing policy with source-revision-safe staleness checks.

### Test Audio Harness Phase 7 Foundation

`test_audio` is a Rust-only harness compiled behind `cfg(any(test, feature =
"test-audio"))`. It is deliberately absent from normal config, IPC, and renderer
control. `FixtureManifest::load` validates a strict manifest contract and
checks each speaker WAV with SHA-256 before any samples are mixed.

`TimelineMixer` turns fixture events into logical `AudioSource` streams without
opening capture hardware. The candidate fixture audio enters the mixed output as
`Microphone`, system speech enters as `System`, and echo instructions copy the
referenced event audio into another source at a gain-adjusted timestamp. The
current integration test feeds those mixed streams through the existing
production VAD boundary and reuses the echo detector to prove duplicate audio
does not create an extra canonical speaker turn.

This is not yet the full production-path conversation runner. The harness does
not drive live STT, speaker inference, transcript correction publication,
question routing, answer orchestration, real-time clocks, noise/unplug
simulation, or Phase 0-style JSON/readable reports.

### Provider And Hardware Proof Out Of Scope

The minimal VAD implementation is accepted through deterministic local VAD tests
and normal app checks. Live provider artifacts, manual hardware diagnostics, and
release-installer proof are separate future work.

### Transcript UI Phase 9 Foundation

Transcript attribution display lives in `packages/mirror-protocol` so the
desktop and mirror render the same role vocabulary. `transcriptAttributionLabel`
remains the compact legacy label, while `transcriptAttributionDisplay` separates
identity, source, role, role confidence, status, and display tone for UI chips.
Source-only degradation is explicit, pending overlap is marked for review, and
unknown roles stay unknown instead of being guessed from the transport.

The helper intentionally derives display data only from public attribution
metadata. Its tests pass malformed payloads containing embedding, voiceprint,
and centroid fields and verify those fields are not copied into the renderer
display object. Enrollment controls, correction/reset/import/export flows, and
the dedicated roster remain outside this foundation slice.

## Style

TypeScript runs with `strict`, plus `noUncheckedIndexedAccess` and
`exactOptionalPropertyTypes`. Rust runs with `clippy::pedantic` and CI treats
warnings as errors. Both are on because this codebase pushes bytes between a
realtime audio thread and a network socket, and the compiler is cheaper than a
dropped frame at the wrong moment.
