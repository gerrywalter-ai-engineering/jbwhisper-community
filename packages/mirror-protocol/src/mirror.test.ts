import { describe, expect, it } from 'vitest';

import { EMPTY_MIRROR, foldFrame, foldFrames, hasGap, type MirrorState } from './mirror.ts';
import { parseFrame, PROTOCOL_VERSION, type AnyFrame, type MirrorFrame } from './wire.ts';

let seq = 0;

function frame<T extends AnyFrame['t']>(t: T, p: unknown, at = (seq += 1)): AnyFrame {
  return { v: PROTOCOL_VERSION, seq: at, t, ts: 1_756_771_200_000, p } as AnyFrame;
}

function hello(runId = 'run-a', allowed = true, at?: number): AnyFrame {
  return frame(
    'hello',
    {
      runId,
      appVersion: '0.1.0',
      protocol: PROTOCOL_VERSION,
      deviceLabel: 'Pixel 8',
      mirroringAllowed: allowed,
      deniedReason: allowed ? null : 'session not authorised',
    },
    at,
  );
}

function started(version: number, at?: number): AnyFrame {
  return frame(
    'answer.started',
    {
      version,
      variant: 'original',
      question: `question ${version}`,
      answerMode: 'hybrid',
      grounded: true,
    },
    at,
  );
}

function delta(version: number, text: string, at?: number): AnyFrame {
  return frame('answer.delta', { version, variant: 'original', text }, at);
}

/**
 * A client that has completed a real handshake.
 *
 * `hello` **then** `snapshot`, because that is what the server actually sends
 * and the distinction turned out to matter: a greeting carries a sentinel
 * sequence rather than a position in the stream, so it cannot establish the
 * baseline. Only the snapshot (or a replay) can. An earlier version of this
 * helper folded the greeting alone, which quietly asserted the opposite.
 */
function connected(runId = 'run-a'): MirrorState {
  seq = 0;
  // The greeting takes the sentinel 0 and the snapshot takes sequence 1, so
  // the shared counter is left at 1 and anything folded afterwards continues
  // from 2 without a hole.
  const greeted = foldFrame(EMPTY_MIRROR, hello(runId, true, 0));
  const state = foldFrame(greeted, frame('snapshot', { frames: [] }, 1));
  seq = 1;
  return state;
}

describe('the mirror fold', () => {
  it('records what the server allows before any content arrives', () => {
    const state = foldFrame(EMPTY_MIRROR, hello('run-a', false, 1));

    expect(state.mirroringAllowed).toBe(false);
    expect(state.deniedReason).toBe('session not authorised');
    expect(state.runId).toBe('run-a');
  });

  it('renders transcript and answers from live frames', () => {
    let state = connected();
    state = foldFrames(state, [
      frame('stt.partial', { source: 'system', text: 'How would you', startedAtMs: 0, receivedAtMs: 0 }),
      frame('stt.final', {
        id: 1,
        source: 'system',
        text: 'How would you scale it?',
        startedAtMs: 0,
        endedAtMs: 0,
      }),
      started(1),
      delta(1, 'Load shed first.'),
    ]);

    expect(state.ticker.line?.text).toBe('How would you scale it?');
    expect(state.answers).toHaveLength(1);
    expect(state.answers[0]?.text).toBe('Load shed first.');
  });

  it('carries no model or timing, because the wire strips them', () => {
    // Not cosmetic: these are operator telemetry, and mirroring them would put
    // the routing configuration on a second device.
    let state = connected();
    state = foldFrames(state, [
      started(1),
      frame('answer.done', { version: 1, variant: 'original', text: 'done.' }),
    ]);

    expect(state.answers[0]).toMatchObject({ model: '', totalMs: null, done: true });
  });

  it('tracks the newest sequence number across every frame type', () => {
    // Including heartbeats: the server numbers everything it sends, and a
    // client that skipped counting them would ask to resume from the wrong
    // place after a drop.
    let state = connected();
    state = foldFrame(state, frame('ping', {}));
    state = foldFrame(state, frame('stt.status', { source: 'system', state: 'ready', message: null }));

    expect(state.lastSeq).toBe(3);
  });

  it('sees a gap when a frame is missed', () => {
    const state = connected();
    expect(hasGap(state, frame('ping', {}, 2))).toBe(false);
    expect(hasGap(state, frame('ping', {}, 4))).toBe(true);
  });

  it('does not treat hello or snapshot as a gap', () => {
    // They are how a run begins or is rebuilt, so they never need one.
    const state = connected();
    expect(hasGap(state, hello('run-b', true, 99))).toBe(false);
    expect(hasGap(state, frame('snapshot', { frames: [] }, 99))).toBe(false);
  });

  it('never treats a goodbye as a gap, whatever its sequence', () => {
    // A goodbye ends the stream, so there is nothing after it for a hole to be
    // in. Reading one as a gap made the client reconnect straight back into
    // the state it had just been told to leave -- greeted, dismissed, and
    // reconnecting again. On an unauthorised session that was a refusal screen
    // flickering twice a second, indefinitely.
    const state = connected();
    for (const at of [1, 2, 47, 9999]) {
      expect(hasGap(state, frame('bye', { reason: 'not_authorised' }, at))).toBe(false);
    }
  });

  it('a greeting does not become the sequence baseline', () => {
    // Its envelope carries a sentinel 0: the server sends it before deciding
    // what to send next, so it has no position in the stream to report.
    const greeted = foldFrame(EMPTY_MIRROR, hello('run-a', true, 0));
    expect(greeted.lastSeq).toBeNull();
  });

  it('a greeting does not discard the resume point on reconnect', () => {
    // The sequence the client last folded is what it asks to resume from. A
    // greeting overwriting it with 0 would ask the server to replay the whole
    // run, every time.
    const live = foldFrames(connected(), [started(1, 2), delta(1, 'text', 3)]);
    expect(live.lastSeq).toBe(3);

    const regreeted = foldFrame(live, hello('run-a', true, 0));
    expect(regreeted.lastSeq).toBe(3);
  });

  it('reports a gap before anything has been folded', () => {
    expect(hasGap(EMPTY_MIRROR, frame('ping', {}, 1))).toBe(true);
  });

  it('replaces the view on a snapshot rather than merging into it', () => {
    // The point of a snapshot is that whatever was on screen could not be
    // proved current. Merging would keep exactly the stale text it exists to
    // discard.
    let state = connected();
    state = foldFrames(state, [started(1), delta(1, 'stale text')]);

    const rebuild: MirrorFrame[] = [
      started(2, 100) as MirrorFrame,
      delta(2, 'the real answer', 101) as MirrorFrame,
    ];
    state = foldFrame(state, frame('snapshot', { frames: rebuild }, 102));

    expect(state.answers.map((block) => block.version)).toEqual([2]);
    expect(state.answers[0]?.text).toBe('the real answer');
    expect(state.lastSeq).toBe(102);
  });

  it('discards everything when the run changes', () => {
    // A restarted server reuses sequence numbers from zero. Keeping the old
    // view would splice two unrelated interviews together.
    let state = connected('run-a');
    state = foldFrames(state, [started(1), delta(1, 'from the old run')]);
    state = foldFrame(state, hello('run-b', true, 1));

    expect(state.answers).toEqual([]);
    expect(state.ticker.line).toBeNull();
    expect(state.runId).toBe('run-b');
  });

  it('keeps the view when the same run says hello again', () => {
    let state = connected('run-a');
    state = foldFrames(state, [started(1), delta(1, 'still valid')]);
    state = foldFrame(state, hello('run-a', true, 50));

    expect(state.answers[0]?.text).toBe('still valid');
  });

  it('records a goodbye with its reason', () => {
    const state = foldFrame(connected(), frame('bye', { reason: 'revoked' }));
    expect(state.bye).toBe('revoked');
  });

  it('reconstructs the same view whether frames arrive live or as a snapshot', () => {
    // This is the property that makes a reconnect invisible to the reader.
    const content: MirrorFrame[] = [
      frame('stt.final', {
        id: 1,
        source: 'system',
        text: 'Tell me about a hard bug.',
        startedAtMs: 0,
        endedAtMs: 0,
      }, 10) as MirrorFrame,
      started(1, 11) as MirrorFrame,
      delta(1, 'The paging file was too small.', 12) as MirrorFrame,
      frame('answer.error', { version: 1, variant: 'original', message: 'superseded by a newer question' }, 13) as MirrorFrame,
    ];

    const live = foldFrames(connected(), content);
    const resumed = foldFrame(connected(), frame('snapshot', { frames: content }, 13));

    expect(resumed.ticker).toEqual(live.ticker);
    expect(resumed.answers).toEqual(live.answers);
    expect(resumed.answers[0]?.superseded).toBe(true);
  });
});

describe('parseFrame', () => {
  it('reads a well-formed frame', () => {
    const parsed = parseFrame(JSON.stringify(hello('run-a', true, 1)));
    expect(parsed?.t).toBe('hello');
  });

  it.each([
    ['not json', 'not json at all'],
    ['a bare array', '[]'],
    ['null', 'null'],
    ['a missing sequence', '{"v":1,"t":"ping","ts":0,"p":{}}'],
    ['an unknown type', '{"v":1,"seq":1,"t":"answer.telepathy","ts":0,"p":{}}'],
    ['a missing payload', '{"v":1,"seq":1,"t":"ping","ts":0}'],
  ])('drops %s rather than throwing', (_label, raw) => {
    // A phone behind a desktop upgrade will meet frames it does not know.
    // Refusing to render at all would be a worse failure than skipping one.
    expect(parseFrame(raw)).toBeNull();
  });
});
