// Multi-audit hook: load the derived multi-audit projection for a run and
// attach it to a canonical run directory. The projection is read only; the
// only mutation is the verified attach link. Attach refusals surface as a
// described action error, never as a thrown value. A run-scoped token drops
// any late reply for a previous run, so a stale projection can never overwrite
// the selected run's view.
import { useCallback, useEffect, useRef, useState } from 'react';
import { attachFlowRun, flowAudits } from '../api/review';
import { describeError } from '../api/errors';
import type { MultiAuditView } from '../api/types';

export interface FlowReviews {
  audit: MultiAuditView | null;
  loadError: string | null;
  actionError: string | null;
  busy: boolean;
  reload: () => Promise<void>;
  attach: (runDirectory: string) => Promise<void>;
}

export function useFlowReviews(runId: string): FlowReviews {
  const [audit, setAudit] = useState<MultiAuditView | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const token = useRef(0);

  const reload = useCallback(async () => {
    const ticket = (token.current += 1);
    // Clear immediately on run change: no other run's reports are shown while
    // the selected run loads or after it fails.
    setAudit(null);
    setLoadError(null);
    setActionError(null);
    if (runId === '') {
      return;
    }
    setBusy(true);
    try {
      const next = await flowAudits(runId);
      if (ticket !== token.current) return;
      setAudit(next);
    } catch (reason) {
      if (ticket !== token.current) return;
      setLoadError(describeError(reason));
    } finally {
      if (ticket === token.current) setBusy(false);
    }
  }, [runId]);

  useEffect(() => {
    void reload();
  }, [reload]);

  const attach = useCallback(
    async (runDirectory: string) => {
      const ticket = token.current;
      setBusy(true);
      setActionError(null);
      try {
        // attach_flow_run returns the single cycle shape; the multi projection
        // is read back through flow_audits so the Reviews section shows the
        // attached rounds, not the single-cycle summary.
        await attachFlowRun(runId, runDirectory);
        const next = await flowAudits(runId);
        if (ticket !== token.current) return;
        setAudit(next);
      } catch (reason) {
        if (ticket !== token.current) return;
        setActionError(describeError(reason));
      } finally {
        if (ticket === token.current) setBusy(false);
      }
    },
    [runId],
  );

  return { audit, loadError, actionError, busy, reload, attach };
}
