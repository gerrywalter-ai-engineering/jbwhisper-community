/**
 * The answer stack, as a fold over answer events.
 *
 * Lifted out of `src/windows/Answer.tsx` so the Android mirror runs the same
 * code. The lifecycle has asymmetries that are easy to reimplement wrongly, and
 * getting one wrong means splicing two answers into one paragraph while
 * somebody reads it aloud. Stated once, here:
 *
 * 1. A block is keyed by `version`. There is at most one block per version.
 * 2. `started`/`original` for a known version replaces the block wholesale.
 * 3. `started`/`grounded` for an unknown version is dropped. Grounded never
 *    creates a block.
 * 4. `delta` for an unknown version is dropped, in both variants.
 * 5. `error`/`original` for an unknown version **creates** a terminal failed
 *    block — a blank overlay reads as "still thinking", which is the worst
 *    thing to believe while somebody waits for you to speak.
 * 6. `superseded` is set only by an error whose message says so. A new answer
 *    starting never marks an older one superseded: answers run in parallel, and
 *    marking one abandoned while its text was still arriving was a real bug.
 * 7. `done`/`original` clears `superseded` — a run that completed was not cut
 *    off, whatever arrived before.
 * 8. The stack keeps the newest `KEPT` blocks.
 * 9. `diagram` for an unknown version is dropped, like a delta. A diagram
 *    never creates a block, and a restarted version loses the one it had —
 *    the picture belongs to the answer it was drawn from, not to the slot.
 */

import {
  isSuperseded,
  type AnswerMode,
  type AnswerVariant,
} from './domain.ts';

/**
 * How many answers stay on screen.
 *
 * Enough to cover a burst of questions from a panel; few enough that the
 * scrollback is something you can glance through rather than a transcript.
 */
export const KEPT = 6;

/** Which halves of an answer the reader currently wants. */
export type AnswerView = AnswerVariant | 'both';

/**
 * A picture of what the answer described.
 *
 * Drawn after the answer finished streaming, by a second model call that was
 * free to decline — so most blocks never get one, and its absence is the
 * normal case rather than a failure.
 */
export interface AnswerDiagram {
  /** The catalogue name, e.g. `auth_flow`. Shown as the caption. */
  kind: string;
  /** The Mermaid grammar, e.g. `sequenceDiagram`. Sent rather than derived. */
  grammar: string;
  /** Mermaid source, already validated by the backend. */
  mermaid: string;
}

export interface AnswerBlock {
  version: number;
  question: string;
  /** `null` when the run failed before it ever announced a mode. */
  answerMode: AnswerMode | null;
  /** Empty on the mirror: the model id is stripped on the wire. */
  model: string;
  grounded: boolean;
  text: string;
  done: boolean;
  /** `null` on the mirror: timings are stripped on the wire. */
  totalMs: number | null;
  /** Set when a newer answer cut this one off before it finished. */
  superseded: boolean;
  error: string | null;
  groundedText: string;
  groundedDone: boolean;
  groundedModel: string;
  groundedTotalMs: number | null;
  groundedError: string | null;
  view: AnswerView;
  /** `null` until a diagram arrives, which for most answers is never. */
  diagram: AnswerDiagram | null;
}

export interface StartedInput {
  version: number;
  variant: AnswerVariant;
  question: string;
  answerMode: AnswerMode;
  grounded: boolean;
  /** `''` on the mirror. */
  model: string;
}

export interface DeltaInput {
  version: number;
  variant: AnswerVariant;
  text: string;
}

export interface DoneInput {
  version: number;
  variant: AnswerVariant;
  text: string;
  /** `null` on the mirror. */
  totalMs: number | null;
}

export interface ErrorInput {
  version: number;
  variant: AnswerVariant;
  message: string;
}

export interface DiagramInput {
  version: number;
  kind: string;
  grammar: string;
  mermaid: string;
}

function blank(version: number): AnswerBlock {
  return {
    version,
    question: '',
    answerMode: null,
    model: '',
    grounded: false,
    text: '',
    done: false,
    totalMs: null,
    superseded: false,
    error: null,
    groundedText: '',
    groundedDone: false,
    groundedModel: '',
    groundedTotalMs: null,
    groundedError: null,
    view: 'original',
    diagram: null,
  };
}

// --- transitions ----------------------------------------------------------------

export function onStarted(blocks: AnswerBlock[], started: StartedInput): AnswerBlock[] {
  const existing = blocks.findIndex((block) => block.version === started.version);

  if (started.variant === 'grounded') {
    // Rule 3: grounded never creates a block.
    if (existing < 0) return blocks;
    return blocks.map((block) =>
      block.version === started.version
        ? {
            ...block,
            grounded: started.grounded,
            groundedText: '',
            groundedDone: false,
            groundedModel: started.model,
            groundedTotalMs: null,
            groundedError: null,
          }
        : block,
    );
  }

  const fresh: AnswerBlock = {
    ...blank(started.version),
    question: started.question,
    answerMode: started.answerMode,
    model: started.model,
    grounded: started.grounded,
  };

  // Rule 2: replace in place, keeping position in the stack.
  if (existing >= 0) {
    const replaced = [...blocks];
    replaced[existing] = fresh;
    return replaced;
  }
  return [...blocks, fresh].slice(-KEPT);
}

/**
 * Is this the fragment that first put something readable on screen?
 *
 * The backend knows when it emitted an answer; only the window knows when there
 * was finally something to read. The desktop reports that back as a latency
 * measurement, so the check is exposed rather than buried in the fold — the
 * reducer itself stays pure.
 */
export function isFirstVisibleText(
  blocks: AnswerBlock[],
  delta: DeltaInput,
): boolean {
  if (delta.variant !== 'original' || delta.text === '') return false;
  const target = blocks.find((block) => block.version === delta.version);
  return target !== undefined && target.text === '';
}

export function onDelta(blocks: AnswerBlock[], delta: DeltaInput): AnswerBlock[] {
  // Rule 4: a fragment whose answer is not on screen belongs to nothing here.
  if (!blocks.some((block) => block.version === delta.version)) return blocks;

  return blocks.map((block) =>
    block.version === delta.version
      ? delta.variant === 'grounded'
        ? { ...block, groundedText: block.groundedText + delta.text }
        : { ...block, text: block.text + delta.text }
      : block,
  );
}

export function onDone(blocks: AnswerBlock[], done: DoneInput): AnswerBlock[] {
  return blocks.map((block) =>
    block.version === done.version
      ? done.variant === 'grounded'
        ? {
            ...block,
            groundedText: done.text,
            groundedDone: true,
            groundedTotalMs: done.totalMs,
            groundedError: null,
          }
        : // The completed text rather than the accumulated fragments: it is
          // what the model stands behind.
          {
            ...block,
            text: done.text,
            done: true,
            superseded: false,
            totalMs: done.totalMs,
          }
      : block,
  );
}

export function onError(blocks: AnswerBlock[], failure: ErrorInput): AnswerBlock[] {
  const known = blocks.some((block) => block.version === failure.version);

  if (failure.variant === 'grounded') {
    if (!known) return blocks;
    return blocks.map((block) =>
      block.version === failure.version
        ? { ...block, groundedDone: true, groundedError: failure.message }
        : block,
    );
  }

  // Rule 5: a run that failed before it ever wrote anything still has to be
  // visible.
  if (!known) {
    const failed: AnswerBlock = {
      ...blank(failure.version),
      done: true,
      error: failure.message,
    };
    return [...blocks, failed].slice(-KEPT);
  }

  return blocks.map((block) =>
    block.version === failure.version
      ? {
          ...block,
          done: true,
          // Rule 6. A run cut off by a newer question is not a failure to
          // apologise for — it is text that stopped arriving, and the reader
          // needs to know the difference between that and one that finished.
          ...(isSuperseded(failure.message)
            ? { superseded: true }
            : { error: failure.message }),
        }
      : block,
  );
}

/**
 * Attach a diagram to the answer it was drawn from.
 *
 * Rule 9. The version check is the whole point: the diagram is produced by a
 * call that outlives the answer's own stream, so by the time it lands the
 * reader may be looking at a different question. Dropping it is right — a
 * diagram of the previous system sitting under the current answer reads as an
 * answer to what is on screen now.
 *
 * An empty source is treated as no diagram rather than an empty frame, so a
 * backend that ever sends one cannot produce a caption over blank space.
 */
export function onDiagram(blocks: AnswerBlock[], diagram: DiagramInput): AnswerBlock[] {
  if (diagram.mermaid.trim() === '') return blocks;
  if (!blocks.some((block) => block.version === diagram.version)) return blocks;

  return blocks.map((block) =>
    block.version === diagram.version
      ? {
          ...block,
          diagram: {
            kind: diagram.kind,
            grammar: diagram.grammar,
            mermaid: diagram.mermaid,
          },
        }
      : block,
  );
}

export function setView(
  blocks: AnswerBlock[],
  version: number,
  view: AnswerView,
): AnswerBlock[] {
  return blocks.map((block) => (block.version === version ? { ...block, view } : block));
}

// --- presentation ---------------------------------------------------------------

export interface AnswerPart {
  text: string;
  fenced: boolean;
}

/**
 * Split an answer into spoken prose and fenced blocks.
 *
 * A diagram is the one thing in an answer whose *shape* is the meaning, and
 * proportional text destroys it: the arrows stop lining up with the boxes. So
 * fenced blocks are drawn monospaced and the prose around them is left alone.
 *
 * Written to survive streaming, where the closing fence has not arrived yet.
 * An unterminated fence renders as a diagram immediately rather than sitting as
 * raw backticks until the answer finishes.
 */
export function splitFences(text: string): AnswerPart[] {
  const parts: AnswerPart[] = [];
  const fence = /```[^\n]*\n?/g;
  let index = 0;
  let open = false;
  let match = fence.exec(text);

  while (match) {
    const chunk = text.slice(index, match.index);
    if (chunk) parts.push({ text: chunk, fenced: open });
    open = !open;
    index = match.index + match[0].length;
    match = fence.exec(text);
  }
  const rest = text.slice(index);
  // A still-open fence keeps its formatting: mid-stream, that is a diagram
  // being drawn, not prose.
  if (rest) parts.push({ text: rest, fenced: open });
  return parts;
}

/**
 * The colour of one marker on the rail, by how far back it is.
 *
 * Recency is the only thing worth encoding here, and it has to be readable at
 * eight pixels while somebody is mid-sentence — so it is one continuous ramp
 * rather than a legend to learn. The newest answer is bright cyan; each older
 * one steps toward violet and dims. Position on the rail already gives order;
 * the colour is what makes "the one that just arrived" findable without
 * counting.
 *
 * State overrides it in the markup: a failure is red and a cut-off answer amber
 * wherever they sit, because those are not degrees of old.
 */
export function railTone(fromNewest: number, total: number): string {
  const steps = Math.max(1, total - 1);
  const distance = Math.min(1, Math.max(0, fromNewest) / steps);
  const hue = 187 + distance * 74;
  const lightness = 63 - distance * 21;
  const alpha = 1 - distance * 0.4;
  return `hsl(${hue} 85% ${lightness}% / ${alpha.toFixed(3)})`;
}

/**
 * Where to scroll so an answer is being read from its first line.
 *
 * "Centred" is the right answer only while the answer fits: centring one taller
 * than the panel puts its opening line above the top edge, which is precisely
 * the line somebody jumped there to read. So a long answer is aligned near the
 * top instead, and only a short one is centred.
 *
 * Pure, and separated from the DOM, because the arithmetic is the part that is
 * wrong in a way nobody notices — it just lands slightly off and feels broken.
 */
export function scrollTargetFor(
  entryTop: number,
  entryHeight: number,
  viewHeight: number,
  topMargin = 12,
): number {
  const fits = entryHeight <= viewHeight - topMargin;
  const offset = fits ? (viewHeight - entryHeight) / 2 : topMargin;
  return Math.max(0, entryTop - offset);
}
