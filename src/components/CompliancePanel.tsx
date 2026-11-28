/**
 * Compliance settings, and the flow that switches enforcement off.
 *
 * The disable flow is deliberately long. Every step in it exists because an
 * accidental toggle here would be indistinguishable, afterwards, from a
 * deliberate one — and the record has to be able to tell them apart.
 *
 * Re-enabling is one button, on purpose. The asymmetry is the whole design:
 * getting back to the protected state should never require thinking about it.
 *
 * What this component does not do is decide anything. `canDisable` comes from
 * the backend, the contract text comes from the backend, and the backend
 * checks all of it again when the acceptance is submitted. Hiding the button
 * is courtesy; the boundary is in Rust.
 */

import { useCallback, useState, type JSX } from 'react';

import {
  ACKNOWLEDGEMENT_COPY,
  NO_ACKNOWLEDGEMENTS,
  complianceBadge,
  type ComplianceAcknowledgements,
  type ComplianceStatus,
  type RenderedContract,
} from '../lib/types';

/** Below this a typed name is a stray keystroke rather than a signature. */
const MIN_TYPED_NAME = 3;

export interface CompliancePanelProps {
  status: ComplianceStatus | null;
  contract: RenderedContract | null;
  busy: boolean;
  error: string | null;
  loadContract: (onBehalfOf?: string) => void;
  acceptOverride: (
    acknowledgements: ComplianceAcknowledgements,
    typedName: string,
    contractHash: string,
    affectedSubject?: string,
  ) => void;
  enableCompliance: () => void;
  dismissError: () => void;
}

export function CompliancePanel({
  status,
  contract,
  busy,
  error,
  loadContract,
  acceptOverride,
  enableCompliance,
  dismissError,
}: CompliancePanelProps): JSX.Element {
  const [flowOpen, setFlowOpen] = useState(false);
  const [acknowledgements, setAcknowledgements] =
    useState<ComplianceAcknowledgements>(NO_ACKNOWLEDGEMENTS);
  const [typedName, setTypedName] = useState('');
  const [onBehalfOf, setOnBehalfOf] = useState('');

  const openFlow = useCallback(() => {
    // Reset every time. A half-completed flow left from a previous visit would
    // mean somebody could finish an agreement they did not start reading.
    setAcknowledgements(NO_ACKNOWLEDGEMENTS);
    setTypedName('');
    setFlowOpen(true);
    loadContract(onBehalfOf.trim() || undefined);
  }, [loadContract, onBehalfOf]);

  const closeFlow = useCallback(() => {
    setFlowOpen(false);
    setAcknowledgements(NO_ACKNOWLEDGEMENTS);
    setTypedName('');
    dismissError();
  }, [dismissError]);

  if (!status) {
    return (
      <section className="panel">
        <h3>Compliance</h3>
        <p className="hint">Checking…</p>
      </section>
    );
  }

  const badge = complianceBadge(status);
  const allGiven = ACKNOWLEDGEMENT_COPY.every(({ key }) => acknowledgements[key]);
  const signed = typedName.trim().length >= MIN_TYPED_NAME;
  const ready = allGiven && signed && contract !== null;

  return (
    <section className="panel">
      <h3>Compliance</h3>

      {status.complianceModeEnabled ? (
        <p>
          <strong>Compliance Mode is on.</strong> JBWhisper will restrict live interview
          capabilities unless the selected session mode and permissions allow them.
        </p>
      ) : (
        <p className="notice notice-warning">
          <strong>{badge}</strong>
          <br />
          JBWhisper is not applying its normal session-level interview-policy restrictions for
          this account. You remain responsible for the rules of the interview, the assessment
          platform, the employer and applicable law. Recording and local privacy permissions
          remain separate.
        </p>
      )}

      {status.activeSession && (
        <p className="hint">
          This session: <strong>{status.activeSession.modeLabel}</strong> —{' '}
          {status.activeSession.sourceLabel}.
        </p>
      )}

      {error && (
        <p className="notice notice-error" role="alert">
          {error}
        </p>
      )}

      {status.complianceModeEnabled ? (
        <>
          {status.canDisable ? (
            flowOpen ? (
              <div className="compliance-flow">
                <h4>Disable Compliance Mode</h4>
                <p>
                  Turning Compliance Mode off disables JBWhisper&rsquo;s normal product-level
                  interview-policy enforcement. You remain responsible for following the rules of
                  the interview, assessment platform, employer and applicable law. Recording
                  permissions remain separate.
                </p>

                <label className="field">
                  <span>Acting on behalf of (administrators only)</span>
                  <input
                    type="text"
                    value={onBehalfOf}
                    placeholder="Leave empty to change your own account"
                    onChange={(event) => setOnBehalfOf(event.target.value)}
                  />
                </label>

                {contract ? (
                  <>
                    <p className="hint">
                      Agreement version {contract.version}. This is the exact text that will be
                      stored with your acceptance.
                    </p>
                    <pre className="contract" aria-label="Compliance agreement">
                      {contract.text}
                    </pre>
                  </>
                ) : (
                  <p className="hint">Loading the agreement…</p>
                )}

                <fieldset>
                  <legend>Acknowledgements</legend>
                  {ACKNOWLEDGEMENT_COPY.map(({ key, label }) => (
                    <label key={key} className="choice">
                      <input
                        type="checkbox"
                        checked={acknowledgements[key]}
                        onChange={() =>
                          setAcknowledgements((current) => ({
                            ...current,
                            [key]: !current[key],
                          }))
                        }
                      />
                      <span>{label}</span>
                    </label>
                  ))}
                </fieldset>

                <label className="field">
                  <span>Type your account or legal name to confirm</span>
                  <input
                    type="text"
                    value={typedName}
                    autoComplete="off"
                    onChange={(event) => setTypedName(event.target.value)}
                  />
                </label>

                <div className="dialog-actions">
                  <button type="button" onClick={closeFlow} disabled={busy}>
                    Cancel
                  </button>
                  <button
                    type="button"
                    onClick={() => {
                      if (!contract) return;
                      acceptOverride(
                        acknowledgements,
                        typedName.trim(),
                        contract.hashSha256,
                        onBehalfOf.trim() || undefined,
                      );
                      setFlowOpen(false);
                    }}
                    disabled={busy || !ready}
                  >
                    {busy ? 'Saving…' : 'Disable Compliance Mode'}
                  </button>
                </div>
              </div>
            ) : (
              <button type="button" onClick={openFlow} disabled={busy}>
                Disable Compliance Mode
              </button>
            )
          ) : (
            <p className="hint">
              {status.cannotDisableReason ??
                'Compliance Mode can only be disabled by an authorised administrator or an eligible Lifetime account.'}
            </p>
          )}
        </>
      ) : (
        <>
          <button type="button" onClick={enableCompliance} disabled={busy}>
            {busy ? 'Saving…' : 'Enable Compliance Mode'}
          </button>
          <p className="hint">
            Re-enabling does not erase the record that it was disabled. Accepted agreements are
            kept.
          </p>
        </>
      )}

      <p className="hint">
        Policy {status.policyVersion} · agreement {status.contractVersionAvailable}
        {status.activeAcceptanceId ? ` · acceptance ${status.activeAcceptanceId}` : ''}
      </p>
    </section>
  );
}
