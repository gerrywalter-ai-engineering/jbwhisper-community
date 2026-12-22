/**
 * The fixed Tauri contract between the WebRTC media layer (this renderer) and
 * the GPT-Live control layer (Rust) — spec update-gpt-1.2_01, "Tauri contract".
 *
 * Rust owns the session: the key, the session config, the SDP POST and the
 * sideband. The renderer owns the media: the peer connection, the audio tracks
 * and the video sender. Nothing here ever sees a key or a token.
 *
 * Names and shapes are copied from the spec exactly; both sides implement this
 * and neither may change it alone.
 */

import { invoke } from '@tauri-apps/api/core';

/** One GPT-Live session per role. */
export type LiveRole = 'interview' | 'agent01' | 'agent02' | 'spare';
export const LIVE_ROLES: readonly LiveRole[] = ['interview', 'agent01', 'agent02', 'spare'];

/** Where a video track comes from. `canvas` is the JBWhisper whiteboard. */
export type VideoSource = 'camera' | 'window' | 'screen' | 'canvas';
export const VIDEO_SOURCES: readonly VideoSource[] = ['camera', 'window', 'screen', 'canvas'];

/** Renderer → Rust: how the peer connection of a role is doing. */
export type MediaState = 'connected' | 'failed' | 'closed';

// --- events (Rust → renderer) -------------------------------------------------

export const LIVE_MEDIA_OPEN_EVENT = 'live-media-open';
export const LIVE_PCM_IN_EVENT = 'live-pcm-in';
export const LIVE_MEDIA_CLOSE_EVENT = 'live-media-close';
export const LIVE_VIDEO_REVOKE_EVENT = 'live-video-revoke';

export interface LiveMediaOpen {
  role: LiveRole;
  /** Always "pcm": the input is fed by Rust, never a renderer microphone. */
  inputDevice: 'pcm';
  /** The output device's label as Rust knows it. Absent: the default output. */
  outputDevice?: string;
  playOutput: boolean;
  tapOutput: boolean;
  /** The sources this role may share right now. Empty: no video at all. */
  videoAllowed: VideoSource[];
}

export interface LivePcmIn {
  role: LiveRole;
  /** Base64 PCM16 mono 24 kHz, 20 ms chunks. */
  pcm: string;
}

export interface LiveMediaClose {
  role: LiveRole;
}

export interface LiveVideoRevoke {
  role: LiveRole;
  reason: string;
}

// --- commands (renderer → Rust) ----------------------------------------------

export interface WebrtcAnswer {
  sessionId: string;
  sdpAnswer: string;
}

export interface VideoVerdict {
  allowed: boolean;
  reason?: string;
}

/** `invoke`, injectable so the flow can be tested without Tauri. */
export type Invoker = <T>(command: string, args?: Record<string, unknown>) => Promise<T>;

/** The four commands of the contract, bound to one invoker. */
export interface MediaCommands {
  webrtcOffer(role: LiveRole, sdp: string): Promise<WebrtcAnswer>;
  mediaState(role: LiveRole, state: MediaState, detail?: string): Promise<void>;
  videoState(role: LiveRole, source: VideoSource, active: boolean): Promise<VideoVerdict>;
  outputPcm(role: LiveRole, pcm: string): Promise<void>;
}

export function mediaCommands(call: Invoker = invoke): MediaCommands {
  return {
    webrtcOffer: (role, sdp) => call<WebrtcAnswer>('live_webrtc_offer', { role, sdp }),
    mediaState: (role, state, detail) =>
      call<void>('live_media_state', detail === undefined ? { role, state } : { role, state, detail }),
    videoState: (role, source, active) =>
      call<VideoVerdict>('live_video_state', { role, source, active }),
    outputPcm: (role, pcm) => call<void>('live_output_pcm', { role, pcm }),
  };
}

/** A thrown value as one line, for `detail` and for the UI. */
export function errorText(raw: unknown): string {
  if (raw instanceof Error) return raw.message;
  if (typeof raw === 'object' && raw !== null && 'message' in raw) {
    const message = (raw as { message?: unknown }).message;
    if (typeof message === 'string') return message;
  }
  return String(raw);
}

/** Tolerant reading of a payload role: anything unknown is dropped. */
export function isLiveRole(value: unknown): value is LiveRole {
  return typeof value === 'string' && (LIVE_ROLES as readonly string[]).includes(value);
}

export function isVideoSource(value: unknown): value is VideoSource {
  return typeof value === 'string' && (VIDEO_SOURCES as readonly string[]).includes(value);
}
