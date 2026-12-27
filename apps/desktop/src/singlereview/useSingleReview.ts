// Single-review hook: load the derived cycle for a run, attach it to a
// canonical run directory, and conclude it. The cycle is read only; the only
// mutations are the verified attach link and the conclude verification. Both
// refusals surface as a described action error, never as a thrown value.
import { useCallback, useEffect, useRef, useState } from 'react';
import { attachFlowRun, concludeFlow, flowCycle } from '../api/review';
import { describeError } from '../api/errors';
import type { ReviewCycleView } from '../api/types';

export interface SingleReview {
  cycle: ReviewCycleView | null;
  loadError: string | null;
  actionError: string | null;
  busy: boolean;
  reload: () => Promise<void>;
  attach: (runDirectory: string) => Promise<void>;
  conclude: () => Promise<void>;
}

export function useSingleReview(runId: string): SingleReview {
  const [cycle, setCycle] = useState<ReviewCycleView | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // A monotonic token identifies the run request in flight. Every async result
  // checks it is still the current one before touching state, so a late reply
  // for a previous run cannot overwrite the selected run's cycle or errors.
  const token = useRef(0);

  const reload = useCallback(async () => {
    const ticket = (token.current += 1);
    // Clear immediately on run change: no other run's evidence, writeback target
    // or Conclude button is shown while the selected run loads or after it fails.
    setCycle(null);
    setLoadError(null);
    setActionError(null);
    // No run selected yet: the hook stays idle so App can call it
    // unconditionally for the shell inspector without a spurious daemon read.
    if (runId === '') {
      return;
    }
    setBusy(true);
    try {
      const next = await flowCycle(runId);
      if (ticket !== token.current) return;
      setCycle(next);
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
        const next = await attachFlowRun(runId, runDirectory);
        if (ticket !== token.current) return;
        setCycle(next);
      } catch (reason) {
        if (ticket !== token.current) return;
        setActionError(describeError(reason));
      } finally {
        if (ticket === token.current) setBusy(false);
      }
    },
    [runId],
  );

  const conclude = useCallback(async () => {
    // Conclude only for the run whose cycle is currently shown, using its own
    // authorized target: a stale cycle from another run can never drive it.
    const current = cycle;
    const target = current?.writeback.authorized_target;
    if (!current || current.app_run_id !== runId || !target) {
      setActionError('The run has no authorized writeback target.');
      return;
    }
    const ticket = token.current;
    setBusy(true);
    setActionError(null);
    try {
      await concludeFlow(runId, target);
      const next = await flowCycle(runId);
      if (ticket !== token.current) return;
      setCycle(next);
    } catch (reason) {
      if (ticket !== token.current) return;
      setActionError(describeError(reason));
    } finally {
      if (ticket === token.current) setBusy(false);
    }
  }, [runId, cycle]);

  return { cycle, loadError, actionError, busy, reload, attach, conclude };
}
