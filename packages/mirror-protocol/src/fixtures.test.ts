/**
 * The cross-language check.
 *
 * `src-tauri/src/bridge/protocol.rs` is the authority for the wire shapes. Its
 * `write_wire_fixtures` test serialises one sample of every frame into
 * `../fixtures/`; this parses each one against the TypeScript types and folds
 * it.
 *
 * Without this, adding a field on one side and forgetting the other is a
 * silent break that surfaces as a phone rendering nothing, on someone's device,
 * during an interview. With it, the build fails.
 *
 * After changing any frame shape in Rust:
 *
 *     cd src-tauri
 *     cargo test --lib -- --ignored write_wire_fixtures
 *
 * and commit what it writes.
 */

import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

import { EMPTY_MIRROR, foldFrame } from './mirror.ts';
import { parseFrame, PROTOCOL_VERSION, type AnyFrame, type FrameType } from './wire.ts';

const FIXTURES = fileURLToPath(new URL('../fixtures', import.meta.url));

/** Every frame type the TypeScript union knows. */
const EXPECTED: FrameType[] = [
  'hello',
  'snapshot',
  'stt.partial',
  'stt.final',
  'stt.attribution',
  'stt.status',
  'session.state',
  'answer.started',
  'answer.delta',
  'answer.done',
  'answer.error',
  'bye',
  'ping',
  'pong',
];

function fixtures(): { name: string; frame: AnyFrame }[] {
  return readdirSync(FIXTURES)
    .filter((file) => file.endsWith('.json'))
    .map((file) => {
      const raw = readFileSync(`${FIXTURES}/${file}`, 'utf8');
      const frame = parseFrame(raw);
      if (frame === null) {
        throw new Error(`${file} is not a frame this build can read`);
      }
      return { name: file.replace(/\.json$/, ''), frame };
    });
}

describe('the Rust fixtures', () => {
  it('covers every frame type the client knows', () => {
    // A frame type added in Rust with no fixture, or added here with no Rust
    // counterpart, fails on this line rather than in the field.
    const present = fixtures()
      .map(({ name }) => name)
      .sort();
    expect(present).toEqual([...EXPECTED].sort());
  });

  it.each(fixtures())('parses $name', ({ name, frame }) => {
    expect(frame.t).toBe(name);
    expect(frame.v).toBe(PROTOCOL_VERSION);
    expect(typeof frame.seq).toBe('number');
    expect(typeof frame.ts).toBe('number');
  });

  it.each(fixtures())('folds $name without throwing', ({ frame }) => {
    // Parsing proves the envelope; folding proves the payload is the shape the
    // reducers actually read.
    expect(() => foldFrame(EMPTY_MIRROR, frame)).not.toThrow();
  });

  it('carries no provider, model or timing anywhere', () => {
    // The redaction rule, checked against what Rust really serialises rather
    // than against what redact.rs intends. These are operator telemetry, and
    // mirroring them would put the routing configuration on a second device.
    const forbidden = ['provider', 'model', 'firstTokenMs', 'totalMs'];
    for (const { name } of fixtures()) {
      const raw = readFileSync(`${FIXTURES}/${name}.json`, 'utf8');
      const keys = new Set<string>();
      JSON.parse(raw, function collect(this: unknown, key: string, value: unknown) {
        if (key) keys.add(key);
        return value;
      });
      for (const field of forbidden) {
        expect(keys.has(field), `${name} carries ${field}`).toBe(false);
      }
    }
  });

  it('reconstructs a view from the snapshot fixture', () => {
    const snapshot = fixtures().find(({ name }) => name === 'snapshot');
    expect(snapshot).toBeDefined();
    if (snapshot === undefined) return;

    // The snapshot fixture holds a delta for a block that was never started,
    // which the lifecycle drops. That is the correct outcome, and asserting it
    // here pins the rule across the language boundary.
    const state = foldFrame(EMPTY_MIRROR, snapshot.frame);
    expect(state.answers).toEqual([]);
  });
});
