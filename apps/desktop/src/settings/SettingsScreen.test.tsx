import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { axe } from 'jest-axe';

const h = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));

import { ThemeProvider } from '../theme';
import { SettingsScreen } from './SettingsScreen';

const PREFS = {
  appearance: 'system',
  default_review_mode: 'single',
  default_decomposition: 'us',
  notifications: { stopped_flow: true, review_requested: true },
};

let prefs: typeof PREFS;
let diagnosticsReachable: boolean;

function diagnostics() {
  return {
    reachable: true,
    app: 'A2A Studio',
    daemon_version: '0.1.0',
    protocol_version: 1,
    flow_state: 'idle',
    cursor: 0,
    host_count: 1,
    hosts: [
      {
        id: 'host-abc',
        kind: 'local',
        executor: 'herdr',
        health: 'offline',
        concurrency_limit: 4,
        used_slots: 0,
        stale: true,
        health_checked_at_ms: null,
        observed_at_ms: null,
      },
    ],
    generated_at_ms: 0,
  };
}

beforeEach(() => {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
  h.invoke.mockReset();
  prefs = { ...PREFS, notifications: { ...PREFS.notifications } };
  diagnosticsReachable = true;
  document.documentElement.dataset.theme = '';
  h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case 'get_preferences':
        return Promise.resolve({ ...prefs });
      case 'open_session':
        return Promise.resolve({ session_id: 's1', protocol_version: 1, state: 'idle', cursor: 0 });
      case 'update_preferences': {
        const patch = (args?.patch ?? {}) as Partial<typeof PREFS>;
        prefs = { ...prefs, ...patch };
        return Promise.resolve({ ...prefs });
      }
      case 'list_flows':
        return Promise.resolve([]);
      case 'get_diagnostics':
        return diagnosticsReachable
          ? Promise.resolve(diagnostics())
          : Promise.reject(new Error('unreachable'));
      case 'get_storage_overview':
        return Promise.resolve({ active_bytes: 4096, reclaimable_bytes: 1024, reclaimable_count: 2 });
      case 'reclaim_storage':
        return Promise.resolve({ removed: 1, kept: 1, skipped: 0, freed_bytes: 512 });
      default:
        return Promise.reject(new Error(`no handler for ${cmd}`));
    }
  });
});

afterEach(() => {
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
});

function renderScreen(mode: 'light' | 'dark' | 'system' = 'light') {
  return render(
    <ThemeProvider defaultMode={mode}>
      <SettingsScreen />
    </ThemeProvider>,
  );
}

it('changing the appearance persists it under a session and applies it live', async () => {
  const user = userEvent.setup();
  renderScreen('light');

  const theme = await screen.findByLabelText('Theme');
  // The control is disabled until the preferences have loaded.
  await waitFor(() => expect(theme).toBeEnabled());
  await user.selectOptions(theme, 'dark');

  // The write opens a session and persists the patch; the live theme follows.
  await waitFor(() => {
    expect(h.invoke).toHaveBeenCalledWith(
      'update_preferences',
      expect.objectContaining({ sessionId: 's1', patch: { appearance: 'dark' } }),
    );
  });
  expect(h.invoke).toHaveBeenCalledWith('open_session');
  await waitFor(() => {
    expect(document.documentElement.dataset.theme).toBe('dark');
  });
});

it('shows the New Flow defaults and persists a change', async () => {
  const user = userEvent.setup();
  renderScreen();
  await user.click(screen.getByRole('button', { name: 'Defaults' }));

  const mode = await screen.findByLabelText('Review mode');
  await waitFor(() => expect(mode).toBeEnabled());
  expect((mode as HTMLSelectElement).value).toBe('single');
  await user.selectOptions(mode, 'multi');
  expect(h.invoke).toHaveBeenCalledWith(
    'update_preferences',
    expect.objectContaining({ patch: { default_review_mode: 'multi' } }),
  );
});

it('reports host health and staleness distinctly, and reclaims storage', async () => {
  const user = userEvent.setup();
  renderScreen();

  await user.click(screen.getByRole('button', { name: 'Privacy' }));
  expect(await screen.findByText('Daemon reachable')).toBeInTheDocument();
  // The host is offline and shown as last known (stale), two distinct facts.
  expect(await screen.findByText('host-abc')).toBeInTheDocument();
  expect(screen.getByText('last known')).toBeInTheDocument();

  await user.click(screen.getByRole('button', { name: 'Storage' }));
  const reclaim = await screen.findByRole('button', { name: 'Reclaim space' });
  await user.click(reclaim);
  expect(await screen.findByRole('status')).toHaveTextContent('Reclaimed');
});

it('reports the daemon as unreachable when diagnostics fail', async () => {
  diagnosticsReachable = false;
  const user = userEvent.setup();
  renderScreen();
  await user.click(screen.getByRole('button', { name: 'Privacy' }));
  expect(await screen.findByText('Daemon unreachable')).toBeInTheDocument();
});

it('has no accessibility violations on the General tab', async () => {
  const { container } = renderScreen();
  await screen.findByLabelText('Theme');
  expect(await axe(container)).toHaveNoViolations();
});
