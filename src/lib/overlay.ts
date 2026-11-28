/**
 * Overlay-window plumbing shared by the ticker and the answer window.
 */

import { useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';

import { OVERLAY_SETTINGS_EVENT, api } from './ipc';
import type { OverlayKind, OverlayWindowConfig } from './types';

/** Which window this document is. Set from the `?window=` query parameter. */
/** `avatar` is the experimental live avatar window, not an overlay. */
export type WindowKind = 'main' | 'avatar' | OverlayKind;

export function currentWindowKind(): WindowKind {
  const requested = new URLSearchParams(window.location.search).get('window');
  return requested === 'ticker' || requested === 'answer' || requested === 'avatar'
    ? requested
    : 'main';
}

/**
 * Live appearance settings for an overlay: loaded once, then kept current by
 * the backend's `overlay://settings` event.
 */
export function useOverlaySettings(kind: OverlayKind): OverlayWindowConfig | null {
  const [settings, setSettings] = useState<OverlayWindowConfig | null>(null);

  useEffect(() => {
    let current = true;

    void api.getOverlaySettings(kind).then((loaded) => {
      if (current) setSettings(loaded);
    });

    const subscription = listen<OverlayWindowConfig>(OVERLAY_SETTINGS_EVENT, (event) => {
      if (current) setSettings(event.payload);
    });

    return () => {
      current = false;
      void subscription.then((unlisten) => {
        unlisten();
      });
    };
  }, [kind]);

  return settings;
}
