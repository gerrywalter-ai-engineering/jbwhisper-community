/**
 * The domain vocabulary shared by the desktop overlays and the Android mirror.
 *
 * These types were defined in `src/lib/types.ts` and consumed only by the
 * renderer. They live here now because the phone renders the same things from
 * the same events, and two definitions of `AnswerStarted` would drift the first
 * time a field was added to one of them.
 *
 * `src/lib/types.ts` re-exports everything here, so the desktop's imports are
 * unchanged.
 */

// --- audio ----------------------------------------------------------------------

export type AudioSource = 'system' | 'microphone' | 'aux';

const AUDIO_SOURCE_LABELS: Record<AudioSource, string> = {
  system: 'System audio',
  microphone: 'Microphone',
  aux: 'Auxiliary',
};

export function audioSourceLabel(source: AudioSource): string {
  return AUDIO_SOURCE_LABELS[source];
}

// --- transcription --------------------------------------------------------------

export type SessionState = 'connecting' | 'ready' | 'reconnecting' | 'closed' | 'failed';

export type SpeakerRole = 'candidate' | 'interviewer' | 'host' | 'unknown';

/** Test-only ground truth is intentionally absent from production wire types. */
export type AttributionMethod =
  | 'enrolled_voice'
  | 'session_cluster'
  | 'source_prior'
  | 'semantic_resolution'
  | 'unknown';

export interface SpeakerAttribution {
  speakerId: string;
  displayName: string | null;
  role: SpeakerRole;
  /** Observation transport, never the speaker's identity. */
  source: AudioSource;
  acousticConfidence: number;
  roleConfidence: number;
  method: AttributionMethod;
  revision: number;
}

export interface TranscriptAttributionFields {
  speaker?: SpeakerAttribution;
  overlapGroup?: number;
  attributionPending?: boolean;
  attributionRevision?: number;
}

export function transcriptAttributionLabel(
  transcript: Pick<TranscriptSegment, 'source' | 'speaker'>,
): string {
  const speaker = transcript.speaker;
  return speaker
    ? `${speaker.speakerId}, ${transcript.source}, ${speaker.role}`
    : audioSourceLabel(transcript.source);
}

export type AttributionTone = 'role' | 'pending' | 'unknown' | 'source_only';

export interface TranscriptAttributionDisplay {
  identity: string;
  source: string;
  role: string | null;
  confidence: string | null;
  status: string;
  tone: AttributionTone;
}

const SPEAKER_ROLE_LABELS: Record<SpeakerRole, string> = {
  candidate: 'Candidate',
  interviewer: 'Interviewer',
  host: 'Host',
  unknown: 'Unknown',
};

export function speakerRoleLabel(role: SpeakerRole): string {
  return SPEAKER_ROLE_LABELS[role];
}

export function attributionConfidencePercent(speaker: SpeakerAttribution): number {
  return Math.round(Math.max(0, Math.min(1, speaker.roleConfidence)) * 100);
}

export function transcriptAttributionDisplay(
  transcript: Pick<
    TranscriptSegment,
    'source' | 'speaker' | 'attributionPending' | 'overlapGroup'
  >,
): TranscriptAttributionDisplay {
  const source = audioSourceLabel(transcript.source);
  const speaker = transcript.speaker;
  if (!speaker) {
    return {
      identity: source,
      source,
      role: null,
      confidence: null,
      status: 'Source-only',
      tone: 'source_only',
    };
  }

  const pending = transcript.attributionPending === true;
  const overlap = transcript.overlapGroup !== undefined;
  const role = speakerRoleLabel(speaker.role);
  const confidence = `${attributionConfidencePercent(speaker)}%`;
  const identity = speaker.displayName?.trim() || speaker.speakerId;
  if (pending) {
    return {
      identity,
      source,
      role,
      confidence,
      status: overlap ? 'Overlap review' : 'Pending',
      tone: 'pending',
    };
  }
  if (speaker.role === 'unknown') {
    return {
      identity,
      source,
      role,
      confidence,
      status: 'Unknown',
      tone: 'unknown',
    };
  }
  return {
    identity,
    source,
    role,
    confidence,
    status: overlap ? 'Overlap' : role,
    tone: 'role',
  };
}

const SESSION_STATE_LABELS: Record<SessionState, string> = {
  connecting: 'connecting',
  ready: 'live',
  reconnecting: 'reconnecting',
  closed: 'stopped',
  failed: 'failed',
};

export function sessionStateLabel(state: SessionState): string {
  return SESSION_STATE_LABELS[state];
}

/**
 * A state in which whatever is on screen for that source is no longer current.
 *
 * Half-recognised words from a dead socket read exactly like words still being
 * spoken, which is the one thing an interview overlay must never do.
 */
export function clearsTheLine(state: SessionState): boolean {
  return state === 'failed' || state === 'reconnecting' || state === 'closed';
}

/** Text the provider is still revising. Carries the whole line so far. */
export interface TranscriptPartial extends TranscriptAttributionFields {
  source: AudioSource;
  text: string;
  startedAtMs: number;
  receivedAtMs: number;
}

/** Text the provider has committed to. */
export interface TranscriptSegment extends TranscriptAttributionFields {
  id: number;
  source: AudioSource;
  text: string;
  startedAtMs: number;
  endedAtMs: number;
}

/**
 * A transcription session changing state.
 *
 * `provider` and `model` are present on the desktop event and absent from the
 * mirrored frame — see `wire.ts`. Nothing in either overlay renders them.
 */
export interface SttStatusEvent {
  kind: 'state';
  source: AudioSource;
  state: SessionState;
  provider: string;
  model: string;
  message: string | null;
}

// --- answers --------------------------------------------------------------------

export type AnswerMode =
  | 'model_only'
  | 'rag_dominant'
  | 'hybrid'
  | 'screen_dominant'
  | 'coding'
  | 'deep_reasoning';

const ANSWER_MODE_LABELS: Record<AnswerMode, string> = {
  model_only: 'general knowledge',
  rag_dominant: 'from your notes',
  hybrid: 'notes + knowledge',
  screen_dominant: 'from the screen',
  coding: 'code',
  deep_reasoning: 'reasoning',
};

export function answerModeLabel(mode: AnswerMode): string {
  return ANSWER_MODE_LABELS[mode] ?? mode;
}

/**
 * What to call a diagram kind on screen.
 *
 * An explicit table rather than un-snaking the identifier, because the useful
 * names are the ones with acronyms in them: `er_diagram` title-cased is "Er
 * Diagram", and `cicd_pipeline` is "Cicd Pipeline". Both look like a bug.
 *
 * An unknown kind falls back to the raw identifier. The backend catalogue is
 * the source of truth and a desktop build can be older than the one that sent
 * the event, in which case showing `code_ownership_map` is honest and showing
 * nothing is not.
 */
const DIAGRAM_KIND_LABELS: Record<string, string> = {
  system_architecture: 'System architecture',
  c4_context: 'C4 context',
  c4_container: 'C4 container',
  c4_component: 'C4 component',
  class_diagram: 'Class diagram',
  sequence_diagram: 'Sequence diagram',
  activity_diagram: 'Activity diagram',
  state_machine: 'State machine',
  er_diagram: 'ER diagram',
  api_flow: 'API flow',
  dependency_graph: 'Dependency graph',
  component_graph: 'Component graph',
  data_flow: 'Data flow',
  deployment_diagram: 'Deployment diagram',
  network_diagram: 'Network diagram',
  cicd_pipeline: 'CI/CD pipeline',
  git_branch_graph: 'Git branch graph',
  event_architecture: 'Event architecture',
  microservice_map: 'Microservice map',
  auth_flow: 'Auth flow',
  agent_workflow: 'Agent workflow',
  rag_architecture: 'RAG architecture',
  llm_pipeline: 'LLM pipeline',
  call_graph: 'Call graph',
  repo_file_tree: 'Repository tree',
  code_ownership_map: 'Code ownership map',
};

export function diagramLabel(kind: string): string {
  return DIAGRAM_KIND_LABELS[kind] ?? kind;
}

export type AnswerVariant = 'original' | 'grounded';

/** An absent variant means the original. Normalised in exactly one place. */
export function answerVariant(value: AnswerVariant | undefined): AnswerVariant {
  return value === 'grounded' ? 'grounded' : 'original';
}

/** An answer beginning, with the model that is writing it. */
export interface AnswerStarted {
  version: number;
  variant?: AnswerVariant;
  question: string;
  answerMode: AnswerMode;
  provider: string;
  model: string;
  /** Whether anything grounds a personal claim. Shown, because the reader
      needs to know when they are on their own memory. */
  grounded: boolean;
  /** The turn this answer belongs to. Absent from older backends. */
  turnId?: number;
  kind?: import('./turns.ts').TurnKind;
  /** What the answer stands on, decided by the backend from stored evidence. */
  basis?: import('./turns.ts').Basis;
  author?: import('./turns.ts').Author;
  fromCache?: boolean;
}

export interface AnswerDelta {
  version: number;
  variant?: AnswerVariant;
  text: string;
  turnId?: number | null;
  /** Which half of a two-part answer this fragment is. */
  part?: import('./turns.ts').Part;
}

export interface AnswerDone {
  version: number;
  variant?: AnswerVariant;
  text: string;
  firstTokenMs: number;
  totalMs: number;
  turnId?: number | null;
  /** The live part beneath a grounded answer. */
  liveText?: string;
}

export interface AnswerError {
  version: number;
  variant?: AnswerVariant;
  message: string;
  turnId?: number | null;
}

/**
 * A terminal/start event older than the newest accepted run must not mutate
 * the overlay. Equality is valid because all events in one stream share it.
 */
export function isStaleAnswerVersion(newest: number, incoming: number): boolean {
  return incoming < newest;
}

/**
 * Did this run stop because a newer question replaced it?
 *
 * Matched on the backend's own wording for a cancellation. Everything else on
 * the error channel is a real failure and is shown as one.
 */
export function isSuperseded(message: string): boolean {
  return message.toLowerCase().includes('superseded');
}
