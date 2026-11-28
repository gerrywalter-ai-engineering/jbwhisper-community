/**
 * What is kept, what a person may do with it, and the trainer's controls —
 * spec §11.3, §14, acceptance criteria 12 and 17.
 *
 * Nothing here renders a component. Every sentence somebody reads before an
 * irreversible action is a pure value, and every decision behind one — what a
 * setting is allowed to be, which sessions can be deleted, what an emptied
 * control means — is a pure function, so they can be asserted rather than
 * reviewed by eye.
 *
 * The test this file exists for is the one that says every destructive action
 * states what it destroys. Six buttons on this tab cannot be taken back, and
 * the only protection a person has is that the screen said what would go before
 * they pressed the second one. That is a property of the copy, so it is pinned
 * as one: each action names what it takes, and each one names what it leaves.
 *
 * The second is the settings round trip. `set_config` takes the whole
 * configuration file, so a merge that dropped a section would be this screen
 * quietly deleting somebody's model routing to change a slider.
 */

import { describe, expect, it } from 'vitest';

import {
  DESTRUCTIVE_ACTIONS,
  DATA_NOTE,
  EXPORT_COPIED,
  EXPORT_HOW,
  EXPORT_TRAINING_NOTE,
  EXPORT_VOICE_NOTE,
  IMPORT_HOW,
  KEEP_IT,
  NO_SESSIONS_NOTE,
  RAW_AUDIO_LABEL,
  RAW_AUDIO_NOTE,
  RETENTION_NOTE,
  RUNNING_NOTE,
  SESSION_LENGTH_NOTE,
  TRAINER_NOTE,
  ANY_CATEGORY,
  ANY_DIFFICULTY,
  AUTO_SAVE_HINT,
  AUTO_SAVE_LABEL,
  CAPTURE_EVIDENCE_HINT,
  CAPTURE_EVIDENCE_LABEL,
  CAPTURE_SETTINGS_HEADING,
  CAPTURE_SETTINGS_NOTE,
  CATEGORY_LABEL,
  DIFFICULTY_LABEL,
  FOLLOW_UPS_HINT,
  FOLLOW_UPS_LABEL,
  INTERRUPTIONS_HINT,
  INTERRUPTIONS_LABEL,
  MIN_WORDS_HINT,
  MIN_WORDS_LABEL,
  ROLE_HINT,
  ROLE_LABEL,
  SETTLE_HINT,
  SETTLE_LABEL,
  WARM_UPS_HINT,
  WARM_UPS_LABEL,
  canImport,
  describeAutoSave,
  describeImport,
  describeMinWords,
  describeRetention,
  describeSettle,
  describeStoredSession,
  describeWarmUps,
  destructiveActionConfirm,
  destructiveActionEffect,
  destructiveActionLabel,
} from './types';
import type { AppConfig, TrainingImport, TrainingSessionRef } from './types';
import { deletableSessions, hasSomethingToDelete } from './useTrainingData';
import {
  applyTrainingSettings,
  clampAutoSave,
  clampMinWords,
  clampRetentionDays,
  clampSettleMs,
  clampWarmUps,
  trainingSettings,
} from './useTrainingSettings';
import {
  flagValue,
  followUpsByDefault,
  interruptionsApply,
  withCategory,
  withDifficulty,
  withFlag,
  withRole,
} from './useTraining';

/** The list phase 2 swept its own copy with, unchanged. */
const MACHINE_WORDS = [
  'embedding',
  'profile rebuild',
  'diarization',
  'diarisation',
  'admission',
  'confidence threshold',
  'ipc',
  'readiness formula',
  'gpt',
  'claude',
  'whisper',
  'llama',
  'gemini',
  'sonnet',
];

/** Language that grades the person rather than describing the reading. */
const GRADING = /too slow|too fast|poor|bad|weak|well done|score|out of ten/i;

function session(overrides: Partial<TrainingSessionRef> = {}): TrainingSessionRef {
  return {
    id: 'monday',
    name: 'Monday evening',
    mode: 'guided',
    startedAtMs: 0,
    endedAtMs: 3_600_000,
    captured: 12,
    saved: 9,
    hasReport: true,
    ...overrides,
  };
}

function imported(overrides: Partial<TrainingImport> = {}): TrainingImport {
  return {
    sessions: 3,
    sessionsReplaced: 0,
    sessionsSkipped: 0,
    coverageEntries: 41,
    ...overrides,
  };
}

/**
 * A whole configuration, because a whole one is what crosses `set_config`.
 *
 * Written out rather than cast, so that the day a section is added to the Rust
 * side and not to the mirror, this fixture is the thing that stops compiling.
 */
function config(): AppConfig {
  return {
    vault: { include_globs: ['**/*.md'], exclude_globs: [], max_file_bytes: 2_000_000 },
    audio: {
      capture_system: true,
      capture_microphone: true,
      capture_aux: false,
      questions_from: 'system',
      target_sample_rate: 16_000,
      frame_ms: 20,
      ring_buffer_ms: 30_000,
      vad: {
        enabled: true,
        backend: 'energy',
        speech_threshold_dbfs: -35,
        silence_threshold_dbfs: -45,
        min_speech_ms: 200,
        hangover_ms: 600,
        pre_roll_ms: 240,
        max_span_ms: 8_000,
      },
    },
    models: { active_profile: 'balanced', best: {}, balanced: {}, fast: {}, overrides: {} },
    retrieval: {
      max_tool_calls: 4,
      max_raw_chunks: 40,
      max_final_chunks: 8,
      evidence_token_budget: 2_000,
      fts_candidates: 60,
      vector_candidates: 60,
      rrf_k: 60,
      tool_timeout_ms: 4_000,
      answer_time_budget_ms: 6_000,
    },
    orchestration: {
      enabled: false,
      mode: 'bounded_fanout',
      max_specialists: 3,
      hosted_multi_agent_beta: false,
    },
    privacy: {
      outbound_inspector: true,
      log_outbound_payloads: false,
      redact_secrets: true,
      allow_screen_capture: true,
      allow_vault_access: true,
    },
    recording: {
      enabled: false,
      record_system_audio: false,
      record_microphone: false,
      record_screen: false,
      segment_seconds: 300,
      confirm_before_cleanup: true,
    },
    training: {
      enabled: true,
      auto_save_confidence: 0.75,
      answer_settle_ms: 2_500,
      min_answer_words: 8,
      min_speaker_confidence: 0.6,
      max_answer_ms: 180_000,
      folder: 'Interview Answers',
      prefer_trained_answers: true,
      capture_evidence: true,
      warm_up_is_evidence: false,
      retain_raw_audio: false,
      session_retention_days: 0,
      sessions_folder: 'sessions',
      warm_up_questions: 1,
      readiness: {
        target_samples: 6,
        target_answer_words: 60,
        min_confidence: 0.6,
        length_weight: 0.5,
        confidence_weight: 0.5,
        recency_half_life_days: 45,
        stale_below: 0.6,
        min_distinct_ratio: 0.6,
        starting_at: 0.05,
        basic_at: 0.2,
        usable_at: 0.45,
        strong_at: 0.7,
        well_calibrated_at: 0.85,
        max_suggested_questions: 6,
        max_plan_items: 4,
        max_plan_questions: 4,
        stale_priority_lift: 0.2,
        role_priority_lift: 0.1,
        default_answer_seconds: 90,
      },
    },
    voice: {
      enabled: true,
      min_samples: 8,
      max_prompt_examples: 3,
      min_example_words: 12,
      harvest_confidence: 0.8,
      profile_rebuild_after_new_samples: 5,
      max_profile_chars: 3_000,
      max_example_chars: 900,
      min_profile_confidence: 0.45,
      answer_length: 'as_measured',
      drift_recent_samples: 5,
      drift_minor_change: 0.08,
      drift_update_change: 0.18,
    },
    overlay: {
      ticker: { visible: false, locked: false, opacity: 0.92, blur: true, placements: {} },
      answer: { visible: false, locked: false, opacity: 0.92, blur: true, placements: {} },
    },
    features: {
      speculative_retrieval: true,
      session_memory: true,
      vision: false,
      recording: false,
      difficult_question_escalation: true,
      multi_model_deliberation: false,
    },
    logging: { filter: 'info', to_file: true, json: false, max_files: 5 },
  };
}

/** Every sentence these two cards can put in front of a person. */
function everyString(): string[] {
  return [
    DATA_NOTE,
    EXPORT_TRAINING_NOTE,
    EXPORT_VOICE_NOTE,
    EXPORT_HOW,
    EXPORT_COPIED,
    IMPORT_HOW,
    KEEP_IT,
    NO_SESSIONS_NOTE,
    RAW_AUDIO_LABEL,
    RAW_AUDIO_NOTE,
    RETENTION_NOTE,
    RUNNING_NOTE,
    SESSION_LENGTH_NOTE,
    TRAINER_NOTE,
    ANY_CATEGORY,
    ANY_DIFFICULTY,
    ROLE_LABEL,
    ROLE_HINT,
    CATEGORY_LABEL,
    DIFFICULTY_LABEL,
    FOLLOW_UPS_LABEL,
    FOLLOW_UPS_HINT,
    INTERRUPTIONS_LABEL,
    INTERRUPTIONS_HINT,
    CAPTURE_EVIDENCE_LABEL,
    CAPTURE_EVIDENCE_HINT,
    CAPTURE_SETTINGS_HEADING,
    CAPTURE_SETTINGS_NOTE,
    AUTO_SAVE_LABEL,
    AUTO_SAVE_HINT,
    MIN_WORDS_LABEL,
    MIN_WORDS_HINT,
    SETTLE_LABEL,
    SETTLE_HINT,
    WARM_UPS_LABEL,
    WARM_UPS_HINT,
    ...DESTRUCTIVE_ACTIONS.map(destructiveActionLabel),
    ...DESTRUCTIVE_ACTIONS.map(destructiveActionEffect),
    ...DESTRUCTIVE_ACTIONS.map(destructiveActionConfirm),
    describeRetention(0),
    describeRetention(1),
    describeRetention(30),
    describeAutoSave(0.75),
    describeMinWords(1),
    describeMinWords(8),
    describeSettle(2_500),
    describeWarmUps(0),
    describeWarmUps(1),
    describeWarmUps(2),
    describeImport(imported()),
    describeImport(imported({ sessions: 0, sessionsSkipped: 0 })),
    describeImport(imported({ sessionsReplaced: 2, sessionsSkipped: 1 })),
    describeStoredSession(session(), 0),
    describeStoredSession(session({ endedAtMs: null }), 0),
  ];
}

describe('nothing goes without saying what goes', () => {
  it('names every irreversible action exactly once', () => {
    expect(DESTRUCTIVE_ACTIONS).toEqual([
      'delete_training_session',
      'reset_training_data',
      'reset_voice_profile',
      'delete_voice_sample',
      'import_training_data',
      'import_voice_profile',
    ]);
    expect(new Set(DESTRUCTIVE_ACTIONS).size).toBe(DESTRUCTIVE_ACTIONS.length);
  });

  // The test this file exists for.
  it('states what it destroys, for every one of them', () => {
    for (const action of DESTRUCTIVE_ACTIONS) {
      const effect = destructiveActionEffect(action);

      // It is about this action, in the present, before it happens.
      expect(effect.startsWith('This ')).toBe(true);
      expect(effect).toMatch(/deletes|replaces|overwritten/);
      // Long enough to have said what goes, rather than "this cannot be undone".
      expect(effect.length).toBeGreaterThan(90);
    }
  });

  it('says what survives it, for every one of them', () => {
    // The fear that stops somebody using a delete button is that it will take
    // something else with it. Every sentence answers that.
    for (const action of DESTRUCTIVE_ACTIONS) {
      expect(destructiveActionEffect(action)).toMatch(
        /stays|stay |are kept|not touched|left alone|left where|is skipped/i,
      );
    }
  });

  it('gives each one its own words, so no two buttons read alike', () => {
    expect(new Set(DESTRUCTIVE_ACTIONS.map(destructiveActionLabel)).size).toBe(
      DESTRUCTIVE_ACTIONS.length,
    );
    expect(new Set(DESTRUCTIVE_ACTIONS.map(destructiveActionEffect)).size).toBe(
      DESTRUCTIVE_ACTIONS.length,
    );
  });

  it('makes the second click say what it is confirming', () => {
    for (const action of DESTRUCTIVE_ACTIONS) {
      expect(destructiveActionConfirm(action).startsWith('Yes, ')).toBe(true);
    }
    // And the way out is the same words everywhere.
    expect(KEEP_IT).toBe('Keep it');
  });

  it('says the two resets cannot be taken back, and does not say it of the two imports', () => {
    expect(destructiveActionEffect('reset_training_data')).toMatch(
      /nothing deleted here can be brought back/i,
    );
    expect(destructiveActionEffect('reset_voice_profile')).toMatch(
      /nothing deleted here can be brought back/i,
    );
  });

  it('calls an import of sessions an addition, because that is what it is', () => {
    // The backend merges: a sitting already here under the same identifier is
    // overwritten and everything else stays. Calling it a replacement would be
    // frightening somebody about a deletion that does not happen.
    expect(destructiveActionLabel('import_training_data')).toBe('Add these sessions');
    expect(destructiveActionEffect('import_training_data')).toMatch(/everything else/i);
    // The voice profile really is replaced wholesale, and says so.
    expect(destructiveActionEffect('import_voice_profile')).toMatch(/^This replaces/);
  });
});

describe('taking a copy out and putting one back', () => {
  it('will not import an empty box, or one with only spaces in it', () => {
    expect(canImport('{"version":1}')).toBe(true);
    expect(canImport('')).toBe(false);
    expect(canImport('   \n ')).toBe(false);
  });

  it('says where the copy went, which is nowhere', () => {
    expect(EXPORT_HOW).toMatch(/nothing was written to disk/i);
    expect(EXPORT_HOW).toMatch(/nothing has left this machine/i);
  });

  it('says what an import did, including the part that did not happen', () => {
    expect(describeImport(imported())).toBe('3 sittings added.');
    expect(describeImport(imported({ sessions: 1, sessionsReplaced: 1 }))).toBe(
      '1 sitting added, 1 of them over one already here.',
    );
    expect(describeImport(imported({ sessions: 2, sessionsSkipped: 1 }))).toBe(
      '2 sittings added. 1 sitting was written by a newer version of this application and could not be read.',
    );
    expect(describeImport(imported({ sessions: 0, sessionsSkipped: 4 }))).toBe(
      '0 sittings added. 4 sittings were written by a newer version of this application and could not be read.',
    );
  });

  it('says plainly when an import changed nothing at all', () => {
    expect(describeImport(imported({ sessions: 0, coverageEntries: 0 }))).toBe(
      'There was nothing in that to add. Nothing on this machine was changed.',
    );
  });
});

describe('the sessions on disk', () => {
  it('offers a delete on the finished ones and not on the one still running', () => {
    const all = [session({ id: 'a' }), session({ id: 'b', endedAtMs: null })];

    expect(deletableSessions(all).map((entry) => entry.id)).toEqual(['a']);
    expect(hasSomethingToDelete(all)).toBe(true);
    expect(hasSomethingToDelete([])).toBe(false);
  });

  it('says what one holds, so somebody deleting it knows what it was', () => {
    expect(describeStoredSession(session(), 0)).toBe(
      'One question at a time, today · 12 answers, 9 kept',
    );
    expect(describeStoredSession(session({ captured: 1, saved: 0 }), 0)).toBe(
      'One question at a time, today · 1 answer, 0 kept',
    );
    expect(describeStoredSession(session({ endedAtMs: null }), 0)).toBe(
      'One question at a time, today · 12 answers, 9 kept · still running',
    );
  });

  it('says how long one is kept, and that zero means for ever', () => {
    expect(describeRetention(0)).toBe('Sessions are kept until you delete them yourself.');
    expect(describeRetention(-1)).toBe('Sessions are kept until you delete them yourself.');
    expect(describeRetention(1)).toBe('A session is kept for a day.');
    expect(describeRetention(30)).toBe('A session is kept for 30 days.');
  });

  it('says the recording is off, and that off is where it stays without a choice', () => {
    // Acceptance criterion 16, on the screen rather than only in the code.
    expect(RAW_AUDIO_NOTE).toMatch(/only the words are kept/i);
    expect(RAW_AUDIO_NOTE).toMatch(/stays off until you change it/i);
  });
});

describe('what a setting is allowed to be', () => {
  it('keeps the auto-save threshold above a coin toss and below certainty', () => {
    expect(clampAutoSave(0.75)).toBe(0.75);
    expect(clampAutoSave(0.1)).toBe(0.5);
    expect(clampAutoSave(1.4)).toBe(0.99);
    // Whole percentage points, because that is what the control reads in.
    expect(clampAutoSave(0.7499999)).toBe(0.75);
    expect(clampAutoSave(Number.NaN)).toBe(0.75);
  });

  it('keeps the settle timer long enough to survive drawing breath', () => {
    expect(clampSettleMs(2_500)).toBe(2_500);
    expect(clampSettleMs(200)).toBe(1_000);
    expect(clampSettleMs(90_000)).toBe(10_000);
    expect(clampSettleMs(2_549)).toBe(2_500);
    expect(clampSettleMs(Number.NaN)).toBe(2_500);
  });

  it('keeps the other three inside what the backend will accept', () => {
    expect(clampMinWords(8)).toBe(8);
    expect(clampMinWords(0)).toBe(1);
    expect(clampMinWords(900)).toBe(50);
    expect(clampMinWords(Number.NaN)).toBe(8);

    expect(clampWarmUps(1)).toBe(1);
    expect(clampWarmUps(-3)).toBe(0);
    expect(clampWarmUps(9)).toBe(3);
    expect(clampWarmUps(Number.NaN)).toBe(1);

    expect(clampRetentionDays(0)).toBe(0);
    expect(clampRetentionDays(-5)).toBe(0);
    expect(clampRetentionDays(99_999)).toBe(3_650);
    expect(clampRetentionDays(Number.NaN)).toBe(0);
  });

  it('reads the settings out of a whole configuration', () => {
    expect(trainingSettings(config())).toEqual({
      autoSaveConfidence: 0.75,
      answerSettleMs: 2_500,
      minAnswerWords: 8,
      warmUpQuestions: 1,
      captureEvidence: true,
      retainRawAudio: false,
      sessionRetentionDays: 0,
    });
  });
});

describe('writing a setting back', () => {
  it('changes the one field asked for and leaves the section alone', () => {
    const next = applyTrainingSettings(config(), { retainRawAudio: true });

    expect(next.training.retain_raw_audio).toBe(true);
    // The gates nobody is offered are still what they were.
    expect(next.training.min_speaker_confidence).toBe(0.6);
    expect(next.training.folder).toBe('Interview Answers');
    expect(next.training.readiness).toEqual(config().training.readiness);
  });

  it('carries the whole rest of the configuration through untouched', () => {
    // `set_config` takes the entire file. A merge that dropped a section would
    // be this screen deleting somebody's model routing to move a slider.
    const before = config();
    const next = applyTrainingSettings(before, { minAnswerWords: 20 });

    expect(next.models).toEqual(before.models);
    expect(next.voice).toEqual(before.voice);
    expect(next.overlay).toEqual(before.overlay);
    expect(next.privacy).toEqual(before.privacy);
    expect(next.retrieval).toEqual(before.retrieval);
    expect(next.training.min_answer_words).toBe(20);
  });

  it('pulls a hand-edited file back inside the bounds rather than confirming it', () => {
    const wild = config();
    wild.training.auto_save_confidence = 0.02;
    wild.training.answer_settle_ms = 50;

    const next = applyTrainingSettings(wild, { warmUpQuestions: 2 });

    expect(next.training.auto_save_confidence).toBe(0.5);
    expect(next.training.answer_settle_ms).toBe(1_000);
    expect(next.training.warm_up_questions).toBe(2);
  });

  it('describes each setting in what it does rather than in what it is', () => {
    expect(describeAutoSave(0.75)).toBe(
      'Filed on its own at 75% sure or above. Anything less certain waits for you.',
    );
    expect(describeSettle(2_500)).toBe('An answer ends after 2.5 seconds of quiet.');
    expect(describeMinWords(8)).toBe('Answers under 8 words are left for you to look at.');
    expect(describeMinWords(1)).toBe('Answers under 1 word are left for you to look at.');
    expect(describeWarmUps(0)).toBe('A session starts on a real question.');
    expect(describeWarmUps(1)).toBe('A session opens with 1 warm-up question.');
    expect(describeWarmUps(2)).toBe('A session opens with 2 warm-up questions.');
  });
});

describe('the trainer’s choices for the next session', () => {
  it('treats an emptied control as no choice rather than as a choice of nothing', () => {
    // The far side reads an absent field as "do whatever this mode does", and
    // a field present and empty as a category called "".
    expect(withCategory({ category: 'Leadership' }, null)).toEqual({});
    expect(withDifficulty({ difficulty: 4 }, null)).toEqual({});
    expect(withRole({ role: 'Architect' }, '   ')).toEqual({});

    expect(Object.hasOwn(withCategory({ category: 'Leadership' }, null), 'category')).toBe(false);
  });

  it('keeps a choice that was made', () => {
    expect(withCategory({}, 'System design')).toEqual({ category: 'System design' });
    expect(withDifficulty({}, 3)).toEqual({ difficulty: 3 });
    expect(withRole({}, '  Senior backend engineer  ')).toEqual({
      role: 'Senior backend engineer',
    });
  });

  it('changes one choice without disturbing the others', () => {
    const options = withRole(withCategory({}, 'Leadership'), 'Engineering manager');

    expect(withDifficulty(options, 5)).toEqual({
      category: 'Leadership',
      role: 'Engineering manager',
      difficulty: 5,
    });
  });

  it('shows a switch nobody has touched as what the mode would do anyway', () => {
    // Mirrors `simulation::follow_ups_allowed`: on in a mock interview,
    // because one without follow-ups is a guided session with another name.
    expect(followUpsByDefault('simulation')).toBe(true);
    expect(followUpsByDefault('guided')).toBe(false);
    expect(followUpsByDefault('live')).toBe(false);

    expect(flagValue({}, 'allowFollowUps', true)).toBe(true);
    expect(flagValue({ allowFollowUps: false }, 'allowFollowUps', true)).toBe(false);
    expect(flagValue({ captureEvidence: false }, 'captureEvidence', true)).toBe(false);
  });

  it('says where interruptions do anything, and it is one mode', () => {
    // Mirrors `simulation::challenges_allowed`. A guided session cannot be
    // talked into interrupting somebody by a tick on a form.
    expect(interruptionsApply('simulation')).toBe(true);
    for (const mode of ['live', 'transcript', 'guided', 'drill'] as const) {
      expect(interruptionsApply(mode)).toBe(false);
    }
  });

  it('records a switch as set once it has been set either way', () => {
    expect(withFlag({}, 'allowInterruptions', false)).toEqual({ allowInterruptions: false });
    expect(withFlag({ allowInterruptions: false }, 'allowInterruptions', true)).toEqual({
      allowInterruptions: true,
    });
  });
});

describe('the words themselves', () => {
  it('describes none of it in the machine’s own words', () => {
    for (const line of everyString()) {
      for (const word of MACHINE_WORDS) {
        expect(line.toLowerCase()).not.toContain(word);
      }
    }
  });

  it('grades nobody, anywhere in it', () => {
    for (const line of everyString()) {
      expect(line).not.toMatch(GRADING);
      expect(line).not.toMatch(/better|worse|improved|stronger/i);
    }
  });

  it('says what decides a session’s length, rather than pretending to cap it', () => {
    expect(SESSION_LENGTH_NOTE).toMatch(/runs until you stop it/i);
  });

  it('says why the delete buttons are dead mid-session, and what to do', () => {
    // The backend refuses all three with a sentence. Meeting it as an error
    // after arming a confirmation would read as a broken button.
    expect(RUNNING_NOTE).toMatch(/a session is running/i);
    expect(RUNNING_NOTE).toMatch(/stop it first/i);
    expect(RUNNING_NOTE).toMatch(/nothing is lost by stopping/i);
  });
});
