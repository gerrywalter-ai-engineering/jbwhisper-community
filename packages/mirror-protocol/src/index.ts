/**
 * Shared between the desktop overlays and the Android mirror.
 *
 * Nothing here touches Tauri, React, React Native or the DOM. That is the point:
 * the two surfaces render the same events, so the logic that decides *what* they
 * show is one module rather than two that agree until someone edits one of them.
 */

export * from './domain.ts';
export * from './wire.ts';
export * from './ticker.ts';
export * from './answers.ts';
export * from './mirror.ts';
export * from './turns.ts';
