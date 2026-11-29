import { describe, expect, it } from 'vitest';

import { MODE_COPY } from '../lib/types';
import { PRACTICE_ANSWERERS, answererFor, avatarFor, permissionsFor } from './InterviewModeDialog';

describe('who answers', () => {
  it('lets Practice choose between the microphone and Agent 02', () => {
    expect(PRACTICE_ANSWERERS.map((option) => option.id)).toEqual([
      'classic',
      'agent02',
      'agent02_avatar',
    ]);
    expect(answererFor('practice', 'agent02')).toBe('agent02');
    expect(answererFor('practice', 'classic')).toBe('classic');
  });

  it('answers the avatar choice with Agent 02, in Practice only (no longer experimental in Community)', () => {
    expect(answererFor('practice', 'agent02_avatar')).toBe('agent02');
    expect(avatarFor('practice', 'agent02_avatar')).toBe(true);
    expect(avatarFor('practice', 'agent02')).toBe(false);
    for (const mode of ['training', 'restricted_live', 'verified_ai_live'] as const) {
      expect(answererFor(mode, 'agent02_avatar')).toBe('classic');
      expect(avatarFor(mode, 'agent02_avatar')).toBe(false);
    }
    expect(PRACTICE_ANSWERERS.find((option) => option.id === 'agent02_avatar')?.experimental).toBe(false);
  });

  it('keeps every other mode on the classic way: system audio is only the interviewer', () => {
    for (const mode of ['training', 'restricted_live', 'verified_ai_live'] as const) {
      expect(answererFor(mode, 'agent02')).toBe('classic');
    }
  });

  it('says in the Practice text that questions come from system audio', () => {
    expect(MODE_COPY.practice.detail).toContain('system audio');
    expect(MODE_COPY.practice.detail).not.toContain('read from your microphone');
  });
});

describe('what each mode starts from', () => {
  it('starts Verified AI Live with the full text assistance, so answers appear', () => {
    const verified = permissionsFor('verified_ai_live');
    expect(verified.live_answers_authorized).toBe(true);
    expect(verified.coding_assistance_authorized).toBe(true);
    expect(verified.rag_authorized).toBe(true);
    expect(verified.external_provider_processing_authorized).toBe(true);
    // Recording is never pre-ticked.
    expect(verified.record_microphone_authorized).toBe(false);
    expect(verified.record_system_audio_authorized).toBe(false);
  });

  it('keeps Restricted Live on transcription only', () => {
    const restricted = permissionsFor('restricted_live');
    expect(restricted.transcription_authorized).toBe(true);
    expect(restricted.live_answers_authorized).toBe(false);
  });

  it('answers Verified AI Live in text, never with Agent 02', () => {
    expect(answererFor('verified_ai_live', 'agent02')).toBe('classic');
  });
});