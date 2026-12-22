/**
 * The window that leaves once an interview is really running.
 *
 * Two of these are timing couplings that would drift silently. The fade lives
 * in CSS and the wait before minimising lives in TypeScript, and if the second
 * ever becomes shorter than the first, the window is taken away part-faded —
 * which on screen is indistinguishable from a crash, and is exactly the reading
 * the delay and the dissolve exist to prevent.
 *
 * The rest are about *when* it goes. Reading the wrong flag would minimise the
 * window over a start that failed halfway, hiding the only screen that says
 * why.
 */

import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

import { DISSOLVE_MS, SETTLE_MS } from './useStepAside';

const here = dirname(fileURLToPath(import.meta.url));
const src = join(here, '..');

const hook = readFileSync(join(here, 'useStepAside.ts'), 'utf8');
const styles = readFileSync(join(src, 'styles.css'), 'utf8');
const main = readFileSync(join(src, 'windows/MainWindow.tsx'), 'utf8');

/** The `Nms` duration on the `.app--dissolving` animation shorthand. */
function dissolveAnimationMs(): number {
  const rule = styles.slice(styles.indexOf('.app--dissolving'));
  const duration = /animation:\s*[\w-]+\s+(\d+)ms/.exec(rule);
  expect(duration, 'the dissolve animation has no duration').not.toBeNull();
  return Number(duration?.[1]);
}

describe('when the window leaves', () => {
  it('waits five seconds after the interview starts', () => {
    // Long enough for the stage lamps to light, so somebody can see that the
    // interview started rather than that the application died; short enough
    // that nobody has begun doing something else in the window.
    expect(SETTLE_MS).toBe(5_000);
  });

  it('is armed by an interview that is actually running', () => {
    // Not `busy`, which is a start that was requested, and not `partial`,
    // which is a start that got halfway. Either would minimise the one screen
    // that can explain a failure.
    // The whiteboard (GPT-Live 1.2) is drawn in this window, so it stays while
    // Practice's whiteboard is chosen or shared.
    expect(main).toContain('useStepAside(session.running && !keepForWhiteboard)');
  });

  it('goes once per interview rather than once per render', () => {
    // Otherwise restoring the window mid-interview is met with it minimising
    // itself again, which is the application arguing about which window
    // somebody wants.
    expect(hook).toContain('spent.current = true');
    expect(hook).toMatch(/if \(spent\.current\) return undefined;/);
  });

  it('re-arms for the next interview', () => {
    expect(hook).toMatch(/if \(!running\)[\s\S]{0,200}spent\.current = false;/);
  });
});

describe('how the window leaves', () => {
  it('fades before it goes rather than snapping shut', () => {
    // A window that vanishes the moment you press a button reads as a crash.
    expect(dissolveAnimationMs()).toBeGreaterThan(0);
    expect(main).toContain("dissolving ? 'app--dissolving' : ''");
  });

  it('waits for the fade to finish before minimising', () => {
    // The coupling that would drift. Minimising mid-fade shows a half-drawn
    // window disappearing, which is the effect this is meant to avoid.
    expect(DISSOLVE_MS).toBeGreaterThanOrEqual(dissolveAnimationMs());
  });

  it('stops taking clicks while it is invisible', () => {
    // The window is still there for another half second, and a click landing
    // on a control nobody can see is a click nobody meant.
    const rule = styles.slice(
      styles.indexOf('.app--dissolving'),
      styles.indexOf('@keyframes app-dissolve'),
    );
    expect(rule).toContain('pointer-events: none');
  });

  it('still leaves for somebody who asked for less motion', () => {
    // Reduced motion is not a request to keep the window. The fade stays so
    // the departure is still legible; the blur and the movement go.
    const reduced = styles.slice(styles.indexOf('@media (prefers-reduced-motion: reduce)'));
    const block = reduced.slice(0, reduced.indexOf('@keyframes app-fade'));
    expect(block).toContain('.app--dissolving');
    expect(block).toContain('animation: app-fade');
  });

  it('puts the window back if the minimise is refused', () => {
    // Faded out and still on screen is the one unrecoverable state here.
    const after = hook.slice(hook.indexOf('minimiseMainWindow'));
    expect(after).toContain('setDissolving(false)');
  });
});
