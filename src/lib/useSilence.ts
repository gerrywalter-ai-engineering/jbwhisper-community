/**
 * Noticing that a source is connected but hearing nothing.
 *
 * This is a real failure that looks exactly like success. A capture device with
 * nothing plugged into it produces frames at the right rate, with the right
 * format, and every sample zero — so the engine is healthy, the socket is
 * connected, the meter sits at the floor, and no transcript is ever produced
 * because local VAD never crosses the speech threshold and so never commits a
 * turn.
 *
 * It cost a debugging session to find on a machine whose default input was a
 * line input with nothing in it. The app had every number needed to say so.
 */

import { useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';

import { AUDIO_LEVEL_EVENT } from './ipc';
import type { AudioLevelEvent, AudioSource } from './types';

/**
 * Below this a source is silent rather than quiet.
 *
 * The engine reports -100 dBFS for digital silence. -85 leaves room for a
 * device that is technically live but contributing nothing.
 */
const SILENT_DBFS = -85;

/**
 * How long a source may be silent before it is worth mentioning.
 *
 * Long enough that a pause between sentences never triggers it, short enough
 * that somebody testing their setup finds out before they give up.
 */
const PATIENCE_MS = 12_000;

export interface SilenceReport {
  /** Sources that have been producing frames, and only silence, for a while. */
  silent: AudioSource[];
  /** Sources that have carried real signal at some point. */
  heard: AudioSource[];
}

/** Whether a reading counts as signal rather than silence. */
export function isSignal(levelDbfs: number): boolean {
  return levelDbfs > SILENT_DBFS;
}

/**
 * Decide which sources are silent, given when each last carried signal.
 *
 * Pure, so the judgement can be tested without a running audio engine — which
 * is the point, since the condition it describes takes twelve seconds of real
 * silence to reach.
 *
 * `lastSignal` holds the moment a source was last above the floor; absent means
 * never. `since` holds when each source started being watched, so a source
 * added late is given the same patience as the others rather than being
 * accused immediately.
 */
export function classify(
  enabled: readonly AudioSource[],
  lastSignal: Partial<Record<AudioSource, number>>,
  since: Partial<Record<AudioSource, number>>,
  now: number,
  patienceMs: number = PATIENCE_MS,
): SilenceReport {
  const silent: AudioSource[] = [];
  const heard: AudioSource[] = [];

  for (const source of enabled) {
    if (lastSignal[source] !== undefined) {
      // It has carried something. A pause now is a pause, not a dead device.
      heard.push(source);
      continue;
    }

    const start = since[source] ?? now;
    if (now - start >= patienceMs) {
      silent.push(source);
    }
  }

  return { silent, heard };
}

/**
 * Watch the level meters and report which enabled sources are silent.
 *
 * `enabled` is the set worth watching — a source the configuration has switched
 * off is silent on purpose and saying so would be noise.
 */
export function useSilence(enabled: AudioSource[], watching: boolean): SilenceReport {
  const [report, setReport] = useState<SilenceReport>({ silent: [], heard: [] });

  // Last moment each source carried something above the floor.
  const lastSignal = useRef<Partial<Record<AudioSource, number>>>({});
  // When each source started being watched, so patience is measured from then.
  const since = useRef<Partial<Record<AudioSource, number>>>({});

  useEffect(() => {
    if (!watching) {
      lastSignal.current = {};
      since.current = {};
      setReport({ silent: [], heard: [] });
      return;
    }

    const now = Date.now();
    for (const source of enabled) {
      since.current[source] ??= now;
    }

    const subscription = listen<AudioLevelEvent>(AUDIO_LEVEL_EVENT, (event) => {
      if (isSignal(event.payload.levelDbfs)) {
        lastSignal.current[event.payload.source] = Date.now();
      }
    });

    const timer = window.setInterval(() => {
      const next = classify(enabled, lastSignal.current, since.current, Date.now());

      // Replaced only when it actually changed, so a steady state does not
      // re-render every second.
      setReport((previous) =>
        same(previous.silent, next.silent) && same(previous.heard, next.heard)
          ? previous
          : next,
      );
    }, 1_000);

    return () => {
      window.clearInterval(timer);
      void subscription.then((unlisten) => {
        unlisten();
      });
    };
    // `enabled` is a fresh array each render; its contents are what matter.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [watching, enabled.join(',')]);

  return report;
}

function same(left: AudioSource[], right: AudioSource[]): boolean {
  return left.length === right.length && left.every((value, index) => value === right[index]);
}
