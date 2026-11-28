import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

import { money, rateExplanation } from '../components/UsageMeter';
import {
  billingStateLabel,
  OFFERED_TIERS,
  PAYMENT_OPTIONS,
  PLAN_COPY,
  type BillingSnapshot,
  type BillingState,
  type BillingTier,
} from './types';

const here = dirname(fileURLToPath(import.meta.url));
const src = join(here, '..');

/** Source with `/* *&#47;` and `//` comments removed. */
function withoutComments(source: string): string {
  return source.replace(/\/\*[\s\S]*?\*\//g, ' ').replace(/^\s*\/\/.*$/gm, ' ');
}

/**
 * The same formatter the meter uses.
 *
 * Compared against this rather than against a literal, because the counter
 * deliberately renders in the reader's own locale — "0,18 $" is correct in
 * Germany, and pinning the string would fail there for a reason that has
 * nothing to do with the price.
 */
function usd(amount: number): string {
  return amount.toLocaleString(undefined, {
    style: 'currency',
    currency: 'USD',
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
}

function snapshot(extra: Partial<BillingSnapshot> = {}): BillingSnapshot {
  return {
    enabled: true,
    tier: null,
    state: 'inactive',
    deviceActive: false,
    metering: false,
    activeMs: 0,
    milliCentsPerSecond: null,
    modeFlags: [],
    problem: null,
    retryable: false,
    ...extra,
  };
}

describe('what the plan line says', () => {
  it('says there is no plan when there is none, rather than naming a state', () => {
    expect(billingStateLabel(snapshot())).toBe('No plan yet');
  });

  it('names the plan and its state together', () => {
    expect(billingStateLabel(snapshot({ tier: 'lifetime', state: 'active' }))).toBe(
      'Lifetime — active',
    );
    expect(billingStateLabel(snapshot({ tier: 'pay_as_you_go', state: 'active' }))).toBe(
      'Pay as you go — active',
    );
  });

  /**
   * `past_due` is the case worth being careful about. The account still exists
   * and updating a card fixes it, so it must not read as though the plan is
   * gone — that would send somebody to buy a second one.
   */
  it('does not make an overdue payment read like a cancellation', () => {
    const label = billingStateLabel(snapshot({ tier: 'lifetime', state: 'past_due' }));
    expect(label).toContain('overdue');
    expect(label.toLowerCase()).not.toContain('cancel');
    expect(label.toLowerCase()).not.toContain('expired');
  });

  it('has a distinct sentence for every state', () => {
    const states: BillingState[] = ['active', 'inactive', 'past_due', 'suspended'];
    const labels = states.map((state) => billingStateLabel(snapshot({ tier: 'lifetime', state })));
    expect(new Set(labels).size).toBe(states.length);
  });
});

describe('the plan copy', () => {
  /**
   * Qendryx is not registered for Thai VAT. The copy must therefore not carry a
   * VAT line, a registration number, or a "tax included" claim — asserting a tax
   * treatment we do not have is the specific thing SPEC.md forbids.
   */
  it('makes no tax claim anywhere', () => {
    // Comments are stripped first. The rule is about what a user reads, and the
    // panel's own header comment necessarily names VAT in order to explain why
    // none is claimed — a check that tripped on that would be testing the
    // documentation rather than the interface.
    const panel = withoutComments(readFileSync(join(src, 'components/BillingPanel.tsx'), 'utf8'));
    const copy = [
      ...Object.values(PLAN_COPY).flatMap((plan) => [plan.name, plan.price, plan.detail]),
      panel,
    ].join(' ');
    for (const forbidden of [/\bVAT\b/i, /\bsales tax\b/i, /\btax[- ]inclusive\b/i, /\bGST\b/i]) {
      expect(copy).not.toMatch(forbidden);
    }
  });

  it('states the agreed prices', () => {
    // Set against the market rather than picked: lifetime access in this
    // category runs $799 to $999.50, and the monthly rivals ask $89 to $150.
    // SecondBrain sits under the floor because those products bundle
    // inference and this one runs on the user's own key or entirely locally.
    //
    // The billing service enforces the same number against the pinned Stripe
    // Price and refuses to start if they disagree, so this is not the only
    // guard — but it is the one that catches the copy being edited alone.
    expect(PLAN_COPY.lifetime.price).toBe('USD 199.00');
    // Raised from 0.08 once a minute was measured rather than estimated. Two
    // transcription streams alone cost 0.034 a minute before a single model
    // call, and a real interview runs 0.060 to 0.111 — so the old price lost
    // money on anything busier than a quiet session.
    expect(PLAN_COPY.pay_as_you_go.price).toBe('USD 0.18 per active minute');
  });

  it('says what the metered minute actually buys', () => {
    // The question somebody asks before agreeing to a per-minute charge is
    // "per minute of what, and what else will I be billed for". Answering it
    // in the copy is cheaper than answering it in support.
    const detail = PLAN_COPY.pay_as_you_go.detail;
    expect(detail).toContain('actually running');
    expect(detail).toContain('included');
  });

  it('draws a counter that agrees with the price it quotes', () => {
    // The counter and the copy are computed from different constants in
    // different crates. A user who watches the meter for a minute and reads
    // the price should see the same number, and this is what says so.
    //
    // 300 millicents a second is the rate the billing service pins against
    // Stripe; if that constant moves, this fails rather than the customer
    // finding out from an invoice.
    const RATE = 300;
    expect(money(60, RATE)).toBe(usd(0.18));
    expect(money(600, RATE)).toBe(usd(1.8));
    expect(PLAN_COPY.pay_as_you_go.price).toContain('0.18');
  });

  it('carries a partial second rather than charging it', () => {
    // What the service bills, and the reason the counter never runs ahead of
    // the invoice.
    expect(money(59.9, 300)).toBe(money(59, 300));
    expect(money(-5, 300)).toBe(money(0, 300));
  });

  it('explains the rate from the rate itself, not from a written-out figure', () => {
    // The explanation and the counter are computed from one number, so a price
    // change cannot leave the explanation quoting last month's figure. That is
    // the failure the whole chain of constants exists to prevent, and this is
    // the last link in it.
    expect(rateExplanation(300)).toContain(usd(0.18));
    expect(rateExplanation(133)).toContain(usd(0.08));
    // And it answers the two questions somebody actually has.
    expect(rateExplanation(300)).toContain('included');
    expect(rateExplanation(300)).toContain('estimate');
  });

  it('covers every tier, so the chooser can never render an empty list', () => {
    const tiers: BillingTier[] = ['lifetime', 'pay_as_you_go'];
    for (const tier of tiers) {
      expect(PLAN_COPY[tier].name.length).toBeGreaterThan(0);
      expect(PLAN_COPY[tier].detail.length).toBeGreaterThan(0);
    }
  });
});

/**
 * One payment, no ongoing cost.
 *
 * The metered tier still exists in full — clock, capability, meter, invoice —
 * and is deliberately not on sale. These pin that it stays that way, because
 * the machinery being present is exactly what would make re-offering it an
 * accident rather than a decision.
 */
describe('what is actually on sale', () => {
  it('offers Lifetime and nothing else', () => {
    expect([...OFFERED_TIERS]).toEqual(['lifetime']);
  });

  it('is never empty, or the chooser would have nothing to show', () => {
    expect(OFFERED_TIERS.length).toBeGreaterThan(0);
  });

  it('promises no further cost, and the copy says so', () => {
    const detail = PLAN_COPY.lifetime.detail.toLowerCase();
    expect(detail).toContain('one payment');
    expect(detail).toMatch(/no subscription|nothing further/);
  });

  it('is refused by the backend too, not only hidden in the chooser', () => {
    // A renderer asking for the unsold tier would otherwise open a real Stripe
    // subscription for a plan this product does not sell.
    const ipc = readFileSync(join(src, '../src-tauri/src/ipc.rs'), 'utf8');
    const command = ipc.split('pub async fn billing_open_checkout')[1] ?? '';
    expect(command).toContain('pay_as_you_go');
    expect(command).toContain('not on sale');
  });
});

/**
 * The overlays sit on top of whatever the user is sharing during a live
 * interview. A plan panel or a payment prompt appearing there would be the
 * worst place in this application for one, so the rule is that they cannot
 * even reach the code.
 *
 * Checked by reading the entry points rather than by rendering, because the
 * property is "cannot appear", and something that is never imported cannot.
 */
describe('billing never reaches an overlay', () => {
  const OVERLAYS = ['windows/Ticker.tsx', 'windows/Answer.tsx'];

  it.each(OVERLAYS)('%s imports nothing billing-related', (entry) => {
    const source = readFileSync(join(src, entry), 'utf8');
    expect(source).not.toContain('BillingPanel');
    expect(source).not.toContain('useBilling');
    expect(source).not.toContain('billing');
  });

  it('is present in the main window, so the check above is meaningful', () => {
    // Without this, deleting billing from the UI entirely would make every test
    // above pass — exactly the kind of green suite that proves nothing.
    //
    // The main window reaches the plan panel through the dashboard rather than
    // importing it directly, so this asserts the route rather than one import.
    const main = readFileSync(join(src, 'windows/MainWindow.tsx'), 'utf8');
    expect(main).toContain('Dashboard');
    expect(main).toContain('useBilling');
    const dashboard = readFileSync(join(src, 'components/Dashboard.tsx'), 'utf8');
    expect(dashboard).toContain('BillingPanel');
  });
});

/**
 * The renderer must never be able to name a price, a quantity, a Stripe object
 * or an amount to the backend: the whole point of the tier-only contract is
 * that there is no field to lie in.
 */
describe('the IPC surface cannot spend money', () => {
  const ipc = readFileSync(join(src, 'lib/ipc.ts'), 'utf8');
  const billingCalls = ipc
    .split('\n')
    .filter((line) => line.includes('billing_'))
    .join('\n');

  it('sends nothing but a tier, a transfer flag and an attempt id', () => {
    expect(billingCalls).not.toMatch(/price/i);
    expect(billingCalls).not.toMatch(/amount/i);
    expect(billingCalls).not.toMatch(/quantity/i);
    expect(billingCalls).not.toMatch(/customer/i);
    expect(billingCalls).not.toMatch(/cus_|price_|prod_|sk_/);
  });

  it('has a wrapper for every billing command the panel needs', () => {
    for (const call of [
      'billing_status',
      'billing_refresh',
      'billing_activate_device',
      'billing_open_checkout',
      'billing_checkout_state',
      'billing_open_portal',
    ]) {
      expect(billingCalls).toContain(call);
    }
  });
});

describe('checkout polling generations', () => {
  const hook = readFileSync(join(src, 'lib/useBilling.ts'), 'utf8');
  const buy = hook
    .split('const buy = useCallback(')[1]
    ?.split('const openPortal = useCallback')[0];
  const checkoutFailureHandler = buy?.split('} catch (cause) {')[1]?.split('} finally {')[0];
  const checkoutFinally = buy?.split('} finally {')[1]?.split('})();')[0];

  it('ignores stale checkout failures after a newer checkout or cancel', () => {
    expect(buy).toContain('generation !== pollGeneration.current');
    expect(checkoutFailureHandler).toContain(
      'if (mounted.current && generation === pollGeneration.current)',
    );
    expect(checkoutFailureHandler).toContain('setError(describeError(cause))');
  });

  it('does not let a stale checkout clear a newer busy state', () => {
    expect(checkoutFinally).toContain(
      'if (mounted.current && generation === pollGeneration.current)',
    );
    expect(checkoutFinally).toContain('setBusy(false)');
  });
});


/**
 * Thai cards fail often on international card rails. PromptPay is what people
 * there actually use, so it is offered as an equal way to buy rather than as
 * something to try after a card has already been declined.
 */
describe('how somebody can pay', () => {
  it('offers card and PromptPay', () => {
    expect(PAYMENT_OPTIONS.map((option) => option.method)).toEqual(['card', 'prompt_pay']);
  });

  it('quotes each method in the currency it settles in', () => {
    // PromptPay settles only in baht. A dollar figure beside it would be a
    // number the customer never gets charged.
    const card = PAYMENT_OPTIONS.find((option) => option.method === 'card');
    const promptpay = PAYMENT_OPTIONS.find((option) => option.method === 'prompt_pay');

    expect(card?.price).toBe('USD 199.00');
    expect(promptpay?.price).toBe('THB 6,590.00');
  });

  it('never shows the same currency twice', () => {
    // Two options in one currency would make the choice about the method only,
    // which is not what is being chosen.
    const currencies = PAYMENT_OPTIONS.map((option) => option.price.split(' ')[0]);
    expect(new Set(currencies).size).toBe(currencies.length);
  });

  it('tells a Thai customer that a declined card is expected, not their fault', () => {
    const promptpay = PAYMENT_OPTIONS.find((option) => option.method === 'prompt_pay');
    expect(promptpay?.detail).toContain('declined');
    expect(promptpay?.detail).toContain('not a problem with your bank');
  });

  it('describes every option well enough to choose between them', () => {
    for (const option of PAYMENT_OPTIONS) {
      expect(option.label.length).toBeGreaterThan(0);
      expect(option.detail.endsWith('.')).toBe(true);
      expect(option.price).toMatch(/^(USD|THB) [\d,]+\.\d{2}$/);
    }
  });

  it('quotes the dollar price the plan copy quotes', () => {
    // Two places name the dollar figure; they must be one number.
    const card = PAYMENT_OPTIONS.find((option) => option.method === 'card');
    expect(card?.price).toBe(PLAN_COPY.lifetime.price);
  });
});
