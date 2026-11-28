/**
 * The plan, and how to change it.
 *
 * Main window only. It is deliberately not importable from the ticker or answer
 * overlays: those sit on top of somebody else's screen share during a live
 * interview, and a plan or payment prompt appearing there would be the single
 * worst place in this application to put one.
 *
 * Two things this panel does NOT do, both on purpose:
 *
 * - it never names a price to the backend. The buttons send a tier and nothing
 *   else, so there is no field a compromised renderer could lie in;
 * - it never treats the browser coming back as payment. Entitlement arrives
 *   through a verified Stripe webhook, so the panel polls the service rather
 *   than believing a redirect.
 *
 * Tax copy: Qendryx is not registered for Thai VAT, so there is no VAT line,
 * no registration number, and no "VAT included" claim anywhere here. Prices are
 * configured tax-inclusive, which means the number shown is the whole number —
 * which is what the copy says, without asserting a tax treatment.
 */

import { useState, type JSX } from 'react';

import {
  billingStateLabel,
  OFFERED_TIERS,
  PAYMENT_OPTIONS,
  PLAN_COPY,
  type PaymentMethod,
  type BillingSnapshot,
  type BillingTier,
} from '../lib/types';
import type { BillingController } from '../lib/useBilling';
import { useDialog } from '../lib/useDialog';

export interface BillingPanelProps {
  billing: BillingController;
}

export function BillingPanel({ billing }: BillingPanelProps): JSX.Element | null {
  const { snapshot, busy, error, awaitingPayment } = billing;
  const [choosing, setChoosing] = useState(false);
  const [confirmingTransfer, setConfirmingTransfer] = useState(false);

  // `null` means not yet known rather than "no plan", so nothing is rendered
  // until the first answer — otherwise an active plan shows "No plan yet" for a
  // frame on every open.
  if (!snapshot) return null;
  // Billing is not configured in this build. Not an error, and not something to
  // explain to somebody who never asked about it.
  if (!snapshot.enabled) return null;

  return (
    <section className="billing" aria-labelledby="billing-heading">
      <h3 id="billing-heading" className="billing__heading">
        Plan
      </h3>

      <p className="billing__state" aria-live="polite">
        {billingStateLabel(snapshot)}
      </p>

      {snapshot.tier ? (
        <p className="billing__detail">{PLAN_COPY[snapshot.tier].detail}</p>
      ) : (
        <p className="billing__detail">
          Choose a plan to start using interviews and training on this machine.
        </p>
      )}

      <MeteringIndicator snapshot={snapshot} />
      <DeviceRow
        snapshot={snapshot}
        busy={busy}
        onActivate={() => billing.activateDevice(false)}
        onTransfer={() => setConfirmingTransfer(true)}
      />

      {awaitingPayment ? (
        <AwaitingPayment onReopen={billing.reopenCheckout} onCancel={billing.cancelCheckout} />
      ) : null}

      {error ? (
        <div className="billing__error" role="alert">
          <p>{error}</p>
          <button type="button" onClick={billing.dismissError}>
            Dismiss
          </button>
        </div>
      ) : null}

      {snapshot.problem ? (
        <p className="billing__problem" role="status">
          {snapshot.problem}
        </p>
      ) : null}

      <div className="billing__actions">
        <button
          type="button"
          onClick={() => setChoosing(true)}
          disabled={busy || awaitingPayment !== null}
        >
          {snapshot.tier ? 'Change plan' : 'Choose a plan'}
        </button>
        {snapshot.tier ? (
          <button type="button" onClick={billing.openPortal} disabled={busy}>
            Manage payment
          </button>
        ) : null}
        <button type="button" onClick={billing.refresh} disabled={busy}>
          {busy ? 'Checking…' : 'Refresh'}
        </button>
      </div>

      {choosing ? (
        <PlanDialog
          current={snapshot.tier}
          busy={busy}
          onChoose={(tier, method) => {
            setChoosing(false);
            billing.buy(tier, method);
          }}
          onClose={() => setChoosing(false)}
        />
      ) : null}

      {confirmingTransfer ? (
        <TransferDialog
          busy={busy}
          onConfirm={() => {
            setConfirmingTransfer(false);
            billing.activateDevice(true);
          }}
          onClose={() => setConfirmingTransfer(false)}
        />
      ) : null}
    </section>
  );
}

/**
 * Waiting for a payment that is happening in the browser.
 *
 * With a way back to it. The page is opened once and then lives in a browser
 * this application does not control — somebody who closes the tab, by accident
 * or to look something up, otherwise has no route back to a payment they have
 * already started, and no way to stop waiting either. Reopening returns to the
 * *same* Stripe session rather than starting a second one that could also be
 * paid.
 */
function AwaitingPayment({
  onReopen,
  onCancel,
}: {
  onReopen?: (() => void) | undefined;
  onCancel?: (() => void) | undefined;
}): JSX.Element {
  return (
    <div className="billing__waiting" role="status">
      <p>
        Finish the payment in your browser. This updates on its own once it has
        gone through — you do not need to come back and press anything.
      </p>
      <div className="billing__waiting-actions">
        {onReopen ? (
          <button type="button" className="link" onClick={onReopen}>
            Closed the tab? Open the payment page again
          </button>
        ) : null}
        {onCancel ? (
          <button type="button" className="link" onClick={onCancel}>
            Stop waiting
          </button>
        ) : null}
      </div>
    </div>
  );
}

/**
 * Whether the meter is running, and for what.
 *
 * Only shown for pay-as-you-go, because it is only true for pay-as-you-go —
 * telling a Lifetime user that a clock is running would be both wrong and
 * alarming.
 */
function MeteringIndicator({ snapshot }: { snapshot: BillingSnapshot }): JSX.Element | null {
  if (snapshot.tier !== 'pay_as_you_go') return null;
  if (!snapshot.metering) {
    return <p className="billing__meter billing__meter--idle">Not billing right now.</p>;
  }
  const what = snapshot.modeFlags.includes('training')
    ? snapshot.modeFlags.includes('interview')
      ? 'an interview and a training session'
      : 'a training session'
    : 'an interview';
  return (
    <p className="billing__meter billing__meter--live" role="status" aria-live="polite">
      Billing for {what}.
    </p>
  );
}

function DeviceRow({
  snapshot,
  busy,
  onActivate,
  onTransfer,
}: {
  snapshot: BillingSnapshot;
  busy: boolean;
  onActivate: () => void;
  onTransfer: () => void;
}): JSX.Element | null {
  if (snapshot.deviceActive) {
    return (
      <p className="billing__device">
        This machine is the active device.
        {snapshot.tier === 'lifetime' ? (
          <>
            {' '}
            <button type="button" className="link" onClick={onTransfer} disabled={busy}>
              Move it to another machine
            </button>
          </>
        ) : null}
      </p>
    );
  }
  return (
    <p className="billing__device">
      This machine is not activated yet.{' '}
      <button type="button" className="link" onClick={onActivate} disabled={busy}>
        Activate it
      </button>
    </p>
  );
}

/**
 * The tier chooser.
 *
 * Focus moves into the dialog on open and returns to whatever opened it on
 * close, Escape closes it, and Tab is trapped inside — a dialog somebody can
 * tab out of but not see is worse than no dialog.
 */
/**
 * Exported because the plan guard shows this same dialog when somebody tries to
 * do something that needs a plan. One chooser, one set of prices, one checkout
 * path — a second copy would be the one that goes stale.
 */
export function PlanDialog({
  current,
  busy,
  awaiting,
  reason,
  onChoose,
  onReopen,
  onCancelWait,
  onClose,
}: {
  current: BillingTier | null;
  busy: boolean;
  /** Set while a checkout is open in the browser, so the dialog can wait. */
  awaiting?: BillingTier | null;
  /** Why the dialog opened, when it was not the user asking for it. */
  reason?: string;
  /** The method decides the currency with it, so they are chosen together. */
  onChoose: (tier: BillingTier, method: PaymentMethod) => void;
  onReopen?: (() => void) | undefined;
  onCancelWait?: (() => void) | undefined;
  onClose: () => void;
}): JSX.Element {
  const ref = useDialog(onClose);

  return (
    <div className="modal" onMouseDown={onClose}>
      <div
        className="modal__panel"
        role="dialog"
        aria-modal="true"
        aria-labelledby="plan-dialog-title"
        ref={ref}
        onMouseDown={(event) => event.stopPropagation()}
      >
        <h4 id="plan-dialog-title">Choose a plan</h4>
        {reason ? <p className="dialog__reason">{reason}</p> : null}
        {awaiting ? <AwaitingPayment onReopen={onReopen} onCancel={onCancelWait} /> : null}
        <ul className="plan-list">
          {OFFERED_TIERS.map((tier) => (
            <li key={tier} className="plan">
              <div className="plan__head">
                <span className="plan__name">{PLAN_COPY[tier].name}</span>
              </div>
              <p className="plan__detail">{PLAN_COPY[tier].detail}</p>

              {/* Two ways to buy the same thing, presented as equals.
                  PromptPay is not a fallback for a declined card — it is the
                  primary method in Thailand, and offering it only after a
                  failure would put the people it exists for through the
                  failure first. */}
              <div className="pay-options">
                {PAYMENT_OPTIONS.map((option) => (
                  <button
                    key={option.method}
                    type="button"
                    className="pay-option"
                    onClick={() => onChoose(tier, option.method)}
                    disabled={busy || current === tier}
                  >
                    <span className="pay-option__head">
                      <span className="pay-option__label">{option.label}</span>
                      <span className="pay-option__price">{option.price}</span>
                    </span>
                    <span className="pay-option__detail">{option.detail}</span>
                  </button>
                ))}
              </div>
              {current === tier ? <p className="note">This is your current plan.</p> : null}
            </li>
          ))}
        </ul>
        <p className="note">
          The price shown is the total you pay, in the currency shown. Payment is
          handled by Stripe in your browser; this application never sees your card
          details or your banking app.
        </p>
        <div className="modal__actions">
          <button type="button" onClick={onClose}>
            Cancel
          </button>
        </div>
      </div>
    </div>
  );
}

/**
 * Moving the single Lifetime device.
 *
 * Asks first, and says plainly what happens to the other machine. This is the
 * one action here that takes something away from somewhere else.
 */
function TransferDialog({
  busy,
  onConfirm,
  onClose,
}: {
  busy: boolean;
  onConfirm: () => void;
  onClose: () => void;
}): JSX.Element {
  const ref = useDialog(onClose);

  return (
    <div className="modal" onMouseDown={onClose}>
      <div
        className="modal__panel"
        role="dialog"
        aria-modal="true"
        aria-labelledby="transfer-dialog-title"
        ref={ref}
        onMouseDown={(event) => event.stopPropagation()}
      >
        <h4 id="transfer-dialog-title">Move this plan to this machine?</h4>
        <p>
          Lifetime covers one active machine at a time. Moving it here means the
          machine that has it now will stop being able to start interviews. You
          can move it back whenever you like.
        </p>
        <div className="modal__actions">
          <button type="button" onClick={onClose}>
            Cancel
          </button>
          <button type="button" onClick={onConfirm} disabled={busy}>
            Move it here
          </button>
        </div>
      </div>
    </div>
  );
}

/* The focus-trapping hook these dialogs use now lives in `lib/useDialog`, so
   the vault dialogs get the same behaviour rather than a second copy of it. */
