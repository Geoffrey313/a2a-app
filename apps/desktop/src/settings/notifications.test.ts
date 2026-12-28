import { expect, it } from 'vitest';
import type { FlowRunView, NotificationPreferences, ReviewCycleView } from '../api/types';
import { attentionItems, isReviewRequested } from './notifications';

const ALL_ON: NotificationPreferences = { stopped_flow: true, review_requested: true };

function flow(over: Partial<FlowRunView>): FlowRunView {
  return {
    run_id: 'run-1',
    flow_id: 'flow-1',
    state: 'running',
    project_id: 'p1',
    review_mode: 'single',
    decomposition: 'us',
    host_id: 'h1',
    template_id: 't1',
    template_revision: 1,
    launched_at_ms: 0,
    ...over,
  };
}

function cycle(over: Partial<ReviewCycleView>): ReviewCycleView {
  return {
    app_run_id: 'run-1',
    flow_id: 'flow-1',
    attached: true,
    review_mode: 'single',
    decomposition: 'us',
    supported: true,
    concluded: false,
    conclusion_ready: false,
    writeback: { enabled: true, outcome: 'pending' },
    ...over,
  };
}

it('a pending cycle with only conclusion blocks is not a review notification', () => {
  // Attached and supported, but no phase is requesting changes: a non-empty
  // blocks list is a normal pending cycle, not a notification.
  const pending = cycle({
    blocks: ['implementation in progress'],
    phases: [{ phase: 'plan', status: 'done' }],
  });
  expect(isReviewRequested(pending)).toBe(false);
});

it('a changes_requested phase is a review notification', () => {
  const requested = cycle({
    phases: [{ phase: 'review', status: 'changes_requested' }],
  });
  expect(isReviewRequested(requested)).toBe(true);
});

it('an unattached or unsupported cycle is never a review notification', () => {
  expect(
    isReviewRequested(cycle({ attached: false, phases: [{ phase: 'review', status: 'changes_requested' }] })),
  ).toBe(false);
  expect(
    isReviewRequested(cycle({ supported: false, phases: [{ phase: 'review', status: 'changes_requested' }] })),
  ).toBe(false);
});

it('surfaces stopped flows and change requests, keyed by run', () => {
  const flows = [
    flow({ run_id: 'stopped', state: 'stopped' }),
    flow({ run_id: 'review', state: 'running' }),
    flow({ run_id: 'quiet', state: 'running' }),
  ];
  const cycles = {
    review: cycle({ app_run_id: 'review', phases: [{ phase: 'audit', status: 'changes_requested' }] }),
    quiet: cycle({ app_run_id: 'quiet', phases: [{ phase: 'plan', status: 'in_progress' }] }),
  };
  const items = attentionItems(flows, cycles, ALL_ON);
  expect(items).toEqual([
    { runId: 'stopped', flowId: 'flow-1', category: 'stopped_flow' },
    { runId: 'review', flowId: 'flow-1', category: 'review_requested' },
  ]);
});

it('a disabled category hides its items', () => {
  const flows = [
    flow({ run_id: 'stopped', state: 'stopped' }),
    flow({ run_id: 'review', state: 'running' }),
  ];
  const cycles = {
    review: cycle({ app_run_id: 'review', phases: [{ phase: 'audit', status: 'changes_requested' }] }),
  };
  const items = attentionItems(flows, cycles, { stopped_flow: false, review_requested: true });
  expect(items).toEqual([{ runId: 'review', flowId: 'flow-1', category: 'review_requested' }]);
});
