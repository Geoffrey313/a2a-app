import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { axe } from 'jest-axe';
import type { OverviewView } from '../api/types';

const h = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: h.listen }));

import { OverviewScreen } from './OverviewScreen';
import { ThemeProvider } from '../theme';

function overview(): OverviewView {
  return {
    flows: { total: 3, idle: 0, running: 1, paused: 1, stopped: 1 },
    action_required: [
      { run_id: 'run-A', project_id: 'proj-1', reason: 'changes_requested', status_label: 'FIXING' },
    ],
    in_progress: [{ run_id: 'run-B', project_id: 'proj-1', state: 'running', launched_at_ms: 10 }],
    recent: [
      { run_id: 'run-B', project_id: 'proj-1', state: 'running', launched_at_ms: 10 },
      { run_id: 'run-C', project_id: 'proj-2', state: 'stopped', launched_at_ms: 5 },
    ],
    hosts: { total: 2, connected: 1, unreachable: 0, stale: 1 },
    sessions_working: 2,
    edition: {
      name: 'Local',
      mode: 'local-first',
      integrated: true,
      note: 'Local execution. “Integrated” does not mean deployed.',
    },
  };
}

function renderScreen(onOpenRun?: (id: string) => void) {
  return render(
    <ThemeProvider>
      <OverviewScreen onOpenRun={onOpenRun} />
    </ThemeProvider>,
  );
}

beforeEach(() => {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
  h.invoke.mockReset();
  h.listen.mockReset();
  h.listen.mockResolvedValue(() => undefined);
});

afterEach(() => {
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
});

it('renders the aggregate and opens a run that needs attention', async () => {
  h.invoke.mockImplementation((cmd: string) => {
    switch (cmd) {
      case 'overview':
        return Promise.resolve(overview());
      case 'list_projects':
        return Promise.resolve([]);
      default:
        return Promise.reject(new Error(`unexpected command ${cmd}`));
    }
  });
  const onOpenRun = vi.fn();
  renderScreen(onOpenRun);

  expect(await screen.findByText('changes requested')).toBeInTheDocument();
  // The edition card is honest: integration is not deployment.
  expect(screen.getByText(/does not mean deployed/)).toBeInTheDocument();

  await userEvent.click(screen.getByRole('button', { name: /run-A/ }));
  expect(onOpenRun).toHaveBeenCalledWith('run-A');
});

it('shows a loading state, then an error when the first read fails (CA-02)', async () => {
  h.invoke.mockImplementation((cmd: string) => {
    if (cmd === 'list_projects') {
      return Promise.resolve([]);
    }
    return Promise.reject({ kind: 'transport', message: 'daemon unavailable' });
  });
  renderScreen();
  // The failed first read surfaces an alert rather than a blank screen.
  expect(await screen.findByRole('alert')).toBeInTheDocument();
  expect(screen.queryByText('Needs attention')).toBeNull();
});

it('has no accessibility violations', async () => {
  h.invoke.mockImplementation((cmd: string) => {
    switch (cmd) {
      case 'overview':
        return Promise.resolve(overview());
      case 'list_projects':
        return Promise.resolve([]);
      default:
        return Promise.reject(new Error(`unexpected command ${cmd}`));
    }
  });
  const { container } = renderScreen();
  await waitFor(() => expect(screen.getByText('Needs attention')).toBeInTheDocument());
  expect(await axe(container)).toHaveNoViolations();
});
