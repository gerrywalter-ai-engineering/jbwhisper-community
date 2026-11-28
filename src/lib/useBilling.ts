/**
 * The billing state, as one thing.
 *
 * Mirrors `useAuth`: one place that knows the command names, one loading state,
 * one error. The snapshot starts as `null`, meaning *not yet known* rather than
 * *no plan* — the panel renders nothing at all until the first answer, so
 * somebody with an active plan never sees "no plan yet" flash past.
 *
 * Checkout deliberately has no success callback. The browser coming back proves
 * nothing: entitlement arrives through a verified Stripe webhook, so the only
 * honest way to learn the outcome is to ask the service, which is what
 * `pollCheckout` does.
 */

import { useCallback, useEffect, useRef, useState } from 'react';

import { api, describeError } from './ipc';
import type { BillingSnapshot, BillingTier, PaymentMethod } from './types';

/** How often to ask whether a checkout has completed. */
const POLL_INTERVAL_MS = 3_000;
/** How long to keep asking before telling the user to check back later. */
const POLL_TIMEOUT_MS = 10 * 60 * 1000;

export interface BillingController {
  /** `null` until the first answer arrives. */
  snapshot: BillingSnapshot | null;
  busy: boolean;
  error: string | null;
  /** Set while a checkout is open in the browser and being polled. */
  awaitingPayment: BillingTier | null;
  refresh: () => void;
  activateDevice: (transfer: boolean) => void;
  /** `method` decides the currency with it; card is the default. */
  buy: (tier: BillingTier, method?: PaymentMethod) => void;
  openPortal: () => void;
  /** Return to the checkout page already in flight. */
  reopenCheckout: () => void;
  /** Stop waiting for a payment. */
  cancelCheckout: () => void;
  dismissError: () => void;
}

export function useBilling(enabled: boolean): BillingController {
  const [snapshot, setSnapshot] = useState<BillingSnapshot | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [awaitingPayment, setAwaitingPayment] = useState<BillingTier | null>(null);
  const mounted = useRef(true);
  const pollTimer = useRef<number | null>(null);
  const pollGeneration = useRef(0);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      pollGeneration.current += 1;
      if (pollTimer.current !== null) window.clearTimeout(pollTimer.current);
    };
  }, []);

  const load = useCallback(async () => {
    try {
      const next = await api.billingStatus();
      if (mounted.current) setSnapshot(next);
    } catch {
      // The local status call cannot really fail, and a failure here is not
      // worth an error banner over — the panel simply stays as it was.
    }
  }, []);

  useEffect(() => {
    if (!enabled) return;
    void load();
  }, [enabled, load]);

  /**
   * While the meter is running, ask once a second.
   *
   * A local IPC call with no network behind it, so the cost is negligible, and
   * it keeps the header counter honest against the backend's clock rather than
   * letting the renderer run a timer of its own that would slowly disagree.
   *
   * The interval only exists while something is actually being billed; an idle
   * app does no polling at all.
   */
  useEffect(() => {
    if (!enabled || !snapshot?.metering) return undefined;
    const timer = window.setInterval(() => {
      void load();
    }, 1000);
    return () => window.clearInterval(timer);
  }, [enabled, snapshot?.metering, load]);

  const run = useCallback(async (work: () => Promise<BillingSnapshot>) => {
    setBusy(true);
    setError(null);
    try {
      const next = await work();
      if (mounted.current) setSnapshot(next);
    } catch (cause) {
      if (mounted.current) setError(describeError(cause));
    } finally {
      if (mounted.current) setBusy(false);
    }
  }, []);

  const refresh = useCallback(() => {
    void run(() => api.billingRefresh());
  }, [run]);

  const activateDevice = useCallback(
    (transfer: boolean) => {
      void run(() => api.billingActivateDevice(transfer));
    },
    [run],
  );

  /**
   * Ask the service where the attempt got to, until it is no longer open.
   *
   * Stops on its own after ten minutes rather than polling forever: somebody
   * who abandoned the Stripe page should not leave a timer running for the rest
   * of the session.
   */
  const pollCheckout = useCallback(
    (attemptId: string, startedAt: number, generation: number) => {
      if (pollTimer.current !== null) window.clearTimeout(pollTimer.current);
      pollTimer.current = window.setTimeout(() => {
        void (async () => {
          if (!mounted.current || generation !== pollGeneration.current) return;
          try {
            const state = await api.billingCheckoutState(attemptId);
            if (!mounted.current || generation !== pollGeneration.current) return;
            if (state !== 'open') {
              setAwaitingPayment(null);
              // The entitlement is what actually matters, and it comes from the
              // webhook rather than from this attempt's state.
              refresh();
              return;
            }
          } catch {
            // A failed poll is not a failed payment. Keep asking.
          }
          if (!mounted.current || generation !== pollGeneration.current) return;
          if (Date.now() - startedAt > POLL_TIMEOUT_MS) {
            setAwaitingPayment(null);
            setError(
              'This is taking longer than expected. If you completed the payment, use Refresh in a moment — it can take a short while to arrive.',
            );
            return;
          }
          pollCheckout(attemptId, startedAt, generation);
        })();
      }, POLL_INTERVAL_MS);
    },
    [refresh],
  );

  const buy = useCallback(
    (tier: BillingTier, method: PaymentMethod = 'card') => {
      pollGeneration.current += 1;
      const generation = pollGeneration.current;
      if (pollTimer.current !== null) window.clearTimeout(pollTimer.current);
      pollTimer.current = null;
      setBusy(true);
      setError(null);
      void (async () => {
        try {
          const attemptId = await api.billingOpenCheckout(tier, method);
          if (!mounted.current || generation !== pollGeneration.current) return;
          setAwaitingPayment(tier);
          pollCheckout(attemptId, Date.now(), generation);
        } catch (cause) {
          if (mounted.current && generation === pollGeneration.current) {
            setError(describeError(cause));
          }
        } finally {
          if (mounted.current && generation === pollGeneration.current) {
            setBusy(false);
          }
        }
      })();
    },
    [pollCheckout],
  );

  /**
   * Card, invoices and cancellation, all on Stripe's own pages.
   *
   * No success state to show: the browser opens, and anything that changes
   * there reaches us through a webhook rather than through the user coming
   * back. Refreshing afterwards is how the panel catches up.
   */
  const openPortal = useCallback(() => {
    setBusy(true);
    setError(null);
    void (async () => {
      try {
        await api.billingOpenPortal();
      } catch (cause) {
        if (mounted.current) setError(describeError(cause));
      } finally {
        if (mounted.current) setBusy(false);
      }
    })();
  }, []);

  const reopenCheckout = useCallback(() => {
    void api.billingReopenCheckout().catch((cause: unknown) => {
      if (mounted.current) setError(describeError(cause));
    });
  }, []);

  /**
   * Stop waiting, and stop polling with it.
   *
   * The Stripe session is left alone rather than cancelled: it expires on its
   * own, and somebody who pressed this by mistake can still finish paying in a
   * tab that is already open.
   */
  const cancelCheckout = useCallback(() => {
    pollGeneration.current += 1;
    if (pollTimer.current !== null) window.clearTimeout(pollTimer.current);
    pollTimer.current = null;
    setAwaitingPayment(null);
    void api.billingCancelCheckout().catch(() => {
      // Forgetting a URL cannot meaningfully fail, and there is nothing the
      // user could do about it if it did.
    });
  }, []);

  const dismissError = useCallback(() => setError(null), []);

  return {
    snapshot,
    busy,
    error,
    awaitingPayment,
    refresh,
    activateDevice,
    buy,
    openPortal,
    reopenCheckout,
    cancelCheckout,
    dismissError,
  };
}
