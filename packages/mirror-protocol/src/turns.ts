/**
 * The interview as turns: one interviewer question and everything made for it.
 *
 * The backend's interview repository is the record; this is the same fold on
 * the window side, so a window that hydrated from `get_interview_state` and
 * then followed the events ends where the record does. Pure, like
 * `answers.ts`, so the desktop overlays and the phone run one implementation.
 *
 * Rules, stated once:
 *
 * 1. A turn is keyed by `turnId`. Every answer version belongs to exactly one.
 * 2. Every version is kept — superseded, failed and cancelled ones included.
 *    Nothing written in an interview disappears from it.
 * 3. An answer is `grounded` only when the backend says so. The windows never
 *    upgrade a basis; they only show what the record decided.
 * 4. Events for a turn or version the window has not seen are dropped, except
 *    `turnCommitted`, which creates the turn, and `started`, which creates the
 *    version inside a known turn.
 * 5. Excerpts are stored once, by id.
 */

// --- vocabulary ------------------------------------------------------------------

export type Basis = 'grounded' | 'live';
export type Author = 'classic' | 'agent02' | 'gpt_live';
export type Answerer = 'classic' | 'agent02';
export type TurnKind =
  | 'experience'
  | 'knowledge'
  | 'architecture'
  | 'coding'
  | 'screen'
  | 'behavioural'
  | 'other';
export type TurnOrigin = 'spoken' | 'typed' | 'screenshot' | 'follow_up';
export type Part = 'grounded' | 'live';
export type AnswerState =
  | 'streaming'
  | 'done'
  | 'error'
  | 'cancelled'
  | 'superseded'
  | 'discarded';
export type Strength = 'strong' | 'partial';
export type DiagramSwitch = 'off' | 'auto' | 'always';

export interface LiveSwitches {
  notesFirst: boolean;
  diagrams: DiagramSwitch;
  codingTests: boolean;
  screensJoin: boolean;
}

export const DEFAULT_SWITCHES: LiveSwitches = {
  notesFirst: true,
  diagrams: 'auto',
  codingTests: true,
  screensJoin: true,
};

export type SwitchName = keyof LiveSwitches;

export interface Excerpt {
  id: string;
  path: string;
  heading: string[];
  text: string;
  score: number;
  retriever: 'lexical' | 'semantic' | 'fused';
}

export interface CodeArtifact {
  id: string;
  language: string;
  title: string;
  code: string;
  notes: string;
}

export interface TurnDiagram {
  kind: string;
  grammar: string;
  mermaid: string;
  /** A short walk through the diagram, shown under it. */
  steps?: string[];
  required: boolean;
}

export interface BasisChange {
  part: Part;
  basis: Basis;
  reason: string;
  sentence: string | null;
}

export interface TurnAnswer {
  version: number;
  mode: string;
  provider: string;
  model: string;
  basis: Basis;
  author: Author;
  fromCache: boolean;
  state: AnswerState;
  /** The short answer from the notes when grounded; otherwise the answer. */
  text: string;
  /** What the model added beneath a grounded answer. */
  liveText: string;
  message: string | null;
  firstTokenMs: number;
  totalMs: number;
  reviewText: string;
  reviewState: AnswerState | null;
  evidence: string[];
  strength: Strength | null;
  diagram: TurnDiagram | null;
  code: CodeArtifact[];
  basisChanges: BasisChange[];
}

export interface TurnSearch {
  raw: string;
  query: string;
  mode: string;
  elapsedMs: number;
  hit: boolean;
  hits: { id: string; score: number }[];
  indexRevision: string;
  fromCache: boolean;
}

export interface TurnAttachment {
  id: string;
  kind: string;
  thumbnail: string;
  summary: string;
  isNewTask: boolean;
}

export interface Turn {
  turnId: number;
  question: string;
  kind: TurnKind;
  origin: TurnOrigin;
  segmentIds: number[];
  openedAtMs: number;
  searches: TurnSearch[];
  answers: TurnAnswer[];
  attachments: TurnAttachment[];
}

export interface SwitchChange {
  atMs: number;
  name: string;
  from: string;
  to: string;
}

export interface InterviewState {
  turns: Turn[];
  excerpts: Record<string, Excerpt>;
  switches: LiveSwitches;
  answerer: Answerer;
  switchChanges: SwitchChange[];
}

export const EMPTY_INTERVIEW: InterviewState = {
  turns: [],
  excerpts: {},
  switches: DEFAULT_SWITCHES,
  answerer: 'classic',
  switchChanges: [],
};

// --- event payloads (the additive fields the backend sends) -----------------------

export interface TurnCommittedInput {
  turnId: number;
  question: string;
  kind: TurnKind;
  origin: TurnOrigin;
  segmentIds?: number[];
}

export interface TurnStartedInput {
  turnId?: number;
  version: number;
  variant?: 'original' | 'grounded';
  question: string;
  answerMode?: string;
  provider?: string;
  model?: string;
  kind?: TurnKind;
  basis?: Basis;
  author?: Author;
  fromCache?: boolean;
}

export interface TurnDeltaInput {
  turnId?: number | null;
  version: number;
  variant?: 'original' | 'grounded';
  text: string;
  part?: Part;
}

export interface TurnDoneInput {
  turnId?: number | null;
  version: number;
  variant?: 'original' | 'grounded';
  text: string;
  liveText?: string;
  firstTokenMs?: number;
  totalMs?: number;
}

export interface TurnErrorInput {
  turnId?: number | null;
  version: number;
  variant?: 'original' | 'grounded';
  message: string;
}

export interface EvidenceInput {
  turnId: number;
  version: number;
  strength: Strength;
  excerpts: Excerpt[];
}

export interface BasisChangedInput {
  turnId: number;
  version: number;
  part: Part;
  basis: Basis;
  reason: string;
  sentence?: string | null;
}

export interface TurnDiagramInput {
  turnId?: number | null;
  version: number;
  kind: string;
  grammar: string;
  mermaid: string;
  steps?: string[];
  required?: boolean;
}

export interface CodeInput {
  turnId?: number | null;
  version: number;
  artifacts: CodeArtifact[];
}

export interface AttachmentInput {
  turnId: number;
  id: string;
  kind: string;
  thumbnail?: string;
  summary?: string;
  isNewTask?: boolean;
}

// --- helpers ---------------------------------------------------------------------

function blankAnswer(version: number): TurnAnswer {
  return {
    version,
    mode: '',
    provider: '',
    model: '',
    basis: 'live',
    author: 'classic',
    fromCache: false,
    state: 'streaming',
    text: '',
    liveText: '',
    message: null,
    firstTokenMs: 0,
    totalMs: 0,
    reviewText: '',
    reviewState: null,
    evidence: [],
    strength: null,
    diagram: null,
    code: [],
    basisChanges: [],
  };
}

/** The turn a version belongs to, by the event's own id or by searching. */
export function turnOfVersion(
  state: InterviewState,
  version: number,
  hint?: number | null,
): number | null {
  if (hint != null && state.turns.some((turn) => turn.turnId === hint)) return hint;
  const found = state.turns.find((turn) =>
    turn.answers.some((answer) => answer.version === version),
  );
  return found ? found.turnId : null;
}

function mapTurn(
  state: InterviewState,
  turnId: number,
  change: (turn: Turn) => Turn,
): InterviewState {
  let touched = false;
  const turns = state.turns.map((turn) => {
    if (turn.turnId !== turnId) return turn;
    touched = true;
    return change(turn);
  });
  return touched ? { ...state, turns } : state;
}

function mapAnswer(
  state: InterviewState,
  version: number,
  hint: number | null | undefined,
  change: (answer: TurnAnswer) => TurnAnswer,
): InterviewState {
  const turnId = turnOfVersion(state, version, hint);
  if (turnId === null) return state;
  return mapTurn(state, turnId, (turn) => {
    if (!turn.answers.some((answer) => answer.version === version)) return turn;
    return {
      ...turn,
      answers: turn.answers.map((answer) =>
        answer.version === version ? change(answer) : answer,
      ),
    };
  });
}

/** How an error message says the answer ended; matches the backend. */
export function stateForMessage(message: string): AnswerState {
  const lower = message.toLowerCase();
  if (lower.includes('superseded')) return 'superseded';
  if (lower.includes('cancelled') || lower.includes('canceled')) return 'cancelled';
  return 'error';
}

// --- transitions -----------------------------------------------------------------

export function onTurnCommitted(
  state: InterviewState,
  input: TurnCommittedInput,
): InterviewState {
  const existing = state.turns.find((turn) => turn.turnId === input.turnId);
  if (existing) {
    // A full-duplex question read again: the turn follows its wording.
    return mapTurn(state, input.turnId, (turn) => ({
      ...turn,
      question: input.question,
      kind: input.kind,
    }));
  }
  const turn: Turn = {
    turnId: input.turnId,
    question: input.question,
    kind: input.kind,
    origin: input.origin,
    segmentIds: input.segmentIds ?? [],
    openedAtMs: Date.now(),
    searches: [],
    answers: [],
    attachments: [],
  };
  const turns = [...state.turns, turn].sort((a, b) => a.turnId - b.turnId);
  return { ...state, turns };
}

export function onTurnStarted(state: InterviewState, input: TurnStartedInput): InterviewState {
  const turnId = input.turnId ?? turnOfVersion(state, input.version);
  if (turnId == null) return state;
  // A started event that arrived before its turnCommitted makes the turn.
  let next = state.turns.some((turn) => turn.turnId === turnId)
    ? state
    : onTurnCommitted(state, {
        turnId,
        question: input.question,
        kind: input.kind ?? 'other',
        origin: 'spoken',
      });

  if (input.variant === 'grounded') {
    return mapAnswer(next, input.version, turnId, (answer) => ({
      ...answer,
      reviewText: '',
      reviewState: 'streaming',
    }));
  }

  next = mapTurn(next, turnId, (turn) =>
    turn.answers.some((answer) => answer.version === input.version)
      ? turn
      : { ...turn, answers: [...turn.answers, blankAnswer(input.version)] },
  );
  return mapAnswer(next, input.version, turnId, (answer) => ({
    ...answer,
    mode: input.answerMode ?? answer.mode,
    provider: input.provider ?? answer.provider,
    model: input.model ?? answer.model,
    basis: input.basis ?? 'live',
    author: input.author ?? 'classic',
    fromCache: input.fromCache ?? false,
    state: 'streaming',
    text: '',
    liveText: '',
    message: null,
  }));
}

export function onTurnDelta(state: InterviewState, input: TurnDeltaInput): InterviewState {
  return mapAnswer(state, input.version, input.turnId, (answer) => {
    if (input.variant === 'grounded') {
      return { ...answer, reviewText: answer.reviewText + input.text };
    }
    if (input.part === 'live' && answer.basis === 'grounded') {
      return { ...answer, liveText: answer.liveText + input.text };
    }
    return { ...answer, text: answer.text + input.text };
  });
}

export function onTurnDone(state: InterviewState, input: TurnDoneInput): InterviewState {
  return mapAnswer(state, input.version, input.turnId, (answer) => {
    if (input.variant === 'grounded') {
      return { ...answer, reviewText: input.text, reviewState: 'done' };
    }
    return {
      ...answer,
      text: input.text,
      liveText: input.liveText ?? answer.liveText,
      state: 'done',
      message: null,
      firstTokenMs: input.firstTokenMs ?? answer.firstTokenMs,
      totalMs: input.totalMs ?? answer.totalMs,
    };
  });
}

export function onTurnError(state: InterviewState, input: TurnErrorInput): InterviewState {
  return mapAnswer(state, input.version, input.turnId, (answer) => {
    if (input.variant === 'grounded') {
      return { ...answer, reviewState: stateForMessage(input.message) };
    }
    // What had streamed stays: rule 2.
    return { ...answer, state: stateForMessage(input.message), message: input.message };
  });
}

export function onEvidence(state: InterviewState, input: EvidenceInput): InterviewState {
  const excerpts = { ...state.excerpts };
  for (const excerpt of input.excerpts) {
    if (!excerpts[excerpt.id]) excerpts[excerpt.id] = excerpt;
  }
  let next: InterviewState = { ...state, excerpts };
  next = mapTurn(next, input.turnId, (turn) =>
    turn.answers.some((answer) => answer.version === input.version)
      ? turn
      : { ...turn, answers: [...turn.answers, blankAnswer(input.version)] },
  );
  return mapAnswer(next, input.version, input.turnId, (answer) => ({
    ...answer,
    evidence: input.excerpts.map((excerpt) => excerpt.id),
    strength: input.strength,
  }));
}

export function onBasisChanged(
  state: InterviewState,
  input: BasisChangedInput,
): InterviewState {
  return mapAnswer(state, input.version, input.turnId, (answer) => ({
    ...answer,
    basis:
      input.part === 'grounded' || answer.liveText === '' ? input.basis : answer.basis,
    basisChanges: [
      ...answer.basisChanges,
      {
        part: input.part,
        basis: input.basis,
        reason: input.reason,
        sentence: input.sentence ?? null,
      },
    ],
  }));
}

export function onTurnDiagram(state: InterviewState, input: TurnDiagramInput): InterviewState {
  if (input.mermaid.trim() === '') return state;
  return mapAnswer(state, input.version, input.turnId, (answer) => ({
    ...answer,
    diagram: {
      kind: input.kind,
      grammar: input.grammar,
      mermaid: input.mermaid,
      steps: input.steps ?? [],
      required: input.required ?? false,
    },
  }));
}

export function onCode(state: InterviewState, input: CodeInput): InterviewState {
  return mapAnswer(state, input.version, input.turnId, (answer) => ({
    ...answer,
    code: input.artifacts,
  }));
}

export function onAttachment(state: InterviewState, input: AttachmentInput): InterviewState {
  return mapTurn(state, input.turnId, (turn) =>
    turn.attachments.some((known) => known.id === input.id)
      ? turn
      : {
          ...turn,
          attachments: [
            ...turn.attachments,
            {
              id: input.id,
              kind: input.kind,
              thumbnail: input.thumbnail ?? '',
              summary: input.summary ?? '',
              isNewTask: input.isNewTask ?? false,
            },
          ],
        },
  );
}

export function onSwitches(state: InterviewState, switches: LiveSwitches): InterviewState {
  return { ...state, switches };
}

export function onAnswerer(state: InterviewState, answerer: Answerer): InterviewState {
  return { ...state, answerer };
}

/**
 * The backend's snapshot, normalised. Missing fields take their defaults, so a
 * snapshot from an older backend still renders.
 */
export function fromSnapshot(snapshot: Partial<InterviewState> | null | undefined): InterviewState {
  if (!snapshot) return EMPTY_INTERVIEW;
  return {
    turns: snapshot.turns ?? [],
    excerpts: snapshot.excerpts ?? {},
    switches: { ...DEFAULT_SWITCHES, ...(snapshot.switches ?? {}) },
    answerer: snapshot.answerer ?? 'classic',
    switchChanges: snapshot.switchChanges ?? [],
  };
}

// --- presentation ----------------------------------------------------------------

/** The version a turn shows: the newest that finished, else the newest. */
export function shownAnswer(turn: Turn): TurnAnswer | null {
  const done = [...turn.answers].reverse().find((answer) => answer.state === 'done');
  return done ?? turn.answers[turn.answers.length - 1] ?? null;
}

/** The excerpts an answer was given, in order, that the window knows. */
export function answerExcerpts(state: InterviewState, answer: TurnAnswer): Excerpt[] {
  return answer.evidence
    .map((id) => state.excerpts[id])
    .filter((excerpt): excerpt is Excerpt => excerpt !== undefined);
}

/** The basis as words, never only a colour. */
export function basisLabel(answer: TurnAnswer): string {
  if (answer.basis === 'grounded') {
    const notes = answer.evidence.length;
    return `grounded · ${notes} ${notes === 1 ? 'note' : 'notes'}`;
  }
  return 'live · not from your notes';
}

const AUTHOR_LABELS: Record<Author, string> = {
  classic: 'Classic',
  agent02: 'Agent 02',
  gpt_live: 'GPT-Live',
};

export function authorLabel(author: Author): string {
  return AUTHOR_LABELS[author] ?? author;
}

/** A local Obsidian link to a note at a heading. Never a network URL. */
export function obsidianLink(excerpt: Pick<Excerpt, 'path' | 'heading'>): string {
  const heading = excerpt.heading.length > 0 ? `#${excerpt.heading[excerpt.heading.length - 1]}` : '';
  return `obsidian://open?path=${encodeURIComponent(excerpt.path + heading)}`;
}

/** Counts for the slide tabs: Q/A, diagrams, code, screens. */
export function workspaceCounts(state: InterviewState): {
  qa: number;
  diagrams: number;
  code: number;
  screens: number;
} {
  let diagrams = 0;
  let code = 0;
  let screens = 0;
  for (const turn of state.turns) {
    const shown = shownAnswer(turn);
    if (shown?.diagram) diagrams += 1;
    code += shown?.code.length ?? 0;
    screens += turn.attachments.length;
  }
  return { qa: state.turns.length, diagrams, code, screens };
}
