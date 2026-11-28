/**
 * The training tab, as a route rather than as a column.
 *
 * Fourteen cards had accumulated here, every one of them `card--wide`, every
 * one of them open, in the order the phases were built. Calibration — the one
 * thing somebody has to do before any of the rest of it means anything — was
 * the second of fourteen identical panels, and nothing on the screen said so.
 * Somebody arriving for the first time had no way to tell the step they must
 * take tonight from the readout they will want in a month.
 *
 * So the column is split into four stages, and one thing decides what to do
 * next. Both of those decisions are here rather than in the component, because
 * they are the interesting part: which step somebody is on is a fact about
 * their state, not about their scroll position, and a fact can be asserted.
 *
 * Nothing here starts, stops or changes anything. It reads state that other
 * hooks already own and says where to look.
 */

import { blockingChecks } from './useCalibration';
import { describePlanLength, plannedQuestions } from './types';
import type {
  CategoryReadiness,
  DriftReport,
  TrainingMode,
  TrainingPlan,
  TrainingPreflight,
  VoiceProfileSummary,
} from './types';

// ---------------------------------------------------------------------------
// The stages
// ---------------------------------------------------------------------------

export type TrainingStageId = 'setup' | 'practise' | 'review' | 'profile';

export interface TrainingStage {
  id: TrainingStageId;
  /** The step number somebody reads down the rail. */
  step: number;
  label: string;
  /** What this stage is for, in one line, under the heading. */
  lead: string;
}

/**
 * The four stages, in the order of spec §13's journey.
 *
 * Set up, then practise, then look at what came out, then what is kept. The
 * order is the same as the old column's; what has changed is that only one of
 * them is on the screen at a time, and the rail says which.
 */
export const TRAINING_STAGES: readonly TrainingStage[] = [
  {
    id: 'setup',
    step: 1,
    label: 'Set up',
    lead: 'Check the microphone, then teach the app how you speak. You do this once.',
  },
  {
    id: 'practise',
    step: 2,
    label: 'Practice',
    lead: 'Answer questions out loud, in the way you choose to be asked.',
  },
  {
    id: 'review',
    step: 3,
    label: 'Review',
    lead: 'Approve what was captured. Nothing is learned from an answer until you do.',
  },
  {
    id: 'profile',
    step: 4,
    label: 'Your profile',
    lead: 'What your practice has built, and everything kept on this machine.',
  },
];

/**
 * The cards, by the id they are given in the workspace.
 *
 * Named so the router can point at one: "run the checks" has to be able to send
 * somebody to the preflight card and not merely to the stage it lives in.
 */
export const TRAINING_CARDS = {
  preflight: 'train-preflight',
  calibration: 'train-calibration',
  plan: 'train-plan',
  start: 'train-start',
  guided: 'train-guided',
  simulation: 'train-simulation',
  drills: 'train-drills',
  live: 'train-live',
  captured: 'train-captured',
  improve: 'train-improve',
  report: 'train-report',
  readiness: 'train-readiness',
  drift: 'train-drift',
  voice: 'train-voice',
  data: 'train-data',
} as const;

export type TrainingCardId = (typeof TRAINING_CARDS)[keyof typeof TRAINING_CARDS];

/** Which stage a card is on, so pointing at a card is enough to route to it. */
const CARD_STAGE: Record<TrainingCardId, TrainingStageId> = {
  [TRAINING_CARDS.preflight]: 'setup',
  [TRAINING_CARDS.calibration]: 'setup',
  [TRAINING_CARDS.plan]: 'practise',
  [TRAINING_CARDS.start]: 'practise',
  [TRAINING_CARDS.guided]: 'practise',
  [TRAINING_CARDS.simulation]: 'practise',
  [TRAINING_CARDS.drills]: 'practise',
  [TRAINING_CARDS.live]: 'practise',
  [TRAINING_CARDS.captured]: 'review',
  [TRAINING_CARDS.improve]: 'review',
  [TRAINING_CARDS.report]: 'review',
  [TRAINING_CARDS.readiness]: 'profile',
  [TRAINING_CARDS.drift]: 'profile',
  [TRAINING_CARDS.voice]: 'profile',
  [TRAINING_CARDS.data]: 'profile',
};

export function stageOfCard(card: TrainingCardId): TrainingStageId {
  return CARD_STAGE[card];
}

/** The runner card a running session is being answered in, if it has one. */
export function runnerCard(mode: TrainingMode): TrainingCardId | null {
  if (mode === 'guided') return TRAINING_CARDS.guided;
  if (mode === 'simulation') return TRAINING_CARDS.simulation;
  if (mode === 'drill') return TRAINING_CARDS.drills;
  if (mode === 'reading_calibration' || mode === 'paraphrase_calibration') {
    return TRAINING_CARDS.calibration;
  }
  return null;
}

// ---------------------------------------------------------------------------
// What to do next
// ---------------------------------------------------------------------------

/**
 * Everything the router reads.
 *
 * All of it is state some hook already owns. Passing it in rather than reaching
 * for it keeps the decision a function of its arguments, which is the only
 * reason it can be checked.
 */
export interface TrainingRouteInput {
  /** `null` until the checks have been read. Not a pass — see `useCalibration`. */
  preflight: TrainingPreflight | null;
  sessionActive: boolean;
  /** The mode the running session is in. Meaningless while `sessionActive` is false. */
  sessionMode: TrainingMode;
  /** How many captured answers are still waiting for somebody. */
  pending: number;
  profile: VoiceProfileSummary;
  /** `null` until the comparison has come back. */
  drift: DriftReport | null;
  /** `null` before one has been worked out. */
  plan: TrainingPlan | null;
  readiness: readonly CategoryReadiness[];
}

/**
 * The one thing to do next, and where it is.
 *
 * `urgent` is for a step that stops the rest of the tab from working, not for a
 * step that is merely first. A microphone nothing can hear is urgent; not
 * having calibrated yet is only the beginning.
 */
export interface TrainingNextStep {
  card: TrainingCardId;
  stage: TrainingStageId;
  /** What to do, in the second person and in one short line. */
  title: string;
  /** Why it is worth doing, in one sentence. */
  detail: string;
  /** What the button says. */
  action: string;
  urgent: boolean;
}

function step(
  card: TrainingCardId,
  title: string,
  detail: string,
  action: string,
  urgent = false,
): TrainingNextStep {
  return { card, stage: stageOfCard(card), title, detail, action, urgent };
}

/**
 * Where somebody is, in priority order.
 *
 * The order is the argument. A session that is running beats everything, because
 * a person mid-answer being told to go and calibrate is the tab talking over
 * them. Then the things that block — nothing checked, a microphone that is not
 * working — because no later step produces anything without them. Then the
 * queue, because an unreviewed answer is work already done that is not counting
 * for anything yet. Then drift, then tonight's session.
 *
 * There is always an answer. "Nothing needed" is not a state this returns: with
 * everything green the next step is another session, which is true and is what
 * somebody opened the tab for.
 */
export function nextStep(input: TrainingRouteInput): TrainingNextStep {
  const { preflight, sessionActive, sessionMode, pending, profile, drift, plan } = input;

  if (sessionActive) {
    const card = runnerCard(sessionMode) ?? TRAINING_CARDS.start;
    return step(
      card,
      'A session is running',
      'Finish it or stop it before starting anything else — it is the one holding the microphone.',
      'Go to the session',
    );
  }

  if (preflight === null) {
    return step(
      TRAINING_CARDS.preflight,
      'Check this machine can hear you',
      'Nothing has been checked yet. It takes a second and it is all done locally.',
      'Run the checks',
      true,
    );
  }

  const blockers = blockingChecks(preflight).length;
  if (blockers > 0) {
    return step(
      TRAINING_CARDS.preflight,
      `${blockers} thing${blockers === 1 ? '' : 's'} to sort out first`,
      'A session cannot record anything until these are working. Each row says what to do.',
      'Fix them',
      true,
    );
  }

  // The backend's own verdict, separately from the rows it based it on. The two
  // are computed in the same place and should never disagree, but a session
  // cannot start while this is false, so somebody must not be sent to a Start
  // button that will refuse them — see `canStartCalibration`.
  if (!preflight.ready) {
    return step(
      TRAINING_CARDS.preflight,
      'Not everything is ready yet',
      'The checks came back with something worth looking at before you spend an evening on this.',
      'Have a look',
      true,
    );
  }

  // The voice feature being off is not a step somebody can take on this tab, so
  // an unavailable profile skips the calibration prompt rather than sending
  // them to a card that will tell them it is switched off.
  if (profile.available && profile.confidenceLevel === 'not_trained') {
    return step(
      TRAINING_CARDS.calibration,
      'Calibrate your voice',
      'Read a few short passages out loud so the app learns your pace and phrasing. This is the one thing everything else builds on.',
      'Start calibration',
    );
  }

  if (pending > 0) {
    return step(
      TRAINING_CARDS.captured,
      `${pending} answer${pending === 1 ? '' : 's'} waiting for you`,
      'Nothing is learned from an answer until you have approved it. This is the quickest win on the tab.',
      'Review them',
    );
  }

  if (drift?.state === 'update_recommended') {
    return step(
      TRAINING_CARDS.drift,
      'Your speaking style has moved',
      'How you have been answering lately no longer matches the profile on file. Learning it again takes a moment.',
      'Have a look',
    );
  }

  if (plan && plannedQuestions(plan) > 0) {
    return step(
      TRAINING_CARDS.start,
      'Tonight’s session is ready',
      `${describePlanLength(plan)} Everything is set up — pick a mode and start.`,
      'Start a session',
    );
  }

  return step(
    TRAINING_CARDS.start,
    'Start a session',
    'Everything is set up. Pick how you want to be asked, and answer out loud.',
    'Start a session',
  );
}

// ---------------------------------------------------------------------------
// What each stage is showing
// ---------------------------------------------------------------------------

/**
 * The mark beside a stage on the rail.
 *
 * A word or a count, never a colour on its own: the rail has to read the same
 * to somebody who cannot tell the amber one from the green one, which is why
 * `text` is what is rendered and `tone` only paints it.
 */
export interface StageMark {
  text: string | null;
  tone: 'ok' | 'attention' | 'warn' | 'muted';
}

const NOTHING: StageMark = { text: null, tone: 'muted' };

/**
 * What each stage has to say for itself, at a glance.
 *
 * The point of the rail is that somebody can see where the work is without
 * opening all four. So a count of waiting answers is on Review whether or not
 * they are looking at it, and a blocked check is on Set up from anywhere.
 */
export function stageMarks(input: TrainingRouteInput): Record<TrainingStageId, StageMark> {
  const { preflight, sessionActive, pending, profile, drift, plan } = input;

  const blockers = blockingChecks(preflight).length;
  const setup: StageMark =
    preflight === null
      ? { text: 'not checked', tone: 'attention' }
      : blockers > 0
        ? { text: `${blockers} to fix`, tone: 'warn' }
        : !preflight.ready
          ? { text: 'have a look', tone: 'warn' }
          : profile.available && profile.confidenceLevel === 'not_trained'
            ? { text: 'calibrate', tone: 'attention' }
            : { text: 'ready', tone: 'ok' };

  const planned = plan ? plannedQuestions(plan) : 0;
  const practise: StageMark = sessionActive
    ? { text: 'running', tone: 'ok' }
    : planned > 0
      ? { text: `${planned} planned`, tone: 'muted' }
      : NOTHING;

  const review: StageMark =
    pending > 0 ? { text: String(pending), tone: 'attention' } : NOTHING;

  const profileMark: StageMark =
    drift?.state === 'update_recommended'
      ? { text: 'out of date', tone: 'attention' }
      : NOTHING;

  return { setup, practise, review, profile: profileMark };
}

// ---------------------------------------------------------------------------
// Practise: the ways to practise, and where somebody is in one
// ---------------------------------------------------------------------------

/** One way to practise, as a tile on the Practise stage. */
export type PracticeChoice =
  | 'gpt_live'
  | 'guided'
  | 'simulation'
  | 'drill'
  | 'live'
  | 'transcript';

export interface PracticeTile {
  id: PracticeChoice;
  title: string;
  /** Six words or so. The full explanation is in the tile's hint. */
  line: string;
  /** The training mode this tile starts, or `null` for the GPT-Live interviewer. */
  mode: TrainingMode | null;
}

/**
 * The tiles, in the order they are offered.
 *
 * The GPT-Live interviewer is first and set apart: it is the one that talks to
 * you, and the closest thing to a real interview on the tab. Calibration is not
 * here; it belongs to Set up.
 */
/** The GPT-Live interviewer: first, and set apart on the Practise stage. */
export const FEATURED_TILE: PracticeTile = {
  id: 'gpt_live',
  title: 'Live interviewer',
  line: 'A JB-Live voice interviews you out loud.',
  mode: null,
};

export const PRACTICE_TILES: readonly PracticeTile[] = [
  FEATURED_TILE,
  { id: 'guided', title: 'Guided questions', line: 'One question at a time.', mode: 'guided' },
  {
    id: 'simulation',
    title: 'Mock interview',
    line: 'A full interview, feedback at the end.',
    mode: 'simulation',
  },
  { id: 'drill', title: 'Drill one question', line: 'Say one answer better.', mode: 'drill' },
  { id: 'live', title: 'Real interview', line: 'Capture answers from a live call.', mode: 'live' },
  {
    id: 'transcript',
    title: 'From a recording',
    line: 'Pull answers from a transcript.',
    mode: 'transcript',
  },
];

export const GPT_LIVE_HINT =
  'Agent 01, a JB-Live interviewer, speaks first and asks questions out loud. You answer ' +
  'into the microphone, or a second JB-Live answers so you can listen. Needs an OpenAI key.';

/** The tile a training mode belongs to, if it has one. */
export function tileOfMode(mode: TrainingMode): PracticeChoice | null {
  return PRACTICE_TILES.find((tile) => tile.mode === mode)?.id ?? null;
}

/** The four steps of practising, as the timeline on the Practise stage shows them. */
export type PracticePhase = 'choose' | 'start' | 'answer' | 'review';

export const PRACTICE_PHASES: readonly { id: PracticePhase; label: string }[] = [
  { id: 'choose', label: 'Choose' },
  { id: 'start', label: 'Start' },
  { id: 'answer', label: 'Answer out loud' },
  { id: 'review', label: 'Review' },
];

/**
 * Where somebody is in practising.
 *
 * A running session is always "answer": that is what they are doing. Having
 * opened a way to practise is "start". Otherwise, answers waiting to be looked
 * at make it "review"; with nothing waiting, it is back to "choose".
 */
export function practicePhase(input: {
  chosen: boolean;
  active: boolean;
  pending: number;
}): PracticePhase {
  if (input.active) return 'answer';
  if (input.chosen) return 'start';
  if (input.pending > 0) return 'review';
  return 'choose';
}
