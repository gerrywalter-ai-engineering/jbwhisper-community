/**
 * Video sources, from the official WebRTC guide's "Share video" and "Share a
 * screen or canvas": camera via getUserMedia, window/screen via
 * getDisplayMedia({ video, audio: false }) from the click handler, the
 * whiteboard via canvas.captureStream().
 *
 * Every function here starts its browser call synchronously, so the caller's
 * click still counts as the user activation the pickers need.
 */

import type { VideoSource } from './contract';
import type { AcquiredVideo, TrackLike } from './video';

/** The whiteboard sends at most five frames a second (spec 02). */
export const CANVAS_FPS = 5;

export interface CameraOption {
  deviceId: string;
  label: string;
}

/** The kind a display track really is, from its settings. */
export function displaySourceOf(surface: string | undefined, requested: 'window' | 'screen'): VideoSource {
  if (surface === 'monitor') return 'screen';
  if (surface === 'window' || surface === 'browser') return 'window';
  return requested;
}

/**
 * A label worth showing. Chromium labels display tracks with ids like
 * "window:1234:0" or "screen:0:0"; those say nothing to a person, so they are
 * dropped and the UI falls back to the kind.
 */
export function usefulLabel(label: string | null | undefined): string | null {
  if (!label) return null;
  const trimmed = label.trim();
  if (trimmed === '') return null;
  if (/^(window|screen|web-contents-media-stream):/i.test(trimmed)) return null;
  return trimmed;
}

function firstVideo(stream: MediaStream): MediaStreamTrack {
  const [track] = stream.getVideoTracks();
  if (!track) throw new Error('no video track');
  return track;
}

export function acquireCamera(deviceId?: string): Promise<AcquiredVideo> {
  const video: MediaTrackConstraints | boolean = deviceId
    ? { deviceId: { exact: deviceId }, width: { ideal: 1280 }, height: { ideal: 720 } }
    : { width: { ideal: 1280 }, height: { ideal: 720 } };
  return navigator.mediaDevices.getUserMedia({ video, audio: false }).then((stream) => ({
    source: 'camera' as const,
    track: firstVideo(stream) as unknown as TrackLike,
    stream,
  }));
}

export function acquireDisplay(requested: 'window' | 'screen'): Promise<AcquiredVideo> {
  // displaySurface is a preference for the picker's first tab, not a limit.
  const video = { displaySurface: requested === 'screen' ? 'monitor' : 'window' } as MediaTrackConstraints;
  return navigator.mediaDevices.getDisplayMedia({ video, audio: false }).then((stream) => {
    const track = firstVideo(stream);
    const settings = track.getSettings() as MediaTrackSettings & { displaySurface?: string };
    return {
      source: displaySourceOf(settings.displaySurface, requested),
      track: track as unknown as TrackLike,
      stream,
    };
  });
}

export function acquireCanvas(canvas: HTMLCanvasElement): Promise<AcquiredVideo> {
  try {
    const stream = canvas.captureStream(CANVAS_FPS);
    return Promise.resolve({
      source: 'canvas' as const,
      track: firstVideo(stream),
      stream,
    });
  } catch (raw) {
    return Promise.reject(raw instanceof Error ? raw : new Error(String(raw)));
  }
}

/** Cameras, named once camera permission has been given at least once. */
export async function listCameras(): Promise<CameraOption[]> {
  if (!navigator.mediaDevices?.enumerateDevices) return [];
  const devices = await navigator.mediaDevices.enumerateDevices();
  return devices
    .filter((device) => device.kind === 'videoinput')
    .map((device, index) => ({ deviceId: device.deviceId, label: device.label || `Camera ${index + 1}` }));
}
