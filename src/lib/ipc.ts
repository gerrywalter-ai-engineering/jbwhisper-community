/**
 * Typed wrappers around the Tauri command surface.
 *
 * Every backend call goes through here, so there is exactly one place that
 * knows a command name and one place that normalises errors.
 */

import { invoke } from '@tauri-apps/api/core';

import type {
  JobblyntTrainingJobs,
  JobblyntTrainingView,
  EntitlementsStatus,
  AnswerEngineKind,
  AnswerTelemetry,
  DuplexCandidate,
  LiveConfig,
  LiveTelemetry,
  LiveVoiceInfo,
  ArchivedInterview,
  BenchmarkReport,
  AppConfig,
  AppInfo,
  AudioSource,
  AudioTelemetry,
  BackendError,
  ConversationTelemetry,
  ScreenCacheStats,
  AskOutcome,
  AskRequest,
  CredentialStatus,
  DeviceCatalogue,
  DisplayInfo,
  EmbedOutcome,
  HealthReport,
  Ingested,
  LiveLine,
  PendingReport,
  OutboundRecord,
  ProviderKeyRecord,
  SessionCost,
  OverlayKind,
  OverlayWindowConfig,
  CalibrationKind,
  CalibrationScript,
  CalibrationStep,
  CalibrationSummary,
  CategoryReadiness,
  DrillKind,
  DrillStep,
  DrillSummary,
  StyleDelta,
  DriftReport,
  TrainingImport,
  TrainingMetrics,
  TrainingPlan,
  TrainingQuestion,
  TrainingReport,
  PairAnalysis,
  PairEdit,
  Provider,
  QualityProfile,
  RecoverableSession,
  ReviewedPair,
  SaveDestination,
  Speaker,
  TrainingMode,
  TrainingPreflight,
  TrainingModeInfo,
  TrainingOptions,
  TrainingSessionRef,
  TrainingStatus,
  AnswerLength,
  AnswerVoice,
  VoiceCategory,
  VoiceExample,
  VoiceProfileSummary,
  SessionSummary,
  RecordingCompletion,
  RecordingStatus,
  RoleAssignment,
  ScoredChunk,
  SpeculationStats,
  VaultNote,
  AuthStatus,
  BillingSnapshot,
  BillingTier,
  BridgeStatus,
  Capability,
  PairedDevice,
  PairingCode,
  PaymentMethod,
  ComplianceAcceptanceRequest,
  ComplianceStatus,
  GateDecision,
  InterviewAuthorization,
  InterviewAuthorizationRequest,
  InterviewMode,
  LeftoverRun,
  LocalProviderStatus,
  ModelRole,
  RenderedContract,
  SessionPermissions,
  ToolOutcome,
  TranscriptSegment,
  TranscriptionTelemetry,
  VaultStatus,
  VersionedState,
} from './types';
import type { ActiveRuns, IdleRunNotice } from './runWatchdog';
import type {
  Answerer,
  InterviewState,
  LiveSwitches,
  SwitchName,
} from '@mirror/protocol';

/** Who answers, and whether Agent 02 may in this interview. */
export interface AnswererStatus {
  answerer: Answerer;
  available: boolean;
  reason: string | null;
}

/** Event the backend emits to an overlay when its appearance changes. */
export const OVERLAY_SETTINGS_EVENT = 'overlay://settings';

/** Emitted on every sign-in state change, so the gate never polls. */
export const AUTH_STATUS_EVENT = 'auth://status';

/** Throttled level and speech state, for meters. */
export const AUDIO_LEVEL_EVENT = 'audio://level';
/** Emitted when the set of attached audio devices changes. */
export const AUDIO_DEVICES_EVENT = 'audio://devices';
/** Emitted when a capture source starts, stops or fails. */
export const AUDIO_STATUS_EVENT = 'audio://status';
/** A source-local speech span opened. */
export const AUDIO_SPEECH_STARTED_EVENT = 'audio://speech-started';
/** A source-local speech span grew. */
export const AUDIO_SPEECH_UPDATED_EVENT = 'audio://speech-updated';
/** A source-local speech span closed. */
export const AUDIO_SPEECH_STOPPED_EVENT = 'audio://speech-stopped';

/** GPT-Live connection state. */
export const LIVE_STATUS_EVENT = 'live://status';
/** A fragment of what was said, as GPT-Live heard or spoke it. */
export const LIVE_TRANSCRIPT_EVENT = 'live://transcript';

/** Partial transcript — the whole line so far, for the ticker. */
export const STT_PARTIAL_EVENT = 'stt://partial';
/** A committed transcript segment. */
export const STT_FINAL_EVENT = 'stt://final';
/** Identity metadata changed without changing committed transcript text. */
export const STT_ATTRIBUTION_EVENT = 'stt://attribution';
/** Transcription connection state and failures. */
export const STT_STATUS_EVENT = 'stt://status';
/**
 * The committed transcript was discarded and anything showing it should empty.
 *
 * The panel accumulates segments from `stt://final` rather than re-reading the
 * store, which is right for a live transcript and wrong for a discarded one:
 * clearing it server-side left the previous interview on screen as though it
 * were still there.
 */
export const STT_CLEARED_EVENT = 'stt://cleared';

/** The interview was paused or resumed. Every window follows the same flag. */
export const INTERVIEW_PAUSED_EVENT = 'interview://paused';
/**
 * Wipe the conversation from the display.
 *
 * Display only. Nothing said is forgotten -- the transcript store, the vault
 * and the compliance record are untouched. Somebody who wants the words
 * genuinely gone wants the discard in the start dialog instead.
 */
export const CONVERSATION_CLEARED_EVENT = 'interview://cleared';

/** The answer language switch changed ("auto", "en" or "de"). */
export const ANSWER_LANGUAGE_EVENT = 'answer://language';

/** Undo put a cleared run back. Payload: the restored interview record. */
export const RUN_RESTORED_EVENT = 'interview://restored';

/** A loaded Training Evidence file, as the training panel shows it. */
export interface TrainingEvidenceSummary {
  title: string;
  fileName: string;
  questions: number;
  withFollowUps: number;
  withEvidence: number;
  preview: string[];
}

/** What the header's Clear did. */
export interface ClearRunOutcome {
  stopped: boolean;
  undoable: boolean;
}

/** A global shortcut fired. Overlays re-read state rather than assuming it. */
export const HOTKEY_TRIGGERED_EVENT = 'hotkey://triggered';

/** An answer has started; the overlay clears and shows which model is writing. */
export const ANSWER_STARTED_EVENT = 'answer://started';
/** A fragment of a streaming answer. */
export const ANSWER_DELTA_EVENT = 'answer://delta';
/** The answer is complete. */
export const ANSWER_DONE_EVENT = 'answer://done';
/** Generation failed. Shown, never hidden — a blank overlay reads as "thinking". */
export const ANSWER_ERROR_EVENT = 'answer://error';
/**
 * A diagram of what the answer described.
 *
 * Arrives after the answer finished, or not at all: a second model call decides
 * whether the answer had a shape in it, and for most answers it does not.
 */
export const ANSWER_DIAGRAM_EVENT = 'answer://diagram';
/** The notes an answer was given, shown before its first word. */
export const ANSWER_EVIDENCE_EVENT = 'answer://evidence';
/** Code parsed from a finished answer. */
export const ANSWER_CODE_EVENT = 'answer://code';
/** The session ended, with the reason. Sent once per session. */
export const SESSION_TERMINATED_EVENT = 'session://terminated';

/** The last training, as the start dialog offers it. */
export interface PreviousTraining {
  /** The log's name, e.g. `training-2026-11-15-093012`. */
  name: string;
  /** Questions asked, oldest first. */
  questions: string[];
  /** How many of them got an answer. */
  answered: number;
}
/** How many words of an answer Agent 02 has spoken. Display only. */
export const ANSWER_SPOKEN_EVENT = 'answer://spoken';
/** What an answer part stands on changed after it started. */
export const ANSWER_BASIS_CHANGED_EVENT = 'answer://basis-changed';
/** A turn came into existence, or its question was read again. */
export const TURN_COMMITTED_EVENT = 'turn://committed';
/** A screenshot or file joined a turn. */
export const TURN_ATTACHMENT_EVENT = 'turn://attachment';
/** A live switch changed. */
export const LIVE_SWITCHES_EVENT = 'live://switches-changed';
/** Who answers changed. */
export const LIVE_ANSWERER_EVENT = 'live://answerer-changed';
/** A new interview began: windows replace what they hold with this. */
export const INTERVIEW_STATE_EVENT = 'interview://state';
/** UI only: a turn was selected in one overlay; the other follows. */
export const WORKSPACE_SELECT_EVENT = 'workspace://select';

/** A new reading of what the conversation means. */
export const CONVERSATION_STATE_EVENT = 'conversation://state';
/** A reading could not be made — surfaced rather than hidden. */
export const CONVERSATION_ERROR_EVENT = 'conversation://error';

/** The phone mirror's state: devices, addresses, and what the gate says. */
export const BRIDGE_STATUS_EVENT = 'bridge://status';

/** A question-and-answer pair was captured, or one already captured changed. */
export const TRAINING_PAIR_EVENT = 'training://pair';
/** Training started, stopped, paused or resumed. */
export const TRAINING_STATUS_EVENT = 'training://status';

/** A run has been idle (payload: the notice), or the notice is over (null). */
export const RUN_IDLE_EVENT = 'run://idle';
/** "Keep running" was chosen in an overlay; the main window snoozes too. */
export const RUN_SNOOZED_EVENT = 'run://snoozed';

/** An error raised by the Rust backend, carrying its machine-readable kind. */
export class IpcError extends Error {
  readonly kind: BackendError['kind'];
  /** The JobBlynt server's reason, when the refusal came from entitlements. */
  readonly code: string | undefined;

  constructor(error: BackendError) {
    super(error.message);
    this.name = 'IpcError';
    this.kind = error.kind;
    this.code = error.code;
  }
}

function isBackendError(value: unknown): value is BackendError {
  return (
    typeof value === 'object' &&
    value !== null &&
    typeof (value as { kind?: unknown }).kind === 'string' &&
    typeof (value as { message?: unknown }).message === 'string'
  );
}

async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  try {
    return await invoke<T>(command, args);
  } catch (raw) {
    if (isBackendError(raw)) throw new IpcError(raw);
    // Tauri itself failed (command missing, capability denied, …).
    throw new IpcError({ kind: 'internal', message: String(raw) });
  }
}

export const api = {
  appInfo: () => call<AppInfo>('app_info'),
  getConfig: () => call<AppConfig>('get_config'),
  setConfig: (config: AppConfig) => call<AppConfig>('set_config', { config }),
  credentialStatus: () => call<CredentialStatus[]>('credential_status'),
  modelAssignments: () => call<RoleAssignment[]>('model_assignments'),
  setQualityProfile: (profile: QualityProfile) =>
    call<AppConfig>('set_quality_profile', { profile }),
  healthCheck: () => call<HealthReport>('health_check'),

  // --- local inference -------------------------------------------------------

  /** Probe every local runtime. Metadata only; never generates. */
  localProviders: () => call<LocalProviderStatus[]>('local_providers'),
  /** Open a runtime's download page in the system browser. */
  openInstallPage: (provider: Provider) => call<void>('open_install_page', { provider }),
  entitlementsStatus: () => call<EntitlementsStatus>('entitlements_status'),
  entitlementsRefresh: () => call<EntitlementsStatus>('entitlements_refresh'),
  openJobblynt: (target: 'plans' | 'pro' | 'account' | 'docs' | 'kaggle-signup' | 'kaggle-phone' | 'kaggle-token' | 'camera-app' | 'openai-pricing') => call<void>('open_jobblynt', { target }),
  /** Point one role at a provider and model. Refused when not entitled. */
  setRoleRoute: (role: ModelRole, provider: Provider, model: string) =>
    call<AppConfig>('set_role_route', { role, provider, model }),
  /** Put a role back on the active quality profile. */
  clearRoleRoute: (role: ModelRole) => call<AppConfig>('clear_role_route', { role }),

  // --- compliance ------------------------------------------------------------
  //
  // Note what is not sent. No plan, no role, no subject, no authorisation
  // source: the backend resolves all four from state it verified itself, and a
  // renderer that could supply them could supply the wrong ones.

  complianceStatus: () => call<ComplianceStatus>('compliance_status'),
  /** The agreement text, from the backend. Never assembled in the renderer. */
  currentComplianceContract: (onBehalfOf?: string) =>
    call<RenderedContract>('current_compliance_contract', {
      onBehalfOf: onBehalfOf ?? null,
    }),
  acceptComplianceOverride: (request: ComplianceAcceptanceRequest) =>
    call<ComplianceStatus>('accept_compliance_override', { request }),
  adminAcceptComplianceOverride: (
    affectedSubject: string,
    request: ComplianceAcceptanceRequest,
  ) =>
    call<ComplianceStatus>('admin_accept_compliance_override', {
      affectedSubject,
      request,
    }),
  revokeComplianceOverride: (affectedSubject?: string) =>
    call<ComplianceStatus>('revoke_compliance_override', {
      affectedSubject: affectedSubject ?? null,
    }),
  setComplianceMode: (enabled: boolean, affectedSubject?: string) =>
    call<ComplianceStatus>('set_compliance_mode', {
      enabled,
      affectedSubject: affectedSubject ?? null,
    }),

  createInterviewAuthorization: (request: InterviewAuthorizationRequest) =>
    call<InterviewAuthorization>('create_interview_authorization', { request }),
  getInterviewAuthorization: () =>
    call<InterviewAuthorization | null>('get_interview_authorization'),
  /** What a mode would withhold from a proposed permission set. */
  interviewModePreview: (mode: InterviewMode, permissions?: SessionPermissions) =>
    call<Capability[]>('interview_mode_preview', {
      mode,
      permissions: permissions ?? null,
    }),
  complianceCapability: (capability: Capability) =>
    call<GateDecision>('compliance_capability', { capability }),
  recordingAuthorization: () => call<GateDecision[]>('recording_authorization'),

  listDisplays: () => call<DisplayInfo[]>('list_displays'),
  /** Put the main window out of the way once an interview is really running. */
  minimiseMainWindow: () => call<void>('minimise_main_window'),
  getOverlaySettings: (overlay: OverlayKind) =>
    call<OverlayWindowConfig>('get_overlay_settings', { overlay }),
  setOverlayVisible: (overlay: OverlayKind, visible: boolean) =>
    call<void>('set_overlay_visible', { overlay, visible }),
  /** Lay the windows out at launch: the app left, ticker and answer right. */
  setArrangeAtStart: (enabled: boolean) => call<AppConfig>('set_arrange_at_start', { enabled }),
  /** Lay the windows out that way now. */
  arrangeWindows: () => call<void>('arrange_windows'),
  setOverlayLocked: (overlay: OverlayKind, locked: boolean) =>
    call<void>('set_overlay_locked', { overlay, locked }),
  pinOverlayTop: (overlay: OverlayKind) => call<void>('pin_overlay_top', { overlay }),
  setOverlayOpacity: (overlay: OverlayKind, opacity: number) =>
    call<void>('set_overlay_opacity', { overlay, opacity }),
  setOverlayBlur: (overlay: OverlayKind, blur: boolean) =>
    call<void>('set_overlay_blur', { overlay, blur }),
  setOverlayDisplay: (overlay: OverlayKind, display: string) =>
    call<void>('set_overlay_display', { overlay, display }),

  listAudioDevices: () => call<DeviceCatalogue>('list_audio_devices'),
  startAudio: () => call<void>('start_audio'),
  stopAudio: () => call<void>('stop_audio'),
  audioTelemetry: () => call<AudioTelemetry>('audio_telemetry'),
  setAudioDevice: (source: AudioSource, device: string | null) =>
    call<AppConfig>('set_audio_device', { source, device }),
  setAudioSourceEnabled: (source: AudioSource, enabled: boolean) =>
    call<AppConfig>('set_audio_source_enabled', { source, enabled }),
  /**
   * Choose which capture source carries the questions. Takes effect on a
   * running session as well as a stopped one.
   */
  setQuestionSource: (source: AudioSource) =>
    call<AppConfig>('set_question_source', { source }),

  // --- GPT-Live ----------------------------------------------------------------

  /** Choose who writes the answer box. Applied to a running interview too. */
  setAnswerEngine: (engine: AnswerEngineKind) =>
    call<AppConfig>('set_answer_engine', { engine }),
  /** Replace GPT-Live settings; the engine choice is left alone. */
  setLiveSettings: (settings: LiveConfig) =>
    call<AppConfig>('set_live_settings', { settings }),
  liveTelemetry: () => call<LiveTelemetry>('live_telemetry'),

  // --- live workspace ----------------------------------------------------------

  /** Everything in this interview, for a window that has just opened. */
  interviewState: () => call<InterviewState>('get_interview_state'),
  /** A closed interview read back from its log. */
  interviewRecord: (path: string) => call<InterviewState>('interview_record', { path }),
  liveSwitches: () => call<LiveSwitches>('get_live_switches'),
  /** Flip one switch; applies from the next turn, nothing restarts. */
  setLiveSwitch: (name: SwitchName, value: string) =>
    call<LiveSwitches>('set_live_switch', { name, value }),
  answerer: () => call<AnswererStatus>('get_answerer'),
  /** Classic or Agent 02, from the next turn on. */
  setAnswerer: (answerer: Answerer) => call<AnswererStatus>('set_answerer', { answerer }),
  /** This window is alive. The backend ends a session no window vouches for. */
  sessionHeartbeat: () =>
    call<{ active: boolean; epoch: number; ended: string | null }>('session_heartbeat'),
  /** Agent 02 explains this code step by step after what it is saying. */
  explainCode: (language: string, code: string) =>
    call<boolean>('explain_code', { language, code }),
  /** Training: a GPT-Live interviewer, answered by GPT-Live or by you. */
  startLiveDuplex: (candidate: DuplexCandidate, resume?: boolean) =>
    call<void>('start_live_duplex', { candidate, resume: resume ?? null }),
  /** OpenAI's voice table, for the voice pickers. */
  liveVoices: () => call<LiveVoiceInfo[]>('live_voices'),
  /** The last training, to continue or not. `null` when there is none. */
  previousTraining: () => call<PreviousTraining | null>('previous_training'),
  stopLiveDuplex: () => call<void>('stop_live_duplex'),

  // --- runs left running --------------------------------------------------------

  /** Everything that is running, in one read. */
  activeRuns: () => call<ActiveRuns>('active_runs'),
  /**
   * Stop everything, in order: Live interviewer, training, interview,
   * transcription, capture. Idempotent. Returns what is still running after.
   */
  stopAllRuns: () => call<ActiveRuns>('stop_all_runs'),
  /** Show the idle notice everywhere (bringing the main window forward), or clear it. */
  announceIdleRun: (notice: IdleRunNotice | null) => call<void>('announce_idle_run', { notice }),
  /** "Keep running" from an overlay. */
  snoozeIdleRun: () => call<void>('snooze_idle_run'),

  startTranscription: () => call<void>('start_transcription'),
  stopTranscription: () => call<void>('stop_transcription'),
  transcriptionTelemetry: () => call<TranscriptionTelemetry>('transcription_telemetry'),
  recentTranscript: (limit?: number) =>
    call<TranscriptSegment[]>('recent_transcript', { limit: limit ?? null }),
  liveTranscript: (source: AudioSource) =>
    call<LiveLine | null>('live_transcript', { source }),

  /** What a previous interview left behind, or `null` when nothing did. */
  previousRun: () => call<LeftoverRun | null>('previous_run'),
  /** Discard it deliberately, without starting anything. */
  resetPreviousRun: () => call<LeftoverRun | null>('reset_previous_run'),
  startConversation: () => call<void>('start_conversation'),
  stopConversation: () => call<void>('stop_conversation'),
  conversationTelemetry: () => call<ConversationTelemetry>('conversation_telemetry'),
  conversationState: () => call<VersionedState | null>('conversation_state'),
  screenContextStats: () => call<ScreenCacheStats>('screen_context_stats'),
  /** Look at the screen now, and let the answer path use what it sees. */
  /**
   * Capture every monitor, read them in one request and answer what is on
   * them as a new block in the Answer window.
   */
  captureScreenNow: () => call<AskOutcome>('capture_screen_now'),
  /** Ask from the ticker: typed text, a pasted image, a dropped file. */
  askWithAttachment: (request: AskRequest) =>
    call<AskOutcome>('ask_with_attachment', { request }),
  manualScreenActive: () => call<boolean>('manual_screen_active'),
  clearManualScreen: () => call<void>('clear_manual_screen'),
  /** Action name → the chord it actually got, which may be a fallback. */
  hotkeyBindings: () => call<[string, string][]>('hotkey_bindings'),

  // --- the phone mirror ------------------------------------------------------
  //
  // Note what is absent: no command sends a frame, none reaches a paired
  // phone, and none takes a device token. The phone is a display, and the
  // renderer's only powers over it are turning the mirror on, showing a code,
  // and taking a device's access away.

  bridgeStatus: () => call<BridgeStatus>('bridge_status'),
  setBridgeEnabled: (enabled: boolean) =>
    call<BridgeStatus>('set_bridge_enabled', { enabled }),
  setBridgeInterface: (address: string | null) =>
    call<BridgeStatus>('set_bridge_interface', { address }),
  /** Show a single-use code for two minutes. */
  bridgePairingCode: () => call<PairingCode>('bridge_pairing_code'),
  /** Withdraw it, rather than waiting for it to expire on screen. */
  clearBridgePairingCode: () => call<void>('clear_bridge_pairing_code'),
  bridgeDevices: () => call<PairedDevice[]>('bridge_devices'),
  revokeBridgeDevice: (deviceId: string) =>
    call<BridgeStatus>('revoke_bridge_device', { deviceId }),
  revokeAllBridgeDevices: () => call<BridgeStatus>('revoke_all_bridge_devices'),
  /** Mint a new identity. Every pairing dies; the panel says so first. */
  rotateBridgeIdentity: () => call<BridgeStatus>('rotate_bridge_identity'),

  vaultStatus: () => call<VaultStatus>('vault_status'),
  setVaultPath: (path: string | null) => call<VaultStatus>('set_vault_path', { path }),
  rescanVault: () => call<VaultStatus>('rescan_vault'),
  searchVault: (query: string, limit?: number) =>
    call<ScoredChunk[]>('search_vault', { query, limit: limit ?? null }),

  /** Everything the index holds, as notes rather than chunks. */
  vaultNotes: () => call<VaultNote[]>('vault_notes'),
  /** The notes semantic search does not cover yet, grouped by note. */
  pendingEmbeddings: () => call<PendingReport>('pending_embeddings'),
  /**
   * Embed the chosen notes now. This sends their text to the embedding
   * provider, which is the one place vault content leaves the machine.
   */
  embedNotes: (paths: string[]) => call<EmbedOutcome>('embed_notes', { paths }),
  /** Remove notes from the vault folder and from the index. Deletes the file. */
  deleteVaultNotes: (paths: string[]) => call<VaultStatus>('delete_vault_notes', { paths }),
  toolDefinitions: () => call<unknown[]>('tool_definitions'),
  runTool: (name: string, args: Record<string, unknown>) =>
    call<ToolOutcome>('run_tool', { name, arguments: args }),

  /**
   * Read a document, have a model write it up, and put it in the vault. The
   * note is indexed before this returns, so the counts are what retrieval sees.
   */
  documentImports: () => call<import('./types').ImportManifest[]>('list_document_imports'),
  ingestDocument: (path: string) => call<Ingested>('ingest_document', { path }),
  /** Write a finished interview into the vault. */
  ingestSession: (path: string) => call<Ingested>('ingest_session', { path }),
  sessionSummary: (path: string) => call<SessionSummary>('session_summary', { path }),
  /** The session that is open right now, if any. */
  currentSession: () => call<SessionSummary | null>('current_session'),

  answerTelemetry: () => call<AnswerTelemetry>('answer_telemetry'),
  speculationStats: () => call<SpeculationStats>('speculation_stats'),
  /** Report the first fragment of an answer actually reaching the screen. */
  recordVisibleAnswer: (version: number) =>
    call<void>('record_visible_answer', { version }),

  /**
   * Every recent request that left this machine, newest first, with exactly
   * which notes, transcript turns and screenshots went with it.
   */
  /**
   * Stage latencies measured so far this session. Read the sample counts
   * before the percentiles.
   */
  /**
   * Store a provider key in Windows Credential Manager. Takes effect on
   * restart, and is never returned by any command.
   */
  storeCredential: (provider: Provider, key: string) =>
    call<void>('store_credential', { provider, key }),
  removeCredential: (provider: Provider) => call<void>('remove_credential', { provider }),
  credentialVaultAvailable: () => call<boolean>('credential_vault_available'),

  /** Interview logs on disk that hold something worth recovering. */
  recoverableSessions: () => call<RecoverableSession[]>('recoverable_sessions'),
  sessionTranscript: (path: string) => call<string[]>('session_transcript', { path }),

  /** Move any overlay stranded on an unplugged display back onto a screen. */
  rescueOverlays: () => call<OverlayKind[]>('rescue_overlays'),

  benchmarkReport: () => call<BenchmarkReport>('benchmark_report'),
  /** Write the current report to the local benchmarks directory. */
  saveBenchmarkReport: (source?: string) =>
    call<string>('save_benchmark_report', { source: source ?? null }),
  benchmarkReports: () => call<string[]>('benchmark_reports'),
  clearBenchmarks: () => call<void>('clear_benchmarks'),

  outboundRequests: (limit?: number) =>
    call<OutboundRecord[]>('outbound_requests', { limit: limit ?? null }),
  clearOutboundRequests: () => call<void>('clear_outbound_requests'),
  /** What this session has cost the product in provider fees, estimated. */
  sessionCost: () => call<SessionCost>('session_cost'),

  /**
   * Choose whether this account's own provider keys are used.
   *
   * The Lifetime selector. Both tiers start on SecondBrain's keys; Lifetime may
   * switch to its own. Returns the refreshed status so the screen shows what
   * actually happened rather than what it asked for.
   */
  setPreferOwnProviderKeys: (prefer: boolean) =>
    call<CredentialStatus[]>('set_prefer_own_provider_keys', { prefer }),

  /** Every provider key the service holds. Administrators only. */
  providerKeys: () => call<ProviderKeyRecord[]>('provider_keys'),
  /**
   * Install a provider key and retire the one it replaces. Administrators only.
   *
   * The key leaves this process once, in the body of a device-signed request
   * over TLS, and is never stored here.
   */
  rotateProviderKey: (provider: Provider, key: string) =>
    call<ProviderKeyRecord>('rotate_provider_key', { provider, key }),

  startRecording: (name: string) => call<string>('start_recording', { name }),
  stopRecording: () => call<RecordingCompletion>('stop_recording'),
  recordingStatus: () => call<RecordingStatus>('recording_status'),
  /** Recordings whose segments survived a crash and were never merged. */
  unfinishedRecordings: () => call<string[]>('unfinished_recordings'),
  recoverRecording: (directory: string) =>
    call<RecordingCompletion>('recover_recording', { directory }),
  /**
   * Delete a merged recording's raw segments. `confirmed` is the user saying
   * so — without it the backend refuses, because the segments are the only
   * copy of an interview that cannot be recorded twice.
   */
  cleanupRecording: (directory: string, confirmed: boolean) =>
    call<number>('cleanup_recording', { directory, confirmed }),

  // --- training mode ---------------------------------------------------------

  /**
   * Every training mode, and whether this build can run it yet.
   *
   * The renderer never assembles this list itself: a mode whose driver has not
   * been built cannot be offered, and only the backend knows which those are.
   */
  trainingModes: () => call<TrainingModeInfo[]>('training_modes'),
  /** Training sessions this machine has run, for the list of past ones. */
  trainingSessions: () => call<TrainingSessionRef[]>('training_sessions'),
  /**
   * Start Training Mode. Brings the live session up beneath it and stands the
   * answer path down: the candidate answers the question themselves, and that
   * answer is what is captured.
   *
   * `options` is the trainer's choices — category, difficulty, whether
   * follow-ups are allowed. Omitting it starts exactly the session this
   * command started before there were any.
   */
  startTraining: (mode: TrainingMode, name?: string, options?: TrainingOptions) =>
    call<TrainingStatus>('start_training', {
      name: name ?? null,
      mode,
      options: options ?? null,
    }),
  stopTraining: () => call<TrainingStatus>('stop_training'),
  /** JobBlynt interview training: the jobs prepared in JobBlynt and their time. */
  jobblyntTrainingJobs: () => call<JobblyntTrainingJobs>('jobblynt_training_jobs'),
  jobblyntTrainingStatus: () => call<JobblyntTrainingView | null>('jobblynt_training_status'),
  /** Arms the session on JobBlynt's ledger, starts training, then starts JobBlynt's clock. */
  jobblyntTrainingStart: (jobKey: string, creditId: string, complianceMode: 'PRACTICE' | 'TRAINING', takeOver = false) =>
    call<JobblyntTrainingView>('jobblynt_training_start', { jobKey, creditId, complianceMode, takeOver }),
  jobblyntTrainingPause: () => call<JobblyntTrainingView | null>('jobblynt_training_pause'),
  jobblyntTrainingEnd: () => call<JobblyntTrainingView | null>('jobblynt_training_end'),
  /**
   * Keep this interview under the signed-in account: the transcript, and the
   * audio when there is any. Separate from filing answers into the vault --
   * an archive keeps what was asked, in order, and what it sounded like.
   */
  archiveInterview: (path: string) =>
    call<ArchivedInterview>('archive_interview', { path }),
  /** Stop sending audio and stop answering, without ending the session. */
  pauseInterview: () => call<boolean>('pause_interview'),
  resumeInterview: () => call<boolean>('resume_interview'),
  interviewPaused: () => call<boolean>('interview_paused'),
  /** Clear the conversation from every window. Display only. */
  clearConversationView: () => call<void>('clear_conversation_view'),
  /** Clear the whole run (memory, ticker, answers). Stops a running one only when confirmed. */
  clearRun: (stopRunning: boolean) => call<ClearRunOutcome>('clear_run', { stopRunning }),
  /** Put back what the last Clear removed. False when there is nothing to put back. */
  undoClearRun: () => call<boolean>('undo_clear_run'),
  clearedRunAvailable: () => call<boolean>('cleared_run_available'),
  /** "auto" follows the question; "en" / "de" answers in that language. */
  answerLanguage: () => call<string>('answer_language'),
  setAnswerLanguage: (language: string) => call<string>('set_answer_language', { language }),
  /** Training only: Agent 01 asks these questions, Agent 02 answers from their evidence. */
  loadTrainingEvidence: (contents: string, fileName: string) =>
    call<TrainingEvidenceSummary>('load_training_evidence', { contents, fileName }),
  clearTrainingEvidence: () => call<void>('clear_training_evidence'),
  trainingEvidenceSummary: () => call<TrainingEvidenceSummary | null>('training_evidence_summary'),
  pauseTraining: () => call<TrainingStatus>('pause_training'),
  resumeTraining: () => call<TrainingStatus>('resume_training'),
  trainingStatus: () => call<TrainingStatus>('training_status'),
  trainingPairs: () => call<ReviewedPair[]>('training_pairs'),

  /**
   * Approve a captured pair: write it to the vault and index it.
   *
   * `destination` overrules what the pair's own kind would have allowed, in one
   * direction only. Omitting it keeps the behaviour this command had before
   * there was a choice.
   */
  saveTrainingPair: (id: string, destination?: SaveDestination) =>
    call<ReviewedPair>('save_training_pair', { id, destination: destination ?? null }),
  updateTrainingPair: (id: string, edit: PairEdit) =>
    call<ReviewedPair>('update_training_pair', { id, edit }),
  rejectTrainingPair: (id: string) => call<void>('reject_training_pair', { id }),
  /** Fold one pair's answer into another, for a reply that arrived in halves. */
  mergeTrainingPairs: (into: string, from: string) =>
    call<ReviewedPair>('merge_training_pairs', { into, from }),
  reassignTrainingPair: (id: string, question: string) =>
    call<ReviewedPair>('reassign_training_pair', { id, question }),

  /**
   * What a model made of one pair, read on demand.
   *
   * The pair carries its own analysis, but it is written after the pair is
   * first published — one model call, off the answer path — so a row can be on
   * screen with nothing in it yet. This is how the row asks again rather than
   * leaving somebody to guess whether it is coming.
   */
  pairAnalysis: (id: string) => call<PairAnalysis | null>('pair_analysis', { id }),
  /**
   * Correct who spoke a captured answer.
   *
   * The correction that matters most: an answer recorded as the candidate's
   * that was the interviewer's is the one pairing that must never become
   * something they claim to know.
   */
  setPairSpeaker: (id: string, speaker: Speaker) =>
    call<ReviewedPair>('set_pair_speaker', { id, speaker }),
  /** File a pair under a different subject, from the nine of spec §5. */
  setPairCategory: (id: string, category: VoiceCategory) =>
    call<ReviewedPair>('set_pair_category', { id, category }),
  /**
   * Say whether this answer may teach how the candidate speaks.
   *
   * Invariant 4: generated text never trains the voice profile without a human,
   * and this is the human. It decides style only — nothing here widens what an
   * answer is allowed to claim.
   */
  setPairVoiceApproved: (id: string, approved: boolean) =>
    call<ReviewedPair>('set_pair_voice_approved', { id, approved }),
  /** Remove a trained note from the vault and the index. */
  deleteTrainingEntry: (path: string) => call<void>('delete_training_entry', { path }),
  reindexTrainingEntries: () => call<VaultStatus>('reindex_training_entries'),

  // --- calibration -----------------------------------------------------------

  /**
   * What is checked before a session is worth starting, and what is wrong.
   *
   * Reason codes and values only. Every sentence a candidate reads about this
   * is written in `types.ts`, because "input level below threshold" is not
   * something to put in front of somebody the week before an interview.
   */
  trainingPreflight: () => call<TrainingPreflight>('training_preflight'),
  /** The shipped passages for one calibration, in the order they are read. */
  calibrationScripts: (kind: CalibrationKind) =>
    call<CalibrationScript[]>('calibration_scripts', { kind }),
  startCalibration: (kind: CalibrationKind) =>
    call<TrainingStatus>('start_calibration', { kind }),
  /**
   * Where the running calibration is, or `null` if none is running.
   *
   * Read on mount rather than remembered: the Training tab unmounts when
   * somebody looks at another one, and a session outlives the panel.
   */
  calibrationState: () => call<CalibrationStep | null>('calibration_state'),
  /** Close the passage on screen and hand back the next, or `null` at the end. */
  calibrationAdvance: () => call<CalibrationStep | null>('calibration_advance'),
  /**
   * What the last finished calibration came to.
   *
   * The most recently finished one rather than the running one, so it survives
   * the panel unmounting and can be looked at again afterwards. It is also the
   * only place the final passage's measurement exists: a step carries the
   * result of the passage before it, and the last passage has no step after it.
   */
  calibrationSummary: () => call<CalibrationSummary | null>('calibration_summary'),

  // --- category readiness and guided training --------------------------------
  //
  // Codes and numbers, the same as preflight: the backend reports what it
  // measured and which subject it picked, and every sentence a candidate reads
  // about either is written in `types.ts`.

  /** Where each subject stands, and what would move it. Spec §6 and §12. */
  categoryReadiness: () => call<CategoryReadiness[]>('category_readiness'),
  /**
   * Today's recommended session, built from that.
   *
   * `role` is the job being trained for, which is what the questions are
   * written against. Omitting it plans against interviewing in general.
   */
  trainingPlan: (role?: string) => call<TrainingPlan>('training_plan', { role: role ?? null }),
  /**
   * The next question to put on screen.
   *
   * Written by a model rather than taken from a list, so this can fail — and
   * when it does the renderer says so instead of showing something canned.
   */
  nextTrainingQuestion: () => call<TrainingQuestion>('next_training_question'),
  /** Put the question on screen aside and ask a different one. */
  skipTrainingQuestion: () => call<TrainingQuestion>('skip_training_question'),
  /**
   * The question a running guided session is waiting on, or `null` if none is.
   *
   * Here for the reason `calibration_state` is: the Training tab unmounts when
   * somebody looks at another one, and the session outlives the panel.
   */
  guidedState: () => call<TrainingQuestion | null>('guided_state'),


  // --- drills and the answer-improvement loop --------------------------------
  //
  // Codes and measurements, as everywhere else in training: the backend says
  // which drill, which shape, which listener and what it measured, and every
  // sentence a candidate reads about any of it is written in `types.ts`.

  /**
   * Start a drill on one question — spec §9.4 to §9.6.
   *
   * Starts the session itself, the way `start_calibration` does. `question` is
   * the one to work over; omitting it leaves the choice to the backend, which
   * writes one against the subject that has the least behind it.
   */
  startDrill: (kind: DrillKind, question?: string) =>
    call<TrainingStatus>('start_drill', { kind, question: question ?? null }),
  /**
   * Close the answer on screen and hand back the next, or `null` at the end.
   *
   * The next step carries the measurement of the answer just given. The last
   * answer of a run therefore has no step to travel on — `drillSummary` is
   * where it arrives instead.
   */
  drillStep: () => call<DrillStep | null>('drill_step'),
  /**
   * What the whole drill came to, including the answer no step carried.
   *
   * Read from the session file, so it survives the panel unmounting, the run
   * ending and the application restarting — and it is the newest drill rather
   * than the newest finished one, because a run somebody abandoned half way is
   * still the last thing they did and the answers they did give are measured.
   */
  drillSummary: () => call<DrillSummary | null>('drill_summary'),
  /**
   * Where the running drill is, or `null` if none is running.
   *
   * Here for the reason `calibration_state` and `guided_state` are: the
   * Training tab unmounts when somebody looks at another one, and the session
   * outlives the panel.
   */
  drillState: () => call<DrillStep | null>('drill_state'),
  /**
   * Compare the wording on file against the wording the candidate would use —
   * spec §4.7.
   *
   * `spoken` is theirs, typed or dictated. The difference is measured rather
   * than judged, and it is the candidate's version that teaches: spec §8 is
   * explicit that this loop may never be closed with wording this application
   * produced and nobody touched.
   */
  answerImprovement: (id: string, spoken: string) =>
    call<StyleDelta>('answer_improvement', { id, spoken }),
  // --- the report and the metrics --------------------------------------------

  /**
   * What one training session came to — spec §7 step 9.
   *
   * `session` names one; omitting it means the most recent session that
   * actually finished, which is what the panel wants the moment somebody stops
   * one. `null` is an ordinary answer rather than a failure: no session has
   * finished yet, or the one asked for ended without reaching the write. The
   * backend does not reconstruct a missing report — the readiness and the plan
   * in it are statements about a moment that has passed, and rebuilding them
   * would put today's numbers under yesterday's date.
   */
  trainingReport: (session?: string) =>
    call<TrainingReport | null>('training_report', { session: session ?? null }),
  /**
   * The numbers that say whether training is working — spec §18.
   *
   * For the Diagnostics tab rather than for the candidate. A system timing
   * nothing has exercised comes back `null`, and is shown as not measured
   * rather than as nought milliseconds.
   */
  trainingMetrics: () => call<TrainingMetrics>('training_metrics'),

  // --- drift, and what is kept -----------------------------------------------
  //
  // Spec §9.8, §11.3 and §14. The last of these four is the last line of the
  // trainer's action list; every one of them is a state, not a sentence, and
  // the words a person reads about it are written once in `types.ts`.

  /**
   * Whether recent speech still matches the stored style — spec §9.8.
   *
   * Arithmetic over measurements that already exist, off the hot path, so this
   * is a read rather than a job. `insufficient_recent_data` is one of the four
   * answers rather than a failure: on a fresh install it is the true one.
   */
  voiceDrift: () => call<DriftReport>('voice_drift'),
  /**
   * Every training session on this machine, as portable JSON.
   *
   * Returns the copy rather than writing a file: it is a record of somebody
   * talking, and where that ends up is their decision rather than this
   * application's.
   */
  exportTrainingData: () => call<string>('export_training_data'),
  /**
   * Put a copy back.
   *
   * A merge rather than a replacement: a sitting already here under the same
   * name is overwritten, and everything else stays. The counts come back
   * because an import that skipped four sessions has to be able to say so.
   */
  importTrainingData: (archive: string) =>
    call<TrainingImport>('import_training_data', { archive }),
  /** Delete one recorded sitting. Approved answers live elsewhere and stay. */
  deleteTrainingSession: (session: string) =>
    call<void>('delete_training_session', { session }),
  /**
   * Acceptance criterion 17, and the last line of the trainer's list.
   *
   * This one, the import and the delete are all refused while a session is
   * running: they rewrite files an open transcript is being appended to. The
   * panel disables them rather than letting somebody meet that as an error.
   */
  resetTrainingData: () => call<void>('reset_training_data'),

  // --- candidate voice -------------------------------------------------------
  //
  // Style, never evidence. None of these can widen what an answer is allowed to
  // claim about the candidate; they decide how it is worded. The backend keeps
  // the two apart structurally, and the panel repeats it where somebody might
  // reasonably assume otherwise.

  voiceProfile: () => call<VoiceProfileSummary>('voice_profile'),
  /** Every stored sample, newest first, including the rejected ones. */
  voiceExamples: () => call<VoiceExample[]>('voice_examples'),
  /** Turn personal voice off without forgetting what was learned. */
  setVoiceEnabled: (enabled: boolean) =>
    call<VoiceProfileSummary>('set_voice_enabled', { enabled }),
  /**
   * Choose the voice interviews are answered in.
   *
   * `null` hands the decision back to the profile, which answers Neutral until
   * it has enough behind it to speak for somebody.
   */
  setAnswerVoice: (voice: AnswerVoice | null) =>
    call<VoiceProfileSummary>('set_answer_voice', { voice }),
  /**
   * Overrule the measured answer length, or hand the decision back to it.
   *
   * An explicit setting outranks the learned style, which is the one place the
   * two can disagree.
   */
  setAnswerLength: (length: AnswerLength) =>
    call<VoiceProfileSummary>('set_answer_length', { length }),
  rebuildVoiceProfile: () => call<VoiceProfileSummary>('rebuild_voice_profile'),
  /** Forget the profile and every sample behind it. Not reversible. */
  resetVoiceProfile: () => call<VoiceProfileSummary>('reset_voice_profile'),
  setVoiceSampleApproved: (id: string, approved: boolean) =>
    call<VoiceProfileSummary>('set_voice_sample_approved', { id, approved }),
  deleteVoiceSample: (id: string) =>
    call<VoiceProfileSummary>('delete_voice_sample', { id }),
  /**
   * "Sounds like me": keep a generated answer as a model of your phrasing.
   *
   * Style only. The answer is not written to the vault and cannot ground a
   * personal claim later — approving how something sounded is not agreeing that
   * it happened.
   */
  approveVoiceSample: (question: string, answer: string, category?: string) =>
    call<VoiceProfileSummary>('approve_voice_sample', {
      question,
      answer,
      category: category ?? null,
    }),
  /** Add writing or speech of your own. */
  importVoiceSample: (question: string, answer: string, category?: string) =>
    call<VoiceProfileSummary>('import_voice_sample', {
      question,
      answer,
      category: category ?? null,
    }),
  /** Learn from every exchange this training session has already filed. */
  trainVoiceFromSession: () => call<VoiceProfileSummary>('train_voice_from_session'),
  exportVoiceProfile: () => call<string>('export_voice_profile'),
  importVoiceProfile: (profile: string) =>
    call<VoiceProfileSummary>('import_voice_profile', { profile }),

  // --- sign in / sign up ---------------------------------------------------
  //
  // Every one of these resolves to an `AuthStatus`, which carries no token.
  // The browser is opened by the backend rather than by handing a URL back
  // here, so an authorization URL never reaches the renderer.

  authStatus: () => call<AuthStatus>('auth_status'),
  /** Opens the system browser at the sign-in form. Returns immediately. */
  authSignIn: () => call<AuthStatus>('auth_sign_in'),
  /** The same flow, entered at the registration form. */
  authSignUp: () => call<AuthStatus>('auth_sign_up'),
  authCancel: () => call<AuthStatus>('auth_cancel'),
  authSignOut: () => call<AuthStatus>('auth_sign_out'),
  /** Retry the launch check-in. No browser: the stored session is still there. */
  authRetry: () => call<AuthStatus>('auth_retry'),

  // Billing. Every one of these resolves to a `BillingSnapshot` or a plain
  // identifier — never a token, a capability, or a Stripe object. Checkout is
  // opened by Rust in the system browser, so no URL crosses this boundary
  // either: there is nothing here to swap for a lookalike page.
  billingStatus: () => call<BillingSnapshot>('billing_status'),
  billingRefresh: () => call<BillingSnapshot>('billing_refresh'),
  billingActivateDevice: (transfer: boolean) =>
    call<BillingSnapshot>('billing_activate_device', { transfer }),
  billingOpenCheckout: (tier: BillingTier, paymentMethod: PaymentMethod = 'card') =>
    call<string>('billing_open_checkout', { tier, paymentMethod }),
  billingCheckoutState: (attemptId: string) => call<string>('billing_checkout_state', { attemptId }),
  billingOpenPortal: () => call<void>('billing_open_portal'),
  billingReopenCheckout: () => call<void>('billing_reopen_checkout'),
  billingCancelCheckout: () => call<void>('billing_cancel_checkout'),
};

/** Human-readable message for anything thrown by {@link api}. */
export function describeError(error: unknown): string {
  if (error instanceof IpcError) return error.message;
  if (error instanceof Error) return error.message;
  return String(error);
}
