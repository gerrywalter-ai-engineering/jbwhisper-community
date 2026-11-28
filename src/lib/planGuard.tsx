/**
 * One place that answers "may this run, and if not, what do we do about it?"
 *
 * The rule is that anything needing a plan goes through `requirePlan`. Not a
 * check copied into each button — those drift, and the one somebody forgets is
 * the one a user finds. This is the single mechanism, and adding a protected
 * feature later means wrapping its action rather than remembering a rule.
 *
 *     const { requirePlan } = usePlanGuard();
 *     requirePlan(() => startInterview());
 *
 * With a plan, the action runs immediately and this costs nothing. Without one,
 * the action is **held**, the plan chooser opens, and once a plan goes active
 * the original action runs on its own. Nobody is sent to a settings page, told
 * to "select a plan first", or made to find their way back to what they were
 * doing — the interruption ends where it started.
 *
 * Two ways in, deliberately:
 *
 * 1. `requirePlan` — the front door, for anything that knows it needs a plan.
 * 2. `interceptNoPlan` — the backstop, for a call that reached Rust anyway and
 *    came back `no_plan`. The backend gates independently of this, so the two
 *    must agree on what happens next, and this is how a path nobody wrapped
 *    still gets a dialog instead of a raw error.
 */

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type JSX,
  type ReactNode,
} from 'react';

import { PlanDialog } from '../components/BillingPanel';
import { IpcError } from './ipc';
import type { BillingSnapshot, BillingTier } from './types';
import type { BillingController } from './useBilling';

export interface PlanGuard {
  /** Whether a plan is active, or billing is off and nothing is required. */
  hasPlan: boolean;
  /**
   * Run `action` if a plan allows it, otherwise ask for one and run it after.
   *
   * The action is held rather than dropped, so a user who chooses a plan lands
   * back in the flow they started.
   */
  requirePlan: (action: () => void) => void;
  /**
   * Turn a backend `no_plan` refusal into the same dialog.
   *
   * Returns `true` when it handled the error, so a caller can stop treating it
   * as a failure. Pass the action to retry once a plan is active.
   */
  interceptNoPlan: (error: unknown, retry?: () => void) => boolean;
}

const PlanGuardContext = createContext<PlanGuard | null>(null);

/**
 * Whether work is permitted right now.
 *
 * Mirrors `Billing::permits_work` in Rust exactly, including the part that
 * matters most: **billing off means everything is permitted**. An install with
 * no billing service must behave as it did before billing existed, and a guard
 * that fails closed against a service that is not configured would lock people
 * out of their own application.
 */
export function planPermitsWork(snapshot: BillingSnapshot | null): boolean {
  if (!snapshot) return true; // not known yet; the backend is still the gate
  if (!snapshot.enabled) return true;
  return snapshot.tier !== null && snapshot.state === 'active';
}

export function PlanGuardProvider({
  billing,
  children,
}: {
  billing: BillingController;
  children: ReactNode;
}): JSX.Element {
  const [asking, setAsking] = useState(false);
  // The thing the user was actually trying to do. A ref rather than state
  // because running it must not depend on a render having happened.
  const pending = useRef<(() => void) | null>(null);
  const hasPlan = planPermitsWork(billing.snapshot);

  const requirePlan = useCallback(
    (action: () => void) => {
      if (planPermitsWork(billing.snapshot)) {
        action();
        return;
      }
      pending.current = action;
      setAsking(true);
    },
    [billing.snapshot],
  );

  const interceptNoPlan = useCallback((error: unknown, retry?: () => void) => {
    if (!(error instanceof IpcError) || error.kind !== 'no_plan') return false;
    pending.current = retry ?? null;
    setAsking(true);
    return true;
  }, []);

  /**
   * Resume once a plan is genuinely active.
   *
   * Keyed on the entitlement, not on the dialog closing: the plan arrives
   * through a verified Stripe webhook some seconds after checkout, so resuming
   * when the dialog closes would run the action before the plan existed and
   * fail for the same reason all over again.
   */
  useEffect(() => {
    if (!hasPlan) return;
    setAsking(false);
    const action = pending.current;
    pending.current = null;
    action?.();
  }, [hasPlan]);

  const dismiss = useCallback(() => {
    // Cancelling drops the held action. Silently running it later, after
    // somebody decided not to buy anything, would be the wrong surprise.
    pending.current = null;
    setAsking(false);
  }, []);

  const value = useMemo<PlanGuard>(
    () => ({ hasPlan, requirePlan, interceptNoPlan }),
    [hasPlan, requirePlan, interceptNoPlan],
  );

  return (
    <PlanGuardContext.Provider value={value}>
      {children}
      {asking ? (
        <PlanDialog
          current={billing.snapshot?.tier ?? null}
          busy={billing.busy}
          awaiting={billing.awaitingPayment}
          reason="An interview needs an active plan. Choose one to carry on."
          onChoose={(tier: BillingTier) => billing.buy(tier)}
          onReopen={billing.reopenCheckout}
          onCancelWait={billing.cancelCheckout}
          onClose={dismiss}
        />
      ) : null}
    </PlanGuardContext.Provider>
  );
}

export function usePlanGuard(): PlanGuard {
  const guard = useContext(PlanGuardContext);
  if (!guard) {
    throw new Error('usePlanGuard must be used inside a PlanGuardProvider');
  }
  return guard;
}
