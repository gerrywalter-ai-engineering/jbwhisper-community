/**
 * The interview as both overlays hold it.
 *
 * Hydrates from the backend's record when the window opens — so an overlay
 * opened mid-interview, or reloaded, shows every earlier turn — then follows
 * the events. The fold is `@mirror/protocol`'s, the same one the phone runs.
 *
 * Events that arrive while the snapshot is in flight are queued and replayed
 * on top of it, so nothing written in that window is lost.
 */

import { useEffect, useRef, useState } from 'react';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';

import {
  EMPTY_INTERVIEW,
  fromSnapshot,
  onAnswerer,
  onAttachment,
  onBasisChanged,
  onCode,
  onEvidence,
  onSwitches,
  onTurnCommitted,
  onTurnDelta,
  onTurnDiagram,
  onTurnDone,
  onTurnError,
  onTurnStarted,
  type AttachmentInput,
  type BasisChangedInput,
  type CodeInput,
  type EvidenceInput,
  type InterviewState,
  type LiveSwitches,
  type TurnCommittedInput,
  type TurnDeltaInput,
  type TurnDiagramInput,
  type TurnDoneInput,
  type TurnErrorInput,
  type TurnStartedInput,
} from '@mirror/protocol';

import {
  ANSWER_BASIS_CHANGED_EVENT,
  ANSWER_CODE_EVENT,
  ANSWER_DELTA_EVENT,
  ANSWER_DIAGRAM_EVENT,
  ANSWER_DONE_EVENT,
  ANSWER_ERROR_EVENT,
  ANSWER_EVIDENCE_EVENT,
  ANSWER_STARTED_EVENT,
  INTERVIEW_STATE_EVENT,
  LIVE_ANSWERER_EVENT,
  LIVE_SWITCHES_EVENT,
  TURN_ATTACHMENT_EVENT,
  TURN_COMMITTED_EVENT,
  api,
  type AnswererStatus,
} from './ipc';

type Step = (state: InterviewState) => InterviewState;

/** Every event the workspace folds, and how. Exported for tests. */
export const INTERVIEW_EVENTS: [string, (payload: unknown) => Step][] = [
  [TURN_COMMITTED_EVENT, (p) => (s) => onTurnCommitted(s, p as TurnCommittedInput)],
  [ANSWER_STARTED_EVENT, (p) => (s) => onTurnStarted(s, p as TurnStartedInput)],
  [ANSWER_DELTA_EVENT, (p) => (s) => onTurnDelta(s, p as TurnDeltaInput)],
  [ANSWER_DONE_EVENT, (p) => (s) => onTurnDone(s, p as TurnDoneInput)],
  [ANSWER_ERROR_EVENT, (p) => (s) => onTurnError(s, p as TurnErrorInput)],
  [ANSWER_EVIDENCE_EVENT, (p) => (s) => onEvidence(s, p as EvidenceInput)],
  [ANSWER_BASIS_CHANGED_EVENT, (p) => (s) => onBasisChanged(s, p as BasisChangedInput)],
  [ANSWER_DIAGRAM_EVENT, (p) => (s) => onTurnDiagram(s, p as TurnDiagramInput)],
  [ANSWER_CODE_EVENT, (p) => (s) => onCode(s, p as CodeInput)],
  [TURN_ATTACHMENT_EVENT, (p) => (s) => onAttachment(s, p as AttachmentInput)],
  [LIVE_SWITCHES_EVENT, (p) => (s) => onSwitches(s, p as LiveSwitches)],
  [LIVE_ANSWERER_EVENT, (p) => (s) => onAnswerer(s, (p as AnswererStatus).answerer)],
  [INTERVIEW_STATE_EVENT, (p) => () => fromSnapshot(p as Partial<InterviewState>)],
];

export function useInterview(): InterviewState {
  const [state, setState] = useState<InterviewState>(EMPTY_INTERVIEW);
  const hydrated = useRef(false);
  const queued = useRef<Step[]>([]);

  useEffect(() => {
    let alive = true;
    const unlisteners: Promise<UnlistenFn>[] = INTERVIEW_EVENTS.map(([name, step]) =>
      listen(name, (event) => {
        const apply = step(event.payload);
        if (!hydrated.current) {
          queued.current.push(apply);
          return;
        }
        setState(apply);
      }),
    );

    api
      .interviewState()
      .then((snapshot) => {
        if (!alive) return;
        let next = fromSnapshot(snapshot);
        for (const apply of queued.current) next = apply(next);
        queued.current = [];
        hydrated.current = true;
        setState(next);
      })
      .catch(() => {
        // Signed out, or an older backend: follow the events from empty.
        if (!alive) return;
        let next = EMPTY_INTERVIEW;
        for (const apply of queued.current) next = apply(next);
        queued.current = [];
        hydrated.current = true;
        setState(next);
      });

    // Heartbeat: while any window with this hook is alive the backend knows
    // somebody can still press Stop. Without one for a minute it ends the
    // session itself.
    const beat = (): void => {
      void api.sessionHeartbeat().catch(() => undefined);
    };
    beat();
    const heartbeat = window.setInterval(beat, 10_000);

    return () => {
      alive = false;
      window.clearInterval(heartbeat);
      for (const unlisten of unlisteners) void unlisten.then((stop) => stop());
    };
  }, []);

  return state;
}
