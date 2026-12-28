import { render, screen } from '@testing-library/react';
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
});
