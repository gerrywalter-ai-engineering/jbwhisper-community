/**
 * One role's video sender, as a small state machine.
 *
 * The transceiver is negotiated in the first offer and never renegotiated
 * (spec 01): sharing is `replaceTrack(track)`, stopping is `replaceTrack(null)`.
 * Rust decides whether frames may flow — `live_video_state` is asked *before*
 * a track is attached and told *after* it is detached — and can take video
 * away at any time with `live-video-revoke`.
 *
 *   off ─start→ acquiring ─→ checking ─allowed→ live ─stop→ off
 *                  │             └─refused→ denied
 *                  └─cancelled/failed→ error
 *   live ─revoke→ revoked      live ─track ended→ ended
 *
 * Every await re-checks a generation counter, so a revoke or a close that
 * lands while the picker is open or Rust is deciding wins, and the track that
 * arrives late is stopped instead of sent.
 */

import { errorText, type LiveRole, type VideoSource, type VideoVerdict } from './contract';

export type VideoPhase =
  | 'off'
  | 'acquiring'
  | 'checking'
  | 'live'
  | 'denied'
  | 'revoked'
  | 'ended'
  | 'error';

export interface VideoState {
  phase: VideoPhase;
  /** The source being shared or last tried. */
  source: VideoSource | null;
  /** The track's label (camera name, window title) when it has a useful one. */
  label: string | null;
  /** Why video is not on: Rust's reason, the browser's error, or a revoke. */
  reason: string | null;
  /** For the preview thumbnail. Present only while live. */
  stream: MediaStream | null;
}

export const VIDEO_OFF: VideoState = {
  phase: 'off',
  source: null,
  label: null,
  reason: null,
  stream: null,
};

/** The parts of a MediaStreamTrack this needs; a fake in tests. */
export interface TrackLike {
  readonly label: string;
  readonly readyState: 'live' | 'ended';
  stop(): void;
  addEventListener(type: 'ended', listener: () => void): void;
  removeEventListener(type: 'ended', listener: () => void): void;
}

export interface SenderLike {
  replaceTrack(track: TrackLike | null): Promise<void>;
}

/** What a source picker produced. */
export interface AcquiredVideo {
  /** The kind actually shared: a window picker may come back with a screen. */
  source: VideoSource;
  track: TrackLike;
  stream: MediaStream | null;
}

export interface VideoControllerOptions {
  role: LiveRole;
  videoState: (role: LiveRole, source: VideoSource, active: boolean) => Promise<VideoVerdict>;
  onChange: (state: VideoState) => void;
}

/** Reasons the renderer produces itself (Rust's reasons are passed through as given). */
export const REASON_NOT_ALLOWED = 'not_allowed';
export const REASON_NO_CONNECTION = 'no_connection';
export const REASON_CHECK_FAILED = 'check_failed';
export const REASON_CANCELLED = 'cancelled';

export class VideoController {
  private state: VideoState = VIDEO_OFF;
  private sender: SenderLike | null = null;
  private allowed: readonly VideoSource[] = [];
  private current: AcquiredVideo | null = null;
  private onEnded: (() => void) | null = null;
  private generation = 0;

  constructor(private readonly options: VideoControllerOptions) {}

  get snapshot(): VideoState {
    return this.state;
  }

  /** The peer connection's video sender and the sources Rust allows, at open. */
  attach(sender: SenderLike | null, allowed: readonly VideoSource[]): void {
    this.sender = sender;
    this.allowed = allowed;
  }

  get allowedSources(): readonly VideoSource[] {
    return this.allowed;
  }

  /**
   * Share a source. `acquire` is called synchronously — before anything is
   * awaited — so a picker opened from a click handler keeps the click's user
   * activation (getDisplayMedia requires it).
   */
  async start(requested: VideoSource, acquire: () => Promise<AcquiredVideo>): Promise<VideoState> {
    if (this.state.phase === 'acquiring' || this.state.phase === 'checking') return this.state;
    if (!this.sender) {
      return this.set({ ...VIDEO_OFF, phase: 'denied', source: requested, reason: REASON_NO_CONNECTION });
    }
    if (!this.permits(requested)) {
      return this.set({ ...VIDEO_OFF, phase: 'denied', source: requested, reason: REASON_NOT_ALLOWED });
    }

    const generation = ++this.generation;
    const pending = acquire();
    const previous = this.current;
    this.set({ ...this.state, phase: 'acquiring', source: requested, reason: null });

    let acquired: AcquiredVideo;
    try {
      acquired = await pending;
    } catch (raw) {
      if (generation !== this.generation) return this.state;
      const name = (raw as { name?: unknown } | null)?.name;
      const reason = name === 'NotAllowedError' || name === 'AbortError' ? REASON_CANCELLED : errorText(raw);
      // A failed picker leaves an earlier share running.
      return this.set(
        previous
          ? { ...this.liveState(previous), reason }
          : { ...VIDEO_OFF, phase: 'error', source: requested, reason },
      );
    }
    if (generation !== this.generation) {
      acquired.track.stop();
      return this.state;
    }

    // Switching sources: the old one is detached and reported first, so Rust
    // never sees two active sources for one role.
    if (previous) await this.detach(previous);
    if (generation !== this.generation) {
      acquired.track.stop();
      return this.state;
    }

    if (!this.allowed.includes(acquired.source)) {
      acquired.track.stop();
      return this.set({ ...VIDEO_OFF, phase: 'denied', source: acquired.source, reason: REASON_NOT_ALLOWED });
    }

    this.set({ ...VIDEO_OFF, phase: 'checking', source: acquired.source });
    let verdict: VideoVerdict;
    try {
      verdict = await this.options.videoState(this.options.role, acquired.source, true);
    } catch (raw) {
      verdict = { allowed: false, reason: `${REASON_CHECK_FAILED}: ${errorText(raw)}` };
    }
    if (generation !== this.generation) {
      acquired.track.stop();
      // Rust may have started counting; tell it the source is not active.
      if (verdict.allowed) void this.report(acquired.source, false);
      return this.state;
    }
    if (!verdict.allowed) {
      acquired.track.stop();
      return this.set({
        ...VIDEO_OFF,
        phase: 'denied',
        source: acquired.source,
        reason: verdict.reason ?? REASON_NOT_ALLOWED,
      });
    }

    const sender = this.sender;
    try {
      if (!sender) throw new Error(REASON_NO_CONNECTION);
      await sender.replaceTrack(acquired.track);
    } catch (raw) {
      acquired.track.stop();
      void this.report(acquired.source, false);
      if (generation !== this.generation) return this.state;
      return this.set({ ...VIDEO_OFF, phase: 'error', source: acquired.source, reason: errorText(raw) });
    }
    if (generation !== this.generation) {
      // Revoked or closed while attaching: the revoke path already detached.
      acquired.track.stop();
      return this.state;
    }

    this.current = acquired;
    const onEnded = (): void => {
      if (this.current === acquired) void this.finish('ended', null);
    };
    this.onEnded = onEnded;
    acquired.track.addEventListener('ended', onEnded);
    if (acquired.track.readyState === 'ended') return this.finish('ended', null);
    return this.set(this.liveState(acquired));
  }

  /** The person pressed Stop. */
  stop(): Promise<VideoState> {
    if (!this.current) {
      // Stop during the picker or the check cancels it.
      if (this.state.phase === 'acquiring' || this.state.phase === 'checking') {
        this.generation += 1;
      }
      return Promise.resolve(this.set(VIDEO_OFF));
    }
    return this.finish('off', null);
  }

  /** Rust took video away (`live-video-revoke`): no new frame may leave. */
  revoke(reason: string): Promise<VideoState> {
    this.generation += 1;
    this.allowed = [];
    if (!this.current) {
      return Promise.resolve(
        this.set({ ...VIDEO_OFF, phase: 'revoked', source: this.state.source, reason }),
      );
    }
    return this.finish('revoked', reason);
  }

  /** The peer connection closed. Tracks stop; nothing is reported. */
  dispose(): void {
    this.generation += 1;
    const current = this.current;
    this.release();
    current?.track.stop();
    this.sender = null;
    this.allowed = [];
    this.set(VIDEO_OFF);
  }

  private permits(requested: VideoSource): boolean {
    // A window request opens the system picker, which can also return a
    // screen; the actual kind is checked again once it is known.
    if (requested === 'window' || requested === 'screen') {
      return this.allowed.includes('window') || this.allowed.includes('screen');
    }
    return this.allowed.includes(requested);
  }

  private liveState(acquired: AcquiredVideo): VideoState {
    return {
      phase: 'live',
      source: acquired.source,
      label: acquired.track.label || null,
      reason: null,
      stream: acquired.stream,
    };
  }

  private async finish(phase: 'off' | 'revoked' | 'ended', reason: string | null): Promise<VideoState> {
    const current = this.current;
    if (!current) return this.set({ ...VIDEO_OFF, phase, reason });
    this.generation += 1;
    // The state changes first, so the indicator goes out at once.
    this.set({ ...VIDEO_OFF, phase, source: current.source, reason });
    await this.detach(current);
    return this.state;
  }

  /** replaceTrack(null) first, then stop the track, then tell Rust. */
  private async detach(acquired: AcquiredVideo): Promise<void> {
    if (this.current === acquired) this.release();
    const sender = this.sender;
    try {
      await sender?.replaceTrack(null);
    } catch {
      // Capture stops below even if the connection closed during detaching.
    }
    acquired.track.stop();
    await this.report(acquired.source, false);
  }

  private release(): void {
    if (this.current && this.onEnded) {
      this.current.track.removeEventListener('ended', this.onEnded);
    }
    this.current = null;
    this.onEnded = null;
  }

  private async report(source: VideoSource, active: boolean): Promise<void> {
    try {
      await this.options.videoState(this.options.role, source, active);
    } catch {
      // Rust also stops counting when the session closes.
    }
  }

  private set(state: VideoState): VideoState {
    this.state = state;
    this.options.onChange(state);
    return state;
  }
}
