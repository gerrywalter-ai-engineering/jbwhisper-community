/**
 * The four live switches and "Answered by", in one row.
 *
 * One component, two places: the upper overlay and Main → Live. Each switch
 * shows its state as a word as well as a fill. A change applies from the next
 * turn and never restarts the interview, so there is no confirmation.
 */

import { useCallback, useEffect, useState } from 'react';
import { listen } from '@tauri-apps/api/event';

import type { Answerer, DiagramSwitch, LiveSwitches as Switches, SwitchName } from '@mirror/protocol';

import { LIVE_ANSWERER_EVENT, api, type AnswererStatus } from '../lib/ipc';

const NEXT_DIAGRAM: Record<DiagramSwitch, DiagramSwitch> = {
  off: 'auto',
  auto: 'always',
  always: 'off',
};

/** The value a click sets a switch to. Exported for tests. */
export function nextValue(name: SwitchName, switches: Switches): string {
  if (name === 'diagrams') return NEXT_DIAGRAM[switches.diagrams];
  return switches[name] ? 'off' : 'on';
}

/** A switch's state as the word shown beside it. Exported for tests. */
export function switchWord(name: SwitchName, switches: Switches): string {
  if (name === 'diagrams') return switches.diagrams;
  return switches[name] ? 'on' : 'off';
}

const LABELS: Record<SwitchName, string> = {
  notesFirst: 'Notes first',
  diagrams: 'Diagrams',
  codingTests: 'Coding + tests',
  screensJoin: 'Screens join',
};

const HINTS: Record<SwitchName, string> = {
  notesFirst: 'Show the note first, then a short answer built from it',
  diagrams: 'Off · auto (architecture always) · always',
  codingTests: 'Staff-engineer structure for code, with tests',
  screensJoin: 'A screenshot without text joins the current question',
};

const ORDER: SwitchName[] = ['notesFirst', 'diagrams', 'codingTests', 'screensJoin'];

export interface LiveSwitchesProps {
  switches: Switches;
  answerer: Answerer;
  /** Compact for the overlay: labels shorten, targets stay ≥ 32 px. */
  compact?: boolean;
}

export function LiveSwitches({ switches, answerer, compact = false }: LiveSwitchesProps) {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [agent02, setAgent02] = useState<{ available: boolean; reason: string | null }>({
    available: true,
    reason: null,
  });

  useEffect(() => {
    let alive = true;
    api
      .answerer()
      .then((status) => alive && setAgent02(status))
      .catch(() => undefined);
    const stop = listen<AnswererStatus>(LIVE_ANSWERER_EVENT, (event) => setAgent02(event.payload));
    return () => {
      alive = false;
      void stop.then((unlisten) => unlisten());
    };
  }, []);

  const flip = useCallback(
    async (name: SwitchName) => {
      setBusy(name);
      setError(null);
      try {
        await api.setLiveSwitch(name, nextValue(name, switches));
      } catch (caught) {
        setError(caught instanceof Error ? caught.message : String(caught));
      } finally {
        setBusy(null);
      }
    },
    [switches],
  );

  const choose = useCallback(
    async (next: Answerer) => {
      if (next === answerer) return;
      setBusy('answerer');
      setError(null);
      try {
        await api.setAnswerer(next);
      } catch (caught) {
        setError(caught instanceof Error ? caught.message : String(caught));
      } finally {
        setBusy(null);
      }
    },
    [answerer],
  );

  return (
    <div className={`live-switches${compact ? ' live-switches--compact' : ''}`} role="group" aria-label="Live switches">
      {ORDER.map((name) => {
        const word = switchWord(name, switches);
        const on = word !== 'off';
        return (
          <button
            key={name}
            type="button"
            className={`live-switch${on ? ' live-switch--on' : ''}`}
            aria-pressed={on}
            title={HINTS[name]}
            disabled={busy === name}
            onClick={() => void flip(name)}
          >
            <span className="live-switch__label">{LABELS[name]}</span>
            <span className="live-switch__word">{word}</span>
          </button>
        );
      })}
      <span className="live-switches__answerer" role="radiogroup" aria-label="Answered by">
        <span className="live-switch__label">Answered by</span>
        {(['classic', 'agent02'] as const).map((option) => (
          <button
            key={option}
            type="button"
            role="radio"
            aria-checked={answerer === option}
            className={`live-switch${answerer === option ? ' live-switch--on' : ''}`}
            disabled={busy === 'answerer' || (option === 'agent02' && !agent02.available)}
            title={option === 'agent02' && agent02.reason ? agent02.reason : undefined}
            onClick={() => void choose(option)}
          >
            <span className="live-switch__word">{option === 'classic' ? 'Classic' : 'Agent 02'}</span>
          </button>
        ))}
      </span>
      {error ? <span className="live-switches__error" role="alert">{error}</span> : null}
    </div>
  );
}
