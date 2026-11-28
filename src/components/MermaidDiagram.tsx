/**
 * Draws the diagram the backend decided an answer was describing.
 *
 * Three things about this are deliberate.
 *
 * **Mermaid is loaded on first use, never at startup.** It is by a wide margin
 * the largest dependency in this application, and the answer overlay's whole
 * job is to put the first clause of an answer on screen quickly. Most answers
 * have no diagram, so most sessions must never pay for the parser at all — the
 * dynamic `import()` is what keeps that promise, and it is why this component
 * exists as its own file rather than as a function inside the overlay.
 *
 * **A diagram that fails to draw falls back to its source.** Mermaid source is
 * readable: `A --> B` says what it means. Showing it beats showing an error
 * box, and beats showing nothing at all, in a window somebody is reading aloud
 * from during an interview.
 *
 * **The source is not trusted.** It was written by a model. The backend's
 * `diagram::sanitise` already refused `click` bindings, `%%{init:}%%`
 * directives and raw HTML, and `securityLevel: 'strict'` here is the second
 * lock on the same door: it is what makes Mermaid sanitise its own output and
 * refuse to bind interaction handlers, so a source that somehow reached this
 * point still cannot execute anything.
 */

import { useEffect, useRef, useState, type JSX } from 'react';
// Type-only, so this import contributes nothing to the bundle. The
// implementation arrives through the dynamic import below.
import type { Mermaid } from 'mermaid';

import { diagramLabel, type AnswerDiagram } from '@mirror/protocol';

import { createSvgCache } from '../lib/diagramCache';
import { diagramKey } from '../lib/diagramOverview';

/** Loaded once per window, on the first answer that actually has a diagram. */
let mermaidReady: Promise<Mermaid> | null = null;

function loadMermaid(): Promise<Mermaid> {
  mermaidReady ??= import('mermaid').then(({ default: mermaid }) => {
    mermaid.initialize({
      startOnLoad: false,
      // The renderer's own protection against model-written source. Never
      // relax this: `loose` is what lets a `click` directive run a callback.
      securityLevel: 'strict',
      theme: 'dark',
      // The overlay sits on a dark translucent panel over somebody's screen
      // share, so the diagram has to read against that rather than against a
      // white page.
      themeVariables: {
        background: 'transparent',
        primaryColor: 'rgba(40, 38, 35, 0.9)',
        primaryTextColor: '#f6f5f3',
        primaryBorderColor: '#ff7a63',
        lineColor: '#b5b2ab',
        secondaryColor: 'rgba(58, 55, 51, 0.9)',
        tertiaryColor: 'rgba(18, 18, 17, 0.9)',
        fontSize: '13px',
      },
      flowchart: { htmlLabels: false, useMaxWidth: true },
      sequence: { useMaxWidth: true },
    });
    return mermaid;
  });
  return mermaidReady;
}

/**
 * A unique element id per render.
 *
 * Mermaid uses the id for the SVG's internal markers and clip paths, which are
 * referenced by URL. Two diagrams sharing an id in one document means the
 * second one's arrowheads resolve against the first one's definitions, and the
 * arrows silently lose their heads.
 */
let sequence = 0;

/**
 * One render per diagram, shared by the thumbnail, the full view and the
 * overview strip. Every copy on screen is the same SVG string, so the internal
 * `url(#…)` references of the second and third copy resolve to the first one's
 * identical definitions — which is why copies are only ever mounted while
 * visible, never parked under `display: none`.
 */
const svgCache = createSvgCache(async (source) => {
  const mermaid = await loadMermaid();
  // `parse` first, so a malformed diagram is a clean fallback rather than
  // a half-built SVG and a console full of Mermaid internals.
  await mermaid.parse(source);
  const rendered = await mermaid.render(`answer-diagram-${(sequence += 1)}`, source);
  return rendered.svg;
});

type SvgState = { status: 'pending' } | { status: 'ready'; svg: string } | { status: 'failed' };

function fromCache(key: string): SvgState {
  const known = svgCache.peek(key);
  if (!known) return { status: 'pending' };
  return known.ok ? { status: 'ready', svg: known.svg } : { status: 'failed' };
}

function useDiagramSvg(version: number, diagram: AnswerDiagram): SvgState {
  const key = diagramKey(version, diagram);
  const [state, setState] = useState<{ key: string; value: SvgState }>(() => ({
    key,
    value: fromCache(key),
  }));
  // Guards the async render against a diagram that changed, or an overlay that
  // closed, while Mermaid was still parsing.
  const current = useRef(0);

  useEffect(() => {
    const generation = ++current.current;
    const cached = fromCache(key);
    setState((previous) =>
      previous.key === key && previous.value.status === cached.status
        ? previous
        : { key, value: cached },
    );
    if (cached.status !== 'pending') return;

    svgCache.get(key, diagram.mermaid).then(
      (svg) => {
        if (generation !== current.current) return;
        setState({ key, value: { status: 'ready', svg } });
      },
      () => {
        if (generation !== current.current) return;
        // Not logged as an error: a model wrote source Mermaid did not like,
        // which is an expected outcome, and the source is shown instead.
        setState({ key, value: { status: 'failed' } });
      },
    );

    return () => {
      current.current += 1;
    };
  }, [key, diagram.mermaid]);

  // A key change is visible before the effect runs; never show the previous
  // picture under the new key for that one frame.
  return state.key === key ? state.value : fromCache(key);
}

/** The full picture, with its caption. Falls back to the readable source. */
export function MermaidDiagram({
  version,
  diagram,
}: {
  version: number;
  diagram: AnswerDiagram;
}): JSX.Element {
  const state = useDiagramSvg(version, diagram);
  const svg = state.status === 'ready' ? state.svg : null;
  const failed = state.status === 'failed';

  return (
    <figure className="answer__figure">
      <figcaption className="answer__figure-caption">{diagramLabel(diagram.kind)}</figcaption>
      {svg && !failed ? (
        <div
          className="answer__figure-svg"
          role="img"
          aria-label={`${diagramLabel(diagram.kind)} diagram`}
          // Mermaid's own output, sanitised by it under `securityLevel: 'strict'`.
          dangerouslySetInnerHTML={{ __html: svg }}
        />
      ) : (
        // Both the "still parsing" and the "would not parse" state. Mermaid
        // source is readable prose about a structure, so there is no reason to
        // show a spinner first and the text only on failure.
        <pre className="answer__diagram">{diagram.mermaid}</pre>
      )}
    </figure>
  );
}

/**
 * The same picture, scaled to fit a small box: the thumbnail in a question
 * field (`small`) or the overview strip (`large`). Reuses the full view's render.
 *
 * No source fallback here — a few lines of Mermaid squeezed into 70 pixels is
 * noise. The kind's name stands in while it renders, or if it never does; the
 * full view still shows the source.
 */
export function DiagramThumbnail({
  version,
  diagram,
  size,
}: {
  version: number;
  diagram: AnswerDiagram;
  size: 'small' | 'large';
}): JSX.Element {
  const state = useDiagramSvg(version, diagram);
  const label = diagramLabel(diagram.kind);
  const className = `answer__thumb answer__thumb--${size}`;

  if (state.status !== 'ready') {
    return (
      <span className={`${className} answer__thumb--text`} aria-hidden="true">
        {state.status === 'failed' ? label : `${label}…`}
      </span>
    );
  }

  return (
    <span
      className={className}
      aria-hidden="true"
      // Mermaid's own output, sanitised by it under `securityLevel: 'strict'`.
      dangerouslySetInnerHTML={{ __html: state.svg }}
    />
  );
}
