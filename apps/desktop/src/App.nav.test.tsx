import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

const h = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: h.listen }));

import App from './App';

beforeEach(() => {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
  h.listen.mockReset();
  h.listen.mockResolvedValue(() => undefined);
  h.invoke.mockReset();
  h.invoke.mockImplementation((cmd: string) => {
    switch (cmd) {
      case 'open_session':
        return Promise.resolve({ session_id: 's1', protocol_version: 1, state: 'idle', cursor: 0 });
      case 'get_state':
        return Promise.resolve({ state: 'idle', cursor: 0 });
      case 'events_since':
        return Promise.resolve([]);
      case 'send_command':
        return Promise.resolve({ state: 'running', cursor: 1 });
      case 'list_engine_types':
        return Promise.resolve([]);
      case 'list_engines':
        return Promise.resolve([]);
      case 'get_role_assignments':
        return Promise.resolve({});
      case 'list_skills':
        return Promise.resolve([]);
      case 'list_hosts':
        return Promise.resolve([]);
      case 'host_sessions':
        return Promise.resolve([]);
      case 'list_projects':
        return Promise.resolve([]);
      case 'list_flows':
        return Promise.resolve([]);
      case 'overview':
        return Promise.resolve({
          flows: { total: 0, idle: 0, running: 0, paused: 0, stopped: 0 },
          action_required: [],
          in_progress: [],
          recent: [],
          hosts: { total: 0, connected: 0, unreachable: 0, stale: 0 },
          sessions_working: 0,
          edition: { name: 'Local', mode: 'local-first', integrated: true, note: 'Local.' },
        });
      default:
        return Promise.reject(new Error(`unexpected command ${cmd}`));
    }
  });
});

afterEach(() => {
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
});

it('shows Overview by default and switches to Flow and the Agents screen', async () => {
  const user = userEvent.setup();
  render(<App />);

  // Overview is the default view.
  await waitFor(() =>
    expect(screen.getByRole('heading', { name: 'Overview' })).toBeInTheDocument(),
  );
  expect(screen.queryByTestId('flow-state')).not.toBeInTheDocument();

  await user.click(screen.getByRole('button', { name: /Flow/ }));
  await waitFor(() => expect(screen.getByTestId('flow-state')).toHaveTextContent('idle'));

  await user.click(screen.getByRole('button', { name: /Agents/ }));
  await waitFor(() => expect(screen.getByText('Engine catalog')).toBeInTheDocument());
  expect(screen.queryByTestId('flow-state')).not.toBeInTheDocument();

  await user.click(screen.getByRole('button', { name: /Flow/ }));
  await waitFor(() => expect(screen.getByTestId('flow-state')).toBeInTheDocument());
});

it('switches to the Skills screen', async () => {
  const user = userEvent.setup();
  render(<App />);

  await waitFor(() =>
    expect(screen.getByRole('heading', { name: 'Overview' })).toBeInTheDocument(),
  );

  await user.click(screen.getByRole('button', { name: /Skills/ }));
  await waitFor(() =>
    expect(screen.getByRole('heading', { name: 'Skills' })).toBeInTheDocument(),
  );
  expect(screen.queryByTestId('flow-state')).not.toBeInTheDocument();
});

it('switches to the Execution screen', async () => {
  const user = userEvent.setup();
  render(<App />);

  await waitFor(() =>
    expect(screen.getByRole('heading', { name: 'Overview' })).toBeInTheDocument(),
  );

  await user.click(screen.getByRole('button', { name: /Execution/ }));
  await waitFor(() =>
    expect(screen.getByRole('heading', { name: 'Execution' })).toBeInTheDocument(),
  );
  expect(screen.queryByTestId('flow-state')).not.toBeInTheDocument();
});
