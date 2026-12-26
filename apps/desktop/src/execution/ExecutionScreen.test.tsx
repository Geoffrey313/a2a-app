import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { axe } from 'jest-axe';
import type { ExecSession, HostView } from '../api/types';

const h = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));

import { ExecutionScreen } from './ExecutionScreen';
import { ThemeProvider } from '../theme';

let hosts: HostView[];
const sessions: Record<string, ExecSession[]> = {};

function renderScreen() {
  return render(
    <ThemeProvider>
      <ExecutionScreen />
    </ThemeProvider>,
  );
}

beforeEach(() => {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
  hosts = [
    {
      id: 'local',
      name: 'This device',
      kind: 'local',
      executor: 'herdr',
      address: 'This device',
      os: 'Linux',
      worktrees_root: '/ws/wt',
      concurrency_limit: 4,
      a2a_scope: 'A2A-US-011',
      executor_version: '0.1.23',
      health: 'connected',
      observed_at_ms: 1,
      used_slots: 1,
      stale: false,
    },
    {
      id: 'remote',
      name: 'studio-linux',
      kind: 'remote',
      executor: 'remote_daemon',
      address: 'studio-linux:8787',
      os: 'Linux',
      worktrees_root: '/srv/wt',
      concurrency_limit: 8,
      a2a_scope: null,
      executor_version: null,
      health: 'offline',
      observed_at_ms: null,
      used_slots: 0,
      stale: true,
    },
  ];
  const session = (over: Partial<ExecSession>): ExecSession => ({
    id: 'local:t1',
    host_id: 'local',
    terminal_address: 't1',
    run_id: 'a2a-us-011-6071bcb1bd48',
    us: 'A2A-US-011',
    role: 'implementer',
    engine: 'claude',
    model: 'claude-opus-4-8',
    state: 'working',
    last_seen_at_ms: 1,
    exit_reason: null,
    generation: 1,
    worktree: '/ws/wt/a2a-us-011',
    synthetic_command: 'claude · implementer · A2A-US-011',
    ...over,
  });
  sessions.local = [
    session({}),
    session({ id: 'local:t3', terminal_address: 't3', state: 'exited', exit_reason: 'exited 0' }),
  ];
  sessions.remote = [];

  h.invoke.mockReset();
  h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case 'list_hosts':
        return Promise.resolve(hosts);
      case 'get_host':
        return Promise.resolve(hosts.find((x) => x.id === args?.id));
      case 'host_sessions':
        return Promise.resolve(sessions[args?.id as string] ?? []);
      case 'session_logs':
        if (args?.id === 'local:t1') {
          return Promise.resolve({
            text: 'TOKEN=«redacted»\ncargo test running\n',
            truncated: false,
          });
        }
        return Promise.reject(new Error('unknown_session'));
      case 'test_host': {
        const i = hosts.findIndex((x) => x.id === args?.id);
        hosts[i] = { ...hosts[i], health: 'connected', executor_version: '0.1.23', stale: false };
        return Promise.resolve(hosts[i]);
      }
      default:
        return Promise.reject(new Error(`unexpected command ${cmd}`));
    }
  });
});

afterEach(() => {
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
});

it('lists hosts with capacity and a connected status, with no accessibility violations', async () => {
  const { container } = renderScreen();
  await waitFor(() => expect(screen.getAllByText('This device').length).toBeGreaterThan(0));

  // Both hosts appear with their capacity.
  expect(screen.getAllByText('1 / 4 slots').length).toBeGreaterThan(0);
  // The connected host shows a Connected status; no state is a license verdict.
  expect(screen.getAllByText('Connected').length).toBeGreaterThan(0);

  expect(await axe(container)).toHaveNoViolations();
});

it('lists the sessions of the selected host and reads a redacted log', async () => {
  const user = userEvent.setup();
  renderScreen();
  await waitFor(() => expect(screen.getAllByText('This device').length).toBeGreaterThan(0));

  // The local host is selected first; its sessions are listed.
  await waitFor(() =>
    expect(screen.getAllByText('claude · implementer · A2A-US-011').length).toBeGreaterThan(0),
  );
  expect(screen.getByText('Working')).toBeInTheDocument();
  expect(screen.getByText('Exited')).toBeInTheDocument();

  // Activating a session reads its log, already redacted by the daemon.
  await user.click(screen.getAllByText('claude · implementer · A2A-US-011')[0]);
  await waitFor(() => expect(screen.getByText(/cargo test running/)).toBeInTheDocument());
  expect(screen.getByText(/«redacted»/)).toBeInTheDocument();

  // The inspector renders the session detail, including model and worktree.
  const inspector = screen.getByRole('complementary');
  expect(within(inspector).getByText('claude-opus-4-8')).toBeInTheDocument();
  expect(within(inspector).getByText('/ws/wt/a2a-us-011')).toBeInTheDocument();
});

it('shows the last known inventory freshness distinctly from the health-check time', async () => {
  // A host with a stale, retained capacity: inventoried earlier, health probed
  // later. The inspector must show the inventory time as last known, not hide it
  // behind the health-check time.
  const inventoried = new Date('2026-12-26T10:00:00').getTime();
  const probed = new Date('2026-12-26T16:00:00').getTime();
  hosts[0] = {
    ...hosts[0],
    stale: true,
    observed_at_ms: inventoried,
    health_checked_at_ms: probed,
  };
  renderScreen();
  await waitFor(() => expect(screen.getAllByText('This device').length).toBeGreaterThan(0));

  const inspector = screen.getByRole('complementary');
  const inventory = within(inspector).getByTestId('host-inventory');
  const checked = within(inspector).getByTestId('host-health-checked');
  // The inventory line marks the retained capacity as last known.
  expect(inventory.textContent).toMatch(/Last known/);
  expect(inventory.textContent).toContain(new Date(inventoried).toLocaleTimeString());
  // The health-check line shows the later probe time, a distinct value.
  expect(checked.textContent).toContain(new Date(probed).toLocaleTimeString());
  expect(checked.textContent).not.toMatch(/Last known/);
});

it('discards a late session response for a host that is no longer selected', async () => {
  const user = userEvent.setup();
  let resolveLocal: (v: ExecSession[]) => void = () => {};
  const localPending = new Promise<ExecSession[]>((resolve) => {
    resolveLocal = resolve;
  });
  h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case 'list_hosts':
        return Promise.resolve(hosts);
      case 'get_host':
        return Promise.resolve(hosts.find((x) => x.id === args?.id));
      case 'host_sessions':
        return args?.id === 'local' ? localPending : Promise.resolve([]);
      default:
        return Promise.reject(new Error(`unexpected command ${cmd}`));
    }
  });
  renderScreen();
  await waitFor(() => expect(screen.getByText('studio-linux')).toBeInTheDocument());

  // Switch to the remote host while the local inventory is still in flight.
  await user.click(screen.getByRole('button', { name: /studio-linux/ }));
  await waitFor(() =>
    expect(
      screen.getByText('No sessions are currently registered on this host.'),
    ).toBeInTheDocument(),
  );

  // The late local response arrives but must not overwrite the remote view.
  resolveLocal(sessions.local);
  await Promise.resolve();
  expect(
    screen.queryByText('claude · implementer · A2A-US-011'),
  ).not.toBeInTheDocument();
});

it('shows the retained-state and scope-absent notices for a disconnected host', async () => {
  const user = userEvent.setup();
  renderScreen();
  await waitFor(() => expect(screen.getByText('studio-linux')).toBeInTheDocument());

  await user.click(screen.getByRole('button', { name: /studio-linux/ }));
  await waitFor(() =>
    expect(
      screen.getByText('Host disconnected. Existing workflow state is retained.'),
    ).toBeInTheDocument(),
  );
  expect(
    screen.getByText('No A2A scope configured. No session is authorized on this host.'),
  ).toBeInTheDocument();
});

it('tests a host connection and updates its status', async () => {
  const user = userEvent.setup();
  hosts[0] = { ...hosts[0], health: 'unknown', executor_version: null };
  renderScreen();
  await waitFor(() => expect(screen.getAllByText('This device').length).toBeGreaterThan(0));

  const inspector = screen.getByRole('complementary');
  await user.click(within(inspector).getByRole('button', { name: 'Test connection' }));
  await waitFor(() => expect(screen.getAllByText('Connected').length).toBeGreaterThan(0));
});
