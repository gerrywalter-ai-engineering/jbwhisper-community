/**
 * Local model runtimes, and which part of the app uses which model.
 *
 * Two jobs on one screen, and they belong together: the routing selector is
 * useless without knowing whether the runtime behind it is up, and the status
 * light is uninteresting until you can point something at it.
 *
 * # What the states mean
 *
 * A runtime has four, not two, and the backend has already written the sentence
 * for each — including the command that fixes it. Nothing here reinvents that
 * copy, because "not working" with the wrong advice is worse than no advice:
 * telling somebody to restart a server that is already running, when the real
 * problem is that it holds no model, costs them the interview they were about
 * to start.
 *
 * # Why every role is listed
 *
 * The point of routing per role rather than per app is that the roles are not
 * equally demanding. Understanding a question and picking a retrieval plan run
 * happily on a small local model; writing the answer somebody reads aloud may
 * not. So the table shows all of them and lets each one be pointed
 * independently, rather than offering one "use local models" switch that has to
 * be wrong for something.
 */

import { useCallback, useEffect, useMemo, useState, type JSX } from 'react';

import { api, describeError } from '../lib/ipc';
import {
  MODEL_ROLES,
  isLocalProvider,
  localLampClass,
  providerLabel,
  roleLabel,
  type AppConfig,
  type LocalProviderStatus,
  type ModelRole,
  type Provider,
  type RoleAssignment,
} from '../lib/types';

/** How often to re-probe while this panel is open. */
const POLL_MS = 5_000;

/**
 * The one role no local runtime can take.
 *
 * Transcription needs either a realtime audio socket or a file-transcription
 * endpoint. Lizard, Ollama and llama.cpp offer neither — they speak chat
 * completions — so the selector does not offer them here, and the backend
 * refuses the pairing with the reason if something asks anyway.
 *
 * The hosted two both work, differently, and the difference is worth showing
 * rather than hiding: OpenAI streams words while somebody is still talking;
 * OpenRouter transcribes each finished sentence. Somebody choosing between them
 * is trading latency for not needing an OpenAI key, and that is a decision they
 * can only make if the screen says so.
 */
const TRANSCRIPTION_ROLE: ModelRole = 'realtime_stt';
const TRANSCRIPTION_PROVIDERS: readonly Provider[] = ['openai', 'openrouter'];

/**
 * The transcription models OpenRouter actually serves.
 *
 * Offered rather than typed. The role ships pointed at `gpt-live-transcribe`,
 * which is realtime-only and which OpenRouter answers "does not exist" for —
 * once per sentence, for a whole interview. The backend translates that name
 * anyway; this is so nobody has to rely on the translation.
 *
 * Verified against the live endpoint by transcribing with each, because
 * OpenRouter's model catalogue lists chat models and omits the audio ones.
 */
const OPENROUTER_TRANSCRIPTION_MODELS: readonly string[] = [
  'openai/gpt-4o-transcribe',
  'openai/gpt-4o-mini-transcribe',
  'openai/whisper-1',
];

export interface LocalModelsPanelProps {
  config: AppConfig | null;
  assignments: RoleAssignment[] | null;
  onConfigChanged: () => void;
  onError: (message: string | null) => void;
}

export function LocalModelsPanel({
  config,
  assignments,
  onConfigChanged,
  onError,
}: LocalModelsPanelProps): JSX.Element {
  const [statuses, setStatuses] = useState<LocalProviderStatus[]>([]);
  const [busy, setBusy] = useState(false);

  const refresh = useCallback(() => {
    void api
      .localProviders()
      .then(setStatuses)
      .catch(() => {
        // A failed probe is not an error worth a banner: the panel already
        // shows every runtime as unreachable, which is what a failure means.
        setStatuses([]);
      });
  }, []);

  useEffect(() => {
    refresh();
    const timer = window.setInterval(refresh, POLL_MS);
    return () => window.clearInterval(timer);
  }, [refresh]);

  const byProvider = useMemo(
    () => new Map(statuses.map((status) => [status.provider, status])),
    [statuses],
  );

  /** Providers that can actually be chosen for a role right now. */
  const selectable = useMemo<readonly Provider[]>(() => {
    const local = statuses
      .filter((status) => status.state === 'ready' && status.entitled)
      .map((status) => status.provider);
    // The frontier providers are always offered: they are unchanged by any of
    // this, and hiding them behind a local runtime's health would be absurd.
    return [...local, 'openai', 'openrouter'];
  }, [statuses]);

  // Transcription is the one role a local runtime cannot take.
  const transcriptionProviders = TRANSCRIPTION_PROVIDERS;

  const route = useCallback(
    (role: ModelRole, provider: Provider, model: string) => {
      setBusy(true);
      onError(null);
      api
        .setRoleRoute(role, provider, model)
        .then(onConfigChanged)
        .catch((raw: unknown) => onError(describeError(raw)))
        .finally(() => setBusy(false));
    },
    [onConfigChanged, onError],
  );

  const clear = useCallback(
    (role: ModelRole) => {
      setBusy(true);
      onError(null);
      api
        .clearRoleRoute(role)
        .then(onConfigChanged)
        .catch((raw: unknown) => onError(describeError(raw)))
        .finally(() => setBusy(false));
    },
    [onConfigChanged, onError],
  );

  return (
    <div className="panel">
      <section>
        <h3>Local runtimes</h3>
        <p className="hint">
          A local model answers without a single byte of the interview leaving this machine, and
          without a per-token cost. Lizard is included on every plan.
        </p>

        <div className="runtimes">
          {statuses.map((status) => (
            <RuntimeRow key={status.provider} status={status} onRetry={refresh} />
          ))}
          {statuses.length === 0 && <p className="hint">Checking…</p>}
        </div>
      </section>

      <section>
        <h3>What each part of the app uses</h3>
        <p className="hint">
          Each role is routed on its own. Understanding a question runs happily on a small local
          model; the answer somebody reads aloud may want a frontier one. Leave a role on{' '}
          <strong>Profile</strong> to let the active quality profile choose.
        </p>

        <table className="routes">
          <thead>
            <tr>
              <th>Role</th>
              <th>Provider</th>
              <th>Model</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {MODEL_ROLES.map((role) => (
              <RoleRow
                key={role}
                role={role}
                assignment={assignments?.find((entry) => entry.role === role) ?? null}
                overridden={Boolean(config?.models.overrides?.[role])}
                selectable={role === TRANSCRIPTION_ROLE ? transcriptionProviders : selectable}
                statuses={byProvider}
                busy={busy}
                onRoute={route}
                onClear={clear}
              />
            ))}
          </tbody>
        </table>
      </section>
    </div>
  );
}

function RuntimeRow({
  status,
  onRetry,
}: {
  status: LocalProviderStatus;
  onRetry: () => void;
}): JSX.Element {
  const install = status.state === 'unreachable';

  return (
    <div className="runtime">
      <span className={`dot ${localLampClass(status)}`} aria-hidden="true" />
      <div className="runtime__body">
        <strong>
          {status.label}
          {status.state === 'ready' && status.entitled && (
            <span className="tag tag--ok">Connected</span>
          )}
          {!status.entitled && <span className="tag">Lifetime</span>}
        </strong>
        <small className="mono">{status.baseUrl}</small>
        <small>
          {status.entitled
            ? status.message
            : `${status.message} Available on the Lifetime plan.`}
        </small>
        {status.models.length > 0 && (
          <small className="mono">
            {status.models.length} model{status.models.length === 1 ? '' : 's'}:{' '}
            {status.models.slice(0, 4).join(', ')}
            {status.models.length > 4 ? ' …' : ''}
          </small>
        )}
        {status.state === 'ready' && (
          <small className="hint">Answered in {status.latencyMs} ms.</small>
        )}
      </div>
      <div className="runtime__actions">
        <button type="button" className="ghost" onClick={onRetry}>
          Re-check
        </button>
        {install && (
          <button
            type="button"
            className="ghost"
            onClick={() => void api.openInstallPage(status.provider).catch(() => undefined)}
          >
            Install {status.label}
          </button>
        )}
      </div>
    </div>
  );
}

function RoleRow({
  role,
  assignment,
  overridden,
  selectable,
  statuses,
  busy,
  onRoute,
  onClear,
}: {
  role: ModelRole;
  assignment: RoleAssignment | null;
  overridden: boolean;
  selectable: readonly Provider[];
  statuses: Map<Provider, LocalProviderStatus>;
  busy: boolean;
  onRoute: (role: ModelRole, provider: Provider, model: string) => void;
  onClear: (role: ModelRole) => void;
}): JSX.Element {
  const current = assignment?.provider ?? 'openai';
  const models = statuses.get(current)?.models ?? [];

  return (
    <tr>
      <td>
        {roleLabel(role)}
        {role === TRANSCRIPTION_ROLE && (
          <small className="hint">
            {' '}
            {current === 'openrouter'
              ? 'Transcribes each finished sentence. No OpenAI key needed; text arrives a moment after the speaker stops.'
              : 'Streams words as they are spoken. Needs an OpenAI key — switch to OpenRouter if you do not have one.'}
          </small>
        )}
      </td>
      <td>
        <select
          value={current}
          disabled={busy}
          onChange={(event) => {
            const provider = event.target.value as Provider;
            // Choosing a local runtime picks its first model, because a
            // provider with no model is not a route. The model select below
            // then changes it.
            const first = statuses.get(provider)?.models[0];
            onRoute(role, provider, isLocalProvider(provider) ? (first ?? '') : (assignment?.model ?? ''));
          }}
        >
          {selectable.map((provider) => (
            <option key={provider} value={provider}>
              {providerLabel(provider)}
            </option>
          ))}
        </select>
      </td>
      <td>
        {role === TRANSCRIPTION_ROLE && current === 'openrouter' ? (
          <select
            value={assignment?.model ?? ''}
            disabled={busy}
            onChange={(event) => onRoute(role, current, event.target.value)}
          >
            {/* What is configured, when it is not one of these — so the
                selector shows the truth rather than silently reading as the
                first option. */}
            {assignment?.model && !OPENROUTER_TRANSCRIPTION_MODELS.includes(assignment.model) ? (
              <option value={assignment.model}>{assignment.model} (not served here)</option>
            ) : null}
            {OPENROUTER_TRANSCRIPTION_MODELS.map((model) => (
              <option key={model} value={model}>
                {model}
              </option>
            ))}
          </select>
        ) : isLocalProvider(current) && models.length > 0 ? (
          <select
            value={assignment?.model ?? ''}
            disabled={busy}
            onChange={(event) => onRoute(role, current, event.target.value)}
          >
            {models.map((model) => (
              <option key={model} value={model}>
                {model}
              </option>
            ))}
          </select>
        ) : (
          <span className="mono">{assignment?.model ?? '—'}</span>
        )}
      </td>
      <td>
        {overridden ? (
          <button type="button" className="ghost" disabled={busy} onClick={() => onClear(role)}>
            Use profile
          </button>
        ) : (
          <span className="hint">Profile</span>
        )}
      </td>
    </tr>
  );
}
