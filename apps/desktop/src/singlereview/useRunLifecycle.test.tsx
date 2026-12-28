import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { FlowState, RecoveryView, ReviewCycleView } from '../api/types';

const h = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));

import { SingleReviewScreen } from './SingleReviewScreen';
import { useSingleReview } from './useSingleReview';
import { useRunLifecycle } from './useRunLifecycle';
import { ThemeProvider } from '../theme';

const RUN = 'run-015';

function unattachedCycle(): ReviewCycleView {
  return {
    app_run_id: RUN,
    flow_id: RUN,
    attached: false,
    review_mode: 'single',
    decomposition: 'us',
    supported: true,
    concluded: false,
    conclusion_ready: false,
    writeback: { enabled: true, outcome: 'unknown' },
  };
}

function recovery(state: FlowState, cursor: number): RecoveryView {
  return {
    run_id: RUN,
    state,
    cursor,
    attached: true,
    canonical_run_id: 'canon-015',
    inventory: 'observed',
    sessions: [],
    result: 'complete',
  };
}

// Mirror App's wiring: both hooks are owned above the screen and passed in.
function Harness() {
  const review = useSingleReview(RUN);
  const lifecycle = useRunLifecycle(RUN);
  return <SingleReviewScreen runId={RUN} review={review} lifecycle={lifecycle} />;
}

function renderScreen() {
  return render(
    <ThemeProvider>
      <Harness />
    </ThemeProvider>,
  );
}

beforeEach(() => {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
  h.invoke.mockReset();
});

afterEach(() => {
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
});

it('pauses then resumes a run, driving the version the command carries', async () => {
  let state: FlowState = 'running';
  let cursor = 1;
  const seen: Array<{ command: string; expectedVersion: number }> = [];
  h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case 'flow_cycle':
        return Promise.resolve(unattachedCycle());
      case 'open_session':
        return Promise.resolve({ session_id: 's', protocol_version: 1, state, cursor });
      case 'flow_recovery':
        return Promise.resolve(recovery(state, cursor));
      case 'flow_control':
        return Promise.resolve({ run_id: RUN, no_applicable_action: true });
      case 'flow_lifecycle': {
        seen.push({
          command: args?.command as string,
          expectedVersion: args?.expectedVersion as number,
        });
        state = args?.command === 'pause' ? 'paused' : 'running';
        cursor += 1;
        return Promise.resolve({
          action_id: `a${cursor}`,
          status: 'accepted',
          applicable_at_cursor: cursor,
          state,
          cursor,
        });
      }
      default:
        return Promise.reject(new Error(`unexpected ${cmd}`));
    }
  });

  renderScreen();
  // The card loads and the run reads as running.
  expect(await screen.findByText('Lifecycle & recovery')).toBeInTheDocument();
  const pause = await screen.findByRole('button', { name: 'Pause' });
  await waitFor(() => expect(pause).toBeEnabled());

  await userEvent.click(pause);
  // After pausing, Resume becomes available and Pause is disabled.
  const resume = await screen.findByRole('button', { name: 'Resume' });
  await waitFor(() => expect(resume).toBeEnabled());
  expect(screen.getByRole('button', { name: 'Pause' })).toBeDisabled();

  await userEvent.click(resume);
  await waitFor(() => expect(screen.getByRole('button', { name: 'Pause' })).toBeEnabled());

  // Pause carried version 1, resume carried version 2: the command always
  // carries the version the recovery read last reported.
  expect(seen).toEqual([
    { command: 'pause', expectedVersion: 1 },
    { command: 'resume', expectedVersion: 2 },
  ]);
});

it('surfaces a typed refusal (stale version) as a described action error', async () => {
  h.invoke.mockImplementation((cmd: string) => {
    switch (cmd) {
      case 'flow_cycle':
        return Promise.resolve(unattachedCycle());
      case 'open_session':
        return Promise.resolve({ session_id: 's', protocol_version: 1, state: 'running', cursor: 1 });
      case 'flow_recovery':
        return Promise.resolve(recovery('running', 1));
      case 'flow_control':
        return Promise.resolve({ run_id: RUN, no_applicable_action: true });
      case 'flow_lifecycle':
        return Promise.reject({
          kind: 'api',
          code: 'stale',
          message: 'the run has advanced; its current version is 3',
        });
      default:
        return Promise.reject(new Error(`unexpected ${cmd}`));
    }
  });

  renderScreen();
  const pause = await screen.findByRole('button', { name: 'Pause' });
  await waitFor(() => expect(pause).toBeEnabled());
  await userEvent.click(pause);
  expect(await screen.findByText(/stale:/)).toBeInTheDocument();
});
