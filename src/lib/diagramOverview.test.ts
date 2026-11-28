import { describe, expect, it } from 'vitest';

import {
  onDiagram,
  onDone,
  onError,
  onStarted,
  type AnswerBlock,
  type DiagramInput,
  type StartedInput,
} from '@mirror/protocol';

import { createSvgCache } from './diagramCache';
import {
  diagramKey,
  isExpanded,
  latestOverview,
  overviewEntries,
  pruneChoices,
  shownDiagram,
  toggleExpanded,
} from './diagramOverview';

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

function diagram(version: number, source = `flowchart LR\n  A${version} --> B`): DiagramInput {
  return { version, kind: 'system_architecture', grammar: 'flowchart', mermaid: source };
}

function open(...versions: number[]): AnswerBlock[] {
  return versions.reduce<AnswerBlock[]>((blocks, version) => onStarted(blocks, started(version)), []);
}

describe('which block a diagram is shown in', () => {
  it('attaches to the block with the same version, not the newest', () => {
    let blocks = open(1, 2, 3);
    blocks = onDiagram(blocks, diagram(2));
    const entries = overviewEntries(blocks);
    expect(entries).toHaveLength(1);
    expect(entries[0]).toMatchObject({ version: 2, index: 1, number: 2, question: 'question 2' });
    expect(shownDiagram(blocks[1]!)?.mermaid).toContain('A2');
    expect(shownDiagram(blocks[2]!)).toBeNull();
  });

  it('shows nothing for a diagram whose version is not on screen', () => {
    const blocks = onDiagram(open(1, 2), diagram(9));
    expect(overviewEntries(blocks)).toEqual([]);
    expect(latestOverview(blocks)).toBeNull();
  });

  it('hides the diagram of an answer that was cut off by a newer question', () => {
    let blocks = onDiagram(open(1, 2), diagram(1));
    blocks = onError(blocks, { version: 1, variant: 'original', message: 'superseded by a newer question' });
    expect(blocks[0]!.superseded).toBe(true);
    expect(shownDiagram(blocks[0]!)).toBeNull();
    expect(overviewEntries(blocks)).toEqual([]);
  });

  it('shows it again once that run completes after all', () => {
    let blocks = onDiagram(open(1), diagram(1));
    blocks = onError(blocks, { version: 1, variant: 'original', message: 'superseded by a newer question' });
    blocks = onDone(blocks, { version: 1, variant: 'original', text: 'done', totalMs: 10 });
    expect(overviewEntries(blocks).map((entry) => entry.version)).toEqual([1]);
  });

  it('hides the diagram of a failed answer', () => {
    let blocks = onDiagram(open(1), diagram(1));
    blocks = onError(blocks, { version: 1, variant: 'original', message: 'model unavailable' });
    expect(shownDiagram(blocks[0]!)).toBeNull();
  });
});

describe('the overview', () => {
  it('holds the latest diagram, by stack position', () => {
    let blocks = open(1, 2, 3);
    blocks = onDiagram(blocks, diagram(3));
    blocks = onDiagram(blocks, diagram(1));
    expect(latestOverview(blocks)?.version).toBe(3);
    expect(overviewEntries(blocks).map((entry) => entry.version)).toEqual([1, 3]);
  });

  it('keeps the previous diagram while a later question streams without one', () => {
    let blocks = onDiagram(open(1), diagram(1));
    blocks = onStarted(blocks, started(2));
    expect(latestOverview(blocks)?.version).toBe(1);
  });

  it('moves to a newer diagram as soon as it arrives', () => {
    let blocks = onDiagram(open(1, 2), diagram(1));
    blocks = onDiagram(blocks, diagram(2));
    expect(latestOverview(blocks)?.version).toBe(2);
  });

  it('forgets diagrams whose blocks were trimmed off the stack', () => {
    let blocks = onDiagram(open(1), diagram(1));
    for (let version = 2; version <= 7; version += 1) blocks = onStarted(blocks, started(version));
    expect(latestOverview(blocks)).toBeNull();
  });
});

describe('replacing a block under the same version', () => {
  it('clears its diagram, so the overview falls back to an earlier one', () => {
    let blocks = onDiagram(open(1, 2), diagram(1));
    blocks = onDiagram(blocks, diagram(2));
    blocks = onStarted(blocks, started(2, { question: 'asked again' }));
    expect(shownDiagram(blocks[1]!)).toBeNull();
    expect(latestOverview(blocks)?.version).toBe(1);
  });

  it('keeps the diagram through a grounded start for the same version', () => {
    let blocks = onDiagram(open(1), diagram(1));
    blocks = onStarted(blocks, started(1, { variant: 'grounded' }));
    expect(latestOverview(blocks)?.version).toBe(1);
  });

  it('gives a new diagram for the restarted version a new identity', () => {
    let blocks = onDiagram(open(1), diagram(1, 'flowchart LR\n  Old --> X'));
    const before = latestOverview(blocks)!.key;
    blocks = onStarted(blocks, started(1));
    blocks = onDiagram(blocks, diagram(1, 'flowchart LR\n  New --> Y'));
    const after = latestOverview(blocks)!.key;
    expect(after).not.toBe(before);
    expect(diagramKey(1, blocks[0]!.diagram!)).toBe(after);
  });
});

describe('the full view under a question', () => {
  it('is open by default for the latest diagram only', () => {
    const choices = new Map<string, boolean>();
    expect(isExpanded(choices, 'a', 'a')).toBe(true);
    expect(isExpanded(choices, 'b', 'a')).toBe(false);
    expect(isExpanded(choices, 'b', null)).toBe(false);
  });

  it('follows the reader once they toggle it, latest or not', () => {
    let choices = toggleExpanded(new Map(), 'a', 'a');
    expect(isExpanded(choices, 'a', 'a')).toBe(false);
    choices = toggleExpanded(choices, 'b', 'a');
    expect(isExpanded(choices, 'b', 'a')).toBe(true);
    // A newer diagram arriving does not close what the reader opened.
    expect(isExpanded(choices, 'b', 'c')).toBe(true);
    expect(isExpanded(choices, 'a', 'c')).toBe(false);
  });

  it('forgets choices for pictures that left the screen', () => {
    let blocks = onDiagram(open(1, 2), diagram(1));
    blocks = onDiagram(blocks, diagram(2));
    const [first, second] = overviewEntries(blocks);
    let choices = toggleExpanded(new Map(), first!.key, second!.key);
    choices = toggleExpanded(choices, second!.key, second!.key);

    expect(pruneChoices(choices, blocks)).toBe(choices);

    blocks = onStarted(blocks, started(2));
    const pruned = pruneChoices(choices, blocks);
    expect([...pruned.keys()]).toEqual([first!.key]);
  });
});

describe('the rendered SVG cache', () => {
  it('renders each picture once, however many views ask', async () => {
    const calls: string[] = [];
    const cache = createSvgCache(async (source) => {
      calls.push(source);
      return `<svg>${source}</svg>`;
    });

    const [thumb, full] = await Promise.all([cache.get('k1', 'A'), cache.get('k1', 'A')]);
    await cache.get('k1', 'A');
    expect(thumb).toBe('<svg>A</svg>');
    expect(full).toBe(thumb);
    expect(calls).toEqual(['A']);
    expect(cache.peek('k1')).toEqual({ ok: true, svg: '<svg>A</svg>' });
  });

  it('remembers a failure instead of re-parsing it', async () => {
    let calls = 0;
    const cache = createSvgCache(async () => {
      calls += 1;
      throw new Error('bad source');
    });
    await expect(cache.get('bad', 'x')).rejects.toThrow('bad source');
    await expect(cache.get('bad', 'x')).rejects.toThrow('bad source');
    expect(calls).toBe(1);
    expect(cache.peek('bad')).toEqual({ ok: false });
  });

  it('reports nothing while a render is still running', () => {
    const cache = createSvgCache(() => new Promise<string>(() => {}));
    void cache.get('slow', 'x');
    expect(cache.peek('slow')).toBeUndefined();
    expect(cache.peek('unknown')).toBeUndefined();
  });

  it('drops the oldest pictures past its limit', async () => {
    const cache = createSvgCache(async (source) => source, 2);
    await cache.get('a', 'a');
    await cache.get('b', 'b');
    await cache.get('c', 'c');
    expect(cache.size).toBe(2);
    expect(cache.peek('a')).toBeUndefined();
    expect(cache.peek('c')).toEqual({ ok: true, svg: 'c' });
  });
});
