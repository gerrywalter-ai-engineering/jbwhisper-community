/**
 * Where the interview is being answered, as one glyph in the header.
 *
 * A chip, because that is what local inference is: the model is running on
 * silicon in this machine rather than in somebody else's building. The metaphor
 * does the work a word would otherwise have to, which is why this can be an
 * icon at all.
 *
 * # Why there is no border
 *
 * The header already carries bordered pills for the version and the build
 * profile, and a third one would read as another label rather than as a state.
 * A status light is not a label: it is a thing you glance at, and glanceability
 * comes from colour and shape, not from a box drawn around it.
 *
 * # Why colour is not the only signal
 *
 * Connected fills the chip and lights a dot; disconnected leaves it outlined
 * and dims the dot. That is a difference in *shape* as well as in hue, so it
 * survives a colour-blind reader and a bad monitor — which matters more than
 * usual here, because the question it answers is whether interview content is
 * leaving the machine.
 */

import type { JSX } from 'react';

import { anyLocalReady, type LocalProviderStatus } from '../lib/types';

export interface LocalLampProps {
  statuses: readonly LocalProviderStatus[];
}

export function LocalLamp({ statuses }: LocalLampProps): JSX.Element | null {
  // Nothing probed yet. An icon that appears a beat after launch is better
  // than one that says "disconnected" until the first poll answers.
  if (statuses.length === 0) return null;

  const ready = anyLocalReady(statuses);
  const connected = statuses.filter((status) => status.state === 'ready' && status.entitled);

  // The tooltip carries what the icon cannot. One line per runtime, using the
  // sentence the backend already wrote — including the command that starts it.
  const detail = statuses.map((status) => `${status.label}: ${status.message}`).join('\n');
  const summary = ready
    ? `Answering locally — ${connected.map((status) => status.label).join(', ')}`
    : 'No local model. Answers go to a hosted provider.';

  return (
    <span
      className={`local-lamp ${ready ? 'local-lamp--on' : ''}`}
      role="img"
      aria-label={summary}
      title={`${summary}\n\n${detail}`}
    >
      <svg viewBox="0 0 24 24" aria-hidden="true" focusable="false">
        {/* The die. Filled when a local model is answering, outlined when not —
            a shape difference, so this does not rely on colour alone. */}
        <rect
          x="7"
          y="7"
          width="10"
          height="10"
          rx="2.5"
          fill={ready ? 'currentColor' : 'none'}
          stroke="currentColor"
          strokeWidth="1.6"
        />
        {/* Pins. Four a side, which is enough to read as a chip at 16px and
            few enough not to turn into a smudge. */}
        <g stroke="currentColor" strokeWidth="1.6" strokeLinecap="round">
          <path d="M10 4v3M14 4v3M10 17v3M14 17v3" />
          <path d="M4 10h3M4 14h3M17 10h3M17 14h3" />
        </g>
      </svg>
    </span>
  );
}
