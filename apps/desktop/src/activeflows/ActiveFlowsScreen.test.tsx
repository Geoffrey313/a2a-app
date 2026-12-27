import { render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const h = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));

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
});
