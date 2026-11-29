/**
 * Community Edition: make your own live avatar, step by step.
 *
 * Shown in the avatar window (the video frame) until the avatar is set up, and
 * in the Live Avatar tab. Everything after the video is automatic: JBWhisper
 * uploads the video to the person's private Kaggle dataset, the notebook
 * installs MuseTalk and its models on a free GPU and trains the avatar, and
 * the prepared avatar is kept on this PC for every later start. Nothing has
 * to be installed on the PC.
 */
import { useCallback, useEffect, useState, type JSX } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { open } from '@tauri-apps/plugin-dialog';

import { communityApi } from '../lib/edition';
import { AVATAR_WORKER_EVENT, type WorkerStatus } from '../lib/avatar';

interface AvatarSetup {
  hasVideo: boolean;
  prepared: boolean;
  onKaggle: string;
}

const openPage = (target: string): void => void invoke('open_jobblynt', { target }).catch(() => undefined);

function describe(error: unknown): string {
  return String((error as { message?: string }).message ?? error);
}

export function AvatarVideoSetup({
  onError,
  compact = false,
}: {
  onError?: (message: string | null) => void;
  compact?: boolean;
}): JSX.Element {
  const [kaggleReady, setKaggleReady] = useState(false);
  const [setup, setSetup] = useState<AvatarSetup | null>(null);
  const [worker, setWorker] = useState<WorkerStatus | null>(null);
  const [token, setToken] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const report = useCallback(
    (message: string | null) => {
      setError(message);
      onError?.(message);
    },
    [onError],
  );

  const reload = useCallback(() => {
    void communityApi.status().then((status) => setKaggleReady(status.kaggleReady)).catch(() => undefined);
    void invoke<AvatarSetup>('avatar_setup').then(setSetup).catch(() => undefined);
  }, []);

  useEffect(() => {
    reload();
    void invoke<WorkerStatus>('avatar_worker_status').then(setWorker).catch(() => undefined);
    const unlisten = listen<WorkerStatus>(AVATAR_WORKER_EVENT, (event) => {
      setWorker(event.payload);
      reload();
    });
    const timer = window.setInterval(reload, 15000);
    return () => {
      window.clearInterval(timer);
      void unlisten.then((stop) => stop());
    };
  }, [reload]);

  const saveToken = useCallback(async () => {
    setBusy(true);
    report(null);
    try {
      const status = await communityApi.setKaggleToken(token);
      setKaggleReady(status.kaggleReady);
      setToken('');
    } catch (raw) {
      report(describe(raw));
    } finally {
      setBusy(false);
    }
  }, [token, report]);

  const chooseVideo = useCallback(async () => {
    report(null);
    const picked = await open({
      multiple: false,
      filters: [{ name: 'Your video', extensions: ['mp4', 'mov', 'webm', 'mkv'] }],
    });
    if (typeof picked !== 'string') return;
    setBusy(true);
    try {
      setSetup(await invoke<AvatarSetup>('choose_avatar_video', { path: picked }));
    } catch (raw) {
      report(describe(raw));
    } finally {
      setBusy(false);
    }
  }, [report]);

  const hasVideo = Boolean(setup?.hasVideo || setup?.onKaggle);
  const trained = Boolean(setup?.prepared || setup?.onKaggle === 'prepared');
  const running = worker?.phase === 'starting';
  const ready = worker?.phase === 'ready';
  const failed = worker?.phase === 'failed';

  // The step the person is on: the first one not done.
  const current = !kaggleReady ? 2 : !hasVideo ? 3 : !trained && !ready ? 4 : 5;

  const step = (number: number, title: string, body: JSX.Element): JSX.Element => {
    const state =
      number === 1 && !kaggleReady ? 'now' : number < current ? 'done' : number === current ? 'now' : 'later';
    return (
      <li className={`avs-step avs-step--${state}`} aria-current={state === 'now' ? 'step' : undefined}>
        <span className="avs-num" aria-hidden="true">
          {state === 'done' ? '✓' : number}
        </span>
        <div className="avs-body">
          <strong>{title}</strong>
          {state === 'now' || !compact ? body : null}
        </div>
      </li>
    );
  };

  return (
    <section className={`avs${compact ? ' avs--compact' : ''}`} aria-label="Make your live avatar">
      <h3>Make your live avatar — 5 easy steps</h3>
      <p className="note">
        Your face, speaking Agent 02&rsquo;s answers. It is trained once on a free GPU in your own Kaggle account;
        after that it is saved on this PC. Nothing to install.
      </p>
      <ol className="avs-steps">
        {step(
          1,
          'Create a free Kaggle account and verify your phone',
          <>
            <p>Kaggle gives free GPUs (about 30 hours a week) to accounts with a verified phone number.</p>
            <div className="avs-actions">
              <button type="button" className="secondary" onClick={() => openPage('kaggle-signup')}>
                Open Kaggle sign-up
              </button>
              <button type="button" className="secondary" onClick={() => openPage('kaggle-phone')}>
                Verify my phone
              </button>
            </div>
          </>,
        )}
        {step(
          2,
          'Paste your Kaggle API token',
          kaggleReady ? (
            <p>
              Saved in Windows Credential Manager.{' '}
              <button
                type="button"
                className="ent-link"
                onClick={() => void communityApi.removeKaggleToken().then(reload).catch(() => undefined)}
              >
                Remove it
              </button>
            </p>
          ) : (
            <>
              <p>
                On Kaggle: <em>Settings → API → Generate New Token</em>. Copy the token and paste it here.
              </p>
              <div className="avs-actions">
                <button type="button" className="secondary" onClick={() => openPage('kaggle-token')}>
                  Open Kaggle API settings
                </button>
              </div>
              <div className="avs-row">
                <input
                  type="password"
                  autoComplete="off"
                  spellCheck={false}
                  placeholder="Kaggle API token"
                  value={token}
                  onChange={(event) => setToken(event.target.value)}
                />
                <button type="button" className="primary" disabled={busy || !token.trim()} onClick={() => void saveToken()}>
                  Save token
                </button>
              </div>
            </>
          ),
        )}
        {step(
          3,
          'Record a 1-minute video of yourself',
          <>
            <ul className="avs-tips">
              <li>Face the camera, head and shoulders in the picture.</li>
              <li>Even, bright light on your face; plain background.</li>
              <li>Mouth relaxed or closed most of the time; blink and move your head a little, naturally.</li>
              <li>No filters, no glasses glare. 720p or 1080p, about 60 seconds.</li>
            </ul>
            <div className="avs-actions">
              <button type="button" className="secondary" onClick={() => openPage('camera-app')}>
                Open the Windows Camera app
              </button>
              <button type="button" className="primary" disabled={busy || !kaggleReady} onClick={() => void chooseVideo()}>
                {busy ? 'Saving…' : 'Choose my video'}
              </button>
            </div>
          </>,
        )}
        {step(
          4,
          'Train your avatar on Kaggle (automatic)',
          <>
            <p>
              JBWhisper uploads your video to your <strong>private</strong> Kaggle dataset, installs MuseTalk on a
              free GPU and trains your avatar. The first time takes about 15–25 minutes; keep JBWhisper open.
            </p>
            {worker && (running || failed) && (
              <p className={`avs-progress${failed ? ' avs-progress--failed' : ''}`} role="status">
                <i aria-hidden="true" /> {worker.detail}
              </p>
            )}
            <div className="avs-actions">
              {(failed || worker?.phase === 'off') && hasVideo && (
                <button
                  type="button"
                  className="primary"
                  onClick={() => void invoke('start_avatar_worker').catch(() => undefined)}
                >
                  {failed ? 'Try again' : 'Start my avatar'}
                </button>
              )}
              <button type="button" className="secondary" disabled={busy || running} onClick={() => void chooseVideo()}>
                Use a different video
              </button>
            </div>
          </>,
        )}
        {step(
          5,
          'Done — practise with your avatar',
          <p>
            {setup?.prepared
              ? 'Your avatar is saved on this PC; later starts take only a few minutes. '
              : 'Your avatar is ready on Kaggle; JBWhisper saves it on this PC after this run. '}
            Start <strong>Live → Interview Practice → &ldquo;Agent 02 answers with live avatar&rdquo;</strong>.
          </p>,
        )}
      </ol>
      {error && (
        <p className="avs-error" role="alert">
          {error}
        </p>
      )}
    </section>
  );
}
