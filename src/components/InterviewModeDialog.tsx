/**
 * What this interview is allowed to do, asked before it starts.
 *
 * The question here is not "which features do you want" — that is settings. It
 * is "what kind of situation are you about to be in", and the capability list
 * follows from the answer. Somebody who picks Restricted Live is not being
 * punished; they are saying they have not established that AI assistance is
 * permitted, which is a perfectly ordinary thing to be true.
 *
 * Two rules the layout exists to serve:
 *
 * The withheld capabilities are shown, not hidden. A mode that silently drops
 * what you asked for teaches you to distrust the whole screen. The list comes
 * from the backend's own clamp, so it is what will happen rather than a second
 * guess at it.
 *
 * Nothing here is called "Verified" on the strength of a checkbox. The mode is
 * named Verified AI Live because that is the situation it describes; the
 * declaration under it says plainly that it is your word.
 */

import { useCallback, useEffect, useMemo, useState, type JSX } from 'react';

import interviewArt from '../assets/art/interview.webp';
import { COMMUNITY, PRO_LINE, communityApi } from '../lib/edition';
import type { Answerer } from '@mirror/protocol';

import { avatarApi } from '../lib/avatar';
import { api } from '../lib/ipc';
import {
  ANSWER_VOICES,
  CAPABILITY_COPY,
  MODE_COPY,
  NO_PERMISSIONS,
  answerVoiceHint,
  answerVoiceLabel,
  type AnswerVoice,
  type Capability,
  type InterviewAuthorizationRequest,
  type InterviewMode,
  type LeftoverRun,
  type SessionPermissions,
} from '../lib/types';

/** The order modes are offered in: safest first, most capable last. */
const MODES: readonly InterviewMode[] = [
  'practice',
  'training',
  'restricted_live',
  'verified_ai_live',
];

/** The capabilities a person chooses from, in the order they are presented. */
const ASSISTANCE: readonly Capability[] = [
  'transcription',
  'live_answer',
  'coding_answer',
  'rag',
  'session_memory',
  'screen_analysis',
  'external_provider_processing',
  // Last in the list because it is the only one that is about *where* the
  // session is shown rather than what the application may do with it.
  'mirror_session',
];

const RECORDING: readonly Capability[] = [
  'record_system_audio',
  'record_microphone',
  'record_screen',
];

/** The permission field each capability sets. */
const FIELD: Record<Capability, keyof SessionPermissions> = {
  transcription: 'transcription_authorized',
  rag: 'rag_authorized',
  session_memory: 'session_memory_authorized',
  live_answer: 'live_answers_authorized',
  coding_answer: 'coding_assistance_authorized',
  screen_analysis: 'screen_analysis_authorized',
  external_provider_processing: 'external_provider_processing_authorized',
  record_system_audio: 'record_system_audio_authorized',
  record_microphone: 'record_microphone_authorized',
  record_screen: 'record_screen_authorized',
  mirror_session: 'mirror_session_authorized',
  // Never offered here: in the Community Edition video comes from Practice
  // itself, and the backend clears the bit for every other mode.
  live_video: 'live_video_authorized',
};

/**
 * What a real interview starts from.
 *
 * Transcription only. Everything else is a deliberate tick, because a default
 * that pre-selects generated answers is a default that answers the question
 * this dialog exists to ask.
 */
function liveDefaults(): SessionPermissions {
  return { ...NO_PERMISSIONS, transcription_authorized: true };
}

/**
 * Practice only: who answers the questions that come in on system audio.
 * `classic` is you on the microphone, with the answer written on screen;
 * `agent02` is Agent 02 answering out loud (GPT-Live); `agent02_avatar` is the
 * same Agent 02 heard through the experimental live avatar window. Every other
 * mode answers the classic way — system audio is only the interviewer there.
 */
export type PracticeChoice = Answerer | 'agent02_avatar';

export const PRACTICE_ANSWERERS: readonly {
  id: PracticeChoice;
  label: string;
  hint: string;
  experimental?: boolean;
}[] = [
  {
    id: 'classic',
    label: 'Microphone — you answer',
    hint: 'You answer out loud on your microphone. JBWhisper writes the answer on screen for you.',
  },
  {
    id: 'agent02',
    label: 'Agent 02 answers',
    hint: 'Agent 02 answers each question out loud, on its own output. A voice session: it costs more.',
  },
  {
    id: 'agent02_avatar',
    label: 'Agent 02 answers with live avatar',
    hint:
      'Agent 02 answers, and a live avatar speaks its answers in a separate window. For testing with ' +
      'free providers: your photo offline, Simli on your free key, or a MuseTalk worker on a free GPU.',
    experimental: !COMMUNITY,
  },
];

/** Who answers in this mode: the Practice choice, or the classic way. */
export function answererFor(mode: InterviewMode, practiceChoice: PracticeChoice): Answerer {
  if (mode !== 'practice') return 'classic';
  return practiceChoice === 'agent02_avatar' ? 'agent02' : practiceChoice;
}

/** Whether the live avatar runs: only Practice with the avatar choice. */
export function avatarFor(mode: InterviewMode, practiceChoice: PracticeChoice): boolean {
  return mode === 'practice' && practiceChoice === 'agent02_avatar';
}

/**
 * What Verified AI Live starts from: the full text assistance, so the questions
 * heard on the call are answered in the ticker and the answer field — text,
 * diagrams, code, follow-ups — for the person to say on the microphone. No
 * voice: Agent 02 never speaks in a real interview. The declarations below
 * still have to be made before it starts, and every box can be unticked.
 */
export function verifiedDefaults(): SessionPermissions {
  return {
    ...NO_PERMISSIONS,
    transcription_authorized: true,
    live_answers_authorized: true,
    coding_assistance_authorized: true,
    rag_authorized: true,
    session_memory_authorized: true,
    screen_analysis_authorized: true,
    external_provider_processing_authorized: true,
  };
}

/** What each mode starts from when it is picked. */
export function permissionsFor(mode: InterviewMode): SessionPermissions {
  if (derivesFromMode(mode)) return NO_PERMISSIONS;
  return mode === 'verified_ai_live' ? verifiedDefaults() : liveDefaults();
}

/** Practice and Training derive theirs from the mode, so nothing is offered. */
function derivesFromMode(mode: InterviewMode): boolean {
  return mode === 'practice' || mode === 'training';
}

export interface InterviewModeDialogProps {
  /** Called with the request once somebody confirms. */
  onConfirm: (request: InterviewAuthorizationRequest) => void;
  onCancel: () => void;
  busy: boolean;
  /** Shown when the backend refused the last attempt. */
  error: string | null;
  /** Set when enforcement is off for this account, so the dialog can say so. */
  complianceOff: boolean;
}

export function InterviewModeDialog({
  onConfirm,
  onCancel,
  busy,
  error,
  complianceOff,
}: InterviewModeDialogProps): JSX.Element {
  const [mode, setMode] = useState<InterviewMode>('practice');
  const [permissions, setPermissions] = useState<SessionPermissions>(liveDefaults);
  const [employerPermission, setEmployerPermission] = useState(false);
  const [rulesChecked, setRulesChecked] = useState(false);
  const [recordingConsent, setRecordingConsent] = useState(false);
  const [withheld, setWithheld] = useState<Capability[]>([]);
  const [leftover, setLeftover] = useState<LeftoverRun | null>(null);
  const [discardAcknowledged, setDiscardAcknowledged] = useState(false);
  // How the answers will be worded, which is a different question from what
  // they may claim and is deliberately kept away from the capability list.
  const [answerVoice, setAnswerVoice] = useState<AnswerVoice>('neutral');
  const [voiceReady, setVoiceReady] = useState(false);
  const [voiceAvailable, setVoiceAvailable] = useState(false);
  // Practice: microphone (you) or Agent 02. Starts on the microphone.
  // Practice with the live avatar is the default; the last choice is kept.
  const [practiceAnswerer, setPracticeAnswerer] = useState<PracticeChoice>(() => {
    try {
      const saved = window.localStorage.getItem('jbw.practiceAnswerer');
      if (saved === 'classic' || saved === 'agent02' || saved === 'agent02_avatar') return saved;
    } catch {
      // No storage: the default.
    }
    return COMMUNITY ? 'classic' : 'agent02_avatar';
  });
  // Community Edition: the live avatar needs the person's own Kaggle token.
  const [kaggleReady, setKaggleReady] = useState(!COMMUNITY);
  useEffect(() => {
    if (!COMMUNITY) return;
    void communityApi
      .status()
      .then((status) => {
        setKaggleReady(status.kaggleReady);
        if (!status.kaggleReady) {
          setPracticeAnswerer((current) => (current === 'agent02_avatar' ? 'agent02' : current));
        }
      })
      .catch(() => setKaggleReady(false));
  }, []);
  useEffect(() => {
    try {
      window.localStorage.setItem('jbw.practiceAnswerer', practiceAnswerer);
    } catch {
      // Not remembered; the default next time.
    }
  }, [practiceAnswerer]);
  const [audioTest, setAudioTest] = useState(false);

  // What the last interview left in memory.
  //
  // Asked once, when the dialog opens. Starting will clear it whatever this
  // says — that guarantee is in the backend — so the only job here is to make
  // sure nobody loses something they wanted without being told.
  useEffect(() => {
    let cancelled = false;
    void api
      .previousRun()
      .then((run) => {
        if (!cancelled) setLeftover(run);
      })
      .catch(() => {
        if (!cancelled) setLeftover(null);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  // What voice this interview would be answered in, asked of the backend.
  //
  // The profile decides the opening offer: My Voice only once there is enough
  // behind it, and Neutral before that — which is the behaviour this
  // application had before voice existed. A default that picked somebody's
  // half-learned voice for them would be the application deciding how they
  // sound in an interview.
  useEffect(() => {
    let cancelled = false;
    void api
      .voiceProfile()
      .then((profile) => {
        if (cancelled) return;
        setVoiceAvailable(profile.available);
        setVoiceReady(profile.ready);
        setAnswerVoice(profile.answerVoice);
      })
      .catch(() => {
        if (!cancelled) setVoiceAvailable(false);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const toggle = useCallback((capability: Capability) => {
    setPermissions((current) => ({
      ...current,
      [FIELD[capability]]: !current[FIELD[capability]],
    }));
  }, []);

  // What the backend would withhold, asked of the backend. A second
  // implementation of the clamp here is a second thing to get wrong, and the
  // one people would notice is the one that promised more than they got.
  useEffect(() => {
    let cancelled = false;
    void api
      .interviewModePreview(mode, permissions)
      .then((list) => {
        if (!cancelled) setWithheld(list);
      })
      .catch(() => {
        if (!cancelled) setWithheld([]);
      });
    return () => {
      cancelled = true;
    };
  }, [mode, permissions]);

  const wantsGenerated =
    permissions.live_answers_authorized || permissions.coding_assistance_authorized;
  const wantsRecording =
    permissions.record_system_audio_authorized ||
    permissions.record_microphone_authorized ||
    permissions.record_screen_authorized;

  // The same conditions the backend enforces. Mirrored so the button explains
  // itself rather than the person pressing it and being refused.
  const blocked = useMemo(() => {
    if (leftover && !discardAcknowledged) {
      return 'Confirm that the previous interview can be discarded.';
    }
    if (mode === 'verified_ai_live' && wantsGenerated) {
      if (!employerPermission) return 'Confirm that AI assistance is permitted in this interview.';
      if (!rulesChecked) return 'Confirm that you have checked the rules that apply.';
    }
    if (wantsRecording && !recordingConsent) {
      return 'Confirm that the other participants have agreed to being recorded.';
    }
    return null;
  }, [
    leftover,
    discardAcknowledged,
    mode,
    wantsGenerated,
    wantsRecording,
    employerPermission,
    rulesChecked,
    recordingConsent,
  ]);

  const confirm = useCallback(() => {
    // Recorded before the session starts, and separately from the
    // authorisation. Voice is a preference about wording, not a capability —
    // putting it through the compliance request would make it look like one,
    // and a failure to record it must not stop an interview beginning.
    if (voiceAvailable || COMMUNITY) {
      void api.setAnswerVoice(COMMUNITY ? 'neutral' : answerVoice).catch(() => {
        // The interview still starts, in whichever voice was already set.
      });
    }
    // Who answers, set before the interview starts so its first question is
    // already answered that way. Outside Practice it is always the classic
    // way: system audio is only the interviewer, and no agent answers it.
    const request: InterviewAuthorizationRequest = {
      mode,
      permissions,
      employerOrInterviewerPermissionDeclared: employerPermission,
      assessmentRulesChecked: rulesChecked,
      participantRecordingConsentDeclared: recordingConsent,
    };
    // The experimental avatar is switched before the answerer, so Agent 02's
    // first answer already goes to its window — and off for every other
    // choice, so it never lingers into a session that did not ask for it.
    void avatarApi
      .setActive(avatarFor(mode, practiceAnswerer))
      .catch(() => {
        // The interview still starts; Agent 02 is then heard the usual way.
      })
      .then(() => api.setAnswerer(answererFor(mode, practiceAnswerer)))
      .catch(() => {
        // The interview still starts with whoever answered last time.
      })
      .then(() => onConfirm(request))
      .then(() => {
        // The audio-file test waits for the interview and the worker itself.
        if (audioTest && avatarFor(mode, practiceAnswerer)) {
          void avatarApi.runAudioTest().catch(() => undefined);
        }
      });
  }, [
    mode,
    permissions,
    employerPermission,
    rulesChecked,
    recordingConsent,
    onConfirm,
    voiceAvailable,
    answerVoice,
    practiceAnswerer,
    audioTest,
  ]);

  return (
    <div className="dialog-backdrop" role="dialog" aria-modal="true" aria-label="Start interview">
      <div className="dialog">
        <div className="dialog-head">
          <img src={interviewArt} alt="" width={640} height={640} />
          <div>
            <h2>Before you start</h2>
            <p className="dialog-lede">
              JBWhisper needs to know what kind of session this is. What it may do follows from
              that.
            </p>
          </div>
        </div>

        {complianceOff && (
          <p className="notice notice-warning">
            Compliance Mode is disabled for this account. JBWhisper will not apply its normal
            session-level interview-policy restrictions. Recording and local privacy permissions
            remain separate.
          </p>
        )}

        {leftover && (
          <fieldset>
            <legend>The previous interview</legend>
            <p className="hint">
              {leftover.transcriptLines} transcript{' '}
              {leftover.transcriptLines === 1 ? 'line is' : 'lines are'} still in memory from an
              earlier interview. Starting this one discards{' '}
              {leftover.transcriptLines === 1 ? 'it' : 'them'}.
            </p>
            <p className="hint">
              This is not optional, and it is not tidiness: a session&rsquo;s words belong to the
              session that recorded them. Left in place they would be read as evidence here, under
              permissions that never covered them. File anything you want to keep from the
              Second&nbsp;Brain tab first.
            </p>
            <label className="choice">
              <input
                type="checkbox"
                checked={discardAcknowledged}
                onChange={() => setDiscardAcknowledged((value) => !value)}
              />
              <span>Discard the previous interview and start fresh.</span>
            </label>
          </fieldset>
        )}

        <fieldset>
          <legend>Session type</legend>
          {MODES.map((candidate) => (
            <label
              key={candidate}
              className={`choice${COMMUNITY && candidate !== 'practice' ? ' choice--locked' : ''}`}
            >
              <input
                type="radio"
                name="interview-mode"
                value={candidate}
                checked={mode === candidate}
                disabled={COMMUNITY && candidate !== 'practice'}
                onChange={() => {
                  setMode(candidate);
                  setPermissions(permissionsFor(candidate));
                }}
              />
              <span>
                <strong>
                  {MODE_COPY[candidate].name}
                  {COMMUNITY && candidate !== 'practice' && <span className="dialog-tag">Pro</span>}
                </strong>
                <small>{MODE_COPY[candidate].detail}</small>
              </span>
            </label>
          ))}
          {COMMUNITY && (
            <p className="hint">
              {PRO_LINE}{' '}
              <button type="button" className="ent-link" onClick={() => void communityApi.openPro()}>
                Get JBWhisper Pro
              </button>
            </p>
          )}
        </fieldset>

        {mode === 'practice' && (
          <fieldset>
            <legend>Who answers</legend>
            <p className="hint">
              The questions come in on system audio. Nothing asks them for the interviewer.
            </p>
            {PRACTICE_ANSWERERS.map((option) => {
              const locked = option.id === 'agent02_avatar' && !kaggleReady;
              return (
                <label key={option.id} className={`choice${locked ? ' choice--locked' : ''}`}>
                  <input
                    type="radio"
                    name="practice-answerer"
                    value={option.id}
                    checked={practiceAnswerer === option.id}
                    disabled={locked}
                    onChange={() => setPracticeAnswerer(option.id)}
                  />
                  <span>
                    <strong>
                      {option.label}
                      {option.experimental && <span className="dialog-tag">Experimental</span>}
                    </strong>
                    <small>
                      {COMMUNITY && option.id === 'agent02_avatar'
                        ? locked
                          ? 'Needs your own Kaggle API token: add it under Live Avatar, then the avatar runs on your free Kaggle GPU.'
                          : 'Agent 02 answers, and a live avatar speaks its answers in a separate window, on your own free Kaggle GPU.'
                        : option.hint}
                    </small>
                  </span>
                </label>
              );
            })}
            {COMMUNITY && (
              <p className="hint">
                Agent 02 uses GPT-Live voice, which needs your own OpenAI key. An OpenRouter key covers the written
                answers.
              </p>
            )}
            {practiceAnswerer === 'agent02_avatar' && (
              <label className="choice">
                <input type="checkbox" checked={audioTest} onChange={(event) => setAudioTest(event.target.checked)} />
                <span>
                  <strong>Test with recorded questions</strong>
                  <small>
                    Once the avatar worker is fully ready, JBWhisper plays the test questions from Live Avatar into
                    system audio as the interviewer (real system audio is muted meanwhile) and shows in the avatar
                    window whether each was caught, answered and spoken - and how fast.
                  </small>
                </span>
              </label>
            )}
          </fieldset>
        )}

        {derivesFromMode(mode) ? (
          <p className="notice">
            {MODE_COPY[mode].name} sets its own capabilities. Nothing is recorded unless you ask
            for it below.
          </p>
        ) : (
          <fieldset>
            <legend>What this interview may do</legend>
            {ASSISTANCE.map((capability) => (
              <label key={capability} className="choice">
                <input
                  type="checkbox"
                  checked={permissions[FIELD[capability]]}
                  onChange={() => toggle(capability)}
                />
                <span>{CAPABILITY_COPY[capability]}</span>
              </label>
            ))}
          </fieldset>
        )}

        {(voiceAvailable || COMMUNITY) && (
          <fieldset>
            <legend>Answer voice</legend>
            <p className="hint">
              How a generated answer is worded. It does not change what an answer may claim
              about you — that comes from your notes and from this interview, and this
              setting cannot widen it.
            </p>
            {ANSWER_VOICES.map((option) => {
              const locked = COMMUNITY && option !== 'neutral';
              return (
              <label key={option} className={`choice${locked ? ' choice--locked' : ''}`}>
                <input
                  type="radio"
                  name="answer-voice"
                  value={option}
                  checked={COMMUNITY ? option === 'neutral' : answerVoice === option}
                  disabled={locked}
                  onChange={() => setAnswerVoice(option)}
                />
                <span>
                  <strong>
                    {answerVoiceLabel(option)}
                    {option === 'my_voice' && !voiceReady && !COMMUNITY ? ' — still learning' : ''}
                    {locked && <span className="dialog-tag">Pro</span>}
                  </strong>
                  <small>{answerVoiceHint(option)}</small>
                </span>
              </label>
              );
            })}
          </fieldset>
        )}

        <fieldset>
          <legend>Recording</legend>
          <p className="hint">
            Separate from everything above, in every mode. Each source is its own permission.
          </p>
          {RECORDING.map((capability) => (
            <label key={capability} className="choice">
              <input
                type="checkbox"
                checked={permissions[FIELD[capability]]}
                onChange={() => toggle(capability)}
              />
              <span>{CAPABILITY_COPY[capability]}</span>
            </label>
          ))}
        </fieldset>

        {mode === 'verified_ai_live' && wantsGenerated && (
          <fieldset>
            <legend>Your declaration</legend>
            <label className="choice">
              <input
                type="checkbox"
                checked={employerPermission}
                onChange={() => setEmployerPermission((value) => !value)}
              />
              <span>
                AI assistance is permitted in this interview by the employer, interviewer or
                assessment platform.
              </span>
            </label>
            <label className="choice">
              <input
                type="checkbox"
                checked={rulesChecked}
                onChange={() => setRulesChecked((value) => !value)}
              />
              <span>I have checked the rules that apply to this interview or assessment.</span>
            </label>
            <p className="hint">
              This is your declaration. JBWhisper records that you made it — it does not verify
              it with anybody.
            </p>
          </fieldset>
        )}

        {wantsRecording && (
          <label className="choice">
            <input
              type="checkbox"
              checked={recordingConsent}
              onChange={() => setRecordingConsent((value) => !value)}
            />
            <span>The other participants have agreed to being recorded.</span>
          </label>
        )}

        {withheld.length > 0 && (
          <div className="notice notice-warning">
            <strong>Not available in {MODE_COPY[mode].name}:</strong>
            <ul>
              {withheld.map((capability) => (
                <li key={capability}>{CAPABILITY_COPY[capability]}</li>
              ))}
            </ul>
          </div>
        )}

        {/* What stops Start is said beside Start, and the one thing that is a
            single tick is offered right there: the section it belongs to is at
            the top of a dialog that scrolls, a screen and a half away. */}
        {leftover && !discardAcknowledged ? (
          <label className="notice choice">
            <input
              type="checkbox"
              checked={discardAcknowledged}
              onChange={() => setDiscardAcknowledged(true)}
            />
            <span>
              Discard the previous interview ({leftover.transcriptLines} transcript{' '}
              {leftover.transcriptLines === 1 ? 'line' : 'lines'}) and start fresh.
            </span>
          </label>
        ) : (
          blocked && <p className="notice">{blocked}</p>
        )}
        {error && <p className="notice notice-error">{error}</p>}

        <div className="dialog-actions">
          <button type="button" className="secondary" onClick={onCancel} disabled={busy}>
            Cancel
          </button>
          <button
            type="button"
            className="primary primary--coral"
            onClick={confirm}
            disabled={busy || blocked !== null}
          >
            {busy ? 'Starting…' : 'Start interview'}
          </button>
        </div>
      </div>
    </div>
  );
}
