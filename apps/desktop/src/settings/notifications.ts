// Attention surface: which flows deserve the operator's attention, filtered by
// the notification preferences. This is pure derivation over data already served
// by the daemon (the flow list and each flow's review cycle), so it is
// independent of the Overview and testable without rendering.
import type {
  FlowRunView,
  NotificationPreferences,
  ReviewCycleView,
} from '../api/types';

export type AttentionCategory = 'stopped_flow' | 'review_requested';

export interface AttentionItem {
  runId: string;
  flowId: string;
  category: AttentionCategory;
}

// Whether a review cycle is actionably requesting changes: it is attached and
// supported and at least one phase reports changes_requested. A non-empty
// `blocks` alone is a normal pending cycle (conclusion not yet pronounceable),
// not a notification.
export function isReviewRequested(cycle: ReviewCycleView | undefined): boolean {
  if (!cycle || !cycle.attached || !cycle.supported) {
    return false;
  }
  return (cycle.phases ?? []).some((phase) => phase.status === 'changes_requested');
}

// The attention items for the given flows, their cycles (keyed by run id) and
// the notification preferences. A category turned off contributes nothing.
export function attentionItems(
  flows: FlowRunView[],
  cycles: Record<string, ReviewCycleView | undefined>,
  prefs: NotificationPreferences,
): AttentionItem[] {
  const items: AttentionItem[] = [];
  for (const flow of flows) {
    if (prefs.stopped_flow && flow.state === 'stopped') {
      items.push({ runId: flow.run_id, flowId: flow.flow_id, category: 'stopped_flow' });
    }
    if (prefs.review_requested && isReviewRequested(cycles[flow.run_id])) {
      items.push({ runId: flow.run_id, flowId: flow.flow_id, category: 'review_requested' });
    }
  }
  return items;
}
