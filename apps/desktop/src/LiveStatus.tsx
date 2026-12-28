// A compact liveness indicator shared by the real-time views (CA-02). It keeps
// the three dimensions legible: loading, reconnecting (last data retained),
// stale (aged), or live.
import { StatusIndicator } from './primitives';
import type { Status } from './primitives';
import type { Liveness } from './api/live';

function livenessPresentation(l: Liveness): { status: Status; label: string } {
  if (l.phase === 'loading') {
    return { status: 'idle', label: 'loading…' };
  }
  if (l.connection === 'reconnecting') {
    // Staleness stays perceptible during a disconnection: both dimensions show
    // rather than reconnecting hiding stale (plan §6.1).
    const label = l.freshness === 'stale' ? 'stale · reconnecting…' : 'reconnecting…';
    return { status: 'waiting', label };
  }
  if (l.freshness === 'stale') {
    return { status: 'offline', label: 'stale' };
  }
  return { status: 'active', label: 'live' };
}

export function LiveStatus({ liveness }: { liveness: Liveness }) {
  const p = livenessPresentation(liveness);
  return <StatusIndicator status={p.status} label={p.label} />;
}
