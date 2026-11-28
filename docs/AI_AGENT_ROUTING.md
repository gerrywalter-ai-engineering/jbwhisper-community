# AI agent routing

This project is a local-first Windows desktop interview copilot with a separate
billing service. Future AI agents should treat it as three cooperating systems:
the React renderer, the Tauri/Rust desktop core, and the Axum/Postgres billing
service.

## Project overview

- `src/`: React + TypeScript renderer for main window, overlays, hooks, and UI
  state.
- `src-tauri/src/`: Tauri command surface and local desktop core. This owns
  secrets, config, audio, transcription, retrieval, vault indexing, memory,
  screenshots, compliance, and provider routing.
- `src-tauri/tests/`: Rust integration and guardrail tests for the desktop app.
- `billing-service/`: Axum service for accounts, entitlements, checkout, Stripe
  webhooks, metering, deferred processing, and provider-key leasing.
- `docs/`: operating, acceptance, compliance, benchmark, and release guidance.
- `.agent/AiInterviewer_plan/`: phase history and product plan.

## Files to inspect first

Start with these files before making behavioral claims:

- `README.md` and `docs/ENGINEERING.md` for invariants.
- `package.json` for renderer commands.
- `src-tauri/src/ipc.rs` for desktop command routing.
- `src-tauri/src/state.rs`, `src-tauri/src/config.rs`, and
  `src-tauri/src/secrets.rs` for shared state, settings, and credential flow.
- `src-tauri/src/audio/engine.rs` for session start/stop and reconciliation.
- `src-tauri/src/retrieval/engine.rs`, `src-tauri/src/vault/manager.rs`, and
  `src-tauri/src/vault/store.rs` for RAG and vault data flow.
- `src-tauri/src/billing/mod.rs` for desktop billing client state and metering.
- `billing-service/src/app.rs` for API routes and request authentication.
- `billing-service/src/meter.rs`, `billing-service/src/worker.rs`, and
  `billing-service/src/stripe.rs` for Stripe, outbox, and background work.

## Run, test, lint, and build

From the repository root:

```powershell
npm install
npm run typecheck
npm test
npm run lint
npm run build
```

Desktop Rust checks:

```powershell
$env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'sb-tauri-target'
cargo check --manifest-path src-tauri/Cargo.toml -j 1
cargo test --manifest-path src-tauri/Cargo.toml -j 1
```

Billing-service checks:

```powershell
$env:CARGO_TARGET_DIR = Join-Path $env:TEMP 'sb-billing-target'
cargo test --manifest-path billing-service/Cargo.toml -j 1
```

On this Windows workspace, using a target directory on the repository drive has
previously produced transient linker or in-page errors. Prefer the temp target
directory shown above when verifying Rust changes.

## Common failure points

- Provider credentials must never cross IPC into the renderer.
- Production semantic output must come from a real model, not a deterministic
  fallback.
- Audio capture callbacks must not block.
- Tauri window and overlay behavior can be platform-sensitive; verify on
  Windows, not only by reading.
- Vault detach, configure, and rescan paths can reintroduce stale search data if
  lifecycle locking is bypassed.
- Retrieval and indexing can leak private note text to embedding providers if
  remote embeddings are started before local validation fails.
- Desktop billing heartbeat state must advance only after the service accepts a
  sequence.
- Stripe webhook handling must fetch authoritative Stripe objects instead of
  trusting partial event payload state.
- Background workers must distinguish retryable provider failures from permanent
  reconciliation failures.

## Bug investigation flow

1. Reproduce or identify the failing boundary: renderer, IPC, desktop core,
   provider call, local database, billing API, or worker.
2. Trace the real data type through the boundary; avoid assuming JSON shape from
   names alone.
3. Check validation and error propagation before changing business logic.
4. Confirm the visible failure mode: user-facing error, log-only failure,
   swallowed error, retry, or stale state.
5. Add the smallest regression test that fails before the fix.

## Race-condition review flow

Inspect shared mutable state and all async boundaries:

- `Arc<RwLock<_>>`, `Mutex`, channels, task spawning, and `spawn_blocking`.
- Audio start/stop/reconcile and device hot-plug loops.
- Vault configure/detach/rescan/index persistence.
- Billing heartbeat, detach, capability refresh, checkout polling, and retries.
- SQL writes that should be idempotent, transactional, or ordered by sequence.
- Worker loops over Stripe inbox and meter outbox.

Race findings should include the two interleavings that break behavior and the
state variable or table row that becomes stale, duplicated, or incorrectly
advanced.

## Performance review flow

Prioritize response-time paths:

- Audio frame path and STT socket setup.
- Question classification, retrieval planning, vault search, evidence judging,
  and answer streaming.
- Vector search candidate size and embedding call count.
- IPC payload size and renderer re-render frequency.
- Billing middleware, database lookups, outbox polling, and Stripe calls.

Flag repeated network calls, full-table scans, unbounded maps, blocking work in
async tasks, unnecessary serialization, and sorting more data than the caller
needs.

## Refactoring rules

- Preserve the local-first and real-inference invariants.
- Prefer existing module boundaries over new abstractions.
- Keep IPC command behavior stable unless the caller is updated in the same
  change.
- Split oversized code only when the extracted boundary already exists in the
  domain model.
- Do not move credential handling into renderer-accessible code.
- Do not replace explicit error handling with silent defaults.

## Safe editing rules

- Check `git status --short --branch` before edits.
- Do not revert unrelated or user-authored changes.
- Add files explicitly when committing; do not sweep untracked directories into
  commits.
- Use `rg` for search and `apply_patch` for manual edits.
- Keep generated and build artifacts out of commits.
- Run `git diff --check` before committing.

## Testing expectations

- Renderer changes need `npm run typecheck` and relevant `npm test` coverage.
- Desktop Rust changes need targeted unit/integration tests plus
  `cargo check --manifest-path src-tauri/Cargo.toml -j 1`.
- Billing-service changes need `cargo test --manifest-path
  billing-service/Cargo.toml -j 1`.
- Race fixes should add tests for stale state, duplicate processing, ordering,
  or retry behavior when practical.
- Real-inference acceptance suites are ignored by default and may cost money;
  use them only when validating semantic behavior end to end.

## Deployment and release checks

- Verify no provider keys, tokens, `.env`, local databases, recordings, or
  screenshots are committed.
- Run the renderer, desktop Rust, and billing-service checks relevant to the
  changed files.
- Review `docs/GO_LIVE.md` and `docs/OPERATIONS.md` for release-sensitive
  billing and credential changes.
- For billing changes, confirm Stripe webhook handling, meter delivery,
  entitlement status, and provider-key lease behavior remain compatible with
  existing rows.

## When to create subagents

Create subagents when the task spans more than one major system or when a
review requires independent perspectives. Use these roles:

- Bug Review Agent: logic, validation, null handling, incorrect API behavior,
  and missing tests.
- Race Condition Agent: async flows, shared state, transactions, queues,
  retries, locks, stale reads, and duplicate processing.
- Refactoring Agent: duplication, oversized functions, unclear boundaries,
  naming, and unnecessary complexity.
- Performance Agent: queries, provider calls, serialization, loops, re-renders,
  indexing, and cache opportunities.
- API/Response Speed Agent: routes, middleware, streaming, timeout handling,
  batching, pagination, compression, and payload size.
- Documentation Routing Agent: updates to this file and related runbooks.

## Subagent reporting format

Each subagent report should be ordered by severity and include:

- Finding title.
- Exact file path and line reference when possible.
- Why it matters.
- Recommended fix.
- Risk level.
- Tests to add or update.

Do not invent issues. If evidence is missing, state what file, command, data,
or runtime observation is needed.
