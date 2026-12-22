import { describe, expect, it } from 'vitest';

import { EAGERNESS_DEFAULTS } from './LiveVoiceSettings';
import { LIVE_TRANSPORTS, LIVE_VOICE_TABLE, SPEECH_EAGERNESS } from '../lib/types';
import { STRINGS } from '../lib/i18n';

describe('GPT-Live 1.2 voice settings', () => {
  it('uses the spec defaults for reply timing per role', () => {
    expect(EAGERNESS_DEFAULTS).toEqual({
      interviewer_eagerness: 'low',
      answerer_eagerness: 'high',
      drill_eagerness: 'high',
    });
    expect(SPEECH_EAGERNESS).toEqual(['low', 'medium', 'high']);
  });

  it('offers WebRTC first and WebSocket as the fallback', () => {
    expect(LIVE_TRANSPORTS).toEqual(['webrtc', 'websocket']);
  });

  it('has a translated name for every language in the voice table', () => {
    for (const voice of LIVE_VOICE_TABLE) {
      expect(Object.keys(STRINGS), voice.language).toContain(`lang.${voice.language}`);
    }
  });
});
