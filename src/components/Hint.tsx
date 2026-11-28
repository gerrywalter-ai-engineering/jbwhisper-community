/**
 * An explanation that waits to be asked for.
 *
 * A small "i" beside a title; the text appears in an overlay on hover, on
 * keyboard focus, or on a click (which pins it until the next click or Escape).
 * The training page used to print every one of these above its controls, and
 * the controls were what nobody could find.
 *
 * Rendered as a `span` with `role="button"` rather than a `button`, because it
 * sits inside headers that are themselves buttons and inside `<label>`s, where
 * a nested button is invalid and a click would toggle the label's input.
 */

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useId,
  useRef,
  useState,
  type JSX,
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
} from 'react';
import { createPortal } from 'react-dom';

interface HintProps {
  /** What the trigger is announced as, e.g. "About Guided questions". */
  label: string;
  children: ReactNode;
  /** Receives the overlay's extra-content node, for `About` to portal into. */
  slotRef?: (node: HTMLSpanElement | null) => void;
  /** Open to the left, for a trigger near the right edge. */
  align?: 'start' | 'end';
}

export function Hint({ label, children, slotRef, align = 'start' }: HintProps): JSX.Element {
  const id = useId();
  const [hovered, setHovered] = useState(false);
  const [pinned, setPinned] = useState(false);
  const root = useRef<HTMLSpanElement | null>(null);
  const open = hovered || pinned;

  useEffect(() => {
    if (!pinned) return;
    const away = (event: Event) => {
      if (root.current && !root.current.contains(event.target as Node)) setPinned(false);
    };
    document.addEventListener('mousedown', away);
    return () => document.removeEventListener('mousedown', away);
  }, [pinned]);

  const toggle = useCallback((event: MouseEvent) => {
    // Inside a header button or a label, the click is for the overlay only.
    event.preventDefault();
    event.stopPropagation();
    setPinned((previous) => !previous);
  }, []);

  const key = useCallback((event: KeyboardEvent) => {
    if (event.key === 'Enter' || event.key === ' ') {
      event.preventDefault();
      event.stopPropagation();
      setPinned((previous) => !previous);
    } else if (event.key === 'Escape') {
      setPinned(false);
      setHovered(false);
    }
  }, []);

  return (
    <span
      ref={root}
      className={`hint hint--${align}`}
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => setHovered(false)}
    >
      <span
        role="button"
        tabIndex={0}
        className="hint__trigger"
        aria-label={label}
        aria-expanded={open}
        aria-describedby={id}
        onClick={toggle}
        onKeyDown={key}
        onFocus={() => setHovered(true)}
        onBlur={() => setHovered(false)}
      >
        i
      </span>
      {/* Always mounted, so `About` has a node to portal into; shown by class. */}
      <span id={id} role="tooltip" className={`hint__overlay ${open ? 'hint__overlay--open' : ''}`}>
        {children}
        <span className="hint__more" ref={slotRef} />
      </span>
    </span>
  );
}

/**
 * Where an `About` inside a panel should put its text, if its card offers one.
 *
 * A work card owns one hint in its header. A panel's longer reasoning belongs in
 * that same overlay rather than in a second "i" somewhere in the body, so the
 * card publishes its overlay's node here and `About` portals into it.
 */
export const HintSlot = createContext<HTMLElement | null>(null);

export function useHintSlot(): HTMLElement | null {
  return useContext(HintSlot);
}

/** Portal helper for `About`. */
export function intoSlot(slot: HTMLElement, content: ReactNode): ReactNode {
  return createPortal(content, slot);
}
