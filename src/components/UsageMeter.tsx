/**
 * What this session has cost so far, in the header.
 *
 * Two numbers, always together: how long the clock has been running, and what
 * that comes to. Showing the time without the money would be the wrong half —
 * the reason somebody wants a counter on a metered plan is to know what they
 * are spending, not how long they have been sitting there.
 *
 * The elapsed figure comes from Rust, not from a timer here. A renderer
 * counting its own seconds drifts from the clock that is actually billed, and a
 * counter that disagrees with the invoice is worse than no counter at all.
 *
 * It is an estimate even so, and says so: the server's receipt time is what is
 * charged, and the desktop cannot know it between heartbeats. The estimate is
 * accurate to a few seconds, which is the right precision for a number whose
 * job is "am I spending more than I meant to".
 */

import type { JSX } from 'react';

import type { BillingSnapshot } from '../lib/types';

export interface UsageMeterProps {
  snapshot: BillingSnapshot | null;
}

export function UsageMeter({ snapshot }: UsageMeterProps): JSX.Element | null {
  // Nothing to say when billing is off, when no clock is running, or on a plan
  // that does not charge by time. A Lifetime session has a duration and no
  // running cost, and putting a price on it would be a lie.
  if (!snapshot?.enabled || !snapshot.metering) return null;

  const seconds = Math.floor(snapshot.activeMs / 1000);
  const rate = snapshot.milliCentsPerSecond;

  return (
    <div className="usage-meter" role="status" aria-live="off">
      <span className="usage-meter__dot" aria-hidden="true" />
      <span className="usage-meter__time" aria-label={`Billing for ${spokenDuration(seconds)}`}>
        {clockDuration(seconds)}
      </span>
      {rate === null ? null : (
        <>
          <span className="usage-meter__separator" aria-hidden="true">
            ·
          </span>
          {/* The rate, on hover rather than always on screen. Somebody watching
              a number climb wants to know what it is climbing at, and the
              answer is derived from the same rate the number is computed from
              so the two can never disagree. */}
          <span className="usage-meter__cost" title={rateExplanation(rate)}>
            {money(seconds, rate)}
          </span>
        </>
      )}
    </div>
  );
}

/**
 * `m:ss` under an hour, `h:mm:ss` above it.
 *
 * Interviews run tens of minutes, so minutes lead. Padding the leading unit
 * would make a two-minute session read as `02:11`, which looks like a
 * stopwatch rather than a duration.
 */
export function clockDuration(totalSeconds: number): string {
  const safe = Math.max(0, Math.floor(totalSeconds));
  const hours = Math.floor(safe / 3600);
  const minutes = Math.floor((safe % 3600) / 60);
  const seconds = safe % 60;
  const pad = (value: number) => String(value).padStart(2, '0');
  return hours > 0 ? `${hours}:${pad(minutes)}:${pad(seconds)}` : `${minutes}:${pad(seconds)}`;
}

/** The same duration as a sentence, for a screen reader. */
export function spokenDuration(totalSeconds: number): string {
  const safe = Math.max(0, Math.floor(totalSeconds));
  const minutes = Math.floor(safe / 60);
  const seconds = safe % 60;
  const parts: string[] = [];
  if (minutes > 0) parts.push(`${minutes} minute${minutes === 1 ? '' : 's'}`);
  if (seconds > 0 || minutes === 0) parts.push(`${seconds} second${seconds === 1 ? '' : 's'}`);
  return parts.join(' ');
}

/**
 * Cost so far, in dollars.
 *
 * The rate arrives as thousandths of a cent per second so the arithmetic is
 * integer until the last step — a float rate would let this drift from the
 * amount Stripe computes, and the two numbers being different is exactly the
 * thing somebody would write in to complain about.
 *
 * Only completed seconds count, which is what the service bills: a partial
 * second is carried, not charged.
 */
export function money(seconds: number, milliCentsPerSecond: number): string {
  const milliCents = Math.max(0, Math.floor(seconds)) * milliCentsPerSecond;
  const dollars = milliCents / 100_000;
  return dollars.toLocaleString(undefined, {
    style: 'currency',
    currency: 'USD',
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
}

/**
 * What the counter is counting at, said in full.
 *
 * Derived from the rate the counter itself uses rather than written out, so a
 * price change cannot leave the explanation quoting last month's figure — the
 * failure this whole chain of constants exists to prevent.
 */
export function rateExplanation(milliCentsPerSecond: number): string {
  const perMinute = (milliCentsPerSecond * 60) / 100_000;
  const rate = perMinute.toLocaleString(undefined, {
    style: 'currency',
    currency: 'USD',
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
  return `${rate} per active minute. Transcription and every model are included. An estimate — the invoice is what is charged.`;
}
