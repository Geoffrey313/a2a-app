// The live source of truth for one run's view (CA-01/CA-02).
//
// It re-reads the run's derived cycle, its projected events and its artifact
// index TOGETHER, on a bounded cadence and on each flow-event, so a silent
// change to the canonical files (no engine signal) and a newly available
// artifact both surface without a manual refresh. One read is in flight per
// view: a tick during a read is skipped, and a late reply for a previous run is
// dropped by a monotonic token. The cycle is the primary signal for the
// freshness model; a transient failure of the events or index keeps their last
// value. The cycle is read only: the only mutations are the verified attach link
// and the conclude verification, both surfaced as a described action error.
import { useCallback, useEffect, useRef, useState } from 'react';
import type { UnlistenFn } from '@tauri-apps/api/event';
import { attachFlowRun, concludeFlow, flowCycle } from '../api/review';
import { flowArtifacts, flowEvents, readArtifact } from '../api/overview';
import { onFlowEvent } from '../api/ipc';
import { describeError } from '../api/errors';
import {
  afterRead,
  initialLiveness,
  withFreshness,
  RUN_REFRESH_MS,
  type Liveness,
} from '../api/live';
import type {
  ArtifactReadView,
  ReviewCycleView,
  RunArtifactsView,
  RunEventsView,
} from '../api/types';

// The read state of one section, so a partial failure is visible rather than
// shown as an empty result. `stale` means the last attempt failed but a prior
// value is kept on screen; `error` means it never loaded.
export type SectionState = 'loading' | 'ready' | 'empty' | 'error' | 'stale';

export interface SingleReview {
  cycle: ReviewCycleView | null;
  events: RunEventsView | null;
  artifacts: RunArtifactsView | null;
  eventsState: SectionState;
  artifactsState: SectionState;
  liveness: Liveness;
  loadError: string | null;
  actionError: string | null;
  // A mutation (attach or conclude) is running.
  busy: boolean;
  // Trigger a live re-read now, keeping the last-known data on failure.
  refresh: () => Promise<void>;
  attach: (runDirectory: string) => Promise<void>;
  conclude: () => Promise<void>;
  // Open one artifact under the per-class content rule (no body for prose).
  openArtifact: (ref: string) => Promise<ArtifactReadView>;
}

export function useSingleReview(runId: string): SingleReview {
  const [cycle, setCycle] = useState<ReviewCycleView | null>(null);
  const [events, setEvents] = useState<RunEventsView | null>(null);
  const [artifacts, setArtifacts] = useState<RunArtifactsView | null>(null);
  const [eventsState, setEventsState] = useState<SectionState>('loading');
  const [artifactsState, setArtifactsState] = useState<SectionState>('loading');
  const [liveness, setLiveness] = useState<Liveness>(initialLiveness);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  // A monotonic token identifies the selected run. Every async result checks it
  // is still current before touching state, so a late reply for a previous run
  // never overwrites the selected run's data.
  const token = useRef(0);
  // One read in flight per view: a tick during a read is skipped.
  const inFlight = useRef(false);
  // Whether a cycle has ever loaded for this run, so a first failure is an error
  // while a later one keeps the last-known cycle on screen.
  const hasCycle = useRef(false);
  // The same, per section, so a failed events or index read shows as stale (last
  // data kept) rather than reverting to an empty result.
  const hasEvents = useRef(false);
  const hasArtifacts = useRef(false);

  const refresh = useCallback(async () => {
    if (runId === '' || inFlight.current) {
      return;
    }
    inFlight.current = true;
    const ticket = token.current;
    try {
      const [c, e, a] = await Promise.allSettled([
        flowCycle(runId),
        flowEvents(runId),
        flowArtifacts(runId),
      ]);
      if (ticket !== token.current) {
        return;
      }
      if (c.status === 'fulfilled') {
        setCycle(c.value);
        hasCycle.current = true;
        setLoadError(null);
      } else if (!hasCycle.current) {
        setLoadError(describeError(c.reason));
      }
      // Events and the index update independently; a transient failure of one
      // keeps its last value and marks the section stale rather than blanking it.
      if (e.status === 'fulfilled') {
        setEvents(e.value);
        hasEvents.current = true;
        setEventsState((e.value.events ?? []).length > 0 ? 'ready' : 'empty');
      } else {
        setEventsState(hasEvents.current ? 'stale' : 'error');
      }
      if (a.status === 'fulfilled') {
        setArtifacts(a.value);
        hasArtifacts.current = true;
        setArtifactsState((a.value.items ?? []).length > 0 ? 'ready' : 'empty');
      } else {
        setArtifactsState(hasArtifacts.current ? 'stale' : 'error');
      }
      // The connection is reconnecting unless every read of the view succeeded,
      // so a partial failure is reflected in the header, not hidden.
      const allOk =
        c.status === 'fulfilled' && e.status === 'fulfilled' && a.status === 'fulfilled';
      setLiveness((prev) => afterRead(prev, allOk, hasCycle.current, Date.now()));
    } finally {
      inFlight.current = false;
    }
  }, [runId]);

  useEffect(() => {
    token.current += 1;
    hasCycle.current = false;
    hasEvents.current = false;
    hasArtifacts.current = false;
    setCycle(null);
    setEvents(null);
    setArtifacts(null);
    setEventsState('loading');
    setArtifactsState('loading');
    setLoadError(null);
    setActionError(null);
    setLiveness(initialLiveness());
    if (runId === '') {
      return;
    }
    let cancelled = false;
    let unlisten: UnlistenFn | undefined;
    void refresh();
    const timer = setInterval(() => {
      // Age the data even when a read is skipped or fails, so the stale badge
      // appears without a successful read.
      setLiveness((prev) => withFreshness(prev, Date.now()));
      void refresh();
    }, RUN_REFRESH_MS);
    // The flow-event stream is an immediate trigger; without a Tauri runtime
    // (browser preview, tests) the subscription is unavailable and the periodic
    // re-read is the only path, exactly as the flow hook does.
    onFlowEvent(() => {
      void refresh();
    })
      .then((fn) => {
        if (cancelled) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      clearInterval(timer);
      unlisten?.();
      token.current += 1;
    };
  }, [runId, refresh]);

  const attach = useCallback(
    async (runDirectory: string) => {
      const ticket = token.current;
      setBusy(true);
      setActionError(null);
      try {
        const next = await attachFlowRun(runId, runDirectory);
        if (ticket !== token.current) {
          return;
        }
        setCycle(next);
        hasCycle.current = true;
        void refresh();
      } catch (reason) {
        if (ticket !== token.current) {
          return;
        }
        setActionError(describeError(reason));
      } finally {
        if (ticket === token.current) {
          setBusy(false);
        }
      }
    },
    [runId, refresh],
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
      if (ticket !== token.current) {
        return;
      }
      void refresh();
    } catch (reason) {
      if (ticket !== token.current) {
        return;
      }
      setActionError(describeError(reason));
    } finally {
      if (ticket === token.current) {
        setBusy(false);
      }
    }
  }, [runId, cycle, refresh]);

  const openArtifact = useCallback(
    (ref: string) => readArtifact(runId, ref),
    [runId],
  );

  return {
    cycle,
    events,
    artifacts,
    eventsState,
    artifactsState,
    liveness,
    loadError,
    actionError,
    busy,
    refresh,
    attach,
    conclude,
    openArtifact,
  };
}
