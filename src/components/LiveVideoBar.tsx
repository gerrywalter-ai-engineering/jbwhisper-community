/**
 * The video control bar: pick a source, see a preview, see what GPT-Live
 * sees, stop. One bar per GPT-Live role; it offers only the sources the
 * screen wants *and* Rust allows for the running session.
 *
 * Community Edition: video exists in Practice only (Agent 02, "show and
 * ask"), and only with the person's own OpenAI key. Rust decides
 * (`edition::live_video`); this screen only says so.
 *
 * Starting a window or screen share calls the media layer straight from the
 * click, because the system picker needs the click's user activation.
 */

import { useEffect, useRef, useState, type JSX } from 'react';

import { communityApi } from '../lib/edition';
import { t, type StringKey } from '../lib/i18n';
import { api } from '../lib/ipc';
import { VIDEO_SOURCES, type LiveRole, type VideoSource } from '../live/media/contract';
import { canStop, connectionLine, offeredSources, sourceName, videoStatusLine } from '../live/media/describe';
import { liveMedia } from '../live/media/manager';
import { listCameras, type CameraOption } from '../live/media/sources';
import { useLiveMedia } from '../live/media/useLiveMedia';
import { Whiteboard } from './Whiteboard';

export interface LiveVideoBarProps {
  role: LiveRole;
  /** The sources this screen offers (spec 02's table). Default: all. */
  sources?: readonly VideoSource[];
  /** Show the role's name above the bar (when several bars share a screen). */
  showRole?: boolean;
}

/** Sources per role where the screen does not narrow them further (spec 02 table). */
export const ROLE_SOURCES: Readonly<Record<LiveRole, readonly VideoSource[]>> = {
  // Practice: show and ask.
  agent02: ['camera', 'window', 'screen', 'canvas'],
  // Training and the live interviews are JBWhisper Pro: never video here.
  interview: [],
  agent01: [],
  spare: [],
};

/**
 * Bars for whichever of `roles` has a running session (or a share waiting for
 * one). Nothing at all while none is running.
 */
export function LiveVideoPanel({ roles }: { roles: readonly LiveRole[] }): JSX.Element | null {
  const snapshot = useLiveMedia();
  const active = roles.filter((role) => snapshot[role].open || snapshot[role].pending !== null);
  if (active.length === 0) return null;
  return (
    <>
      {active.map((role) => (
        <LiveVideoBar key={role} role={role} sources={ROLE_SOURCES[role]} showRole={active.length > 1} />
      ))}
    </>
  );
}

/** OpenAI's pricing page; the cost hint links there. */
export const OPENAI_PRICING_URL = 'https://developers.openai.com/api/docs/pricing';

/** "video $0.07/min, audio $0.05/min (OpenAI pricing)", with the link. */
export function VideoCostHint(): JSX.Element {
  return (
    <p className="note live-video__cost">
      {t('video.cost')}{' '}
      <a
        href={OPENAI_PRICING_URL}
        onClick={(event) => {
          event.preventDefault();
          void api.openJobblynt('openai-pricing');
        }}
      >
        {t('video.costLink')}
      </a>
    </p>
  );
}

/**
 * The Practice video card: the controls while Agent 02 runs, a hint before,
 * and "Add your own OpenAI key to use video" while no key is saved.
 */
export function PracticeVideo(): JSX.Element {
  const media = useLiveMedia().agent02;
  const [ownKey, setOwnKey] = useState<boolean | null>(null);
  useEffect(() => {
    let cancelled = false;
    const load = (): void =>
      void communityApi
        .status()
        .then((status) => {
          if (!cancelled) setOwnKey(status.openaiKey);
        })
        .catch(() => undefined);
    load();
    const timer = window.setInterval(load, 5000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, []);
  const running = media.open || media.pending !== null;
  return (
    <div className="live-video-practice">
      {ownKey === false ? (
        <p className="note" role="status">
          {t('video.needsKey')}
        </p>
      ) : running ? (
        <LiveVideoBar role="agent02" sources={ROLE_SOURCES.agent02} />
      ) : (
        <p className="note">{t('video.practiceHint')}</p>
      )}
      <VideoCostHint />
    </div>
  );
}

export function LiveVideoBar({ role, sources = VIDEO_SOURCES, showRole = false }: LiveVideoBarProps): JSX.Element {
  const media = useLiveMedia()[role];
  const [cameras, setCameras] = useState<CameraOption[]>([]);
  const [cameraId, setCameraId] = useState<string>('');
  const [board, setBoard] = useState(false);
  const shareBoardOnReady = useRef(false);
  const preview = useRef<HTMLVideoElement | null>(null);

  const offered = offeredSources(sources, media.allowed);
  const blocked = connectionLine(media);
  const video = media.video;
  const live = video.phase === 'live';

  useEffect(() => {
    if (!offered.includes('camera')) return;
    let cancelled = false;
    void listCameras()
      .then((list) => {
        if (!cancelled) setCameras(list);
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
    };
    // Asked again when a share goes live: labels appear after the first permission.
  }, [offered.includes('camera'), live]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    const element = preview.current;
    if (!element) return;
    element.srcObject = live ? video.stream : null;
  }, [live, video.stream]);

  // The whiteboard stays on screen while it is the source, or pending for it.
  const showBoard =
    offered.includes('canvas') && (board || video.source === 'canvas' || media.pending === 'canvas');

  const start = (source: VideoSource): void => {
    if (source === 'canvas') {
      if (!board) {
        shareBoardOnReady.current = true;
        setBoard(true);
        return;
      }
      void liveMedia().startVideo(role, 'canvas');
      return;
    }
    void liveMedia().startVideo(role, source, cameraId ? { cameraId } : {});
  };

  return (
    <div className="live-video" aria-label={t('video.title')}>
      <div className="asks">
        <span className="asks__label">
          {t('video.title')}
          {showRole ? <span className="note"> · {t(`role.${role}` as StringKey)}</span> : null}
        </span>
        {blocked === null ? (
          <div className="asks__choices" role="group" aria-label={t('video.title')}>
            {offered.map((source) => (
              <button
                key={source}
                type="button"
                className={live && video.source === source ? 'chip chip--on' : 'chip'}
                disabled={video.phase === 'acquiring' || video.phase === 'checking'}
                onClick={() => start(source)}
              >
                {sourceName(source)}
              </button>
            ))}
            {canStop(media) ? (
              <button type="button" className="chip chip--stop" onClick={() => void liveMedia().stopVideo(role)}>
                {t('video.stop')}
              </button>
            ) : null}
          </div>
        ) : null}
      </div>

      {blocked !== null ? (
        <p className="note">
          {blocked}
          {canStop(media) ? (
            <>
              {' '}
              <button type="button" className="chip chip--stop" onClick={() => void liveMedia().stopVideo(role)}>
                {t('video.stop')}
              </button>
            </>
          ) : null}
        </p>
      ) : (
        <>
          {offered.includes('camera') && cameras.length > 1 ? (
            <label className="select">
              <span>{t('video.cameraPick')}</span>
              <select value={cameraId} onChange={(event) => setCameraId(event.target.value)}>
                <option value="">{t('video.cameraDefault')}</option>
                {cameras.map((camera) => (
                  <option key={camera.deviceId} value={camera.deviceId}>
                    {camera.label}
                  </option>
                ))}
              </select>
            </label>
          ) : null}

          <div className="live-video__status">
            <span
              className={`live-video__lamp ${live ? 'live-video__lamp--on' : ''}`}
              aria-hidden="true"
            />
            <span className={live ? 'live-video__sees' : 'note'} role="status">
              {videoStatusLine(video)}
            </span>
          </div>

          {live && video.source !== 'canvas' ? (
            <video
              ref={preview}
              className="live-video__preview"
              aria-label={t('video.preview')}
              muted
              autoPlay
              playsInline
            />
          ) : null}
        </>
      )}

      {showBoard ? (
        <Whiteboard
          role={role}
          onReady={(canvas) => {
            if (!shareBoardOnReady.current) return;
            shareBoardOnReady.current = false;
            void liveMedia().startVideo(role, 'canvas', { canvas });
          }}
        />
      ) : null}

      {offered.length > 0 ? <p className="note">{t('video.limit')}</p> : null}
    </div>
  );
}
