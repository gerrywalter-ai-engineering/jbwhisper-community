/**
 * The compliance state, as one thing.
 *
 * Mirrors `useAuth` and `useBilling`: one place that knows the command names,
 * one loading flag, one error.
 *
 * The status starts as `null`, meaning *not yet known* rather than *enforcement
 * off*. That distinction matters more here than it does for billing: a badge
 * that renders "Compliance OFF" for a moment on every launch, before the first
 * answer arrives, would be telling somebody their protections are gone when
 * they are not.
 */

import { useCallback, useEffect, useRef, useState } from 'react';

import { api, describeError } from './ipc';
import type {
  ComplianceAcceptanceRequest,
  ComplianceStatus,
  InterviewAuthorization,
  InterviewAuthorizationRequest,
  RenderedContract,
} from './types';

export interface ComplianceController {
  /** `null` until the first answer arrives. */
  status: ComplianceStatus | null;
  /** The authorisation the running session was started under, if any. */
  authorization: InterviewAuthorization | null;
  /** The agreement, once it has been fetched for display. */
  contract: RenderedContract | null;
  busy: boolean;
  error: string | null;
  refresh: () => void;
  /** Fetch the agreement text so it can be shown. */
  loadContract: (onBehalfOf?: string) => void;
  /** Accept it, for your own account or — as an admin — for somebody else. */
  acceptOverride: (
    request: ComplianceAcceptanceRequest,
    affectedSubject?: string,
  ) => Promise<boolean>;
  /** Turn enforcement back on. */
  enableCompliance: (affectedSubject?: string) => Promise<boolean>;
  /** Declare what the next interview may do. */
  authorize: (request: InterviewAuthorizationRequest) => Promise<InterviewAuthorization | null>;
  dismissError: () => void;
}

export function useCompliance(enabled: boolean): ComplianceController {
  const [status, setStatus] = useState<ComplianceStatus | null>(null);
  const [authorization, setAuthorization] = useState<InterviewAuthorization | null>(null);
  const [contract, setContract] = useState<RenderedContract | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const refresh = useCallback(() => {
    if (!enabled) return;
    void (async () => {
      try {
        const [next, current] = await Promise.all([
          api.complianceStatus(),
          api.getInterviewAuthorization(),
        ]);
        if (!mounted.current) return;
        setStatus(next);
        setAuthorization(current);
      } catch (cause) {
        if (!mounted.current) return;
        setError(describeError(cause));
      }
    })();
  }, [enabled]);

  useEffect(refresh, [refresh]);

  const loadContract = useCallback((onBehalfOf?: string) => {
    void (async () => {
      setBusy(true);
      try {
        const next = await api.currentComplianceContract(onBehalfOf);
        if (!mounted.current) return;
        setContract(next);
      } catch (cause) {
        if (!mounted.current) return;
        setError(describeError(cause));
      } finally {
        if (mounted.current) setBusy(false);
      }
    })();
  }, []);

  const acceptOverride = useCallback(
    async (request: ComplianceAcceptanceRequest, affectedSubject?: string) => {
      setBusy(true);
      setError(null);
      try {
        const next = affectedSubject
          ? await api.adminAcceptComplianceOverride(affectedSubject, request)
          : await api.acceptComplianceOverride(request);
        if (mounted.current) setStatus(next);
        return true;
      } catch (cause) {
        if (mounted.current) setError(describeError(cause));
        return false;
      } finally {
        if (mounted.current) setBusy(false);
      }
    },
    [],
  );

  const enableCompliance = useCallback(async (affectedSubject?: string) => {
    setBusy(true);
    setError(null);
    try {
      const next = await api.revokeComplianceOverride(affectedSubject);
      if (mounted.current) setStatus(next);
      return true;
    } catch (cause) {
      if (mounted.current) setError(describeError(cause));
      return false;
    } finally {
      if (mounted.current) setBusy(false);
    }
  }, []);

  const authorize = useCallback(async (request: InterviewAuthorizationRequest) => {
    setBusy(true);
    setError(null);
    try {
      // What comes back is what will be enforced, which is routinely not what
      // was asked for — a Restricted Live session that requested generated
      // answers gets a record without them. Storing the response rather than
      // the request is what keeps the UI describing reality.
      const granted = await api.createInterviewAuthorization(request);
      if (mounted.current) setAuthorization(granted);
      return granted;
    } catch (cause) {
      if (mounted.current) setError(describeError(cause));
      return null;
    } finally {
      if (mounted.current) setBusy(false);
    }
  }, []);

  const dismissError = useCallback(() => setError(null), []);

  return {
    status,
    authorization,
    contract,
    busy,
    error,
    refresh,
    loadContract,
    acceptOverride,
    enableCompliance,
    authorize,
    dismissError,
  };
}
