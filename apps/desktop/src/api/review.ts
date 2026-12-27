// Single-review data layer: attach a flow to a canonical harness run, read its
// derived cycle, and conclude it. Every call goes over the shared invoke bridge
// so the browser preview and tests work without a daemon. The cycle is read
// only: no endpoint accepts a verdict, so the UI cannot approve its own run.
import { invoke } from './bridge';
import type { ConcludeOutcome, ReviewCycleView } from './types';

// Bind a launched flow to the canonical run directory that carries its review
// evidence. The binding is verified by the daemon (content, repository, base,
// topology, confinement); a mismatch is refused.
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

// Conclude a run against its authorized writeback target. The daemon never
// calls Outline: it verifies the harness's canonical writeback result and keeps
// a local trace. A refusal (unauthorized target, pending or failed writeback)
// surfaces as a typed command error.
export function concludeFlow(runId: string, target: string): Promise<ConcludeOutcome> {
  return invoke<ConcludeOutcome>('conclude_flow', { runId, target });
}
