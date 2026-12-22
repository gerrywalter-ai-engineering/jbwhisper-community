/**
 * React access to the media layer.
 *
 * `useLiveMediaHost()` goes in the main window once: it starts listening to
 * the contract events. Everything else reads with `useLiveMedia()`.
 */

import { useEffect, useSyncExternalStore } from 'react';

import { resumeAudio } from './audio';
import { liveMedia, type MediaSnapshot } from './manager';

export function useLiveMediaHost(): void {
  useEffect(() => {
    let stop: (() => void) | null = null;
    let cancelled = false;
    void liveMedia()
      .start()
      .then((dispose) => {
        if (cancelled) dispose();
        else stop = dispose;
      })
      .catch((raw: unknown) => console.warn('[live-media] could not listen', raw));
    // Autoplay policy: any click lets a held-back audio context run.
    const onClick = (): void => resumeAudio();
    window.addEventListener('pointerdown', onClick);
    return () => {
      cancelled = true;
      window.removeEventListener('pointerdown', onClick);
      stop?.();
    };
  }, []);
}

export function useLiveMedia(): MediaSnapshot {
  const manager = liveMedia();
  return useSyncExternalStore(manager.subscribe, manager.getSnapshot);
}
