/**
 * The words for the video controls, decided without React so they are tested.
 */

import { t, type StringKey } from '../../lib/i18n';
import type { VideoSource } from './contract';
import type { RoleMedia } from './manager';
import { usefulLabel } from './sources';
import type { VideoState } from './video';

export function sourceName(source: VideoSource): string {
  return t(`video.source.${source}` as StringKey);
}

/** "your camera", "Visual Studio Code", "the whiteboard". */
export function seenThing(source: VideoSource, label: string | null): string {
  const named = source === 'canvas' ? null : usefulLabel(label);
  return named ?? t(`video.sees.${source}` as StringKey);
}

/** A reason code from the renderer becomes words; Rust's reasons pass through. */
export function reasonText(reason: string | null): string {
  if (!reason) return '';
  const [code, ...rest] = reason.split(': ');
  const known: Record<string, StringKey> = {
    not_allowed: 'video.reason.not_allowed',
    no_connection: 'video.reason.no_connection',
    check_failed: 'video.reason.check_failed',
  };
  const key = code ? known[code] : undefined;
  if (!key) return reason;
  return rest.length > 0 ? `${t(key)} (${rest.join(': ')})` : t(key);
}

/** The one status line under the controls. */
export function videoStatusLine(video: VideoState): string {
  switch (video.phase) {
    case 'off':
      return t('video.off');
    case 'acquiring':
      return t('video.acquiring');
    case 'checking':
      return t('video.checking');
    case 'live':
      return t('video.sees', { what: seenThing(video.source ?? 'camera', video.label) });
    case 'denied':
      return t('video.denied', { reason: reasonText(video.reason) });
    case 'revoked':
      return t('video.revoked', { reason: reasonText(video.reason) });
    case 'ended':
      return t('video.ended');
    case 'error':
      return video.reason === 'cancelled' ? t('video.cancelled') : t('video.error', { reason: reasonText(video.reason) });
  }
}

/** Why the bar cannot offer sources right now, or `null` when it can. */
export function connectionLine(media: RoleMedia): string | null {
  if (media.pending && !media.open) {
    return t('video.waiting', { what: seenThing(media.pending, null) });
  }
  if (!media.open) return t('video.notOpen');
  if (!media.peer || media.peer.phase === 'connecting') return t('video.connecting');
  if (media.peer.phase === 'failed') {
    return t('video.unavailable', { detail: media.peer.detail ?? 'live_media_state failed' });
  }
  if (media.allowed.length === 0 && media.video.phase !== 'revoked') return t('video.noneAllowed');
  return null;
}

/**
 * The source chips to show: the ones offered on this screen that Rust allows.
 * Window and screen open the same picker, so one of them allowed shows both.
 */
export function offeredSources(offered: readonly VideoSource[], allowed: readonly VideoSource[]): VideoSource[] {
  const display = allowed.includes('window') || allowed.includes('screen');
  return offered.filter((source) =>
    source === 'window' || source === 'screen' ? display : allowed.includes(source),
  );
}

/** Whether a Stop button belongs on screen. */
export function canStop(media: RoleMedia): boolean {
  const phase = media.video.phase;
  return phase === 'live' || phase === 'acquiring' || phase === 'checking' || media.pending !== null;
}
