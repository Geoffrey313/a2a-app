import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { FlowEvent } from './api/types';

type FlowListener = (event: { payload: FlowEvent }) => void;

const h = vi.hoisted(() => ({
  invoke: vi.fn(),
  unlisten: vi.fn(),
  listener: { current: null as FlowListener | null },
  listenError: { current: null as Error | null },
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: h.invoke,
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: (...args: [string, FlowListener]) => {
    // Browser preview without a Tauri runtime: registering the listener fails.
    if (h.listenError.current) {
      return Promise.reject(h.listenError.current);
    }
    h.listener.current = args[1];
    return Promise.resolve(h.unlisten);
  },
}));

import App from './App';
import { APP_NAME } from './appInfo';

afterEach(() => {
  cleanup();
});

beforeEach(() => {
  h.listener.current = null;
  h.listenError.current = null;
  h.invoke.mockReset();
  h.invoke.mockImplementation((cmd: string) => {
    switch (cmd) {
      case 'open_session':
        return Promise.resolve({
          session_id: 's1',
          protocol_version: 1,
          state: 'idle',
          cursor: 0,
        });
      case 'get_state':
        return Promise.resolve({ state: 'idle', cursor: 0 });
      case 'events_since':
        return Promise.resolve([]);
      case 'send_command':
        return Promise.resolve({
          schema_version: 1,
          seq: 1,
          kind: 'started',
          state: 'running',
          at_ms: 0,
        });
      case 'overview':
        return Promise.resolve(EMPTY_OVERVIEW);
      case 'list_projects':
        return Promise.resolve([]);
      case 'list_flows':
        return Promise.resolve([]);
      default:
        return Promise.reject(new Error(`unexpected command ${cmd}`));
    }
  });
});

// Overview is the default view; the flow tests open Flow first.
const EMPTY_OVERVIEW = {
  flows: { total: 0, idle: 0, running: 0, paused: 0, stopped: 0 },
  action_required: [],
  in_progress: [],
  recent: [],
  hosts: { total: 0, connected: 0, unreachable: 0, stale: 0 },
  sessions_working: 0,
  edition: { name: 'Local', mode: 'local-first', integrated: true, note: 'Local.' },
};

function openFlow() {
  fireEvent.click(screen.getByRole('button', { name: 'Flow' }));
}

describe('App', () => {
  it('renders the application name and the initial idle state', async () => {
    render(<App />);
    expect(screen.getByRole('heading', { name: APP_NAME })).toBeInTheDocument();
    openFlow();
    await waitFor(() => expect(screen.getByTestId('flow-state')).toHaveTextContent('idle'));
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('submits a command and reflects the resulting state', async () => {
    render(<App />);
    openFlow();
    const start = await screen.findByRole('button', { name: 'Start' });
    fireEvent.click(start);
    await waitFor(() => expect(screen.getByTestId('flow-state')).toHaveTextContent('running'));
    expect(h.invoke).toHaveBeenCalledWith('send_command', { sessionId: 's1', command: 'start' });
  });

  it('applies a relayed flow-event', async () => {
    render(<App />);
    openFlow();
    await waitFor(() => expect(h.listener.current).not.toBeNull());
    // Wait for the join to finish so the live path is active.
    await waitFor(() => expect(h.invoke).toHaveBeenCalledWith('events_since', { cursor: 0 }));
    act(() => {
      h.listener.current?.({
        payload: { schema_version: 1, seq: 1, kind: 'started', state: 'running', at_ms: 0 },
      });
    });
    await waitFor(() => expect(screen.getByTestId('flow-state')).toHaveTextContent('running'));
  });

  it('resumes the join after a transient catch-up error and flushes buffered events', async () => {
    let catchUpCalls = 0;
    h.invoke.mockImplementation((cmd: string) => {
      switch (cmd) {
        case 'open_session':
          return Promise.resolve({
            session_id: 's1',
            protocol_version: 1,
            state: 'idle',
            cursor: 0,
          });
        case 'get_state':
          return Promise.resolve({ state: 'idle', cursor: 0 });
        case 'events_since':
          catchUpCalls += 1;
          // The first catch-up fails; later attempts succeed with nothing new.
          return catchUpCalls === 1
            ? Promise.reject(new Error('journal_read_failed'))
            : Promise.resolve([]);
        case 'overview':
          return Promise.resolve(EMPTY_OVERVIEW);
        case 'list_projects':
          return Promise.resolve([]);
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });

    render(<App />);
    openFlow();
    // The failed catch-up surfaces an alert while the join is not yet live.
    await waitFor(() => expect(screen.getByRole('alert')).toBeInTheDocument());
    // An event arriving during the error is buffered, not dropped.
    act(() => {
      h.listener.current?.({
        payload: { schema_version: 1, seq: 1, kind: 'started', state: 'running', at_ms: 0 },
      });
    });
    // The join resumes from the last cursor, clears the alert, and the buffered
    // event is applied rather than stranding the view at idle.
    await waitFor(() => expect(catchUpCalls).toBeGreaterThan(1), { timeout: 3000 });
    await waitFor(() => expect(screen.getByTestId('flow-state')).toHaveTextContent('running'), {
      timeout: 3000,
    });
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('surfaces an unavailability alert when the event runtime is missing', async () => {
    // Browser preview (Vite, no Tauri): the first listen registration rejects.
    h.listenError.current = new Error('window.__TAURI_INTERNALS__ is undefined');
    render(<App />);
    openFlow();
    // The failure is handled: an alert is shown and the view stays idle, with no
    // unhandled rejection crashing the preview.
    await waitFor(() => expect(screen.getByRole('alert')).toBeInTheDocument());
    expect(screen.getByTestId('flow-state')).toHaveTextContent('idle');
    // No flow command is issued because the subscription never succeeded. The
    // projects list load on mount is unrelated to the flow subscription.
    const flowCommands = h.invoke.mock.calls.filter((call) => call[0] === 'send_command');
    expect(flowCommands).toHaveLength(0);
  });

  it('unlistens and rejoins cleanly after a reopen', async () => {
    h.invoke.mockImplementation((cmd: string, args?: { cursor?: number }) => {
      switch (cmd) {
        case 'open_session':
          return Promise.resolve({
            session_id: 's1',
            protocol_version: 1,
            state: 'idle',
            cursor: 0,
          });
        case 'get_state':
          return Promise.resolve({ state: 'idle', cursor: 0 });
        case 'events_since':
          // The persisted history restores the running state on each join; the
          // page is relative to the cursor, so it empties once applied.
          return Promise.resolve(
            (args?.cursor ?? 0) < 1
              ? [{ schema_version: 1, seq: 1, kind: 'started', state: 'running', at_ms: 0 }]
              : [],
          );
        case 'overview':
          return Promise.resolve(EMPTY_OVERVIEW);
        case 'list_projects':
          return Promise.resolve([]);
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });

    const first = render(<App />);
    openFlow();
    await waitFor(() => expect(screen.getByTestId('flow-state')).toHaveTextContent('running'));
    first.unmount();
    // The flow-event listener is released on teardown.
    expect(h.unlisten).toHaveBeenCalled();

    // Reopening mounts a fresh hook that re-subscribes and restores the state.
    render(<App />);
    openFlow();
    await waitFor(() => expect(h.listener.current).not.toBeNull());
    await waitFor(() => expect(screen.getByTestId('flow-state')).toHaveTextContent('running'));
  });

  const DEMO_PROJECT = {
    id: 'p1',
    name: 'Repo One',
    repository: '/repos/one',
    base_branch: 'main',
    scope: { allowed_providers: [] as string[] },
    bindings: [] as unknown[],
    worktrees: [] as unknown[],
    created_at_ms: 0,
    updated_at_ms: 0,
  };

  it('reloads the project list when Projects is reopened after a failed load', async () => {
    let daemonUp = false;
    h.invoke.mockImplementation((cmd: string) => {
      switch (cmd) {
        case 'open_session':
          return Promise.resolve({ session_id: 's1', protocol_version: 1, state: 'idle', cursor: 0 });
        case 'get_state':
          return Promise.resolve({ state: 'idle', cursor: 0 });
        case 'events_since':
          return Promise.resolve([]);
        case 'list_projects':
          return daemonUp
            ? Promise.resolve([DEMO_PROJECT])
            : Promise.reject({ kind: 'transport', message: 'daemon unavailable' });
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });

    render(<App />);
    // The initial load (on mount) failed; opening Projects shows the error and
    // lists no project.
    fireEvent.click(screen.getByRole('button', { name: 'Projects' }));
    await screen.findByRole('alert');
    expect(screen.queryByText('Repo One')).not.toBeInTheDocument();

    // The daemon comes up; leaving and reopening Projects retries and recovers,
    // rather than staying stuck on the first error.
    daemonUp = true;
    fireEvent.click(screen.getByRole('button', { name: 'Flow' }));
    fireEvent.click(screen.getByRole('button', { name: 'Projects' }));
    await screen.findByText('Repo One');
  });

  it('clears the prepared New Flow entry when its project is deleted', async () => {
    let projects: unknown[] = [DEMO_PROJECT];
    h.invoke.mockImplementation((cmd: string) => {
      switch (cmd) {
        case 'open_session':
          return Promise.resolve({ session_id: 's1', protocol_version: 1, state: 'idle', cursor: 0 });
        case 'get_state':
          return Promise.resolve({ state: 'idle', cursor: 0 });
        case 'events_since':
          return Promise.resolve([]);
        case 'list_projects':
          return Promise.resolve(projects);
        case 'validate_project':
          return Promise.resolve(null);
        case 'project_launch_intent':
          return Promise.resolve({ project_id: 'p1', repository: '/repos/one', base_branch: 'main' });
        case 'delete_project':
          projects = [];
          return Promise.resolve(null);
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });

    render(<App />);
    fireEvent.click(screen.getByRole('button', { name: 'Projects' }));
    fireEvent.click(await screen.findByText('Repo One'));
    fireEvent.click(await screen.findByRole('button', { name: 'Validate and launch' }));
    await screen.findByRole('region', { name: 'New flow entry' });

    // Deleting the launched project empties the list and must also drop the
    // prepared New Flow entry so it does not keep a dangling project id.
    fireEvent.click(screen.getByRole('button', { name: 'Delete' }));
    await waitFor(() =>
      expect(screen.queryByRole('region', { name: 'New flow entry' })).not.toBeInTheDocument(),
    );
  });

  it('does not recreate the New Flow entry when a launch resolves after the delete', async () => {
    let projects: unknown[] = [DEMO_PROJECT];
    let releaseLaunch: (() => void) | undefined;
    h.invoke.mockImplementation((cmd: string) => {
      switch (cmd) {
        case 'open_session':
          return Promise.resolve({ session_id: 's1', protocol_version: 1, state: 'idle', cursor: 0 });
        case 'get_state':
          return Promise.resolve({ state: 'idle', cursor: 0 });
        case 'events_since':
          return Promise.resolve([]);
        case 'list_projects':
          return Promise.resolve(projects);
        case 'validate_project':
          return Promise.resolve(null);
        case 'project_launch_intent':
          return new Promise((resolve) => {
            releaseLaunch = () =>
              resolve({ project_id: 'p1', repository: '/repos/one', base_branch: 'main' });
          });
        case 'delete_project':
          projects = [];
          return Promise.resolve(null);
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });

    render(<App />);
    fireEvent.click(screen.getByRole('button', { name: 'Projects' }));
    fireEvent.click(await screen.findByText('Repo One'));
    fireEvent.click(await screen.findByRole('button', { name: 'Validate and launch' }));
    await waitFor(() => expect(releaseLaunch).toBeDefined());

    // The project is deleted while the launch response is still pending.
    fireEvent.click(screen.getByRole('button', { name: 'Delete' }));
    await waitFor(() => expect(screen.queryByText('Repo One')).not.toBeInTheDocument());

    // The late launch response must not bring back an entry for a deleted project.
    await act(async () => {
      releaseLaunch?.();
    });
    expect(screen.queryByRole('region', { name: 'New flow entry' })).not.toBeInTheDocument();
    expect(screen.queryByText(/Launch ready/)).not.toBeInTheDocument();
  });

  it('keeps a newer launch when an earlier one resolves late', async () => {
    const projectB = { ...DEMO_PROJECT, id: 'p2', name: 'Repo Two', repository: '/repos/two' };
    let projects: unknown[] = [DEMO_PROJECT, projectB];
    let releaseA: (() => void) | undefined;
    h.invoke.mockImplementation((cmd: string, args?: { id?: string }) => {
      switch (cmd) {
        case 'open_session':
          return Promise.resolve({ session_id: 's1', protocol_version: 1, state: 'idle', cursor: 0 });
        case 'get_state':
          return Promise.resolve({ state: 'idle', cursor: 0 });
        case 'events_since':
          return Promise.resolve([]);
        case 'list_projects':
          return Promise.resolve(projects);
        case 'validate_project':
          return Promise.resolve(null);
        case 'project_launch_intent':
          if (args?.id === 'p1') {
            // A's launch is held and resolves after B's.
            return new Promise((resolve) => {
              releaseA = () =>
                resolve({ project_id: 'p1', repository: '/repos/one', base_branch: 'main' });
            });
          }
          return Promise.resolve({ project_id: 'p2', repository: '/repos/two', base_branch: 'main' });
        case 'delete_project':
          projects = projects.filter((p) => (p as { id: string }).id !== args?.id);
          return Promise.resolve(null);
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });

    render(<App />);
    fireEvent.click(screen.getByRole('button', { name: 'Projects' }));

    // Launch A (held), then delete A.
    fireEvent.click(await screen.findByText('Repo One'));
    fireEvent.click(await screen.findByRole('button', { name: 'Validate and launch' }));
    await waitFor(() => expect(releaseA).toBeDefined());
    fireEvent.click(screen.getByRole('button', { name: 'Delete' }));
    await waitFor(() => expect(screen.queryByText('Repo One')).not.toBeInTheDocument());

    // Launch B: its New Flow entry is shown.
    fireEvent.click(screen.getByText('Repo Two'));
    fireEvent.click(await screen.findByRole('button', { name: 'Validate and launch' }));
    const entry = await screen.findByRole('region', { name: 'New flow entry' });
    expect(entry).toHaveTextContent('/repos/two');

    // A resolves late: B's entry stays.
    await act(async () => {
      releaseA?.();
    });
    expect(screen.getByRole('region', { name: 'New flow entry' })).toHaveTextContent('/repos/two');
  });

  it('ignores a late failure of an earlier project list load', async () => {
    let listCalls = 0;
    let failFirst: (() => void) | undefined;
    h.invoke.mockImplementation((cmd: string) => {
      switch (cmd) {
        case 'open_session':
          return Promise.resolve({ session_id: 's1', protocol_version: 1, state: 'idle', cursor: 0 });
        case 'get_state':
          return Promise.resolve({ state: 'idle', cursor: 0 });
        case 'events_since':
          return Promise.resolve([]);
        case 'list_projects':
          listCalls += 1;
          if (listCalls === 1) {
            // The load started on mount is held, then fails late.
            return new Promise((_, reject) => {
              failFirst = () => reject({ kind: 'transport', message: 'daemon unavailable' });
            });
          }
          return Promise.resolve([DEMO_PROJECT]);
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });

    render(<App />);
    // Opening Projects starts a newer load, which succeeds.
    fireEvent.click(screen.getByRole('button', { name: 'Projects' }));
    await screen.findByText('Repo One');

    // The mount load fails afterwards: no stale alert appears above the list.
    await act(async () => {
      failFirst?.();
    });
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(screen.getByText('Repo One')).toBeInTheDocument();
  });

  it('keeps the app running when a project delete is refused', async () => {
    h.invoke.mockImplementation((cmd: string) => {
      switch (cmd) {
        case 'open_session':
          return Promise.resolve({ session_id: 's1', protocol_version: 1, state: 'idle', cursor: 0 });
        case 'get_state':
          return Promise.resolve({ state: 'idle', cursor: 0 });
        case 'events_since':
          return Promise.resolve([]);
        case 'list_projects':
          return Promise.resolve([DEMO_PROJECT]);
        case 'delete_project':
          return Promise.reject({
            kind: 'api',
            status: 409,
            code: 'worktree_attached',
            message: 'a worktree is still attached',
          });
        default:
          return Promise.reject(new Error(`unexpected command ${cmd}`));
      }
    });

    render(<App />);
    fireEvent.click(screen.getByRole('button', { name: 'Projects' }));
    fireEvent.click(await screen.findByText('Repo One'));
    fireEvent.click(await screen.findByRole('button', { name: 'Delete' }));
    // The refusal is surfaced as an error, and the project stays listed; the
    // rejected delete does not crash the view.
    await screen.findByText(/worktree_attached/);
    expect(screen.getAllByText('Repo One').length).toBeGreaterThan(0);
  });
});
