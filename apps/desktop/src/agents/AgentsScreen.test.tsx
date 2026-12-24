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
      case 'update_engine': {
        const id = args?.id as string;
        profiles = profiles.map((p) =>
          p.id === id ? ({ ...p, ...(args?.input as object) } as EngineProfileDto) : p,
        );
        return Promise.resolve(profiles.find((p) => p.id === id));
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

  it('keeps an earlier assignment when a second is made before the first resolves', async () => {
    const user = userEvent.setup();
    const roleCalls: Array<Record<string, string>> = [];
    const resolvers: Array<() => void> = [];
    h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case 'list_engine_types':
          return Promise.resolve(TYPES);
        case 'list_engines':
          return Promise.resolve(profiles);
        case 'get_role_assignments':
          return Promise.resolve(roles);
        case 'set_role_assignments': {
          const a = args?.assignments as Record<string, string>;
          roleCalls.push(a);
          return new Promise((res) => resolvers.push(() => res(a)));
        }
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });
    renderScreen();
    await waitFor(() => expect(within(table()).getByText('Codex profile')).toBeInTheDocument());

    await user.selectOptions(screen.getByLabelText('implementer'), 'x');
    await user.selectOptions(screen.getByLabelText('auditor'), 'x');

    // The first write is in flight and the second is queued behind it.
    await waitFor(() => expect(roleCalls).toHaveLength(1));
    expect(roleCalls[0]).toEqual({ implementer: 'x' });

    // Releasing the first lets the queued write go, and it must still carry
    // the earlier assignment rather than overwrite it.
    resolvers[0]();
    await waitFor(() => expect(roleCalls).toHaveLength(2));
    expect(roleCalls[1]).toEqual({ implementer: 'x', auditor: 'x' });
    resolvers[1]();
  });

  it('keeps the dialog, its fields and the screen when saving is rejected', async () => {
    const user = userEvent.setup();
    h.invoke.mockImplementation((cmd: string) => {
      switch (cmd) {
        case 'list_engine_types':
          return Promise.resolve(TYPES);
        case 'list_engines':
          return Promise.resolve(profiles);
        case 'get_role_assignments':
          return Promise.resolve(roles);
        case 'create_engine':
          return Promise.reject(new Error('invalid_engine: name must not be empty'));
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });
    renderScreen();
    await waitFor(() => expect(within(table()).getByText('Claude profile')).toBeInTheDocument());

    await user.click(screen.getByRole('button', { name: 'New profile' }));
    await user.type(screen.getByLabelText('Model'), 'some-model');
    await user.click(screen.getByRole('button', { name: 'Save' }));

    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent(/name must not be empty/i));
    // Fields are preserved, the dialog stays open, and the main screen remains.
    expect(screen.getByLabelText('Model')).toHaveValue('some-model');
    expect(screen.getByRole('button', { name: 'Save' })).toBeInTheDocument();
    expect(screen.getByText('Engine catalog')).toBeInTheDocument();
  });

  it('clears a test result after the profile is edited', async () => {
    const user = userEvent.setup();
    renderScreen();
    await waitFor(() => expect(within(table()).getByText('Codex profile')).toBeInTheDocument());

    await user.click(screen.getByLabelText(/Simulate license error/i));
    await user.click(within(row('Codex profile')).getByRole('button', { name: 'Test' }));
    await waitFor(() =>
      expect(within(row('Codex profile')).getByText('License error')).toBeInTheDocument(),
    );

    await user.click(within(row('Codex profile')).getByRole('button', { name: 'Edit' }));
    await user.selectOptions(screen.getByLabelText('Engine'), 'claude');
    await user.click(screen.getByRole('button', { name: 'Save' }));

    await waitFor(() =>
      expect(within(row('Codex profile')).queryByText('License error')).not.toBeInTheDocument(),
    );
  });

  it('drops a test response that arrives after the profile was edited', async () => {
    const user = userEvent.setup();
    const testResolvers: Array<(status: string) => void> = [];
    h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case 'list_engine_types':
          return Promise.resolve(TYPES);
        case 'list_engines':
          return Promise.resolve(profiles);
        case 'get_role_assignments':
          return Promise.resolve(roles);
        case 'update_engine': {
          const id = args?.id as string;
          profiles = profiles.map((p) =>
            p.id === id ? ({ ...p, ...(args?.input as object) } as EngineProfileDto) : p,
          );
          return Promise.resolve(profiles.find((p) => p.id === id));
        }
        case 'test_engine':
          return new Promise((res) =>
            testResolvers.push((status) => res({ status, message: status })),
          );
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });
    renderScreen();
    await waitFor(() => expect(within(table()).getByText('Codex profile')).toBeInTheDocument());

    // Start a test whose response is still in flight.
    await user.click(within(row('Codex profile')).getByRole('button', { name: 'Test' }));

    // Edit and save the profile, superseding the in-flight test.
    await user.click(within(row('Codex profile')).getByRole('button', { name: 'Edit' }));
    await user.selectOptions(screen.getByLabelText('Engine'), 'claude');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() =>
      expect(h.invoke).toHaveBeenCalledWith('update_engine', expect.anything()),
    );

    // The stale response for the previous configuration must be ignored.
    testResolvers[0]('license_error');
    await new Promise((r) => setTimeout(r, 0));
    expect(within(row('Codex profile')).queryByText('License error')).not.toBeInTheDocument();
  });

  it('keeps pending assignments when a profile is saved during the role write queue', async () => {
    const user = userEvent.setup();
    const roleCalls: Array<Record<string, string>> = [];
    const resolvers: Array<() => void> = [];
    h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case 'list_engine_types':
          return Promise.resolve(TYPES);
        case 'list_engines':
          return Promise.resolve(profiles);
        case 'get_role_assignments':
          return Promise.resolve(roles);
        case 'create_engine': {
          const created = { id: 'third', secret_present: false, ...(args?.input as object) };
          profiles = [...profiles, created as EngineProfileDto];
          return Promise.resolve(created);
        }
        case 'set_role_assignments': {
          const a = args?.assignments as Record<string, string>;
          roleCalls.push(a);
          return new Promise((res) => resolvers.push(() => res(a)));
        }
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });
    renderScreen();
    await waitFor(() => expect(within(table()).getByText('Codex profile')).toBeInTheDocument());

    await user.selectOptions(screen.getByLabelText('implementer'), 'x');
    await user.selectOptions(screen.getByLabelText('auditor'), 'x');

    // Save a new profile while the first role write is still in flight.
    await user.click(screen.getByRole('button', { name: 'New profile' }));
    await user.type(screen.getByLabelText('Name'), 'Third');
    await user.type(screen.getByLabelText('Model'), 'm');
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => expect(h.invoke).toHaveBeenCalledWith('create_engine', expect.anything()));

    // A third assignment made after the save must still build on the pending map.
    await user.selectOptions(screen.getByLabelText('a1'), 'x');

    await waitFor(() => expect(roleCalls).toHaveLength(1));
    resolvers[0]();
    await waitFor(() => expect(roleCalls).toHaveLength(2));
    resolvers[1]();
    await waitFor(() => expect(roleCalls).toHaveLength(3));
    expect(roleCalls[2]).toEqual({ implementer: 'x', auditor: 'x', a1: 'x' });
    resolvers[2]();
  });

  it('reverts a rejected assignment to the stored state', async () => {
    const user = userEvent.setup();
    h.invoke.mockImplementation((cmd: string) => {
      switch (cmd) {
        case 'list_engine_types':
          return Promise.resolve(TYPES);
        case 'list_engines':
          return Promise.resolve(profiles);
        case 'get_role_assignments':
          return Promise.resolve(roles);
        case 'set_role_assignments':
          return Promise.reject(new Error('persist_failed'));
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });
    renderScreen();
    await waitFor(() => expect(within(table()).getByText('Codex profile')).toBeInTheDocument());

    await user.selectOptions(screen.getByLabelText('implementer'), 'x');

    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent(/persist_failed/i));
    // The selector reconciles with the empty stored map, not the rejected value.
    await waitFor(() =>
      expect((screen.getByLabelText('implementer') as HTMLSelectElement).value).toBe(''),
    );
  });

  it('does not recreate a profile when the post-save reload fails', async () => {
    const user = userEvent.setup();
    let created = false;
    let reloadFailed = false;
    let createCount = 0;
    h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case 'list_engine_types':
          return Promise.resolve(TYPES);
        case 'list_engines':
          if (created && !reloadFailed) {
            reloadFailed = true;
            return Promise.reject(new Error('read failed'));
          }
          return Promise.resolve(profiles);
        case 'get_role_assignments':
          return Promise.resolve(roles);
        case 'create_engine': {
          created = true;
          createCount += 1;
          const c = { id: `new${createCount}`, secret_present: false, ...(args?.input as object) };
          profiles = [...profiles, c as EngineProfileDto];
          return Promise.resolve(c);
        }
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });
    renderScreen();
    await waitFor(() => expect(within(table()).getByText('Claude profile')).toBeInTheDocument());

    await user.click(screen.getByRole('button', { name: 'New profile' }));
    await user.type(screen.getByLabelText('Name'), 'Dupe');
    await user.type(screen.getByLabelText('Model'), 'm');
    await user.click(screen.getByRole('button', { name: 'Save' }));

    // The save succeeded; the reload failure is surfaced without reopening the editor.
    await waitFor(() =>
      expect(screen.getByRole('alert')).toHaveTextContent(/refreshing the list failed/i),
    );
    expect(screen.queryByRole('button', { name: 'Save' })).not.toBeInTheDocument();
    expect(createCount).toBe(1);
  });

  it('does not resend a rejected assignment when another role is chosen next', async () => {
    const user = userEvent.setup();
    const roleCalls: Array<Record<string, string>> = [];
    const resolvers: Array<() => void> = [];
    h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case 'list_engine_types':
          return Promise.resolve(TYPES);
        case 'list_engines':
          return Promise.resolve(profiles);
        case 'get_role_assignments':
          return Promise.resolve(roles);
        case 'set_role_assignments': {
          const a = args?.assignments as Record<string, string>;
          roleCalls.push(a);
          // The first write (implementer) is rejected; later writes succeed.
          if (roleCalls.length === 1) return Promise.reject(new Error('persist_failed'));
          return new Promise((res) => resolvers.push(() => res(a)));
        }
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });
    renderScreen();
    await waitFor(() => expect(within(table()).getByText('Codex profile')).toBeInTheDocument());

    await user.selectOptions(screen.getByLabelText('implementer'), 'x');
    await waitFor(() => expect(roleCalls).toHaveLength(1));

    // Choose another role while the rejected write is being reconciled.
    await user.selectOptions(screen.getByLabelText('auditor'), 'x');
    await waitFor(() => expect(roleCalls).toHaveLength(2));

    // The second write builds on the confirmed (empty) state, so it must not
    // carry the rejected implementer assignment.
    expect(roleCalls[1]).toEqual({ auditor: 'x' });
    resolvers[0]();
  });

  it('creates only one profile when Save is clicked twice while in flight', async () => {
    const user = userEvent.setup();
    let createCount = 0;
    const resolvers: Array<() => void> = [];
    h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case 'list_engine_types':
          return Promise.resolve(TYPES);
        case 'list_engines':
          return Promise.resolve(profiles);
        case 'get_role_assignments':
          return Promise.resolve(roles);
        case 'create_engine': {
          createCount += 1;
          const c = { id: `new${createCount}`, secret_present: false, ...(args?.input as object) };
          return new Promise((res) =>
            resolvers.push(() => {
              profiles = [...profiles, c as EngineProfileDto];
              res(c);
            }),
          );
        }
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });
    renderScreen();
    await waitFor(() => expect(within(table()).getByText('Claude profile')).toBeInTheDocument());

    await user.click(screen.getByRole('button', { name: 'New profile' }));
    await user.type(screen.getByLabelText('Name'), 'Once');
    await user.type(screen.getByLabelText('Model'), 'm');

    const saveButton = screen.getByRole('button', { name: 'Save' });
    await user.click(saveButton);
    // A second click while the create is in flight must be ignored.
    await user.click(saveButton);

    expect(createCount).toBe(1);
    resolvers.forEach((r) => r());
    // After the single create settles, exactly one row exists for the profile.
    await waitFor(() => expect(within(table()).getAllByText('Once')).toHaveLength(1));
  });
});
