import { describe, expect, it } from 'vitest';

import { ago, grouped } from './MirrorPanel';

describe('grouped', () => {
  it('breaks a fingerprint into groups somebody can read aloud', () => {
    // Comparing a 43-character base64 string against a phone screen is the one
    // way to verify a pairing by hand, and an unbroken run of it cannot be
    // done without losing your place.
    expect(grouped('abcdefghijkl')).toBe('abcdef ghijkl');
  });

  it('leaves a short value alone', () => {
    expect(grouped('abc')).toBe('abc');
  });

  it('does not lose a partial final group', () => {
    expect(grouped('abcdefgh')).toBe('abcdef gh');
  });

  it('survives an empty value rather than producing an empty group', () => {
    expect(grouped('')).toBe('');
  });
});

describe('ago', () => {
  const now = (): number => Math.floor(Date.now() / 1000);

  it('says plainly when a device has never connected', () => {
    // Zero is the backend's "no reading", not 1970.
    expect(ago(0)).toBe('never');
  });

  it('reads recent activity as recent', () => {
    expect(ago(now())).toBe('just now');
    expect(ago(now() - 30)).toBe('just now');
  });

  it('steps up through minutes, hours and days', () => {
    expect(ago(now() - 120)).toBe('2 min ago');
    expect(ago(now() - 7200)).toBe('2 h ago');
    expect(ago(now() - 172_800)).toBe('2 d ago');
  });

  it('does not report a future timestamp as a negative age', () => {
    // Clock skew between a write and a read is ordinary; "-3 min ago" is not.
    expect(ago(now() + 600)).toBe('just now');
  });
});
