/**
 * Types mirroring the Rust IPC surface.
 *
 * Two serialisation conventions are in play and the difference is deliberate:
 *
 * - `AppConfig` and everything under it uses `snake_case`, because it is the
 *   same shape the user edits in `config.toml`.
 * - Purpose-built IPC responses use `camelCase`.
 *
 * Fields the backend skips when empty are optional here (`?`); fields it always
 * emits are `T | null`.
 */

/**
 * Types shared with the Android mirror.
 *
 * These used to be defined here. They moved to `packages/mirror-protocol` when
 * the phone started rendering the same events, because two definitions of
 * `AnswerStarted` drift the first time a field is added to one of them. They
 * are re-exported so every existing import of this module still works.
 */
export {
  answerModeLabel,
  answerVariant,
  audioSourceLabel,
  isStaleAnswerVersion,
  isSuperseded,
  sessionStateLabel,
  transcriptAttributionDisplay,
  transcriptAttributionLabel,
} from '@mirror/protocol';
export type {
  AnswerDelta,
  AnswerDone,
  AnswerError,
  AnswerMode,
  AnswerStarted,
  AnswerVariant,
  AudioSource,
  AttributionTone,
  AttributionMethod,
  SessionState,
  SpeakerAttribution,
  SpeakerRole,
  SttStatusEvent,
  TranscriptPartial,
  TranscriptSegment,
} from '@mirror/protocol';

import type {
  AudioSource,
  SessionState,
  TranscriptAttributionFields,
} from '@mirror/protocol';

export type Provider = 'openai' | 'openrouter' | 'lizard' | 'ollama' | 'llama_cpp';

/** Runtimes that run on this machine. */
export const LOCAL_PROVIDERS: readonly Provider[] = ['lizard', 'ollama', 'llama_cpp'];

export function isLocalProvider(provider: Provider): boolean {
  return LOCAL_PROVIDERS.includes(provider);
}

/**
 * What a probe found.
 *
 * Six states rather than a boolean, because they need different advice. They
 * all look like "not working" from outside, and the fixes have nothing in
 * common: start the server, load a model, start the *API* server that the
 * desktop app does not start for you, sign in, or correct the address.
 */
export type LocalState =
  | 'ready'
  | 'no_model'
  | 'unreachable'
  | 'unexpected'
  | 'api_not_started'
  | 'signed_out';

export interface LocalProviderStatus {
  provider: Provider;
  label: string;
  baseUrl: string;
  state: LocalState;
  /** Already written by the backend, including the command that fixes it. */
  message: string;
  models: string[];
  latencyMs: number;
  /** Whether this account may route anything here, regardless of connection. */
  entitled: boolean;
}

/** The lamp colour for a local runtime. */
export function localLampClass(status: LocalProviderStatus | undefined): string {
  if (!status) return 'dot--off';
  if (status.state === 'ready') return status.entitled ? 'dot--ok' : 'dot--warn';
  // Amber, not off: the server is there. Off would send somebody to start
  // something that is already running.
  if (
    status.state === 'no_model' ||
    status.state === 'unexpected' ||
    status.state === 'api_not_started' ||
    status.state === 'signed_out'
  ) {
    return 'dot--warn';
  }
  return 'dot--off';
}

/**
 * Whether anything local is usable right now.
 *
 * What the header light reads. Connected but not entitled is not usable: the
 * light would otherwise be green beside a selector that refuses every choice.
 */
export function anyLocalReady(statuses: readonly LocalProviderStatus[]): boolean {
  return statuses.some((status) => status.state === 'ready' && status.entitled);
}

export type ModelRole =
  | 'realtime_stt'
  | 'conversation_intelligence'
  | 'understanding_orchestrator'
  | 'retrieval_planner'
  | 'evidence_judge'
  | 'interview_answer'
  | 'deep_reasoning'
  | 'vision'
  | 'coding'
  | 'diagram'
  | 'training_question'
  | 'fallback';

export type QualityProfile = 'best' | 'balanced' | 'fast';

export type SecretSource = 'environment' | 'credential_manager' | 'leased' | 'hosted';

// --- configuration -----------------------------------------------------------

export interface ModelRoleConfig {
  provider: Provider;
  model: string;
  fallback_provider?: Provider;
  fallback_model?: string;
  /** `0` means no timeout, which is what a persistent realtime socket wants. */
  timeout_ms: number;
  /** Explicit capability gate for the experimental Responses Multi-agent beta. */
  supports_responses_multi_agent: boolean;
}

export type RoleMap = Partial<Record<ModelRole, ModelRoleConfig>>;

export interface VaultConfig {
  id?: string;
  name?: string;
  environment?: "test" | "production";
  attachment_dir?: string;
  index_path?: string | null;
  embedding_model_version?: string;
  path?: string;
  include_globs: string[];
  exclude_globs: string[];
  max_file_bytes: number;
}

export type VadBackendKind = 'energy' | 'disabled';

export interface VadConfig {
  enabled: boolean;
  backend: VadBackendKind;
  speech_threshold_dbfs: number;
  silence_threshold_dbfs: number;
  min_speech_ms: number;
  hangover_ms: number;
  pre_roll_ms: number;
  max_span_ms: number;
}

export interface AudioConfig {
  system_device?: string;
  microphone_device?: string;
  aux_device?: string;
  capture_system: boolean;
  capture_microphone: boolean;
  capture_aux: boolean;
  /**
   * Which capture source carries the questions being answered.
   *
   * `system` in a real interview: that is whatever the machine is playing,
   * which is the person on the call — in Practice mode too. `microphone` means
   * you ask and it answers you, and is only used when chosen here.
   */
  questions_from: AudioSource;
  target_sample_rate: number;
  frame_ms: number;
  ring_buffer_ms: number;
  vad: VadConfig;
}

export interface ModelsConfig {
  active_profile: QualityProfile;
  best: RoleMap;
  balanced: RoleMap;
  fast: RoleMap;
  overrides: RoleMap;
}

export interface RetrievalConfig {
  max_tool_calls: number;
  max_raw_chunks: number;
  max_final_chunks: number;
  evidence_token_budget: number;
  fts_candidates: number;
  vector_candidates: number;
  rrf_k: number;
  tool_timeout_ms: number;
  answer_time_budget_ms: number;
}

export type OrchestrationMode = 'bounded_fanout' | 'hosted_multi_agent_beta';

export interface AgentOrchestrationConfig {
  enabled: boolean;
  mode: OrchestrationMode;
  max_specialists: number;
  hosted_multi_agent_beta: boolean;
}

export interface PrivacyConfig {
  outbound_inspector: boolean;
  log_outbound_payloads: boolean;
  redact_secrets: boolean;
  allow_screen_capture: boolean;
  allow_vault_access: boolean;
}

export interface RecordingConfig {
  enabled: boolean;
  record_system_audio: boolean;
  record_microphone: boolean;
  record_screen: boolean;
  segment_seconds: number;
  output_dir?: string;
  confirm_before_cleanup: boolean;
}

export type OverlayKind = 'ticker' | 'answer';

/** Physical geometry, in the coordinate space Windows reports. */
export interface Placement {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface OverlayWindowConfig {
  visible: boolean;
  /** Locked overlays ignore the mouse entirely (click-through). */
  locked: boolean;
  opacity: number;
  blur: boolean;
  display?: string;
  /** Remembered geometry per display name. */
  placements: Record<string, Placement>;
}

export interface OverlayConfig {
  ticker: OverlayWindowConfig;
  answer: OverlayWindowConfig;
  /** At launch: the app left, the ticker over the answer right. */
  arrange_at_start?: boolean;
}

// --- audio --------------------------------------------------------------------

export type DeviceDirection = 'input' | 'output';

export interface AudioDeviceInfo {
  name: string;
  direction: DeviceDirection;
  isDefault: boolean;
  sampleRate: number;
  channels: number;
}

export interface DeviceCatalogue {
  inputs: AudioDeviceInfo[];
  outputs: AudioDeviceInfo[];
}

export interface SourceTelemetry {
  source: AudioSource;
  device: string | null;
  deviceSampleRate: number | null;
  deviceChannels: number | null;
  frames: number;
  samples: number;
  /** Samples the driver produced that did not fit in the ring buffer. */
  droppedSamples: number;
  levelDbfs: number;
  speech: boolean;
  queueDepth: number;
  peakQueueDepth: number;
  meanProcessUs: number;
  peakProcessUs: number;
  vadConfiguredBackend: VadBackendKind;
  vadActiveBackend: VadBackendKind;
  vadBackendVersion: string;
  speechStarted: number;
  speechUpdated: number;
  speechStopped: number;
  speechTruncated: number;
}

export interface AudioTelemetry {
  running: boolean;
  sampleRate: number;
  frameMs: number;
  uptimeMs: number;
  sources: SourceTelemetry[];
}

export interface AudioLevelEvent {
  source: AudioSource;
  levelDbfs: number;
  speech: boolean;
}

export interface AudioStatusEvent {
  source: AudioSource;
  state: 'running' | 'stopped' | 'failed' | 'unavailable';
  device: string | null;
  message: string | null;
}

export interface SpeechSpanSummary {
  id: number;
  source: AudioSource;
  startedAtNs: number;
  endedAtNs: number | null;
  durationMs: number;
  sampleRate: number;
  onsetConfidence: number;
  endConfidence: number;
  truncated: boolean;
  logicalTurnId: number;
}

export interface AudioSpeechEvent {
  span: SpeechSpanSummary;
}

export const AUDIO_SOURCES: readonly AudioSource[] = ['system', 'microphone', 'aux'];

const AUDIO_SOURCE_HINTS: Record<AudioSource, string> = {
  system: 'What the machine plays — the interviewer, captured in loopback',
  microphone: 'Your voice',
  aux: 'A second interface or room mic',
};

export function audioSourceHint(source: AudioSource): string {
  return AUDIO_SOURCE_HINTS[source];
}

/** Which endpoint list a source picks its device from. */
export function audioSourceDirection(source: AudioSource): DeviceDirection {
  return source === 'system' ? 'output' : 'input';
}

// --- transcription --------------------------------------------------------------

export interface LiveLine extends TranscriptAttributionFields {
  text: string;
  startedAtMs: number;
  updatedAtMs: number;
}

export interface SttTelemetry {
  source: AudioSource;
  state: SessionState;
  provider: string | null;
  model: string | null;
  message: string | null;
  connects: number;
  reconnects: number;
  connectMs: number;
  chunksSent: number;
  bytesSent: number;
  /** Audio dropped because the upload could not keep up. */
  audioShed: number;
  partials: number;
  finals: number;
  /** Silence broken to words on screen — the latency a user actually feels. */
  speechToPartialMs: number;
  partialToFinalMs: number;
}

export interface TranscriptionTelemetry {
  running: boolean;
  sources: SttTelemetry[];
  segments: number;
}

// --- conversation intelligence --------------------------------------------------

export type Intent =
  | 'none'
  | 'statement'
  | 'question'
  | 'follow_up'
  | 'coding_task'
  | 'screen_reference'
  | 'behavioral'
  | 'system_design';

export type QuestionStatus = 'none' | 'forming' | 'complete';

export type Complexity = 'low' | 'medium' | 'high';

export type ScreenFidelity = 'none' | 'low' | 'high';

export type SpecialistKind =
  | 'evidence'
  | 'session_memory'
  | 'screen'
  | 'technical_reasoning';

/** A reading of the conversation, produced entirely by a model. */
export interface VersionedState {
  /** Monotonic. Anything older than what you have already seen is stale. */
  version: number;
  /** Raw transcript revision captured when this model evaluation started. */
  transcriptRevision: number;
  /** Advances only when the model identifies a new interviewer question. */
  questionRevision: number;
  intent: Intent;
  question_status: QuestionStatus;
  is_new_question: boolean;
  active_question: string | null;
  answer_goal: string | null;
  constraints: string[];
  topics: string[];
  needs_rag: boolean;
  needs_personal_context: boolean;
  needs_session_memory: boolean;
  needs_screen: boolean;
  screen_fidelity: ScreenFidelity;
  complexity: Complexity;
  confidence: number;
  specialist_hints: SpecialistKind[];
  /** Distinct interviewers heard so far. More than one means a panel. */
  interviewer_count: number;
  /**
   * Who spoke the most recent interviewer material — a name if one was used,
   * otherwise a role. Null when they cannot be told apart.
   */
  current_speaker: string | null;
  provider: string;
  model: string;
  latencyMs: number;
  usedFallback: boolean;
  /** The transcript this reading was made from. */
  context: string;
}

/** Public name for the expanded, revision-aware understanding result. */
export type UnderstandingSnapshot = VersionedState;

export interface ConversationTelemetry {
  running: boolean;
  evaluations: number;
  /** Requests abandoned because the transcript moved on. */
  cancelled: number;
  failures: number;
  lastLatencyMs: number;
  transcriptRevision: number;
  publishedTranscriptRevision: number;
  questionRevision: number;
  /** Current ingestion-owned interviewer source revision. */
  evaluationRevision: number;
  /** Confidence of the newest published understanding, when available. */
  confidence: number | null;
  lastCancellationReason: string | null;
  lastError: string | null;
  state: VersionedState | null;
}

export interface ScreenFrameMetadata {
  display: string;
  frameHash: string;
  width: number;
  height: number;
  bytes: number;
  ageMs: number;
}

/** What one explicit capture produced. Metadata only, as everywhere else. */
export interface ScreenCaptureResult {
  changed: boolean;
  frame: ScreenFrameMetadata;
}

/** One monitor the screenshot button captured. Mirrors `PlannedScreen`. */
export interface PlannedScreen {
  /** "screen 01", "screen 02", … left to right. */
  label: string;
  display: string;
  x: number;
  y: number;
  width: number;
  height: number;
  primary: boolean;
  position: string | null;
}

/** Where attached context came from. */
export type ContextOrigin = 'screens' | 'image' | 'pdf' | 'text';

/** How an attachment travels to the backend. Mirrors `AttachmentInput`. */
export type AskAttachmentInput =
  | { source: 'path'; path: string }
  | { source: 'bytes'; name: string; mime: string | null; base64: string }
  | { source: 'text'; name: string; text: string };

/** What the ticker's input submits. Mirrors `AskRequest`. */
export interface AskRequest {
  question?: string;
  attachment?: AskAttachmentInput;
}

/** What asking produced: the Answer window block it streams into. */
export interface AskOutcome {
  version: number;
  question: string;
  origin: ContextOrigin | null;
  label: string | null;
  screens: PlannedScreen[];
  truncated: boolean;
}

/** Which global shortcut fired, and what it did. */
export interface HotkeyTriggered {
  action: 'toggle_capture' | 'toggle_understanding' | 'capture_screen';
  active: boolean;
  error: string | null;
}

/** Metadata only; screenshot pixels never cross the Tauri boundary. */
export interface ScreenCacheStats {
  running: boolean;
  captures: number;
  changedFrames: number;
  unchangedFrames: number;
  captureFailures: number;
  analysesStarted: number;
  analysesCompleted: number;
  analysisFailures: number;
  retainedFrames: number;
  cachedAnalyses: number;
  latestFrame: ScreenFrameMetadata | null;
  lastError: string | null;
}

const INTENT_LABELS: Record<Intent, string> = {
  none: 'nothing yet',
  statement: 'statement',
  question: 'question',
  follow_up: 'follow-up',
  coding_task: 'coding task',
  screen_reference: 'screen reference',
  behavioral: 'behavioural',
  system_design: 'system design',
};

export function intentLabel(intent: Intent): string {
  return INTENT_LABELS[intent];
}

const QUESTION_STATUS_LABELS: Record<QuestionStatus, string> = {
  none: 'no question',
  forming: 'forming',
  complete: 'complete',
};

export function questionStatusLabel(status: QuestionStatus): string {
  return QUESTION_STATUS_LABELS[status];
}

/** The retrieval flags, in the order they read most naturally. */
export const CONTEXT_NEEDS = [
  { key: 'needs_rag', label: 'Second Brain' },
  { key: 'needs_personal_context', label: 'Own experience' },
  { key: 'needs_session_memory', label: 'Earlier in session' },
  { key: 'needs_screen', label: 'Screen' },
] as const satisfies readonly { key: keyof VersionedState; label: string }[];

// --- vault and tools ------------------------------------------------------------

export interface IndexStats {
  files: number;
  chunks: number;
  embeddedChunks: number;
}

export interface ScanReport {
  scanned: number;
  unchanged: number;
  indexed: number;
  removed: number;
  skipped: number;
  chunks: number;
}

export interface VaultStatus {
  vaultId?: string | null;
  name?: string | null;
  environment?: string | null;
  configured: boolean;
  path: string | null;
  scanning: boolean;
  stats: IndexStats;
  lastScan: ScanReport | null;
  lastError: string | null;
}

export interface ScoredChunk {
  id: string;
  path: string;
  headingPath: string[];
  text: string;
  modifiedAt: string;
  score: number;
}

/**
 * One indexed note, rolled up from its chunks.
 *
 * The counts panel says how many notes and chunks there are; this is the list
 * behind those numbers. `category` is the note's top folder, which is where the
 * ingest side files things, so grouping by it groups by subject.
 */
export interface VaultNote {
  path: string;
  category: string;
  title: string;
  modifiedAt: string;
  size: number;
  chunks: number;
  embeddedChunks: number;
}

/** A note holding chunks the embedding model has not seen. */
export interface PendingNote {
  path: string;
  category: string;
  title: string;
  modifiedAt: string;
  chunks: number;
  pendingChunks: number;
  /** The opening of the first pending chunk: what would be sent, in words. */
  sample: string;
}

export interface PendingReport {
  provider: Provider;
  /** Pending is measured against this model; another model's vectors do not count. */
  model: string;
  /** False when there is no credential to embed with, so submitting cannot work. */
  embeddingAvailable: boolean;
  totalPending: number;
  notes: PendingNote[];
}

export interface EmbedOutcome {
  embedded: number;
  status: VaultStatus;
}

/** The result of one tool call, exactly as the model would receive it. */
export interface ToolOutcome {
  id: string;
  name: string;
  ok: boolean;
  content: string;
  items: number;
  elapsedMs: number;
}

export interface DisplayInfo {
  name: string;
  x: number;
  y: number;
  width: number;
  height: number;
  scaleFactor: number;
  primary: boolean;
}

export interface FeatureFlags {
  speculative_retrieval: boolean;
  session_memory: boolean;
  vision: boolean;
  recording: boolean;
  difficult_question_escalation: boolean;
  multi_model_deliberation: boolean;
}

export interface LoggingConfig {
  filter: string;
  to_file: boolean;
  json: boolean;
  max_files: number;
}

/**
 * The `[training]` section of `config.toml` — spec §14 and §11.3.
 *
 * `snake_case`, like everything else under {@link AppConfig}, because it is the
 * same shape somebody can open in an editor.
 *
 * Mirrored in full rather than in the part the settings screen offers. A
 * partial mirror is how a later change comes to build a config object from
 * scratch and write a file with half of somebody's settings missing from it —
 * and this section holds the folder their answers are written to.
 */
export interface TrainingConfig {
  enabled: boolean;
  /** At or above this, a captured pair is filed without anybody looking. */
  auto_save_confidence: number;
  /** Microphone silence that ends an answer. */
  answer_settle_ms: number;
  /** Shorter answers than this are never filed on their own. */
  min_answer_words: number;
  /** How sure we have to be of who spoke before a capture may be kept. */
  min_speaker_confidence: number;
  /** A single answer turn is closed after this however it is going. */
  max_answer_ms: number;
  /** The vault folder trained answers are written into. */
  folder: string;
  prefer_trained_answers: boolean;
  /** Whether a captured answer may be written to the vault at all. */
  capture_evidence: boolean;
  warm_up_is_evidence: boolean;
  /** Whether the audio of a training session is kept. Off by default. */
  retain_raw_audio: boolean;
  /** Days a finished session is kept. `0` keeps everything, and is the default. */
  session_retention_days: number;
  sessions_folder: string;
  /** How many questions of a guided session are warm-ups. */
  warm_up_questions: number;
  readiness: ReadinessConfig;
}

/**
 * How readiness is worked out — design decision D3.
 *
 * Every number here is a threshold somebody could reasonably disagree with,
 * and none of them is offered on a screen: retuning the ladder changes what
 * every subject on the readiness card says about itself, and there is no way
 * to put that in front of somebody as a choice they could make sense of. It is
 * mirrored so the settings round-trip carries it, and for no other reason.
 */
export interface ReadinessConfig {
  target_samples: number;
  target_answer_words: number;
  min_confidence: number;
  length_weight: number;
  confidence_weight: number;
  recency_half_life_days: number;
  stale_below: number;
  min_distinct_ratio: number;
  starting_at: number;
  basic_at: number;
  usable_at: number;
  strong_at: number;
  well_calibrated_at: number;
  max_suggested_questions: number;
  max_plan_items: number;
  max_plan_questions: number;
  stale_priority_lift: number;
  role_priority_lift: number;
  default_answer_seconds: number;
}

/**
 * The `[voice]` section — how the candidate's speaking style is learned.
 *
 * Style only. Nothing under here can widen what an answer may claim about the
 * candidate; `enabled` is the master switch behind the Personal voice tick on
 * the voice card.
 */
export interface VoiceConfig {
  enabled: boolean;
  min_samples: number;
  max_prompt_examples: number;
  min_example_words: number;
  harvest_confidence: number;
  profile_rebuild_after_new_samples: number;
  max_profile_chars: number;
  max_example_chars: number;
  min_profile_confidence: number;
  /** Absent when nobody has chosen and the profile decides. */
  answer_voice?: AnswerVoice;
  answer_length: AnswerLength;
  /**
   * How many of the newest samples the drift comparison measures, and the
   * floor below which it answers `insufficient_recent_data` instead.
   */
  drift_recent_samples: number;
  /** A change on any one axis at or past this is worth mentioning. */
  drift_minor_change: number;
  /** A change on any one axis at or past this is worth acting on. */
  drift_update_change: number;
}

export interface AppConfig {
  vault: VaultConfig;
  audio: AudioConfig;
  models: ModelsConfig;
  retrieval: RetrievalConfig;
  orchestration: AgentOrchestrationConfig;
  privacy: PrivacyConfig;
  recording: RecordingConfig;
  training: TrainingConfig;
  voice: VoiceConfig;
  overlay: OverlayConfig;
  features: FeatureFlags;
  logging: LoggingConfig;
  /** GPT-Live. Optional because older builds did not send it. */
  live?: LiveConfig;
}

// --- GPT-Live ----------------------------------------------------------------

/** Who writes into the answer box. */
export type AnswerEngineKind = 'classic' | 'gpt_live';
export const ANSWER_ENGINES: readonly AnswerEngineKind[] = ['classic', 'gpt_live'];

/** Where GPT-Live sends work it delegates. */
export type LiveDelegation = 'client' | 'responses';

export interface LiveConfig {
  answer_engine: AnswerEngineKind;
  model: string;
  voice: string;
  delegation: LiveDelegation;
  backend_model: string;
  answer_settle_ms: number;
  max_delegation_excerpts: number;
  /** Notes search: hybrid if back within this, else good keyword hits. */
  grounding_target_ms: number;
  /** Notes search never waits longer than this. */
  grounding_max_ms: number;
  interviewer_voice: string;
  interview_role: string;
  interviewer_output_device?: string | null;
  play_candidate: boolean;
  /** Agent 02, the separate GPT-Live answerer. */
  answerer_voice: string;
  answerer_output_device?: string | null;
  /** What Agent 01 says first, word for word. Empty: it greets freely. */
  opening_line: string;
  /** The app source Agent 01 speaks into during training. */
  agent01_feeds: AgentFeed;
  /** The app source Agent 02 speaks into during training. */
  agent02_feeds: AgentFeed;
  // --- GPT-Live 1.2. Optional: older configs lack them.
  /** Per-role model overrides; empty means `model`. */
  interviewer_model?: string;
  answerer_model?: string;
  /** Reply timing per role, fixed at session start. */
  interviewer_eagerness?: SpeechEagerness;
  answerer_eagerness?: SpeechEagerness;
  drill_eagerness?: SpeechEagerness;
  transport?: LiveTransport;
  /** Standby: seconds of quiet before the session idles (5–60). */
  standby_idle_s?: number;
}

/** `speech_eagerness`: how readily GPT-Live starts a reply during a pause. */
export type SpeechEagerness = 'low' | 'medium' | 'high';
export const SPEECH_EAGERNESS: readonly SpeechEagerness[] = ['low', 'medium', 'high'];

/** How a GPT-Live session travels. WebRTC carries video; WebSocket is the fallback. */
export type LiveTransport = 'webrtc' | 'websocket';
export const LIVE_TRANSPORTS: readonly LiveTransport[] = ['webrtc', 'websocket'];

/** One row of OpenAI's voice table, as the backend lists it (`live_voices`). */
export interface LiveVoiceInfo {
  id: string;
  name: string;
  language: string;
  region: string;
  presentation: string;
}


/** Which of the app's own sources a GPT-Live agent speaks into. */
export type AgentFeed = 'system' | 'microphone' | 'nothing';
export const AGENT_FEEDS: readonly AgentFeed[] = ['system', 'microphone', 'nothing'];

export function agentFeedLabel(feed: AgentFeed): string {
  switch (feed) {
    case 'system':
      return 'System audio';
    case 'microphone':
      return 'Microphone';
    case 'nothing':
      return 'Nothing';
  }
}

/** Who answers Agent 01, the GPT-Live interviewer, in training. */
export type DuplexCandidate = 'microphone' | 'gpt_live' | 'through_app';
/** The person first: that is the normal training. */
export const DUPLEX_CANDIDATES: readonly DuplexCandidate[] = [
  'microphone',
  'gpt_live',
  'through_app',
];

export function duplexCandidateLabel(candidate: DuplexCandidate): string {
  switch (candidate) {
    case 'microphone':
      return 'I answer (microphone)';
    case 'gpt_live':
      return 'Agent 02 (separate JB-Live)';
    case 'through_app':
      return 'Through the app';
  }
}

export function duplexCandidateHint(candidate: DuplexCandidate): string {
  switch (candidate) {
    case 'microphone':
      return 'Agent 01 asks, you answer into the microphone, and Agent 01 hears you. With the interview running, the answer box helps you.';
    case 'gpt_live':
      return 'Agent 02 is its own JB-Live instance with its own voice. It hears Agent 01 directly and its answers fill the answer box.';
    case 'through_app':
      return "The interview's JB-Live answers Agent 01 from system audio, like a real call. Needs the interview running with JB-Live, and Agent 01 speaking into System audio (Devices → JB-Live agents).";
  }
}

/** Who a duplex transcript line belongs to, named for the mode it came from. */
export function duplexSpeakerLabel(
  speaker: LiveTranscript['speaker'],
  candidate: DuplexCandidate,
): string {
  if (speaker === 'interviewer') return 'Agent 01';
  return candidate === 'microphone' ? 'You' : 'Agent 02';
}

export type LiveMode = 'interview' | 'duplex';

export interface LiveStatus {
  mode: LiveMode;
  state: 'connecting' | 'live' | 'reconnecting' | 'stopping' | 'failed' | 'stopped';
  model: string;
  message: string | null;
  sessionId: string | null;
}

export interface LiveTranscript {
  mode: LiveMode;
  speaker: 'interviewer' | 'candidate';
  text: string;
}

export interface LiveTelemetry {
  answerEngine: AnswerEngineKind;
  interviewRunning: boolean;
  duplexRunning: boolean;
  duplexCandidate: DuplexCandidate | null;
  ownsAnswers: boolean;
  answers: number;
  delegations: number;
  audioChunks: number;
  audioShed: number;
  /** The duplex interviewer is answered by the interview's own GPT-Live. */
  duplexThroughApp: boolean;
  /** Characters GPT-Live has transcribed from the question source. */
  heardChars: number;
  /** Which capture source the interview answerer is hearing. */
  listeningTo: AudioSource | null;
  groundings: number;
  lastGrounding: LiveGrounding | null;
  lastStatus: LiveStatus | null;
}

/** One search of the Second Brain for the answering agent. */
export interface LiveGrounding {
  query: string;
  mode: 'hybrid' | 'keyword' | 'skipped';
  /** Whether anything relevant was found, not merely returned. */
  grounded: boolean;
  excerpts: number;
  elapsedMs: number;
}

/** "Grounded · hybrid · 212 ms · kafka redpanda" — one line for a status bar. */
export function describeGrounding(grounding: LiveGrounding | null): string | null {
  if (!grounding) return null;
  if (grounding.mode === 'skipped') return 'Notes not searched';
  const verdict = grounding.grounded
    ? `Grounded in ${grounding.excerpts} note${grounding.excerpts === 1 ? '' : 's'}`
    : 'No matching notes';
  return `${verdict} · ${grounding.mode} · ${grounding.elapsedMs} ms · ${grounding.query}`;
}

/** Whether a grounding stayed within the latency the answer path is built for. */
export function groundingWithinTarget(grounding: LiveGrounding, targetMs: number): boolean {
  return grounding.elapsedMs <= targetMs;
}

/**
 * Connected, fed, and still deaf: audio has been flowing to GPT-Live for a
 * while and it has not transcribed a word. Almost always the question source
 * is the wrong one, or nothing is playing on it.
 */
export function liveHearsNothing(telemetry: LiveTelemetry | null): boolean {
  return (
    telemetry !== null &&
    telemetry.interviewRunning &&
    telemetry.audioChunks >= 250 &&
    telemetry.heardChars === 0
  );
}

/** A named arrangement of sources, engine and training duplex. */
export interface LiveSetup {
  id: 'interview' | 'practice';
  title: string;
  detail: string;
  questionsFrom: AudioSource;
  answerEngine: AnswerEngineKind;
  /** `undefined`: no training duplex. */
  duplex?: DuplexCandidate;
  /** Whether the interviewer is played into the system-audio output. */
  playInterviewer?: boolean;
  /** Whether the main Start (the interview) must be running. */
  needsInterview: boolean;
  steps: string[];
}

export const LIVE_SETUPS: readonly LiveSetup[] = [
  {
    id: 'interview',
    title: 'Interview: the call asks, you answer on the mic',
    detail: 'System audio is the interviewer; JB-Live writes answers for you to say.',
    questionsFrom: 'system',
    answerEngine: 'gpt_live',
    needsInterview: true,
    steps: [
      'Devices → System audio: the output the call plays on (its meter must move when they talk).',
      'Press Start at the top.',
      'Answers appear in the answer box while the interviewer is still finishing the question.',
    ],
  },
  {
    id: 'practice',
    title: 'Practice: you ask on the mic, JB-Live answers',
    detail: 'The other way round. Your microphone is the interviewer.',
    questionsFrom: 'microphone',
    answerEngine: 'gpt_live',
    needsInterview: true,
    steps: ['Press Start at the top.', 'Ask a question into the microphone.'],
  },
];

/**
 * OpenAI's GPT-Live voice table ("Managing GPT-Live sessions" → Voice options,
 * read 2026-12-22), in the table's order. `marin` is the documented default
 * voice but not a row of the table; it comes first so the default is always
 * offered. The table has no Thai voice. The backend's `live_voices` returns the
 * same list; this copy is the fallback when it cannot be asked.
 */
export const LIVE_VOICE_TABLE: readonly LiveVoiceInfo[] = [
  { id: 'marin', name: 'Marin', language: 'Standard', region: '', presentation: 'default voice' },
  { id: 'yomna', name: 'Yomna', language: 'Arabic', region: 'Egyptian', presentation: 'Feminine' },
  { id: 'nader', name: 'Nader', language: 'Arabic', region: 'Egyptian', presentation: 'Masculine' },
  { id: 'pearl', name: 'Pearl', language: 'English', region: 'Australian', presentation: 'Feminine' },
  { id: 'quartz', name: 'Quartz', language: 'English', region: 'Australian', presentation: 'Feminine' },
  { id: 'ripple', name: 'Ripple', language: 'English', region: 'Australian', presentation: 'Masculine' },
  { id: 'halo', name: 'Halo', language: 'English', region: 'British', presentation: 'Feminine' },
  { id: 'vesper', name: 'Vesper', language: 'English', region: 'British', presentation: 'Masculine' },
  { id: 'aabha', name: 'Aabha', language: 'English', region: 'Indian', presentation: 'Feminine' },
  { id: 'willow', name: 'Willow', language: 'English', region: 'Irish', presentation: 'Feminine' },
  { id: 'stone', name: 'Stone', language: 'English', region: 'Irish', presentation: 'Masculine' },
  { id: 'gleam', name: 'Gleam', language: 'English', region: 'North American', presentation: 'Feminine' },
  { id: 'meridian', name: 'Meridian', language: 'English', region: 'North American', presentation: 'Masculine' },
  { id: 'bossa', name: 'Bossa', language: 'Portuguese', region: 'Brazilian', presentation: 'Feminine' },
  { id: 'tempo', name: 'Tempo', language: 'Portuguese', region: 'Brazilian', presentation: 'Masculine' },
  { id: 'beacon', name: 'Beacon', language: 'English', region: 'Filipino', presentation: 'Masculine' },
  { id: 'delta', name: 'Delta', language: 'English', region: 'Southern U.S.', presentation: 'Feminine' },
  { id: 'cinder', name: 'Cinder', language: 'English', region: 'Southern U.S.', presentation: 'Masculine' },
  { id: 'calandria', name: 'Calandria', language: 'Spanish', region: 'Argentine', presentation: 'Feminine' },
  { id: 'compas', name: 'Compás', language: 'Spanish', region: 'Argentine', presentation: 'Masculine' },
  { id: 'hornero', name: 'Hornero', language: 'Spanish', region: 'Argentine', presentation: 'Masculine' },
  { id: 'luciernaga', name: 'Luciérnaga', language: 'Spanish', region: 'Mexican', presentation: 'Feminine' },
  { id: 'destello', name: 'Destello', language: 'Spanish', region: 'Mexican', presentation: 'Masculine' },
  { id: 'senda', name: 'Senda', language: 'Spanish', region: 'Spain', presentation: 'Feminine' },
  { id: 'lino', name: 'Lino', language: 'Spanish', region: 'Spain', presentation: 'Masculine' },
  { id: 'nuri', name: 'Nuri', language: 'German', region: '', presentation: 'Feminine' },
  { id: 'juni', name: 'Juni', language: 'German', region: '', presentation: 'Feminine' },
  { id: 'flitz', name: 'Flitz', language: 'German', region: '', presentation: 'Masculine' },
  { id: 'brise', name: 'Brise', language: 'French', region: '', presentation: 'Feminine' },
  { id: 'sillage', name: 'Sillage', language: 'French', region: '', presentation: 'Masculine' },
  { id: 'nira', name: 'Nira', language: 'Hindi', region: '', presentation: 'Feminine' },
  { id: 'harema', name: 'Harema', language: 'Japanese', region: '', presentation: 'Feminine' },
  { id: 'shida', name: 'Shida', language: 'Japanese', region: '', presentation: 'Masculine' },
  { id: 'noeul', name: 'Noeul', language: 'Korean', region: '', presentation: 'Feminine' },
  { id: 'sandeul', name: 'Sandeul', language: 'Korean', region: '', presentation: 'Masculine' },
  { id: 'bailin', name: 'Bailin', language: 'Mandarin Chinese', region: '', presentation: 'Feminine' },
  { id: 'tanyang', name: 'Tanyang', language: 'Mandarin Chinese', region: '', presentation: 'Masculine' },
  { id: 'yaz', name: 'Yaz', language: 'Turkish', region: '', presentation: 'Feminine' },
  { id: 'orkun', name: 'Orkun', language: 'Turkish', region: '', presentation: 'Masculine' },
];

/** "Gleam · North American, feminine" — one line for a voice picker. */
export function voiceLabel(voice: LiveVoiceInfo): string {
  const detail = [voice.region, voice.presentation.toLowerCase()].filter((part) => part !== '').join(', ');
  return detail === '' ? voice.name : `${voice.name} · ${detail}`;
}

/** Voices grouped by language, in the order each language first appears. */
export function groupVoicesByLanguage(
  voices: readonly LiveVoiceInfo[],
): { language: string; voices: LiveVoiceInfo[] }[] {
  const groups = new Map<string, LiveVoiceInfo[]>();
  for (const voice of voices) {
    const list = groups.get(voice.language);
    if (list) list.push(voice);
    else groups.set(voice.language, [voice]);
  }
  return [...groups].map(([language, list]) => ({ language, voices: list }));
}

/** The voices GPT-Live documents, by API name, with what each sounds like. */
export const LIVE_VOICE_OPTIONS: readonly { id: string; label: string }[] = LIVE_VOICE_TABLE.map((voice) => ({
  id: voice.id,
  label: voiceLabel(voice),
}));

/** The voices by API name. */
export const LIVE_VOICES: readonly string[] = LIVE_VOICE_OPTIONS.map((voice) => voice.id);

/** Role titles offered for "Interviewing for"; anything else can be typed. */
export const INTERVIEW_ROLES: readonly string[] = [
  'Software engineer',
  'Senior software engineer',
  'Staff software engineer',
  'Principal engineer',
  'Engineering manager',
  'Frontend engineer',
  'Backend engineer',
  'Full-stack engineer',
  'Data engineer',
  'Machine learning engineer',
  'DevOps engineer',
  'Site reliability engineer',
  'Solutions architect',
  'Product manager',
];

export function answerEngineLabel(engine: AnswerEngineKind): string {
  return engine === 'gpt_live' ? 'JB-Live (full duplex)' : 'Classic pipeline';
}

export function answerEngineHint(engine: AnswerEngineKind): string {
  return engine === 'gpt_live'
    ? 'JB-Live hears the question source directly and starts answering while the words are still arriving. Its reply is shown as text, never played. Personal claims come only from your vault, through delegation. The transcript, understanding and recording keep running as before.'
    : 'Transcription, understanding, retrieval, then a streamed answer. Everything this application did before JB-Live.';
}

/**
 * Join transcript fragments exactly as received: the API's deltas carry their
 * own spacing, and trimming or inserting spaces would mangle words.
 */
export function appendLiveTranscript(
  lines: readonly LiveTranscript[],
  next: LiveTranscript,
  limit = 40,
): LiveTranscript[] {
  const last = lines[lines.length - 1];
  const merged =
    last && last.speaker === next.speaker && last.mode === next.mode
      ? [...lines.slice(0, -1), { ...last, text: last.text + next.text }]
      : [...lines, next];
  return merged.slice(-limit);
}

// --- IPC responses -----------------------------------------------------------

export interface BuildInfo {
  name: string;
  version: string;
  profile: string;
  target_os: string;
}

export interface AppInfo {
  build: BuildInfo;
  dataDir: string;
  configFile: string;
  logsDir: string;
  uptimeSeconds: number;
}

export interface CredentialStatus {
  provider: Provider;
  configured: boolean;
  /** Where the key that would actually be used comes from. */
  source: SecretSource | null;
  /** The variable to set when it is missing. Never a value. */
  envVar: string;
  baseUrl: string;
  /**
   * Whether this account has a key of its own stored for this provider.
   *
   * Separate from `source`, because they answer different questions. An
   * account can hold its own key from when it had Lifetime and not be using
   * it — the screen has to be able to say so rather than pretend it is absent.
   */
  hasOwnKey: boolean;
  /** Whether this account may use a key of its own at all. */
  ownKeyAllowed: boolean;
  /**
   * Whether the product is currently lending this account a key here.
   *
   * How a pay-as-you-go account has a key at all: a shipped installer carries
   * none, so the billing service leases one for the length of a period. Held in
   * memory only and never written anywhere.
   */
  hasLeasedKey: boolean;
  /**
   * Whether this account has asked for its own keys to be used.
   *
   * Separate from `ownKeyAllowed`, and both must be true before an own key is
   * used. *May* is an entitlement the backend re-derives from billing; this is
   * what the person chose, and it survives a lapse so somebody who renews finds
   * things as they left them.
   */
  prefersOwnKeys: boolean;
}

export interface RoleAssignment {
  role: ModelRole;
  provider: Provider;
  model: string;
  fallbackProvider: Provider | null;
  fallbackModel: string | null;
  timeoutMs: number;
  overridden: boolean;
}

/**
 * A model's circuit breaker. `open` means requests are being skipped because
 * the model has failed repeatedly; `halfOpen` means the next request is a probe.
 */
export type CircuitState = 'closed' | 'open' | 'half_open';

export interface CircuitStatus {
  provider: Provider;
  model: string;
  state: CircuitState;
  consecutiveFailures: number;
  /** Milliseconds until the breaker lets a request through, if it is open. */
  reopensInMs: number | null;
}

export interface HealthReport {
  configValid: boolean;
  configError: string | null;
  vaultConfigured: boolean;
  vaultReadable: boolean;
  providers: CredentialStatus[];
  unusableRoles: ModelRole[];
  /** Models being skipped right now. An empty list is the good case. */
  circuits: CircuitStatus[];
}

/** How the answer engine is doing. */
export interface AnswerTelemetry {
  generating: boolean;
  version: number;
  answers: number;
  failures: number;
  cancelled: number;
  lastFirstTokenMs: number;
  lastTotalMs: number;
  lastError: string | null;
  lastAnswer: string | null;
}

/**
 * Whether searching ahead of the question is earning its keep. A low
 * used-to-started ratio means the searches are being thrown away.
 */
export interface SpeculationStats {
  started: number;
  used: number;
  wasted: number;
}

/** An interview log with something worth recovering in it. */
export interface RecoverableSession {
  path: string;
  name: string;
  events: number;
  transcriptLines: number;
  questions: number;
  answers: number;
  durationMs: number;
  /** True when the last line was cut off mid-write — the crash itself. */
  truncatedTail: boolean;
}

/** How an answer is meant to be built. Mirrors the Rust `AnswerMode`. */
/** What an ingest produced, and what retrieval can see afterwards. */
export interface Ingested {
  processingStatus?: string;
  path: string;
  title: string;
  summary: string;
  topics: string[];
  bytes: number;
  vaultFiles: number;
  vaultChunks: number;
  embeddedChunks: number;
}

/** What a finished session holds, so the dialog can say what it would keep. */
/** An interview kept under the signed-in account: transcript, and audio if any. */
export interface ArchivedInterview {
  /** Unique, sortable, and the directory name. */
  id: string;
  folder: string;
  transcriptLines: number;
  /** Zero unless recording was switched on, which it is not by default. */
  audioFiles: number;
  bytes: number;
}

export interface SessionSummary {
  path: string;
  transcriptLines: number;
  questions: number;
  answers: number;
  screenshots: number;
  durationMs: number;
  /** False when nobody spoke — pressing start and stop is not an interview. */
  worthSaving: boolean;
}

/** A measured gap in the interview loop. */
export type BenchmarkStage =
  | 'audio_to_partial'
  | 'transcript_to_question'
  | 'question_to_retrieval'
  | 'retrieval_to_evidence'
  | 'question_to_answer_token'
  | 'hotkey_to_screenshot'
  | 'screenshot_to_vision_token'
  | 'question_to_code_token'
  | 'question_to_cached_screen'
  | 'question_to_orchestration_decision'
  | 'decision_to_specialist_reports'
  | 'cancellation_to_silence'
  | 'question_to_orchestrated_token'
  | 'question_to_visible_answer'
  // The training loop. Nobody is waiting on an answer in these, but somebody is
  // waiting on a panel, and spec §18 asks for all four under system metrics.
  | 'training_pairing'
  | 'training_harvest'
  | 'training_pair_analysis'
  | 'voice_profile_rebuild';

/**
 * What one stage measured. Read `samples` before the percentiles: a p95 over
 * six samples is the slowest of six.
 */
export interface BenchmarkSummary {
  stage: BenchmarkStage;
  samples: number;
  p50Ms: number;
  p90Ms: number;
  p95Ms: number;
  minMs: number;
  maxMs: number;
  targetP95Ms: number;
  withinTarget: boolean;
  /** False when there were too few samples for the percentiles to mean much. */
  trustworthy: boolean;
}

export interface BenchmarkReport {
  at: string;
  source: string;
  stages: BenchmarkSummary[];
}

const STAGE_LABELS: Record<BenchmarkStage, string> = {
  audio_to_partial: 'audio → partial transcript',
  transcript_to_question: 'transcript → question detection',
  question_to_retrieval: 'question → first retrieval result',
  retrieval_to_evidence: 'retrieval → evidence decision',
  question_to_answer_token: 'question → answer first token',
  hotkey_to_screenshot: 'hotkey → screenshot',
  screenshot_to_vision_token: 'screenshot → vision first token',
  question_to_code_token: 'question → first code token',
  question_to_cached_screen: 'question → cached screen reading',
  question_to_orchestration_decision: 'question → specialist decision',
  decision_to_specialist_reports: 'specialist decision → reports in',
  cancellation_to_silence: 'newer question → old run silent',
  question_to_orchestrated_token: 'question → orchestrated first token',
  question_to_visible_answer: 'question → text on screen',
  training_pairing: 'closed exchange → reviewable pair',
  training_harvest: 'finished transcript → exchanges read out',
  training_pair_analysis: 'captured pair → model has read it',
  voice_profile_rebuild: 'voice samples → profile derived',
};

export function stageLabel(stage: BenchmarkStage): string {
  return STAGE_LABELS[stage];
}

/** What of the screen went out with a request. */
export interface ScreenProvenance {
  /** True when the pixels were attached; false when only a description was. */
  imageAttached: boolean;
  display: string | null;
  width: number;
  height: number;
  bytes: number;
}

/** What a request took from this machine. */
export interface Provenance {
  vaultChunks: string[];
  /** The notes those chunks came from. The line most people want to read. */
  vaultPaths: string[];
  sessionTurns: number;
  sessionChunks: number;
  specialistReports: number;
  toolOutputs: ToolOutputProvenance[];
  screen: ScreenProvenance | null;
  /** Evidence found but dropped to fit the budget. */
  droppedEvidence: number;
  /**
   * Style examples the request carried.
   *
   * Counted apart from evidence and never added to it: these are
   * de-factualised sentences you once said, sent to shape the wording of an
   * answer rather than to support a claim in it. They are still your words
   * leaving the machine, which is why they are declared at all.
   */
  voiceExamples: number;
  /** Whether a description of how you speak went with the request. */
  voiceProfile: boolean;
}

export interface ToolOutputProvenance {
  tool: string;
  source: string;
  items: number;
  chars: number;
}

/** How an outbound request ended. */
export type OutboundOutcome =
  | { state: 'pending' }
  | {
      state: 'succeeded';
      latencyMs: number;
      promptTokens: number | null;
      completionTokens: number | null;
    }
  | { state: 'failed'; latencyMs: number; error: string };

/** One request that left this machine, and exactly what went with it. */
export interface OutboundRecord {
  id: number;
  atMs: number;
  role: ModelRole;
  provider: Provider;
  model: string;
  usedFallback: boolean;
  provenance: Provenance;
  messages: number;
  promptChars: number;
  outcome: OutboundOutcome;
  /** Present only when payload logging is switched on. Redacted either way. */
  payload: string | null;
}

/**
 * One of the product's provider keys, as an administrator sees it.
 *
 * Carries a four-character hint, never the key. There is no call anywhere in
 * this application that reads a stored provider key back out: installing one is
 * write-only, and the only thing that ever returns a secret is a lease, which
 * never reaches the renderer.
 */
export interface ProviderKeyRecord {
  provider: string;
  /** Monotonic per provider. Version 1 is the first key installed. */
  version: number;
  /** The last four characters, for matching against the provider dashboard. */
  hint: string;
  /**
   * `current` is the key being leased out now. `retiring` still works, for
   * clients that took a lease before the rotation. `retired` is past its grace
   * window and safe to delete at the provider.
   */
  state: 'current' | 'retiring' | 'retired';
  /** When a retiring key stops being honoured here. */
  retireAfter: string | null;
  installedBy: string;
  createdAt: string;
}

/** What one role of the pipeline cost. */
export interface RoleCost {
  role: ModelRole;
  requests: number;
  promptTokens: number;
  completionTokens: number;
  usd: number;
}

/**
 * What a session cost in provider fees, estimated from published prices.
 *
 * Nobody is charged from this. It exists so a per-minute price can be set
 * against measurement rather than against a guess, and it excludes local
 * runtimes and keys the user supplied — neither appears on a bill this product
 * pays.
 */
export interface SessionCost {
  transcriptionSeconds: number;
  /** One per captured audio source. Transcription is billed per stream. */
  transcriptionStreams: number;
  transcriptionUsd: number;
  tokenUsd: number;
  pricedRequests: number;
  /** Requests whose model has no published price here, so their cost is
   *  missing from the total. Reported rather than absorbed. */
  unpricedRequests: number;
  promptTokens: number;
  completionTokens: number;
  /** Most expensive role first. */
  byRole: RoleCost[];
  /** The date the price list was taken from the providers. */
  pricesAsOf: string;
}

/** Whether a request carried anything from this machine's own files. */
export function carriesLocalContext(record: OutboundRecord): boolean {
  const { provenance } = record;
  return (
    provenance.vaultChunks.length > 0 ||
    provenance.sessionTurns > 0 ||
    provenance.sessionChunks > 0 ||
    provenance.specialistReports > 0 ||
    provenance.toolOutputs.length > 0 ||
    provenance.screen !== null
  );
}

/** One source's merged track in a finished recording. */
export interface MergedTrack {
  source: AudioSource;
  file: string;
  durationMs: number;
  segments: number;
  /** Segments found on disk that the manifest never recorded — a crash's tail. */
  recoveredSegments: number;
}

/** What a merge produced, and whether it checked out. */
export interface RecordingCompletion {
  tracks: MergedTrack[];
  validated: boolean;
}

export interface RecordingStatus {
  recording: boolean;
  directory: string | null;
  elapsedMs: number;
  bytesWritten: number;
  framesCaptured: number;
  /** Non-zero means the recording is incomplete, and says so. */
  writeFailures: number;
}

/** Shape of every error the backend returns over IPC. */
export interface BackendError {
  kind: 'config' | 'validation' | 'missing_credential' | 'io' | 'internal'
    | 'no_plan'
    | 'billing'
    | 'billing_unreachable'
    | 'not_signed_in'
    | 'cancelled'
    | 'entitlement';
  message: string;
  /** The JobBlynt server's machine-readable reason, on `entitlement` errors. */
  code?: string;
}

// --- JobBlynt entitlements -----------------------------------------------------

/** One permission as the JobBlynt server decided it. */
export interface EntitlementPermission {
  allowed: boolean;
  source: 'PLAN' | 'PROMOTION' | 'OVERRIDE' | 'ADMIN';
  reason: string | null;
  unlimited: boolean;
  usage: { unit: 'seconds' | 'tokens' | 'calls' | 'sessions'; allocated: number; consumed: number; reserved: number; remaining: number }[];
  promotion: { id: string; name: string; expiresAt: string | null } | null;
  expiresAt: string | null;
}

/** The server's answer to "what may this account do". Never a secret. */
export interface EntitlementSnapshot {
  realPlan: 'free' | 'essentials' | 'premium' | 'community';
  effectivePlan: 'free' | 'essentials' | 'premium' | 'admin' | 'community';
  planPaid: boolean;
  source: 'FREE' | 'PURCHASE' | 'PROMOTION' | 'ADMIN';
  promotions: { id: string; name: string; expiresAt: string | null }[];
  permissions: Record<string, EntitlementPermission>;
  locks: { permission: string; reason: string; recovery: ('upgrade' | 'purchase' | 'byok')[]; note?: string }[];
  provider: { hosted: boolean; byok: boolean; preferOwn: boolean; mode: 'hosted' | 'byok' | 'none' };
  byok: Record<'openai' | 'openrouter', { status: string; fingerprint: string; validatedAt: string | null; preferred: boolean } | null>;
  warnSeconds: number[];
}

/** A metered session the server is running for this account. */
export interface EntitlementSession {
  feature: 'live' | 'training';
  permission: string;
  providerMode: 'hosted' | 'byok' | 'local';
  unlimited: boolean;
  remainingSeconds: number | null;
  activeSeconds: number;
  warn: number | null;
}

/** JobBlynt Interview Training on JobBlynt's time ledger (`entitlements/ledger.rs`). */
export interface JobblyntTrainingView {
  sessionId: string;
  jobKey: string;
  title: string;
  complianceMode: 'PRACTICE' | 'TRAINING' | string;
  status: string;
  remainingSeconds: number;
  activeSeconds: number;
  message: string | null;
}

export interface JobblyntTrainingCredit {
  id: string;
  source: 'PREMIUM_INCLUDED' | 'PURCHASE' | 'ADMIN_GRANT' | string;
  trainingType: 'HR' | 'FULL' | string;
  jobKey: string | null;
  originalSeconds: number;
  consumedSeconds: number;
  remainingSeconds: number;
  expiresAt: string;
  status: string;
  usable: boolean;
}

export interface JobblyntTrainingJob {
  jobKey: string;
  title: string | null;
  company: string | null;
  packageId: string;
  packageVersion: number;
  preparedAt: string;
  credits: JobblyntTrainingCredit[];
  remainingSeconds: number;
}

export interface JobblyntTrainingJobs {
  jobs: JobblyntTrainingJob[];
  live: { sessionId: string; jobKey: string; provider: string; status: string } | null;
  allowedModes: string[];
}

export interface EntitlementStopped {
  feature: 'live' | 'training';
  permission: string;
  code: string;
  message: string;
  continueWithOwnKey: boolean;
}

export interface EntitlementsStatus {
  snapshot: EntitlementSnapshot | null;
  sessions: EntitlementSession[];
}

// --- display helpers ---------------------------------------------------------

export const MODEL_ROLES: readonly ModelRole[] = [
  'realtime_stt',
  'conversation_intelligence',
  'understanding_orchestrator',
  'retrieval_planner',
  'evidence_judge',
  'interview_answer',
  'deep_reasoning',
  'vision',
  'coding',
  'diagram',
  'training_question',
  'fallback',
];

export const QUALITY_PROFILES: readonly QualityProfile[] = ['fast', 'balanced', 'best'];

export const OVERLAY_KINDS: readonly OverlayKind[] = ['ticker', 'answer'];

const OVERLAY_LABELS: Record<OverlayKind, string> = {
  ticker: 'Ticker',
  answer: 'Answer',
};

export function overlayLabel(kind: OverlayKind): string {
  return OVERLAY_LABELS[kind];
}

const ROLE_LABELS: Record<ModelRole, string> = {
  realtime_stt: 'Realtime transcription',
  conversation_intelligence: 'Conversation intelligence',
  understanding_orchestrator: 'Understanding orchestrator',
  retrieval_planner: 'Retrieval planner',
  evidence_judge: 'Evidence judge',
  interview_answer: 'Interview answer',
  deep_reasoning: 'Deep reasoning',
  vision: 'Vision',
  coding: 'Coding',
  diagram: 'Diagram',
  training_question: 'Training questions',
  fallback: 'Fallback',
};

export function roleLabel(role: ModelRole): string {
  return ROLE_LABELS[role];
}

const PROVIDER_LABELS: Record<Provider, string> = {
  openai: 'OpenAI',
  openrouter: 'OpenRouter',
  lizard: 'Lizard',
  ollama: 'Ollama',
  llama_cpp: 'llama.cpp',
};

export function providerLabel(provider: Provider): string {
  return PROVIDER_LABELS[provider];
}

// --- training mode -----------------------------------------------------------

/** Where a captured pair stands. */
export type PairStatus = 'pending' | 'saved' | 'rejected';

/** How a pair came to be approved. */
export type ReviewStatus = 'automatic' | 'approved' | 'edited';

/** Why the pairing engine stopped collecting an answer. */
export type CloseReason = 'settled' | 'new_question' | 'length_limit' | 'session_ended';

/**
 * What a capture is, which decides what it is allowed to become.
 *
 * Fixed when the pair is captured rather than when it is reviewed, and it
 * overrules everything downstream: a passage read aloud can never become
 * something the candidate knows, however good the answer looks, because the
 * words were never theirs. See `enhancements/training/phases.md`, D2.
 */
export type CaptureKind =
  | 'interview'
  | 'warm_up'
  | 'reading_calibration'
  | 'paraphrase_calibration'
  | 'drill';

/**
 * Who spoke an answer.
 *
 * `unknown` is an honest reading rather than a failure: on a single-channel
 * recording both voices arrive on one line, and there are pairs where nothing
 * in the transcript says which of them this was. It is shown to the candidate
 * in those words, because the pair is theirs to correct.
 */
export type Speaker = 'candidate' | 'interviewer' | 'unknown';

export interface TrainingTranscriptLine {
  source: AudioSource;
  text: string;
  atMs: number;
}

/**
 * One edit somebody made to a captured pair.
 *
 * Append-only, and each field is nullable because an edit usually touches one
 * of them. What was originally captured has to stay reconstructable: the
 * difference between what was said and what was preferred is the thing worth
 * learning from, and an overwrite loses it.
 */
export interface PairEditRecord {
  atMs: number;
  question: string | null;
  answer: string | null;
  category: string | null;
  tags: string[] | null;
  /**
   * Who a reviewer said actually spoke this.
   *
   * A correction like any other, and kept for the same reason the wording is:
   * "the system thought this was you and it was the interviewer" is the
   * correction most worth learning from.
   */
  speaker: Speaker | null;
}

/**
 * What the confidence on a pair is made of — spec §7 step 6.
 *
 * A single figure says "look at this one" without saying why, and a reviewer
 * who cannot see why cannot tell a mispaired question from a short answer. So
 * the four terms behind the total travel with it, as numbers rather than as a
 * sentence: the sentence is written here, from these, and the numbers stay
 * comparable between pairs.
 *
 * Each is `0..1`. See `enhancements/training/phases.md`, the phase 4 block.
 */
export interface ConfidenceBreakdown {
  total: number;
  /** How sure the reading was that it had the right question, whole. */
  reading: number;
  /** Whether the answer reached its end rather than being cut off. */
  completeness: number;
  /** Whether it cleared the minimum worth learning from. */
  length: number;
  uninterrupted: number;
}

/** The four terms of a `ConfidenceBreakdown`, in the order they are read. */
export type ConfidenceTerm = 'reading' | 'completeness' | 'length' | 'uninterrupted';

/**
 * What a model made of one captured pair.
 *
 * Read after the pair closed rather than on the way to it, and it never
 * rewrites the sample — it only reports what it sees. `null` on a pair means it
 * has not been read yet or that reading it failed, which come to the same thing
 * for the person reviewing: they look at it either way.
 */
export interface PairAnalysis {
  addressesQuestion: boolean;
  complete: boolean;
  containsCandidateFacts: boolean;
  evidenceSuitable: boolean;
  voiceSuitable: boolean;
  speaker: Speaker;
  speakerConfidence: number;
  /** What is unclear about the pair, where something is. */
  ambiguity: string | null;
  /** One sentence a person can read, rather than a score to take on trust. */
  rationale: string;
  category: string;
  confidence: number;
}

/** One captured question and the answer that was given to it. */
export interface ReviewedPair {
  id: string;
  question: string;
  answer: string;
  /** The vault folder it is filed under, in the vault's own vocabulary. */
  category: string;
  /**
   * The same subject in the nine the application counts in.
   *
   * Carried rather than derived from `category`: a reviewer correcting the
   * subject picks from these nine, and putting that choice back through a
   * folder-name table would let a correction land somewhere nobody chose.
   */
  voiceCategory: VoiceCategory;
  tags: string[];
  askedBy: string | null;
  startedAtMs: number;
  endedAtMs: number;
  confidence: number;
  /**
   * What that confidence is made of, so a decision can be read rather than
   * taken on trust.
   *
   * `null` for a pair whose figure came from somewhere other than the live
   * pairing machine — a harvested exchange carries a model's confidence in its
   * own reading, a calibration passage a fixed one — because four numbers
   * invented for those would have measured nothing.
   */
  confidenceBreakdown: ConfidenceBreakdown | null;
  closeReason: CloseReason;
  status: PairStatus;
  reviewStatus: ReviewStatus;
  /** Where it landed, once saved. */
  vaultPath: string | null;
  /** Whether the vault index has actually taken it. */
  indexed: boolean;
  transcript: TrainingTranscriptLine[];
  edited: boolean;
  /**
   * Whether the person being interviewed gave this answer.
   *
   * Always true for a live pair, where the answer was collected from the
   * microphone. For a harvested one it is a model's reading of a single-channel
   * transcript, and it gates two things: whether this becomes your own
   * knowledge in the vault, and whether it may teach your voice.
   */
  answeredByCandidate: boolean;

  /** What this capture was, which is what decides what it may become. */
  captureKind: CaptureKind;
  speaker: Speaker;
  /** How sure the backend is about `speaker`, `0..1`. */
  speakerConfidence: number;
  /** Whether this may be filed as the candidate's own knowledge. */
  evidenceEligible: boolean;
  /** Whether this may teach how the candidate speaks. */
  voiceEligible: boolean;
  /**
   * What it counts for against a full sample of the candidate's own speech.
   *
   * Reading somebody else's sentences teaches pace and delivery and little
   * else, so it weighs less than a sentence they composed themselves.
   */
  voiceWeight: number;
  /**
   * What a reviewer said about teaching the voice from this pair.
   *
   * `null` until somebody says either way, which is the ordinary case: an
   * answer the candidate gave is approved on arrival and does not need a second
   * yes. It narrows `voiceEligible` and can never widen it — saying yes to the
   * interviewer's words does not make them the candidate's.
   */
  voiceApproved: boolean | null;
  durationMs: number;
  wordCount: number;
  /** Whether the answer was cut off rather than finished. */
  interrupted: boolean;
  /**
   * The answer with the transcription's artefacts tidied.
   *
   * Punctuation and filler, never wording. A captured answer is a verbatim
   * record and nothing in the training path may improve or finish it.
   */
  normalizedAnswer: string;
  /** What was captured, before anybody edited it. */
  originalQuestion: string;
  originalAnswer: string;
  editHistory: PairEditRecord[];
  /** What a model made of it, or `null` while it has not been read. */
  analysis: PairAnalysis | null;
}

/**
 * The seven ways to train.
 *
 * `live` pairs as you speak, using the microphone to tell your answer from the
 * interviewer's question. `transcript` just records the stream and has a model
 * read the whole thing once it stops — for an interview playing through the
 * machine, where both voices arrive on one channel and nothing can be paired
 * until it is over. Both of those need somebody else to do the asking.
 *
 * The other five ask the questions themselves: `guided` one at a time by
 * category, `simulation` a whole interview with follow-ups and interruptions,
 * `drill` the same question worked over several ways, and the two calibrations,
 * which exist to learn how somebody speaks and are never allowed to become
 * anything they know.
 *
 * All five reuse the capture, pairing, review and voice machinery of the first
 * two. What differs is who produces the question and what the capture may
 * become — which is `CaptureKind`, not this.
 */
export type TrainingMode =
  | 'live'
  | 'transcript'
  | 'guided'
  | 'simulation'
  | 'reading_calibration'
  | 'paraphrase_calibration'
  | 'drill';

export interface TrainingStatus {
  active: boolean;
  paused: boolean;
  mode: TrainingMode;
  /** A model is reading the finished transcript. Transcript mode only. */
  harvesting: boolean;
  session: string | null;
  elapsedMs: number;
  captured: number;
  saved: number;
  pending: number;
  rejected: number;
  /** The question being answered right now, if any. */
  awaiting: string | null;
  answerWords: number;
  /**
   * Transcribed lines this session has produced.
   *
   * The number that answers "is anything actually being heard". Transcript mode
   * shows nothing else until it stops, so without this a session hearing
   * silence looks exactly like one that is working.
   */
  transcriptLines: number;
  lastError: string | null;
}

/**
 * One mode, and whether this build can actually run it.
 *
 * The renderer offers what the backend says is available rather than a list of
 * its own, so a mode whose driver is not built yet cannot be started by naming
 * it. `requires` is what to tell somebody who reaches for one of those — a
 * control that is simply dead explains nothing.
 */
export interface TrainingModeInfo {
  mode: TrainingMode;
  available: boolean;
  /** What is missing, when it is not available. `null` when it is. */
  requires: string | null;
}

/** A training session, as a list of them sees it. */
export interface TrainingSessionRef {
  id: string;
  name: string;
  mode: TrainingMode;
  startedAtMs: number;
  /** `null` while it is still running. */
  endedAtMs: number | null;
  captured: number;
  saved: number;
  hasReport: boolean;
}

/** What became of one question that was put to the candidate. */
export type QuestionOutcome = 'asked' | 'answered' | 'rejected' | 'skipped' | 'unanswered';

/**
 * One question a session actually put to the candidate, and what came back.
 *
 * Written when the question is asked and completed when its answer closes,
 * which is why a report can count a question nobody answered. Nothing else in
 * the application knows that: readiness counts answers, so a subject asked
 * about six times and answered none still looks untouched there.
 */
export interface AskedQuestion {
  /** Its place in the session — the pairing engine's own revision. */
  revision: number;
  question: string;
  /** The normalised question, hashed, by the backend's one normaliser. */
  questionFingerprint: string;
  category: VoiceCategory;
  /** 1–5, or `0` for a question nobody graded — every live and harvested one. */
  difficulty: number;
  captureKind: CaptureKind;
  atMs: number;
  outcome: QuestionOutcome;
  /** The pair the answer became, once one did. */
  pairId: string | null;
  words: number;
  durationMs: number;
  confidence: number;
  /** Whether the answer cleared the gates it was eligible for. */
  usable: boolean;
  /**
   * Whether it was left for a person rather than filed on its own.
   *
   * A different question from `usable`, and deliberately allowed to be true at
   * the same time: one asks what the answer taught, the other whether the
   * machine was sure enough to act alone.
   */
  needsReview: boolean;
  evidenceSaved: boolean;
}

/**
 * What a session is being asked to do, chosen before it starts.
 *
 * Every field is a trainer's choice rather than part of a mode's definition: a
 * guided session with no category named trains the weakest one. Omitting the
 * object entirely starts exactly the session this application started before
 * any of these existed.
 */
export interface TrainingOptions {
  /** Overrules what the mode would have captured. Calibration cannot be widened. */
  captureKind?: CaptureKind;
  category?: string;
  /** 1–5, from a direct factual question to an ambiguous real-interview one. */
  difficulty?: number;
  /** The job being trained for, which is what the questions are written against. */
  role?: string;
  allowFollowUps?: boolean;
  allowInterruptions?: boolean;
  captureEvidence?: boolean;
}

// --- preflight ---------------------------------------------------------------
//
// What is checked before a session starts, and why one cannot. The backend
// reports a reason code and a value; every sentence somebody reads about it is
// written here, once. Spec §7 step 1 and §15.

/** One thing that has to be true before training is worth starting. */
export type PreflightCheckId =
  | 'microphone'
  | 'input_level'
  | 'transcription'
  | 'language'
  | 'voice_learning'
  | 'storage';

/**
 * How a check came out.
 *
 * `unknown` is not a failure: it is a check that could not be made, which is a
 * different thing to tell somebody than "this is broken".
 */
export type PreflightState = 'ready' | 'warning' | 'blocked' | 'unknown';

/**
 * What is wrong, as a code rather than a sentence.
 *
 * Deliberately: the backend knows what it found, and the renderer knows how to
 * say it to somebody who is about to be interviewed. Every one of these has a
 * sentence in `PREFLIGHT_PROBLEM_MESSAGES`, written for the check that reports
 * it — the row already says which check that is.
 */
export type PreflightProblem =
  | 'no_device'
  | 'silent'
  | 'not_running'
  | 'not_configured'
  | 'unwritable'
  | 'disabled'
  | 'no_credential';

export interface PreflightCheck {
  id: PreflightCheckId;
  state: PreflightState;
  /** A value, not a sentence: a device name, `English`, `-42 dBFS`. */
  detail: string | null;
  problem: PreflightProblem | null;
  /** Whether failing this one stops a session rather than warning about it. */
  blocking: boolean;
}

export interface TrainingPreflight {
  ready: boolean;
  checks: PreflightCheck[];
}

// --- calibration -------------------------------------------------------------

/**
 * The two ways to learn how somebody speaks before they have said anything of
 * their own: read our sentences, or read them silently and say them again in
 * their own words. Neither is ever kept as something the candidate knows.
 */
export type CalibrationKind = 'reading' | 'paraphrase';

/** One passage, as it is put on screen. */
export interface CalibrationScript {
  id: string;
  kind: CalibrationKind;
  title: string;
  text: string;
  /** What to do with this particular passage. `null` falls back to the general one. */
  instruction: string | null;
  words: number;
  /** Roughly how long it should take at an ordinary speaking pace. */
  targetSeconds: number;
}

/**
 * What was measured from one passage.
 *
 * Descriptive, and never a judgement of the person — spec §4.1 is explicit
 * about that, and `describeCalibrationResult` is where it is kept true.
 *
 * `coverage` is how much of the passage came through, `0..1`. `compression` is
 * how long the spoken version ran against the written one, so `0.6` means it
 * was said in about sixty per cent of the words and `1.2` means it grew.
 */
export interface CalibrationResult {
  scriptId: string;
  spoken: string;
  durationMs: number;
  wordsPerMinute: number;
  pauseCount: number;
  meanPauseMs: number;
  coverage: number;
  omissions: number;
  additions: number;
  compression: number;
  /** How the written passage turned into speech, in the backend's own words. */
  patterns: string[];
}

/**
 * Where a calibration session is.
 *
 * `index` counts from zero; `total` is how many passages this run has. The
 * whole step is re-read on mount rather than remembered, because tab panels in
 * this application unmount and a session outlives them.
 */
export interface CalibrationStep {
  index: number;
  total: number;
  script: CalibrationScript;
  /** What the passage before this one measured. `null` on the first. */
  previous: CalibrationResult | null;
}

/**
 * What a whole calibration came to.
 *
 * The last passage's measurement exists nowhere else: a step carries the one
 * before it, so the reading that ends the run would otherwise be measured and
 * never shown. It is the most recently *finished* session rather than the
 * running one, so somebody who switches tabs and comes back still sees what
 * they earned, and can look at it again a week later.
 */
export interface CalibrationSummary {
  sessionId: string;
  kind: CalibrationKind;
  results: CalibrationResult[];
  /** What went into the profile, or `null` if too little came through. */
  pace: SpeechPace | null;
  profileConfidence: number;
  voiceSamplesAdded: number;
}

/**
 * What saving a reviewed pair is allowed to do with it.
 *
 * `auto` is what the pair's own kind permits. The other three are a person
 * overruling that in one direction: a passage read aloud can teach the voice
 * and nothing else, so without `voice_only` a calibration session would keep
 * nothing at all.
 */
export type SaveDestination = 'auto' | 'evidence_only' | 'voice_only' | 'both';

// --- candidate voice ---------------------------------------------------------
//
// How the candidate speaks, learned from what they have actually said. Style
// only: nothing in this section decides what an answer may claim about them,
// which is decided by the evidence the answer was built from and by nothing
// else. The two are kept apart in the backend structurally, and the panel says
// so where somebody might reasonably assume otherwise.

/** What kind of question an answer is answering. */
export type VoiceCategory =
  | 'technical_explanation'
  | 'system_design'
  | 'tradeoff'
  | 'experience'
  | 'behavioral'
  | 'leadership'
  | 'coding'
  | 'career'
  | 'general';

/**
 * Where a sample came from, which is what decides how far it is trusted.
 *
 * `explicitly_approved_generated_answer` is the weak one, and deliberately so:
 * it is text this application wrote that somebody said sounded like them. A
 * profile built mostly from those would drift towards sounding like a model, so
 * it counts for a fraction of what recorded speech counts for.
 *
 * The two calibration sources sit between those and recorded training speech,
 * in that order: `paraphrase_calibration` is the candidate's own sentences
 * about a passage they were shown, while `reading_calibration` is the passage
 * itself in their voice. The second teaches pace and delivery and stops there,
 * because the words were written for them.
 */
export type VoiceSampleSource =
  | 'spoken_training'
  | 'harvested_interview'
  | 'user_edited_answer'
  | 'imported_sample'
  | 'paraphrase_calibration'
  | 'reading_calibration'
  | 'explicitly_approved_generated_answer';

/** Which voice an interview is answered in. */
export type AnswerVoice = 'neutral' | 'my_voice' | 'executive_concise' | 'technical_detailed';

/**
 * How long an answer should be, when you want to overrule what was measured.
 *
 * `as_measured` is the default and the honest one: how long you actually speak
 * for. The other two exist because a measurement is not a promise — a panel
 * that wants more detail should not require retraining anything.
 */
export type AnswerLength = 'as_measured' | 'concise' | 'detailed';

/** Shortest first, so the control reads left to right. */
export const ANSWER_LENGTHS: readonly AnswerLength[] = ['concise', 'as_measured', 'detailed'];

const ANSWER_LENGTH_LABELS: Record<AnswerLength, string> = {
  as_measured: 'As you speak',
  concise: 'Concise',
  detailed: 'Detailed',
};

export function answerLengthLabel(length: AnswerLength): string {
  return ANSWER_LENGTH_LABELS[length];
}

export interface VoiceCategoryCount {
  category: VoiceCategory;
  label: string;
  count: number;
}

/**
 * How fast somebody speaks, and how they space it out.
 *
 * Derived from the timestamps on the transcript rather than from the audio, so
 * it costs nothing and keeps no recording. It is style in the plainest sense —
 * it says nothing about what an answer may claim.
 */
export interface SpeechPace {
  wordsPerMinute: number;
  pauseFrequencyPerMinute: number;
  meanPauseMs: number;
  /** How long a whole answer usually runs. */
  typicalAnswerMs: number;
  /** How long after a question ends before the answer starts. */
  turnTakingDelayMs: number;
  /** How many answers this was measured from. */
  samples: number;
}

/** One stored sample, as the review list sees it. */
export interface VoiceExample {
  id: string;
  category: VoiceCategory;
  question: string;
  answer: string;
  source: VoiceSampleSource;
  approved: boolean;
  confidence: number;
  createdAtMs: number;
}

/** What the panel shows about the profile. */
export interface VoiceProfileSummary {
  enabled: boolean;
  /** Whether the feature is switched on in configuration at all. */
  available: boolean;
  language: string;
  tone: string;
  toneDescription: string;
  confidence: number;
  /**
   * The same number on the ladder of spec §12.
   *
   * Sent rather than worked out here. The thresholds are configuration the
   * renderer cannot see, so a copy of the mapping in TypeScript would be a copy
   * that quietly disagrees with the subject readiness beside it the first time
   * somebody retunes them.
   */
  confidenceLevel: ReadinessLevel;
  directness: number;
  formality: number;
  technicalDensity: number;
  sampleCount: number;
  approvedSampleCount: number;
  /** Samples added since the profile was last derived. */
  pendingSamples: number;
  preferredSentences: number;
  preferredSentenceWords: number;
  categories: VoiceCategoryCount[];
  explanationPatterns: string[];
  preferredPhrases: string[];
  /** Whether the profile has enough behind it to be somebody's default. */
  ready: boolean;
  answerVoice: AnswerVoice;
  answerLength: AnswerLength;
  /** How you speak, once a calibration or enough answers have measured it. */
  pace: SpeechPace | null;
  lastUpdatedAtMs: number;
}

const ANSWER_VOICE_LABELS: Record<AnswerVoice, string> = {
  neutral: 'Neutral',
  my_voice: 'My Voice',
  executive_concise: 'Executive concise',
  technical_detailed: 'Technical detailed',
};

export function answerVoiceLabel(voice: AnswerVoice): string {
  return ANSWER_VOICE_LABELS[voice];
}

const ANSWER_VOICE_HINTS: Record<AnswerVoice, string> = {
  neutral: 'The ordinary spoken style. Nothing about how you speak is sent.',
  my_voice: 'Match how you actually speak, learned from answers you have given.',
  executive_concise: 'Conclusion first, one reason, then stop. Ignores your profile.',
  technical_detailed: 'More of the mechanism and the failure mode. Ignores your profile.',
};

export function answerVoiceHint(voice: AnswerVoice): string {
  return ANSWER_VOICE_HINTS[voice];
}

const VOICE_SOURCE_LABELS: Record<VoiceSampleSource, string> = {
  spoken_training: 'you said this',
  harvested_interview: 'read from an interview',
  user_edited_answer: 'you rewrote this',
  imported_sample: 'you imported this',
  paraphrase_calibration: 'you explained this in your own words',
  reading_calibration: 'you read this aloud',
  explicitly_approved_generated_answer: 'generated, approved by you',
};

export function voiceSourceLabel(source: VoiceSampleSource): string {
  return VOICE_SOURCE_LABELS[source];
}

/**
 * The sentence behind the label, for somebody who wants to know what it means.
 *
 * Kept beside the labels rather than in the panel because it is the same
 * decision written at more length, and the two drifting apart is how a sample
 * ends up described as somebody's own words when it is a passage we handed them.
 */
const VOICE_SOURCE_NOTES: Record<VoiceSampleSource, string> = {
  spoken_training: 'Your own words, spoken during training.',
  harvested_interview: 'Your own words, taken out of an interview you recorded.',
  user_edited_answer: 'Your own words, from an answer you rewrote yourself.',
  imported_sample: 'Your own words, from something you added yourself.',
  paraphrase_calibration:
    'Your own words, explaining a passage you were shown. It teaches how you speak; it is not something you know.',
  reading_calibration:
    'A passage this application supplied, read out in your voice. It teaches your pace and delivery and nothing else — the words were not yours, so nothing here is evidence of anything.',
  explicitly_approved_generated_answer:
    'Text this application wrote that you said sounds like you. It counts for less than your own speech, and it is not evidence of anything.',
};

export function voiceSourceNote(source: VoiceSampleSource): string {
  return VOICE_SOURCE_NOTES[source];
}

/**
 * Whether the words in a sample are the candidate's own.
 *
 * Shown in the review list because the distinction is the whole basis of the
 * profile being *theirs*, and it is not visible from the text itself. Two
 * sources fail it, for the same reason and not for the same one: a generated
 * answer was written by this application, and a reading passage was shipped
 * with it. Both are somebody else's sentences in the candidate's voice.
 */
export function isCandidateAuthored(source: VoiceSampleSource): boolean {
  return source !== 'explicitly_approved_generated_answer' && source !== 'reading_calibration';
}

/**
 * How you speak, in sentences rather than figures.
 *
 * Empty until something has actually been measured: a pace built from no
 * samples is four zeroes, and four zeroes rendered as sentences would read as
 * findings about the person rather than as nothing having happened yet.
 */
export function describeSpeechPace(pace: SpeechPace): string[] {
  if (pace.samples <= 0) return [];

  return [
    `You speak at about ${Math.round(pace.wordsPerMinute)} words a minute.`,
    pace.pauseFrequencyPerMinute > 0
      ? `You pause about ${Math.round(pace.pauseFrequencyPerMinute)} times a minute, for about ${spokenSeconds(pace.meanPauseMs)} each.`
      : 'You speak straight through, with hardly a pause.',
    `Your answers usually run ${spokenDuration(pace.typicalAnswerMs)}.`,
    `You start speaking about ${spokenSeconds(pace.turnTakingDelayMs)} after a question ends.`,
    `Measured from ${pace.samples} ${pace.samples === 1 ? 'answer' : 'answers'}.`,
  ];
}

/** The voices offered in the start-of-interview dialog, safest first. */
export const ANSWER_VOICES: readonly AnswerVoice[] = [
  'neutral',
  'my_voice',
  'executive_concise',
  'technical_detailed',
];

export interface PairEdit {
  question?: string;
  answer?: string;
  category?: string;
  tags?: string[];
}

/**
 * What each mode is called, and what you will actually be doing in it.
 *
 * Candidate-facing, which is a constraint and not a note: these say what the
 * person will do, never what the machinery does with it afterwards. Somebody
 * choosing between seven of these is deciding how to spend the next twenty
 * minutes, and the words have to be enough to decide on.
 */
const TRAINING_MODE_LABELS: Record<TrainingMode, string> = {
  live: 'Pair as you speak',
  transcript: 'Record and read after',
  guided: 'One question at a time',
  simulation: 'Full mock interview',
  reading_calibration: 'Read a passage aloud',
  paraphrase_calibration: 'Explain it in your own words',
  drill: 'Practice one question',
};

export function trainingModeLabel(mode: TrainingMode): string {
  return TRAINING_MODE_LABELS[mode];
}

const TRAINING_MODE_HINTS: Record<TrainingMode, string> = {
  live:
    'Hears the question, waits for you to answer it out loud, and pairs the two as it ' +
    'happens. Needs your microphone — an answer only counts as yours if it came from it.',
  transcript:
    'Records whatever is playing through the machine and transcribes it. Nothing is ' +
    'captured while it runs; when you stop, a model reads the whole transcript and takes ' +
    'the questions and answers out of it.',
  guided:
    'Asks you one interview question, waits while you answer it out loud, then asks the ' +
    'next. You choose the subject and how hard the questions are, and you look at each ' +
    'answer afterwards before any of it is kept.',
  simulation:
    'A whole interview, start to finish, with nothing paused between questions. What you ' +
    'say is followed up on, pushed back on, and sometimes interrupted, the way a real ' +
    'panel does it. You review the answers at the end rather than as you go.',
  reading_calibration:
    'Shows you a short passage and asks you to read it out loud in your ordinary voice. ' +
    'This is how your pace, your pauses and the shape of your sentences are learned. The ' +
    'words are not yours, so nothing you read here is ever kept as something you know.',
  paraphrase_calibration:
    'Shows you a short passage to read to yourself, then asks you to explain it as if an ' +
    'interviewer had brought it up. The words you say are your own, so this teaches how ' +
    'you put an answer together — but it is not your experience, and it is never kept as ' +
    'something you know.',
  drill:
    'Takes one question and has you answer it more than once — shorter, then with more of ' +
    'the reasoning, then with somebody arguing back. For the answer you always fumble.',
};

export function trainingModeHint(mode: TrainingMode): string {
  return TRAINING_MODE_HINTS[mode];
}

/**
 * What a captured pair was, in words, for the pill on its row.
 *
 * The kind decides what the pair may become, so it is worth a candidate being
 * able to read it off the row rather than inferring it from which session they
 * were in.
 */
const CAPTURE_KIND_LABELS: Record<CaptureKind, string> = {
  interview: 'interview answer',
  warm_up: 'warm-up',
  reading_calibration: 'a passage you read aloud',
  paraphrase_calibration: 'a passage in your own words',
  drill: 'practice question',
};

export function captureKindLabel(kind: CaptureKind): string {
  return CAPTURE_KIND_LABELS[kind];
}

/**
 * Who this was, in the words the candidate is asked to correct it in.
 *
 * `unknown` is a sentence rather than a word because it is the one that needs
 * somebody to do something. Spec §15: say what happened and what to do, not
 * what the reading was called.
 */
/** Everybody a captured answer can be attributed to, in the order they are offered. */
export const SPEAKERS: readonly Speaker[] = ['candidate', 'interviewer', 'unknown'];

const SPEAKER_LABELS: Record<Speaker, string> = {
  candidate: 'you answered this',
  interviewer: 'the interviewer said this',
  unknown: 'not sure who said this',
};

export function speakerLabel(speaker: Speaker): string {
  return SPEAKER_LABELS[speaker];
}

const CLOSE_REASON_LABELS: Record<CloseReason, string> = {
  settled: 'they stopped speaking',
  new_question: 'the next question arrived',
  length_limit: 'the answer ran long',
  session_ended: 'training stopped',
};

export function closeReasonLabel(reason: CloseReason): string {
  return CLOSE_REASON_LABELS[reason];
}

/**
 * What each preflight check is called, in the readout.
 *
 * The names of spec §7 step 1, which are what somebody would call these things
 * themselves — not what the subsystem behind each one is called.
 */
const PREFLIGHT_CHECK_LABELS: Record<PreflightCheckId, string> = {
  microphone: 'Microphone',
  input_level: 'Input level',
  transcription: 'Speech input',
  language: 'Language',
  voice_learning: 'Candidate voice',
  storage: 'Storage',
};

export function preflightCheckLabel(id: PreflightCheckId): string {
  return PREFLIGHT_CHECK_LABELS[id];
}

/**
 * How a check came out, as the word in the right-hand column.
 *
 * Short, because it is a column. `unknown` says the check could not be made
 * rather than that something failed, which is a different thing to be told
 * when you are deciding whether to press Start.
 */
const PREFLIGHT_STATE_LABELS: Record<PreflightState, string> = {
  ready: 'Ready',
  warning: 'Worth a look',
  blocked: 'Not ready',
  unknown: 'Not checked',
};

export function preflightStateLabel(state: PreflightState): string {
  return PREFLIGHT_STATE_LABELS[state];
}

/**
 * What to do about it — one sentence, addressed to the person.
 *
 * This is the screen that tells somebody why they cannot start, so every line
 * here names the thing they can go and do. What the check actually measured is
 * not their problem and is not in their language: spec §15.
 */
const PREFLIGHT_PROBLEM_MESSAGES: Record<PreflightProblem, string> = {
  no_device:
    'We cannot find a microphone. Plug one in, or pick one under Audio devices, then check again.',
  silent:
    'We cannot hear anything from your microphone. Check it is not muted, and say a few words to test it.',
  not_running:
    'What you say is not being written down yet. Turn Transcribe on in the strip at the top of the window, then check again.',
  not_configured:
    'No language has been chosen yet. Pick the one you will be interviewed in, so that what you say is heard correctly.',
  unwritable:
    'We cannot write to the folder your training is kept in. Check that it still exists and that you are allowed to write to it.',
  disabled:
    'Learning how you speak is switched off, so this session would have nothing to teach. Turn Candidate voice on further down, then start again.',
  no_credential:
    'There is no account or key for speech input to use. Sign in, or add your own key under Providers, then check again.',
};

export function preflightProblemMessage(problem: PreflightProblem): string {
  return PREFLIGHT_PROBLEM_MESSAGES[problem];
}

/** The two calibrations, in the order they are offered. Reading comes first. */
export const CALIBRATION_KINDS: readonly CalibrationKind[] = ['reading', 'paraphrase'];

const CALIBRATION_KIND_LABELS: Record<CalibrationKind, string> = {
  reading: 'Read a passage aloud',
  paraphrase: 'Explain it in your own words',
};

export function calibrationKindLabel(kind: CalibrationKind): string {
  return CALIBRATION_KIND_LABELS[kind];
}

const CALIBRATION_KIND_HINTS: Record<CalibrationKind, string> = {
  reading:
    'Short passages, read out loud exactly as they are written. This is how your pace, your ' +
    'pauses and the way you carry a long sentence are learned.',
  paraphrase:
    'Short passages to read to yourself, then say back in your own words. This is how the way ' +
    'you build an answer is learned — what you lead with, and what you leave out.',
};

export function calibrationKindHint(kind: CalibrationKind): string {
  return CALIBRATION_KIND_HINTS[kind];
}

/**
 * What to do with the passage on screen, when the passage does not say.
 *
 * The reading wording is spec §4.1 verbatim, including the sentence about not
 * sounding like a presenter: a calibration read in a presenting voice measures
 * a voice the candidate will not be interviewed in.
 */
const CALIBRATION_INSTRUCTIONS: Record<CalibrationKind, string> = {
  reading:
    'Read this aloud in your normal professional speaking voice. Do not try to sound like a ' +
    'presenter. Speak as if you were explaining it to an interviewer.',
  paraphrase: 'Explain this in your own words, as if an interviewer had just brought it up.',
};

/**
 * Shown above a paraphrase passage, where it has to be unmissable.
 *
 * Somebody who reads it out loud has done a reading calibration by accident,
 * and the whole point of the exercise — their sentences rather than ours — is
 * gone with no way to tell from the recording.
 */
export const SILENT_READING_NOTE = 'Read this to yourself. Do not read it out loud.';

export function calibrationInstruction(script: CalibrationScript): string {
  return script.instruction ?? CALIBRATION_INSTRUCTIONS[script.kind];
}

/**
 * The promise the calibration screen has to make out loud.
 *
 * `phases.md` D2 keeps this true in one function in the backend; this is the
 * same rule written where the candidate can read it. Somebody reading our
 * sentences into a microphone should not have to take it on trust that the
 * application will not later claim they said them.
 */
const CALIBRATION_SAFETY_NOTES: Record<CalibrationKind, string> = {
  reading:
    'Nothing you read here is kept as something you know. The words on the screen are ours, ' +
    'not yours, so this teaches your pace and your delivery and nothing else.',
  paraphrase:
    'Nothing from this passage is kept as something you know. The words you say are your own, ' +
    'so they teach how you put an answer together — but they are not your experience, and ' +
    'they are never filed as it.',
};

export function calibrationSafetyNote(kind: CalibrationKind): string {
  return CALIBRATION_SAFETY_NOTES[kind];
}

/**
 * What every measurement on these screens is, said once.
 *
 * Spec §4.1: descriptive, actionable, and never a verdict on the person. The
 * numbers are only safe to show somebody the week before an interview if it is
 * plain that there is nothing here to fail.
 */
export const MEASUREMENT_NOTE =
  'This describes how you speak. It is not a score, and there is nothing here to pass or fail.';

/** Which calibration a training mode is, or `null` if it is not one. */
export function calibrationKindOf(mode: TrainingMode): CalibrationKind | null {
  if (mode === 'reading_calibration') return 'reading';
  if (mode === 'paraphrase_calibration') return 'paraphrase';
  return null;
}

export function isCalibrationMode(mode: TrainingMode): boolean {
  return calibrationKindOf(mode) !== null;
}

/** Where in the run this is: `Passage 2 of 5`. `index` counts from zero. */
export function calibrationProgress(step: CalibrationStep): string {
  const position = Math.max(1, step.index + 1);
  const noun = step.script.kind === 'reading' ? 'Passage' : 'Exercise';
  return `${noun} ${position} of ${Math.max(step.total, position)}`;
}

/** Roughly how long the whole run is, from what the passages are worth. */
export function calibrationLength(scripts: readonly CalibrationScript[]): string {
  const seconds = scripts.reduce((total, script) => total + Math.max(0, script.targetSeconds), 0);
  if (seconds <= 0) return 'a few minutes';
  if (seconds < 90) return 'about a minute';
  return `about ${Math.round(seconds / 60)} minutes`;
}

/** A span of speech, in words: `38 seconds`, `1 minute 12 seconds`. */
export function spokenDuration(ms: number): string {
  const total = Math.max(0, Math.round(ms / 1000));
  if (total < 60) return `${total} second${total === 1 ? '' : 's'}`;

  const minutes = Math.floor(total / 60);
  const seconds = total % 60;
  const minutePart = `${minutes} minute${minutes === 1 ? '' : 's'}`;
  return seconds === 0
    ? minutePart
    : `${minutePart} ${seconds} second${seconds === 1 ? '' : 's'}`;
}

/** A short span, to one decimal, without the pointless `1.0`. */
export function spokenSeconds(ms: number): string {
  const rounded = Math.round(Math.max(0, ms) / 100) / 10;
  if (rounded === 1) return '1 second';
  return `${Number.isInteger(rounded) ? rounded.toString() : rounded.toFixed(1)} seconds`;
}

function percentOf(value: number): number {
  return Math.round(value * 100);
}

function describePauses(count: number, meanMs: number): string {
  if (count <= 0) return 'You spoke it through without pausing.';
  return `You paused ${count} time${count === 1 ? '' : 's'}, for about ${spokenSeconds(meanMs)} each.`;
}

function describeWordDrift(omissions: number, additions: number): string {
  if (omissions <= 0 && additions <= 0) return 'Every word came out as it was written.';

  const parts: string[] = [];
  if (omissions > 0) parts.push(`left out ${omissions} word${omissions === 1 ? '' : 's'}`);
  if (additions > 0) parts.push(`added ${additions} of your own`);

  return `You ${parts.join(' and ')}. That happens whenever anybody reads aloud, and it is part of how you sound.`;
}

/**
 * What one passage measured, in sentences a person can read.
 *
 * Spec §4.1 draws the line these sit on: "You spoke at about 140 words a
 * minute" is a measurement, "you speak too slowly" is a verdict, and this
 * function may only ever produce the first kind. The two calibrations measure
 * different things, so they are described differently — a reading is compared
 * against the passage, a paraphrase against what the passage was for.
 */
export function describeCalibrationResult(
  result: CalibrationResult,
  kind: CalibrationKind,
): string[] {
  const lines = [
    `You spoke at about ${Math.round(result.wordsPerMinute)} words a minute.`,
    `That one took you ${spokenDuration(result.durationMs)}.`,
    describePauses(result.pauseCount, result.meanPauseMs),
  ];

  if (kind === 'reading') {
    lines.push(`You said about ${percentOf(result.coverage)}% of the passage as it was written.`);
    lines.push(describeWordDrift(result.omissions, result.additions));
  } else {
    lines.push(
      `Your version came to about ${percentOf(result.compression)}% of the length of the passage.`,
    );
    lines.push(`It carried about ${percentOf(result.coverage)}% of what the passage said.`);
  }

  return lines;
}

/** One passage on the end-of-calibration list, in a line rather than five. */
export function describeCalibrationPassage(
  result: CalibrationResult,
  kind: CalibrationKind,
): string {
  const shape =
    kind === 'reading'
      ? `${percentOf(result.coverage)}% of it word for word`
      : `${percentOf(result.compression)}% of the length of the passage`;

  return `About ${Math.round(result.wordsPerMinute)} words a minute, ${spokenDuration(result.durationMs)}, ${shape}.`;
}

/**
 * What to call one passage on that list.
 *
 * The result carries the id it was measured from and not the title, so the
 * passages have to be matched back up. A run whose passages this build no
 * longer ships gets its position instead of a blank row.
 */
export function calibrationPassageTitle(
  scripts: readonly CalibrationScript[],
  scriptId: string,
  index: number,
  kind: CalibrationKind,
): string {
  const script = scripts.find((entry) => entry.id === scriptId);
  if (script) return script.title;

  return `${kind === 'reading' ? 'Passage' : 'Exercise'} ${index + 1}`;
}

function mean(values: readonly number[]): number {
  if (values.length === 0) return 0;
  return values.reduce((total, value) => total + value, 0) / values.length;
}

/**
 * What the whole calibration came to, across all of its passages.
 *
 * The same rule as one passage: this says what somebody did, at the scale of a
 * session. There is no mark here and there is nothing to fail — what a
 * candidate takes from this screen is that the thing they just spent five
 * minutes on measured something real.
 */
export function describeCalibrationSummary(summary: CalibrationSummary): string[] {
  const count = summary.results.length;
  if (count === 0) return [];

  const noun = summary.kind === 'reading' ? 'passage' : 'exercise';
  const plural = `${noun}${count === 1 ? '' : 's'}`;
  const lines = [
    `You spoke at about ${Math.round(mean(summary.results.map((result) => result.wordsPerMinute)))} words a minute across ${count} ${plural}.`,
    `That was ${spokenDuration(summary.results.reduce((total, result) => total + result.durationMs, 0))} of speaking in all.`,
  ];

  if (summary.kind === 'reading') {
    lines.push(
      `You said about ${percentOf(mean(summary.results.map((result) => result.coverage)))}% of the words as they were written.`,
    );
  } else {
    lines.push(
      `Your own versions ran to about ${percentOf(mean(summary.results.map((result) => result.compression)))}% of the length of the ${plural}.`,
    );
  }

  return lines;
}

/**
 * What the calibration produced, which is the point of having done it.
 *
 * The first moment somebody sees that training did anything at all — spec §4.1
 * and §13 phase B. A session that kept nothing says so and says what to do,
 * rather than reporting a percentage that did not move and leaving the person
 * to work out why.
 */
export function describeCalibrationOutcome(
  summary: CalibrationSummary,
  level: ReadinessLevel | null = null,
): string[] {
  const added = summary.voiceSamplesAdded;
  const lines: string[] = [];

  if (added > 0) {
    lines.push(
      `${added} of them ${added === 1 ? 'is being kept as an example' : 'are being kept as examples'} of how you speak.`,
    );
  } else {
    lines.push(
      'None of it could be kept as an example this time. Have a look at the rows under “Before you start”, then run it again.',
    );
  }

  // The rung goes with the percentage wherever there is one to show — spec §12
  // asks for human-readable readiness rather than a bare figure, and "78%" on
  // its own answers a question nobody asked. `null` when nothing has read the
  // profile yet, and then the figure stands alone rather than being given a
  // rung this renderer worked out from thresholds it cannot see.
  lines.push(
    level === null
      ? `How much of your speaking style has been learned so far: ${confidencePercent(summary.profileConfidence)}%.`
      : `How much of your speaking style has been learned so far: ${confidencePercent(summary.profileConfidence)}%, which reads as ${readinessLevelLabel(level)}.`,
  );

  return lines;
}

/**
 * Confidence as a percentage, for the review panel.
 *
 * Rounded rather than truncated, so 0.749 reads as 75% — the number is a
 * judgement about whether a person should look, not a measurement.
 */
export function confidencePercent(confidence: number): number {
  return Math.round(Math.max(0, Math.min(1, confidence)) * 100);
}

/**
 * A position in the interview, as `mm:ss` or `h:mm:ss`.
 *
 * The hour only appears when there is one, because most interviews do not run
 * to one and a leading `00:` is noise on every row.
 */
export function trainingTimestamp(atMs: number): string {
  const total = Math.max(0, Math.floor(atMs / 1000));
  const seconds = total % 60;
  const minutes = Math.floor(total / 60) % 60;
  const hours = Math.floor(total / 3600);
  const pad = (value: number): string => value.toString().padStart(2, '0');

  return hours > 0 ? `${hours}:${pad(minutes)}:${pad(seconds)}` : `${minutes}:${pad(seconds)}`;
}

// --- category readiness and guided training ----------------------------------
//
// What has been learned in each subject, what would be worth training next, and
// the question on screen while it is being trained. Spec §5, §6, §7 steps 2-4,
// §9.1, §9.2 and §12.
//
// The backend sends codes and numbers here and not one sentence: it knows what
// it measured, and this file knows how to say it to somebody who is being
// interviewed on Thursday. Two rules hold over every string below. A percentage
// says how much of the way somebody answers has been learned — never how good
// they are at their job, and never a mark. And none of it is written in the
// machine's own words: spec §15.

/**
 * How far a subject has got, on the ladder of spec §12.
 *
 * Six rungs rather than a percentage on its own, because "62%" answers a
 * question nobody asked. What somebody wants to know before an interview is
 * whether this subject can be relied on yet.
 */
export type ReadinessLevel =
  | 'not_trained'
  | 'starting'
  | 'basic'
  | 'usable'
  | 'strong'
  | 'well_calibrated';

/**
 * What is missing in a subject, as a code rather than a sentence.
 *
 * The same division as `PreflightProblem`: the backend reports what it found,
 * and the renderer writes what to go and do about it. `too_similar` is the one
 * that is not about volume — the questions answered so far were all alike, and
 * answering more of the same will not move it.
 */
export type Shortfall =
  | 'no_samples'
  | 'too_few_samples'
  | 'answers_too_short'
  | 'too_similar'
  | 'low_confidence'
  | 'stale'
  | 'inconsistent';

/**
 * Why this question was chosen — spec §9.2.
 *
 * Carried on every question and on every line of a plan, so that nobody is
 * ever asked something without being told why it was picked.
 */
export type SelectionReason =
  | 'weakest_category'
  | 'requested_category'
  | 'diversity'
  | 'staleness'
  | 'role_target'
  | 'follow_up'
  | 'warm_up'
  | 'revisit';

/** Where one subject stands, and what would move it. */
export interface CategoryReadiness {
  category: VoiceCategory;
  /** `0..1`. How much has been learned here, not how good the answers were. */
  readiness: number;
  level: ReadinessLevel;
  samples: number;
  /** The ones that were long enough and clear enough to learn anything from. */
  usableSamples: number;
  /**
   * How many *different* questions those answers were given to.
   *
   * Never more than `samples`: nothing is recorded for a question that was put
   * and not answered, so this is a measure of variety rather than of attrition.
   */
  questionsAsked: number;
  coverage: number;
  quality: number;
  consistency: number;
  confidence: number;
  recency: number;
  lastTrainedAtMs: number | null;
  stale: boolean;
  shortfall: Shortfall | null;
  /** How many more answers would move it on. `0` when nothing is missing. */
  suggestedQuestions: number;
}

/**
 * One question, as it is put to the candidate.
 *
 * Written by a model against the subject and the difficulty asked for. There
 * is no question bank, so a failure to write one is shown plainly rather than
 * covered with something canned.
 */
export interface TrainingQuestion {
  id: string;
  question: string;
  category: VoiceCategory;
  /** 1–5, from a straight explanation to an ambiguous real-interview one. */
  difficulty: number;
  reason: SelectionReason;
  /** The question this one follows on from, if it follows one. */
  followUpTo: string | null;
  /**
   * The pair holding the answer this question got last time.
   *
   * Set only on a revisit, and it is what makes one worth doing: without it a
   * second attempt is the same question asked twice with nothing to be better
   * than. See `training::revisit` for the cap on how much of a session these
   * may be — at most one question in five.
   */
  revisitOf: string | null;
  askedAtMs: number;
}

export interface TrainingPlanItem {
  category: VoiceCategory;
  questions: number;
  reason: SelectionReason;
}

/**
 * Today's recommended session — spec §9.1.
 *
 * `projectedReadiness` is arithmetic rather than a promise: it is what the same
 * measurement would come to if the planned answers landed at the quality
 * already measured in those subjects.
 */
export interface TrainingPlan {
  role: string | null;
  /**
   * What the profile drift came to when the plan was worked out — spec §9.8
   * feeding §9.1.
   *
   * It travels on the plan because it is a reason to train that readiness
   * cannot see: every subject can be at Usable and the profile still be six
   * months out of date. `null` when nothing measured it.
   */
  drift: DriftState | null;
  items: TrainingPlanItem[];
  estimatedMinutes: number;
  overallReadiness: number;
  /** The same number on the ladder of spec §12, sent rather than derived here. */
  overallLevel: ReadinessLevel;
  projectedReadiness: number;
  projectedLevel: ReadinessLevel;
}

/** Every subject, in the order spec §5 lists them. `general` is the catch-all. */
export const VOICE_CATEGORIES: readonly VoiceCategory[] = [
  'technical_explanation',
  'system_design',
  'tradeoff',
  'experience',
  'behavioral',
  'leadership',
  'coding',
  'career',
  'general',
];

/**
 * What each subject is called.
 *
 * `VoiceCategoryCount` carries a label of the backend's own, for the sample
 * counts on the voice panel. This is the renderer's, for everywhere the backend
 * sends the code alone — which is everything in this section.
 */
const VOICE_CATEGORY_LABELS: Record<VoiceCategory, string> = {
  technical_explanation: 'Technical explanation',
  system_design: 'System design',
  tradeoff: 'Trade-offs',
  experience: 'Experience and projects',
  behavioral: 'Behavioural',
  leadership: 'Leadership',
  coding: 'Coding',
  career: 'Career and motivation',
  general: 'General',
};

export function voiceCategoryLabel(category: VoiceCategory): string {
  return VOICE_CATEGORY_LABELS[category];
}

/** The ladder of spec §12, lowest rung first. */
export const READINESS_LEVELS: readonly ReadinessLevel[] = [
  'not_trained',
  'starting',
  'basic',
  'usable',
  'strong',
  'well_calibrated',
];

/** The names spec §12 gives the six rungs. */
const READINESS_LEVEL_LABELS: Record<ReadinessLevel, string> = {
  not_trained: 'Not trained',
  starting: 'Starting',
  basic: 'Basic',
  usable: 'Usable',
  strong: 'Strong',
  well_calibrated: 'Well calibrated',
};

export function readinessLevelLabel(level: ReadinessLevel): string {
  return READINESS_LEVEL_LABELS[level];
}

/**
 * What each rung means to somebody with an interview on Thursday.
 *
 * Every one of these is about how much this application has learned, and not
 * one of them is about how good the candidate is at the subject. Keeping those
 * two apart is the whole reason this copy is written by hand rather than
 * falling out of a number.
 */
const READINESS_LEVEL_MEANINGS: Record<ReadinessLevel, string> = {
  not_trained:
    'Nothing has been learned about how you answer questions like this. Anything answered here would come out in the ordinary spoken style rather than in yours.',
  starting:
    'There is a first impression of how you answer questions like this, built on very little. Treat anything written from it as a rough draft.',
  basic:
    'Enough has been learned to sound broadly like you here. It will still miss the things you only do some of the time.',
  usable:
    'There is enough here to answer in your own voice in this subject and have it hold together.',
  strong:
    'How you answer questions like this is understood in detail — the shape of it, how long you take, and the ground you cover.',
  well_calibrated:
    'Answers here come out very close to how you actually speak, and more of them would change little. This subject can be left alone.',
};

export function readinessLevelMeaning(level: ReadinessLevel): string {
  return READINESS_LEVEL_MEANINGS[level];
}

/**
 * What is missing, and what to do about it.
 *
 * The shape is spec §12's worked example: what is true now, then what to do.
 * Never why the arithmetic came out that way, and never a word about how well
 * anybody answered — a subject with little in it is a subject nobody has
 * trained, which is a fact about the calendar and not about the person.
 */
const SHORTFALL_MESSAGES: Record<Shortfall, string> = {
  no_samples:
    'Nothing in this subject has been answered yet, so there is nothing here to learn from. Answer a handful of questions in it to make a start.',
  too_few_samples:
    'There are only a few answers in this subject, which is not enough to tell a habit from a one-off. Answer more of them, on questions that are not all alike.',
  answers_too_short:
    'The answers in this subject have been short ones, so there is little here of how you build a case. Answer some more and take them further — the reasoning as well as the conclusion.',
  too_similar:
    'The questions answered in this subject have all been much alike, so the same answer has been learned several times over. Answer some that come at it from a different angle — what is missing here is variety, not volume.',
  low_confidence:
    'It is not certain that these answers were yours rather than the interviewer’s. Answer some more with your microphone as the only thing recording, and correct the speaker on any row that has it wrong.',
  stale:
    'Nothing has been added to this subject for a while, and how somebody speaks moves over months. Answer a few recent questions in it to bring it up to date.',
  inconsistent:
    'The answers in this subject do not yet sound much like one another, so there is no settled way of speaking to learn. Answer some more in the voice you would actually use in an interview.',
};

export function shortfallMessage(shortfall: Shortfall): string {
  return SHORTFALL_MESSAGES[shortfall];
}

/**
 * Why this question, in a few words.
 *
 * Read after a lead-in — "Why this one: …" — so they begin in lower case, the
 * way `closeReasonLabel` does. Spec §9.2 picks the questions; this is where the
 * pick is explained, because being asked something with no reason given is how
 * a training session starts to feel like a test.
 */
const SELECTION_REASON_LABELS: Record<SelectionReason, string> = {
  weakest_category: 'this is the subject with the least learned about you so far',
  requested_category: 'you asked to train this subject',
  diversity: 'the last few here were much alike, and this one comes at it differently',
  staleness: 'nothing has been answered in this subject for a while',
  role_target: 'this is the sort of question the job you named gets asked',
  follow_up: 'it follows on from the answer you have just given',
  warm_up: 'an easy one to open with, so you and your microphone are settled before anything counts',
  revisit:
    'you have answered this one before — answer it again and the two can be compared',
};

export function selectionReasonLabel(reason: SelectionReason): string {
  return SELECTION_REASON_LABELS[reason];
}

/** The five levels of spec §7 step 3. */
export type DifficultyLevel = 1 | 2 | 3 | 4 | 5;

export const DIFFICULTY_LEVELS: readonly DifficultyLevel[] = [1, 2, 3, 4, 5];

/**
 * What kind of question this is, rather than how hard it is out of five.
 *
 * "Level 4" put in front of somebody about to answer reads as a grade for the
 * answer they have not given yet. What the level actually decides is the shape
 * of the question, so that is what it is called.
 */
const DIFFICULTY_LABELS: Record<DifficultyLevel, string> = {
  1: 'A straight explanation',
  2: 'Set in context',
  3: 'A trade-off to weigh',
  4: 'Somebody pushing back',
  5: 'Open-ended, the way a real interview asks it',
};

export function difficultyLabel(difficulty: number): string {
  const index = Math.min(Math.max(Math.round(difficulty), 1), 5) - 1;
  // A difficulty this build does not recognise lands in the middle rather than
  // on a blank pill. The list is total, so this only fires on a number that is
  // not a number at all.
  return DIFFICULTY_LABELS[DIFFICULTY_LEVELS[index] ?? 3];
}

/**
 * What every percentage in this section is, said once.
 *
 * The same job `MEASUREMENT_NOTE` does for the calibration screens. A number
 * beside somebody's name is read as a mark unless it is said plainly that it
 * is not one, and this one is a reading about the application.
 */
export const READINESS_NOTE =
  'These say how much of the way you answer has been learned in each subject. They are not a mark, and there is nothing here to pass or fail.';

/** Shown on a subject the backend has flagged as out of date. */
export const STALE_NOTE =
  'Nothing has been added to this subject for a while. How somebody speaks moves over months, so what was learned here may not still be how you sound.';

/** The caveat that has to sit under the projected figure, every time. */
export const PROJECTION_NOTE =
  'The second figure is not a promise. It is what the same measurement would come to if the answers you give land the way the ones you have already given did.';

/**
 * Why today's plan looks different when the profile has gone out of date.
 *
 * Shown on the one drift state that recommends acting. Without it, a person
 * whose subjects are all at Usable sees a plan appear from nowhere with one
 * question in each and the reason "trained a while ago" beside every line, and
 * no way to tell that the reason is their own speech having moved.
 */
export const PLAN_DRIFT_NOTE =
  'How you have been speaking lately has moved away from what was learned from you, so fresh answers are worth more than usual today — one in each of several subjects rather than several in one. The card above says what actually changed.';

/** A plan with nothing in it is a good outcome, and should read as one. */
export const EMPTY_PLAN_NOTE =
  'There is nothing to recommend today — every subject has enough behind it. Come back after your next interview, or train a subject you know is coming up.';

/**
 * What a warm-up is, on the question itself.
 *
 * D2: a warm-up teaches how somebody speaks and is not filed as something they
 * know. Somebody being asked an easy opener deserves to know it is an opener,
 * and that answering it loosely costs them nothing.
 */
export const WARM_UP_NOTE =
  'This one is a warm-up. It is here to get you talking and to check you are being heard — it is never kept as something you know.';

/**
 * What to say when no question could be written.
 *
 * The questions come from a model, so there is no list to fall back on: D4 is
 * explicit that a failure is shown rather than papered over with a canned one.
 */
export const QUESTION_FAILED_NOTE =
  'No question could be written this time. Nothing you have already answered is affected. Press Try again, and if it keeps happening check your connection.';

/**
 * Readiness as a percentage.
 *
 * The same rounding as everywhere else, under its own name: the number this
 * one describes is how much has been learned, which is not what confidence in
 * a captured pair means.
 */
export function readinessPercent(readiness: number): number {
  return confidencePercent(readiness);
}

/**
 * What a subject is built on.
 *
 * Answers rather than "samples", and it says when some of them could not be
 * used — a count that quietly drops the short ones is how somebody concludes
 * the counter is broken.
 *
 * `questionsAsked` counts the *different* questions those answers were given
 * to, not the questions put and left unanswered: the backend records nothing at
 * all for a question nobody answered, so it can never exceed the number of
 * answers. This used to end on a sentence about questions "asked here and not
 * answered", which no reading of the data could ever produce. What the two
 * numbers do say is worth saying instead — six answers to one question is the
 * variety problem the `too_similar` shortfall names, and this is where somebody
 * sees it before they are told it.
 */
export function describeCategorySamples(entry: CategoryReadiness): string {
  if (entry.samples <= 0) return 'Nothing in this subject has been answered yet.';

  const answers = `${entry.samples} ${entry.samples === 1 ? 'answer' : 'answers'}`;
  const built =
    entry.usableSamples >= entry.samples
      ? `Built on ${answers} you gave.`
      : `Built on ${entry.usableSamples} of the ${answers} you gave — the rest were short or unclear enough that there was nothing to take from them.`;

  const questions = entry.questionsAsked;
  if (questions <= 0 || questions >= entry.samples) return built;

  return questions === 1
    ? `${built} They were all answers to the same question.`
    : `${built} They were answers to ${questions} different questions.`;
}

/**
 * When this subject was last added to, in words rather than a date.
 *
 * `nowMs` is passed in rather than read, so that what the row says can be
 * asserted rather than depend on the clock the test happens to run on.
 */
export function describeLastTrained(entry: CategoryReadiness, nowMs: number): string {
  if (entry.lastTrainedAtMs === null) return 'Not trained yet.';

  const days = Math.floor((nowMs - entry.lastTrainedAtMs) / 86_400_000);
  if (days <= 0) return 'Last trained today.';
  if (days === 1) return 'Last trained yesterday.';
  if (days < 30) return `Last trained ${days} days ago.`;

  const months = Math.max(1, Math.round(days / 30));
  return `Last trained about ${months} month${months === 1 ? '' : 's'} ago.`;
}

/**
 * What is missing here, and what to do — spec §12.
 *
 * The sentence from the table, and then how many answers it would take, when
 * the backend has a figure for that. "Answer more of them" is advice; "about
 * five more" is a decision somebody can act on this evening.
 */
export function describeShortfall(entry: CategoryReadiness): string | null {
  if (entry.shortfall === null) return null;

  const message = shortfallMessage(entry.shortfall);
  if (entry.suggestedQuestions <= 0) return message;

  return entry.suggestedQuestions === 1
    ? `${message} One more answer here should be enough to move it on.`
    : `${message} About ${entry.suggestedQuestions} more answers here should be enough to move it on.`;
}

/** How many questions a plan asks for in total. */
export function plannedQuestions(plan: TrainingPlan): number {
  return plan.items.reduce((total, item) => total + Math.max(0, item.questions), 0);
}

/** What the plan asks for, and roughly how long it will take. */
export function describePlanLength(plan: TrainingPlan): string {
  const questions = plannedQuestions(plan);
  const subjects = plan.items.length;
  const minutes = Math.max(0, Math.round(plan.estimatedMinutes));
  const time = minutes <= 0 ? 'a few minutes' : `about ${minutes} minute${minutes === 1 ? '' : 's'}`;

  return `${questions} ${questions === 1 ? 'question' : 'questions'} across ${subjects} ${subjects === 1 ? 'subject' : 'subjects'}, ${time}.`;
}

/** Which job the questions were written against, if any. */
export function describePlanRole(plan: TrainingPlan): string {
  return plan.role === null
    ? 'No job named, so these will be ordinary interview questions rather than ones aimed at a particular role.'
    : `Written for the job you named: ${plan.role}.`;
}

/** One line of the plan: how many questions, and in what. */
export function describePlanItem(item: TrainingPlanItem): string {
  return `${item.questions} ${item.questions === 1 ? 'question' : 'questions'} in ${voiceCategoryLabel(item.category)}`;
}

/**
 * Where things stand now, and where this plan would take them — spec §9.1.
 *
 * The projection is the readiness arithmetic run again over answers that have
 * not happened yet, so it is stated as what a measurement would say and not as
 * what the candidate will have achieved. A plan aimed at the emptiest subjects
 * can leave the overall figure almost where it was, and that is worth saying
 * out loud rather than leaving somebody to read it as the session failing.
 */
export function describePlanProjection(plan: TrainingPlan): string[] {
  const now = readinessPercent(plan.overallReadiness);
  const after = readinessPercent(plan.projectedReadiness);

  return [
    `Across every subject, ${now}% of the way you answer has been learned, which reads as ${readinessLevelLabel(plan.overallLevel)}.`,
    after > now
      ? `Finish this session and the same measurement would read about ${after}%, which is ${readinessLevelLabel(plan.projectedLevel)}.`
      : 'This session goes at the subjects with the least behind them, so the overall figure may barely move. That is the measurement working as it should rather than the session having gone wrong.',
  ];
}

/**
 * The quiet confirmation after an answer — spec §7 step 4.
 *
 * It says the answer is recorded and nothing more. Looking at what was
 * captured is a job of its own, and interrupting somebody mid-session to do it
 * is how a training run turns into an afternoon of admin.
 */
export function describeCapturedSoFar(captured: number): string | null {
  if (captured <= 0) return null;

  return captured === 1
    ? 'One answer recorded so far. You will get to look at it before any of it is kept.'
    : `${captured} answers recorded so far. You will get to look at them before any of it is kept.`;
}

// ---------------------------------------------------------------------------
// The review surface — spec §7 steps 5 and 6, §15 and §17
// ---------------------------------------------------------------------------
//
// Everything below answers one question: why did this application decide that,
// and what can somebody do about it. A pair waiting here is one the machinery
// was not sure enough about to file on its own, and a reviewer shown the verdict
// without the reasoning behind it can only agree with it.
//
// The words are the candidate's rather than the machinery's. Spec §15 writes
// three of them out in full — the ones that replace "create embedding and
// rebuild voice profile", "voice sample admission failed" and "low diarization
// confidence" — and they are constants so that the tests can pin them word for
// word instead of trusting that nobody paraphrased them a year from now.

/**
 * Approving a pair for voice — the first sentence spec §15 writes out.
 *
 * What it does is create an embedding and rebuild a profile. What it means to
 * the person pressing it is that this answer is one of the ones worth sounding
 * like, and that is what the button says.
 */
export const LEARN_FROM_ANSWER = 'Learn from this answer';

/** The second: what "voice sample admission failed" means to the candidate. */
export const TOO_SHORT_FOR_VOICE = 'This answer was too short to teach your speaking style.';

/**
 * The third: what "low diarization confidence" means, and what to do about it.
 *
 * The only one of the three that asks for something, which is why the speaker
 * correction sits directly beneath it wherever it appears.
 */
export const SPEAKER_UNSURE =
  'We are not sure who said this. Please review the speaker before saving it.';

/** The other half of that button, for a pair already teaching the voice. */
export const DO_NOT_LEARN_FROM_ANSWER = 'Do not learn from this answer';

/** Why this one cannot teach a voice at all: the words were somebody else's. */
export const NOT_YOUR_VOICE =
  'This one was not you speaking, so it cannot teach your speaking style.';

/** Why this one is teaching nothing: somebody said it should not. */
export const VOICE_EXCLUDED =
  'You have said this one should not teach your speaking style. It can still be filed as something you know.';

/**
 * Why there is nothing to break the figure down into.
 *
 * Only a live pairing produces the four terms, because only a live pairing
 * measured them. A harvested exchange carries a model's confidence in its own
 * reading of a transcript, which is one number and honestly one number.
 */
export const NO_BREAKDOWN_NOTE =
  'This one was not paired as it happened, so the figure is a single reading rather than four things measured separately. The answer and the transcript below are what there is to go on.';

/** What the review list is for, said once at the top of it. */
export const REVIEW_NOTE =
  'Nothing here is kept until you say so. Each row shows what was worked out about it and what that was worked out from, so that you can disagree with any of it.';

/** The heading over the reasoning on a row. */
export const WHY_THIS_NOTE = 'Why this was decided';

/** The dialog that moves an answer onto the question it actually answers. */
export const REASSIGN_TITLE = 'Which question does this answer?';
export const REASSIGN_NOTE =
  'What was captured is kept exactly as it was said. Correcting the question records the correction beside it rather than over it.';

/**
 * A term at or below this is holding the total back rather than carrying it.
 *
 * Half, because these four terms are read against each other and not against a
 * gate: the sentence under a row names the one that is dragging, and a term
 * sitting at three-quarters is not dragging anything.
 */
export const WEAK_TERM = 0.5;

/**
 * How sure is sure enough about who was speaking.
 *
 * The same three-quarters the row has always drawn its confidence pill at, so
 * that a pair whose badge reads muted is a pair the speaker line is asking
 * about rather than the two disagreeing on screen.
 *
 * Deliberately above the gate the backend files on. That gate decides whether a
 * pair may be kept without anybody looking; this decides whether somebody who
 * is already looking should be asked. Erring towards asking is the safe
 * direction for the one reading that decides whether an answer becomes
 * something the candidate is told they said. In a live session it never fires:
 * the channel decided the speaker and the reading is exactly certain.
 */
export const SURE_ENOUGH = 0.75;

/** The four terms behind a pair's confidence, in the order they are read. */
export const CONFIDENCE_TERMS: readonly ConfidenceTerm[] = [
  'reading',
  'completeness',
  'length',
  'uninterrupted',
];

/**
 * What each term of the confidence actually measured.
 *
 * Lower case, because these are read inside a sentence as often as in the
 * column beside a percentage — the convention `closeReasonLabel` set.
 */
const CONFIDENCE_TERM_LABELS: Record<ConfidenceTerm, string> = {
  reading: 'hearing the question right',
  completeness: 'the answer reaching its end',
  length: 'enough of it to learn from',
  uninterrupted: 'nobody talking over you',
};

export function confidenceTermLabel(term: ConfidenceTerm): string {
  return CONFIDENCE_TERM_LABELS[term];
}

/**
 * The most each term can contribute to the total.
 *
 * The backend's four constants, mirrored by hand like every other shape here.
 * These are *contributions* and not scores out of one: hearing the question
 * right is worth six times what not being talked over is worth, because a
 * question read wrongly makes the pair wrong while an interruption only makes
 * it doubtful. So nothing here can be compared with anything else — or shown
 * beside it — until each is read against its own ceiling.
 */
const CONFIDENCE_TERM_MAXIMUM: Record<ConfidenceTerm, number> = {
  reading: 0.6,
  completeness: 0.15,
  length: 0.15,
  uninterrupted: 0.1,
};

/**
 * How much of what a term could have contributed it did, `0..1`.
 *
 * The number the screen shows, because "10%" beside "nobody talking over you"
 * is a full mark on that term and reads as a near-failure.
 */
export function termShare(breakdown: ConfidenceBreakdown, term: ConfidenceTerm): number {
  const most = CONFIDENCE_TERM_MAXIMUM[term];
  if (most <= 0) return 0;
  return Math.max(0, Math.min(1, breakdown[term] / most));
}

/**
 * The term dragging the total down, ties going to the earlier one.
 *
 * Declaration order is the order the specification lists them in, so a tie
 * resolves the same way every time rather than by whichever key the backend
 * serialised first.
 */
export function weakestTerm(breakdown: ConfidenceBreakdown): ConfidenceTerm {
  return CONFIDENCE_TERMS.reduce(
    (weakest, term) =>
      termShare(breakdown, term) < termShare(breakdown, weakest) ? term : weakest,
    'reading' as ConfidenceTerm,
  );
}

/** The term carrying it, the same way round. */
export function strongestTerm(breakdown: ConfidenceBreakdown): ConfidenceTerm {
  return CONFIDENCE_TERMS.reduce(
    (strongest, term) =>
      termShare(breakdown, term) > termShare(breakdown, strongest) ? term : strongest,
    'reading' as ConfidenceTerm,
  );
}

/**
 * The confidence in a sentence: what it is, and what decided it.
 *
 * Spec §7 step 6 asks that a trainer be able to understand why the system made
 * a decision. Four percentages in a column are the material for that and not
 * the answer to it, so this names the term that settled the figure — which is
 * the difference between "look at this one" and "look at this one, the question
 * may be the wrong one".
 */
export function describeConfidence(breakdown: ConfidenceBreakdown): string {
  const weakest = weakestTerm(breakdown);
  const strongest = strongestTerm(breakdown);
  const total = confidencePercent(breakdown.total);
  const lowest = confidencePercent(termShare(breakdown, weakest));

  if (termShare(breakdown, weakest) <= WEAK_TERM) {
    return `${total}% sure, and what holds it there is ${confidenceTermLabel(weakest)}, at ${lowest}%. The rest of the reading is stronger than that.`;
  }
  if (weakest === strongest) {
    return `${total}% sure, with all four parts of the reading at ${lowest}%. Nothing in particular is holding it back.`;
  }
  return `${total}% sure. Most of that is ${confidenceTermLabel(strongest)}; the least of it is ${confidenceTermLabel(weakest)}, at ${lowest}%.`;
}

/**
 * Whether length is what stops this one teaching a speaking style.
 *
 * The `length` term is the backend's answer to exactly one question — did the
 * answer clear the minimum worth learning from — so a term at nothing is that
 * gate not being met. It has to be the weakest of the four as well, because a
 * pair marked down for being talked over is not a pair that was too short, and
 * telling somebody it was sends them off to fix the wrong thing.
 *
 * This under-claims on purpose. The pairing gate and the voice store's own
 * minimum are two different numbers, and only the first is on the wire, so an
 * answer that clears one and not the other is not accused of anything. Saying
 * nothing where we do not know beats saying the wrong thing about somebody's
 * own answer.
 */
export function tooShortToTeachVoice(pair: ReviewedPair): boolean {
  const breakdown = pair.confidenceBreakdown;
  if (breakdown === null) return false;
  return termShare(breakdown, 'length') <= WEAK_TERM && weakestTerm(breakdown) === 'length';
}

/**
 * Why this one will teach nothing about how the candidate speaks, or `null`.
 *
 * The voice half of a save is deliberately silent about failure in the backend
 * — a pair too short to show a shape is still a perfectly good vault entry, and
 * refusing the vault write over it would be the style layer overruling the
 * evidence layer. Silent to the backend has to mean *said out loud here*: this
 * is the sentence that stops somebody pressing Learn from this answer and
 * believing something happened.
 *
 * The three reasons are asked in the order they can be acted on. "That was not
 * you" needs the speaker corrected, "you said no" needs the same button pressed
 * again, and only then is length worth mentioning.
 */
export function voiceRefusal(pair: ReviewedPair): string | null {
  if (!pair.answeredByCandidate) return NOT_YOUR_VOICE;
  if (pair.voiceApproved === false) return VOICE_EXCLUDED;
  if (tooShortToTeachVoice(pair)) return TOO_SHORT_FOR_VOICE;
  return null;
}

/** What the approve-for-voice control should say and do next. */
export interface VoiceApproval {
  /** The button's words. */
  label: string;
  /** What pressing it asks for. */
  approved: boolean;
  /** Why pressing it would change nothing, or `null`. */
  refusal: string | null;
}

/**
 * Approve for voice, or exclude from it — spec §7 step 6, both directions.
 *
 * One control rather than two buttons, because it is one decision with two
 * settings and a reviewer should be able to read the current one off the row.
 * The words are spec §15's: the thing this does is create an embedding and
 * rebuild a profile, and the thing it means is that this answer is worth
 * sounding like.
 *
 * A reviewer's yes can never widen what the rules already allow, so on a pair
 * somebody else spoke the button is offered with the reason it would do
 * nothing rather than quietly doing nothing.
 */
export function voiceApproval(pair: ReviewedPair): VoiceApproval {
  if (!pair.answeredByCandidate) {
    return { label: LEARN_FROM_ANSWER, approved: true, refusal: NOT_YOUR_VOICE };
  }
  return pair.voiceEligible
    ? { label: DO_NOT_LEARN_FROM_ANSWER, approved: false, refusal: null }
    : { label: LEARN_FROM_ANSWER, approved: true, refusal: null };
}

/**
 * Whether who spoke is settled enough to save on.
 *
 * Four ways it is not: the backend said so, it was not sure enough, the model
 * that read the pair afterwards was not sure enough, or the two of them
 * disagree. The last is the one worth having — a pair recorded as the
 * candidate that a model reads as the interviewer is exactly the pairing that
 * must not become something they claim to know.
 */
export function speakerUnsure(pair: ReviewedPair): boolean {
  if (pair.speaker === 'unknown') return true;
  if (pair.speakerConfidence < SURE_ENOUGH) return true;

  const analysis = pair.analysis;
  if (analysis === null) return false;
  return analysis.speaker !== pair.speaker || analysis.speakerConfidence < SURE_ENOUGH;
}

/**
 * How much a sample counts for, coarsely — spec §7 step 6 shows High.
 *
 * The wire carries a number because the seven sample sources are a strict
 * order the voice store depends on, and three words cannot hold seven
 * positions. These are that order read coarsely, and the boundaries are where
 * the sources actually sit: an answer the candidate composed and spoke is high,
 * one where either the words or the speaking was not entirely theirs is medium,
 * and wording this application produced that they agreed with is low.
 */
export type VoiceWeightBand = 'none' | 'low' | 'medium' | 'high';

/** Every band, lightest first. */
export const VOICE_WEIGHT_BANDS: readonly VoiceWeightBand[] = ['none', 'low', 'medium', 'high'];

const VOICE_WEIGHT_LABELS: Record<VoiceWeightBand, string> = {
  none: 'None',
  low: 'Low',
  medium: 'Medium',
  high: 'High',
};

const VOICE_WEIGHT_MEANINGS: Record<VoiceWeightBand, string> = {
  none: 'This one teaches nothing about how you speak.',
  low: 'Counts for a fraction of an answer you spoke yourself: the wording came from this application and you agreed it sounded like you.',
  medium:
    'Counts for less than an answer you gave in your own words, because the sentences were not entirely yours.',
  high: 'Counts in full: your words, spoken by you.',
};

export function voiceWeightBand(weight: number): VoiceWeightBand {
  if (weight <= 0) return 'none';
  if (weight >= 0.9) return 'high';
  if (weight >= 0.7) return 'medium';
  return 'low';
}

export function voiceWeightLabel(weight: number): string {
  return VOICE_WEIGHT_LABELS[voiceWeightBand(weight)];
}

export function voiceWeightMeaning(weight: number): string {
  return VOICE_WEIGHT_MEANINGS[voiceWeightBand(weight)];
}

/** Every destination, the whole one first. */
export const SAVE_DESTINATIONS: readonly SaveDestination[] = [
  'auto',
  'evidence_only',
  'voice_only',
  'both',
];

/**
 * The destinations offered beside Save on a row.
 *
 * `both` is not among them, and that is not an oversight: `auto` already keeps
 * whatever the pair is allowed to become, which for an ordinary answer is both
 * of these, so a second button for it would be a decision with nothing behind
 * it. Somebody saving a normal answer should not be asked to make a choice they
 * do not have. It keeps a label because the destination still exists.
 */
export const NARROWED_DESTINATIONS: readonly SaveDestination[] = ['evidence_only', 'voice_only'];

/** What a review row offers: the obvious one first, then the two narrowings. */
export const OFFERED_DESTINATIONS: readonly SaveDestination[] = ['auto', ...NARROWED_DESTINATIONS];

/**
 * What each destination does, named for what it does to the candidate.
 *
 * What they know, and how they speak — never "evidence" and "voice", which are
 * the names of two stores in a backend nobody being interviewed has opened.
 */
const SAVE_DESTINATION_LABELS: Record<SaveDestination, string> = {
  auto: 'Save',
  evidence_only: 'Save only what I know',
  voice_only: 'Save only how I speak',
  both: 'Save both',
};

export function saveDestinationLabel(destination: SaveDestination): string {
  return SAVE_DESTINATION_LABELS[destination];
}

const SAVE_DESTINATION_HINTS: Record<SaveDestination, string> = {
  auto: 'Keeps whatever this answer is allowed to become — what you know, how you speak, or both of those.',
  evidence_only:
    'Files what you said as something you know, and teaches nothing about how you speak.',
  voice_only: 'Teaches how you speak, and files nothing as something you know.',
  both: 'Files it as something you know and teaches how you speak, rather than leaving that to what this answer is.',
};

export function saveDestinationHint(destination: SaveDestination): string {
  return SAVE_DESTINATION_HINTS[destination];
}

/**
 * Which half of a save a destination asks for.
 *
 * Written out per destination rather than derived, because these two tables are
 * the backend's `writes_evidence` and `teaches_voice` mirrored — and a
 * destination added on one side that quietly inherits an answer on the other is
 * the failure worth spending eight lines to make impossible.
 */
const WRITES_EVIDENCE: Record<SaveDestination, boolean> = {
  auto: true,
  evidence_only: true,
  voice_only: false,
  both: true,
};

const TEACHES_VOICE: Record<SaveDestination, boolean> = {
  auto: true,
  evidence_only: false,
  voice_only: true,
  both: true,
};

export function writesEvidence(destination: SaveDestination): boolean {
  return WRITES_EVIDENCE[destination];
}

export function teachesVoice(destination: SaveDestination): boolean {
  return TEACHES_VOICE[destination];
}

/**
 * Why this capture cannot be filed as something the candidate knows.
 *
 * One sentence per kind, and every kind has one, because this refusal is met
 * rather than read about: Save is on every row, and being told no without being
 * told why reads as a bug instead of as the safety property it is. The two
 * calibrations are refused by what they are; the other three are only ever
 * refused by what this session was asked to do.
 */
const NOT_EVIDENCE_REASONS: Record<CaptureKind, string> = {
  interview:
    'This session is not filing answers as things you know, so this one can only teach how you speak.',
  drill:
    'This session is not filing answers as things you know, so this one can only teach how you speak.',
  warm_up:
    'A warm-up is here to get you talking and to check you are being heard, so it is not filed as something you know. It can still teach how you speak.',
  reading_calibration:
    'These were our sentences, read out in your voice. It can teach how you sound, and it is never filed as something you know.',
  paraphrase_calibration:
    'This was you explaining a passage we handed you, so the subject is not yours to claim. It can teach how you put an answer together, and it is never filed as something you know.',
};

export function notEvidenceReason(kind: CaptureKind): string {
  return NOT_EVIDENCE_REASONS[kind];
}

/**
 * Why this destination cannot be honoured for this pair, or `null`.
 *
 * The backend's `admits` mirrored, so that a refusal is a sentence on the row
 * before the click rather than a failure after it. A destination can only ever
 * narrow what a capture may become: asking to file a passage somebody read
 * aloud as something they know is refused however it is asked for, and Save
 * itself is one of the ways it can be asked for.
 */
export function destinationRefusal(
  pair: ReviewedPair,
  destination: SaveDestination,
): string | null {
  if (writesEvidence(destination) && !pair.evidenceEligible) {
    return notEvidenceReason(pair.captureKind);
  }
  // Only the voice-only ask is refused over this, and that asymmetry is the
  // backend's: a save that also writes the vault has done what was asked of it
  // even when the voice half teaches nothing. What the voice half did is
  // `voiceRefusal`'s to say, on the row, either way.
  if (destination === 'voice_only' && !pair.voiceEligible) {
    return pair.answeredByCandidate ? VOICE_EXCLUDED : NOT_YOUR_VOICE;
  }
  return null;
}

/**
 * The distinct reasons the saves on a row cannot be honoured.
 *
 * De-duplicated, because Save and Save only what I know are refused by the same
 * property of the capture, and one sentence printed twice reads as two separate
 * problems with the pair.
 */
export function saveRefusals(pair: ReviewedPair): string[] {
  const sentences = OFFERED_DESTINATIONS.map((destination) =>
    destinationRefusal(pair, destination),
  );
  return [...new Set(sentences.filter((sentence): sentence is string => sentence !== null))];
}

/** One line of the readout. */
export interface ReviewFact {
  label: string;
  value: string;
}

/**
 * The readout of spec §7 step 6, in the order the specification prints it.
 *
 * The specification's own column names are the machinery's: "evidence
 * eligible", "voice weight". The rows are the same rows, said in the words the
 * rest of this surface uses, because a person reading a row about their own
 * answer should not have to hold two vocabularies at once.
 */
export function pairFacts(pair: ReviewedPair): ReviewFact[] {
  return [
    { label: 'How sure we are', value: `${confidencePercent(pair.confidence)}%` },
    { label: 'How sure who spoke', value: `${confidencePercent(pair.speakerConfidence)}%` },
    { label: 'Subject', value: voiceCategoryLabel(pair.voiceCategory) },
    { label: 'Filed as something you know', value: pair.evidenceEligible ? 'Yes' : 'No' },
    { label: 'Teaches how you speak', value: pair.voiceEligible ? 'Yes' : 'No' },
    { label: 'How much it teaches', value: voiceWeightLabel(pair.voiceWeight) },
  ];
}

/**
 * What the model found in a pair, as lines — spec §7 step 5.
 *
 * Findings about the recording, never about the person: "it stops part-way" is
 * a fact about a transcript, and every sentence here is written to stay on that
 * side of the line. The model's own reason is `rationale` and is shown as it
 * came, because it cannot be reconstructed from a code.
 */
export function describeAnalysis(analysis: PairAnalysis): string[] {
  const lines = [
    analysis.addressesQuestion
      ? 'The answer is a reply to the question it is filed under.'
      : 'The answer does not read as a reply to the question it is filed under.',
    analysis.complete
      ? 'It reached its end rather than stopping part-way.'
      : 'It stops part-way, so some of what was said is missing from it.',
    analysis.containsCandidateFacts
      ? 'It has things in it about you that only you could have said.'
      : 'There is nothing in it about you in particular, so it can show how you speak and not what you have done.',
  ];

  const ambiguity = analysis.ambiguity?.trim() ?? '';
  if (ambiguity !== '') lines.push(`Still unclear: ${ambiguity}`);

  return lines;
}

// ---------------------------------------------------------------------------
// The training report and the metrics — spec §7 step 9, §12 and §18
// ---------------------------------------------------------------------------
//
// Two audiences, deliberately kept apart.
//
// The report is for the person who has just stopped a session. It says what the
// session did — how long, how many questions, what was kept, what moved, and
// what to do next — and spec §18 opens by saying none of it grades the human.
// So there is no score in it, no ranking, and no sentence that could be read as
// an opinion about how well anybody answered.
//
// The metrics are for somebody trying to work out whether this application is
// working: a curious user, or a support conversation. They live on the
// Diagnostics tab, out of the candidate's way. The rule that governs them is
// `docs/BENCHMARKS.md`'s: **a measurement that was never taken is absent, never
// zero.** Zero milliseconds reads as "instant", which is the opposite of "we
// never measured it", so every system timing arrives as `null` and is rendered
// as words rather than as a number that was never true.

/**
 * How somebody comes across, as the backend classifies it.
 *
 * `custom` is the honest answer for a way of speaking that does not sit in any
 * of the four — it is not a failure to classify, and it is not a lesser one.
 */
export type VoiceTone =
  | 'direct_professional'
  | 'conversational_professional'
  | 'executive_concise'
  | 'technical_detailed'
  | 'custom';

/**
 * What each tone sounds like, in the second person.
 *
 * The backend has a description of its own, written for a model prompt. This
 * one is written for the person it is about, which is why it is a separate
 * table rather than the same sentence sent twice: "the candidate's own
 * register" is a fine thing to tell a model and a strange thing to tell a
 * candidate.
 */
const VOICE_TONE_DESCRIPTIONS: Record<VoiceTone, string> = {
  direct_professional: 'professional and direct',
  conversational_professional: 'professional, but conversational',
  executive_concise: 'concise: the conclusion first, then the reason for it',
  technical_detailed: 'technical and detailed, without turning into documentation',
  custom: 'a register of your own, which none of the usual four describes',
};

export function voiceToneDescription(tone: VoiceTone): string {
  return VOICE_TONE_DESCRIPTIONS[tone];
}

/**
 * The voice profile at one moment.
 *
 * Small on purpose. A report carrying two whole profiles would be mostly the
 * candidate's own sentences printed twice; what a reader wants is the handful
 * of things that actually moved.
 */
export interface ProfileSnapshot {
  confidence: number;
  /** The same number on the ladder of spec §12, sent rather than derived here. */
  level: ReadinessLevel;
  sampleCount: number;
  tone: VoiceTone;
  /** The preferred answer length as `[min, max]`, in sentences. */
  preferredSentences: [number, number];
  /** `null` until something with usable timings has been captured. */
  pace: SpeechPace | null;
}

/**
 * What one training session came to — spec §7 step 9.
 *
 * Written once, when the session stops, and read back from the session's own
 * files afterwards. The numbers in a report opened next month are what was true
 * when it was written rather than what is true now, which is the whole reason
 * it is a document rather than a query.
 *
 * `usable` and `needsReview` overlap by design and do not partition
 * `questions`. One counts the answers the session learned something from; the
 * other counts the ones nobody has looked at yet, and an answer can easily be
 * both. Nothing here may render them as a split, or subtract them from
 * `questions` to invent a remainder.
 */
export interface TrainingReport {
  sessionId: string;
  mode: TrainingMode;
  startedAtMs: number;
  durationMs: number;
  /** Every question put to the candidate, answered or not. */
  questions: number;
  usable: number;
  needsReview: number;
  rejected: number;
  voiceSamplesAdded: number;
  evidenceEntriesAdded: number;
  /** Mean over the answers that arrived. `0` for a session with none. */
  averageAnswerMs: number;
  averageWords: number;
  strongest: CategoryReadiness[];
  weakest: CategoryReadiness[];
  profileBefore: ProfileSnapshot;
  profileAfter: ProfileSnapshot;
  /** What to train next: the training plan itself, not a second opinion on it. */
  nextActions: TrainingPlanItem[];
}

/** What the most recent sitting produced — spec §18, session metrics. */
export interface SessionMetrics {
  /** Which session these are about. `null` when nothing has ever been run. */
  sessionId: string | null;
  questionsAttempted: number;
  usableAnswers: number;
  rejectedAnswers: number;
  /**
   * The share of answers that waited for a person, `0..1`.
   *
   * `null` over a session with no answers in it: a rate over nothing is a
   * division by zero, and 0% would say every answer was filed automatically
   * when there were none to file.
   */
  reviewRate: number | null;
  averageAnswerMs: number | null;
  averageWords: number | null;
  pairingConfidence: number | null;
}

/** What the voice profile is made of — spec §18, voice metrics. */
export interface VoiceMetrics {
  totalSamples: number;
  approvedSamples: number;
  samplesPerCategory: VoiceCategoryCount[];
  profileConfidence: number;
  /** The same number on the ladder of spec §12. */
  profileLevel: ReadinessLevel;
  /** The preferred answer length as `[min, max]`, in sentences. */
  preferredAnswerLength: [number, number];
  directness: number;
  formality: number;
  technicalDensity: number;
  /**
   * Whether recent speech still matches the stored profile — spec §9.8.
   *
   * Always one of the four. A profile with nothing recent behind it reports
   * `insufficient_recent_data`, which is an answer rather than an absence —
   * the backend has no state for "not asked".
   */
  profileDrift: DriftState;
}

/**
 * What the machinery cost to run — spec §18, system metrics.
 *
 * Every timing is `null` until something has exercised that stage in this run
 * of the application. `storeFailures` is a count rather than a timing, so zero
 * there is a real answer: nothing failed.
 */
export interface SystemMetrics {
  pairingLatencyMs: number | null;
  harvestMs: number | null;
  analysisMs: number | null;
  rebuildMs: number | null;
  storeFailures: number;
  /** The share of read pairs where who spoke was not clear, `0..1`. */
  ambiguousSpeakerRate: number | null;
}

export interface TrainingMetrics {
  session: SessionMetrics;
  voice: VoiceMetrics;
  coverage: CategoryReadiness[];
  system: SystemMetrics;
}

/** One figure and what it is, for the two-column readouts spec §7 step 9 draws. */
export interface ReportFigure {
  label: string;
  value: string;
}

/** What the whole report is, said before any of the figures. */
export const REPORT_NOTE =
  'This is what the session did, not how you did. Nothing here is a mark, and there is nothing in it to pass or fail.';

/**
 * Why two of the figures do not add up, said where somebody would try to add
 * them.
 *
 * They overlap in the backend by design, and a reader who assumes otherwise
 * concludes the counter is broken. Saying it once is cheaper than an
 * arrangement that hides it.
 */
export const REPORT_OVERLAP_NOTE =
  'Those middle two are not a split of the questions and will not add up to them. One counts the answers something was learned from; the other counts the ones still waiting for you to look at. An answer is often both.';

/** What to say when the backend has no report to give. */
export const NO_REPORT_NOTE =
  'No training session has finished yet, so there is nothing to show here. A report is written when a session stops — run one and stop it, and this fills in.';

/** While the last one is being looked for. Not the same as there being none. */
export const REPORT_LOADING_NOTE = 'Looking for the last session that finished…';

/**
 * What a session that moved nothing should say.
 *
 * The one thing this screen must not do is show an unmoved number as though it
 * were progress. A session that taught nothing is an ordinary outcome — the
 * answers were short, or they looked like the ones already there — and it is
 * more useful said out loud than left for somebody to spot by comparing two
 * percentages that happen to match.
 */
export const NOTHING_LEARNED_NOTE =
  'Nothing about how you speak moved this time. Either nothing from this session was kept, or what was kept looked much like what was already there. That is an ordinary outcome and not a wasted evening.';

/** The heading over the subjects with the most behind them. */
export const REPORT_STRONGEST_HEADING = 'Where the most has been learned';

/** The heading over the subjects worth an evening. */
export const REPORT_WEAKEST_HEADING = 'What is worth training next';

/** The heading over what the session did to the voice profile. */
export const REPORT_PROFILE_HEADING = 'What this session taught your voice';

/** The heading over the planner's answer. */
export const REPORT_NEXT_HEADING = 'What to do next';

/**
 * That the next steps are the same plan, not a competing one.
 *
 * `nextActions` is the training plan run again with the session's answers in
 * it. Two recommenders would be two things to disagree, so there is one, and
 * the screen says so where somebody can see both cards.
 */
export const REPORT_NEXT_NOTE =
  'This is the same recommendation as “Today’s session” above, brought up to date with what you have just done. It is one plan rather than a second one.';

/** A plan with nothing left in it is a good outcome, and reads as one. */
export const REPORT_NOTHING_NEXT_NOTE =
  'There is nothing to recommend after this one — every subject has enough behind it. Come back after your next interview, or train a subject you know is coming up.';

/** What the numbers on the Diagnostics tab are for — spec §18's first line. */
export const METRICS_NOTE =
  'These are here to show whether this application is working, not to say anything about the person using it. They are counts of what it did and how long it took.';

/** A measurement nothing has taken. Never rendered as a number. */
export const NOT_MEASURED = 'Not measured yet';

/**
 * A system timing, or the plain statement that nothing measured it.
 *
 * `docs/BENCHMARKS.md`'s rule, at the one place it is visible: zero
 * milliseconds reads as instant, and an unmeasured stage rendered as `0 ms`
 * would be this panel inventing the best possible number for something that
 * never ran.
 */
export function describeMeasurement(ms: number | null): string {
  return ms === null ? NOT_MEASURED : `${Math.max(0, Math.round(ms))} ms`;
}

/** A share, or the plain statement that nothing measured it. The same rule. */
export function describeRate(rate: number | null): string {
  return rate === null ? NOT_MEASURED : `${confidencePercent(rate)}%`;
}

/** A count that was never taken, said the same way as a timing that was not. */
function describeCount(value: number | null): string {
  return value === null ? NOT_MEASURED : `${Math.max(0, Math.round(value))}`;
}

/**
 * The six figures of spec §7 step 9, in the order it lists them.
 *
 * Labels say what the person did rather than what the machinery did with it.
 * `rejected` is not among them: what somebody threw away is a number about the
 * system, and it sits with the rest of those on the Diagnostics tab.
 */
export function describeReportFigures(report: TrainingReport): ReportFigure[] {
  return [
    { label: 'Time spent', value: spokenDuration(report.durationMs) },
    { label: 'Questions put to you', value: `${report.questions}` },
    { label: 'Answers something was learned from', value: `${report.usable}` },
    { label: 'Answers waiting for you to look at', value: `${report.needsReview}` },
    { label: 'Examples of how you speak, added', value: `${report.voiceSamplesAdded}` },
    { label: 'Notes filed as things you know', value: `${report.evidenceEntriesAdded}` },
  ];
}

/**
 * How long the answers ran and how much was in them.
 *
 * `null` for a session nobody answered anything in: the backend reports the
 * mean over an empty list as zero, and "your answers ran about 0 seconds" is a
 * finding about a person rather than the absence of one.
 */
export function describeAnswerShape(report: TrainingReport): string | null {
  if (report.averageAnswerMs <= 0 && report.averageWords <= 0) return null;

  return `Your answers ran about ${spokenDuration(report.averageAnswerMs)} each and came to about ${report.averageWords} words.`;
}

/**
 * Which session this report is about, and roughly when it was.
 *
 * `nowMs` is passed in rather than read, so what the line says can be asserted
 * rather than depend on the clock a test happens to run on.
 */
export function describeReportWhen(report: TrainingReport, nowMs: number): string {
  return `${trainingModeLabel(report.mode)}, ${relativeDay(report.startedAtMs, nowMs)}.`;
}

/** One past session, as the picker lists it. */
export function describeSessionChoice(session: TrainingSessionRef, nowMs: number): string {
  return `${trainingModeLabel(session.mode)}, ${relativeDay(session.startedAtMs, nowMs)}`;
}

/** When something happened, in words rather than a date. */
function relativeDay(atMs: number, nowMs: number): string {
  const days = Math.floor((nowMs - atMs) / 86_400_000);
  if (days <= 0) return 'today';
  if (days === 1) return 'yesterday';
  if (days < 30) return `${days} days ago`;

  const months = Math.max(1, Math.round(days / 30));
  return `about ${months} month${months === 1 ? '' : 's'} ago`;
}

/**
 * Where one subject stands, on one line — spec §7 step 9's two lists.
 *
 * The rung and the percentage together, never the percentage alone: §12 asks
 * for readiness somebody can read, and "Leadership 41%" on its own is the
 * sentence that gets taken as a mark.
 */
export function describeReportStanding(entry: CategoryReadiness): string {
  return `${voiceCategoryLabel(entry.category)} — ${readinessLevelLabel(entry.level)}, ${readinessPercent(entry.readiness)}% learned.`;
}

/**
 * What this session actually changed about the voice profile.
 *
 * The interesting sentence is not "confidence 78%" — that number is on screen
 * either way, and on its own it says nothing about whether the last twenty
 * minutes were worth anything. What moved is: how many more examples there are,
 * whether the rung changed, whether the way you come across changed, whether
 * the typical answer got longer or shorter, and whether the pace shifted.
 *
 * A session that moved none of them says so plainly. That is the whole reason
 * this is a list of what changed rather than a printout of what is true.
 */
export function describeProfileChange(before: ProfileSnapshot, after: ProfileSnapshot): string[] {
  const lines: string[] = [];

  const added = Math.max(0, after.sampleCount - before.sampleCount);
  if (added > 0) {
    lines.push(
      added === 1
        ? 'One more answer is being kept as an example of how you speak.'
        : `${added} more answers are being kept as examples of how you speak.`,
    );
  }

  const from = READINESS_LEVELS.indexOf(before.level);
  const to = READINESS_LEVELS.indexOf(after.level);
  if (to > from) {
    lines.push(
      `How much of how you speak has been learned moved from ${readinessLevelLabel(before.level)} to ${readinessLevelLabel(after.level)}.`,
    );
  } else if (to < from) {
    // Backwards is unusual and always has a cause somebody can act on, so it is
    // said out loud rather than quietly left off the list.
    lines.push(
      `How much of how you speak has been learned now reads ${readinessLevelLabel(after.level)}, where it read ${readinessLevelLabel(before.level)} before. Removing examples does that, and so does a run of answers unlike the ones already there.`,
    );
  }

  if (before.tone !== after.tone) {
    lines.push(
      `You now come across as ${voiceToneDescription(after.tone)}, where before this you came across as ${voiceToneDescription(before.tone)}.`,
    );
  }

  const length = describeSentenceChange(before.preferredSentences, after.preferredSentences);
  if (length !== null) lines.push(length);

  const pace = describePaceChange(before.pace, after.pace);
  if (pace !== null) lines.push(pace);

  return lines.length === 0 ? [NOTHING_LEARNED_NOTE] : lines;
}

/** Whether the typical answer got longer or shorter, and what it is now. */
function describeSentenceChange(
  before: readonly [number, number],
  after: readonly [number, number],
): string | null {
  if (before[0] === after[0] && before[1] === after[1]) return null;

  return `Your typical answer now reads as ${sentenceRange(after)}, where before this it read as ${sentenceRange(before)}.`;
}

function sentenceRange(range: readonly [number, number]): string {
  const [min, max] = range;
  return min === max ? `${min} sentence${min === 1 ? '' : 's'}` : `${min}–${max} sentences`;
}

/**
 * Whether the pace moved, and whether it had ever been measured before.
 *
 * A pace built from nothing is four zeroes, so a profile that has never been
 * timed reports `null` rather than a standstill — and the first measurement is
 * itself news worth putting on this list.
 */
function describePaceChange(before: SpeechPace | null, after: SpeechPace | null): string | null {
  if (after === null || after.samples <= 0) return null;

  const now = Math.round(after.wordsPerMinute);
  if (before === null || before.samples <= 0) {
    return `How fast you speak was measured for the first time: about ${now} words a minute.`;
  }

  const was = Math.round(before.wordsPerMinute);
  if (was === now) return null;

  return `You spoke at about ${now} words a minute, where this had you at about ${was} before.`;
}

/** The last sitting, as figures. Spec §18's session list, in its own words. */
export function describeSessionMetrics(metrics: SessionMetrics): ReportFigure[] {
  return [
    { label: 'Questions attempted', value: `${metrics.questionsAttempted}` },
    { label: 'Usable answers', value: `${metrics.usableAnswers}` },
    { label: 'Rejected answers', value: `${metrics.rejectedAnswers}` },
    { label: 'Review rate', value: describeRate(metrics.reviewRate) },
    {
      label: 'Average answer duration',
      value:
        metrics.averageAnswerMs === null ? NOT_MEASURED : spokenDuration(metrics.averageAnswerMs),
    },
    { label: 'Average word count', value: describeCount(metrics.averageWords) },
    { label: 'Pairing confidence', value: describeRate(metrics.pairingConfidence) },
  ];
}

/**
 * What the profile is made of. Spec §18's voice list, drift included.
 *
 * Drift is last and is a name rather than a number, because there is no scale
 * it sits on: the four states are not more and less of one thing, and
 * `insufficient_recent_data` is not a low score.
 */
export function describeVoiceMetrics(metrics: VoiceMetrics): ReportFigure[] {
  return [
    { label: 'Voice samples', value: `${metrics.totalSamples}` },
    { label: 'Approved samples', value: `${metrics.approvedSamples}` },
    {
      label: 'Profile confidence',
      value: `${confidencePercent(metrics.profileConfidence)}% (${readinessLevelLabel(metrics.profileLevel)})`,
    },
    { label: 'Preferred answer length', value: sentenceRange(metrics.preferredAnswerLength) },
    { label: 'Directness', value: `${confidencePercent(metrics.directness)}%` },
    { label: 'Formality', value: `${confidencePercent(metrics.formality)}%` },
    { label: 'Technical density', value: `${confidencePercent(metrics.technicalDensity)}%` },
    { label: 'Profile drift', value: driftStateLabel(metrics.profileDrift) },
  ];
}

/**
 * What the machinery cost. Every timing here can be absent, and reads as absent.
 *
 * The store-failure count is the one that is a real zero: nothing failed is an
 * answer, where "nothing timed the rebuild" is not a duration.
 */
export function describeSystemMetrics(metrics: SystemMetrics): ReportFigure[] {
  return [
    { label: 'Pairing latency', value: describeMeasurement(metrics.pairingLatencyMs) },
    { label: 'Harvest duration', value: describeMeasurement(metrics.harvestMs) },
    { label: 'Pair analysis', value: describeMeasurement(metrics.analysisMs) },
    { label: 'Profile rebuild', value: describeMeasurement(metrics.rebuildMs) },
    { label: 'Training-store failures', value: `${metrics.storeFailures}` },
    { label: 'Ambiguous-speaker rate', value: describeRate(metrics.ambiguousSpeakerRate) },
  ];
}

/** How the subjects stand, for the one line above the coverage list. */
export function describeCoverage(coverage: readonly CategoryReadiness[]): string {
  if (coverage.length === 0) return 'Nothing has been measured yet.';

  const stale = coverage.filter((entry) => entry.stale).length;
  const thin = coverage.filter((entry) => entry.shortfall !== null).length;

  return `${coverage.length} subjects measured, ${thin} with something missing, ${stale} not added to for a while.`;
}


// ---------------------------------------------------------------------------
// Drills, the simulation, and the answer-improvement loop
// ---------------------------------------------------------------------------
//
// Spec §9.3 to §9.6, §4.3 and §4.7. Three surfaces that share one problem: they
// are the ones that ask somebody to do the same thing again, differently, and
// an application that asks for that has to be unmistakable about why.
//
// A drill is one question worked over several times. Concision teaches how the
// same person sounds at twenty seconds and at ninety; depth teaches control
// over technical detail without the voice underneath it changing; challenge
// records how somebody speaks when the interview stops going to plan. Spec §9.4
// is explicit that the last of those is not psychological scoring, and none of
// the sentences below may read as though it were.
//
// The improvement loop is the one that has to say the quiet part out loud. Spec
// §8: the loop must never be closed with untouched wording this application
// produced, or it trains itself to sound more like itself. That rule is kept in
// the backend, and it is written here where the person doing the rewriting can
// read it.

/**
 * The three drills.
 *
 * What changes between the answers is the exercise: the length in a concision
 * drill, who is listening in a depth drill, and what the interviewer does in a
 * challenge drill.
 */
export type DrillKind = 'concision' | 'depth' | 'challenge';

/** Who the answer is being explained to — spec §9.6's three, in its order. */
export type DrillAudience = 'recruiter' | 'senior_engineer' | 'architect';

/** What makes it less scripted — spec §9.4's six, in its order. */
export type DrillPressure =
  | 'interruption'
  | 'skepticism'
  | 'conflicting_requirement'
  | 'more_detail'
  | 'shorter'
  | 'concrete_example';

/**
 * What one answer of a drill measured.
 *
 * The same rule as every calibration reading: descriptive, and never a verdict
 * on the person. `withinLimit` is the one that could be misread — it says
 * whether the answer fitted the shape it was aiming at, which is a measurement
 * of how much room the answer wanted and not a mark against anybody.
 */
export interface DrillResult {
  /** Which answer of the run this was. Counts from zero, as `DrillStep` does. */
  step: number;
  durationMs: number;
  words: number;
  /** `null` where there was no shape to aim at, which is every drill but concision. */
  withinLimit: boolean | null;
  wordsPerMinute: number;
  /** The share of it that was technical vocabulary, `0..1`. */
  technicalDensity: number;
}

/**
 * Where a drill is.
 *
 * `index` counts from zero and `total` is how many answers this run asks for.
 * Re-read on mount rather than remembered, for the reason `CalibrationStep` is:
 * tab panels in this application unmount and a session outlives them.
 */
export interface DrillStep {
  index: number;
  total: number;
  kind: DrillKind;
  question: string;
  /** The shape to aim at, in seconds. Concision only. */
  seconds: number | null;
  /** Who this one is being explained to. Depth only. */
  audience: DrillAudience | null;
  /** What the interviewer is doing this time. Challenge only. */
  pressure: DrillPressure | null;
  /** What the answer before this one measured. `null` on the first. */
  previous: DrillResult | null;
}

/**
 * One answer the drill asked for, whether or not it was given.
 *
 * The plan rather than the answer: it exists from the moment the run starts,
 * so a run somebody abandoned still says what it was going to ask.
 */
export interface DrillStepPlan {
  index: number;
  /** Empty for a challenge nobody reached — its wording is written on demand. */
  question: string;
  seconds: number | null;
  audience: DrillAudience | null;
  pressure: DrillPressure | null;
}

/**
 * What a whole drill came to.
 *
 * Here for the reason `CalibrationSummary` is: a step carries the measurement
 * of the answer before it, so the last answer of a run has no step to travel
 * on. Without this the comparison a concision drill exists for would always be
 * one answer short of the three it is about.
 */
export interface DrillSummary {
  sessionId: string;
  kind: DrillKind;
  /** The subject the drill was worked through on. */
  question: string;
  /** Every answer the run asked for, in order. */
  steps: DrillStepPlan[];
  /** One entry per answer that produced anything. `step` says which plan. */
  results: DrillResult[];
}

/**
 * The difference between the wording on file and the wording the candidate
 * would actually have used — spec §4.7, and the material spec §8 needs.
 *
 * Measured deterministically rather than by asking a model what it makes of the
 * rewrite (`phases.md` D8). The word counts and the ratio are in units this
 * renderer can name, so they are printed. The five `…Change` readings are
 * signed figures on scales it cannot name, so they are described by direction
 * and size and never printed as numbers: a confident number in the wrong unit
 * is worse than no number at all.
 */
export interface StyleDelta {
  pairId: string;
  generatedWords: number;
  spokenWords: number;
  /** Theirs against the wording on file. `0.66` is two thirds the length. */
  lengthRatio: number;
  sentenceLengthChange: number;
  directnessChange: number;
  formalityChange: number;
  technicalDensityChange: number;
  /** Whether their version opens on something else. */
  openingChanged: boolean;
  hedgingChange: number;
  keptPhrases: string[];
  droppedPhrases: string[];
}

/** The three drills, in the order they are offered. */
export const DRILL_KINDS: readonly DrillKind[] = ['concision', 'depth', 'challenge'];

/**
 * What each drill is called.
 *
 * Named for the shape of the exercise rather than for the quality it is meant
 * to produce: "the same answer, three lengths" says what will happen in the
 * next ten minutes, where "concision training" says how somebody is expected to
 * come out of it.
 */
const DRILL_KIND_LABELS: Record<DrillKind, string> = {
  concision: 'The same answer, three lengths',
  depth: 'The same answer, three listeners',
  challenge: 'The same answer, with somebody pushing back',
};

export function drillKindLabel(kind: DrillKind): string {
  return DRILL_KIND_LABELS[kind];
}

/**
 * What each drill is for — spec §9.4, §9.5 and §9.6, in the candidate's words.
 *
 * Each says what will be asked and what the exercise gets out of it, because
 * being asked the same question three times is annoying if the reason for it is
 * not obvious, and interesting the moment it is.
 */
const DRILL_KIND_HINTS: Record<DrillKind, string> = {
  concision:
    'One question, answered three times: in about twenty seconds, then forty-five, then ' +
    'ninety. It is not a race. The point is that the short version and the long version are ' +
    'both yours, so an answer written for you at either length still sounds like you.',
  depth:
    'One question, explained three times over — to a recruiter, then to a senior engineer, ' +
    'then to an architect. What moves between them is how much you assume the other person ' +
    'already knows. Your voice is meant to stay exactly where it is; the technical detail is ' +
    'the only thing being turned up.',
  challenge:
    'One question, with an interviewer who does not simply take the answer: interrupting, ' +
    'doubting it, changing the requirement half way through, asking for it shorter. It is ' +
    'here to learn how you speak when an interview stops going to plan.',
};

export function drillKindHint(kind: DrillKind): string {
  return DRILL_KIND_HINTS[kind];
}

/** The three listeners of spec §9.6, least technical first. */
export const DRILL_AUDIENCES: readonly DrillAudience[] = [
  'recruiter',
  'senior_engineer',
  'architect',
];

/** Spec §9.6's own three instructions, which are already the right words. */
const DRILL_AUDIENCE_LABELS: Record<DrillAudience, string> = {
  recruiter: 'Explain it to a recruiter.',
  senior_engineer: 'Explain it to a senior engineer.',
  architect: 'Explain it to an architect.',
};

export function drillAudienceLabel(audience: DrillAudience): string {
  return DRILL_AUDIENCE_LABELS[audience];
}

/**
 * What actually changes between the three.
 *
 * Without this the exercise is three identical instructions with a different
 * noun in them. What moves is what may be assumed, so each of these says what
 * this listener already has, and what they will want instead.
 */
const DRILL_AUDIENCE_HINTS: Record<DrillAudience, string> = {
  recruiter:
    'Somebody who knows the role and not the technology. Say what it was for and what changed ' +
    'because of it, and leave the mechanism out — no tool names, and no numbers that would ' +
    'need explaining before they meant anything.',
  senior_engineer:
    'Somebody who could have built it themselves. You can name the technology and skip the ' +
    'background. What they are listening for is how it actually worked, and why you did it ' +
    'that way rather than the obvious way.',
  architect:
    'Somebody who will go straight to what it cost. The mechanism can be assumed. What earns ' +
    'its place here is the trade-off, what you ruled out and why, and where it would come ' +
    'apart under twice the load.',
};

export function drillAudienceHint(audience: DrillAudience): string {
  return DRILL_AUDIENCE_HINTS[audience];
}

/** The six of spec §9.4, in the order the specification lists them. */
export const DRILL_PRESSURES: readonly DrillPressure[] = [
  'interruption',
  'skepticism',
  'conflicting_requirement',
  'more_detail',
  'shorter',
  'concrete_example',
];

/** What is happening this time, short enough for the line above the question. */
const DRILL_PRESSURE_LABELS: Record<DrillPressure, string> = {
  interruption: 'You get cut off part way',
  skepticism: 'The answer is not taken at face value',
  conflicting_requirement: 'The requirement changes under you',
  more_detail: 'You are asked to go further',
  shorter: 'You are asked to keep it short',
  concrete_example: 'You are asked for a real example',
};

export function drillPressureLabel(pressure: DrillPressure): string {
  return DRILL_PRESSURE_LABELS[pressure];
}

/**
 * What to do about it, said the way an interviewer would.
 *
 * The most delicate copy in the training surface. A challenge drill has to feel
 * like a real interviewer pushing back, and it must never read as this
 * application forming an opinion about the person answering. So each of these
 * describes what the interviewer is doing and what there is to do about it, and
 * none of them says anything about how it is going.
 */
const DRILL_PRESSURE_INSTRUCTIONS: Record<DrillPressure, string> = {
  interruption:
    'You are going to be cut off part way through this one. Pick it up wherever you were and ' +
    'carry on — an interviewer who interrupts has usually heard something they want more of.',
  skepticism:
    'This one is not taken at face value. Expect “are you sure that would hold?”. Say what you ' +
    'know and how you know it, and say so plainly where you do not.',
  conflicting_requirement:
    'Half way through, the requirement changes into one that argues with what you have just ' +
    'said. Answer the new one without having to pretend the first answer was never given.',
  more_detail:
    'The answer lands and the follow-up asks for more of it. Go one level down: the mechanism, ' +
    'the numbers, the part you would normally leave out for time.',
  shorter:
    'You are asked for the short version. Say the same thing in a couple of sentences and ' +
    'stop — what you leave out when you have to is the interesting part.',
  concrete_example:
    'You are asked for something that actually happened. One project, what you did in it, and ' +
    'how it turned out.',
};

export function drillPressureInstruction(pressure: DrillPressure): string {
  return DRILL_PRESSURE_INSTRUCTIONS[pressure];
}

/**
 * What a challenge drill is and is not — spec §9.4's own last line.
 *
 * On the screen rather than in the specification, because somebody being
 * interrupted and doubted by a machine is entitled to know what it is for
 * before it starts rather than after it has annoyed them.
 */
export const CHALLENGE_NOTE =
  'None of this is a judgement about how you hold up. Interviews stop going to plan, and this ' +
  'is here so that how you speak when one does is learned too. Nothing about you is being ' +
  'rated — only how you put things is being recorded.';

/**
 * What the twenty, forty-five and ninety seconds are.
 *
 * A shape to aim at. `withinLimit: false` says the answer wanted more room than
 * the shape allowed, which is a fact about the answer and not a mark against
 * the person who gave it — and the sentence saying so belongs on the screen
 * before the first one is timed rather than after.
 */
export const CONCISION_NOTE =
  'These are shapes to aim at, not deadlines. Going past one says how much room the answer ' +
  'wants, which is worth knowing on its own. There is nothing here to fail by running over.';

/** What the three listeners are for, said once above the run. */
export const DEPTH_NOTE =
  'The same answer each time, pitched at somebody different. Your voice is not supposed to ' +
  'change between them — only how much you take as read.';

const CONCISION_SHAPES: Record<number, string> = {
  20: 'About twenty seconds — the version you give when the answer is on the way to the next question.',
  45: 'About forty-five seconds — the answer with the reasoning in it, not only the conclusion.',
  90: 'About a minute and a half — the whole thing, the way you would tell it to somebody who asked you to take your time.',
};

/** The shape this answer is aiming at, in words rather than as a countdown. */
export function drillShape(seconds: number): string {
  return CONCISION_SHAPES[seconds] ?? `About ${seconds} seconds.`;
}

/** Where in the run this is: `Answer 2 of 3`. `index` counts from zero. */
export function drillProgress(step: DrillStep): string {
  const position = Math.max(1, step.index + 1);
  return `Answer ${position} of ${Math.max(step.total, position)}`;
}

/**
 * The one line that says what is different about this answer.
 *
 * Every drill constrains the same question in its own way, and the constraint
 * is the exercise — so it is stated plainly above the question rather than left
 * to be inferred from a pill in the corner.
 */
export function drillConstraint(step: DrillStep): string {
  if (step.kind === 'concision' && step.seconds !== null) return drillShape(step.seconds);
  if (step.kind === 'depth' && step.audience !== null) return drillAudienceLabel(step.audience);
  if (step.kind === 'challenge' && step.pressure !== null) {
    return drillPressureInstruction(step.pressure);
  }
  return 'Answer it in your own words, and take as long as it takes.';
}

/** The paragraph under that line: what this listener wants, or what the shape is. */
export function drillConstraintDetail(step: DrillStep): string {
  if (step.kind === 'depth' && step.audience !== null) return drillAudienceHint(step.audience);
  if (step.kind === 'challenge') return CHALLENGE_NOTE;
  return CONCISION_NOTE;
}

/** How much of an answer was technical vocabulary, as a share of a hundred words. */
export function describeTechnicalDensity(density: number): string {
  const share = Math.round(Math.min(Math.max(density, 0), 1) * 100);
  if (share <= 0) return 'There was no technical vocabulary in that one.';
  return `About ${share} words in every hundred were technical ones.`;
}

/**
 * Whether it fitted the shape, said as information.
 *
 * `null` where nothing was being aimed at. The `false` sentence is the one that
 * matters: it names the measurement and then says what it is not, because a
 * "no" underneath a timer reads as a failure unless something on the screen
 * says otherwise.
 */
export function describeWithinLimit(result: DrillResult): string | null {
  if (result.withinLimit === null) return null;
  return result.withinLimit
    ? 'That one came in inside the shape you were aiming at.'
    : 'That one ran past the shape you were aiming at. That is how much room the answer wanted, and nothing more than that.';
}

/** What the answer before this one measured, in sentences a person can read. */
export function describeDrillResult(result: DrillResult, kind: DrillKind): string[] {
  const lines = [
    `That one took ${spokenDuration(result.durationMs)} and came to ${result.words} ${result.words === 1 ? 'word' : 'words'}.`,
    `You spoke at about ${Math.round(result.wordsPerMinute)} words a minute.`,
    describeTechnicalDensity(result.technicalDensity),
  ];

  const limit = kind === 'concision' ? describeWithinLimit(result) : null;
  if (limit !== null) lines.push(limit);

  return lines;
}

/** One measured answer, on the list that puts the run side by side. */
export function describeDrillAnswer(result: DrillResult): string {
  const words = `${result.words} ${result.words === 1 ? 'word' : 'words'}`;
  return `${spokenDuration(result.durationMs)} · ${words} · about ${Math.round(result.wordsPerMinute)} words a minute`;
}

/** `3.2 times`, `twice`, without the pointless `2.0`. */
function roughMultiple(value: number): string {
  const rounded = Math.round(value * 10) / 10;
  if (rounded === 2) return 'twice';
  if (rounded === 3) return 'three times';
  return `about ${Number.isInteger(rounded) ? rounded.toString() : rounded.toFixed(1)} times`;
}

/** Why all three are worth having, said at the end where it has been earned. */
export const CONCISION_CLOSING =
  'Each of these is you at a different length. That is what the exercise is for: an answer ' +
  'written for you at any of them should still sound like the same person.';

/**
 * The three lengths against each other — the interesting part of spec §9.5.
 *
 * One answer at a time teaches nothing here: what a concision drill is for is
 * the comparison, so it is drawn once at the end with all of them on the screen
 * together. Comparative and never competitive — none of these lines says that
 * one of the three was the good one.
 */
export function describeConcisionComparison(results: readonly DrillResult[]): string[] {
  if (results.length < 2) {
    return [
      'There is only one measured answer here so far, so there is nothing to set it against yet.',
    ];
  }

  const byLength = [...results].sort((left, right) => left.words - right.words);
  const shortest = byLength[0];
  const longest = byLength[byLength.length - 1];
  if (shortest === undefined || longest === undefined) return [];

  const lines = [
    shortest.words > 0
      ? `The shortest came to ${shortest.words} words and the longest to ${longest.words} — ${roughMultiple(longest.words / shortest.words)} as much.`
      : `The longest came to ${longest.words} words.`,
  ];

  const paceGap = Math.abs(longest.wordsPerMinute - shortest.wordsPerMinute);
  lines.push(
    paceGap < 10
      ? `Your pace held steady across them, at about ${Math.round((longest.wordsPerMinute + shortest.wordsPerMinute) / 2)} words a minute.`
      : `You spoke at about ${Math.round(shortest.wordsPerMinute)} words a minute in the shortest and about ${Math.round(longest.wordsPerMinute)} in the longest.`,
  );

  const densityGap = longest.technicalDensity - shortest.technicalDensity;
  lines.push(
    Math.abs(densityGap) < 0.02
      ? 'The amount of technical vocabulary hardly moved between them.'
      : densityGap > 0
        ? 'There was more technical vocabulary in the longer one — the extra room went on detail rather than on more of the same.'
        : 'There was more technical vocabulary in the shorter one, and the longer one spent its room on context.',
  );

  lines.push(CONCISION_CLOSING);
  return lines;
}

/**
 * When the run measured fewer answers than it asked for.
 *
 * Each step carries the measurement of the one before it, so the last answer's
 * reading arrives only if the session is still there to hand it over. Rather
 * than leave a gap in the comparison with no explanation, the gap is named —
 * and it is a missing timing, not a missing answer.
 */
export function describeDrillMeasurements(measured: number, total: number): string | null {
  if (total <= 0 || measured >= total) return null;
  const missing = total - measured;
  const answers = missing === 1 ? 'One answer' : `${missing} answers`;
  const have = missing === 1 ? 'has' : 'have';
  return `${answers} of the ${total} ${have} no measurement beside ${missing === 1 ? 'it' : 'them'}. Every answer is in the list below to be looked at; it is only the timing that did not arrive.`;
}

/**
 * What a simulation is, before anybody starts one — spec §4.3.
 *
 * The mode that behaves least like the rest of this application, so the
 * difference is stated before it starts rather than discovered when the second
 * question arrives while somebody is still thinking about the first.
 */
export const SIMULATION_NOTE =
  'A simulation runs like an interview rather than like a lesson. It is the closest thing here ' +
  'to the real conversation, which is also what makes it the least comfortable one to start.';

/** The three things that are actually different, as a list somebody can scan. */
export const SIMULATION_DIFFERENCES: readonly string[] = [
  'It does not pause between questions. The next one comes as soon as you have finished the last.',
  'It follows up on what you actually said, so the second question is usually about your first answer rather than about a new subject.',
  'You look at the answers at the end rather than one at a time. Nothing is kept until you do.',
];

/** Said when the question on screen follows one this panel no longer holds. */
export const FOLLOWS_SOMETHING_EARLIER = 'This one follows on from something you said earlier.';

/**
 * What this question follows.
 *
 * A follow-up that does not say what it follows is just a question with a
 * strange amount of context in it. Where the earlier question is still known it
 * is quoted; where it is not, the honest short version is used rather than a
 * guess at which one it was.
 */
export function describeFollowUp(earlier: string | null): string {
  if (earlier === null) return FOLLOWS_SOMETHING_EARLIER;
  return `This one follows on from your answer to: ${earlier}`;
}

/** Where the answers went, said at the point somebody stops a simulation. */
export const SIMULATION_REVIEW_NOTE =
  'Every answer from this interview is waiting under Captured pairs below. None of it has been ' +
  'kept yet — that happens when you have looked at it.';

// --- the answer-improvement loop --------------------------------------------
//
// Spec §4.7 and §8. The opposite motion to "sounds like me": rather than
// agreeing that a piece of wording sounded like you, you say how you would
// actually have put it, and the difference between the two is what teaches.

/** What this screen is for, said once at the top of it. */
export const IMPROVEMENT_NOTE =
  'Take an answer that is already on file, then give the version you would actually say. ' +
  'Nothing is marked and neither version wins. The two are compared because the difference ' +
  'between them — the length, where it starts, the words you keep — is the part worth learning.';

/**
 * Spec §8, in front of the person it protects.
 *
 * The single most important safety property in the training system: the loop is
 * never closed with wording this application produced and nobody touched, or it
 * would train itself to sound more like itself with every pass. It is enforced
 * in the backend, and it is written here because somebody being asked to rewrite
 * an answer is entitled to know why they are being asked.
 */
export const OWN_WORDS_NOTE =
  'Wording this application produced never teaches it anything on its own. Only what you write ' +
  'or say yourself does. Without that rule it would keep learning from its own sentences and ' +
  'end up sounding like itself rather than like you.';

/** The label over the box. A question, because it is one. */
export const IMPROVEMENT_PROMPT = 'How would you have put it?';

/** When there is nothing on file to rewrite yet. */
export const IMPROVEMENT_EMPTY =
  'There is nothing on file to rewrite yet. Answer a question in training, or run a session ' +
  'through a real interview, and the answers will be here to rewrite.';

/**
 * The wording a rewrite is measured against.
 *
 * What was captured, before anybody edited it. Not the answer as it stands: an
 * answer that has already been corrected once would otherwise be compared
 * against the correction, which measures the last edit rather than the whole
 * difference between what was proposed and what the candidate would say. The
 * backend compares against exactly this, so the screen has to show exactly
 * this — a comparison of one thing against a different thing on the screen is
 * the worst kind of wrong.
 */
export function wordingOnFile(pair: ReviewedPair): string {
  return pair.originalAnswer.trim().length > 0 ? pair.originalAnswer : pair.answer;
}

/**
 * One answer on the picker.
 *
 * The question it answered, cut to a length that fits a dropdown, and how long
 * the answer was — which is the thing somebody is choosing on when two of them
 * were asked much the same question.
 */
export function describeImprovementChoice(pair: ReviewedPair): string {
  const counted =
    pair.wordCount > 0
      ? pair.wordCount
      : wordingOnFile(pair).trim().split(/\s+/).filter(Boolean).length;
  const asked = pair.question.trim();
  const shortened = asked.length > 68 ? `${asked.slice(0, 67).trimEnd()}…` : asked;
  return `${shortened} · ${counted} ${counted === 1 ? 'word' : 'words'}`;
}

/** The two halves of the microphone button. */
export const SPEAK_YOUR_VERSION = 'Say it instead';
export const STOP_SPEAKING = 'Stop listening';

/** What speaking it does, which is not the same as it being sent anywhere. */
export const SPEAKING_NOTE =
  'What your microphone hears goes into the box, and you can correct it there before anything ' +
  'is compared. Nothing leaves this screen until you press Compare.';

export const COMPARE_LABEL = 'Compare the two';

/**
 * What happens when the wording comes back exactly as it went out — spec §8.
 *
 * The trap, named on the screen at the moment somebody could walk into it. The
 * comparison is still allowed, because a difference of nothing is an honest
 * measurement; what is not allowed is the profile learning from it. Somebody
 * who pastes an answer back unchanged should be told that before they wonder
 * why their voice never moved.
 */
export const UNCHANGED_NOTE =
  'That is the wording as it stands, word for word. You can still compare it — a difference of ' +
  'nothing is an honest measurement — but nothing will be learned from it. Wording nobody ' +
  'changed would only teach this application what it already sounds like.';

/** What becomes of each of the two versions afterwards. */
export const IMPROVEMENT_OUTCOME =
  'Your version is the one that teaches. The wording on file is kept beside it as the thing it ' +
  'was compared against, and on its own it teaches nothing.';

/** When the two came out much the same, which is a result rather than a failure. */
export const NOTHING_ELSE_MOVED =
  'Nothing else moved much. The sentence lengths, how formal it was and how much technical ' +
  'vocabulary it carried all came out about the same.';

/**
 * How far one of the unnamed scales moved.
 *
 * `directnessChange` and the three beside it are signed readings, and this
 * renderer has no unit for them. So they are read as size and direction only,
 * and anything under a twentieth is treated as the same wording twice rather
 * than as a difference worth a sentence.
 */
type ChangeSize = 'none' | 'slight' | 'clear' | 'large';

function changeSize(value: number): ChangeSize {
  const size = Math.abs(value);
  if (size < 0.05) return 'none';
  if (size < 0.15) return 'slight';
  if (size < 0.35) return 'clear';
  return 'large';
}

const CHANGE_DEGREES: Record<ChangeSize, string> = {
  none: '',
  slight: 'slightly',
  clear: 'noticeably',
  large: 'far',
};

/**
 * Theirs against what was on file, in words rather than as a percentage.
 *
 * "About two thirds the length" is something somebody can hold in their head
 * walking into an interview. "0.66" is not.
 */
export function lengthComparison(ratio: number): string {
  if (ratio <= 0) return 'nothing at all beside it';
  if (ratio <= 0.4) return 'about a third the length';
  if (ratio <= 0.6) return 'about half the length';
  if (ratio <= 0.78) return 'about two thirds the length';
  if (ratio < 0.9) return 'a little shorter';
  if (ratio <= 1.1) return 'about the same length';
  if (ratio <= 1.35) return 'a little longer';
  if (ratio <= 1.75) return 'about half as long again';
  if (ratio <= 2.5) return 'about twice the length';
  return 'a good deal longer';
}

/**
 * Sentence length, read as words per sentence.
 *
 * The one `…Change` figure with a unit worth guessing at, because the two word
 * counts beside it are in words. Under one word either way is noise, so it says
 * nothing at all rather than dressing a rounding difference up as a habit.
 */
function describeSentenceLength(change: number): string | null {
  if (Math.abs(change) < 1) return null;
  const size = Math.abs(change) < 4 ? 'a little' : 'a good deal';
  return change < 0
    ? `Your sentences were ${size} shorter than the ones on file.`
    : `Your sentences ran ${size} longer than the ones on file.`;
}

function describeDirectness(change: number): string | null {
  const degree = CHANGE_DEGREES[changeSize(change)];
  if (degree === '') return null;
  return change > 0
    ? `You came to the point ${degree} sooner than it did.`
    : `You took ${degree} longer to reach the point than it did.`;
}

function describeFormality(change: number): string | null {
  const degree = CHANGE_DEGREES[changeSize(change)];
  if (degree === '') return null;
  return change > 0
    ? `Yours was ${degree} more formal than the wording on file.`
    : `Yours was ${degree} plainer than the wording on file.`;
}

function describeDensityChange(change: number): string | null {
  const degree = CHANGE_DEGREES[changeSize(change)];
  if (degree === '') return null;
  return change > 0
    ? `There was ${degree} more technical vocabulary in yours.`
    : `There was ${degree} less technical vocabulary in yours.`;
}

function describeHedging(change: number): string | null {
  const degree = CHANGE_DEGREES[changeSize(change)];
  if (degree === '') return null;
  return change > 0
    ? `There were ${degree} more qualifiers in yours — the “probably”s and the “I think”s.`
    : `There were ${degree} fewer qualifiers in yours — the “probably”s and the “I think”s.`;
}

/**
 * The difference, in plain words — spec §4.7.
 *
 * Length and the opening first, because they are what somebody can actually do
 * something about on the day. Then whichever of the measured scales moved,
 * described by direction and size. Nothing here is an instruction: it says what
 * the two versions did differently and leaves the conclusion to the person who
 * wrote one of them.
 */
export function describeStyleDelta(delta: StyleDelta): string[] {
  const lines = [
    `Yours came to ${delta.spokenWords} ${delta.spokenWords === 1 ? 'word' : 'words'} against ${delta.generatedWords} on file — ${lengthComparison(delta.lengthRatio)}.`,
    delta.openingChanged
      ? 'You opened it differently. Where an answer starts is most of how it lands, so that is the difference worth looking at first.'
      : 'You opened it the same way it did.',
  ];

  const moved = [
    describeSentenceLength(delta.sentenceLengthChange),
    describeDirectness(delta.directnessChange),
    describeFormality(delta.formalityChange),
    describeDensityChange(delta.technicalDensityChange),
    describeHedging(delta.hedgingChange),
  ].filter((line): line is string => line !== null);

  if (moved.length === 0) return [...lines, NOTHING_ELSE_MOVED];
  return [...lines, ...moved];
}

function leadingChange(delta: StyleDelta): string | null {
  if (changeSize(delta.directnessChange) !== 'none') {
    return delta.directnessChange > 0
      ? 'came to the point sooner'
      : 'took longer to get to the point';
  }
  if (changeSize(delta.hedgingChange) !== 'none') {
    return delta.hedgingChange > 0 ? 'used more qualifiers' : 'used fewer qualifiers';
  }
  if (changeSize(delta.formalityChange) !== 'none') {
    return delta.formalityChange > 0 ? 'said it more formally' : 'said it more plainly';
  }
  if (changeSize(delta.technicalDensityChange) !== 'none') {
    return delta.technicalDensityChange > 0
      ? 'carried more technical vocabulary'
      : 'carried less technical vocabulary';
  }
  if (Math.abs(delta.sentenceLengthChange) >= 1) {
    return delta.sentenceLengthChange < 0 ? 'used shorter sentences' : 'used longer sentences';
  }
  return null;
}

function joinClauses(clauses: readonly string[]): string {
  if (clauses.length <= 1) return clauses[0] ?? '';
  if (clauses.length === 2) return `${clauses[0]} and ${clauses[1]}`;
  return `${clauses.slice(0, -1).join(', ')}, and ${clauses[clauses.length - 1]}`;
}

/**
 * The whole difference in one sentence.
 *
 * Length, then whether it started somewhere else, then the one measured change
 * with the most bearing on how an answer lands. The order is fixed rather than
 * ranked by size: the readings are on scales that cannot be compared with each
 * other, so calling one of them the largest would be arithmetic on units that
 * do not add up.
 */
export function describeStyleSummary(delta: StyleDelta): string {
  const clauses = [lengthComparison(delta.lengthRatio)];
  if (delta.openingChanged) clauses.push('opened differently');

  const habit = leadingChange(delta);
  if (habit !== null) clauses.push(habit);

  return `Yours was ${joinClauses(clauses)}.`;
}

/** The wording of theirs that came through, where any did. */
export function describeKeptPhrases(delta: StyleDelta): string | null {
  if (delta.keptPhrases.length === 0) return null;
  return `Phrases that survived into your version: ${delta.keptPhrases.join(', ')}.`;
}

/** And the wording of its own that did not. */
export function describeDroppedPhrases(delta: StyleDelta): string | null {
  if (delta.droppedPhrases.length === 0) return null;
  return `Wording of its own that you dropped: ${delta.droppedPhrases.join(', ')}.`;
}
// ---------------------------------------------------------------------------
// Drift — spec §9.8
// ---------------------------------------------------------------------------
//
// How somebody speaks moves. They change job, they get more concise, they
// spend six months on a different kind of problem. The profile does not move
// with them on its own, and a profile that no longer matches is worse than no
// profile: it puts wording in somebody's mouth that stopped being theirs a
// while ago.
//
// So this holds recent speech up against what was learned, and says what came
// out differently. Two rules hold over everything below.
//
// It describes, it does not judge. Speaking more formally than you did in
// March is not a fault, and nothing here may read as one.
//
// `insufficient_recent_data` is a real answer and reads as one. It is the state
// somebody sees on the day they install this, and dressing it up as "stable"
// would be the application claiming to have checked something it has not.

export type DriftState =
  | 'stable'
  | 'minor_drift'
  | 'update_recommended'
  | 'insufficient_recent_data';

/**
 * What the comparison came to.
 *
 * The four `…Change` figures are signed readings on scales this renderer has no
 * unit for — the same scales the answer-improvement loop reads — so they are
 * described by direction and size and never printed.
 */
export interface DriftReport {
  state: DriftState;
  /** Samples the recent window was measured from. */
  recentSamples: number;
  /** Samples the stored profile was built from. */
  comparedAgainst: number;
  directnessChange: number;
  formalityChange: number;
  technicalDensityChange: number;
  /** In words per sentence, like the same field on `StyleDelta`. */
  sentenceLengthChange: number;
  /**
   * Speaking rate as a share of what it was: `0.15` is fifteen per cent faster.
   *
   * `null` unless there is a pace on both sides of the window — pace comes from
   * transcript timings, and a profile only ever fed text has none.
   */
  paceChange: number | null;
  /**
   * How many of the recent samples are wordings the candidate corrected
   * themselves — spec §9.7.
   *
   * The difference between a reading somebody produced on purpose and one that
   * fell out of what they happened to be asked, which is the difference between
   * a change worth acting on and a change worth noting.
   */
  corrections: number;
  /** When the recent window starts. `null` when there is no window. */
  sinceMs: number | null;
}

export const DRIFT_STATES: readonly DriftState[] = [
  'stable',
  'minor_drift',
  'update_recommended',
  'insufficient_recent_data',
];

/**
 * The four states, named for what they mean to the person rather than for the
 * arithmetic behind them.
 *
 * "Insufficient recent data" is a sentence about a dataset. The person reading
 * it wants to know whether their profile is still right, and the honest answer
 * is that nobody can tell yet.
 */
const DRIFT_LABELS: Record<DriftState, string> = {
  stable: 'Still sounds like you',
  minor_drift: 'A little different lately',
  update_recommended: 'Worth learning your style again',
  insufficient_recent_data: 'Not enough recent speech to tell',
};

export function driftStateLabel(state: DriftState): string {
  return DRIFT_LABELS[state];
}

/**
 * What each state means, in the register the rest of training uses.
 *
 * The `insufficient_recent_data` sentence is the one that matters. It must not
 * console anybody: somebody who reads it as an all-clear will walk into an
 * interview trusting a profile nobody has held up against them in months. It
 * says what is true — there is nothing to compare — and what would change that.
 */
const DRIFT_MEANINGS: Record<DriftState, string> = {
  stable:
    'What you have said recently came out much the way your stored style says you speak. There is nothing to do here.',
  minor_drift:
    'Your recent answers came out a little differently from the ones your style was built on. That is ordinary — how somebody speaks moves with what they are working on — and it is only worth acting on if the differences below are ones you meant.',
  update_recommended:
    'Your recent answers came out differently enough that the stored style no longer describes how you have been speaking. Learning it again from everything kept, the recent answers included, would bring the two back together.',
  insufficient_recent_data:
    'There is not enough recent speech to compare against, so this cannot say either way. Answer a few more questions and there will be something to hold the stored style up against.',
};

export function driftStateMeaning(state: DriftState): string {
  return DRIFT_MEANINGS[state];
}

/** What this card is, said once at the top of it. */
export const DRIFT_NOTE =
  'How somebody speaks moves over months. This holds what you have said recently against what was learned from you earlier and says what came out differently. It is a description of two sets of answers, not a fault and not a mark.';

/** Only one state has something to act on, and it is the only one offered it. */
export function driftOffersRebuild(state: DriftState): boolean {
  return state === 'update_recommended';
}

/** What the button on this card does, in the words of spec §15. */
export const DRIFT_REBUILD_LABEL = 'Learn my style again';

/** And what pressing it will actually do, beside it. */
export const DRIFT_REBUILD_NOTE =
  'This works out how you speak from every sample you have kept, the recent ones included. Nothing is deleted, nothing is sent anywhere, and nothing new is claimed about you — it changes the wording of a generated answer and nothing else.';

/** What a comparison with nothing in it says. */
export const DRIFT_NOTHING_MEASURED =
  'None of the measurements moved far enough to be worth a sentence.';

/** Before the first answer has come back. Not the same as having nothing. */
export const DRIFT_LOADING_NOTE = 'Holding your recent answers up against your stored style…';

/**
 * What the comparison was made from.
 *
 * Both counts, because they are the whole question of how much the state above
 * is worth: four recent answers against sixty is a different claim from forty
 * against sixty, and the state alone hides that.
 */
export function describeDriftBasis(report: DriftReport): string {
  if (report.recentSamples === 0) {
    return `Nothing recent to measure. Your stored style was built from ${report.comparedAgainst} ${report.comparedAgainst === 1 ? 'answer' : 'answers'}.`;
  }
  return `${report.recentSamples} recent ${report.recentSamples === 1 ? 'answer' : 'answers'}, held against the ${report.comparedAgainst} your stored style was built from.`;
}

/**
 * How far back "recent" reaches.
 *
 * A stretch of time rather than a date: somebody wants to know whether this is
 * about last week or about the spring, and a timestamp makes them work that out
 * for themselves.
 */
export function describeDriftSince(report: DriftReport, nowMs: number): string | null {
  if (report.sinceMs === null) return null;
  const days = Math.max(0, Math.round((nowMs - report.sinceMs) / 86_400_000));
  if (days <= 1) return 'Recent means today.';
  if (days < 14) return `Recent means the last ${days} days.`;
  if (days < 60) return `Recent means the last ${Math.round(days / 7)} weeks.`;
  return `Recent means the last ${Math.round(days / 30)} months.`;
}

/**
 * Speaking rate, in words rather than as a percentage.
 *
 * The reading is a share of what the rate was — a twentieth either way is the
 * same delivery twice — and it is read the same way every other axis on this
 * card is: direction and size, no figure. "Twelve per cent faster" is a number
 * nobody can do anything with on the day.
 */
function describeDriftPace(change: number | null): string | null {
  const degree = CHANGE_DEGREES[changeSize(change ?? 0)];
  if (change === null || degree === '') return null;
  return change > 0
    ? `You have been speaking ${degree} faster than your stored style expects.`
    : `You have been speaking ${degree} more slowly than your stored style expects.`;
}

/**
 * How much of this the candidate did on purpose — spec §9.7.
 *
 * `null` when none of the recent samples is a correction, because "0 of these
 * came from wordings you changed" is a sentence about nothing.
 */
export function describeDriftCorrections(report: DriftReport): string | null {
  if (report.corrections <= 0) return null;
  if (report.corrections === 1) {
    return 'One of the recent answers is a wording you changed yourself, so part of this is a difference you made on purpose.';
  }
  return `${report.corrections} of the recent answers are wordings you changed yourself, so part of this is a difference you made on purpose.`;
}

function describeDriftSentences(change: number): string | null {
  if (Math.abs(change) < 1) return null;
  const size = Math.abs(change) < 4 ? 'a little' : 'a good deal';
  return change < 0
    ? `Your recent sentences have been ${size} shorter.`
    : `Your recent sentences have run ${size} longer.`;
}

function describeDriftDirectness(change: number): string | null {
  const degree = CHANGE_DEGREES[changeSize(change)];
  if (degree === '') return null;
  return change > 0
    ? `You have been coming to the point ${degree} sooner than you used to.`
    : `You have been taking ${degree} longer to reach the point than you used to.`;
}

function describeDriftFormality(change: number): string | null {
  const degree = CHANGE_DEGREES[changeSize(change)];
  if (degree === '') return null;
  return change > 0
    ? `You have been speaking ${degree} more formally.`
    : `You have been speaking ${degree} more plainly.`;
}

function describeDriftDensity(change: number): string | null {
  const degree = CHANGE_DEGREES[changeSize(change)];
  if (degree === '') return null;
  return change > 0
    ? `There has been ${degree} more technical vocabulary in what you say.`
    : `There has been ${degree} less technical vocabulary in what you say.`;
}

/**
 * What actually came out differently, in plain sentences.
 *
 * Empty when nothing moved enough to describe, and empty when there was
 * nothing to compare: a state with no reading behind it must not be given a
 * list of findings that would read as though there were one.
 *
 * The floor here is a twentieth, the same one the answer-improvement loop uses.
 * The backend's own "worth mentioning" line sits a little above it
 * (`voice.drift_minor_change`), so a `stable` reading can still carry one
 * "slightly" line — which is honest: the state says nothing needs doing, and
 * the line says what nevertheless moved a little.
 */
export function describeDrift(report: DriftReport): string[] {
  if (report.state === 'insufficient_recent_data') return [];

  return [
    describeDriftSentences(report.sentenceLengthChange),
    describeDriftDirectness(report.directnessChange),
    describeDriftFormality(report.formalityChange),
    describeDriftDensity(report.technicalDensityChange),
    describeDriftPace(report.paceChange),
  ].filter((line): line is string => line !== null);
}

// ---------------------------------------------------------------------------
// What is kept, and what a person may do with it — spec §11.3, §14, criteria
// 12 and 17
// ---------------------------------------------------------------------------
//
// Criterion 12 is a list of nine verbs: approve, reject, edit, remove, rebuild,
// export, import, disable and reset. The first five have been on the review and
// voice cards since phase 4. The rest are here, and every one of them either
// destroys something or replaces it irreversibly, so each says what it will
// take with it before it is allowed to happen.

/** An action somebody cannot take back. Every one of these is named below. */
export type DestructiveAction =
  | 'delete_training_session'
  | 'reset_training_data'
  | 'reset_voice_profile'
  | 'delete_voice_sample'
  | 'import_training_data'
  | 'import_voice_profile';

export const DESTRUCTIVE_ACTIONS: readonly DestructiveAction[] = [
  'delete_training_session',
  'reset_training_data',
  'reset_voice_profile',
  'delete_voice_sample',
  'import_training_data',
  'import_voice_profile',
];

/** What the button says before it is armed. */
const DESTRUCTIVE_LABELS: Record<DestructiveAction, string> = {
  delete_training_session: 'Delete this session',
  reset_training_data: 'Delete every training session',
  reset_voice_profile: 'Delete my speaking style',
  delete_voice_sample: 'Delete this sample',
  import_training_data: 'Add these sessions',
  import_voice_profile: 'Replace my speaking style with this',
};

export function destructiveActionLabel(action: DestructiveAction): string {
  return DESTRUCTIVE_LABELS[action];
}

/**
 * What it will destroy, in plain words, before it happens.
 *
 * Two things every sentence here has to do. It has to name what goes, without
 * the word "data" standing in for the thing — somebody deleting a session is
 * deleting a record of themselves talking. And it has to name what stays,
 * because the fear that stops people using a delete button is that it will take
 * something else with it.
 */
const DESTRUCTIVE_EFFECTS: Record<DestructiveAction, string> = {
  delete_training_session:
    'This deletes what that one sitting recorded: everything said in it, what was made of each answer, and its report. Its answers also come out of the record of what you have been asked, so the subjects it trained will show less behind them. Answers you already approved stay where you put them — in your notes, and in what has been learned about how you speak.',
  reset_training_data:
    'This deletes every training session on this machine and the record of everything you have ever been asked, so every subject goes back to nothing learned. Answers you already approved stay in your notes, and what has been learned about how you speak is left alone — that one is deleted by its own button on the card above. Nothing deleted here can be brought back.',
  reset_voice_profile:
    'This deletes what has been learned about how you speak and every sample it was built from. Answers you approved into your notes are not touched, and neither is anything a training session recorded. Nothing deleted here can be brought back.',
  delete_voice_sample:
    'This deletes that one sample. What was already learned from it stays until your speaking style is worked out again.',
  import_training_data:
    'This adds the sittings in what you paste. One already here under the same name is overwritten by the version in the file; everything else on this machine stays where it is. A sitting written by a newer version of this application is skipped rather than half-read.',
  import_voice_profile:
    'This replaces what has been learned about how you speak, and every sample behind it, with what you paste. Anything learned here that is not in there is gone. Your notes and your training sessions are not touched.',
};

export function destructiveActionEffect(action: DestructiveAction): string {
  return DESTRUCTIVE_EFFECTS[action];
}

/** What the button says once it is armed and one more click will do it. */
const DESTRUCTIVE_CONFIRMS: Record<DestructiveAction, string> = {
  delete_training_session: 'Yes, delete it',
  reset_training_data: 'Yes, delete all of them',
  reset_voice_profile: 'Yes, delete it',
  delete_voice_sample: 'Yes, delete it',
  import_training_data: 'Yes, add them',
  import_voice_profile: 'Yes, replace it',
};

export function destructiveActionConfirm(action: DestructiveAction): string {
  return DESTRUCTIVE_CONFIRMS[action];
}

/** The way out of an armed confirmation, worded the same everywhere. */
export const KEEP_IT = 'Keep it';

/** What the card as a whole is for. */
export const DATA_NOTE =
  'Everything training has recorded stays on this machine. This is where you take a copy of it, put a copy back, and delete any of it or all of it.';

/** The two things that can be copied out, and what is in each. */
export const EXPORT_TRAINING_NOTE =
  'A copy of every training session: what was asked, what you said, what was made of it, and the reports. It is a record of you talking, so keep the file the way you would keep a recording of yourself.';

export const EXPORT_VOICE_NOTE =
  'A copy of what has been learned about how you speak, and the samples behind it. It is style — how you put things — and nothing in it can be claimed about you in an interview.';

/**
 * How an export is actually kept.
 *
 * Said plainly because it is not what a Save button usually does: nothing is
 * written to disk on somebody's behalf and nothing is uploaded anywhere. The
 * copy exists in the box on screen until they put it somewhere themselves.
 */
export const EXPORT_HOW =
  'Copy this and keep it wherever you keep your own files. Nothing was written to disk for you, and nothing has left this machine.';

export const EXPORT_COPIED = 'Copied. Paste it somewhere and save it before you close this.';

export const IMPORT_HOW =
  'Paste a copy you took earlier. Read what it will replace before you do it — an import is not a merge.';

/**
 * What an import actually did.
 *
 * Counts rather than a sentence, like everything else on this contract. A
 * trainer whose import skipped four sessions needs to be told it skipped them —
 * "imported" over the top of that would be the one word that hides it.
 */
export interface TrainingImport {
  /** Sessions written, the ones that overwrote an existing session included. */
  sessions: number;
  sessionsReplaced: number;
  /** Sessions this build refused to read, because a newer one wrote them. */
  sessionsSkipped: number;
  /** Questions added to the record of what has been asked. */
  coverageEntries: number;
}

/** The import, in one sentence, including the part that did not happen. */
export function describeImport(result: TrainingImport): string {
  if (result.sessions === 0 && result.sessionsSkipped === 0) {
    return 'There was nothing in that to add. Nothing on this machine was changed.';
  }

  const added = `${result.sessions} ${result.sessions === 1 ? 'sitting' : 'sittings'} added`;
  const replaced =
    result.sessionsReplaced > 0
      ? `, ${result.sessionsReplaced} of them over one already here`
      : '';
  const skipped =
    result.sessionsSkipped > 0
      ? ` ${result.sessionsSkipped} ${result.sessionsSkipped === 1 ? 'sitting was' : 'sittings were'} written by a newer version of this application and could not be read.`
      : '';

  return `${added}${replaced}.${skipped}`;
}

/** An empty box is not an import, and pressing the button on one is not an error. */
export function canImport(pasted: string): boolean {
  return pasted.trim().length > 0;
}

/** What retention is, and why the default is to keep everything. */
export const RETENTION_NOTE =
  'How long a finished session is kept before it may be removed. Zero keeps everything, which is what it does today: this is your own speech, and an upgrade should never be the reason it went missing.';

export function describeRetention(days: number): string {
  if (days <= 0) return 'Sessions are kept until you delete them yourself.';
  if (days === 1) return 'A session is kept for a day.';
  return `A session is kept for ${days} days.`;
}

/** The audio switch of §11.3 and acceptance criterion 16. */
export const RAW_AUDIO_LABEL = 'Keep the recording as well as the words';

export const RAW_AUDIO_NOTE =
  'Off, and only the words are kept — there is no audio folder to find. On, and the recording of every answer you give in training stays on this machine until you delete it. Off is how it arrives, and it stays off until you change it here.';

/**
 * One recorded sitting, as the list of them reads.
 *
 * What it was, roughly when, and how much is in it — which is what somebody
 * about to delete one needs to know, and the only thing this application can
 * say about it without showing them their own transcript in a list.
 */
export function describeStoredSession(session: TrainingSessionRef, nowMs: number): string {
  const answers = `${session.captured} ${session.captured === 1 ? 'answer' : 'answers'}`;
  const kept = `${session.saved} kept`;
  const running = session.endedAtMs === null ? ' · still running' : '';
  return `${describeSessionChoice(session, nowMs)} · ${answers}, ${kept}${running}`;
}

/**
 * Why the delete and import buttons are dead mid-session.
 *
 * The backend refuses all three — they rewrite files an open transcript is
 * being appended to — and it refuses them with a sentence. Meeting that as an
 * error after arming a confirmation would teach somebody that the button is
 * broken rather than that the timing is.
 */
export const RUNNING_NOTE =
  'A session is running, so nothing here can be deleted, replaced or put back yet — it would be rewriting the files that session is still writing to. Stop it first; nothing is lost by stopping.';

/** No session has ever been recorded, which is a plain fact rather than a fault. */
export const NO_SESSIONS_NOTE =
  'No training session has been recorded on this machine yet. There is nothing to export, and nothing to delete.';

// ---------------------------------------------------------------------------
// The trainer's controls — spec §14
// ---------------------------------------------------------------------------
//
// "A trainer or coach should be able to run a session without knowing the
// implementation." So each control says what it changes about the session
// rather than which field it sets, and the ones nobody should touch — the
// speaker-confidence gate, the readiness thresholds, the folder names — are not
// here at all. A setting somebody could quietly make unsafe is worse present
// than absent.

export const TRAINER_NOTE =
  'What the next session is asked to do. Left alone it trains whichever subject has least behind it, with questions pitched where the last ones landed — so none of this has to be touched to start.';

/** The empty choice in the subject picker, which is the ordinary one. */
export const ANY_CATEGORY = 'Whichever subject needs it most';

/** The empty choice in the difficulty picker. */
export const ANY_DIFFICULTY = 'Let the session choose';

export const ROLE_LABEL = 'The job you are training for';

export const ROLE_HINT =
  'Questions are written against this. “Senior backend engineer” and “Engineering manager” produce different interviews. Leave it blank for general practice.';

export const CATEGORY_LABEL = 'Subject';

export const DIFFICULTY_LABEL = 'How the questions are put';

export const FOLLOW_UPS_LABEL = 'Let the interviewer follow up';

export const FOLLOW_UPS_HINT =
  'It may ask about something you have just said instead of moving on to the next subject.';

export const INTERRUPTIONS_LABEL = 'Let the interviewer cut in';

export const INTERRUPTIONS_HINT =
  'It may interrupt while you are still speaking, the way a real interviewer does. It is uncomfortable on purpose: what it trains is how you carry on afterwards.';

export const CAPTURE_EVIDENCE_LABEL = 'Keep what I say as things I know';

export const CAPTURE_EVIDENCE_HINT =
  'On, an answer you approve is filed in your notes and can ground a claim in a later interview. Off, the session teaches how you speak and files nothing you said as fact. Either way nothing is kept until you approve it.';

/** The heading over the settings that outlive one session. */
export const CAPTURE_SETTINGS_HEADING = 'How answers are captured';

export const CAPTURE_SETTINGS_NOTE =
  'These stay as you set them, for this session and every one after it.';

export const AUTO_SAVE_LABEL = 'File an answer without asking me';

export const AUTO_SAVE_HINT =
  'How sure the application has to be that a question and the answer beside it belong together before it files one on its own. Below this, the answer waits for you on the review list instead.';

export function describeAutoSave(confidence: number): string {
  return `Filed on its own at ${confidencePercent(confidence)}% sure or above. Anything less certain waits for you.`;
}

export const MIN_WORDS_LABEL = 'Shortest answer worth keeping';

export const MIN_WORDS_HINT =
  '“Yes” and “that’s right” are real answers and teach nothing. Anything shorter than this is never filed on its own.';

export function describeMinWords(words: number): string {
  return `Answers under ${words} ${words === 1 ? 'word' : 'words'} are left for you to look at.`;
}

export const SETTLE_LABEL = 'Silence that ends an answer';

export const SETTLE_HINT =
  'Long enough to survive the pause you leave in the middle of a sentence, short enough to close before the next question arrives.';

export function describeSettle(ms: number): string {
  return `An answer ends after ${spokenSeconds(ms)} of quiet.`;
}

export const WARM_UPS_LABEL = 'Warm-up questions';

export const WARM_UPS_HINT =
  'Easy openers at the start of a guided session, to get you talking and to check you are being heard. They teach how you speak and are never kept as things you know.';

export function describeWarmUps(count: number): string {
  if (count <= 0) return 'A session starts on a real question.';
  return `A session opens with ${count} warm-up ${count === 1 ? 'question' : 'questions'}.`;
}

/**
 * Session length is not offered, and this says so where somebody looks for it.
 *
 * §14 lists it among the trainer's controls and there is nothing behind it: a
 * session runs until it is stopped, and the only estimate of length in the
 * application is the plan's, which is derived from how long this person's own
 * answers actually take. A control that pretended to cap a session would either
 * cut somebody off mid-answer or do nothing at all.
 */
export const SESSION_LENGTH_NOTE =
  'How long a session runs is up to you — it runs until you stop it. The plan on the Today’s session card estimates how long what it suggests would take, from how long your own answers have been running.';

// ---------------------------------------------------------------------------
// Sign in / sign up
// ---------------------------------------------------------------------------

/**
 * Where the session is.
 *
 * `unreachable` is deliberately its own state rather than a flavour of
 * `signedOut`: the user did nothing wrong, their account is fine, and the only
 * useful action is Retry. Offering "sign in" there would be a lie about what
 * failed.
 */
export type AuthState = 'signedOut' | 'signingIn' | 'signedIn' | 'unreachable';

export interface Account {
  email: string;
  displayName: string | null;
}

/**
 * Everything the renderer is told about the session.
 *
 * Note what is absent: no access token, no ID token, no refresh token, no
 * authorization code. The backend holds all of it and this type is the whole
 * boundary — see `.agent/signup/SPEC_AUTH.md` §6.
 */
export interface AuthStatus {
  state: AuthState;
  account: Account | null;
  emailVerified: boolean;
  /** A sentence to show, chosen by the backend. Never a raw provider error. */
  message: string | null;
  /** False when this build has no OS vault, so the session cannot be kept. */
  canPersist: boolean;
  /**
   * Whether this session holds the administrator role.
   *
   * Used to decide whether a screen is rendered at all, never to decide whether
   * an action is allowed. Every administrator action is checked in Rust and
   * again in the billing service, both from the verified token — a renderer
   * that set this to true would get a refusal, not a privilege.
   */
  isAdmin: boolean;
}

/**
 * What the renderer is told about billing.
 *
 * Note what is absent, as with `AuthStatus`: no bearer token, no usage
 * capability, no Stripe customer, price or session, and no amount. The renderer
 * cannot name a price or a quantity anywhere, which is why a compromised
 * renderer cannot buy itself a cheaper plan — see
 * `.agent/stripe_implementation/SPEC.md` section 12.
 */
export interface BillingSnapshot {
  /** False when billing is not configured. The UI hides itself entirely. */
  enabled: boolean;
  /** `lifetime`, `pay_as_you_go`, or null when no plan is active. */
  tier: BillingTier | null;
  state: BillingState;
  /** Whether this machine is the enrolled device. */
  deviceActive: boolean;
  /** Whether a metered clock is currently open. */
  metering: boolean;
  /**
   * Active milliseconds accrued this session, measured by the backend.
   *
   * An estimate: the server's receipt time is what is billed, and the desktop
   * cannot know it between heartbeats. Accurate to a few seconds, which is the
   * right precision for a number whose job is "am I spending more than I
   * meant to".
   */
  activeMs: number;
  /**
   * Thousandths of a US cent per active second, or `null` on a plan that does
   * not charge by time.
   *
   * The renderer is given a rate rather than a price so it can draw a counter
   * without holding, or inventing, a Stripe amount.
   */
  milliCentsPerSecond: number | null;
  /** Which top-level consumers are attached: `interview`, `training`, or both. */
  modeFlags: string[];
  /** Set when the last billing call failed. */
  problem: string | null;
  /** Whether that problem is worth offering a retry. */
  retryable: boolean;
}

export type BillingTier = 'lifetime' | 'pay_as_you_go';

/**
 * How somebody pays, which decides the currency with it.
 *
 * Not two choices. PromptPay settles only in Thai baht, so offering method and
 * currency separately would let somebody pick a card checkout denominated in
 * baht — charged through their own bank at a rate this application never
 * showed them.
 */
export type PaymentMethod = 'card' | 'prompt_pay';

export interface PaymentOption {
  method: PaymentMethod;
  label: string;
  price: string;
  detail: string;
}

/**
 * The ways to buy, in the order they are offered.
 *
 * Card first because it is what most of the world uses. PromptPay is not a
 * fallback for a failed card — it is the primary method in Thailand, where
 * cards routinely fail on international rails, so it is presented as an equal
 * choice rather than as a retry.
 */
export const PAYMENT_OPTIONS: readonly PaymentOption[] = [
  {
    method: 'card',
    label: 'Card',
    price: 'USD 199.00',
    detail: 'Visa, Mastercard, American Express. Anywhere in the world.',
  },
  {
    method: 'prompt_pay',
    label: 'PromptPay',
    price: 'THB 6,590.00',
    detail:
      'Scan a QR code in your Thai banking app. Use this if your Thai card is declined — that is common on international card payments and is not a problem with your bank.',
  },
];
export type BillingState = 'active' | 'inactive' | 'past_due' | 'suspended';

/** The plan names and prices shown to the user. */
export const PLAN_COPY: Record<BillingTier, { name: string; price: string; detail: string }> = {
  lifetime: {
    name: 'Lifetime',
    price: 'USD 199.00',
    detail:
      'One payment, then the app is yours. No subscription, no usage charges, nothing further to pay. One active device at a time, which you can move whenever you need to.',
  },
  pay_as_you_go: {
    name: 'Pay as you go',
    price: 'USD 0.18 per active minute',
    detail:
      'Billed daily for the time an interview or training session is actually running — not for the time the app is open. Live transcription of both sides of the conversation and every model the app uses are included in the minute; there is nothing else to pay and no key to supply. The clock stops the moment you stop.',
  },
};

/**
 * The plans a person may actually buy.
 *
 * Lifetime only: one payment, no ongoing cost. The metered tier is still
 * implemented end to end — clock, capability, meter, invoice — and is
 * deliberately not offered, because a plan that charges by the minute is not
 * "life access without any cost". Keeping the machinery rather than deleting it
 * means the decision can be revisited without rebuilding it.
 */
export const OFFERED_TIERS: readonly BillingTier[] = ['lifetime'];

/**
 * Read as a sentence rather than a status code.
 *
 * `past_due` in particular must not read as "cancelled": the account still
 * exists and a payment method update fixes it, which is a different thing to
 * tell somebody than that their plan has gone.
 */
export function billingStateLabel(snapshot: BillingSnapshot): string {
  if (!snapshot.tier) return 'No plan yet';
  const name = PLAN_COPY[snapshot.tier].name;
  switch (snapshot.state) {
    case 'active':
      return `${name} — active`;
    case 'past_due':
      return `${name} — payment overdue`;
    case 'suspended':
      return `${name} — suspended`;
    default:
      return `${name} — not active`;
  }
}

/** Whether the app may be used in this state. */
export function isUnlocked(status: AuthStatus | null): boolean {
  return status?.state === 'signedIn';
}

/**
 * What the account strip should show.
 *
 * The second line is dropped whenever it would repeat the first. A realm can
 * legitimately return a display name that IS the email address — Keycloak does
 * exactly that when a profile has no first or last name — and showing it twice,
 * once bold and once muted, looks like a rendering fault.
 */
export function accountLabels(account: Account): { primary: string; secondary: string | null } {
  const name = account.displayName?.trim();
  if (!name || name === account.email) {
    return { primary: account.email, secondary: null };
  }
  return { primary: name, secondary: account.email };
}

/** What the gate should put on screen. */
export type GateView = 'waiting' | 'app' | 'gate';

/**
 * The gate's whole decision, in one testable place.
 *
 * `waiting` renders *nothing* — not a spinner, not the app, not the sign-in
 * page. The launch check-in usually answers in well under a second, and a flash
 * of the wrong screen in either direction is worse than a moment of nothing: a
 * signed-in user should never glimpse a sign-in page they did not need, and a
 * signed-out one should never glimpse the app they are not yet allowed into.
 */
export function gateView(status: AuthStatus | null): GateView {
  if (status === null) return 'waiting';
  return status.state === 'signedIn' ? 'app' : 'gate';
}

/**
 * What a previous interview left in memory.
 *
 * Counts only. A summary carrying the text would put the last session's words
 * into the next session's UI, which is the thing this exists to prevent.
 */
export interface LeftoverRun {
  transcriptLines: number;
  answeredQuestions: number;
}

// --- compliance --------------------------------------------------------------
//
// The renderer draws this state; it never decides it. Every field below is a
// backend answer, and the two that look like decisions — `canDisable` and each
// `GateDecision.allowed` — are previews of a decision the backend will make
// again at the point of use. Greying a control on `allowed: false` is a
// courtesy, not a boundary.

export type InterviewMode = 'practice' | 'training' | 'verified_ai_live' | 'restricted_live';

export type Capability =
  | 'transcription'
  | 'rag'
  | 'session_memory'
  | 'live_answer'
  | 'coding_answer'
  | 'screen_analysis'
  | 'external_provider_processing'
  | 'record_system_audio'
  | 'record_microphone'
  | 'record_screen'
  | 'mirror_session'
  /** GPT-Live sees a shared video track (Practice only, with an own OpenAI key). */
  | 'live_video';

export type AuthorizationSource =
  | 'practice'
  | 'user_declaration'
  | 'external_verification'
  | 'admin_on_behalf'
  | 'compliance_override';

export type ActorType = 'user' | 'admin' | 'external_approver';

export interface ActorRef {
  subject: string;
  email?: string;
  actor_type: ActorType;
}

/**
 * The permission bits, in the backend's snake_case.
 *
 * Deliberately not collapsed into a shorter shape for the UI: one of these is
 * somebody else's voice and one is your own, and a control that offered them as
 * a single "record" switch could not express what was actually agreed.
 */
export interface SessionPermissions {
  transcription_authorized: boolean;
  live_answers_authorized: boolean;
  coding_assistance_authorized: boolean;
  rag_authorized: boolean;
  session_memory_authorized: boolean;
  screen_analysis_authorized: boolean;
  external_provider_processing_authorized: boolean;
  record_system_audio_authorized: boolean;
  record_microphone_authorized: boolean;
  record_screen_authorized: boolean;
  mirror_session_authorized: boolean;
  /** Set by the backend: Practice only in the Community Edition. */
  live_video_authorized: boolean;
}

export interface InterviewAuthorization {
  authorization_id: string;
  session_id: string;
  subject: string;
  mode: InterviewMode;
  permissions: SessionPermissions;
  authorization_source: AuthorizationSource;
  declared_by: ActorRef;
  declared_at: string;
  employer_or_interviewer_permission_declared: boolean;
  assessment_rules_checked: boolean;
  participant_recording_consent_declared: boolean;
  note?: string;
  policy_version: string;
  policy_hash_sha256: string;
}

export interface InterviewAuthorizationRequest {
  mode: InterviewMode;
  permissions: SessionPermissions;
  employerOrInterviewerPermissionDeclared: boolean;
  assessmentRulesChecked: boolean;
  participantRecordingConsentDeclared: boolean;
  note?: string;
}

/** Why a capability was allowed or refused. Safe to show; safe to log. */
export interface GateDecision {
  capability: Capability;
  allowed: boolean;
  /** The machine-readable reason, flattened alongside `allowed`. */
  code: string;
  /** Present for the reasons that carry one, e.g. the guardrail that applied. */
  detail?: string;
  policyVersion: string;
  authorizationId?: string;
  overrideAcceptanceId?: string;
}

export interface ActiveSessionSummary {
  sessionId: string;
  mode: InterviewMode;
  modeLabel: string;
  source: AuthorizationSource;
  sourceLabel: string;
  authorizationId: string;
  permissions: SessionPermissions;
}

export interface ComplianceStatus {
  complianceModeEnabled: boolean;
  overrideSource?: AuthorizationSource;
  activeAcceptanceId?: string;
  contractVersion?: string;
  lastChangedAt?: string;
  lastChangedBy?: ActorRef;
  /** Whether the disable flow may be entered. The backend decides again anyway. */
  canDisable: boolean;
  cannotDisableReason?: string;
  policyVersion: string;
  contractVersionAvailable: string;
  activeSession?: ActiveSessionSummary;
}

export interface RenderedContract {
  version: string;
  policyVersion: string;
  /** The full text, from the backend. Never assembled here. */
  text: string;
  hashSha256: string;
}

export interface ComplianceAcknowledgements {
  intentionalChange: boolean;
  interviewRules: boolean;
  thirdPartyRights: boolean;
  recordingSeparate: boolean;
  metadataStorage: boolean;
  responsibility: boolean;
}

export interface ComplianceAcceptanceRequest {
  acknowledgements: ComplianceAcknowledgements;
  typedName: string;
  /** The hash of the text that was actually displayed. */
  contractHashSha256: string;
}

/** Every acknowledgement unticked. The starting point of the disable flow. */
export const NO_ACKNOWLEDGEMENTS: ComplianceAcknowledgements = {
  intentionalChange: false,
  interviewRules: false,
  thirdPartyRights: false,
  recordingSeparate: false,
  metadataStorage: false,
  responsibility: false,
};

/**
 * The checkbox wording, in the order the flow presents it.
 *
 * Held here rather than inline in the component so the list, the request shape
 * and the tests cannot drift from each other.
 */
export const ACKNOWLEDGEMENT_COPY: ReadonlyArray<{
  key: keyof ComplianceAcknowledgements;
  label: string;
}> = [
  { key: 'intentionalChange', label: 'I requested this change intentionally.' },
  {
    key: 'interviewRules',
    label:
      'I understand that account access does not prove an interviewer or employer permits AI assistance.',
  },
  {
    key: 'responsibility',
    label: 'I am responsible for confirming the rules that apply to my interview or assessment.',
  },
  {
    key: 'recordingSeparate',
    label: 'I understand recording and screen capture permissions are separate.',
  },
  {
    key: 'thirdPartyRights',
    label: 'I understand this does not waive or remove anybody else\'s rights.',
  },
  {
    key: 'metadataStorage',
    label:
      'I understand this action and contract acceptance will be stored in my account compliance metadata.',
  },
];

export const NO_PERMISSIONS: SessionPermissions = {
  transcription_authorized: false,
  live_answers_authorized: false,
  coding_assistance_authorized: false,
  rag_authorized: false,
  session_memory_authorized: false,
  screen_analysis_authorized: false,
  external_provider_processing_authorized: false,
  record_system_audio_authorized: false,
  record_microphone_authorized: false,
  record_screen_authorized: false,
  mirror_session_authorized: false,
  live_video_authorized: false,
};

/** What each mode is for, in one sentence. */
export const MODE_COPY: Record<InterviewMode, { name: string; detail: string }> = {
  practice: {
    name: 'Practice',
    detail:
      'A mock interview or private preparation. Nobody is being assessed, so the full assistance set is available. The questions come in on system audio — the call or a recording, no agent asks them. You choose who answers: you on the microphone, with the answer on screen, or Agent 02 out loud.',
  },
  training: {
    name: 'Training',
    detail:
      'You answer out loud and JBWhisper listens. No answer is generated — capturing yours is the point.',
  },
  verified_ai_live: {
    name: 'Verified AI Live',
    detail:
      'A real interview where you have confirmed AI assistance is permitted. The questions come in on system audio; answers, diagrams, code and follow-ups appear in the ticker and the answer field for you to say on the microphone — no voice. Only the capabilities you declare are active.',
  },
  restricted_live: {
    name: 'Restricted Live',
    detail:
      'A real interview where that has not been established. No generated answers or coding solutions, whatever else is switched on.',
  },
};

/** What each capability does, for the permission checklist. */
export const CAPABILITY_COPY: Record<Capability, string> = {
  transcription: 'Transcribe what is said in this session.',
  rag: 'Search your own notes for evidence.',
  session_memory: 'Reuse what was said earlier in this session.',
  live_answer: 'Generate a spoken answer to a question asked live.',
  coding_answer: 'Generate a coding solution during the session.',
  screen_analysis: 'Look at the screen to understand a question.',
  external_provider_processing: 'Send selected session content to an external inference provider.',
  record_system_audio: "Record the other participants' audio.",
  record_microphone: 'Record your own microphone.',
  record_screen: 'Keep a stored copy of the screen.',
  mirror_session: "Show this session's transcript and answers on a paired phone.",
  live_video: 'Let GPT-Live see what you share in Practice: your camera, a window, a screen or the whiteboard.',
};

/**
 * Whether to offer the compliance settings surface at all.
 *
 * Two ways in, and the second one is the reason this is a function rather than
 * `status.canDisable`:
 *
 * - **Eligible.** An administrator, or an account with a verified Lifetime
 *   entitlement. `canDisable` is the backend\'s own answer to that question, so
 *   the renderer is reading a decision rather than making one.
 * - **Enforcement is already off.** Somebody whose administrator turned it off
 *   is not eligible to turn it off — and would, if the surface were gated on
 *   eligibility alone, have no way to turn it back *on*. Re-enabling is
 *   supposed to be the easy direction; hiding the only control for it would
 *   invert that completely.
 *
 * Everybody else sees nothing, because there is nothing there they can do.
 * Their session mode is chosen in the start dialog, which is not gated.
 *
 * This is presentation. The backend refuses an ineligible acceptance whether or
 * not the panel was ever drawn.
 */
export function offersComplianceSettings(status: ComplianceStatus | null): boolean {
  if (!status) return false;
  return status.canDisable || !status.complianceModeEnabled;
}

/**
 * The badge text for a compliance state.
 *
 * A self-declared override is never called "Verified" — somebody glancing at
 * their own screen mid-interview must not be able to read "I accepted
 * responsibility" as "somebody else approved this".
 */
export function complianceBadge(status: ComplianceStatus | null): string | null {
  if (!status) return null;
  if (status.complianceModeEnabled) return null;
  return status.overrideSource === 'admin_on_behalf'
    ? 'Compliance OFF \u2014 Admin on behalf'
    : 'Compliance OFF \u2014 User responsibility';
}

// --- the phone mirror -----------------------------------------------------------
//
// A paired phone is a second display for the two overlays. It receives what
// they already show and nothing else; `src-tauri/src/bridge/redact.rs` is where
// that is enforced, and it has a test per frame type.

/** A phone that has paired with this machine. */
export interface PairedDevice {
  id: string;
  /** Chosen on the phone, shown here. Untrusted input, sanitised in Rust. */
  label: string;
  /** Unix seconds. */
  pairedAt: number;
  lastSeen: number;
  /** BLAKE3 of the device token. The token itself only exists on the phone. */
  tokenHash: string;
  /** The certificate pin this device paired against. */
  fingerprint: string;
}

export interface BridgeStatus {
  enabled: boolean;
  /** Where a phone should connect, once listening. */
  address: string | null;
  port: number;
  /** The SPKI pin a paired phone holds, so it can be checked by hand. */
  fingerprint: string | null;
  availableAddresses: string[];
  devices: PairedDevice[];
  /** What the compliance gate currently says about `mirror_session`. */
  decision: GateDecision;
  /** The gate's own sentence when it refuses. Rendered in Rust, because the
      policy wording belongs to the authority that applies it. */
  deniedReason: string | null;
}

/** A pairing code, in both the form a camera reads and the form a person types. */
export interface PairingCode {
  payload: string;
  /** The QR as a grid of modules; the panel draws it with elements, because
      the renderer's CSP allows neither a remote image nor a generated one. */
  modules: boolean[][];
  address: string;
  port: number;
  fingerprint: string;
  token: string;
  expiresInSecs: number;
}

/** Durable local import manifest; native field names intentionally preserved. */
export interface ImportManifest {
  schema_version: number;
  document_id: string;
  vault_id: string;
  original_filename: string;
  source_kind: string;
  import_date: number;
  content_hash: string;
  source_path: string;
  markdown_path: string;
  page_count: number | null;
  images: { path: string; page: number | null; image_number: number }[];
  warnings: string[];
  status: string;
  error: string | null;
}

/**
 * The name a model is shown under. The live voice model is presented as JB-Live, whatever the provider calls it;
 * the configured id itself is unchanged.
 */
export function displayModel(model: string | null | undefined): string {
  if (!model) return '';
  if (/^gpt-live-transcribe/i.test(model)) return 'JB-Live Transcribe';
  if (/^gpt-live/i.test(model)) return 'JB-Live';
  return model;
}
