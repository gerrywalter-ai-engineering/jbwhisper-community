import { describe, expect, it } from 'vitest';

import {
  isFirstVisibleText,
  onDelta,
  onDiagram,
  onDone,
  onError,
  onStarted,
  railTone,
  scrollTargetFor,
  splitFences,
  type AnswerBlock,
  type StartedInput,
} from './answers.ts';
import { isSuperseded } from './domain.ts';

function started(version: number, over: Partial<StartedInput> = {}): StartedInput {
  return {
    version,
    variant: 'original',
    question: `question ${version}`,
    answerMode: 'hybrid',
    grounded: false,
    model: 'gpt-x',
    ...over,
  };
}

function open(...versions: number[]): AnswerBlock[] {
  return versions.reduce<AnswerBlock[]>((blocks, version) => onStarted(blocks, started(version)), []);
}

describe('splitFences', () => {
  it('leaves an answer with no diagram as one spoken part', () => {
    const parts = splitFences('Load shed first, then rate limit.');
    expect(parts).toEqual([{ text: 'Load shed first, then rate limit.', fenced: false }]);
  });

  it('separates a diagram so its shape can be drawn monospaced', () => {
    const parts = splitFences('Here is the flow:\n```\nA --> B\n```\nBack pressure at B.');
    expect(parts.map((part) => part.fenced)).toEqual([false, true, false]);
    expect(parts[1]?.text).toBe('A --> B\n');
    // The closing fence takes its own newline with it, so prose after a
    // diagram does not open with a blank line.
    expect(parts[2]?.text).toBe('Back pressure at B.');
  });

  it('formats a fence that is still being streamed', () => {
    // The closing fence has not arrived. Rendering the half-drawn diagram as
    // prose would make the arrows jump when it finally does.
    const parts = splitFences('The shape:\n```\nA --> B');
    expect(parts.map((part) => part.fenced)).toEqual([false, true]);
    expect(parts[1]?.text).toBe('A --> B');
  });

  it('drops the language tag rather than printing it', () => {
    const parts = splitFences('```mermaid\ngraph TD;\n```');
    expect(parts).toEqual([{ text: 'graph TD;\n', fenced: true }]);
  });
});

describe('isSuperseded', () => {
  it('recognises the backend cancellation wording', () => {
    expect(isSuperseded('superseded by a newer question')).toBe(true);
    expect(isSuperseded('Superseded by a newer question')).toBe(true);
  });

  it('leaves real failures as failures', () => {
    // These must still reach the reader as errors rather than being quietly
    // relabelled "replaced".
    expect(isSuperseded('invalid configuration: screen context authority changed')).toBe(false);
    expect(isSuperseded('provider unavailable')).toBe(false);
    expect(isSuperseded('run deadline exceeded')).toBe(false);
  });
});

describe('railTone', () => {
  it('gives the newest answer the brightest end of the ramp', () => {
    const newest = railTone(0, 4);
    const oldest = railTone(3, 4);
    expect(newest).not.toBe(oldest);
    // Hue walks cyan to violet, lightness falls. Both are what makes "the one
    // that just arrived" findable without counting down the rail.
    expect(hueOf(newest)).toBeLessThan(hueOf(oldest));
    expect(lightnessOf(newest)).toBeGreaterThan(lightnessOf(oldest));
  });

  it('is monotonic, so no two steps read as the same age', () => {
    const tones = [0, 1, 2, 3, 4, 5].map((back) => railTone(back, 6));
    const lightness = tones.map(lightnessOf);
    for (let index = 1; index < lightness.length; index += 1) {
      expect(lightness[index]).toBeLessThan(lightness[index - 1] as number);
    }
  });

  it('does not divide by zero for a single answer', () => {
    expect(() => railTone(0, 1)).not.toThrow();
    expect(hueOf(railTone(0, 1))).toBe(187);
  });

  it('clamps rather than running off the end of the ramp', () => {
    // A marker can outlive a trim of the stack for one render.
    expect(railTone(99, 3)).toBe(railTone(2, 3));
    expect(railTone(-1, 3)).toBe(railTone(0, 3));
  });
});

describe('scrollTargetFor', () => {
  it('centres an answer that fits', () => {
    // 100 tall in a 400 view: 150 of slack above and below.
    expect(scrollTargetFor(500, 100, 400)).toBe(350);
  });

  it('puts a long answer at the top instead of centring it', () => {
    // Centring something taller than the panel pushes its first line off the
    // top, which is exactly the line somebody jumped there to read.
    expect(scrollTargetFor(500, 900, 400)).toBe(488);
  });

  it('never scrolls above the start of the stack', () => {
    expect(scrollTargetFor(0, 100, 400)).toBe(0);
    expect(scrollTargetFor(10, 900, 400)).toBe(0);
  });
});

describe('the answer fold', () => {
  it('streams fragments into the block they belong to', () => {
    let blocks = open(1);
    blocks = onDelta(blocks, { version: 1, variant: 'original', text: 'Load shed ' });
    blocks = onDelta(blocks, { version: 1, variant: 'original', text: 'first.' });

    expect(blocks[0]?.text).toBe('Load shed first.');
  });

  it('never splices two overlapping answers into one paragraph', () => {
    // The failure this whole design exists to prevent: an interviewer asks
    // again before you have answered, and both answers stream at once.
    let blocks = open(1, 2);
    blocks = onDelta(blocks, { version: 1, variant: 'original', text: 'first answer' });
    blocks = onDelta(blocks, { version: 2, variant: 'original', text: 'second answer' });

    expect(blocks.map((block) => block.text)).toEqual(['first answer', 'second answer']);
  });

  it('does not mark an earlier answer superseded just because a newer one started', () => {
    // Answers run in parallel. Marking the earlier one abandoned while its
    // text was still arriving labelled a live answer as dead.
    let blocks = open(1);
    blocks = onDelta(blocks, { version: 1, variant: 'original', text: 'still writing' });
    blocks = onStarted(blocks, started(2));

    expect(blocks[0]?.superseded).toBe(false);
    expect(blocks[0]?.done).toBe(false);
  });

  it('marks superseded only from the backend wording on the error channel', () => {
    let blocks = open(1);
    blocks = onError(blocks, {
      version: 1,
      variant: 'original',
      message: 'superseded by a newer question',
    });

    expect(blocks[0]).toMatchObject({ superseded: true, error: null, done: true });
  });

  it('shows a real failure as a failure', () => {
    let blocks = open(1);
    blocks = onError(blocks, { version: 1, variant: 'original', message: 'provider unavailable' });

    expect(blocks[0]).toMatchObject({ superseded: false, error: 'provider unavailable' });
  });

  it('makes a run that failed before writing anything visible', () => {
    // A blank overlay reads as "still thinking", which is the worst possible
    // thing to believe while somebody waits for you to speak.
    const blocks = onError([], { version: 7, variant: 'original', message: 'no provider' });

    expect(blocks).toHaveLength(1);
    expect(blocks[0]).toMatchObject({ version: 7, done: true, error: 'no provider' });
  });

  it('clears superseded when the run turns out to have finished', () => {
    let blocks = open(1);
    blocks = onError(blocks, { version: 1, variant: 'original', message: 'superseded by' });
    blocks = onDone(blocks, { version: 1, variant: 'original', text: 'complete', totalMs: 900 });

    expect(blocks[0]).toMatchObject({ superseded: false, done: true, text: 'complete' });
  });

  it('replaces streamed fragments with the text the model stands behind', () => {
    let blocks = open(1);
    blocks = onDelta(blocks, { version: 1, variant: 'original', text: 'partial wor' });
    blocks = onDone(blocks, { version: 1, variant: 'original', text: 'partial words.', totalMs: 1 });

    expect(blocks[0]?.text).toBe('partial words.');
  });

  it('drops a fragment whose answer is not on screen', () => {
    const blocks = onDelta(open(1), { version: 99, variant: 'original', text: 'orphan' });
    expect(blocks).toHaveLength(1);
    expect(blocks[0]?.text).toBe('');
  });

  it('never lets a grounded start create a block', () => {
    const blocks = onStarted([], started(1, { variant: 'grounded' }));
    expect(blocks).toEqual([]);
  });

  it('keeps the two variants apart', () => {
    let blocks = open(1);
    blocks = onStarted(blocks, started(1, { variant: 'grounded', model: 'grounded-model' }));
    blocks = onDelta(blocks, { version: 1, variant: 'original', text: 'from memory' });
    blocks = onDelta(blocks, { version: 1, variant: 'grounded', text: 'from your notes' });

    expect(blocks[0]).toMatchObject({
      text: 'from memory',
      groundedText: 'from your notes',
      groundedModel: 'grounded-model',
    });
  });

  it('resets only the grounded half when a grounded run restarts', () => {
    let blocks = open(1);
    blocks = onDelta(blocks, { version: 1, variant: 'original', text: 'kept' });
    blocks = onStarted(blocks, started(1, { variant: 'grounded' }));

    expect(blocks[0]?.text).toBe('kept');
    expect(blocks[0]?.groundedText).toBe('');
  });

  it('replaces a block in place when its version restarts, keeping stack order', () => {
    let blocks = open(1, 2);
    blocks = onDelta(blocks, { version: 1, variant: 'original', text: 'stale' });
    blocks = onStarted(blocks, started(1, { question: 'asked again' }));

    expect(blocks.map((block) => block.version)).toEqual([1, 2]);
    expect(blocks[0]).toMatchObject({ text: '', question: 'asked again' });
  });

  it('keeps only the newest six answers', () => {
    const blocks = open(1, 2, 3, 4, 5, 6, 7, 8);
    expect(blocks).toHaveLength(6);
    expect(blocks.map((block) => block.version)).toEqual([3, 4, 5, 6, 7, 8]);
  });

  it('reports the fragment that first put something readable on screen', () => {
    const blocks = open(1);
    expect(isFirstVisibleText(blocks, { version: 1, variant: 'original', text: 'L' })).toBe(true);

    const written = onDelta(blocks, { version: 1, variant: 'original', text: 'L' });
    expect(isFirstVisibleText(written, { version: 1, variant: 'original', text: 'oad' })).toBe(
      false,
    );
  });

  it('does not count an empty fragment or a grounded one as first visible', () => {
    const blocks = open(1);
    expect(isFirstVisibleText(blocks, { version: 1, variant: 'original', text: '' })).toBe(false);
    expect(isFirstVisibleText(blocks, { version: 1, variant: 'grounded', text: 'x' })).toBe(false);
    expect(isFirstVisibleText(blocks, { version: 9, variant: 'original', text: 'x' })).toBe(false);
  });
});

function hueOf(tone: string): number {
  return Number(/hsl\((-?[\d.]+)/.exec(tone)?.[1]);
}

function lightnessOf(tone: string): number {
  return Number(/([\d.]+)% \//.exec(tone)?.[1]);
}

describe('the diagram that follows an answer', () => {
  const picture = {
    version: 1,
    kind: 'auth_flow',
    grammar: 'sequenceDiagram',
    mermaid: 'sequenceDiagram\n  Client->>API: POST /login',
  };

  it('attaches to the answer it was drawn from', () => {
    const blocks = onDiagram(open(1), picture);
    expect(blocks[0]?.diagram).toEqual({
      kind: 'auth_flow',
      grammar: 'sequenceDiagram',
      mermaid: 'sequenceDiagram\n  Client->>API: POST /login',
    });
  });

  it('starts absent, because most answers never get one', () => {
    expect(open(1)[0]?.diagram).toBeNull();
  });

  it('leaves every other answer alone', () => {
    const blocks = onDiagram(open(1, 2, 3), { ...picture, version: 2 });
    expect(blocks.map((block) => block.diagram !== null)).toEqual([false, true, false]);
  });

  it('is dropped when its answer is no longer on screen', () => {
    // Rule 9. The diagram outlives the answer's own stream, so by the time it
    // lands the reader may be looking at a different question - and a picture
    // of the previous system reads as an answer to the current one.
    const blocks = open(1);
    expect(onDiagram(blocks, { ...picture, version: 99 })).toBe(blocks);
  });

  it('never creates a block of its own', () => {
    expect(onDiagram([], picture)).toEqual([]);
  });

  it('treats an empty source as no diagram rather than an empty frame', () => {
    expect(onDiagram(open(1), { ...picture, mermaid: '   \n ' })[0]?.diagram).toBeNull();
  });

  it('is lost when the same version starts again', () => {
    // A restarted version is a different answer in the same slot, and the old
    // picture was of what the old one said.
    const withPicture = onDiagram(open(1), picture);
    expect(onStarted(withPicture, started(1))[0]?.diagram).toBeNull();
  });

  it('survives the answer completing, which is when it usually arrives', () => {
    const blocks = onDiagram(open(1), picture);
    const done = onDone(blocks, {
      version: 1,
      variant: 'original',
      text: 'The login flow goes through the gateway.',
      totalMs: 900,
    });
    expect(done[0]?.diagram?.kind).toBe('auth_flow');
  });
});
