// Overview and run-read data layer (A2A-US-014). The Overview aggregate is
// composed by the daemon without Git resolution on this frequent path; the run
// reads project events and open artifacts under a per-class content rule. Every
// call goes over the shared invoke bridge, read only.
import { invoke } from './bridge';
import type {
  ArtifactReadView,
  OverviewView,
  RunArtifactsView,
  RunEventsView,
} from './types';

// The Overview aggregate: flow counts, needs-attention items, in-progress and
// recent runs, hosts, working sessions and the local edition.
export function overview(): Promise<OverviewView> {
  return invoke<OverviewView>('overview');
}

// The projected event journal of a run. Safe fields only; unsafe values omitted.
export function flowEvents(runId: string): Promise<RunEventsView> {
  return invoke<RunEventsView>('flow_events', { runId });
}

// The curated artifact index of a run.
export function flowArtifacts(runId: string): Promise<RunArtifactsView> {
  return invoke<RunArtifactsView>('flow_artifacts', { runId });
}

// Open one artifact under the per-class content rule: a structured field
// projection, or explicit unavailability that transmits no body (CA-03).
export function readArtifact(runId: string, artifactRef: string): Promise<ArtifactReadView> {
  return invoke<ArtifactReadView>('read_artifact', { runId, artifactRef });
}
