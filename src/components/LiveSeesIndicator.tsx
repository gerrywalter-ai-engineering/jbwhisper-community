/**
 * "GPT-Live sees: …" for the overlays (spec 02, rule 2: a visible indicator
 * whenever frames are sent), with a Stop.
 *
 * The overlays do not own the peer connection — the main window does — so this
 * reads the main window's broadcast and sends Stop back as a command. Starting
 * a share is left to the main window: the system picker needs a click in the
 * window that owns the connection.
 */

import { useEffect, useState, type JSX } from 'react';
import { emit, listen } from '@tauri-apps/api/event';

import { t } from '../lib/i18n';
import { seenThing } from '../live/media/describe';
import { LIVE_MEDIA_UI_COMMAND_EVENT, LIVE_MEDIA_UI_STATE_EVENT, type MediaUiState } from '../live/media/manager';

export function LiveSeesIndicator(): JSX.Element | null {
  const [state, setState] = useState<MediaUiState | null>(null);

  useEffect(() => {
    const subscription = listen<MediaUiState>(LIVE_MEDIA_UI_STATE_EVENT, (event) => setState(event.payload));
    // Ask for the current state: the overlay may open mid-share.
    void subscription.then(() => emit(LIVE_MEDIA_UI_COMMAND_EVENT, { action: 'hello' })).catch(() => undefined);
    return () => {
      void subscription.then((unlisten) => unlisten());
    };
  }, []);

  const sharing = (state?.roles ?? []).filter((role) => role.phase === 'live' && role.source !== null);
  if (sharing.length === 0) return null;

  return (
    <span className="live-sees" role="status">
      {sharing.map((role) => (
        <span key={role.role} className="live-sees__item">
          <span className="live-video__lamp live-video__lamp--on" aria-hidden="true" />
          {t('video.sees', { what: seenThing(role.source ?? 'window', role.label) })}
          <button
            type="button"
            className="live-sees__stop"
            onClick={() => void emit(LIVE_MEDIA_UI_COMMAND_EVENT, { action: 'stop', role: role.role })}
          >
            {t('video.stop')}
          </button>
        </span>
      ))}
    </span>
  );
}
