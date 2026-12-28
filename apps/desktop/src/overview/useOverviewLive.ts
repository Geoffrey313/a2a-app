// The Overview aggregate as a live resource (A2A-US-014, L1). One read in
// flight, periodic re-read plus flow-event trigger, last-known data kept on a
// transient failure. The daemon composes the aggregate without Git resolution,
// so this frequent refresh stays cheap.
import { overview } from '../api/overview';
import { useLiveResource, type LiveResource } from '../api/useLiveResource';
import type { OverviewView } from '../api/types';

export function useOverviewLive(): LiveResource<OverviewView> {
  return useLiveResource('overview', overview);
}
