// New Flow data layer: preflight, dry run, launch and the Active Flows list,
// over the shared invoke bridge so the browser preview and tests work.
import type { Project } from '../projects/types';
import { invoke } from './bridge';
import type {
  FlowLaunchRequest,
  FlowRunView,
  LaunchOutcome,
  PreflightView,
  SessionHandshake,
} from './types';

// Open a session for a launch, which the daemon requires for the mutation.
export function openFlowSession(): Promise<SessionHandshake> {
  return invoke<SessionHandshake>('open_session');
}

// The projects a flow can launch from.
export function listFlowProjects(): Promise<Project[]> {
  return invoke<Project[]>('list_projects');
}

// Evaluate a launch without any effect.
export function flowPreflight(request: FlowLaunchRequest): Promise<PreflightView> {
  return invoke<PreflightView>('flow_preflight', { request });
}

// A dry run: the preflight with no effect.
export function flowDryRun(request: FlowLaunchRequest): Promise<PreflightView> {
  return invoke<PreflightView>('flow_dry_run', { request });
}

// Launch a flow. The outcome carries the run, or the preflight that refused it.
export function flowLaunch(
  sessionId: string,
  request: FlowLaunchRequest,
): Promise<LaunchOutcome> {
  return invoke<LaunchOutcome>('flow_launch', { sessionId, request });
}

// The launched flows for the Active Flows view.
export function listFlows(): Promise<FlowRunView[]> {
  return invoke<FlowRunView[]>('list_flows');
}
