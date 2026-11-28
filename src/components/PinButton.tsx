/**
 * Park an overlay against the top edge of the screen, centred.
 *
 * The position you want while screen-sharing or looking past the overlay at a
 * call. Pressing it again, or dragging the window anywhere, releases it — the
 * pin is a shortcut to a position, not a mode the window is stuck in, so there
 * is no state here that can disagree with where the window actually is.
 */
import { useCallback, useEffect, useState, type JSX } from 'react';

import { api } from '../lib/ipc';
import type { OverlayKind } from '../lib/types';

interface PinButtonProps {
  overlay: OverlayKind;
}

export function PinButton({ overlay }: PinButtonProps): JSX.Element {
  const [pinned, setPinned] = useState(false);

  const toggle = useCallback(() => {
    if (pinned) {
      // Releasing is just ceasing to be pinned: the window stays where it is,
      // and the next drag records the new placement as it always did.
      setPinned(false);
      return;
    }
    void api.pinOverlayTop(overlay).then(() => {
      setPinned(true);
    });
  }, [overlay, pinned]);

  // A drag releases it too. The window has moved, so claiming it is still
  // pinned to the top would be a lie the button was telling.
  useEffect(() => {
    if (!pinned) return undefined;
    const release = () => {
      setPinned(false);
    };
    window.addEventListener('pointerdown', release);
    return () => {
      window.removeEventListener('pointerdown', release);
    };
  }, [pinned]);

  return (
    <button
      type="button"
      className={`overlay__pin ${pinned ? 'overlay__pin--on' : ''}`}
      onClick={toggle}
      title={pinned ? 'Release from the top of the screen' : 'Pin to the top, centred'}
      aria-pressed={pinned}
    >
      <svg viewBox="0 0 16 16" width="13" height="13" aria-hidden="true">
        {/* A pin: head, shaft, and the point it sits on. */}
        <path
          d="M8 1.6 A2.2 2.2 0 0 1 10.2 3.8 L10.2 6.4 L12 8.6 L12 9.4 L4 9.4 L4 8.6 L5.8 6.4 L5.8 3.8 A2.2 2.2 0 0 1 8 1.6 Z"
          fill="currentColor"
        />
        <rect x="7.4" y="9.4" width="1.2" height="4.6" rx="0.6" fill="currentColor" />
      </svg>
      <span className="visually-hidden">Pin to the top of the screen</span>
    </button>
  );
}
