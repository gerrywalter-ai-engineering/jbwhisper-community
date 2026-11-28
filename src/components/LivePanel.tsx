/**
 * GPT-Live controls.
 *
 * Two panels. The first chooses who writes the answer box — the classic
 * pipeline or GPT-Live — and holds GPT-Live's settings. The second is
 * training: a GPT-Live interviewer, answered either by a second GPT-Live
 * session or by the person at the microphone. Its voice can be played into an
 * output device, so the ordinary loopback capture hears it as system audio and
 * the whole application runs against it as it would against a real call.
 */

import { useCallback, useEffect, useState, type JSX } from 'react';
import { listen } from '@tauri-apps/api/event';

import { ContinueTrainingDialog } from './ContinueTrainingDialog';
import { Hint } from './Hint';
import { LiveSwitches } from './LiveSwitches';
import { avatarApi } from '../lib/avatar';
import { useInterview } from '../lib/useInterview';
import {
  LIVE_STATUS_EVENT,
  LIVE_TRANSCRIPT_EVENT,
  api,
  describeError,
  type PreviousTraining,
  type TrainingEvidenceSummary,
} from '../lib/ipc';
import {
  ANSWER_ENGINES,
  AGENT_FEEDS,
  DUPLEX_CANDIDATES,
  LIVE_SETUPS,
  INTERVIEW_ROLES,
  LIVE_VOICE_OPTIONS,
  answerEngineHint,
  agentFeedLabel,
  audioSourceLabel,
  describeGrounding,
  duplexCandidateHint,
  duplexCandidateLabel,
  duplexSpeakerLabel,
  liveHearsNothing,
  answerEngineLabel,
  appendLiveTranscript,
  type AgentFeed,
  type AnswerEngineKind,
  type AppConfig,
  type DeviceCatalogue,
  type DuplexCandidate,
  type LiveConfig,
  type LiveSetup,
  type LiveStatus,
  type LiveTelemetry,
  type LiveTranscript,
  displayModel,
} from '../lib/types';

interface PanelProps {
  config: AppConfig | null;
  onConfigChanged: () => void;
  onError: (message: string | null) => void;
}

function useLiveStatus(): [LiveTelemetry | null, LiveStatus | null, () => void] {
  const [telemetry, setTelemetry] = useState<LiveTelemetry | null>(null);
  const [status, setStatus] = useState<LiveStatus | null>(null);

  const refresh = useCallback(() => {
    void api
      .liveTelemetry()
      .then((next) => {
        setTelemetry(next);
        if (next.lastStatus) setStatus(next.lastStatus);
      })
      .catch(() => {
        // Telemetry is a nicety; a failed poll raises no alarm.
      });
  }, []);

  useEffect(() => {
    refresh();
    const timer = window.setInterval(refresh, 2000);
    const subscription = listen<LiveStatus>(LIVE_STATUS_EVENT, (event) => {
      setStatus(event.payload);
      refresh();
    });
    return () => {
      window.clearInterval(timer);
      void subscription.then((unlisten) => unlisten());
    };
  }, [refresh]);

  return [telemetry, status, refresh];
}

/** The output system audio is captured from: the chosen one, else the default. */
function systemOutput(config: AppConfig, devices: DeviceCatalogue | null): string | null {
  return (
    config.audio.system_device ??
    devices?.outputs.find((device) => device.isDefault)?.name ??
    null
  );
}

async function applySetup(
  setup: LiveSetup,
  config: AppConfig,
  devices: DeviceCatalogue | null,
): Promise<void> {
  await api.setQuestionSource(setup.questionsFrom);
  await api.setAnswerEngine(setup.answerEngine);
  if (setup.playInterviewer !== undefined && config.live) {
    const device = setup.playInterviewer ? systemOutput(config, devices) : null;
    if (setup.playInterviewer && device === null) {
      throw new Error(
        'No output device is known for system audio. Choose one under Devices → System audio first.',
      );
    }
    await api.setLiveSettings({ ...config.live, interviewer_output_device: device });
  }
}

/**
 * Who answers the training interviewer, shared between the two cards.
 *
 * A setup chosen on the Answer engine card has to arrive in the training card,
 * which may already be mounted on another tab: an event for that, and local
 * storage so it survives a reload. A preference, never anything that matters
 * if it is lost.
 */
const CANDIDATE_KEY = 'sb.live.duplexCandidate';

function rememberCandidate(candidate: DuplexCandidate): void {
  try {
    window.localStorage.setItem(CANDIDATE_KEY, candidate);
  } catch {
    // Storage can be unavailable; the choice then lasts until the page reloads.
  }
}

/** Training with Agent 02 answering: show it as the live avatar (experimental). */
const AVATAR_KEY = 'sb.live.duplexAvatar';

function recalledAvatar(): boolean {
  try {
    return window.localStorage.getItem(AVATAR_KEY) === '1';
  } catch {
    return false;
  }
}

function rememberAvatar(on: boolean): void {
  try {
    window.localStorage.setItem(AVATAR_KEY, on ? '1' : '0');
  } catch {
    // Lasts until the page reloads.
  }
}

/**
 * Only a separate Agent 02 can be the Training avatar. Through the app, the
 * answerer is the interview's own Agent 02, whose avatar is chosen when
 * Practice starts; a person answering has no Agent 02 at all.
 */
export function trainingAvatarAvailable(candidate: DuplexCandidate): boolean {
  return candidate === 'gpt_live';
}

function recalledCandidate(): DuplexCandidate {
  try {
    const stored = window.localStorage.getItem(CANDIDATE_KEY);
    if (stored && (DUPLEX_CANDIDATES as readonly string[]).includes(stored)) {
      return stored as DuplexCandidate;
    }
  } catch {
    // Fall through to the normal training.
  }
  return 'microphone';
}

interface SetupListProps {
  label: string;
  ids: readonly LiveSetup['id'][];
  config: AppConfig;
  devices: DeviceCatalogue | null;
  onApplied: (setup: LiveSetup) => void;
  onConfigChanged: () => void;
  onError: (message: string | null) => void;
}

/** One click per arrangement, then the steps that remain for a person. */
function SetupList({
  label,
  ids,
  config,
  devices,
  onApplied,
  onConfigChanged,
  onError,
}: SetupListProps): JSX.Element {
  const [chosen, setChosen] = useState<LiveSetup['id'] | null>(null);
  const [busy, setBusy] = useState(false);
  const setups = LIVE_SETUPS.filter((setup) => ids.includes(setup.id));
  const active = setups.find((setup) => setup.id === chosen) ?? null;

  const apply = (setup: LiveSetup) => {
    setBusy(true);
    onError(null);
    applySetup(setup, config, devices)
      .then(() => {
        setChosen(setup.id);
        onApplied(setup);
        onConfigChanged();
      })
      .catch((raw: unknown) => onError(describeError(raw)))
      .finally(() => setBusy(false));
  };

  return (
    <div className="asks">
      <span className="asks__label">{label}</span>
      <div className="asks__choices" role="group" aria-label="JB-Live setups">
        {setups.map((setup) => (
          <button
            key={setup.id}
            type="button"
            className={chosen === setup.id ? 'chip chip--on' : 'chip'}
            onClick={() => apply(setup)}
            disabled={busy}
            title={setup.detail}
          >
            {setup.title}
          </button>
        ))}
      </div>
      {active ? (
        <div className="note asks__hint">
          <p>{active.detail}</p>
          <ol>
            {active.steps.map((step) => (
              <li key={step}>{step}</li>
            ))}
          </ol>
        </div>
      ) : (
        <span className="note asks__hint">
          <Hint label="About setups">
            Each setup sets the question source and the answer engine together.
          </Hint>
        </span>
      )}
    </div>
  );
}

/**
 * The training button, which says what it is doing while it does it. Stopping
 * settles both sessions' usage first and can take a few seconds; a button that
 * went on saying "Stop training" through them read as a click that missed.
 */
export function duplexButtonLabel(running: boolean, busy: boolean): string {
  if (running) return busy ? 'Stopping…' : 'Stop training';
  return busy ? 'Starting…' : 'Start training';
}

/**
 * The last status, if it is about this panel's own session. The two panels
 * share one feed, and the training panel used to say "Interview: stopped"
 * after an interview ended, as if that were news about the training.
 */
export function statusFor(status: LiveStatus | null, mode: LiveStatus['mode']): LiveStatus | null {
  return status && status.mode === mode ? status : null;
}

function statusLine(status: LiveStatus | null): string {
  if (!status) return 'Idle.';
  const mode = status.mode === 'duplex' ? 'Training' : 'Interview';
  const detail = status.message ? ` — ${status.message}` : '';
  return `${mode}: ${status.state} · ${displayModel(status.model)}${detail}`;
}

export function LiveAnswerPanel({ config, onConfigChanged, onError }: PanelProps): JSX.Element {
  const live = config?.live ?? null;
  const engine: AnswerEngineKind = live?.answer_engine ?? 'classic';
  const [draft, setDraft] = useState<LiveConfig | null>(live);
  const [telemetry, status] = useLiveStatus();
  const interview = useInterview();
  const [devices, setDevices] = useState<DeviceCatalogue | null>(null);

  useEffect(() => setDraft(live), [live]);
  useEffect(() => {
    void api
      .listAudioDevices()
      .then(setDevices)
      .catch(() => {
        // Only needed to name the default output.
      });
  }, []);

  const choose = useCallback(
    (next: AnswerEngineKind) => {
      onError(null);
      api
        .setAnswerEngine(next)
        .then(onConfigChanged)
        .catch((raw: unknown) => onError(describeError(raw)));
    },
    [onConfigChanged, onError],
  );

  const save = useCallback(() => {
    if (!draft) return;
    onError(null);
    api
      .setLiveSettings(draft)
      .then(onConfigChanged)
      .catch((raw: unknown) => onError(describeError(raw)));
  }, [draft, onConfigChanged, onError]);

  if (!config || !live || !draft) {
    return <p className="note">This build does not report JB-Live settings.</p>;
  }

  const listening = telemetry?.listeningTo ?? config.audio.questions_from ?? 'system';

  const edit = <K extends keyof LiveConfig>(key: K, value: LiveConfig[K]) =>
    setDraft({ ...draft, [key]: value });

  return (
    <div className="audio">
      <div className="asks">
        <span className="asks__label">
          During the interview{' '}
          <Hint label="About the live switches">
            The same switches as on the upper overlay. A change applies from the next question;
            nothing restarts.
          </Hint>
        </span>
        <LiveSwitches switches={interview.switches} answerer={interview.answerer} />
      </div>
      <div className="asks">
        <span className="asks__label">
          Answers come from{' '}
          <Hint label="About the answer engine">{answerEngineHint(engine)}</Hint>
        </span>
        <div className="asks__choices" role="group" aria-label="Answer engine">
          {ANSWER_ENGINES.map((option) => (
            <button
              key={option}
              type="button"
              className={engine === option ? 'chip chip--on' : 'chip'}
              onClick={() => choose(option)}
              disabled={engine === option}
              title={answerEngineHint(option)}
            >
              {answerEngineLabel(option)}
            </button>
          ))}
        </div>
      </div>

      <SetupList
        label="Interview setups"
        ids={['interview', 'practice']}
        config={config}
        devices={devices}
        onApplied={() => undefined}
        onConfigChanged={onConfigChanged}
        onError={onError}
      />

      <p className="note">
        {statusLine(statusFor(status, 'interview'))}
        {telemetry
          ? ` · listening to ${audioSourceLabel(listening)} · ${telemetry.answers} answers`
          : ''}{' '}
        {describeGrounding(telemetry?.lastGrounding ?? null) ? (
          <span className="grounding">{describeGrounding(telemetry?.lastGrounding ?? null)}</span>
        ) : null}{' '}
        {telemetry ? (
          <Hint label="Details">
            Heard {telemetry.heardChars} characters, {telemetry.delegations} delegations to your
            vault, {telemetry.audioShed} audio chunks shed.
          </Hint>
        ) : null}
      </p>
      {liveHearsNothing(telemetry) ? (
        <p className="banner banner--error">
          JB-Live is connected and listening to {audioSourceLabel(listening)}, but has not heard a
          word. If you are the one asking into the microphone, use the Practice setup (questions
          from the microphone). If the interviewer is on a call, make sure it plays on the device
          chosen for System audio: its meter must move when they speak.
        </p>
      ) : null}

      <details className="options">
        <summary className="options__summary">JB-Live settings</summary>
      <dl className="source__stats">
        <dt>Model</dt>
        <dd>
          <input value={draft.model} onChange={(event) => edit('model', event.target.value)} />
        </dd>
        <dt>Delegation</dt>
        <dd>
          <select
            value={draft.delegation}
            onChange={(event) => edit('delegation', event.target.value as LiveConfig['delegation'])}
            title="Client: this application answers from your vault. Responses: a hosted model answers, without your vault."
          >
            <option value="client">Your vault (client)</option>
            <option value="responses">Hosted Responses model</option>
          </select>
        </dd>
        {draft.delegation === 'responses' ? (
          <>
            <dt>Backend</dt>
            <dd>
              <input
                value={draft.backend_model}
                onChange={(event) => edit('backend_model', event.target.value)}
              />
            </dd>
          </>
        ) : null}
        <dt>Answer ends after</dt>
        <dd>
          <input
            type="number"
            min={200}
            max={10000}
            step={100}
            value={draft.answer_settle_ms}
            onChange={(event) => edit('answer_settle_ms', Number(event.target.value))}
          />{' '}
          ms of quiet
        </dd>
        <dt>Notes search</dt>
        <dd>
          target{' '}
          <input
            type="number"
            min={50}
            max={2000}
            step={50}
            value={draft.grounding_target_ms}
            onChange={(event) => edit('grounding_target_ms', Number(event.target.value))}
          />{' '}
          ms, never more than{' '}
          <input
            type="number"
            min={50}
            max={5000}
            step={50}
            value={draft.grounding_max_ms}
            onChange={(event) => edit('grounding_max_ms', Number(event.target.value))}
          />{' '}
          ms{' '}
          <Hint label="About notes search">
            While the question is still being asked, the answerer searches your Second Brain.
            Hybrid search (keywords and meaning) is used if it is back within the target;
            otherwise good keyword matches are used without waiting. With nothing found it waits
            up to the limit.
          </Hint>
        </dd>
      </dl>
      <button type="button" className="secondary" onClick={save}>
        Save settings
      </button>
      </details>
    </div>
  );
}

/**
 * Training with the GPT-Live agents: who answers Agent 01, the two voices, the
 * opening line, and Start. Where the agents are heard — which source each
 * speaks into, which speaker plays them — is wiring, and lives with the other
 * wiring in the Devices tab (`LiveAgentsPanel`).
 */
export function LiveDuplexPanel({ config, onConfigChanged, onError }: PanelProps): JSX.Element {
  const live = config?.live ?? null;
  const [telemetry, status, refresh] = useLiveStatus();
  // The normal training: GPT-Live asks, the person answers on the microphone.
  const [candidate, setCandidate] = useState<DuplexCandidate>(recalledCandidate);
  const [lines, setLines] = useState<LiveTranscript[]>([]);
  const [opening, setOpening] = useState(live?.opening_line ?? '');
  const [busy, setBusy] = useState(false);
  const [avatar, setAvatar] = useState(recalledAvatar);

  const running = telemetry?.duplexRunning ?? false;
  const liveOpening = live?.opening_line;

  useEffect(() => setOpening(liveOpening ?? ''), [liveOpening]);

  useEffect(() => {
    const subscription = listen<LiveTranscript>(LIVE_TRANSCRIPT_EVENT, (event) => {
      if (event.payload.mode !== 'duplex') return;
      setLines((previous) => appendLiveTranscript(previous, event.payload));
    });
    return () => {
      void subscription.then((unlisten) => unlisten());
    };
  }, []);

  const saveLive = useCallback(
    (patch: Partial<LiveConfig>) => {
      if (!live) return;
      onError(null);
      api
        .setLiveSettings({ ...live, ...patch })
        .then(onConfigChanged)
        .catch((raw: unknown) => onError(describeError(raw)));
    },
    [live, onConfigChanged, onError],
  );

  // Training memory: an earlier training waiting to be continued. Asked every
  // time; the answer is never stored.
  const [previous, setPrevious] = useState<PreviousTraining | null>(null);

  const start = useCallback(
    (resume: boolean | undefined) => {
      setPrevious(null);
      setBusy(true);
      setLines([]);
      // The experimental avatar is switched before the agents connect, so
      // Agent 02's first answer already goes to its window.
      const withAvatar = avatar && trainingAvatarAvailable(candidate);
      (withAvatar ? avatarApi.setActive(true).then(() => undefined) : Promise.resolve())
        .catch(() => {
          // Training still starts; Agent 02 is then heard the usual way.
        })
        .then(() => api.startLiveDuplex(candidate, resume))
        .then(refresh)
        .catch((raw: unknown) => onError(describeError(raw)))
        .finally(() => setBusy(false));
    },
    [avatar, candidate, refresh, onError],
  );

  const toggle = useCallback(() => {
    onError(null);
    if (running) {
      setBusy(true);
      api
        .stopLiveDuplex()
        .then(refresh)
        .catch((raw: unknown) => onError(describeError(raw)))
        .finally(() => setBusy(false));
      return;
    }
    setBusy(true);
    api
      .previousTraining()
      .catch(() => null)
      .then((earlier) => {
        if (earlier && earlier.questions.length > 0) {
          setBusy(false);
          setPrevious(earlier);
          return;
        }
        start(false);
      });
  }, [running, refresh, onError, start]);

  if (!config || !live) {
    return <p className="note">This build does not report JB-Live settings.</p>;
  }

  const agentTwo = candidate !== 'microphone';

  return (
    <div className="audio">
      <div className="asks">
        <span className="asks__label">
          Who answers Agent 01{' '}
          <Hint label="About who answers">{duplexCandidateHint(candidate)}</Hint>
        </span>
        <div className="asks__choices" role="group" aria-label="Who answers Agent 01">
          {DUPLEX_CANDIDATES.map((option) => (
            <button
              key={option}
              type="button"
              className={candidate === option ? 'chip chip--on' : 'chip'}
              onClick={() => {
                setCandidate(option);
                rememberCandidate(option);
              }}
              disabled={running || candidate === option}
              title={duplexCandidateHint(option)}
            >
              {duplexCandidateLabel(option)}
            </button>
          ))}
        </div>
      </div>

      {trainingAvatarAvailable(candidate) && (
        <div className="asks">
          <span className="asks__label">
            Agent 02 as live avatar <span className="dialog-tag">Experimental</span>{' '}
            <Hint label="About the live avatar">
              Agent 02 answers in a separate Live Avatar window that speaks its answers with a face:
              your photo offline, Simli on your own free key, or a MuseTalk worker on a free GPU.
              Agent 01 stays voice only. For testing only.
            </Hint>
          </span>
          <div className="asks__choices" role="group" aria-label="Agent 02 as live avatar">
            {[false, true].map((on) => (
              <button
                key={String(on)}
                type="button"
                className={avatar === on ? 'chip chip--on' : 'chip'}
                onClick={() => {
                  setAvatar(on);
                  rememberAvatar(on);
                  if (!on) void avatarApi.setActive(false).catch(() => undefined);
                }}
                disabled={running || avatar === on}
              >
                {on ? 'Avatar on' : 'Off'}
              </button>
            ))}
          </div>
        </div>
      )}

      <label className="opening">
        <span className="opening__label">Agent 01 opens with</span>
        <input
          className="text-input"
          value={opening}
          disabled={running}
          maxLength={300}
          placeholder="Empty: Agent 01 greets however it likes"
          onChange={(event) => setOpening(event.target.value)}
          onBlur={() => {
            if (opening !== live.opening_line) saveLive({ opening_line: opening });
          }}
        />
      </label>

      <TrainingEvidenceCard running={running} onError={onError} />

      <p className="note">
        {agentRouting(live, agentTwo)} · interviewing for {live.interview_role}{' '}
        <Hint label="Where the agents are set up">
          Voices, the role, which source each agent speaks into and which speaker plays it are
          set in Devices → JB-Live agents. System audio is the interviewer; the microphone is
          whoever answers.
        </Hint>
      </p>

      <div className="audio__bar">
        <button
          type="button"
          className={`primary ${running ? 'primary--stop' : ''}`}
          onClick={toggle}
          disabled={busy}
        >
          {duplexButtonLabel(running, busy)}
        </button>
        <span className="note">{statusLine(statusFor(status, 'duplex'))}</span>
      </div>

      {agentTwo && describeGrounding(telemetry?.lastGrounding ?? null) ? (
        <p className="note grounding">
          Agent 02: {describeGrounding(telemetry?.lastGrounding ?? null)}
        </p>
      ) : null}

      {lines.length > 0 ? (
        <ol className="conversation" aria-label="Conversation">
          {lines.map((line, index) => (
            <li key={index} className={`conversation__line conversation__line--${line.speaker}`}>
              <span className="conversation__who">
                {duplexSpeakerLabel(line.speaker, candidate)}
              </span>
              <span className="conversation__text">{line.text}</span>
            </li>
          ))}
        </ol>
      ) : null}

      {previous ? (
        <ContinueTrainingDialog
          previous={previous}
          onChoose={start}
          onCancel={() => setPrevious(null)}
        />
      ) : null}
    </div>
  );
}

/**
 * Training Evidence: a JSON file (or a plain list, one question per line) of
 * the questions Agent 01 asks, in order, with or without follow-ups, and the
 * candidate's facts Agent 02 answers from. Training only.
 */
function TrainingEvidenceCard({
  running,
  onError,
}: {
  running: boolean;
  onError: (message: string | null) => void;
}): JSX.Element {
  const [summary, setSummary] = useState<TrainingEvidenceSummary | null>(null);
  const [busy, setBusy] = useState(false);
  const [dragging, setDragging] = useState(false);

  useEffect(() => {
    void api
      .trainingEvidenceSummary()
      .then(setSummary)
      .catch(() => setSummary(null));
  }, []);

  const load = useCallback(
    (file: File | undefined) => {
      if (!file) return;
      onError(null);
      setBusy(true);
      file
        .text()
        .then((contents) => api.loadTrainingEvidence(contents, file.name))
        .then(setSummary)
        .catch((raw: unknown) => onError(describeError(raw)))
        .finally(() => setBusy(false));
    },
    [onError],
  );

  const remove = useCallback(() => {
    onError(null);
    setBusy(true);
    api
      .clearTrainingEvidence()
      .then(() => setSummary(null))
      .catch((raw: unknown) => onError(describeError(raw)))
      .finally(() => setBusy(false));
  }, [onError]);

  const disabled = running || busy;

  return (
    <div
      className={`evidence-drop ${dragging ? 'evidence-drop--over' : ''}`}
      onDragOver={(event) => {
        if (disabled) return;
        event.preventDefault();
        setDragging(true);
      }}
      onDragLeave={() => setDragging(false)}
      onDrop={(event) => {
        event.preventDefault();
        setDragging(false);
        if (!disabled) load(event.dataTransfer.files[0]);
      }}
    >
      <div className="evidence-drop__head">
        <span className="asks__label">
          Training evidence{' '}
          <Hint label="About training evidence">
            Upload your own interview questions. Agent 01 asks them in order, with or without
            follow-ups, and Agent 02 answers using the evidence you give per question. Training
            only — never used in a real interview. JSON: {'{'} "title", "followUps": true,
            "questions": [ "question", {'{'} "question", "followUps": false, "followUp": [ … ],
            "evidence": "your facts" {'}'} ] {'}'} — or a plain .txt with one question per line.
          </Hint>
        </span>
        <span className="evidence-drop__actions">
          <label className={`chip ${disabled ? 'chip--disabled' : ''}`}>
            {summary ? 'Replace file' : 'Upload JSON'}
            <input
              type="file"
              accept=".json,.txt,application/json,text/plain"
              hidden
              disabled={disabled}
              onChange={(event) => {
                load(event.target.files?.[0]);
                event.target.value = '';
              }}
            />
          </label>
          {summary ? (
            <button type="button" className="chip" onClick={remove} disabled={disabled}>
              Remove
            </button>
          ) : null}
        </span>
      </div>
      {summary ? (
        <div className="evidence-drop__summary">
          <strong>{summary.title || summary.fileName}</strong>
          <span className="note">
            {summary.questions} questions · {summary.withFollowUps} with follow-ups ·{' '}
            {summary.withEvidence} with evidence · {summary.fileName}
          </span>
          <ol className="evidence-drop__preview">
            {summary.preview.map((question, index) => (
              <li key={index}>{question}</li>
            ))}
            {summary.questions > summary.preview.length ? <li className="note">…</li> : null}
          </ol>
          <span className="note">Agent 01 asks these in the next training.</span>
        </div>
      ) : (
        <p className="note evidence-drop__empty">
          Drop a .json file here, or a .txt with one question per line. Without one, Agent 01
          picks its own questions.
        </p>
      )}
    </div>
  );
}

/** "Agent 01 → System audio · Agent 02 → Microphone", from the Devices settings. */
function agentRouting(live: LiveConfig, agentTwo: boolean): string {
  const one = `Agent 01 → ${agentFeedLabel(live.agent01_feeds)}`;
  return agentTwo ? `${one} · Agent 02 → ${agentFeedLabel(live.agent02_feeds)}` : one;
}

/**
 * Devices → GPT-Live agents: where each agent is heard.
 *
 * Two rows, Agent 01 and Agent 02, each with the source it speaks into and the
 * speaker it plays on. Speaking into a source is in-process: the whole
 * interview pipeline hears the agent as that source, and that source's real
 * capture is muted while training runs.
 */
export function LiveAgentsPanel({ config, onConfigChanged, onError }: PanelProps): JSX.Element {
  const live = config?.live ?? null;
  const [devices, setDevices] = useState<DeviceCatalogue | null>(null);
  const [role, setRole] = useState(live?.interview_role ?? '');
  const liveRole = live?.interview_role;

  useEffect(() => setRole(liveRole ?? ''), [liveRole]);

  useEffect(() => {
    void api
      .listAudioDevices()
      .then(setDevices)
      .catch(() => {
        // Without a device list, only "not played" can be chosen.
      });
  }, []);

  const saveLive = useCallback(
    (patch: Partial<LiveConfig>) => {
      if (!live) return;
      onError(null);
      api
        .setLiveSettings({ ...live, ...patch })
        .then(onConfigChanged)
        .catch((raw: unknown) => onError(describeError(raw)));
    },
    [live, onConfigChanged, onError],
  );

  if (!live) {
    return <p className="note">This build does not report JB-Live settings.</p>;
  }

  const outputs = devices?.outputs ?? [];
  const sameSpeaker =
    live.play_candidate &&
    live.interviewer_output_device !== null &&
    live.interviewer_output_device !== undefined &&
    (live.answerer_output_device ?? null) === live.interviewer_output_device;

  return (
    <div className="audio">
      <label className="opening">
        <span className="opening__label">
          Interviewing for{' '}
          <Hint label="About the role">
            The role Agent 01 interviews for, and Agent 02 and the live answerer answer as. Pick
            one or type your own.
          </Hint>
        </span>
        <input
          className="text-input"
          list="interview-roles"
          value={role}
          placeholder="Software engineer"
          onChange={(event) => setRole(event.target.value)}
          onBlur={() => {
            if (role.trim() !== '' && role !== live.interview_role) {
              saveLive({ interview_role: role.trim() });
            }
          }}
        />
        <datalist id="interview-roles">
          {INTERVIEW_ROLES.map((entry) => (
            <option key={entry} value={entry} />
          ))}
        </datalist>
      </label>

      <table className="agents">
        <thead>
          <tr>
            <th scope="col">Agent</th>
            <th scope="col">Voice</th>
            <th scope="col">
              Speaks into{' '}
              <Hint label="About speaks into">
                The agent&apos;s voice becomes this source inside the app, so transcription and
                answers hear it like a real person. That source&apos;s real capture is muted while
                training runs. System audio is the interviewer; the microphone is whoever
                answers.
              </Hint>
            </th>
            <th scope="col">
              Plays on{' '}
              <Hint label="About plays on">
                So you can hear it. Optional: nothing needs playing for the app to hear it.
              </Hint>
            </th>
          </tr>
        </thead>
        <tbody>
          <tr>
            <th scope="row">
              Agent 01 <span className="note">interviewer</span>
            </th>
            <td>
              <VoiceSelect
                value={live.interviewer_voice}
                disabled={false}
                onChange={(voice) => saveLive({ interviewer_voice: voice })}
              />
            </td>
            <td>
              <FeedChoice
                label="Agent 01 speaks into"
                value={live.agent01_feeds}
                other={live.agent02_feeds}
                onChange={(feed) => saveLive({ agent01_feeds: feed })}
              />
            </td>
            <td>
              <OutputSelect
                value={live.interviewer_output_device ?? null}
                outputs={outputs}
                empty="Default output when you answer"
                disabled={false}
                onChange={(device) => saveLive({ interviewer_output_device: device })}
              />
            </td>
          </tr>
          <tr>
            <th scope="row">
              Agent 02 <span className="note">answerer</span>
            </th>
            <td>
              <VoiceSelect
                value={live.answerer_voice}
                disabled={false}
                onChange={(voice) => saveLive({ answerer_voice: voice })}
              />
            </td>
            <td>
              <FeedChoice
                label="Agent 02 speaks into"
                value={live.agent02_feeds}
                other={live.agent01_feeds}
                onChange={(feed) => saveLive({ agent02_feeds: feed })}
              />
            </td>
            <td>
              <OutputSelect
                value={live.play_candidate ? (live.answerer_output_device ?? DEFAULT_OUTPUT) : null}
                outputs={outputs}
                empty="Not played"
                extra={{ value: DEFAULT_OUTPUT, label: 'Default output' }}
                disabled={false}
                onChange={(device) =>
                  saveLive(
                    device === null
                      ? { play_candidate: false }
                      : {
                          play_candidate: true,
                          answerer_output_device: device === DEFAULT_OUTPUT ? null : device,
                        },
                  )
                }
              />
            </td>
          </tr>
        </tbody>
      </table>

      {sameSpeaker ? (
        <p className="banner banner--error">
          Both agents play on the same speaker. Play Agent 02 somewhere else, such as your
          headphones.
        </p>
      ) : null}
    </div>
  );
}

/** A value the output list uses for "the default output", distinct from "not played". */
const DEFAULT_OUTPUT = '__default__';

function FeedChoice({
  label,
  value,
  other,
  onChange,
}: {
  label: string;
  value: AgentFeed;
  /** The other agent's feed: one source cannot carry both voices. */
  other: AgentFeed;
  onChange: (feed: AgentFeed) => void;
}): JSX.Element {
  return (
    <div className="asks__choices" role="group" aria-label={label}>
      {AGENT_FEEDS.map((feed) => {
        const taken = feed !== 'nothing' && feed === other;
        return (
          <button
            key={feed}
            type="button"
            className={value === feed ? 'chip chip--on' : 'chip'}
            disabled={value === feed || taken}
            title={taken ? 'The other agent speaks into this source.' : undefined}
            onClick={() => onChange(feed)}
          >
            {agentFeedLabel(feed)}
          </button>
        );
      })}
    </div>
  );
}

function VoiceSelect({
  value,
  disabled,
  onChange,
}: {
  value: string;
  disabled: boolean;
  onChange: (voice: string) => void;
}): JSX.Element {
  return (
    <select value={value} disabled={disabled} onChange={(event) => onChange(event.target.value)}>
      {LIVE_VOICE_OPTIONS.map((voice) => (
        <option key={voice.id} value={voice.id}>
          {voice.label}
        </option>
      ))}
    </select>
  );
}

function OutputSelect({
  value,
  outputs,
  empty,
  extra,
  disabled,
  onChange,
}: {
  value: string | null;
  outputs: DeviceCatalogue['outputs'];
  empty: string;
  /** One more choice after the empty one, e.g. "Default output". */
  extra?: { value: string; label: string };
  disabled: boolean;
  onChange: (device: string | null) => void;
}): JSX.Element {
  return (
    <select
      value={value ?? ''}
      disabled={disabled}
      onChange={(event) => onChange(event.target.value === '' ? null : event.target.value)}
    >
      <option value="">{empty}</option>
      {extra ? <option value={extra.value}>{extra.label}</option> : null}
      {outputs.map((device) => (
        <option key={device.name} value={device.name}>
          {device.name}
          {device.isDefault ? ' · default' : ''}
        </option>
      ))}
    </select>
  );
}
