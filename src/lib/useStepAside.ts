/**
 * Getting out of the way once the interview is really running.
 *
 * The main window is where an interview is set up — sources, mode, compliance,
 * the start button. None of that is anything to look at *during* one. What the
 * person needs from that moment on is the ticker and the answers, and both of
 * those are their own windows. So this one leaves.
 *
 * Three details, each of which was wrong in an obvious way before it was right:
 *
 * * **It waits.** Minimising the instant the button is pressed reads as a
 *   crash — the window somebody just clicked vanishes, and they cannot tell
 *   whether the interview started or the application died. Five seconds is long
 *   enough for the stage lamps to light and short enough that nobody has
 *   started doing something else in the window.
 * * **It fades rather than snapping.** A window that dissolves is a window that
 *   is leaving on purpose. Same reason the delay exists, and the two together
 *   are the difference between "it stepped aside" and "it disappeared".
 * * **It happens once per interview.** Not once per render, and not again when
 *   somebody restores the window mid-interview to check something — that would
 *   be the application arguing with them about which window they want.
 *
 * Cancelled if the interview stops inside the delay, which is what a start
 * pressed by mistake looks like.
 */

import { useEffect, useRef, useState } from 'react';

import { api } from './ipc';

/** How long the window stays up after the interview starts. */
export const SETTLE_MS = 5_000;

/**
 * How long the dissolve runs before the window actually goes.
 *
 * Must match `--app-dissolve` in `styles.css`. Slightly longer here than the
 * animation, so the last frame is painted before the window is taken away
 * rather than the fade being cut off part-drawn.
 */
export const DISSOLVE_MS = 620;

/**
 * True while the window is fading out. Put it on the root element as
 * `app--dissolving`.
 *
 * @param running whether an interview is actually under way — every stage up,
 * not merely a start that was requested.
 */
export function useStepAside(running: boolean): boolean {
  const [dissolving, setDissolving] = useState(false);
  // One departure per interview. Without this, any re-render while `running`
  // stayed true would queue another one, and restoring the window mid-interview
  // would be met with it minimising itself again.
  const spent = useRef(false);

  useEffect(() => {
    if (!running) {
      // A fresh interview may step aside again. The window is back up by now
      // either way — the person stopped it — so the fade state goes too.
      spent.current = false;
      setDissolving(false);
      return undefined;
    }
    if (spent.current) return undefined;

    let cancelled = false;
    const settle = window.setTimeout(() => {
      if (cancelled) return;
      spent.current = true;
      setDissolving(true);

      window.setTimeout(() => {
        // Not guarded on `cancelled`: by this point the window is already
        // invisible, and leaving it that way because the interview happened to
        // stop mid-fade would be worse than minimising it.
        void api
          .minimiseMainWindow()
          // Faded out and still on screen is the one unrecoverable state here,
          // so a refusal puts the window back rather than being reported. There
          // is nowhere to report it to: nobody can see this window.
          .catch(() => undefined)
          .finally(() => setDissolving(false));
      }, DISSOLVE_MS);
    }, SETTLE_MS);

    return () => {
      cancelled = true;
      window.clearTimeout(settle);
    };
  }, [running]);

  return dissolving;
}
