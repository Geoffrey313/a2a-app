// Single-review hook: load the derived cycle for a run, attach it to a
// canonical run directory, and conclude it. The cycle is read only; the only
// mutations are the verified attach link and the conclude verification. Both
// refusals surface as a described action error, never as a thrown value.
import { useCallback, useEffect, useState } from 'react';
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

  const reload = useCallback(async () => {
    // No run selected yet: the hook stays idle so App can call it
    // unconditionally for the shell inspector without a spurious daemon read.
    if (runId === '') {
      setCycle(null);
      setLoadError(null);
      return;
    }
    setBusy(true);
    try {
      setCycle(await flowCycle(runId));
      setLoadError(null);
    } catch (reason) {
      setLoadError(describeError(reason));
    } finally {
      setBusy(false);
    }
  }, [runId]);

  useEffect(() => {
    void reload();
  }, [reload]);

  const attach = useCallback(
    async (runDirectory: string) => {
      setBusy(true);
      setActionError(null);
      try {
        setCycle(await attachFlowRun(runId, runDirectory));
      } catch (reason) {
        setActionError(describeError(reason));
      } finally {
        setBusy(false);
      }
    },
    [runId],
  );

  const conclude = useCallback(async () => {
    const target = cycle?.writeback.authorized_target;
    if (!target) {
      setActionError('The run has no authorized writeback target.');
      return;
    }
    setBusy(true);
    setActionError(null);
    try {
      await concludeFlow(runId, target);
      // The conclusion changed the derived state; read it back.
      setCycle(await flowCycle(runId));
    } catch (reason) {
      setActionError(describeError(reason));
    } finally {
      setBusy(false);
    }
  }, [runId, cycle?.writeback.authorized_target]);

  return { cycle, loadError, actionError, busy, reload, attach, conclude };
}
