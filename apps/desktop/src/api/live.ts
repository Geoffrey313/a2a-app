// Shared liveness model for the real-time views (A2A-US-014, CA-01/CA-02).
//
// A live view distinguishes three orthogonal things, never collapsed into one
// value:
//   - phase: whether any data has loaded yet (loading), is shown (ready), or a
//     first read failed with nothing to show (error);
//   - freshness: whether the last successful read is recent (live) or older than
//     the stale threshold (stale);
//   - connection: whether the most recent read attempt succeeded (ok) or failed
//     while last-known data stays on screen (reconnecting).
// This lets the UI keep the last-known data visible during a disconnection and
// still tell the operator it is stale and reconnecting.

export type LivePhase = 'loading' | 'ready' | 'error';
export type Freshness = 'live' | 'stale';
export type Connection = 'ok' | 'reconnecting';

export interface Liveness {
  phase: LivePhase;
  freshness: Freshness;
  connection: Connection;
  // When the last successful read completed, for the age shown beside the data.
  lastOkAtMs: number | null;
}

// A bounded re-read cadence for the observed view: a silent engine change to the
// canonical files is caught within one interval even when no flow-event fires.
export const RUN_REFRESH_MS = 2000;
// Data older than this reads as stale. Two intervals, so a single missed read
// does not flip the badge.
export const STALE_AFTER_MS = RUN_REFRESH_MS * 2 + 500;

export function initialLiveness(): Liveness {
  return { phase: 'loading', freshness: 'live', connection: 'ok', lastOkAtMs: null };
}

// Fold a read outcome into the liveness state. `hadData` is whether any data was
// already on screen, so a failed first read is an error while a later failure
// keeps the data and only marks the connection as reconnecting.
export function afterRead(prev: Liveness, ok: boolean, hadData: boolean, nowMs: number): Liveness {
  if (ok) {
    return { phase: 'ready', freshness: 'live', connection: 'ok', lastOkAtMs: nowMs };
  }
  return {
    phase: hadData ? 'ready' : 'error',
    freshness: prev.lastOkAtMs != null && nowMs - prev.lastOkAtMs > STALE_AFTER_MS ? 'stale' : prev.freshness,
    connection: 'reconnecting',
    lastOkAtMs: prev.lastOkAtMs,
  };
}

// Recompute only the freshness against the current time, for the periodic tick
// that ages the data without a new read.
export function withFreshness(prev: Liveness, nowMs: number): Liveness {
  const freshness: Freshness =
    prev.lastOkAtMs != null && nowMs - prev.lastOkAtMs > STALE_AFTER_MS ? 'stale' : 'live';
  return freshness === prev.freshness ? prev : { ...prev, freshness };
}
