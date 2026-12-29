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
    pending_demand: 'none',
    inventory: 'observed',
    sessions: [],
    journal_repaired_bytes: 0,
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

it('disables Resume while the recovery is not complete', async () => {
  // A paused run whose recovery is Unverifiable (for instance unattached after a
  // restart): the run-scoped Resume route would refuse it, so the card must not
  // offer Resume. This keeps the UI aligned with the daemon guard (C015-05).
  h.invoke.mockImplementation((cmd: string) => {
    switch (cmd) {
      case 'flow_cycle':
        return Promise.resolve(unattachedCycle());
      case 'open_session':
        return Promise.resolve({ session_id: 's', protocol_version: 1, state: 'paused', cursor: 2 });
      case 'flow_recovery':
        return Promise.resolve({
          ...recovery('paused', 2),
          attached: false,
          canonical_run_id: undefined,
          result: 'unverifiable',
          resume_condition: 'the run is not attached to a coordinator; attach it before resuming',
        });
      case 'flow_control':
        return Promise.resolve({ run_id: RUN, no_applicable_action: true });
      default:
        return Promise.reject(new Error(`unexpected ${cmd}`));
    }
  });

  renderScreen();
  const resume = await screen.findByRole('button', { name: 'Resume' });
  await waitFor(() => expect(resume).toBeDisabled());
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

it('invalidates the stale context on a failed refresh, and a visible reload restores it', async () => {
  let recoveryCalls = 0;
  h.invoke.mockImplementation((cmd: string) => {
    switch (cmd) {
      case 'flow_cycle':
        return Promise.resolve(unattachedCycle());
      case 'open_session':
        return Promise.resolve({ session_id: 's', protocol_version: 1, state: 'running', cursor: 1 });
      case 'flow_recovery':
        recoveryCalls += 1;
        // 1: initial load ok. 2: the refresh the refusal triggers fails (daemon
        // still unreachable). 3: the operator's own reload succeeds.
        return recoveryCalls === 2
          ? Promise.reject(new Error('daemon unreachable'))
          : Promise.resolve(recovery('running', 1));
      case 'flow_control':
        return Promise.resolve({ run_id: RUN, no_applicable_action: true });
      case 'flow_lifecycle':
        return Promise.reject({
          kind: 'api',
          code: 'unknown_session',
          message: 'the session is not open',
        });
      default:
        return Promise.reject(new Error(`unexpected ${cmd}`));
    }
  });

  renderScreen();
  const pause = await screen.findByRole('button', { name: 'Pause' });
  await waitFor(() => expect(pause).toBeEnabled());

  await userEvent.click(pause);
  // The refusal surfaces, and because the refresh failed the stale context is
  // dropped: the card shows the reload prompt and the controls are gone, so no
  // stale cursor remains for a next command to submit at.
  expect(await screen.findByText(/could not be refreshed/)).toBeInTheDocument();
  await waitFor(() =>
    expect(screen.queryByRole('button', { name: 'Pause' })).not.toBeInTheDocument(),
  );
  expect(recoveryCalls).toBe(2);

  // The visible reload in the error state restores an operable card: it issues a
  // third recovery read (the one that now succeeds), without replaying the
  // refused command.
  await userEvent.click(screen.getByRole('button', { name: 'Reload lifecycle' }));
  await waitFor(() => expect(screen.getByRole('button', { name: 'Pause' })).toBeEnabled());
  expect(recoveryCalls).toBe(3);
});

it('shows a cached session as unverifiable, not kept', async () => {
  const cachedWorking = recovery('running', 1);
  cachedWorking.inventory = 'served_from_cache';
  cachedWorking.sessions = [
    {
      id: 'h1:t1',
      host_id: 'h1',
      terminal_address: 't1',
      run_id: 'canon-015',
      state: 'working',
      last_seen_at_ms: 1,
      generation: 1,
    },
  ];
  h.invoke.mockImplementation((cmd: string) => {
    switch (cmd) {
      case 'flow_cycle':
        return Promise.resolve(unattachedCycle());
      case 'open_session':
        return Promise.resolve({ session_id: 's', protocol_version: 1, state: 'running', cursor: 1 });
      case 'flow_recovery':
        return Promise.resolve(cachedWorking);
      case 'flow_control':
        return Promise.resolve({ run_id: RUN, no_applicable_action: true });
      default:
        return Promise.reject(new Error(`unexpected ${cmd}`));
    }
  });

  renderScreen();
  // The working session is known only from cache, so it cannot be verified now:
  // it counts as unverifiable, never kept.
  expect(await screen.findByText(/0 kept, 0 absent, 1 unverifiable/)).toBeInTheDocument();
});

it('renews the daemon session after a restart before the next action, without replaying', async () => {
  let opened = 0;
  const sessionsUsed: string[] = [];
  const lifecycleCalls: string[] = [];
  h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case 'flow_cycle':
        return Promise.resolve(unattachedCycle());
      case 'open_session': {
        opened += 1;
        const id = opened === 1 ? 'before-restart' : 'after-restart';
        return Promise.resolve({ session_id: id, protocol_version: 1, state: 'running', cursor: 1 });
      }
      case 'flow_recovery':
        return Promise.resolve(recovery('running', 1));
      case 'flow_control':
        return Promise.resolve({ run_id: RUN, no_applicable_action: true });
      case 'flow_lifecycle': {
        const sessionId = args?.sessionId as string;
        sessionsUsed.push(sessionId);
        lifecycleCalls.push(args?.command as string);
        // A restart invalidated the first session: the daemon rejects it. The
        // hook must open a fresh one for the next operator action.
        if (sessionId === 'before-restart') {
          return Promise.reject({
            kind: 'api',
            code: 'unknown_session',
            message: 'the session is not open',
          });
        }
        return Promise.resolve({
          action_id: 'a2',
          status: 'accepted',
          applicable_at_cursor: 2,
          state: 'paused',
          cursor: 2,
        });
      }
      default:
        return Promise.reject(new Error(`unexpected ${cmd}`));
    }
  });

  renderScreen();
  const pause = await screen.findByRole('button', { name: 'Pause' });
  await waitFor(() => expect(pause).toBeEnabled());

  // First command fails on the stale session; it is not auto-replayed.
  await userEvent.click(pause);
  expect(await screen.findByText(/unknown_session/)).toBeInTheDocument();
  expect(lifecycleCalls).toEqual(['pause']);

  // The operator triggers the command again: it now uses a freshly opened
  // session, not the rejected one.
  await userEvent.click(await screen.findByRole('button', { name: 'Pause' }));
  await waitFor(() => expect(sessionsUsed).toEqual(['before-restart', 'after-restart']));
});
