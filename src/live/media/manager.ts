/**
 * The media layer for every role, driven by the four contract events.
 *
 * Mounted once, in the main window only: Tauri delivers app-wide events to
 * every webview, and two windows answering one `live-media-open` would open
 * two peer connections for one session. The overlays get a read-only summary
 * (`LIVE_MEDIA_UI_STATE_EVENT`) and may ask for one thing — stop a role's
 * video (`LIVE_MEDIA_UI_COMMAND_EVENT`).
 */

import { emit, listen } from '@tauri-apps/api/event';

import {
  LIVE_MEDIA_CLOSE_EVENT,
  LIVE_MEDIA_OPEN_EVENT,
  LIVE_PCM_IN_EVENT,
  LIVE_ROLES,
  LIVE_VIDEO_REVOKE_EVENT,
  isLiveRole,
  isVideoSource,
  mediaCommands,
  type LiveMediaClose,
  type LiveMediaOpen,
  type LivePcmIn,
  type LiveRole,
  type LiveVideoRevoke,
  type MediaCommands,
  type VideoSource,
} from './contract';
import { createPcmInput, createPcmOutput } from './audio';
import { decodePcmChunk } from './pcm';
import { RolePeer, preferH264, type PeerEnvironment, type PeerLike, type PeerStatus } from './peer';
import { acquireCamera, acquireCanvas, acquireDisplay } from './sources';
import { VIDEO_OFF, VideoController, type AcquiredVideo, type VideoState } from './video';

/** Main window → overlays: what each role is sharing. */
export const LIVE_MEDIA_UI_STATE_EVENT = 'live-media://ui-state';
/** Overlay → main window: `{ action: 'stop', role }` or `{ action: 'hello' }`. */
export const LIVE_MEDIA_UI_COMMAND_EVENT = 'live-media://ui-command';

/** How long a source picked in the start dialog waits for its session. */
export const PENDING_VIDEO_MS = 90_000;

export interface RoleMedia {
  role: LiveRole;
  /** A `live-media-open` arrived and no close since. */
  open: boolean;
  peer: PeerStatus | null;
  video: VideoState;
  /** What Rust allows this role to share in this session. */
  allowed: readonly VideoSource[];
  /** A source chosen before the session existed (interview start dialog). */
  pending: VideoSource | null;
}

export type MediaSnapshot = Readonly<Record<LiveRole, RoleMedia>>;

/** What the overlays get: enough for the "GPT-Live sees" line and Stop. */
export interface MediaUiState {
  roles: { role: LiveRole; phase: VideoState['phase']; source: VideoSource | null; label: string | null }[];
}

type Unlisten = () => void;
type Listen = <T>(event: string, handler: (event: { payload: T }) => void) => Promise<Unlisten>;

export interface ManagerDependencies {
  commands: MediaCommands;
  /** Peer environment without `commands` (filled in from above). */
  environment: Omit<PeerEnvironment, 'commands'>;
  listen: Listen;
  broadcast: (state: MediaUiState) => void;
  acquireCamera: (deviceId?: string) => Promise<AcquiredVideo>;
  acquireDisplay: (kind: 'window' | 'screen') => Promise<AcquiredVideo>;
  acquireCanvas: (canvas: HTMLCanvasElement) => Promise<AcquiredVideo>;
  warn: (detail: string) => void;
}

interface RoleEntry {
  peer: RolePeer | null;
  video: VideoController;
  open: boolean;
  allowed: readonly VideoSource[];
  pending: { source: VideoSource; acquired: Promise<AcquiredVideo> | null; timer: ReturnType<typeof setTimeout> } | null;
  canvas: HTMLCanvasElement | null;
}

export interface StartVideoOptions {
  cameraId?: string;
  canvas?: HTMLCanvasElement;
}

export class LiveMediaManager {
  private readonly entries = new Map<LiveRole, RoleEntry>();
  private readonly listeners = new Set<() => void>();
  private snapshotCache: MediaSnapshot;
  private unlisteners: Unlisten[] = [];

  constructor(private readonly deps: ManagerDependencies) {
    for (const role of LIVE_ROLES) {
      this.entries.set(role, {
        peer: null,
        open: false,
        allowed: [],
        pending: null,
        canvas: null,
        video: new VideoController({
          role,
          videoState: (r, source, active) => deps.commands.videoState(r, source, active),
          onChange: () => this.changed(),
        }),
      });
    }
    this.snapshotCache = this.build();
  }

  // --- subscription (useSyncExternalStore) -----------------------------------

  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  getSnapshot = (): MediaSnapshot => this.snapshotCache;

  /** Listen to the contract events. Returns the matching stop. */
  async start(): Promise<() => void> {
    const { listen: on } = this.deps;
    const mine = await Promise.all([
      on<LiveMediaOpen>(LIVE_MEDIA_OPEN_EVENT, (event) => this.handleOpen(event.payload)),
      on<LivePcmIn>(LIVE_PCM_IN_EVENT, (event) => this.handlePcm(event.payload)),
      on<LiveMediaClose>(LIVE_MEDIA_CLOSE_EVENT, (event) => this.handleClose(event.payload)),
      on<LiveVideoRevoke>(LIVE_VIDEO_REVOKE_EVENT, (event) => this.handleRevoke(event.payload)),
      on<{ action?: unknown; role?: unknown }>(LIVE_MEDIA_UI_COMMAND_EVENT, (event) => {
        const { action, role } = event.payload ?? {};
        if (action === 'stop' && isLiveRole(role)) void this.stopVideo(role);
        if (action === 'hello') this.deps.broadcast(this.uiState());
      }),
    ]);
    this.unlisteners.push(...mine);
    // Each start stops only its own listeners (StrictMode mounts twice).
    return () => {
      for (const unlisten of mine) unlisten();
      this.unlisteners = this.unlisteners.filter((unlisten) => !mine.includes(unlisten));
      if (this.unlisteners.length === 0) {
        for (const role of LIVE_ROLES) this.handleClose({ role });
      }
    };
  }

  // --- contract events -------------------------------------------------------

  handleOpen(payload: LiveMediaOpen): void {
    if (!payload || !isLiveRole(payload.role)) return;
    const entry = this.entry(payload.role);
    // A second open for a role replaces the first connection.
    if (entry.peer) this.closePeer(entry);

    const allowed = (payload.videoAllowed ?? []).filter(isVideoSource);
    entry.open = true;
    entry.allowed = allowed;
    const peer = new RolePeer(
      payload.role,
      { ...payload, videoAllowed: allowed },
      { ...this.deps.environment, commands: this.deps.commands },
      () => this.changed(),
    );
    entry.peer = peer;
    this.changed();

    void peer.connect().then((ok) => {
      if (entry.peer !== peer) return;
      if (!ok) {
        entry.video.dispose();
        this.changed();
        return;
      }
      entry.video.attach(peer.videoSender, allowed);
      this.changed();
      this.startPending(payload.role);
    });
  }

  handlePcm(payload: LivePcmIn): void {
    if (!payload || !isLiveRole(payload.role) || typeof payload.pcm !== 'string') return;
    const peer = this.entries.get(payload.role)?.peer;
    if (!peer) return;
    try {
      peer.push(decodePcmChunk(payload.pcm));
    } catch {
      // A malformed chunk is dropped; the next one plays.
    }
  }

  handleClose(payload: LiveMediaClose): void {
    if (!payload || !isLiveRole(payload.role)) return;
    const entry = this.entry(payload.role);
    this.closePeer(entry);
    entry.open = false;
    entry.allowed = [];
    this.clearPending(entry);
    this.changed();
  }

  handleRevoke(payload: LiveVideoRevoke): void {
    if (!payload || !isLiveRole(payload.role)) return;
    const entry = this.entry(payload.role);
    entry.allowed = [];
    this.clearPending(entry);
    void entry.video.revoke(typeof payload.reason === 'string' ? payload.reason : 'revoked');
    this.changed();
  }

  // --- video, from the UI ----------------------------------------------------

  /** Must be called from a click handler (window/screen need user activation). */
  startVideo(role: LiveRole, source: VideoSource, options: StartVideoOptions = {}): Promise<VideoState> {
    const entry = this.entry(role);
    const acquire = (): Promise<AcquiredVideo> => this.acquire(source, options, entry);
    return entry.video.start(source, acquire);
  }

  stopVideo(role: LiveRole): Promise<VideoState> {
    const entry = this.entry(role);
    const hadPending = entry.pending !== null;
    this.clearPending(entry);
    if (hadPending) this.changed();
    return entry.video.stop();
  }

  /**
   * The interview start dialog's choice, made before the session exists. The
   * window picker is opened now — in the Start click — and its track waits
   * here until `live-media-open` for the role; the whiteboard waits for its
   * canvas. Without a session within `PENDING_VIDEO_MS` the track is stopped.
   */
  armVideoOnOpen(role: LiveRole, source: 'window' | 'screen' | 'canvas'): void {
    const entry = this.entry(role);
    this.clearPending(entry);
    const acquired = source === 'canvas' ? null : this.deps.acquireDisplay(source);
    // A cancelled picker is not an error here; it simply leaves video off.
    acquired?.catch(() => {
      if (entry.pending?.acquired === acquired) {
        this.clearPending(entry);
        this.changed();
      }
    });
    const timer = setTimeout(() => {
      if (entry.pending?.timer === timer) {
        this.clearPending(entry);
        this.changed();
      }
    }, PENDING_VIDEO_MS);
    entry.pending = { source, acquired, timer };
    this.changed();
    if (entry.peer?.videoSender) this.startPending(role);
  }

  /** The whiteboard component registers its canvas while mounted. */
  registerCanvas(role: LiveRole, canvas: HTMLCanvasElement | null): void {
    const entry = this.entry(role);
    entry.canvas = canvas;
    if (canvas && entry.pending?.source === 'canvas') this.startPending(role);
  }

  // --- internals -------------------------------------------------------------

  private startPending(role: LiveRole): void {
    const entry = this.entry(role);
    const pending = entry.pending;
    if (!pending || !entry.peer?.videoSender) return;
    if (pending.source === 'canvas') {
      if (!entry.canvas) return; // waits for registerCanvas
      const canvas = entry.canvas;
      this.clearPending(entry, false);
      void entry.video.start('canvas', () => this.deps.acquireCanvas(canvas));
      return;
    }
    const acquired = pending.acquired;
    this.clearPending(entry, false);
    if (acquired) void entry.video.start(pending.source, () => acquired);
  }

  private acquire(source: VideoSource, options: StartVideoOptions, entry: RoleEntry): Promise<AcquiredVideo> {
    switch (source) {
      case 'camera':
        return this.deps.acquireCamera(options.cameraId);
      case 'window':
      case 'screen':
        return this.deps.acquireDisplay(source);
      case 'canvas': {
        const canvas = options.canvas ?? entry.canvas;
        return canvas ? this.deps.acquireCanvas(canvas) : Promise.reject(new Error('whiteboard is not open'));
      }
    }
  }

  private clearPending(entry: RoleEntry, stopTrack = true): void {
    const pending = entry.pending;
    if (!pending) return;
    clearTimeout(pending.timer);
    entry.pending = null;
    if (stopTrack) void pending.acquired?.then((video) => video.track.stop()).catch(() => undefined);
  }

  private closePeer(entry: RoleEntry): void {
    entry.video.dispose();
    entry.peer?.close();
    entry.peer = null;
  }

  private entry(role: LiveRole): RoleEntry {
    const entry = this.entries.get(role);
    if (!entry) throw new Error(`unknown role ${role}`);
    return entry;
  }

  private build(): MediaSnapshot {
    const out = {} as Record<LiveRole, RoleMedia>;
    for (const role of LIVE_ROLES) {
      const entry = this.entry(role);
      out[role] = {
        role,
        open: entry.open,
        peer: entry.peer?.snapshot ?? null,
        video: entry.video.snapshot,
        allowed: entry.allowed,
        pending: entry.pending?.source ?? null,
      };
    }
    return out;
  }

  private uiState(): MediaUiState {
    return {
      roles: LIVE_ROLES.map((role) => {
        const video = this.entry(role).video.snapshot;
        return { role, phase: video.phase, source: video.source, label: video.label };
      }),
    };
  }

  private changed(): void {
    const before = this.snapshotCache;
    this.snapshotCache = this.build();
    for (const listener of this.listeners) listener();
    const videoChanged = LIVE_ROLES.some((role) => before[role].video !== this.snapshotCache[role].video);
    if (videoChanged) this.deps.broadcast(this.uiState());
  }
}

// --- the app's one instance ---------------------------------------------------

function browserEnvironment(warn: (detail: string) => void): Omit<PeerEnvironment, 'commands'> {
  return {
    createPeer: () => new RTCPeerConnection() as unknown as PeerLike,
    createInput: createPcmInput,
    createOutput: (stream, open, onPcm) => createPcmOutput(stream, open, onPcm, warn),
    preferH264,
    warn,
  };
}

let instance: LiveMediaManager | null = null;

/** The main window's manager. Created on first use. */
export function liveMedia(): LiveMediaManager {
  if (!instance) {
    const warn = (detail: string): void => console.warn(`[live-media] ${detail}`);
    instance = new LiveMediaManager({
      commands: mediaCommands(),
      environment: browserEnvironment(warn),
      listen: listen,
      broadcast: (state) => void emit(LIVE_MEDIA_UI_STATE_EVENT, state).catch(() => undefined),
      acquireCamera,
      acquireDisplay,
      acquireCanvas,
      warn,
    });
  }
  return instance;
}

export { VIDEO_OFF };
