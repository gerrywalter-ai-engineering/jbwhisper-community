/**
 * The upper overlay's slide strip, as pure functions.
 *
 * Five slides — Conversation, Q/A, Diagrams, Code, Screens — each a list of
 * items, every item belonging to a turn. Selecting an item selects its turn in
 * both overlays (`workspace://select`). New items follow the newest one only
 * when the person has left the strip alone for eight seconds: the slider never
 * moves under somebody who is reading.
 */

import {
  shownAnswer,
  type CodeArtifact,
  type InterviewState,
  type Turn,
  type TurnAnswer,
  type TurnAttachment,
  type TurnDiagram,
} from '@mirror/protocol';

export type Slide = 'conversation' | 'qa' | 'notes' | 'diagrams' | 'code' | 'screens';

export const SLIDES: Slide[] = ['conversation', 'qa', 'notes', 'diagrams', 'code', 'screens'];

export const SLIDE_LABELS: Record<Slide, string> = {
  conversation: 'Conversation',
  qa: 'Q/A',
  notes: 'Notes',
  diagrams: 'Diagrams',
  code: 'Code',
  screens: 'Screens',
};

/** How long after a touch the slider holds still. */
export const FOLLOW_GUARD_MS = 8_000;

export type SlideItem =
  | { kind: 'qa'; turnId: number; turn: Turn; answer: TurnAnswer | null }
  | { kind: 'notes'; turnId: number; turn: Turn; answer: TurnAnswer }
  | { kind: 'diagram'; turnId: number; version: number; diagram: TurnDiagram }
  | { kind: 'code'; turnId: number; version: number; artifact: CodeArtifact }
  | { kind: 'screen'; turnId: number; attachment: TurnAttachment };

/** The items of a slide, oldest first. The conversation slide has none. */
export function slideItems(state: InterviewState, slide: Slide): SlideItem[] {
  const items: SlideItem[] = [];
  for (const turn of state.turns) {
    const answer = shownAnswer(turn);
    if (slide === 'qa') items.push({ kind: 'qa', turnId: turn.turnId, turn, answer });
    // The grounded notes of a turn: what the answer was given to stand on.
    if (slide === 'notes' && answer && answer.evidence.length > 0) {
      items.push({ kind: 'notes', turnId: turn.turnId, turn, answer });
    }
    if (slide === 'diagrams' && answer?.diagram) {
      items.push({ kind: 'diagram', turnId: turn.turnId, version: answer.version, diagram: answer.diagram });
    }
    if (slide === 'code' && answer) {
      for (const artifact of answer.code) {
        items.push({ kind: 'code', turnId: turn.turnId, version: answer.version, artifact });
      }
    }
    if (slide === 'screens') {
      for (const attachment of turn.attachments) {
        items.push({ kind: 'screen', turnId: turn.turnId, attachment });
      }
    }
  }
  return items;
}

/** Counts shown on the tabs, as numbers. */
export function slideCounts(state: InterviewState): Record<Slide, number> {
  return {
    conversation: 0,
    qa: slideItems(state, 'qa').length,
    notes: slideItems(state, 'notes').length,
    diagrams: slideItems(state, 'diagrams').length,
    code: slideItems(state, 'code').length,
    screens: slideItems(state, 'screens').length,
  };
}

/** The index of the first item of `turnId` in `items`, or -1. */
export function itemForTurn(items: SlideItem[], turnId: number): number {
  return items.findIndex((item) => item.turnId === turnId);
}

/** Whether the slider may move on its own now. */
export function shouldFollow(lastInteractionMs: number | null, nowMs: number): boolean {
  return lastInteractionMs === null || nowMs - lastInteractionMs >= FOLLOW_GUARD_MS;
}

/** Keep an index inside a list, newest when the list grew past it. */
export function clampIndex(index: number, length: number): number {
  if (length === 0) return 0;
  return Math.min(Math.max(index, 0), length - 1);
}

/** The turn before or after `turnId`, by id. */
export function neighbourTurn(state: InterviewState, turnId: number | null, step: -1 | 1): number | null {
  const ids = state.turns.map((turn) => turn.turnId);
  if (ids.length === 0) return null;
  if (turnId === null) return step === 1 ? ids[0]! : ids[ids.length - 1]!;
  const at = ids.indexOf(turnId);
  const next = ids[clampIndex(at + step, ids.length)];
  return next ?? null;
}

export type KeyAction =
  | { type: 'slide'; slide: Slide }
  | { type: 'item'; step: -1 | 1 }
  | { type: 'turn'; step: -1 | 1 }
  | { type: 'toggle' }
  | { type: 'switches' }
  | { type: 'collapse' };

/** The keyboard map (spec F4). `null` for keys the strip does not own. */
export function keyAction(event: { key: string; altKey: boolean }): KeyAction | null {
  if (event.key === 'Escape') return { type: 'collapse' };
  if (!event.altKey) return null;
  const digit = Number.parseInt(event.key, 10);
  if (digit >= 1 && digit <= SLIDES.length) return { type: 'slide', slide: SLIDES[digit - 1]! };
  switch (event.key) {
    case 'ArrowLeft':
      return { type: 'item', step: -1 };
    case 'ArrowRight':
      return { type: 'item', step: 1 };
    case 'ArrowUp':
      return { type: 'turn', step: -1 };
    case 'ArrowDown':
      return { type: 'turn', step: 1 };
    case 'w':
    case 'W':
      return { type: 'toggle' };
    case 's':
    case 'S':
      return { type: 'switches' };
    default:
      return null;
  }
}

/** The payload both overlays send and follow. */
export interface WorkspaceSelect {
  turnId: number;
  slide?: Slide;
  /** Which window sent it, so a window ignores its own echo. */
  from: 'ticker' | 'answer';
}

function words(text: string): string[] {
  return text
    .toLowerCase()
    .replace(/[^\p{L}\p{N}\s]/gu, ' ')
    .split(/\s+/)
    .filter((word) => word.length > 2);
}

/**
 * The turn an interviewer's transcript line asked, if any: the turn whose
 * question shares most of the line's words. Local and cheap; a line that is
 * mostly not the question ("okay, great, so…") gets no chip.
 */
export function turnForLine(state: InterviewState, text: string): number | null {
  const said = new Set(words(text));
  if (said.size < 3) return null;
  let best: { turnId: number; overlap: number } | null = null;
  for (const turn of state.turns) {
    const asked = words(turn.question);
    if (asked.length === 0) continue;
    const shared = asked.filter((word) => said.has(word)).length;
    const overlap = shared / Math.min(asked.length, said.size);
    if (overlap >= 0.6 && (!best || overlap > best.overlap)) best = { turnId: turn.turnId, overlap };
  }
  return best ? best.turnId : null;
}

/** One line of the agents' conversation in a training duplex. */
export interface AgentLine {
  speaker: 'interviewer' | 'candidate';
  text: string;
  /** `duplex` (training, Agent 01 asks) or `interview` (a real call). */
  mode: string;
}

/** Who a line is from, as the ticker labels it. */
export function agentLabel(line: AgentLine): string {
  if (line.speaker === 'candidate') return 'Agent 02';
  return line.mode === 'interview' ? 'Interviewer' : 'Agent 01';
}

/** Most agent lines kept on screen. */
export const AGENT_LINES_KEPT = 200;

/**
 * Fold a transcript fragment from `live://transcript` into the agents'
 * conversation: a fragment from the same speaker continues their line, a
 * change of speaker starts a new one.
 */
export function onAgentTalk(
  lines: AgentLine[],
  fragment: { speaker: string; text: string; mode?: string },
): AgentLine[] {
  const mode = fragment.mode ?? 'duplex';
  const speaker: AgentLine['speaker'] = fragment.speaker === 'candidate' ? 'candidate' : 'interviewer';
  if (fragment.text === '') return lines;
  const last = lines[lines.length - 1];
  if (last && last.speaker === speaker) {
    return [...lines.slice(0, -1), { speaker, text: last.text + fragment.text, mode: last.mode }];
  }
  if (fragment.text.trim() === '') return lines;
  return [...lines, { speaker, text: fragment.text.trimStart(), mode }].slice(-AGENT_LINES_KEPT);
}

/** One line of the conversation as the record holds it. */
export interface RecordLine {
  key: string;
  turnId: number | null;
  who: string;
  speaker: 'interviewer' | 'candidate';
  text: string;
  /** Still being asked: not on the record yet. */
  pending: boolean;
}

function sameWords(a: string, b: string): boolean {
  const norm = (text: string): string => words(text).join(' ');
  const left = norm(a);
  const right = norm(b);
  return left !== '' && (right.includes(left) || left.includes(right));
}

/**
 * The conversation the ticker shows, built from the interview record: the
 * same finalized question and the same answer text the answer field shows,
 * so the two cannot disagree. The only live line is a question still being
 * asked, which has no turn yet; it is marked pending and disappears into its
 * turn when the question is complete.
 */
export function recordConversation(state: InterviewState, talk: AgentLine[]): RecordLine[] {
  const lines: RecordLine[] = [];
  // A training always has Agent 01's spoken lines; a call on system audio has
  // none, and its questions are the interviewer's, not Agent 01's.
  const mode = talk[talk.length - 1]?.mode ?? 'interview';
  const asker = mode === 'interview' ? 'Interviewer' : 'Agent 01';
  for (const turn of state.turns) {
    lines.push({
      key: `q${turn.turnId}`,
      turnId: turn.turnId,
      who: asker,
      speaker: 'interviewer',
      text: turn.question,
      pending: false,
    });
    const answer = shownAnswer(turn);
    const text = answer ? [answer.text, answer.liveText].filter(Boolean).join('\n\n') : '';
    if (answer && text !== '') {
      lines.push({
        key: `a${turn.turnId}`,
        turnId: turn.turnId,
        who: answer.author === 'classic' ? 'Answer' : 'Agent 02',
        speaker: 'candidate',
        text,
        pending: false,
      });
    }
  }
  const last = talk[talk.length - 1];
  const known = state.turns.some((turn) => last !== undefined && sameWords(last.text, turn.question));
  if (last && last.speaker === 'interviewer' && last.text.trim() !== '' && !known) {
    lines.push({
      key: 'asking',
      turnId: null,
      who: `${asker} · asking…`,
      speaker: 'interviewer',
      text: last.text,
      pending: true,
    });
  }
  return lines;
}

/** Whether a transcript line matches the conversation search. */
export function matchesSearch(text: string, query: string): boolean {
  const needle = query.trim().toLowerCase();
  return needle === '' || text.toLowerCase().includes(needle);
}

/** The first sentence of a text, for the Q/A slide. */
export function firstSentence(text: string, limit = 160): string {
  const flat = text.replace(/\s+/g, ' ').trim();
  const match = /^(.+?[.!?])(\s|$)/.exec(flat);
  const sentence = match ? match[1]! : flat;
  return sentence.length > limit ? `${sentence.slice(0, limit - 1).trimEnd()}…` : sentence;
}
