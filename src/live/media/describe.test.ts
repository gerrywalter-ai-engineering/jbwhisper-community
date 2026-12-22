import { describe, expect, it } from 'vitest';

import { canStop, connectionLine, offeredSources, reasonText, seenThing, videoStatusLine } from './describe';
import type { RoleMedia } from './manager';
import { VIDEO_OFF } from './video';

const media = (patch: Partial<RoleMedia> = {}): RoleMedia => ({
  role: 'agent02',
  open: true,
  peer: { phase: 'connected', sessionId: 'live_1', started: true, detail: null },
  video: VIDEO_OFF,
  allowed: ['camera', 'window', 'screen', 'canvas'],
  pending: null,
  ...patch,
});

describe('video control words', () => {
  it('names what GPT-Live sees, never Chromium’s internal labels', () => {
    expect(seenThing('window', 'window:42:0')).toBe('a window');
    expect(seenThing('window', 'Slides - Q3 review')).toBe('Slides - Q3 review');
    expect(seenThing('canvas', 'canvas-track')).toBe('the whiteboard');
    expect(
      videoStatusLine({ phase: 'live', source: 'camera', label: 'USB Camera', reason: null, stream: null }),
    ).toBe('GPT-Live sees: USB Camera');
  });

  it('turns renderer reason codes into words and passes Rust’s through', () => {
    expect(reasonText('not_allowed')).toBe('not allowed in this session');
    expect(reasonText('check_failed: command not found')).toBe('the video check failed (command not found)');
    expect(reasonText('Restricted Live never allows video')).toBe('Restricted Live never allows video');
  });

  it('offers only what the screen wants and Rust allows', () => {
    expect(offeredSources(['window', 'screen', 'canvas'], ['window'])).toEqual(['window', 'screen']);
    expect(offeredSources(['camera', 'canvas'], ['canvas'])).toEqual(['canvas']);
    expect(offeredSources(['camera'], [])).toEqual([]);
  });

  it('says why there are no controls', () => {
    expect(connectionLine(media({ open: false }))).toBe('Video becomes available once GPT-Live is running.');
    expect(connectionLine(media({ peer: { phase: 'failed', sessionId: null, started: false, detail: 'ICE' } }))).toBe(
      'WebRTC unavailable: ICE. GPT-Live continues without video.',
    );
    expect(connectionLine(media({ allowed: [] }))).toBe('Video is not allowed in this session.');
    expect(connectionLine(media({ open: false, pending: 'window' }))).toContain('a window');
    expect(connectionLine(media())).toBeNull();
  });

  it('offers Stop while sharing, while choosing and while waiting for the session', () => {
    expect(canStop(media())).toBe(false);
    expect(canStop(media({ video: { ...VIDEO_OFF, phase: 'live', source: 'camera' } }))).toBe(true);
    expect(canStop(media({ pending: 'canvas' }))).toBe(true);
  });
});
