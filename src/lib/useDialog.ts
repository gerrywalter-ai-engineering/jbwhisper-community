/**
 * Focus management shared by every modal in the window.
 *
 * Moves focus into the dialog on open and returns it to whatever opened it on
 * close, closes on Escape, and traps Tab inside — a dialog somebody can tab out
 * of but not see is worse than no dialog.
 *
 * This lived inside `BillingPanel` and was private to it. It is here because
 * the vault dialogs need exactly the same behaviour, and a second copy is the
 * one that goes stale: the copy nobody remembers to fix is the one that drops
 * focus onto `<body>`.
 */

import { useCallback, useEffect, useRef } from 'react';

export function useDialog(onClose: () => void): (node: HTMLDivElement | null) => void {
  const dialog = useRef<HTMLDivElement | null>(null);
  const restoreTo = useRef<HTMLElement | null>(null);

  const ref = useCallback((node: HTMLDivElement | null) => {
    dialog.current = node;
    if (node) {
      restoreTo.current = document.activeElement as HTMLElement | null;
      focusable(node)[0]?.focus();
    }
  }, []);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        onClose();
        return;
      }
      if (event.key !== 'Tab' || !dialog.current) return;
      const targets = focusable(dialog.current);
      const first = targets.at(0);
      const last = targets.at(-1);
      if (!first || !last) return;
      const active = document.activeElement;
      if (event.shiftKey && (active === first || !dialog.current.contains(active))) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && active === last) {
        event.preventDefault();
        first.focus();
      }
    };
    document.addEventListener('keydown', onKeyDown, true);
    return () => {
      document.removeEventListener('keydown', onKeyDown, true);
      restoreTo.current?.focus();
    };
  }, [onClose]);

  return ref;
}

function focusable(root: HTMLElement): HTMLElement[] {
  return Array.from(
    root.querySelectorAll<HTMLElement>(
      'button:not([disabled]), [href], input, select, textarea, [tabindex]:not([tabindex="-1"])',
    ),
  );
}
