/**
 * The walk through a diagram, under it: two to five short steps that name the
 * diagram's own boxes, so the picture explains itself while it is talked
 * through (spec §4). Plain text only; nothing here is rendered as markup.
 */

import type { JSX } from 'react';

export function DiagramSteps({ steps }: { steps: readonly string[] | undefined }): JSX.Element | null {
  const shown = (steps ?? []).filter((step) => step.trim() !== '');
  if (shown.length === 0) return null;
  return (
    <ol className="diagram-steps" aria-label="How the diagram works">
      {shown.map((step, index) => (
        <li key={`${index}-${step}`}>{step}</li>
      ))}
    </ol>
  );
}
