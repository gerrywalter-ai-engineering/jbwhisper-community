/**
 * The plan, what is left of it, and what is locked — under the header, on
 * every tab.
 *
 * Only an expression of the server's decision: the buttons here open JobBlynt
 * or point at the own-key settings, and every refusal is made again in Rust and
 * on the server. Quota running out locks the one feature it belongs to; the
 * account, the plans and the key settings always stay reachable.
 */
import type { JSX } from 'react';

import { api } from '../lib/ipc';
import { clock, type EntitlementsState } from '../lib/useEntitlements';
import type { EntitlementSnapshot } from '../lib/types';
import { COMMUNITY, PRO_LINE, communityApi, type CommunityStatus } from '../lib/edition';
import { useEffect, useState } from 'react';

const PLAN_NAME: Record<string, string> = { free: 'Free', essentials: 'Essentials', premium: 'Premium', admin: 'Admin' };
const FEATURE_NAME: Record<string, string> = { live: 'Live Interview', training: 'AI Training', 'interview.live': 'Live Interview', 'training.use': 'AI Training' };

function secondsLeft(snapshot: EntitlementSnapshot, permission: string): number | null {
  const usage = snapshot.permissions[permission]?.usage.find((u) => u.unit === 'seconds');
  return usage ? usage.remaining : null;
}

export function EntitlementStrip({
  state,
  onOpenModels,
}: {
  state: EntitlementsState;
  onOpenModels: () => void;
}): JSX.Element | null {
  const { snapshot, sessions, stopped, warning, dismiss } = state;
  if (COMMUNITY) return <CommunityStrip onOpenKeys={onOpenModels} />;
  if (!snapshot) return null;

  const locked = !snapshot.permissions['app.access']?.allowed;
  const promotion = snapshot.promotions[0];
  const tokens = snapshot.permissions['ai.hosted']?.usage.find((u) => u.unit === 'tokens');
  const ownKey = snapshot.provider.mode === 'byok';
  const hostedGone = !snapshot.provider.hosted;

  const meters = (['interview.live', 'training.use'] as const)
    .map((permission) => {
      const feature = permission === 'interview.live' ? 'live' : 'training';
      const running = sessions[feature];
      const left = running && !running.unlimited && running.remainingSeconds != null ? running.remainingSeconds : secondsLeft(snapshot, permission);
      return left == null ? null : { permission, left, running: !!running && running.providerMode === 'hosted' };
    })
    .filter((m): m is { permission: 'interview.live' | 'training.use'; left: number; running: boolean } => m !== null);

  return (
    <div className="ent" aria-live="polite">
      {locked ? (
        <section className="ent-lock" aria-labelledby="ent-lock-title">
          <div>
            <h2 id="ent-lock-title">JBWhisper is locked on your plan</h2>
            <p>
              {snapshot.permissions['app.access']?.reason === 'DENY_PROMOTION_EXPIRED'
                ? 'Your promotion has ended.'
                : 'You are signed in to JobBlynt, and JBWhisper comes with the Essentials and Premium plans.'}{' '}
              Your account and settings stay available.
            </p>
          </div>
          <div className="ent-actions">
            <button type="button" className="ent-primary" onClick={() => void api.openJobblynt('plans')}>
              See the plans
            </button>
            <button type="button" onClick={state.refresh}>
              I just bought one
            </button>
          </div>
        </section>
      ) : (
        <div className="ent-row">
          <span className="pill">
            {PLAN_NAME[snapshot.effectivePlan] ?? snapshot.effectivePlan}
            {promotion ? ` · ${promotion.name}` : ''}
          </span>
          {meters.map((m) => (
            <span key={m.permission} className={`pill ${m.left <= 60 ? 'pill--warning' : ''} ${m.running ? 'ent-running' : ''}`}>
              {FEATURE_NAME[m.permission]} — {m.left > 0 ? `${clock(m.left)} remaining` : 'included minutes used'}
            </span>
          ))}
          {tokens ? (
            <span className={`pill ${tokens.remaining <= tokens.allocated * 0.1 ? 'pill--warning' : ''}`}>
              Hosted AI — {tokens.remaining.toLocaleString()} of {tokens.allocated.toLocaleString()} tokens left
            </span>
          ) : null}
          {ownKey ? <span className="pill pill--ok">Using your own API key</span> : null}
          {hostedGone && !ownKey && snapshot.effectivePlan !== 'admin' ? (
            <span className="ent-inline">
              Your plan&rsquo;s included AI is used.{' '}
              <button type="button" className="ent-link" onClick={onOpenModels}>
                Add your own key
              </button>{' '}
              or{' '}
              <button type="button" className="ent-link" onClick={() => void api.openJobblynt('plans')}>
                choose a new plan
              </button>
              .
            </span>
          ) : null}
        </div>
      )}

      {warning && warning.remainingSeconds != null && !stopped ? (
        <p className="banner banner--warning" role="status">
          {FEATURE_NAME[warning.feature]} — {clock(warning.remainingSeconds)} of your included time left.
          <button type="button" className="ent-link" onClick={dismiss}>
            OK
          </button>
        </p>
      ) : null}

      {stopped ? (
        <div className="banner banner--error ent-stopped" role="alert">
          <span>
            <strong>{FEATURE_NAME[stopped.feature]} stopped.</strong> {stopped.message}
            {stopped.continueWithOwnKey ? ' Start it again to continue on your own key.' : ''}
          </span>
          <span className="ent-actions">
            {stopped.code === 'DENY_TIME_QUOTA' || stopped.code === 'DENY_TOKEN_QUOTA' ? (
              <>
                {!stopped.continueWithOwnKey ? (
                  <button type="button" onClick={onOpenModels}>
                    Add your own key
                  </button>
                ) : null}
                <button type="button" onClick={() => void api.openJobblynt('plans')}>
                  See the plans
                </button>
              </>
            ) : null}
            <button type="button" onClick={dismiss}>
              Close
            </button>
          </span>
        </div>
      ) : null}
    </div>
  );
}

/**
 * Community Edition: which edition this is, whether a key is saved, and the
 * one way to Pro. Shown under the header on every tab.
 */
function CommunityStrip({ onOpenKeys }: { onOpenKeys: () => void }): JSX.Element {
  const [status, setStatus] = useState<CommunityStatus | null>(null);
  useEffect(() => {
    const load = (): void => void communityApi.status().then(setStatus).catch(() => undefined);
    load();
    const timer = window.setInterval(load, 5000);
    return () => window.clearInterval(timer);
  }, []);
  const hasKey = !!status && (status.openaiKey || status.openrouterKey);
  return (
    <div className="ent" aria-live="polite">
      <div className="ent-row">
        <span className="pill">Community Edition</span>
        {hasKey ? <span className="pill pill--ok">Using your own API key</span> : null}
        {status && !hasKey ? (
          <span className="ent-inline">
            Add your own OpenAI or OpenRouter key to start.{' '}
            <button type="button" className="ent-link" onClick={onOpenKeys}>
              Add a key
            </button>
          </span>
        ) : null}
        <span className="ent-inline">
          Training, Live interviews and Phone Connection come with Pro.{' '}
          <button type="button" className="ent-link" onClick={() => void communityApi.openPro()}>
            Get JBWhisper Pro
          </button>
        </span>
      </div>
    </div>
  );
}

/**
 * Community Edition: a JBWhisper Pro feature, greyed out where it would be,
 * with the way to Pro (the Essentials plan on JobBlynt). The backend refuses the
 * feature's commands whatever this shows.
 */
export function ProLock({ feature, detail }: { feature: string; detail: string }): JSX.Element {
  return (
    <section className="ent-lock ent-lock--card ent-lock--pro" aria-label={`${feature} comes with JBWhisper Pro`}>
      <div>
        <span className="pill">Pro</span>
        <h2>{feature}</h2>
        <p>{detail}</p>
        <p className="note">{PRO_LINE}</p>
      </div>
      <div className="ent-actions">
        <button type="button" className="ent-primary" onClick={() => void communityApi.openPro()}>
          Get JBWhisper Pro
        </button>
      </div>
    </section>
  );
}

/**
 * A feature this plan does not include, said plainly where the feature would
 * be — with the one thing that changes it. The backend refuses the feature's
 * commands whatever this shows.
 */
export function PremiumLock({ feature, detail }: { feature: string; detail: string }): JSX.Element {
  return (
    <section className="ent-lock ent-lock--card" aria-label={`${feature} is a Premium feature`}>
      <div>
        <span className="pill">Premium</span>
        <h2>{feature}</h2>
        <p>{detail}</p>
      </div>
      <div className="ent-actions">
        <button type="button" className="ent-primary" onClick={() => void api.openJobblynt('plans')}>
          See Premium
        </button>
      </div>
    </section>
  );
}
