/**
 * Which diagrams the answer window shows, and where.
 *
 * Each answer block can carry one diagram. The window shows it in three places:
 * a thumbnail in the block's question field, the full picture under that
 * question when expanded, and the overview strip pinned above the stack, which
 * always holds the newest diagram of the conversation so the architecture stays
 * in view while later questions stream underneath.
 *
 * Pure and separated from the component so the rules are testable:
 *
 * 1. A diagram is shown only for a block that is still a real answer: not a
 *    failure, and not one cut off by a newer question. A picture under a
 *    sentence that stopped mid-word reads as the answer to it.
 * 2. Attachment by version is the reducer's job (`onDiagram`); a block that was
 *    restarted under the same version has already lost its diagram there. The
 *    key below includes the source as well, so a new diagram for the same
 *    version is a new picture — it renders fresh and starts collapsed or
 *    expanded by the default rule, not by what the old one was set to.
 * 3. The overview's "latest" is the newest block (by stack position) that has a
 *    shown diagram — not the newest block. A later question that is still
 *    streaming, or got no diagram at all, does not blank the overview.
 * 4. The full view under a question is open by default only for the latest
 *    diagram; every other one is a thumbnail until the reader opens it. An
 *    explicit choice by the reader wins either way, and outlives the diagram
 *    becoming or ceasing to be the latest.
 */

import type { AnswerBlock, AnswerDiagram } from '@mirror/protocol';

export interface OverviewEntry {
  /** The answer block's version. */
  version: number;
  /** Position in the answer stack — what the navigation jumps to. */
  index: number;
  /** 1-based, matching the rail's marker numbers. */
  number: number;
  question: string;
  diagram: AnswerDiagram;
  /** Identity of this picture: one render, one expand state. */
  key: string;
}

/** The diagram a block shows, or `null` (rule 1). */
export function shownDiagram(block: AnswerBlock): AnswerDiagram | null {
  if (!block.diagram || block.error || block.superseded) return null;
  return block.diagram;
}

/**
 * The identity of one rendered picture (rule 2).
 *
 * Version alone is not enough: a restarted version can later get a different
 * diagram, and serving it the previous SVG would show the old system under the
 * new answer.
 */
export function diagramKey(version: number, diagram: AnswerDiagram): string {
  return `${version}\u0000${diagram.grammar}\u0000${diagram.mermaid}`;
}

/** Every shown diagram, in stack order (oldest first). */
export function overviewEntries(blocks: readonly AnswerBlock[]): OverviewEntry[] {
  const entries: OverviewEntry[] = [];
  blocks.forEach((block, index) => {
    const diagram = shownDiagram(block);
    if (!diagram) return;
    entries.push({
      version: block.version,
      index,
      number: index + 1,
      question: block.question,
      diagram,
      key: diagramKey(block.version, diagram),
    });
  });
  return entries;
}

/** The diagram the overview strip holds (rule 3). */
export function latestOverview(blocks: readonly AnswerBlock[]): OverviewEntry | null {
  return overviewEntries(blocks).at(-1) ?? null;
}

/**
 * The reader's explicit open/closed choices, by diagram key. Absent means "use
 * the default" (rule 4).
 */
export type ExpandChoices = ReadonlyMap<string, boolean>;

export function isExpanded(
  choices: ExpandChoices,
  key: string,
  latestKey: string | null,
): boolean {
  return choices.get(key) ?? key === latestKey;
}

export function toggleExpanded(
  choices: ExpandChoices,
  key: string,
  latestKey: string | null,
): Map<string, boolean> {
  const next = new Map(choices);
  next.set(key, !isExpanded(choices, key, latestKey));
  return next;
}

/**
 * Forget choices for pictures no longer on screen, so the map cannot grow for
 * the length of an interview. Returns the same instance when nothing changed,
 * so a React state update with it is a no-op.
 */
export function pruneChoices(
  choices: ExpandChoices,
  blocks: readonly AnswerBlock[],
): ExpandChoices {
  if (choices.size === 0) return choices;
  const live = new Set(overviewEntries(blocks).map((entry) => entry.key));
  let stale = false;
  for (const key of choices.keys()) {
    if (!live.has(key)) {
      stale = true;
      break;
    }
  }
  if (!stale) return choices;
  const next = new Map<string, boolean>();
  for (const [key, open] of choices) {
    if (live.has(key)) next.set(key, open);
  }
  return next;
}
