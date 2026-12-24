import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { EngineProfileDto, EngineType, RoleAssignments } from '../api/types';

const h = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));

import { AgentsScreen } from './AgentsScreen';
import { ThemeProvider } from '../theme';

const TYPES: EngineType[] = [
  { engine: 'claude', display_name: 'Claude', example_models: ['claude-opus-4-8'] },
  { engine: 'codex', display_name: 'Codex', example_models: ['gpt-6.2-sol'] },
  { engine: 'qwen', display_name: 'Qwen', example_models: ['qwen3.8-27b'] },
];

let profiles: EngineProfileDto[];
let roles: RoleAssignments;

beforeEach(() => {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
  profiles = [
    {
      id: 'c',
      name: 'Claude profile',
      engine: 'claude',
      model: 'claude-opus-4-8',
      secret_env: 'ANTHROPIC_API_KEY',
      secret_present: false,
    },
    { id: 'x', name: 'Codex profile', engine: 'codex', model: 'gpt-6.2-sol', secret_present: true },
  ];
  roles = {};
  h.invoke.mockReset();
  h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case 'list_engine_types':
        return Promise.resolve(TYPES);
      case 'list_engines':
        return Promise.resolve(profiles);
      case 'get_role_assignments':
        return Promise.resolve(roles);
      case 'create_engine': {
        const created = { id: 'new', secret_present: false, ...(args?.input as object) };
        profiles = [...profiles, created as EngineProfileDto];
        return Promise.resolve(created);
      }
      case 'test_engine': {
        const status =
          args?.id === 'c'
            ? 'unavailable'
            : args?.simulateLicenseInvalid
              ? 'license_error'
              : 'available';
        return Promise.resolve({ status, message: status });
      }
      case 'set_role_assignments':
        roles = args?.assignments as RoleAssignments;
        return Promise.resolve(roles);
      default:
        return Promise.reject(new Error(`unexpected command ${cmd}`));
    }
  });
});

afterEach(() => {
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
});

function renderScreen() {
  return render(
    <ThemeProvider defaultMode="light">
      <AgentsScreen />
    </ThemeProvider>,
  );
}

// The profiles table, found by its caption. Profile names also appear in the
// role-assignment options, so row lookups are scoped here to stay unambiguous.
function table() {
  return screen.getByRole('table', { name: 'Model profiles' });
}

function row(name: string) {
  return within(table()).getByText(name).closest('tr') as HTMLElement;
}

describe('AgentsScreen', () => {
  it('lists profiles and shows only the credential name and presence, never a value', async () => {
    renderScreen();
    await waitFor(() => expect(within(table()).getByText('Claude profile')).toBeInTheDocument());
    // The credential column names the variable and its presence, not a value.
    expect(screen.getByText('ANTHROPIC_API_KEY · not set')).toBeInTheDocument();
    // The engine catalog marks example models as such, one card per engine.
    expect(screen.getAllByText(/Example models/i)).toHaveLength(3);
  });

  it('reports unavailable distinctly from a license error', async () => {
    const user = userEvent.setup();
    renderScreen();
    await waitFor(() => expect(within(table()).getByText('Claude profile')).toBeInTheDocument());

    const claudeRow = row('Claude profile');
    await user.click(within(claudeRow).getByRole('button', { name: 'Test' }));
    await waitFor(() => expect(within(claudeRow).getByText('Unavailable')).toBeInTheDocument());

    // Turn on the simulated license failure, then test the available engine.
    await user.click(screen.getByLabelText(/Simulate license error/i));
    const codexRow = row('Codex profile');
    await user.click(within(codexRow).getByRole('button', { name: 'Test' }));
    await waitFor(() => expect(within(codexRow).getByText('License error')).toBeInTheDocument());

    // The two states are distinct, not conflated.
    expect(within(claudeRow).queryByText('License error')).not.toBeInTheDocument();
    expect(within(codexRow).queryByText('Unavailable')).not.toBeInTheDocument();
  });

  it('creates a profile without ever asking for a secret value', async () => {
    const user = userEvent.setup();
    renderScreen();
    await waitFor(() => expect(within(table()).getByText('Claude profile')).toBeInTheDocument());

    await user.click(screen.getByRole('button', { name: 'New profile' }));
    await user.type(screen.getByLabelText('Name'), 'New codex');
    await user.type(screen.getByLabelText('Model'), 'gpt-6.2-sol');
    await user.type(screen.getByLabelText(/Credential variable name/i), 'OPENAI_API_KEY');
    await user.click(screen.getByRole('button', { name: 'Save' }));

    await waitFor(() =>
      expect(h.invoke).toHaveBeenCalledWith('create_engine', {
        input: expect.objectContaining({ name: 'New codex', secret_env: 'OPENAI_API_KEY' }),
      }),
    );
    // The editor never exposes a field for a secret value.
    expect(screen.queryByLabelText(/secret value|api key value/i)).not.toBeInTheDocument();
  });

  it('assigns a profile to a role', async () => {
    const user = userEvent.setup();
    renderScreen();
    await waitFor(() => expect(within(table()).getByText('Codex profile')).toBeInTheDocument());

    await user.selectOptions(screen.getByLabelText('implementer'), 'x');
    await waitFor(() =>
      expect(h.invoke).toHaveBeenCalledWith('set_role_assignments', {
        assignments: { implementer: 'x' },
      }),
    );
  });
});
