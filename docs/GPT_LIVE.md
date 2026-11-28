# GPT-Live answer engine

GPT-Live (`gpt-live-1`) is OpenAI's full-duplex voice model: it listens and speaks at the
same time over `wss://api.openai.com/v1/live/sessions`. This application offers it as a
**selectable alternative** answer path. The classic pipeline is the default and is unchanged.

## Choosing it

Devices tab → **Answer engine** → *Classic pipeline* or *GPT-Live (full duplex)*.
Switching during a running interview takes effect immediately.

| | Classic | GPT-Live |
|---|---|---|
| Hears | transcript from STT | raw audio of the question source |
| Starts answering | after the question is understood | while the question is still ending |
| Grounding | retrieval + evidence judge | client delegation → vault excerpts |
| Answer box | streamed text | GPT-Live's spoken reply, as text (audio never played) |

The question source is the existing *Questions come from* switch, so it works both ways:
system audio (interview) or microphone (practice).

While GPT-Live answers, transcription, understanding, recording and training capture keep
running; only the classic answer runs stand down (`LiveManager::owns_answers`), so the box
never has two authors.

## Grounding: Agent 02 and the live answerer search the Second Brain

Agent 01, the interviewer, has only its own knowledge. The answering side (Agent 02 in
training, GPT-Live in the live interview) searches the vault itself while the question is
still being asked, instead of waiting for GPT-Live to delegate (`src-tauri/src/live/ground.rs`):

1. **When:** on a question mark at once, after 250 ms of quiet in the question, or the moment
   the answerer starts speaking. Never twice for the same query.
2. **Compress:** the heard text becomes its content words, locally with no model call (for
   example "Can you tell me how you migrated the Kafka cluster to Redpanda?" becomes
   `migrated kafka cluster redpanda`). Filler words would otherwise flood the OR'd keyword
   search.
3. **Search, hybrid or keyword alone:** keyword search on the local index runs immediately
   (p95 4.6 ms over 2,400 chunks in a debug build); hybrid (keyword and semantic) runs
   alongside. Hybrid is used if it is back within `grounding_target_ms` (300). If not, good
   keyword hits are used without waiting. With nothing found, it waits for hybrid up to
   `grounding_max_ms` (900).
4. **Decide:** grounded only if results actually match the question (term overlap, or a
   strong semantic score), not just because something came back.
5. **Hand over:** excerpts, or "no notes: make no personal claims", go to GPT-Live as
   `session.thinking.append`. The answer box's grounded badge follows the decision.
   Delegations take the same path.

Every decision is logged (`target: live`, query, mode, grounded, elapsed) and shown in the
Answer engine and training cards, e.g. `Grounded in 2 notes · hybrid · 212 ms · kafka redpanda`.

## Training duplex

Training tab → **GPT-Live training duplex**. A GPT-Live interviewer asks questions; the
answerer is either

- **GPT-Live** — a second session; both are wired to each other in-process at real-time
  pace, and the answers fill the answer box; or
- **you, at the microphone** — the answer box stays with whichever interview engine runs.

Set *Play interviewer on* to an output endpoint that system-audio loopback captures, and the
whole interview pipeline hears the simulated interviewer as a real call (the same routing
trick as `interview-sim`).

## Setups (one click each)

GPT-Live in an interview listens to **one** source: *Questions come from*. If it is connected
(`Interview: live`) but the answer box stays empty, it is listening to a silent source; the
Answer engine card then says so ("heard 0 chars").

| Setup | Questions from | Engine | Training | What to do |
|---|---|---|---|---|
| **Interview**: the call asks, you answer on the mic | System audio | GPT-Live | none | Set System audio to the output the call plays on (its meter must move). Press Start. |
| **Practice**: you ask on the mic, GPT-Live answers | Microphone | GPT-Live | none | Press Start, ask into the mic. |
| **Normal training**: GPT-Live asks, you answer on the mic | System audio | GPT-Live | *I answer (microphone)*, Agent 01 played on the System audio output | Headphones. Start training. Optional: Start at the top for answer help. |
| **Agent 01 / Agent 02**: GPT-Live asks as system audio, a separate GPT-Live answers | System audio | Classic | *Agent 02 (separate GPT-Live)*, Agent 01 played on the System audio output | Pick both voices and the opening line (default "Hello, how are you doing?"). Optionally play Agent 02 on another output. Start training. |
| **Through the app**: Agent 01 vs the interview's own GPT-Live | System audio | GPT-Live | *Through the app* | Start at the top, then Start training. |

Agent 01 is the GPT-Live interviewer (`interviewer_voice`). It opens with `opening_line`, word
for word. Agent 02 is always its own GPT-Live session (`answerer_voice`), played on
`answerer_output_device` when `play_candidate` is on. While Agent 02 answers, it owns the
answer box. The classic runs and the interview's own GPT-Live stay out of it but keep listening.

**Start impulse.** On *Start training*, Agent 01 speaks first, following OpenAI's greeting
guidance. Silence streams for 0.4 s, then the opening goes up as `session.instructions.append`.
After its `session.instructions.appended` acknowledgement (or 2.5 s), a
`session.commentary.append` prompts it to begin. If it is still silent 6 s later the prompt is
sent once more, then the status line reports it. Every command GPT-Live rejects is logged
(`target: live`) and shown in the card's status line.

## Live workspace (both overlays, every answerer)

Spec: `enhancements/live-workspace/spec.md`. Summary of what applies to GPT-Live:

- **Answered by: Classic | Agent 02.** On the upper overlay's switch row and in Main → Live.
  It is the answer-engine setting above, reachable mid-interview, and it works in every setup:
  Agent 01 → Agent 02 training, and system-audio Q/A answered by Agent 02. One author per turn
  (`owns_answers`), and every change is on the interview record.
- **Turns.** Agent 02's answers get a turn id from the same counter as the classic path when
  `TurnAssembler` opens an answer; a question read again as it settles updates its turn.
- **Notes first, grounded or live.** The vault search that already runs while the question is
  asked is recorded (hit or miss), its excerpts are shown before Agent 02 says a word, and with
  *Notes first* on they go to Agent 02 with the short-answer rule ("only from these notes, three
  short sentences"). An answer is `grounded` only when those excerpts are stored with it, and a
  name or number the notes do not hold turns it `live` after it finishes.
- **Screens.** A screenshot that joins the current question is handed to Agent 02's running
  session as quiet context (`LiveManager::add_context`), no restart.
- **Record.** Everything goes to the interview repository (`session/repo.rs`) before it is shown:
  one session log per interview, replayable, restored after a crash.

## Configuration (`[live]` in config.toml)

`answer_engine`, `model`, `voice`, `delegation`, `backend_model`, `answer_settle_ms`
(output quiet time that closes an answer), `max_delegation_excerpts`, `interviewer_voice`,
`interview_role`, `interviewer_output_device`, `play_candidate`, `answerer_voice`,
`answerer_output_device`, `opening_line`, `agent01_feeds`, `agent02_feeds`,
`grounding_target_ms`, `grounding_max_ms`, `evidence_min_percent` (the evidence gate, default 45),
`switches` (the four live switches as last set). Voices and the role are set in Devices →
GPT-Live agents; the interview answerer uses Agent 02's voice.

## Code

`src-tauri/src/live/`: `protocol` (wire format), `turns` (two transcripts → answers),
`session` (WebSocket), `engine` (interview + duplex), `playback` (cpal output).
Tests: unit tests in each module and `tests/live_session.rs` against a local mock server.
The real-endpoint smoke test is manual.
