/**
 * The training tab.
 *
 * Built from the user's side: somebody opens it and has to see at once what to
 * do. So there is a stepper across the top (Set up → Practise → Review → Your
 * profile), one next action under it, and on each stage as little text as the
 * controls need. Every explanation is still here, in the "i" overlay beside the
 * thing it explains, rather than printed above it.
 *
 * Practise is laid out for choosing: a small timeline (choose → start → answer
 * → review), the GPT-Live interviewer first and set apart, then one tile per way
 * to practise. Opening a tile shows the one panel that runs it — Start and the
 * questions together — and every panel folds away again.
 *
 * The hooks are passed in whole rather than as sixty props. They are owned by
 * the main window, because the transport strip and the dialogs read the same
 * session.
 */

import { useCallback, useEffect, useMemo, useRef, useState, type JSX, type ReactNode } from 'react';
import { listen } from '@tauri-apps/api/event';

import { AnswerImprovement } from './AnswerImprovement';
import { CalibrationRunner } from './CalibrationRunner';
import { CapturedAnswers } from './CapturedAnswers';
import { DrillRunner } from './DrillRunner';
import { GuidedRunner } from './GuidedRunner';
import { Hint, HintSlot } from './Hint';
import { JobblyntTraining } from './JobblyntTraining';
import { SimulationRunner } from './SimulationRunner';
import { TrainingData } from './TrainingData';
import { TrainingPanel } from './TrainingPanel';
import { TrainingPlan } from './TrainingPlan';
import { TrainingPreflight } from './TrainingPreflight';
import { TrainingReadiness } from './TrainingReadiness';
import { TrainingReport } from './TrainingReport';
import { VoiceDrift } from './VoiceDrift';
import { VoicePanel } from './VoicePanel';
import {
  FEATURED_TILE,
  GPT_LIVE_HINT,
  PRACTICE_PHASES,
  PRACTICE_TILES,
  TRAINING_CARDS,
  TRAINING_STAGES,
  nextStep,
  practicePhase,
  stageMarks,
  stageOfCard,
  tileOfMode,
  type PracticeChoice,
  type PracticeTile,
  type StageMark,
  type TrainingCardId,
  type TrainingRouteInput,
  type TrainingStageId,
} from '../lib/trainingStages';
import { LIVE_STATUS_EVENT } from '../lib/ipc';
import { canStartCalibration, preflightSummary, type Calibration } from '../lib/useCalibration';
import { pendingPairs, type Training } from '../lib/useTraining';
import { readinessSummary, type Guided } from '../lib/useGuided';
import type { Drill } from '../lib/useDrill';
import type { Drift } from '../lib/useDrift';
import type { Improvement } from '../lib/useImprovement';
import type { Report } from '../lib/useReport';
import type { Settings } from '../lib/useTrainingSettings';
import type { TrainingData as TrainingDataStore } from '../lib/useTrainingData';
import type { Voice } from '../lib/useVoice';
import {
  describePlanLength,
  isCalibrationMode,
  plannedQuestions,
  trainingModeHint,
  type LiveStatus,
  type ReviewedPair,
  type TrainingMode,
} from '../lib/types';

interface TrainingWorkspaceProps {
  training: Training;
  calibration: Calibration;
  guided: Guided;
  drill: Drill;
  improvement: Improvement;
  /** The pairs the improvement loop can work on, memoised by the main window. */
  improvable: readonly ReviewedPair[];
  report: Report;
  drift: Drift;
  voice: Voice;
  data: TrainingDataStore;
  settings: Settings;
  /**
   * The GPT-Live interviewer panel, rendered by the main window because it
   * reads configuration the workspace does not own.
   */
  liveInterviewer?: ReactNode;
}

/** Where on the Practise stage a routed card is shown. */
const PRACTICE_PANEL = 'train-practice-panel';

/** The Practise tile a routed card opens. */
function tileOfCard(card: TrainingCardId, mode: TrainingMode): PracticeChoice | null {
  switch (card) {
    case TRAINING_CARDS.live:
      return 'gpt_live';
    case TRAINING_CARDS.guided:
      return 'guided';
    case TRAINING_CARDS.simulation:
      return 'simulation';
    case TRAINING_CARDS.drills:
      return 'drill';
    case TRAINING_CARDS.start:
      return tileOfMode(mode) ?? 'guided';
    default:
      return null;
  }
}

export function TrainingWorkspace(props: TrainingWorkspaceProps): JSX.Element {
  const {
    training,
    calibration,
    guided,
    drill,
    improvement,
    improvable,
    report,
    drift,
    voice,
    data,
    settings,
    liveInterviewer,
  } = props;

  const [stage, setStage] = useState<TrainingStageId>('setup');
  /** The card the next action has just sent somebody to, so it can be picked out. */
  const [landed, setLanded] = useState<TrainingCardId | null>(null);
  /** Cards somebody has opened or closed by hand, which always wins. */
  const [opened, setOpened] = useState<Partial<Record<TrainingCardId, boolean>>>({});
  /** Set for one render after a route, so the effect knows to scroll. */
  const [scrollTo, setScrollTo] = useState<string | null>(null);
  /** The way to practise that is open on the Practise stage. */
  const [chosen, setChosen] = useState<PracticeChoice | null>(null);
  /** Whether the GPT-Live agents are talking, which is "answer" on the timeline. */
  const [agentsLive, setAgentsLive] = useState(false);

  useEffect(() => {
    const subscription = listen<LiveStatus>(LIVE_STATUS_EVENT, (event) => {
      if (event.payload.mode !== 'duplex') return;
      setAgentsLive(event.payload.state === 'live' || event.payload.state === 'connecting');
    });
    return () => {
      void subscription.then((unlisten) => unlisten());
    };
  }, []);

  const pending = useMemo(() => pendingPairs(training.pairs).length, [training.pairs]);

  const route = useMemo<TrainingRouteInput>(
    () => ({
      preflight: calibration.preflight,
      sessionActive: training.status.active,
      sessionMode: training.status.mode,
      pending,
      profile: voice.profile,
      drift: drift.report,
      plan: guided.plan,
      readiness: guided.readiness,
    }),
    [
      calibration.preflight,
      training.status.active,
      training.status.mode,
      pending,
      voice.profile,
      drift.report,
      guided.plan,
      guided.readiness,
    ],
  );

  const step = useMemo(() => nextStep(route), [route]);
  const marks = useMemo(() => stageMarks(route), [route]);

  // While a session runs, the tile that matters is the one running it.
  const runningTile =
    training.status.active && !isCalibrationMode(training.status.mode)
      ? tileOfMode(training.status.mode)
      : null;
  const open = runningTile ?? chosen;

  const go = useCallback(
    (card: TrainingCardId) => {
      const target = stageOfCard(card);
      setStage(target);
      setLanded(card);
      if (target === 'practise') {
        const tile = tileOfCard(card, training.mode);
        if (tile) {
          setChosen(tile);
          setScrollTo(tile === 'gpt_live' ? TRAINING_CARDS.live : PRACTICE_PANEL);
          return;
        }
      }
      setOpened((previous) => ({ ...previous, [card]: true }));
      setScrollTo(card);
    },
    [training.mode],
  );

  // Open on the stage where the work is, once. Later moves are somebody's own.
  const settled = useRef(false);
  useEffect(() => {
    if (settled.current || calibration.preflight === null) return;
    settled.current = true;
    setStage(nextStep(route).stage);
  }, [calibration.preflight, route]);

  useEffect(() => {
    if (scrollTo === null) return;
    setScrollTo(null);
    const element = document.getElementById(scrollTo);
    if (!element) return;
    element.scrollIntoView({ block: 'start', behavior: 'smooth' });
    element.focus({ preventScroll: true });
  }, [scrollTo]);

  const isOpen = useCallback(
    (card: TrainingCardId, fallback: boolean) => opened[card] ?? fallback,
    [opened],
  );

  const cardProps = useCallback(
    (card: TrainingCardId) => ({
      id: card,
      landed: landed === card,
      onToggle: (next: boolean) => setOpened((previous) => ({ ...previous, [card]: next })),
    }),
    [landed],
  );

  const { setMode } = training;
  const sessionActive = training.status.active;
  const choose = useCallback(
    (tile: PracticeTile) => {
      if (sessionActive) return;
      if (chosen === tile.id) {
        setChosen(null);
        return;
      }
      if (tile.mode) setMode(tile.mode);
      setChosen(tile.id);
    },
    [chosen, sessionActive, setMode],
  );

  const calibrating = training.status.active && isCalibrationMode(training.status.mode);
  const canRecord = canStartCalibration(
    calibration.preflight,
    calibration.busy || training.busy,
    training.status.active,
  );
  const available = useMemo(
    () => new Map(training.modes.map((entry) => [entry.mode, entry])),
    [training.modes],
  );
  const planned = guided.plan ? plannedQuestions(guided.plan) : 0;
  const calibrated = voice.profile.available && voice.profile.confidenceLevel !== 'not_trained';

  const runner = (tile: PracticeChoice): ReactNode => {
    switch (tile) {
      case 'guided':
        return (
          <GuidedRunner
            question={guided.question}
            questionFailed={guided.questionFailed}
            running={training.status.active && training.status.mode === 'guided'}
            busy={guided.busy || training.busy}
            captured={training.status.captured}
            answerWords={training.status.answerWords}
            onNext={guided.next}
            onSkip={guided.skip}
          />
        );
      case 'simulation':
        return (
          <SimulationRunner
            question={guided.question}
            history={guided.history}
            questionFailed={guided.questionFailed}
            running={training.status.active && training.status.mode === 'simulation'}
            busy={guided.busy || training.busy}
            captured={training.status.captured}
            answerWords={training.status.answerWords}
            onNext={guided.next}
            onSkip={guided.skip}
          />
        );
      case 'drill':
        return (
          <DrillRunner
            kind={drill.kind}
            question={drill.question}
            step={drill.step}
            results={drill.results}
            total={drill.total}
            lastQuestion={drill.summary?.question ?? null}
            running={training.status.active && training.status.mode === 'drill'}
            busy={drill.busy || training.busy}
            canStart={canRecord}
            answerWords={training.status.answerWords}
            onKind={drill.setKind}
            onQuestion={drill.setQuestion}
            onStart={drill.start}
            onNext={drill.next}
            onStop={drill.stop}
          />
        );
      default:
        return null;
    }
  };

  const openTile = PRACTICE_TILES.find((tile) => tile.id === open) ?? null;
  const featured = FEATURED_TILE;
  const others = PRACTICE_TILES.slice(1).filter(
    (tile) => tile.mode !== null && available.has(tile.mode),
  );

  return (
    <div className="work">
      <header className="work__head">
        <nav aria-label="Training stages">
          <ol className="stepper">
            {TRAINING_STAGES.map((entry) => {
              const current = stage === entry.id;
              const mark = marks[entry.id];
              return (
                <li
                  key={entry.id}
                  className={`stepper__item ${current ? 'stepper__item--on' : ''} ${
                    mark.tone === 'ok' ? 'stepper__item--done' : ''
                  }`}
                >
                  <button
                    type="button"
                    className="stepper__button"
                    aria-current={current ? 'step' : undefined}
                    title={entry.lead}
                    onClick={() => {
                      setStage(entry.id);
                      setLanded(null);
                    }}
                  >
                    <span className="stepper__number" aria-hidden="true">
                      {entry.step}
                    </span>
                    <span className="stepper__label">{entry.label}</span>
                    <Mark mark={mark} />
                  </button>
                </li>
              );
            })}
          </ol>
        </nav>

        <NextStep step={step} onGo={go} />
      </header>

      <div className="work__stage">
        {stage === 'setup' ? (
          <>
            <WorkCard
              {...cardProps(TRAINING_CARDS.preflight)}
              title="1. Microphone"
              hint="Checks that this machine can hear you. Nothing is sent anywhere."
              collapsible
              open={isOpen(
                TRAINING_CARDS.preflight,
                calibration.preflight === null || !calibration.preflight.ready,
              )}
              summary={preflightSummary(calibration.preflight)}
              mark={
                calibration.preflight?.ready
                  ? { text: 'ready', tone: 'ok' }
                  : { text: 'to check', tone: 'attention' }
              }
            >
              <TrainingPreflight
                preflight={calibration.preflight}
                busy={calibration.busy}
                onCheck={calibration.check}
              />
            </WorkCard>

            <WorkCard
              {...cardProps(TRAINING_CARDS.calibration)}
              title="2. Your voice"
              hint="Read a few short passages out loud so the app learns your pace and phrasing. Everything later is measured against this."
              collapsible
              open={isOpen(TRAINING_CARDS.calibration, !calibrated || calibrating)}
              summary={calibrated ? 'Calibrated. Open to do it again.' : 'Not calibrated yet.'}
              mark={calibrated ? { text: 'done', tone: 'ok' } : { text: 'to do', tone: 'attention' }}
            >
              <CalibrationRunner
                kind={calibration.kind}
                scripts={calibration.scripts}
                step={calibration.step}
                summary={calibration.summary}
                running={calibrating}
                busy={calibration.busy || training.busy}
                canStart={canRecord}
                profileLevel={voice.profile.available ? voice.profile.confidenceLevel : null}
                onKind={calibration.setKind}
                onStart={calibration.start}
                onAdvance={calibration.advance}
                onStop={calibration.stop}
              />
            </WorkCard>
          </>
        ) : null}

        {stage === 'practise' ? (
          <>
            <PracticeTimeline
              phase={practicePhase({
                chosen: open !== null,
                active: training.status.active || agentsLive,
                pending,
              })}
              pending={pending}
              onReview={() => go(TRAINING_CARDS.captured)}
            />

            {/* Interview training for a job prepared in JobBlynt, on JobBlynt's time ledger. */}
            <JobblyntTraining
              otherTrainingActive={training.status.active}
              onStarted={() => {
                // The interview runs in the JobBlynt panel itself; other practice panels fold away.
                setChosen(null);
              }}
            />

            {/* The one that talks to you, first and set apart. */}
            {liveInterviewer ? (
              <section
                id={TRAINING_CARDS.live}
                tabIndex={-1}
                className={`featured ${open === 'gpt_live' ? 'featured--open' : ''}`}
                aria-labelledby="featured-title"
              >
                <div className="featured__head">
                  <div className="featured__text">
                    <span className="featured__badge">Voice</span>
                    <h3 className="featured__title" id="featured-title">
                      {featured.title}
                    </h3>
                    <Hint label={`About ${featured.title}`}>{GPT_LIVE_HINT}</Hint>
                    <p className="featured__line">{featured.line}</p>
                  </div>
                  <button
                    type="button"
                    className={open === 'gpt_live' ? 'secondary' : 'primary'}
                    aria-expanded={open === 'gpt_live'}
                    aria-controls="featured-body"
                    disabled={training.status.active}
                    onClick={() => choose(featured)}
                  >
                    {open === 'gpt_live' ? 'Close' : 'Open'}
                  </button>
                </div>
                {open === 'gpt_live' ? (
                  <div className="featured__body" id="featured-body">
                    {liveInterviewer}
                  </div>
                ) : null}
              </section>
            ) : null}

            <div className="tiles" role="group" aria-label="Ways to practice">
              {others.map((tile) => {
                const info = tile.mode === null ? undefined : available.get(tile.mode);
                const unavailable = info !== undefined && !info.available;
                const selected = open === tile.id;
                return (
                  <div
                    key={tile.id}
                    className={`tile ${selected ? 'tile--on' : ''} ${
                      unavailable ? 'tile--off' : ''
                    }`}
                  >
                    <button
                      type="button"
                      className="tile__button"
                      aria-pressed={selected}
                      disabled={
                        unavailable || (training.status.active && runningTile !== tile.id)
                      }
                      onClick={() => choose(tile)}
                    >
                      <span className="tile__title">{tile.title}</span>
                      <span className="tile__line">{tile.line}</span>
                      {runningTile === tile.id ? (
                        <span className="mark mark--ok">running</span>
                      ) : null}
                    </button>
                    <span className="tile__hint">
                      <Hint label={`About ${tile.title}`} align="end">
                        {unavailable && info?.requires
                          ? info.requires
                          : tile.mode === null
                            ? tile.line
                            : trainingModeHint(tile.mode)}
                      </Hint>
                    </span>
                  </div>
                );
              })}
            </div>

            {openTile && openTile.id !== 'gpt_live' ? (
              <section
                id={PRACTICE_PANEL}
                tabIndex={-1}
                className="work-card practice-panel"
                aria-labelledby="practice-panel-title"
              >
                <div className="practice-panel__head">
                  <h3 className="practice-panel__title" id="practice-panel-title">
                    {openTile.title}
                  </h3>
                  {training.status.active ? null : (
                    <button type="button" className="ghost" onClick={() => setChosen(null)}>
                      Close
                    </button>
                  )}
                </div>
                <div className="practice-panel__body">
                  {/* Drills start themselves; everything else starts here. */}
                  {openTile.id === 'drill' ? null : (
                    <TrainingPanel
                      compact
                      status={training.status}
                      busy={training.busy}
                      modes={training.modes}
                      mode={training.mode}
                      onMode={training.setMode}
                      options={training.options}
                      onOptions={training.setOptions}
                      settings={settings.settings}
                      onSettings={settings.save}
                      settingsBusy={settings.busy}
                      onStart={training.start}
                      onStop={training.stop}
                      onPause={training.pause}
                      onResume={training.resume}
                    />
                  )}
                  {runner(openTile.id)}
                </div>
              </section>
            ) : null}

            <WorkCard
              {...cardProps(TRAINING_CARDS.plan)}
              title="Tonight’s plan"
              hint="The questions that would help most tonight, based on where each subject stands. Guided questions and the mock interview follow it."
              collapsible
              open={isOpen(TRAINING_CARDS.plan, false)}
              summary={
                guided.plan
                  ? planned > 0
                    ? describePlanLength(guided.plan)
                    : 'Nothing planned.'
                  : 'Not worked out yet.'
              }
            >
              <TrainingPlan plan={guided.plan} busy={guided.busy} onReload={guided.loadPlan} />
            </WorkCard>
          </>
        ) : null}

        {stage === 'review' ? (
          <>
            <WorkCard
              {...cardProps(TRAINING_CARDS.captured)}
              title="Captured answers"
              hint="Approve, fix or reject each answer. Only approved answers are learned from; a wrong pairing saved quietly is the one that matters."
              mark={pending > 0 ? { text: `${pending} waiting`, tone: 'attention' } : null}
            >
              <CapturedAnswers
                pairs={training.pairs}
                busy={training.busy}
                onSave={training.save}
                onUpdate={training.update}
                onReject={training.reject}
                onMerge={training.merge}
                onReassign={training.reassign}
                onSpeaker={training.setSpeaker}
                onCategory={training.setCategory}
                onVoiceApproved={training.setVoiceApproved}
                onAnalysis={training.loadAnalysis}
              />
            </WorkCard>

            <WorkCard
              {...cardProps(TRAINING_CARDS.improve)}
              title="Say it your way"
              hint="Rewrite an answer you kept in your own words and see how it compares."
              collapsible
              open={isOpen(TRAINING_CARDS.improve, false)}
              summary={
                improvable.length === 0
                  ? 'Approve an answer first.'
                  : `${improvable.length} answer${improvable.length === 1 ? '' : 's'} to rework.`
              }
            >
              <AnswerImprovement
                pairs={improvable}
                pairId={improvement.pairId}
                text={improvement.text}
                listening={improvement.listening}
                delta={improvement.delta}
                busy={improvement.busy || training.busy}
                onChoose={improvement.choose}
                onText={improvement.setText}
                onListen={improvement.toggleListening}
                onCompare={improvement.compare}
                onClear={improvement.clear}
              />
            </WorkCard>

            <WorkCard
              {...cardProps(TRAINING_CARDS.report)}
              title="Session report"
              hint="A summary written when each session stops, and kept."
              collapsible
              open={isOpen(TRAINING_CARDS.report, false)}
              summary="What your last sessions taught."
            >
              <TrainingReport
                report={report.report}
                loaded={report.loaded}
                sessions={report.sessions}
                selected={report.selected}
                busy={report.busy || training.busy}
                onLoad={report.load}
              />
            </WorkCard>
          </>
        ) : null}

        {stage === 'profile' ? (
          <>
            <WorkCard
              {...cardProps(TRAINING_CARDS.readiness)}
              title="Subjects"
              hint="How much of the way you answer has been learned in each subject, and what would move it on."
              collapsible
              open={isOpen(TRAINING_CARDS.readiness, false)}
              summary={readinessSummary(guided.readiness)}
            >
              <TrainingReadiness
                readiness={guided.readiness}
                busy={guided.busy}
                onRefresh={guided.refreshReadiness}
              />
            </WorkCard>

            <WorkCard
              {...cardProps(TRAINING_CARDS.drift)}
              title="Style check"
              hint="Whether your recent answers still match your saved profile."
              collapsible
              open={isOpen(TRAINING_CARDS.drift, drift.report?.state === 'update_recommended')}
              summary={
                drift.report?.state === 'update_recommended'
                  ? 'Your style has moved. Learn it again.'
                  : 'Still sounds like you.'
              }
              mark={
                drift.report?.state === 'update_recommended'
                  ? { text: 'out of date', tone: 'attention' }
                  : null
              }
            >
              <VoiceDrift
                report={drift.report}
                busy={drift.busy || voice.busy}
                onRefresh={drift.refresh}
                onRebuild={drift.rebuild}
              />
            </WorkCard>

            <WorkCard
              {...cardProps(TRAINING_CARDS.voice)}
              title="Voice profile"
              hint="How answers are worded when they are written in your voice."
              collapsible
              open={isOpen(TRAINING_CARDS.voice, false)}
              summary={voice.profile.enabled ? 'Personal voice is on.' : 'Personal voice is off.'}
            >
              <VoicePanel
                profile={voice.profile}
                examples={voice.examples}
                busy={voice.busy}
                onEnabled={voice.setEnabled}
                onAnswerVoice={voice.setAnswerVoice}
                onAnswerLength={voice.setAnswerLength}
                onRebuild={voice.rebuild}
                onReset={voice.reset}
                onTrainFromSession={voice.trainFromSession}
                onLoadExamples={voice.loadExamples}
                onApprove={voice.setApproved}
                onRemove={voice.remove}
              />
            </WorkCard>

            {/* Closed by default and last: everything that deletes is in here. */}
            <WorkCard
              {...cardProps(TRAINING_CARDS.data)}
              title="Your data"
              hint="Export, import or delete what training keeps on this machine."
              collapsible
              open={isOpen(TRAINING_CARDS.data, false)}
              summary="Export, import or delete."
            >
              <TrainingData
                sessions={data.sessions}
                exported={data.exported}
                copied={data.copied}
                imported={data.imported}
                settings={settings.settings}
                running={training.status.active}
                busy={data.busy || settings.busy}
                onExportTraining={data.exportTraining}
                onExportVoice={data.exportVoice}
                onCopy={data.copy}
                onClearExport={data.clearExport}
                onImportTraining={data.importTraining}
                onImportVoice={data.importVoice}
                onDeleteSession={data.deleteSession}
                onReset={data.resetTraining}
                onSettings={settings.save}
              />
            </WorkCard>
          </>
        ) : null}
      </div>
    </div>
  );
}

// ---------------------------------------------------------------------------
// The one thing to do next
// ---------------------------------------------------------------------------

/**
 * One line and one button. The reason is in the hint, for anyone who asks.
 * `role="status"` because the line changes as somebody works, and the change is
 * the point.
 */
function NextStep({
  step,
  onGo,
}: {
  step: ReturnType<typeof nextStep>;
  onGo: (card: TrainingCardId) => void;
}): JSX.Element {
  return (
    <section className={`next ${step.urgent ? 'next--urgent' : ''}`} aria-label="What to do next">
      <div className="next__body" role="status">
        <h2 className="next__title">
          {step.urgent ? <span className="mark mark--warn">Needed first</span> : null}
          {step.title}
          <Hint label="Why">{step.detail}</Hint>
        </h2>
      </div>
      <button type="button" className="primary next__action" onClick={() => onGo(step.card)}>
        {step.action}
      </button>
    </section>
  );
}

// ---------------------------------------------------------------------------
// The Practise timeline
// ---------------------------------------------------------------------------

function PracticeTimeline({
  phase,
  pending,
  onReview,
}: {
  phase: ReturnType<typeof practicePhase>;
  pending: number;
  onReview: () => void;
}): JSX.Element {
  const at = PRACTICE_PHASES.findIndex((entry) => entry.id === phase);
  return (
    <ol className="timeline" aria-label="Where you are">
      {PRACTICE_PHASES.map((entry, index) => {
        const state = index < at ? 'done' : index === at ? 'now' : 'next';
        return (
          <li
            key={entry.id}
            className={`timeline__step timeline__step--${state}`}
            aria-current={state === 'now' ? 'step' : undefined}
          >
            <span className="timeline__dot" aria-hidden="true" />
            {entry.id === 'review' && pending > 0 ? (
              <button type="button" className="timeline__link" onClick={onReview}>
                {entry.label} · {pending}
              </button>
            ) : (
              <span className="timeline__label">{entry.label}</span>
            )}
          </li>
        );
      })}
    </ol>
  );
}

// ---------------------------------------------------------------------------
// One card
// ---------------------------------------------------------------------------

interface WorkCardProps {
  id: TrainingCardId;
  title: string;
  /** What the card is for. Shown in the "i" overlay, not printed. */
  hint: string;
  mark?: StageMark | null;
  collapsible?: boolean;
  open?: boolean;
  onToggle?: (open: boolean) => void;
  /** One short line shown while folded. */
  summary?: string;
  landed?: boolean;
  children: ReactNode;
}

/**
 * A card on a stage: a title, an "i" for what it is for, a status word, and a
 * fold. A panel's longer reasoning (`About`) joins the same overlay through
 * `HintSlot`, so a card has one place for explanations.
 */
function WorkCard({
  id,
  title,
  hint,
  mark = null,
  collapsible = false,
  open = true,
  onToggle,
  summary,
  landed = false,
  children,
}: WorkCardProps): JSX.Element {
  const shown = collapsible ? open : true;
  const headingId = `${id}-title`;
  const [slot, setSlot] = useState<HTMLSpanElement | null>(null);

  const heading = (
    <span className="work-card__heading">
      <span className="work-card__title" id={headingId}>
        {title}
      </span>
      {!shown && summary ? <span className="work-card__lead">{summary}</span> : null}
    </span>
  );

  return (
    <section
      id={id}
      tabIndex={-1}
      aria-labelledby={headingId}
      className={`work-card ${landed ? 'work-card--landed' : ''} ${shown ? '' : 'work-card--folded'}`}
    >
      <div className="work-card__header">
        {collapsible ? (
          <button
            type="button"
            className="work-card__toggle"
            aria-expanded={shown}
            aria-controls={`${id}-body`}
            onClick={() => onToggle?.(!shown)}
          >
            {heading}
          </button>
        ) : (
          <div className="work-card__toggle work-card__toggle--static">{heading}</div>
        )}
        <Hint label={`About ${title}`} slotRef={setSlot} align="end">
          {hint}
        </Hint>
        <Mark mark={mark} />
        {collapsible ? (
          <button
            type="button"
            className="work-card__chevron"
            aria-label={shown ? `Fold ${title}` : `Open ${title}`}
            onClick={() => onToggle?.(!shown)}
          >
            {shown ? '−' : '+'}
          </button>
        ) : null}
      </div>

      {shown ? (
        <div className="work-card__body" id={`${id}-body`}>
          <HintSlot.Provider value={slot}>{children}</HintSlot.Provider>
        </div>
      ) : null}
    </section>
  );
}

/** The word beside a stage or a card. Never a colour on its own. */
function Mark({ mark }: { mark: StageMark | null | undefined }): JSX.Element | null {
  if (!mark?.text) return null;
  return <span className={`mark mark--${mark.tone}`}>{mark.text}</span>;
}
