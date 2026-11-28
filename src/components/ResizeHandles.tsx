/**
 * Resize grips for frameless windows.
 *
 * A window with `decorations: false` has no resize border, so the edges have to
 * be drawn and hit-tested by the renderer. Each grip hands the drag straight
 * back to the window manager, which keeps the resize smooth instead of chasing
 * mouse events through the webview.
 */

import { getCurrentWindow } from '@tauri-apps/api/window';
import type { JSX } from 'react';

type Direction =
  | 'North'
  | 'NorthEast'
  | 'East'
  | 'SouthEast'
  | 'South'
  | 'SouthWest'
  | 'West'
  | 'NorthWest';

const DIRECTIONS: readonly Direction[] = [
  'North',
  'NorthEast',
  'East',
  'SouthEast',
  'South',
  'SouthWest',
  'West',
  'NorthWest',
];

export function ResizeHandles(): JSX.Element {
  return (
    <>
      {DIRECTIONS.map((direction) => (
        <div
          key={direction}
          className={`resize resize--${direction.toLowerCase()}`}
          onPointerDown={(event) => {
            if (event.button !== 0) return;
            event.preventDefault();
            void getCurrentWindow().startResizeDragging(direction);
          }}
        />
      ))}
    </>
  );
}
