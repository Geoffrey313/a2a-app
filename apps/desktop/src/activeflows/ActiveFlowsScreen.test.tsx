import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const h = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: h.listen }));

import { ActiveFlowsScreen } from './ActiveFlowsScreen';
import { ThemeProvider } from '../theme';

const run = {
  run_id: 'run-1',
  flow_id: 'local',
  state: 'running',
  project_id: 'p1',
  review_mode: 'single',
  decomposition: 'us',
  host_id: 'h1',
  template_id: 'wf1',
  template_revision: 2,
  launched_at_ms: 0,
};

const other = {
  run_id: 'run-2',
  flow_id: 'local',
  state: 'paused',
  project_id: 'p2',
  review_mode: 'single',
  decomposition: 'us',
  host_id: 'h2',
  template_id: 'wf2',
  template_revision: 1,
  launched_at_ms: 1,
};

function renderScreen() {
  return render(
    <ThemeProvider defaultMode="light">
      <ActiveFlowsScreen />
    </ThemeProvider>,
  );
}

beforeEach(() => {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
  h.invoke.mockReset();
  h.listen.mockReset();
  h.listen.mockResolvedValue(() => undefined);
});

describe('ActiveFlowsScreen', () => {
  it('lists launched flows', async () => {
    h.invoke.mockResolvedValue([run]);
    renderScreen();
    expect(await screen.findByText('run-1')).toBeInTheDocument();
    expect(screen.getByText('wf1 v2')).toBeInTheDocument();
    // A launched run shows as pending its plan, not as agent activity.
    expect(screen.getByText('launched · plan pending')).toBeInTheDocument();
  });

  it('shows an empty state when no flow is active', async () => {
    h.invoke.mockResolvedValue([]);
    renderScreen();
    expect(
      await screen.findByText('No active flows yet. Launch one from New flow.'),
    ).toBeInTheDocument();
  });

  it('filters by state and by search, keeping the no-match message distinct', async () => {
    h.invoke.mockResolvedValue([run, other]);
    renderScreen();
    expect(await screen.findByText('run-1')).toBeInTheDocument();
    expect(screen.getByText('run-2')).toBeInTheDocument();

    // Filtering to Paused keeps only the paused flow.
    await userEvent.selectOptions(screen.getByLabelText('State'), 'paused');
    expect(screen.queryByText('run-1')).toBeNull();
    expect(screen.getByText('run-2')).toBeInTheDocument();

    // A search that matches nothing shows the filter-specific empty message, not
    // the never-launched one.
    await userEvent.selectOptions(screen.getByLabelText('State'), 'all');
    await userEvent.type(screen.getByLabelText('Search flows'), 'zzz-no-match');
    expect(await screen.findByText('No flow matches the filters.')).toBeInTheDocument();
  });

  it('selects a flow to inspect its tickets, then opens the run on a separate action', async () => {
    const onOpenRun = vi.fn();
    h.invoke.mockImplementation((cmd: string, args?: { runId?: string }) => {
      switch (cmd) {
        case 'list_flows':
          return Promise.resolve([run]);
        case 'flow_cycle':
          return Promise.resolve({
            app_run_id: args?.runId,
            flow_id: args?.runId,
            attached: true,
            review_mode: 'single',
            decomposition: 'us',
            supported: true,
            concluded: false,
            conclusion_ready: false,
            phases: [{ phase: 'plan', status: 'done' }],
            writeback: { enabled: true, outcome: 'pending' },
          });
        case 'flow_events':
          return Promise.resolve({ app_run_id: args?.runId, attached: true, events: [], truncated: false });
        case 'flow_artifacts':
          return Promise.resolve({ app_run_id: args?.runId, attached: true, items: [] });
        case 'list_tickets':
          return Promise.resolve([
            { id: 't1', title: 'Wire the inspector', state: 'in_progress', deps: [], run_id: 'run-1', acceptance: '', created_at_ms: 0, updated_at_ms: 0 },
          ]);
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });
    render(
      <ThemeProvider defaultMode="light">
        <ActiveFlowsScreen onOpenRun={onOpenRun} />
      </ThemeProvider>,
    );

    // Activating a row selects it and opens the inspector, without navigating.
    await userEvent.click(await screen.findByText('run-1'));
    const inspector = await screen.findByRole('complementary', { name: 'Flow inspector' });
    expect(onOpenRun).not.toHaveBeenCalled();

    // The Tickets tab reads at least one ticket of the selected flow.
    await userEvent.click(within(inspector).getByRole('tab', { name: 'Tickets' }));
    expect(await within(inspector).findByText('Wire the inspector')).toBeInTheDocument();

    // Opening the run is a separate, explicit action.
    await userEvent.click(within(inspector).getByRole('button', { name: 'Open run' }));
    expect(onOpenRun).toHaveBeenCalledWith('run-1');
  });

  const attachedCycle = (runId?: string) => ({
    app_run_id: runId,
    flow_id: runId,
    attached: true,
    review_mode: 'single',
    decomposition: 'us',
    supported: true,
    concluded: false,
    conclusion_ready: false,
    phases: [{ phase: 'plan', status: 'done' }],
    writeback: { enabled: true, outcome: 'pending' },
  });

  it('surfaces a failed cycle read in the inspector, then recovers (C014-03)', async () => {
    let cycleCalls = 0;
    h.invoke.mockImplementation((cmd: string, args?: { runId?: string }) => {
      switch (cmd) {
        case 'list_flows':
          return Promise.resolve([run]);
        case 'flow_cycle':
          cycleCalls += 1;
          return cycleCalls === 1
            ? Promise.reject(new Error('cycle unavailable'))
            : Promise.resolve(attachedCycle(args?.runId));
        case 'flow_events':
          return Promise.resolve({ app_run_id: args?.runId, attached: true, events: [], truncated: false });
        case 'flow_artifacts':
          return Promise.resolve({ app_run_id: args?.runId, attached: true, items: [] });
        case 'list_tickets':
          return Promise.resolve([]);
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });
    render(
      <ThemeProvider defaultMode="light">
        <ActiveFlowsScreen />
      </ThemeProvider>,
    );

    await userEvent.click(await screen.findByText('run-1'));
    const inspector = await screen.findByRole('complementary', { name: 'Flow inspector' });
    // The failed first cycle read shows as an error, not a perpetual "Loading…".
    expect(await within(inspector).findByRole('alert')).toBeInTheDocument();
    expect(within(inspector).queryByText('Loading the cycle…')).toBeNull();
    // A later poll recovers the cycle and renders its phases.
    expect(await within(inspector).findByText('plan', {}, { timeout: 4000 })).toBeInTheDocument();
  });

  it('keeps the last-known events and marks them stale on a later failure (C014-03)', async () => {
    let eventCalls = 0;
    h.invoke.mockImplementation((cmd: string, args?: { runId?: string }) => {
      switch (cmd) {
        case 'list_flows':
          return Promise.resolve([run]);
        case 'flow_cycle':
          return Promise.resolve(attachedCycle(args?.runId));
        case 'flow_events':
          eventCalls += 1;
          return eventCalls === 1
            ? Promise.resolve({
                app_run_id: args?.runId,
                attached: true,
                events: [{ event_type: 'PLAN_APPROVED', event_id: 'evt-x', timestamp: '2026-12-28T00:00:00Z' }],
                truncated: false,
              })
            : Promise.reject(new Error('events gone'));
        case 'flow_artifacts':
          return Promise.resolve({ app_run_id: args?.runId, attached: true, items: [] });
        case 'list_tickets':
          return Promise.resolve([]);
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });
    render(
      <ThemeProvider defaultMode="light">
        <ActiveFlowsScreen />
      </ThemeProvider>,
    );

    await userEvent.click(await screen.findByText('run-1'));
    const inspector = await screen.findByRole('complementary', { name: 'Flow inspector' });
    await userEvent.click(within(inspector).getByRole('tab', { name: 'Events' }));
    expect(await within(inspector).findByText('PLAN_APPROVED')).toBeInTheDocument();
    // A later failed poll keeps the event on screen and adds a stale note.
    expect(
      await within(inspector).findByText(/last-known events/, {}, { timeout: 4000 }),
    ).toBeInTheDocument();
    expect(within(inspector).getByText('PLAN_APPROVED')).toBeInTheDocument();
  });
});
