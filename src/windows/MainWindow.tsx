/**
 * Main window.
 *
 * Session controls, display and overlay management, model routing, and
 * diagnostics. The panels here are the ones the rest of the phases plug into.
 */

import { useCallback, useEffect, useMemo, useState, type JSX, type ReactNode } from 'react';

import { AccountStrip } from '../components/AccountStrip';
import { EntitlementStrip, PremiumLock, ProLock } from '../components/EntitlementStrip';
import { COMMUNITY } from '../lib/edition';
import { useEntitlements } from '../lib/useEntitlements';
import { Dashboard } from '../components/Dashboard';
import { UsageMeter } from '../components/UsageMeter';
import { AudioPanel } from '../components/AudioPanel';
import { LiveAgentsPanel, LiveAnswerPanel, LiveDuplexPanel } from '../components/LivePanel';
import { CompliancePanel } from '../components/CompliancePanel';
import { ConversationPanel } from '../components/ConversationPanel';
import { InterviewModeDialog } from '../components/InterviewModeDialog';
import { LocalLamp } from '../components/LocalLamp';
import { AvatarPreferences } from '../components/AvatarPreferences';
import { LocalModelsPanel } from '../components/LocalModelsPanel';
import { IngestPanel } from '../components/IngestPanel';
import { KeepSessionDialog } from '../components/KeepSessionDialog';
import { RunStillActiveDialog } from '../components/RunStillActiveDialog';
import { Tabs, TabPanel, type TabDefinition } from '../components/Tabs';
import { MirrorPanel } from '../components/MirrorPanel';
import { TrainingMetrics } from '../components/TrainingMetrics';
import { TrainingWorkspace } from '../components/TrainingWorkspace';
import { Transport } from '../components/Transport';
import { TranscriptionPanel } from '../components/TranscriptionPanel';
import { VaultPanel } from '../components/VaultPanel';
import { PracticeVideo } from '../components/LiveVideoBar';
import { t } from '../lib/i18n';
import { useLiveMedia, useLiveMediaHost } from '../live/media/useLiveMedia';
import { api, describeError } from '../lib/ipc';
import { useAsync } from '../lib/useAsync';
import { useAuth } from '../lib/useAuth';
import { useBilling } from '../lib/useBilling';
import { useCompliance } from '../lib/useCompliance';
import { useLocalModels } from '../lib/useLocalModels';
import { PlanGuardProvider } from '../lib/planGuard';
import { useSession } from '../lib/useSession';
import { useRunWatchdog } from '../lib/useRunWatchdog';
import {
  describeIdleRun,
  onlyLeftovers,
  runsBlockingInterview,
  type ActiveRuns,
  type IdleRunNotice,
} from '../lib/runWatchdog';
import { useStepAside } from '../lib/useStepAside';
import { useCalibration } from '../lib/useCalibration';
import { useDrill } from '../lib/useDrill';
import { useGuided } from '../lib/useGuided';
import { improvablePairs, useImprovement } from '../lib/useImprovement';
import { useReport } from '../lib/useReport';
import { useDrift } from '../lib/useDrift';
import { pendingPairs, useTraining } from '../lib/useTraining';
import { useTrainingData } from '../lib/useTrainingData';
import { useTrainingSettings } from '../lib/useTrainingSettings';
import { useVoice } from '../lib/useVoice';
import {
  MODEL_ROLES,
  OVERLAY_KINDS,
  QUALITY_PROFILES,
  complianceBadge,
  offersComplianceSettings,
  overlayLabel,
  providerLabel,
  roleLabel,
  stageLabel,
  type AudioSource,
  type BenchmarkSummary,
  type DisplayInfo,
  type OverlayKind,
  type OverlayWindowConfig,
  type ComplianceAcknowledgements,
  type InterviewAuthorizationRequest,
  type QualityProfile,
  type RoleAssignment,
  displayModel,
} from '../lib/types';
import brandMark from '../assets/jbwhisper.svg';

/**
 * The sections, in the order somebody meets them.
 *
 * Live first because it is what an interview needs; models and diagnostics last
 * because they are set once and then left alone.
 */
const SECTIONS: readonly TabDefinition[] = [
  { id: 'live', label: 'Live' },
  { id: 'you', label: 'Your setup' },
  { id: 'training', label: 'Training', badge: COMMUNITY ? 'Pro' : undefined },
  { id: 'brain', label: 'Second Brain', badge: COMMUNITY ? 'Pro' : undefined },
  { id: 'devices', label: 'Devices' },
  { id: 'mirror', label: 'Phone', badge: COMMUNITY ? 'Pro' : undefined },
  { id: 'avatar', label: 'Live Avatar' },
  { id: 'models', label: 'Models' },
  { id: 'diagnostics', label: 'Diagnostics' },
];

export function MainWindow(): JSX.Element {
  const [tab, setTab] = useState<string>('live');
  // The gate has its own subscription; this one keeps the account strip honest
  // if the session ends while the app is open.
  const auth = useAuth();
  // Only asks the backend once somebody is actually signed in.
  const billing = useBilling(auth.status?.state === 'signedIn');
  // What the JobBlynt plan allows, and what is left of it (see EntitlementStrip).
  const entitlements = useEntitlements(auth.status?.state === 'signedIn');
  const appLocked = !!entitlements.snapshot && !entitlements.snapshot.permissions['app.access']?.allowed;
  // Unknown until the first snapshot: shown, because the backend refuses anyway.
  const phoneAllowed = !entitlements.snapshot || !!entitlements.snapshot.permissions['phone.connect']?.allowed;
  const info = useAsync(api.appInfo);
  const health = useAsync(api.healthCheck);
  const config = useAsync(api.getConfig);
  const assignments = useAsync(api.modelAssignments);
  const displays = useAsync(api.listDisplays);

  const benchmarks = useAsync(api.benchmarkReport);
  // Spec §18. On this tab rather than beside the candidate's session: these
  // say whether the application is working, and a review rate next to
  // somebody's answers is how that turns into a readout of the person.
  const trainingMetrics = useAsync(api.trainingMetrics);

  const [busy, setBusy] = useState(false);
  const [actionError, setActionErrorRaw] = useState<string | null>(null);
  // Community Edition: a Pro feature refused in the background (a screen that
  // asked for training or vault data on load) is not an error to show; every
  // Pro feature already says so where it would be.
  const setActionError = useCallback((message: string | null) => {
    if (COMMUNITY && message && message.includes('comes with JBWhisper Pro')) return;
    setActionErrorRaw(message);
  }, []);

  const [savedReport, setSavedReport] = useState<string | null>(null);

  const saveReport = useCallback(() => {
    setBusy(true);
    setActionError(null);
    api
      .saveBenchmarkReport('live')
      .then((path) => setSavedReport(path))
      .catch((raw: unknown) => setActionError(describeError(raw)))
      .finally(() => setBusy(false));
  }, []);

  const changeProfile = useCallback(
    (profile: QualityProfile) => {
      setBusy(true);
      setActionError(null);
      api
        .setQualityProfile(profile)
        .then(() => {
          config.reload();
          assignments.reload();
          health.reload();
        })
        .catch((raw: unknown) => setActionError(describeError(raw)))
        .finally(() => setBusy(false));
    },
    [assignments, config, health],
  );

  const activeProfile = config.data?.models.active_profile ?? null;

  // Owned here, not inside a panel: the transport strip and the save dialog
  // must be looking at the same session, and a panel behind a tab cannot own
  // state the strip above the tabs depends on.
  const session = useSession(setActionError);
  // Community Edition: keeping an interview in the Second Brain is a Pro
  // feature, so a finished interview is simply closed.
  const finished = session.finished;
  const dismissFinished = session.dismissFinished;
  useEffect(() => {
    if (COMMUNITY && finished) dismissFinished();
  }, [finished, dismissFinished]);
  // The GPT-Live WebRTC media layer lives in this window only (one peer
  // connection per session; the overlays only show what is shared).
  useLiveMediaHost();
  const media = useLiveMedia();
  // The whiteboard is drawn in this window, so it stays up while Practice's
  // whiteboard is chosen or shared.
  const keepForWhiteboard =
    media.agent02.pending === 'canvas' ||
    (media.agent02.video.source === 'canvas' && media.agent02.video.phase === 'live');
  // Every stage up, rather than a start that was merely requested: a start that
  // failed halfway must leave the window where somebody can see why.
  const dissolving = useStepAside(session.running && !keepForWhiteboard);
  // Owned here for the same reason as the session: the transport strip has to
  // show that training is running, and a strip above the tabs cannot read state
  // that lives inside a panel behind one.
  const training = useTraining(setActionError);
  const voice = useVoice(setActionError);
  // Calibration starts a training session, so whatever it does has to reach the
  // hook that owns the status — hence `training.refresh` as its second half.
  const calibration = useCalibration(setActionError, training.refresh);
  // Same arrangement as calibration: asking a question is the session starting
  // to listen for an answer, and the strip above the tabs shows that.
  const guided = useGuided(setActionError, training.refresh);
  // A drill starts a session of its own, the way a calibration does, so it
  // reaches the hook that owns the status for the same reason.
  const drill = useDrill(setActionError, training.refresh);
  // The improvement loop changes nothing about the session — it compares two
  // pieces of wording — so it has no second half.
  // Memoised because the hook watches it: the list is rebuilt from the review
  // queue, and a fresh array on every render would be a fresh dependency on
  // every render.
  const improvable = useMemo(() => improvablePairs(training.pairs), [training.pairs]);
  const improvement = useImprovement(setActionError, improvable);

  // Guided training and a simulation are the same driver, and both arm their
  // opening question as part of starting. So the question is read again the
  // moment one of them becomes active: without it a panel that was already on
  // screen when somebody pressed Start would offer to ask a first question over
  // the top of the one already waiting for an answer.
  const asking =
    training.status.active &&
    (training.status.mode === 'guided' || training.status.mode === 'simulation');
  const { refreshQuestion } = guided;
  useEffect(() => {
    if (asking) refreshQuestion();
  }, [asking, refreshQuestion]);
  // The report is written when a session stops, so the hook watches for that
  // transition rather than being handed the report at the moment it happens:
  // a tab panel unmounts, and a report pushed into one that is not there is a
  // report nobody ever reads.
  const report = useReport(setActionError, training.status.active);
  // The trainer's stored settings — spec §14. Owned here rather than inside the
  // start card because two cards read them: the capture thresholds sit with
  // Start, and the retention window and the audio switch sit with the delete
  // buttons, which is where somebody looks for them.
  const settings = useTrainingSettings(setActionError);
  // Drift is re-read when a session stops, for the reason the report is: the
  // recent answers it compares come out of one. Its rebuild replaces the
  // profile the voice card is showing, so that card is told to re-read.
  const { refresh: refreshVoice } = voice;
  const drift = useDrift(setActionError, training.status.active, refreshVoice);
  // A reset or an import can empty the review queue and replace the profile, so
  // whoever holds each of those re-reads afterwards.
  const { refresh: refreshTraining } = training;
  const dataChanged = useCallback(() => {
    refreshTraining();
    refreshVoice();
  }, [refreshTraining, refreshVoice]);
  const data = useTrainingData(setActionError, dataChanged);
  // Owned here for the same reason as the session: the badge lives in the
  // header, the dialog sits above the tabs, and the settings panel is behind
  // one. Three places, one state.
  const compliance = useCompliance(auth.status?.state === 'signedIn');
  // Owned here so the header light and the setup panel read one poll rather
  // than two that can disagree for a beat.
  const localModels = useLocalModels(auth.status?.state === 'signedIn');
  // Whether the pre-start dialog is open. Starting an interview is now two
  // steps — say what it may do, then start it — and the dialog is the first.
  const [startPending, setStartPending] = useState(false);

  // Something left running while nothing happens: the idle watchdog, and the
  // start safeguard below. Owned here because the dialog sits above the tabs
  // and the transport strip, the training panel and the session all need to
  // re-read once everything has been stopped.
  const { captureFinished, refresh: refreshSession } = session;
  const beforeStopAll = useCallback(
    async (runs: ActiveRuns) => {
      // The summary has to be read before the interview is torn down.
      if (runs.interview) await captureFinished();
    },
    [captureFinished],
  );
  const afterStopAll = useCallback(() => {
    refreshSession();
    refreshTraining();
  }, [refreshSession, refreshTraining]);
  const watchdog = useRunWatchdog({
    enabled: auth.status?.state === 'signedIn',
    beforeStop: beforeStopAll,
    afterStop: afterStopAll,
  });
  // A Start pressed while an older run is still up: what that run is.
  const [startConflict, setStartConflict] = useState<IdleRunNotice | null>(null);

  const { refresh: refreshRuns, stopAll } = watchdog;
  const beginInterview = useCallback(() => {
    void refreshRuns().then((runs) => {
      if (runsBlockingInterview(runs).length === 0) {
        setStartPending(true);
      } else if (onlyLeftovers(runs)) {
        // Capture or listening left on by an earlier session: not a run the
        // person started, so it is stopped without asking.
        void stopAll().then((stopped) => {
          if (stopped) setStartPending(true);
          else setStartConflict(describeIdleRun(runs, 0));
        });
      } else {
        setStartConflict(describeIdleRun(runs, 0));
      }
    });
  }, [refreshRuns, stopAll]);

  const stopConflictAndContinue = useCallback(() => {
    void stopAll().then((stopped) => {
      if (!stopped) return;
      setStartConflict(null);
      setStartPending(true);
    });
  }, [stopAll]);

  const confirmInterview = useCallback(
    (request: InterviewAuthorizationRequest) => {
      void (async () => {
        const granted = await compliance.authorize(request);
        if (!granted) return;
        // Only once the backend has accepted an authorisation. Starting first
        // and authorising after would be the ordering this whole layer exists
        // to correct.
        setStartPending(false);
        session.start();
      })();
    },
    [compliance, session],
  );

  const acceptOverride = useCallback(
    (
      acknowledgements: ComplianceAcknowledgements,
      typedName: string,
      contractHashSha256: string,
      affectedSubject?: string,
    ) => {
      void compliance.acceptOverride(
        { acknowledgements, typedName, contractHashSha256 },
        affectedSubject,
      );
    },
    [compliance],
  );

  const complianceOff = compliance.status !== null && !compliance.status.complianceModeEnabled;

  // The compliance settings are for eligible accounts and for anybody whose
  // enforcement is currently off. See `offersComplianceSettings` for why the
  // second half is not redundant.
  const showCompliance = offersComplianceSettings(compliance.status);
  // Answers captured and not yet looked at. On the tab rather than only inside
  // it: the training tab's own workspace routes somebody to the queue once they
  // are on it, and this is the same fact one level up, for somebody who is on
  // another tab entirely and has no reason to guess there is work waiting.
  const waiting = useMemo(() => pendingPairs(training.pairs).length, [training.pairs]);

  const sections = useMemo<readonly TabDefinition[]>(() => {
    const withBadge = SECTIONS.map((section) =>
      section.id === 'training' && waiting > 0
        ? { ...section, badge: String(waiting) }
        : section,
    );

    return showCompliance
      ? [
          ...withBadge.slice(0, 2),
          { id: 'compliance', label: 'Compliance' },
          ...withBadge.slice(2),
        ]
      : withBadge;
  }, [showCompliance, waiting]);

  // Losing eligibility while sitting on the tab would otherwise leave the
  // window showing an empty main area with a selected tab that is no longer
  // there.
  useEffect(() => {
    if (!showCompliance && tab === 'compliance') setTab('live');
  }, [showCompliance, tab]);

  const captureSources = useMemo<AudioSource[]>(() => {
    const audio = config.data?.audio;
    if (!audio) return [];

    const enabled: AudioSource[] = [];
    if (audio.capture_system) enabled.push('system');
    if (audio.capture_microphone) enabled.push('microphone');
    if (audio.capture_aux) enabled.push('aux');
    return enabled;
  }, [config.data]);

  return (
    <PlanGuardProvider billing={billing}>
      {/* The window steps aside a few seconds into a real interview: what
          somebody needs from then on is the ticker and the answers, and both of
          those are their own windows. */}
      <div className={`app ${dissolving ? 'app--dissolving' : ''}`}>
      <header className="app__header">
        <div className="brand">
          <img className="brand__mark" src={brandMark} alt="" width={36} height={36} />
          <div>
            <h1>JBWhisper</h1>
            <p className="brand__tagline">Interview copilot by JobBlynt</p>
          </div>
        </div>
        <div className="build">
          <RunIcons
            onError={setActionError}
            onRunStopped={afterStopAll}
            running={session.running || training.status.active}
          />
          {/* Before the account strip: while a meter is running it is the most
              important thing in the header, because it is the one that costs
              money if it is left running. */}
          <UsageMeter snapshot={billing.snapshot} />
          {/* Persistent, and never hidden behind a tab. Somebody whose
              enforcement is off should be able to see that at a glance from
              any screen, including mid-interview. */}
          {complianceBadge(compliance.status) ? (
            <span className="pill pill--warning">{complianceBadge(compliance.status)}</span>
          ) : null}
          {/* Where the interview is actually being answered. Lit means a local
              runtime is connected and usable on this plan — the second half
              matters, or it would glow beside a selector that refuses every
              choice. */}
          <LocalLamp statuses={localModels.statuses} />
          <AccountStrip status={auth.status} busy={auth.busy} onSignOut={auth.signOut} />
          {info.data ? (
            <>
              <span className="pill">v{info.data.build.version}</span>
              <span className="pill pill--muted">{info.data.build.profile}</span>
            </>
          ) : (
            <span className="pill pill--muted">connecting…</span>
          )}
        </div>
      </header>

      <EntitlementStrip state={entitlements} onOpenModels={() => setTab(COMMUNITY ? 'you' : 'models')} />

      {actionError ? <p className="banner banner--error">{actionError}</p> : null}

      {/* The one moment somebody is thinking about the interview they just
          had. Above the tabs, because it must not be hidden behind one. */}
      {session.finished && !COMMUNITY ? (
        <KeepSessionDialog
          session={session.finished}
          onDone={session.dismissFinished}
          onError={setActionError}
        />
      ) : null}

      {startConflict ? (
        <RunStillActiveDialog
          mode="start"
          notice={startConflict}
          busy={watchdog.stopping}
          error={watchdog.error}
          onStop={stopConflictAndContinue}
          onKeep={() => setStartConflict(null)}
        />
      ) : watchdog.notice ? (
        <RunStillActiveDialog
          mode="idle"
          notice={watchdog.notice}
          busy={watchdog.stopping}
          error={watchdog.error}
          onStop={() => void watchdog.stopAll()}
          onKeep={watchdog.keepRunning}
        />
      ) : null}

      {startPending ? (
        <InterviewModeDialog
          onConfirm={confirmInterview}
          onCancel={() => setStartPending(false)}
          busy={compliance.busy || session.busy}
          error={compliance.error}
          complianceOff={complianceOff}
        />
      ) : null}

      {/* Without app access (a free plan, an ended promotion) the app is not a
          set of disabled tabs: it is the account, the lock above and the way to
          unlock it. Every command is refused in Rust as well. */}
      {appLocked ? null : (
      <>
      <Transport
        session={session}
        sources={captureSources}
        training={training.status}
        onStart={beginInterview}
        onError={setActionError}
      />

      <Tabs tabs={sections} active={tab} onChange={setTab} />

      <main className="app__main">
        <TabPanel id="live" active={tab}>
        {/* GPT-Live video: Practice only, on the person's own OpenAI key. */}
        <Card title={t('video.title')} state={config} wide>
          <PracticeVideo />
        </Card>

        <Card title="Understanding" state={config} wide>
          <ConversationPanel onError={setActionError} />
        </Card>

        <Card title="Transcription" state={config} wide>
          <TranscriptionPanel onError={setActionError} />
        </Card>
        </TabPanel>

        <TabPanel id="you" active={tab}>
        <Card title="Your setup" state={config} wide>
          <Dashboard auth={auth.status} billing={billing} onError={setActionError} />
        </Card>
        </TabPanel>

        {showCompliance ? (
        <TabPanel id="compliance" active={tab}>
        <Card title="Interview compliance" state={config} wide>
          <CompliancePanel
            status={compliance.status}
            contract={compliance.contract}
            busy={compliance.busy}
            error={compliance.error}
            loadContract={compliance.loadContract}
            acceptOverride={acceptOverride}
            enableCompliance={() => void compliance.enableCompliance()}
            dismissError={compliance.dismissError}
          />
        </Card>
        </TabPanel>
        ) : null}

        <TabPanel id="avatar" active={tab}>
        <Card title={COMMUNITY ? "Live Avatar" : "Live Avatar (experimental)"} state={config} wide>
          <AvatarPreferences onError={setActionError} />
        </Card>
        </TabPanel>

        <TabPanel id="mirror" active={tab}>
        <Card title="Phone mirror" state={config} wide>
          {COMMUNITY ? (
            <ProLock
              feature="Phone Connection"
              detail="Mirror the live interview to your phone, paired over your own network."
            />
          ) : phoneAllowed ? (
            <MirrorPanel onError={setActionError} />
          ) : (
            <PremiumLock
              feature="Phone Connection"
              detail="Mirror the live interview to your phone, paired over your own network. It comes with Premium."
            />
          )}
        </Card>
        </TabPanel>

        <TabPanel id="training" active={tab}>
        {COMMUNITY ? (
          <ProLock
            feature="Training"
            detail="Train your answers with the GPT-Live interviewer, drills, calibration and your own voice profile."
          />
        ) : (
        /* One component rather than fourteen cards: only one stage of spec
           §13's journey is on the screen at a time. Every hook is still owned
           here, for the reasons written beside each of them. */
        <TrainingWorkspace
          training={training}
          calibration={calibration}
          guided={guided}
          drill={drill}
          improvement={improvement}
          improvable={improvable}
          report={report}
          drift={drift}
          voice={voice}
          data={data}
          settings={settings}
          liveInterviewer={
            <LiveDuplexPanel
              config={config.data}
              onConfigChanged={config.reload}
              onError={setActionError}
            />
          }
        />
        )}
        </TabPanel>

        <TabPanel id="brain" active={tab}>
        {COMMUNITY ? (
          <ProLock
            feature="Second Brain"
            detail="Ground every answer in your own Obsidian vault, CV and documents: search, import and add to your notes."
          />
        ) : (
          <>
        <Card title="Second Brain" state={config} wide>
          <VaultPanel onError={setActionError} />
        </Card>

        <Card title="Add to the Second Brain" state={config} wide>
          <IngestPanel onError={setActionError} />
        </Card>
          </>
        )}
        </TabPanel>

        <TabPanel id="devices" active={tab}>
        <Card title="Audio devices" state={config} wide>
          <AudioPanel
            config={config.data}
            onConfigChanged={config.reload}
            onError={setActionError}
          />
        </Card>

        <Card title="Answer engine" state={config} wide>
          <LiveAnswerPanel
            config={config.data}
            onConfigChanged={config.reload}
            onError={setActionError}
          />
        </Card>

        <Card title="JB-Live agents" state={config} wide>
          <LiveAgentsPanel
            config={config.data}
            onConfigChanged={config.reload}
            onError={setActionError}
          />
        </Card>

        <Card title="Overlays" state={displays} wide>
          <p className="note">
            Transparent, always-on-top, and remembered per display. Locking makes an
            overlay click-through, so the window underneath keeps the mouse.
          </p>
          <label className="choice">
            <input
              type="checkbox"
              checked={config.data?.overlay.arrange_at_start ?? true}
              onChange={(event) => {
                setActionError(null);
                api
                  .setArrangeAtStart(event.target.checked)
                  .then(() => config.reload())
                  .catch((raw: unknown) => setActionError(describeError(raw)));
              }}
            />
            <span>
              Arrange the windows at start: this app on the left, the ticker over the answer on the
              right, filling the screen.
            </span>
          </label>
          <button
            type="button"
            className="ghost"
            onClick={() => {
              setActionError(null);
              api.arrangeWindows().catch((raw: unknown) => setActionError(describeError(raw)));
            }}
          >
            Arrange now
          </button>
          <div className="overlay-controls">
            {OVERLAY_KINDS.map((kind) => (
              <OverlayPanel
                key={kind}
                kind={kind}
                displays={displays.data ?? []}
                onError={setActionError}
              />
            ))}
          </div>
        </Card>

        <Card title="Displays" state={displays}>
          <ul className="displays">
            {(displays.data ?? []).map((display) => (
              <li key={display.name}>
                <span className={`dot ${display.primary ? 'dot--ok' : 'dot--off'}`} aria-hidden="true" />
                <div>
                  <span>{display.name}</span>
                  <p className="check__detail mono">
                    {display.width}×{display.height} @ {display.scaleFactor}× · origin {display.x},
                    {display.y}
                  </p>
                </div>
              </li>
            ))}
          </ul>
        </Card>
        </TabPanel>

        <TabPanel id="models" active={tab}>
        <Card title="Local models" state={config} wide>
          {COMMUNITY ? (
            <ProLock
              feature="Local runtimes"
              detail="Run the answers on Ollama, LM Studio or Lizard on your own PC instead of a cloud provider."
            />
          ) : (
          <LocalModelsPanel
            config={config.data}
            assignments={assignments.data}
            onConfigChanged={() => {
              config.reload();
              assignments.reload();
            }}
            onError={setActionError}
          />
          )}
        </Card>

        <Card title="Quality profile" state={config}>
          <p className="note">
            Profiles swap the whole role mapping at once. No model name is hard-coded
            anywhere outside the configuration.
          </p>
          <div className="profiles" role="group" aria-label="Quality profile">
            {QUALITY_PROFILES.map((profile) => (
              <button
                key={profile}
                type="button"
                className={`profile ${activeProfile === profile ? 'profile--active' : ''}`}
                disabled={busy || activeProfile === null}
                onClick={() => changeProfile(profile)}
              >
                {profile}
              </button>
            ))}
          </div>
        </Card>

        <Card title="Model routing" state={assignments} wide>
          <table className="routing">
            <thead>
              <tr>
                <th>Role</th>
                <th>Provider</th>
                <th>Model</th>
                <th>Fallback</th>
                <th>Timeout</th>
              </tr>
            </thead>
            <tbody>
              {MODEL_ROLES.map((role) => {
                const assignment = assignments.data?.find((entry) => entry.role === role);
                return (
                  <tr key={role}>
                    <td>
                      {roleLabel(role)}
                      {assignment?.overridden ? <span className="tag">override</span> : null}
                    </td>
                    <td>{assignment ? providerLabel(assignment.provider) : '—'}</td>
                    <td className="mono">{assignment?.model ? displayModel(assignment.model) : '—'}</td>
                    <td className="mono muted">{fallbackText(assignment)}</td>
                    <td className="mono muted">{timeoutText(assignment)}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </Card>

        <Card title="Providers" state={health}>
          <p className="note">
            {COMMUNITY
              ? 'Your keys stay in Windows Credential Manager and never cross into this window. Local runtimes come with JBWhisper Pro.'
              : <>Keys are read by Rust from <code>.env</code> and never cross into this window.</>}
          </p>
          <ul className="providers">
            {(health.data?.providers ?? [])
              .filter((provider) => !COMMUNITY || provider.provider === 'openai' || provider.provider === 'openrouter')
              .map((provider) => (
              <li key={provider.provider} className="provider">
                <span
                  className={`dot ${provider.configured ? 'dot--ok' : 'dot--off'}`}
                  aria-hidden="true"
                />
                <span className="provider__name">{providerLabel(provider.provider)}</span>
                <span className="provider__detail">
                  {provider.configured ? provider.baseUrl : COMMUNITY ? 'add your key under Your setup' : `set ${provider.envVar}`}
                </span>
              </li>
            ))}
          </ul>
        </Card>

        <Card title="Feature flags" state={config}>
          <ul className="flags">
            {(config.data ? Object.entries(config.data.features) : []).map(([name, enabled]) => (
              <li key={name}>
                <span className={`dot ${enabled ? 'dot--ok' : 'dot--off'}`} aria-hidden="true" />
                {name.replaceAll('_', ' ')}
              </li>
            ))}
          </ul>
        </Card>

        <Card title="Retrieval budget" state={config}>
          {config.data ? (
            <dl className="facts">
              <Fact label="Max tool calls" value={String(config.data.retrieval.max_tool_calls)} />
              <Fact
                label="Candidate pool"
                value={`${config.data.retrieval.max_raw_chunks} raw → ${config.data.retrieval.max_final_chunks} final`}
              />
              <Fact
                label="Evidence tokens"
                value={String(config.data.retrieval.evidence_token_budget)}
              />
              <Fact
                label="Answer budget"
                value={`${config.data.retrieval.answer_time_budget_ms} ms`}
              />
            </dl>
          ) : null}
        </Card>
        </TabPanel>

        <TabPanel id="diagnostics" active={tab}>
        <Card title="Latency" state={benchmarks} wide>
          {benchmarks.data ? (
            benchmarks.data.stages.length === 0 ? (
              <p className="check__detail">
                Nothing measured yet. These are recorded on the live path rather
                than in a harness, so they appear once a session has run and a
                question has been answered.
              </p>
            ) : (
              <>
                <table className="stages">
                  <thead>
                    <tr>
                      <th scope="col">stage</th>
                      {/* Sample count before the percentiles, always: a p95
                          over six samples is the slowest of six. */}
                      <th scope="col" className="stages__number">n</th>
                      <th scope="col" className="stages__number">p50</th>
                      <th scope="col" className="stages__number">p90</th>
                      <th scope="col" className="stages__number">p95</th>
                      <th scope="col" className="stages__number">target</th>
                      <th scope="col">&nbsp;</th>
                    </tr>
                  </thead>
                  <tbody>
                    {benchmarks.data.stages.map((stage) => (
                      <StageRow key={stage.stage} stage={stage} />
                    ))}
                  </tbody>
                </table>
                <div className="audio__bar">
                  <button type="button" className="toggle" onClick={saveReport} disabled={busy}>
                    save report
                  </button>
                  {savedReport ? (
                    <span className="check__detail mono" title={savedReport}>
                      written to {savedReport}
                    </span>
                  ) : null}
                </div>
              </>
            )
          ) : null}
        </Card>

        <Card title="Training" state={trainingMetrics} wide>
          <TrainingMetrics metrics={trainingMetrics.data} />
        </Card>

        <Card title="Backend" state={info}>
          {info.data ? (
            <dl className="facts">
              <Fact label="Data directory" value={info.data.dataDir} mono />
              <Fact label="Configuration" value={info.data.configFile} mono />
              <Fact label="Logs" value={info.data.logsDir} mono />
              <Fact label="Uptime" value={`${info.data.uptimeSeconds}s`} />
            </dl>
          ) : null}
        </Card>

        <Card title="Health" state={health}>
          {health.data ? (
            <ul className="checks">
              <Check ok={health.data.configValid} label="Configuration valid">
                {health.data.configError}
              </Check>
              <Check ok={health.data.vaultConfigured} label="Vault configured">
                {health.data.vaultConfigured ? null : 'Choose an Obsidian vault in phase 5.'}
              </Check>
              <Check ok={health.data.vaultReadable} label="Vault readable" />
              <Check
                ok={health.data.unusableRoles.length === 0}
                label="Every model role has a credential"
              >
                {health.data.unusableRoles.length > 0
                  ? `Unusable: ${health.data.unusableRoles.map(roleLabel).join(', ')}`
                  : null}
              </Check>
            </ul>
          ) : null}
        </Card>
        </TabPanel>
      </main>
      </>
      )}

      </div>
    </PlanGuardProvider>
  );
}

// ---------------------------------------------------------------------------
// Overlay controls
// ---------------------------------------------------------------------------

interface OverlayPanelProps {
  kind: OverlayKind;
  displays: DisplayInfo[];
  onError: (message: string | null) => void;
}

function OverlayPanel({ kind, displays, onError }: OverlayPanelProps): JSX.Element {
  const [settings, setSettings] = useState<OverlayWindowConfig | null>(null);

  useEffect(() => {
    let current = true;
    void api
      .getOverlaySettings(kind)
      .then((loaded) => {
        if (current) setSettings(loaded);
      })
      .catch((raw: unknown) => onError(describeError(raw)));
    return () => {
      current = false;
    };
  }, [kind, onError]);

  /** Apply optimistically, then reconcile with what the backend stored. */
  const apply = useCallback(
    (change: Partial<OverlayWindowConfig>, action: Promise<void>) => {
      setSettings((previous) => (previous ? { ...previous, ...change } : previous));
      onError(null);
      action
        .then(() => api.getOverlaySettings(kind))
        .then(setSettings)
        .catch((raw: unknown) => {
          onError(describeError(raw));
          void api.getOverlaySettings(kind).then(setSettings);
        });
    },
    [kind, onError],
  );

  if (!settings) {
    return <div className="overlay-panel overlay-panel--loading">loading {kind}…</div>;
  }

  return (
    <div className="overlay-panel">
      <header>
        <h3>{overlayLabel(kind)}</h3>
        <button
          type="button"
          className={`toggle ${settings.visible ? 'toggle--on' : ''}`}
          onClick={() => apply({ visible: !settings.visible }, api.setOverlayVisible(kind, !settings.visible))}
        >
          {settings.visible ? 'visible' : 'hidden'}
        </button>
      </header>

      <div className="overlay-panel__row">
        <Toggle
          label="Locked"
          hint="click-through"
          on={settings.locked}
          onChange={(next) => apply({ locked: next }, api.setOverlayLocked(kind, next))}
        />
        <Toggle
          label="Blur"
          hint="native acrylic"
          on={settings.blur}
          onChange={(next) => apply({ blur: next }, api.setOverlayBlur(kind, next))}
        />
      </div>

      <label className="slider">
        <span>
          Opacity <span className="muted mono">{Math.round(settings.opacity * 100)}%</span>
        </span>
        <input
          type="range"
          min={15}
          max={100}
          step={1}
          value={Math.round(settings.opacity * 100)}
          onChange={(event) => {
            const opacity = Number(event.target.value) / 100;
            apply({ opacity }, api.setOverlayOpacity(kind, opacity));
          }}
        />
      </label>

      <label className="select">
        <span>Display</span>
        <select
          value={settings.display ?? ''}
          onChange={(event) => {
            const display = event.target.value;
            if (!display) return;
            apply({ display }, api.setOverlayDisplay(kind, display));
          }}
        >
          <option value="">(current)</option>
          {displays.map((display) => (
            <option key={display.name} value={display.name}>
              {display.name}
              {display.primary ? ' · primary' : ''}
            </option>
          ))}
        </select>
      </label>
    </div>
  );
}

function Toggle({
  label,
  hint,
  on,
  onChange,
}: {
  label: string;
  hint: string;
  on: boolean;
  onChange: (next: boolean) => void;
}): JSX.Element {
  return (
    <button type="button" className={`toggle ${on ? 'toggle--on' : ''}`} onClick={() => onChange(!on)}>
      {label}
      <span className="toggle__hint">{hint}</span>
    </button>
  );
}

// ---------------------------------------------------------------------------
// Shared pieces
// ---------------------------------------------------------------------------

function fallbackText(assignment: RoleAssignment | undefined): string {
  if (!assignment?.fallbackModel) return '—';
  const provider = assignment.fallbackProvider
    ? `${providerLabel(assignment.fallbackProvider)} · `
    : '';
  return `${provider}${assignment.fallbackModel}`;
}

function timeoutText(assignment: RoleAssignment | undefined): string {
  if (!assignment) return '—';
  return assignment.timeoutMs === 0 ? 'persistent' : `${assignment.timeoutMs} ms`;
}

interface CardProps {
  title: string;
  state: { loading: boolean; error: string | null; reload: () => void };
  wide?: boolean;
  children: ReactNode;
}

function Card({ title, state, wide = false, children }: CardProps): JSX.Element {
  return (
    <section className={`card ${wide ? 'card--wide' : ''}`}>
      <header className="card__header">
        <h2>{title}</h2>
        <button type="button" className="ghost" onClick={state.reload} disabled={state.loading}>
          {state.loading ? '…' : 'refresh'}
        </button>
      </header>
      {state.error ? <p className="banner banner--error">{state.error}</p> : children}
    </section>
  );
}

/**
 * One measured stage.
 *
 * The verdict column says "too few samples" rather than a tick when the
 * percentiles are built on too little: a number quoted without its sample count
 * gets treated as a bound. And missing a target is reported as information
 * rather than as a failure — a slow stage on a slow network says something
 * about the network, and colouring it red teaches nobody anything.
 */
function StageRow({ stage }: { stage: BenchmarkSummary }): JSX.Element {
  const verdict = !stage.trustworthy
    ? 'too few samples'
    : stage.withinTarget
      ? 'within target'
      : 'OVER TARGET';

  return (
    <tr>
      <td>{stageLabel(stage.stage)}</td>
      <td className="stages__number mono">{stage.samples}</td>
      <td className="stages__number mono">{stage.p50Ms}ms</td>
      <td className="stages__number mono">{stage.p90Ms}ms</td>
      <td className="stages__number mono">{stage.p95Ms}ms</td>
      <td className="stages__number mono">{stage.targetP95Ms}ms</td>
      <td
        className={
          stage.trustworthy && !stage.withinTarget ? 'stages__verdict--over' : undefined
        }
      >
        {verdict}
      </td>
    </tr>
  );
}

function Fact({
  label,
  value,
  mono = false,
}: {
  label: string;
  value: string;
  mono?: boolean;
}): JSX.Element {
  return (
    <>
      <dt>{label}</dt>
      <dd className={mono ? 'mono' : undefined} title={value}>
        {value}
      </dd>
    </>
  );
}

function Check({
  ok,
  label,
  children,
}: {
  ok: boolean;
  label: string;
  children?: ReactNode;
}): JSX.Element {
  return (
    <li>
      <span className={`dot ${ok ? 'dot--ok' : 'dot--warn'}`} aria-hidden="true" />
      <div>
        <span>{label}</span>
        {children ? <p className="check__detail">{children}</p> : null}
      </div>
    </li>
  );
}

// ---------------------------------------------------------------------------
// Run icons: ticker and answer box on/off, and Clear (with Undo).
// ---------------------------------------------------------------------------

interface RunIconsProps {
  onError: (message: string | null) => void;
  /** Re-read the session and training state after a run was stopped. */
  onRunStopped: () => void;
  /** A run is going (the Undo offer ends when the next one starts). */
  running: boolean;
}

function TickerIcon(): JSX.Element {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={2} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <rect x="3" y="7" width="18" height="10" rx="2" />
      <path d="M7 12h6M15 12h2" />
    </svg>
  );
}

function AnswerIcon(): JSX.Element {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={2} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M4 5h16v11H9l-5 4z" />
      <path d="M8 9h8M8 12h5" />
    </svg>
  );
}

function ClearIcon(): JSX.Element {
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth={2} strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d="M4 7h16M10 11v6M14 11v6" />
      <path d="M6 7l1 13h10l1-13M9 7V4h6v3" />
    </svg>
  );
}

function RunIcons({ onError, onRunStopped, running }: RunIconsProps): JSX.Element {
  const [visible, setVisible] = useState<Record<OverlayKind, boolean | null>>({ ticker: null, answer: null });
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const [undoable, setUndoable] = useState(false);

  // The overlays can be hidden from their own windows as well, and their
  // settings event goes only to them, so this re-reads on a short beat.
  const readVisibility = useCallback(() => {
    for (const kind of ['ticker', 'answer'] as const) {
      void api
        .getOverlaySettings(kind)
        .then((settings) => setVisible((previous) => ({ ...previous, [kind]: settings.visible })))
        .catch(() => {
          // Unknown stays unknown; the next beat tries again.
        });
    }
  }, []);
  useEffect(() => {
    readVisibility();
    void api.clearedRunAvailable().then(setUndoable).catch(() => setUndoable(false));
    const timer = window.setInterval(readVisibility, 2500);
    window.addEventListener('focus', readVisibility);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener('focus', readVisibility);
    };
  }, [readVisibility]);

  // A new run replaces what Clear kept, so the offer goes with it.
  useEffect(() => {
    if (running) setUndoable(false);
  }, [running]);

  const toggle = useCallback(
    (kind: OverlayKind) => {
      const next = !(visible[kind] ?? false);
      setVisible((previous) => ({ ...previous, [kind]: next }));
      onError(null);
      api
        .setOverlayVisible(kind, next)
        .catch((raw: unknown) => onError(describeError(raw)))
        .finally(readVisibility);
    },
    [onError, readVisibility, visible],
  );

  const clear = useCallback(
    (stopRunning: boolean) => {
      setBusy(true);
      onError(null);
      api
        .clearRun(stopRunning)
        .then((outcome) => {
          setConfirming(false);
          setUndoable(outcome.undoable);
          if (outcome.stopped) onRunStopped();
        })
        .catch((raw: unknown) => {
          const message = describeError(raw);
          // The backend is the one that knows a run is going: ask first.
          if (!stopRunning && /still going/i.test(message)) setConfirming(true);
          else onError(message);
        })
        .finally(() => setBusy(false));
    },
    [onError, onRunStopped],
  );

  const undo = useCallback(() => {
    setBusy(true);
    onError(null);
    api
      .undoClearRun()
      .then(() => setUndoable(false))
      .catch((raw: unknown) => onError(describeError(raw)))
      .finally(() => setBusy(false));
  }, [onError]);

  return (
    <>
      {undoable && !running ? (
        <span className="run-undo" role="status">
          Run cleared
          <button type="button" onClick={undo} disabled={busy}>
            Undo
          </button>
        </span>
      ) : null}
      <span className="run-icons">
        <button
          type="button"
          className={`run-icon ${visible.ticker ? 'run-icon--on' : ''}`}
          title={visible.ticker ? 'Hide the ticker' : 'Show the ticker'}
          aria-label={visible.ticker ? 'Hide the ticker' : 'Show the ticker'}
          aria-pressed={visible.ticker ?? false}
          onClick={() => toggle('ticker')}
        >
          <TickerIcon />
        </button>
        <button
          type="button"
          className={`run-icon ${visible.answer ? 'run-icon--on' : ''}`}
          title={visible.answer ? 'Hide the answer box' : 'Show the answer box'}
          aria-label={visible.answer ? 'Hide the answer box' : 'Show the answer box'}
          aria-pressed={visible.answer ?? false}
          onClick={() => toggle('answer')}
        >
          <AnswerIcon />
        </button>
        <button
          type="button"
          className="run-icon run-icon--clear"
          title="Clear the run: memory, ticker and answers"
          aria-label="Clear the run"
          disabled={busy}
          onClick={() => clear(false)}
        >
          <ClearIcon />
        </button>
      </span>
      {confirming ? (
        <div className="modal" role="alertdialog" aria-modal="true" aria-labelledby="clear-run-title">
          <div className="modal__panel">
            <div className="modal__body">
              <h2 id="clear-run-title">Stop the run and clear it?</h2>
              <p className="note">
                An interview or training is still going. Clearing stops it, then removes everything it holds in
                memory, in the ticker and in the answer box, so a new run starts clean. You can undo the clear
                until the next run starts.
              </p>
              <div className="modal__actions">
                <button type="button" className="ghost" onClick={() => setConfirming(false)} disabled={busy}>
                  Keep running
                </button>
                <button type="button" className="primary" onClick={() => clear(true)} disabled={busy} autoFocus>
                  Stop and clear
                </button>
              </div>
            </div>
          </div>
        </div>
      ) : null}
    </>
  );
}
