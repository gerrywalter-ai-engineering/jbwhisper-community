/**
 * The rules around the product's own provider keys, as the renderer sees them.
 *
 * Two things are being protected here, and they are different.
 *
 * The first is that the administrator screen is *absent* for everybody else
 * rather than disabled — a greyed-out control for an action somebody can never
 * take is an invitation to wonder what they are missing.
 *
 * The second is that being absent is not the same as being safe. The renderer
 * decides what to draw; Rust and the billing service decide what is allowed,
 * both from a verified token. These tests assert the drawing rule and assert
 * that the enforcement lives elsewhere, because a UI-only gate is the failure
 * this whole arrangement exists to avoid.
 */

import { existsSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

const here = dirname(fileURLToPath(import.meta.url));
const src = join(here, '..');
const repo = join(src, '..');

const dashboard = readFileSync(join(src, 'components/Dashboard.tsx'), 'utf8');
const card = readFileSync(join(src, 'components/ProviderKeysCard.tsx'), 'utf8');
const ipc = readFileSync(join(src, 'lib/ipc.ts'), 'utf8');

describe('who can see the provider key screen', () => {
  it('renders it only for an administrator', () => {
    // The role reaches the keys card as a prop and gates the render there. It
    // used to gate a sibling section in `Dashboard` directly; the condition
    // moved when the two key sections were merged into one, and what matters
    // is that there is still exactly one and it is `isAdmin`.
    expect(dashboard).toContain('admin={auth?.isAdmin ?? false}');
    expect(dashboard).toMatch(/\{admin \? <ProviderKeysCard/);
  });

  it('leaves it out entirely rather than disabling it', () => {
    // The whole card is behind the condition. A `disabled={!isAdmin}` anywhere
    // in it would mean a control that exists, cannot be used, and explains
    // nothing.
    expect(card).not.toMatch(/disabled=\{!.*[aA]dmin/);
    expect(dashboard).toMatch(/admin \? <ProviderKeysCard[\s\S]*?: null/);
  });

  it('nests inside the keys card rather than sitting beside it', () => {
    // Two top-level sections a paragraph apart, both headed with the word
    // "keys", read as the same thing said twice — and left the reader working
    // out which of them their own key goes in. The shared keys are a footnote
    // to that card, so they render inside it, closed.
    expect(card).toContain('<details className="key-admin">');
    expect(card).not.toContain('className="dash-card"');
    // Rendered within `KeysCard`'s own <section>, after the provider list.
    const keysCard = dashboard.slice(dashboard.indexOf('function KeysCard('));
    expect(keysCard).toContain('<ProviderKeysCard');
  });
});

describe('the screen is not the gate', () => {
  const rust = readFileSync(join(repo, 'src-tauri/src/ipc.rs'), 'utf8');
  // The billing service is part of JBWhisper Pro, not of this repository.
  const servicePath = join(repo, 'billing-service/src/app.rs');
  const service = existsSync(servicePath) ? readFileSync(servicePath, 'utf8') : '';

  it('Rust checks the role before either command runs', () => {
    for (const command of ['pub async fn provider_keys(', 'pub async fn rotate_provider_key(']) {
      const start = rust.indexOf(command);
      expect(start, `${command} is missing`).toBeGreaterThan(-1);
      const body = rust.slice(start, start + 1200);
      expect(body, `${command} does not check the role`).toContain('require_admin(&state).await?');
    }
  });

  it.skipIf(!service)('the billing service checks it again from the verified token', () => {
    for (const handler of ['async fn list_provider_keys(', 'async fn rotate_provider_key(']) {
      const start = service.indexOf(handler);
      expect(start, `${handler} is missing`).toBeGreaterThan(-1);
      const body = service.slice(start, start + 1400);
      expect(body, `${handler} does not check the role`).toContain('require_admin(&identity)?');
    }
  });

  it.skipIf(!service)('reads the role from the token rather than from anything a client sends', () => {
    // `is_admin()` is defined over the roles of a token whose signature was
    // checked against the realm's published keys. A header or a body field
    // would be a role the caller chose for themselves.
    expect(service).toContain('identity.is_admin()');
    expect(service).not.toMatch(/headers.*x-admin/i);
  });
});

describe('what reaches the renderer', () => {
  it('has no call that reads a stored provider key back out', () => {
    // Installing one is write-only. The only thing that returns a secret is a
    // lease, and that is answered in Rust and never crosses IPC.
    expect(ipc).not.toContain('provider_lease');
    expect(ipc).not.toContain('providerLease');
  });

  it('shows four characters of a key and nothing more', () => {
    expect(card).toContain('record.hint');
    // No field on the record carries the key itself, so there is nothing else
    // it could render.
    const types = readFileSync(join(src, 'lib/types.ts'), 'utf8');
    const start = types.indexOf('export interface ProviderKeyRecord');
    const body = types.slice(start, types.indexOf('}', start));
    expect(body).toContain('hint: string;');
    expect(body).not.toMatch(/^\s*key:/m);
    expect(body).not.toMatch(/secret/i);
  });

  it('clears the field as soon as a key has been submitted', () => {
    // A live credential sitting in a text input after it has been used is a
    // live credential on somebody's screen.
    const start = card.indexOf('await api.rotateProviderKey');
    expect(start).toBeGreaterThan(-1);
    const afterwards = card.slice(start, start + 400);
    expect(afterwards).toContain("[provider]: ''");
  });
});

describe('rotating is deliberate', () => {
  it('takes two presses', () => {
    // Hard to undo in the way that matters: the key it replaces starts a
    // grace-window clock the moment this succeeds.
    expect(card).toContain('Confirm rotation');
    expect(card).toContain('setConfirming');
  });

  it('says what happens to the key being replaced', () => {
    // The one thing an operator must not get wrong is deleting the old key too
    // early, so the screen says when it is safe.
    expect(card).toContain('safe to delete');
    expect(card).toMatch(/two hours/);
  });
});

describe('the Lifetime selector', () => {
  const rust = readFileSync(join(repo, 'src-tauri/src/ipc.rs'), 'utf8');
  const store = readFileSync(join(repo, 'src-tauri/src/secrets/mod.rs'), 'utf8');

  it('offers both choices to a Lifetime account and neither to a metered one', () => {
    // Pay-as-you-go has no choice to make: the metered minute is buying the
    // inference, so a selector would be a control with one usable setting.
    expect(dashboard).toContain('ownKeysAllowed ? (');
    expect(dashboard).toMatch(/name="provider-keys"/);
    expect(dashboard).toContain('void choose(false)');
    expect(dashboard).toContain('void choose(true)');
  });

  it('says who gets the bill for each choice', () => {
    // The one thing somebody must not be surprised by afterwards.
    expect(dashboard).toContain('Billed to your own provider account');
    expect(dashboard).toContain('no provider bill');
  });

  it('says that a provider without a key of its own keeps working', () => {
    // Otherwise "Mine" reads as all-or-nothing and somebody with one key
    // hesitates to use it.
    expect(dashboard).toMatch(/keeps using JBWhisper/);
  });

  it('refuses the switch in Rust, not only in the screen', () => {
    const start = rust.indexOf('pub async fn set_prefer_own_provider_keys(');
    expect(start).toBeGreaterThan(-1);
    const body = rust.slice(start, start + 1400);
    expect(body).toContain('permits_own_provider_keys().await');
  });

  it('needs the entitlement and the choice together before an own key is used', () => {
    // Either alone is not enough. Allowed-but-not-chosen keeps the product's
    // keys, which is what stops somebody spending their own credit by
    // accident; chosen-but-not-allowed is a lapsed account.
    expect(store).toContain('self.own_key_allowed() && self.prefers_own_keys()');
  });

  it('keeps the choice when an entitlement lapses', () => {
    // Somebody who renews should find the app as they left it rather than
    // hunting for a switch they already set.
    expect(store).toContain('a lapse must not silently reset the choice');
  });
});

describe('who is leased the defaults', () => {
  // The billing service is part of JBWhisper Pro, not of this repository.
  const servicePath = join(repo, 'billing-service/src/app.rs');
  const service = existsSync(servicePath) ? readFileSync(servicePath, 'utf8') : '';
  const billing = readFileSync(join(repo, 'src-tauri/src/billing/mod.rs'), 'utf8');

  it.skipIf(!service)('leases to any active plan, not only the metered one', () => {
    // A shipped installer carries no key, so without this a paying customer of
    // either kind has no models to run on at all.
    const start = service.indexOf('async fn provider_leases(');
    expect(start).toBeGreaterThan(-1);
    const body = service.slice(start, start + 2000);
    expect(body).toContain("WHERE account_id = $1 AND state = 'active'");
    expect(body).not.toContain("tier = 'pay_as_you_go'");
  });

  it.skipIf(!service)('lets the administrator have them too', () => {
    // Entitled by role rather than by a row. Refusing them would be the one
    // account that cannot use the product it administers.
    const start = service.indexOf('async fn provider_leases(');
    const body = service.slice(start, start + 2000);
    expect(body).toContain('identity.is_admin()');
  });

  it('drops them only when there is no active plan', () => {
    expect(billing).toContain('if self.verified_tier().await.is_none() {');
  });
});
