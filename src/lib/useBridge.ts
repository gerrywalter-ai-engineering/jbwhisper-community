/**
 * The phone mirror, as the panel sees it.
 *
 * Every action returns the whole status rather than mutating a local copy, and
 * the backend also pushes `bridge://status` when something changes without the
 * renderer asking — a phone connecting, a revoked device dropping. Both paths
 * write the same state, so the panel cannot end up believing a device is still
 * paired because the call that removed it also happened to fail.
 */

import { useCallback, useEffect, useRef, useState } from 'react';
import { listen } from '@tauri-apps/api/event';

import { BRIDGE_STATUS_EVENT, api, describeError } from './ipc';
import type { BridgeStatus, PairingCode } from './types';

export interface Bridge {
  status: BridgeStatus | null;
  /** The code currently on screen, if one is. */
  code: PairingCode | null;
  busy: boolean;
  setEnabled: (enabled: boolean) => Promise<void>;
  setInterface: (address: string | null) => Promise<void>;
  showCode: () => Promise<void>;
  hideCode: () => void;
  revoke: (deviceId: string) => Promise<void>;
  revokeAll: () => Promise<void>;
  rotate: () => Promise<void>;
}

export function useBridge(onError: (message: string | null) => void): Bridge {
  const [status, setStatus] = useState<BridgeStatus | null>(null);
  const [code, setCode] = useState<PairingCode | null>(null);
  const [busy, setBusy] = useState(false);
  // The panel can unmount mid-call — switching tabs during a rotate, say — and
  // setting state afterwards is a warning at best and a resurrected panel at
  // worst.
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  useEffect(() => {
    void api
      .bridgeStatus()
      .then((next) => {
        if (mounted.current) setStatus(next);
      })
      .catch((raw: unknown) => onError(describeError(raw)));

    const subscription = listen<BridgeStatus>(BRIDGE_STATUS_EVENT, (event) => {
      if (mounted.current) setStatus(event.payload);
    });
    return () => {
      void subscription.then((unlisten) => {
        unlisten();
      });
    };
  }, [onError]);

  const run = useCallback(
    async (action: () => Promise<BridgeStatus | void>) => {
      setBusy(true);
      onError(null);
      try {
        const next = await action();
        if (next && mounted.current) setStatus(next);
      } catch (raw: unknown) {
        onError(describeError(raw));
      } finally {
        if (mounted.current) setBusy(false);
      }
    },
    [onError],
  );

  const hideCode = useCallback(() => {
    setCode(null);
    // Withdraw it on the backend too, or a code someone photographed a minute
    // ago still works for another minute.
    void api.clearBridgePairingCode().catch(() => {
      // Nothing useful to say: the code expires on its own regardless.
    });
  }, []);

  return {
    status,
    code,
    busy,

    setEnabled: useCallback(
      async (enabled: boolean) => {
        // Turning the mirror off withdraws any code with it.
        if (!enabled) setCode(null);
        await run(() => api.setBridgeEnabled(enabled));
      },
      [run],
    ),

    setInterface: useCallback(
      async (address: string | null) => {
        // The address is inside the certificate and inside every code, so the
        // one on screen is about to be wrong.
        setCode(null);
        await run(() => api.setBridgeInterface(address));
      },
      [run],
    ),

    showCode: useCallback(async () => {
      setBusy(true);
      onError(null);
      try {
        const next = await api.bridgePairingCode();
        if (mounted.current) setCode(next);
      } catch (raw: unknown) {
        onError(describeError(raw));
      } finally {
        if (mounted.current) setBusy(false);
      }
    }, [onError]),

    hideCode,

    revoke: useCallback(
      async (deviceId: string) => {
        await run(() => api.revokeBridgeDevice(deviceId));
      },
      [run],
    ),

    revokeAll: useCallback(async () => {
      await run(() => api.revokeAllBridgeDevices());
    }, [run]),

    rotate: useCallback(async () => {
      setCode(null);
      await run(() => api.rotateBridgeIdentity());
    }, [run]),
  };
}
