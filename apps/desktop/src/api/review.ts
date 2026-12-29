// Single-review data layer: attach a flow to a canonical harness run, read its
// derived cycle, and conclude it. Every call goes over the shared invoke bridge
// so the browser preview and tests work without a daemon. The cycle is read
// only: no endpoint accepts a verdict, so the UI cannot approve its own run.
import { invoke } from './bridge';
import type {
  ConcludeOutcome,
  ControlCommand,
  ControlView,
  LifecycleActionView,
  MultiAuditView,
  RecoveryView,
  ReviewCycleView,
} from './types';

// Bind a launched flow to the canonical run directory that carries its review
// evidence. The binding is verified by the daemon (content, repository, base,
// exact topology, confinement); a single flow cannot bind a multi run or the
// reverse. Serves both the single cycle and the multi-audit projection.
export function attachFlowRun(
  runId: string,
  runDirectory: string,
): Promise<ReviewCycleView> {
  return invoke<ReviewCycleView>('attach_flow_run', { runId, runDirectory });
}

// Read the derived cycle for a run. Before any attachment it reads as
// unattached; an unsupported topology reads supported:false.
export function flowCycle(runId: string): Promise<ReviewCycleView> {
  return invoke<ReviewCycleView>('flow_cycle', { runId });
}

// Read the derived multi-audit projection for a run (protocol section 10).
// Before any attachment it reads as unattached; a run that is not multi/us
// reads supported:false. The projection is read only: the daemon posts no
// verdict and consolidates nothing itself.
export function flowAudits(runId: string): Promise<MultiAuditView> {
  return invoke<MultiAuditView>('flow_audits', { runId });
}

// Conclude a run against its authorized writeback target. The daemon never
// calls Outline: it verifies the harness's canonical writeback result and keeps
// a local trace. A refusal (unauthorized target, pending or failed writeback)
// surfaces as a typed command error.
export function concludeFlow(runId: string, target: string): Promise<ConcludeOutcome> {
  return invoke<ConcludeOutcome>('conclude_flow', { runId, target });
}

// Apply a lifecycle control command to a run as a durable, versioned intent.
// `expectedVersion` is the run's current cursor the UI last read; a stale value,
// a refused transition or a resume before reconciliation surfaces as a typed
// command error. The daemon records and publishes the intent; honoring it on an
// attached run's next unit is the coordinator's job.
export function flowLifecycle(
  sessionId: string,
  runId: string,
  command: ControlCommand,
  expectedVersion: number,
  reason?: string | null,
): Promise<LifecycleActionView> {
  return invoke<LifecycleActionView>('flow_lifecycle', {
    sessionId,
    runId,
    command,
    expectedVersion,
    reason: reason ?? null,
  });
}

// Read the control contract for a run: the applicable action a coordinator must
// honor, or no_applicable_action.
export function flowControl(runId: string): Promise<ControlView> {
  return invoke<ControlView>('flow_control', { runId });
}

// Read the recovery view for a run: restored state, current action, run-scoped
// sessions with inventory freshness and the settled verdict.
export function flowRecovery(runId: string): Promise<RecoveryView> {
  return invoke<RecoveryView>('flow_recovery', { runId });
}
