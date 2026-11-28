import { describe, expect, it } from 'vitest';

import {
  ACKNOWLEDGEMENT_COPY,
  CAPABILITY_COPY,
  MODE_COPY,
  NO_ACKNOWLEDGEMENTS,
  NO_PERMISSIONS,
  complianceBadge,
  offersComplianceSettings,
  type Capability,
  type ComplianceStatus,
  type InterviewMode,
} from './types';

function status(overrides: Partial<ComplianceStatus> = {}): ComplianceStatus {
  return {
    complianceModeEnabled: true,
    canDisable: false,
    policyVersion: '2026-08-19.v1',
    contractVersionAvailable: '2026-08-19.v1',
    ...overrides,
  };
}

describe('the compliance badge', () => {
  it('says nothing while enforcement is on', () => {
    // A badge that appears for the normal state is a badge people learn to
    // ignore, which is the one thing this must not become.
    expect(complianceBadge(status())).toBeNull();
  });

  it('says nothing before the first answer arrives', () => {
    // `null` is "not yet known", not "off". Rendering "Compliance OFF" for a
    // moment on every launch would tell somebody their protections are gone
    // when they are not.
    expect(complianceBadge(null)).toBeNull();
  });

  it('names the responsibility as the user’s when they accepted it', () => {
    const badge = complianceBadge(
      status({ complianceModeEnabled: false, overrideSource: 'compliance_override' }),
    );
    expect(badge).toBe('Compliance OFF — User responsibility');
  });

  it('names the administrator when one acted on their behalf', () => {
    // The affected user has to be able to tell that they did not do this.
    const badge = complianceBadge(
      status({ complianceModeEnabled: false, overrideSource: 'admin_on_behalf' }),
    );
    expect(badge).toBe('Compliance OFF — Admin on behalf');
  });

  it('never calls an override verified', () => {
    // Including the case where the source is absent, which is what a record
    // written by an older build would look like.
    const sources = ['compliance_override', 'admin_on_behalf'] as const;
    for (const source of sources) {
      const badge = complianceBadge(
        status({ complianceModeEnabled: false, overrideSource: source }),
      );
      expect(badge?.toLowerCase()).not.toContain('verif');
    }
    const unattributed = complianceBadge(status({ complianceModeEnabled: false }));
    expect(unattributed).toBe('Compliance OFF — User responsibility');
    expect(unattributed?.toLowerCase()).not.toContain('verif');
  });
});

describe('the acknowledgement list', () => {
  it('starts with nothing agreed', () => {
    // An omitted checkbox has to read as "not agreed". Anything else makes the
    // record unable to say what was actually read.
    for (const value of Object.values(NO_ACKNOWLEDGEMENTS)) {
      expect(value).toBe(false);
    }
  });

  it('covers every field of the request exactly once', () => {
    const keys = ACKNOWLEDGEMENT_COPY.map(({ key }) => key);
    expect(new Set(keys).size).toBe(keys.length);
    expect(keys.sort()).toEqual(Object.keys(NO_ACKNOWLEDGEMENTS).sort());
  });

  it('states the point that the whole flow exists to make', () => {
    // Paying for the product is not permission to use it in a given interview.
    // If this sentence goes missing, the flow stops saying the thing it is for.
    const all = ACKNOWLEDGEMENT_COPY.map(({ label }) => label).join(' ');
    expect(all).toContain('account access does not prove');
    expect(all).toContain('recording and screen capture permissions are separate');
  });

  it('asks each acknowledgement as its own sentence', () => {
    for (const { label } of ACKNOWLEDGEMENT_COPY) {
      expect(label.endsWith('.')).toBe(true);
      expect(label.startsWith('I ')).toBe(true);
    }
  });
});

describe('the permission defaults', () => {
  it('authorise nothing', () => {
    // The starting point for a real interview. A default that pre-selects
    // generated answers answers the question the dialog exists to ask.
    for (const value of Object.values(NO_PERMISSIONS)) {
      expect(value).toBe(false);
    }
  });

  it('keeps the recording sources apart', () => {
    // One of these is somebody else's voice and one is your own. A single
    // "record" switch could not express what was actually agreed.
    expect(NO_PERMISSIONS).toHaveProperty('record_system_audio_authorized');
    expect(NO_PERMISSIONS).toHaveProperty('record_microphone_authorized');
    expect(NO_PERMISSIONS).toHaveProperty('record_screen_authorized');
  });
});

describe('the copy', () => {
  it('describes every mode', () => {
    const modes: InterviewMode[] = [
      'practice',
      'training',
      'verified_ai_live',
      'restricted_live',
    ];
    for (const mode of modes) {
      expect(MODE_COPY[mode].name.length).toBeGreaterThan(0);
      expect(MODE_COPY[mode].detail.endsWith('.')).toBe(true);
    }
  });

  it('describes every capability', () => {
    const capabilities: Capability[] = [
      'transcription',
      'rag',
      'session_memory',
      'live_answer',
      'coding_answer',
      'screen_analysis',
      'external_provider_processing',
      'record_system_audio',
      'record_microphone',
      'record_screen',
    ];
    for (const capability of capabilities) {
      expect(CAPABILITY_COPY[capability].endsWith('.')).toBe(true);
    }
  });

  it('tells somebody what Restricted Live will not do, rather than hiding it', () => {
    expect(MODE_COPY.restricted_live.detail).toContain('No generated answers');
  });

  it('does not describe Verified AI Live as anybody else’s verification', () => {
    // The mode names the situation. The authorisation under it is the user's
    // own declaration, and the copy must not blur the two.
    expect(MODE_COPY.verified_ai_live.detail).toContain('you have confirmed');
  });
});

describe('who is offered the compliance settings', () => {
  it('offers them to an eligible account', () => {
    // Lifetime or administrator. `canDisable` is the backend's answer, so the
    // renderer reads a decision rather than making one.
    expect(offersComplianceSettings(status({ canDisable: true }))).toBe(true);
  });

  it('hides them from an ordinary account with enforcement on', () => {
    // There is nothing on that screen they can do. Their session mode is
    // chosen in the start dialog, which is not gated.
    expect(offersComplianceSettings(status({ canDisable: false }))).toBe(false);
  });

  it('offers them to anybody whose enforcement is already off', () => {
    // The case that makes this a function rather than `status.canDisable`.
    // Somebody whose administrator turned enforcement off is not eligible to
    // turn it off — and gating on eligibility alone would leave them no way to
    // turn it back on. Re-enabling is meant to be the easy direction.
    expect(
      offersComplianceSettings(
        status({ canDisable: false, complianceModeEnabled: false }),
      ),
    ).toBe(true);
  });

  it('offers nothing before the status is known', () => {
    // `null` is "not yet known". Drawing the panel on a guess would flash a
    // surface that may not belong to this account.
    expect(offersComplianceSettings(null)).toBe(false);
  });
});
