# The performance benchmark suite

The source-aware-audio before-state and reproducible model spike are recorded
in [`../enhancements/vad/phase0/BASELINE.md`](../enhancements/vad/phase0/BASELINE.md)
and [`../enhancements/vad/phase0/ADR-0001-local-audio-models.md`](../enhancements/vad/phase0/ADR-0001-local-audio-models.md).
The retained Silero v6.2 run processes 1,140 seconds at RTF `0.008651` and now
includes fixture-ground-truth quality: all 10 merged utterance spans detected,
zero false-speech chunks, and `26.518%` raw chunk-wise missed duration before
the Phase 2 endpointing policy. The ADR records the per-source breakdown and
the important limits of that synthetic-fixture result.

Fourteen stages, each one a gap somebody actually waits through. Not "how long
did the request take" — that is a provider's number — but how long the person
reading the overlay sat between doing something and seeing the first useful
thing.

## Running it

```powershell
cd src-tauri
# The stages that involve a model, plus screen capture.
cargo test --release --test benchmark_suite -- --ignored --nocapture --test-threads 1
```

**Use `--release`.** The debug profile is not a slow version of the release
profile, it is a different program: image resampling and audio DSP are
compute-bound loops that unoptimised Rust runs an order of magnitude slower.
Benchmarking the debug build measures the absence of optimisation, and tuning
against those numbers means optimising something that was never slow. This
suite found that the hard way — see below.

Several stages are not in the harness at all: `audio → partial transcript`,
`question → answer first token`, and everything added for the orchestration
loop — the cached screen reading, the specialist decision, the fan-out,
cancellation lag, the orchestrated first token, and text on screen. Those only
happen inside the running application, and measuring them from a harness would
mean measuring the harness. The app records them live; run an interview and then
call `save_benchmark_report`.

The existing `audio_to_partial` sample is narrower than its display label: in
`stt/manager.rs` it starts at the provider's `SpeechStarted` event and stops at
the first partial transcript. `SttStats.partial_to_final_ms` also exists and
measures the last partial event to the final event, but is not currently a
`benchmark::Stage`. Neither value is capture-callback-to-provider latency.

## Reading a report

```text
stage                                   n      p50      p90      p95    target
transcript → question detection        20    1566ms   2029ms   2243ms   2000ms  OVER TARGET
question → first retrieval result      15    3189ms   3603ms   3845ms   2500ms  too few samples
```

- **`n` first, always.** A p95 over fifteen samples is the fifteenth of
  fifteen. The report says `too few samples` rather than printing a tick,
  because a number quoted without its sample count gets treated as a bound.
- **Percentiles are nearest-rank**, never interpolated. Every figure is a
  duration that some request genuinely took. An interpolated p95 of 3,847ms
  invents its last digit: no request took 3,847ms and none ever would.
- **`OVER TARGET` is information, not a failure.** Targets describe what the
  loop is aiming at. Missing one on a slow network says something about the
  network. The suite fails only when a stage produced *no* measurement, which
  means the thing being timed never ran.

## Targets

| Stage | p95 target | Whose problem a miss is |
| --- | --- | --- |
| question → cached screen reading | 50ms | Ours, and a miss means something specific: see below. |
| newer question → old run silent | 250ms | Ours. Local cancellation. |
| hotkey → screenshot | 400ms | Ours. Local work. |
| audio → partial transcript | 1,200ms | Mixed: capture is ours, the provider's turn detection is not. |
| transcript → question detection | 2,000ms | Mostly the model. |
| question → first retrieval result | 2,500ms | The planner call, then local search. |
| question → specialist decision | 2,500ms | One model call, even when it chooses nobody. |
| retrieval → evidence decision | 3,000ms | The judge call. |
| question → answer first token | 4,000ms | The whole loop, direct. |
| question → text on screen | 4,000ms | The whole loop, as experienced. |
| screenshot → vision first token | 5,000ms | Upload plus a multimodal call. |
| question → first code token | 6,000ms | A slower model on purpose. |
| question → orchestrated first token | 6,000ms | The whole loop, with specialists. |
| specialist decision → reports in | 6,000ms | The specialists, bounded by the TTFT deadline. |

Three of these deserve a note.

**`question → cached screen reading` is a lookup, not a capture.** By the time
a screen question finishes being asked, the frame and its reading were prepared
while it was still forming. Fifty milliseconds is what reading a value out of
memory costs. If this number drifts towards the 400ms capture target, the
preparation has stopped overlapping and the capture is back on the critical
path — which is a different defect from "the screen is slow".

**Direct and orchestrated first tokens are separate stages on purpose.** A run
that consulted specialists is allowed to take longer. Averaging the two hides a
direct regression behind an orchestrated budget, and makes every orchestrated
question look like a direct regression.

**`question → text on screen` is the only stage the overlay reports.** Every
other answer timing ends when the backend emitted something. This one ends when
the window drew it, which is the interval the person in the interview actually
lived through. Fragments from a superseded generation record nothing: they were
dropped rather than drawn.

## Baseline

First full run, release profile, 20 samples per stage, `best` quality profile:

```text
stage                                   n      p50      p90      p95    target
transcript → question detection        20    1745ms   2034ms   2059ms   2000ms  OVER TARGET
question → first retrieval result      20    3360ms   4125ms   4261ms   2500ms  OVER TARGET
retrieval → evidence decision          20     801ms    951ms   1037ms   3000ms  within target
hotkey → screenshot                    20     175ms    234ms    235ms    400ms  within target
```

Two are over, and neither target has been moved to match. Moving a target to
fit the measurement is how a benchmark stops being one.

- **transcript → question detection, 2,059ms against 2,000ms.** Sixty
  milliseconds over on a stage that is one model call. This is at target, not
  missing it, and it is worth watching rather than acting on.
- **question → first retrieval result, 4,261ms against 2,500ms.** The real one.
  It is a planner call and an embedding call before local search even starts,
  and the `best` profile points the planner at a slow model. Three things
  bear on it, in order of how much they help: speculative retrieval (phase 17)
  already hides most of it by starting the search while the question is still
  being asked, so the number a person experiences is lower than this one; the
  `fast` and `balanced` profiles put a quicker model on the planner; and the
  embedding call is the part that could be made local.

The `question → answer first token` figure is the one that matters most to
somebody using this, and it is not here — it cannot be, because it only happens
in the running application. Run an interview and call `save_benchmark_report`.

## What this suite has already found

**A 4.5-second screenshot.** The first run reported `hotkey → screenshot` at a
p95 of 4,479ms against a 400ms target — a stage that is entirely our own code,
so the number could not be blamed on a network. Attribution showed 140ms to grab
the pixels and the rest in shrink-and-encode.

The first fix was real: `resize_to_fit` went straight from the source to 1280px
with Lanczos3, whose kernel widens in proportion to the scale factor, so a 4K
source made it roughly eighteen taps per axis. A cheap box prefilter down to
twice the target, followed by the Lanczos3 pass that actually does the
antialiasing, keeps the text sharp and cuts the work by an order of magnitude.
That took it to 2,090ms.

The second finding was the more useful one: **the remaining time was the debug
profile.** The display was 1920×1080, a 1.5× downscale that never even reached
the prefilter, and 1,825ms for that is not an algorithm problem — it is
unoptimised Rust running a per-pixel convolution.

The same measurement, same machine, same display, in release:

```text
1920x1080 → 1280x720: grab 44ms, shrink+encode 128ms, total 172ms

stage                                   n      p50      p90      p95    target
hotkey → screenshot                    20     175ms    234ms    235ms    400ms  within target
```

4,479ms → 235ms. Roughly half of that came from the resize fix and the rest was
never real. The lesson is written into the instructions above: measure in
release, or measure nothing.

The prefilter stayed. It is correct regardless of profile, and on a 4K display
the ratio is large enough to trigger it — which is exactly the case the first
measurement was taken on.

**The suite measures the largest attached display**, not the primary. Capture
cost scales with the source, so measuring a laptop screen would pass while
somebody plugged into a 4K panel waited three times as long. Checked against a
second monitor:

```text
display \\.\DISPLAY1: 1920x1080
display \\.\DISPLAY2: 2560x1440
measuring \\.\DISPLAY2
2560x1440 → 1280x720: grab 40ms, shrink+encode 191ms, total 233ms

stage                                   n      p50      p90      p95    target
hotkey → screenshot                    20     241ms    313ms    318ms    400ms  within target
```

1.78× the pixels for ~35% more time, which is what an O(pixels) resize should
cost once it dominates. Note that 2560 sits exactly on the prefilter's
threshold — it triggers above `2 × 1280`, and at exactly 2:1 the Lanczos3 kernel
is already small enough not to need it.

## VAD Phase 1 baseline

Phase 1 adds data contracts and metadata-only store mutations, not acoustic
inference, embeddings, or voiceprint comparison. Therefore it introduces no
honest diarization-quality or inference-latency number. The regression evidence
is the deterministic `vad_phase1` suite plus the existing Rust and TypeScript
suites: disabled/unattributed runs retain source-only rendering and omit all new
optional wire fields.

Latest Phase 1 gate on 2026-09-05: `cargo clippy --locked --all-targets
--all-features -j 1 -- -D warnings` passed; `acceptance_compliance`,
`hard_guardrails`, and `recording_recovery` passed; the focused VAD/mirror
batch passed with `vad_phase1` 10 passed, `vad_phase0` 8 passed and 1 ignored,
`bridge_mirror` 16 passed, and `candidate_voice_grounding` 11 passed.

Later phases must record attribution latency separately from transcript text
latency because the two revision streams are independent. They must also report
speaker confusion and overlap results by the frozen Phase 0 fixture topology;
folding those into STT word accuracy would hide identity failures.

## VAD Phase 2 span lifecycle

The current minimal VAD slice has no model benchmark because it deliberately
does not use a model. It preserves the energy detector, wires the source-local
speech segmenter into the production drain, and exposes span counters plus
configured/active VAD backend telemetry.

Recorded evidence:

- `cargo test --locked --lib -j 1 audio::vad`: 13 passed.
- `cargo test --locked -j 1 --test vad_segmentation`: 6 passed.
- `cargo test --locked --lib -j 1`: 1,435 passed, 3 ignored.
- `cargo clippy --locked --all-targets --all-features -j 1 -- -D warnings`:
  passed.
- `npm run typecheck`: passed.
- `npm run lint`: passed.

Missing benchmark evidence remains unchanged: no fixture-level missed-speech,
false-speech, onset p95, or endpoint p95 measurement has been run for this
slice. Neural VAD, speaker diarization, enrollment accuracy, provider artifacts,
hardware diagnostics, and release-installer metrics are out of scope for this
minimal implementation.

## Minimal VAD scope boundary

The current accepted VAD scope has no neural model, speaker diarization,
speaker enrollment, provider-artifact, hardware-diagnostic, or installer
benchmark requirement. Those items are separate future work.

The relevant benchmark gap for this slice is limited to optional acoustic
quality measurement for the energy VAD thresholds: missed speech, false speech,
onset p95, and endpoint p95 on a representative fixture set.
