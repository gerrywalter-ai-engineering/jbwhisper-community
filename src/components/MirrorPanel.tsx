/**
 * The phone mirror: turning it on, pairing a device, and taking access away.
 *
 * Everything visible here is written to answer one question honestly — *who
 * can see this interview, and how do I stop them?* So the panel is blunt about
 * three things it would be easy to soften:
 *
 * * **What is sent.** Stated as a list, including what is not sent, because a
 *   second screen showing an interview is exactly the feature somebody should
 *   be suspicious of.
 * * **How long a code lives.** The countdown is on screen, running, because a
 *   pairing code sitting on a shared monitor is a key sitting on a doormat.
 * * **What rotating the identity costs.** Every pairing dies. Said before, not
 *   discovered after.
 */

import { useEffect, useState, type JSX } from 'react';

import { useBridge } from '../lib/useBridge';
import type { PairedDevice, PairingCode } from '../lib/types';

export function MirrorPanel({
  onError,
}: {
  onError: (message: string | null) => void;
}): JSX.Element {
  const bridge = useBridge(onError);
  const { status, code, busy } = bridge;

  if (status === null) {
    return <p className="muted">Checking the phone mirror…</p>;
  }

  const denied = !status.decision.allowed;

  return (
    <div className="mirror">
      <div className="mirror__row">
        <label className="mirror__toggle">
          <input
            type="checkbox"
            checked={status.enabled}
            disabled={busy}
            onChange={(event) => void bridge.setEnabled(event.target.checked)}
          />
          <span>Show this session on a paired phone</span>
        </label>
        {status.enabled ? (
          <span className="mirror__endpoint mono">
            {status.address}:{status.port}
          </span>
        ) : null}
      </div>

      {/* The gate's own sentence, not a paraphrase. What the backend refused
          is what the person needs to read. */}
      {denied ? (
        <p className="mirror__denied">
          {status.deniedReason ?? 'This session is not authorised to be mirrored.'}
        </p>
      ) : null}

      <WhatIsSent />

      {status.enabled ? (
        <InterfacePicker
          addresses={status.availableAddresses}
          current={status.address}
          busy={busy}
          onChoose={(address) => void bridge.setInterface(address)}
        />
      ) : null}

      {status.enabled ? (
        <Pairing code={code} busy={busy} onShow={() => void bridge.showCode()} onHide={bridge.hideCode} />
      ) : null}

      <Devices
        devices={status.devices}
        busy={busy}
        onRevoke={(id) => void bridge.revoke(id)}
        onRevokeAll={() => void bridge.revokeAll()}
      />

      <Identity
        fingerprint={status.fingerprint}
        deviceCount={status.devices.length}
        busy={busy}
        onRotate={() => void bridge.rotate()}
      />
    </div>
  );
}

/**
 * What crosses the network, and what does not.
 *
 * The second list is the one that matters. "We do not send your notes" is only
 * worth writing down next to what is sent.
 */
function WhatIsSent(): JSX.Element {
  return (
    <div className="mirror__scope">
      <p className="mirror__scope-title">The phone receives, over your local network only:</p>
      <ul>
        <li>the live transcript line, as it is transcribed</li>
        <li>the answers, as they are written, with their grounded badge</li>
        <li>whether the session is listening, reconnecting or stopped</li>
      </ul>
      <p className="mirror__scope-title">It never receives:</p>
      <ul>
        <li>your notes, your screen, or any audio</li>
        <li>which model or provider is answering, or how long it took</li>
        <li>anything at all when a session is not authorised to be mirrored</li>
      </ul>
      <p className="muted">
        The phone can only display. It cannot start, stop or change anything here.
      </p>
    </div>
  );
}

function InterfacePicker({
  addresses,
  current,
  busy,
  onChoose,
}: {
  addresses: string[];
  current: string | null;
  busy: boolean;
  onChoose: (address: string | null) => void;
}): JSX.Element | null {
  // Only worth asking when the answer is ambiguous. On an ordinary machine with
  // one network there is nothing to choose.
  if (addresses.length < 2) return null;

  return (
    <label className="mirror__interface">
      <span>This machine has more than one address. Phones should use:</span>
      <select
        value={current ?? ''}
        disabled={busy}
        onChange={(event) => onChoose(event.target.value || null)}
      >
        {addresses.map((address) => (
          <option key={address} value={address}>
            {address}
          </option>
        ))}
      </select>
    </label>
  );
}

function Pairing({
  code,
  busy,
  onShow,
  onHide,
}: {
  code: PairingCode | null;
  busy: boolean;
  onShow: () => void;
  onHide: () => void;
}): JSX.Element {
  const remaining = useCountdown(code);

  if (code === null) {
    return (
      <div className="mirror__pairing">
        <button type="button" className="button" disabled={busy} onClick={onShow}>
          Pair a phone
        </button>
        <p className="muted">
          Shows a code for two minutes. Scanning it once is enough; the code is then spent.
        </p>
      </div>
    );
  }

  if (remaining <= 0) {
    return (
      <div className="mirror__pairing">
        <p className="mirror__expired">That code has expired.</p>
        <button type="button" className="button" disabled={busy} onClick={onShow}>
          Show a new one
        </button>
      </div>
    );
  }

  return (
    <div className="mirror__pairing">
      <QrCode modules={code.modules} />

      <div className="mirror__pairing-detail">
        <p>
          Scan this in the JBWhisper app on your phone. It expires in{' '}
          <strong>{remaining}s</strong>.
        </p>
        <dl className="mirror__manual">
          <dt>Address</dt>
          <dd className="mono">
            {code.address}:{code.port}
          </dd>
          <dt>Fingerprint</dt>
          <dd className="mono">{grouped(code.fingerprint)}</dd>
          <dt>Code</dt>
          <dd className="mono">{grouped(code.token)}</dd>
        </dl>
        <button type="button" className="button button--quiet" onClick={onHide}>
          Done
        </button>
      </div>
    </div>
  );
}

/**
 * The code, drawn as a grid.
 *
 * Modules rather than an image because the renderer's CSP allows neither a
 * remote image nor a script that would build one, and shipping a PNG encoder to
 * produce something that can be drawn with elements would be the long way
 * round.
 */
function QrCode({ modules }: { modules: boolean[][] }): JSX.Element {
  const size = modules.length;
  return (
    <div
      className="mirror__qr"
      style={{ gridTemplateColumns: `repeat(${size}, 1fr)` }}
      role="img"
      aria-label="Pairing code, as a QR code. The same values are listed beside it."
    >
      {modules.flatMap((row, y) =>
        row.map((dark, x) => (
          <span key={`${y}-${x}`} className={dark ? 'mirror__qr-dark' : 'mirror__qr-light'} />
        )),
      )}
    </div>
  );
}

function Devices({
  devices,
  busy,
  onRevoke,
  onRevokeAll,
}: {
  devices: PairedDevice[];
  busy: boolean;
  onRevoke: (id: string) => void;
  onRevokeAll: () => void;
}): JSX.Element {
  if (devices.length === 0) {
    return <p className="muted">No phones are paired with this machine.</p>;
  }

  return (
    <div className="mirror__devices">
      <div className="mirror__devices-head">
        <h4>Paired phones</h4>
        <button type="button" className="button button--quiet" disabled={busy} onClick={onRevokeAll}>
          Revoke all
        </button>
      </div>
      <ul>
        {devices.map((device) => (
          <li key={device.id}>
            <span className="mirror__device-label">{device.label}</span>
            <span className="muted">last seen {ago(device.lastSeen)}</span>
            <button
              type="button"
              className="button button--quiet"
              disabled={busy}
              onClick={() => onRevoke(device.id)}
            >
              Revoke
            </button>
          </li>
        ))}
      </ul>
      <p className="muted">
        Revoking takes effect immediately, including on a phone that is connected right now.
      </p>
    </div>
  );
}

function Identity({
  fingerprint,
  deviceCount,
  busy,
  onRotate,
}: {
  fingerprint: string | null;
  deviceCount: number;
  busy: boolean;
  onRotate: () => void;
}): JSX.Element | null {
  const [confirming, setConfirming] = useState(false);

  if (fingerprint === null) return null;

  return (
    <div className="mirror__identity">
      <dl>
        <dt>This machine&rsquo;s fingerprint</dt>
        <dd className="mono">{grouped(fingerprint)}</dd>
      </dl>
      <p className="muted">
        Your phone checks this before showing anything. If it ever reports a different one, it is
        not talking to this machine.
      </p>

      {confirming ? (
        <div className="mirror__confirm">
          {/* Said before, not discovered after. */}
          <p>
            A new fingerprint means a new machine as far as every phone is concerned.{' '}
            {deviceCount === 1
              ? 'The paired phone'
              : `All ${String(deviceCount)} paired phones`}{' '}
            will stop working and must pair again.
          </p>
          <button type="button" className="button" disabled={busy} onClick={onRotate}>
            Rotate anyway
          </button>
          <button
            type="button"
            className="button button--quiet"
            onClick={() => setConfirming(false)}
          >
            Cancel
          </button>
        </div>
      ) : (
        <button
          type="button"
          className="button button--quiet"
          onClick={() => setConfirming(true)}
        >
          Rotate this machine&rsquo;s identity
        </button>
      )}
    </div>
  );
}

/**
 * Seconds left on the code, ticking.
 *
 * A countdown that only updated when something else re-rendered would show a
 * stale number, which is worse than showing none: somebody would trust it.
 * The deadline is computed once per code so the display cannot drift from it.
 */
function useCountdown(code: PairingCode | null): number {
  const [remaining, setRemaining] = useState(0);

  useEffect(() => {
    if (code === null) {
      setRemaining(0);
      return undefined;
    }
    const deadline = Date.now() + code.expiresInSecs * 1000;
    const tick = (): void => {
      setRemaining(Math.max(0, Math.ceil((deadline - Date.now()) / 1000)));
    };
    tick();
    const timer = setInterval(tick, 500);
    return () => clearInterval(timer);
  }, [code]);

  return remaining;
}

/** Break a long base64 value into readable groups. */
export function grouped(value: string): string {
  return (value.match(/.{1,6}/g) ?? [value]).join(' ');
}

/** A rough age, for a column nobody stares at. */
export function ago(unixSeconds: number): string {
  if (unixSeconds === 0) return 'never';
  const seconds = Math.max(0, Math.floor(Date.now() / 1000) - unixSeconds);
  if (seconds < 60) return 'just now';
  if (seconds < 3600) return `${String(Math.floor(seconds / 60))} min ago`;
  if (seconds < 86_400) return `${String(Math.floor(seconds / 3600))} h ago`;
  return `${String(Math.floor(seconds / 86_400))} d ago`;
}
