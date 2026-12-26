import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { ProjectInput } from './types';

const h = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));

const INPUT: ProjectInput = {
  name: 'Demo',
  repository: '/ws/repo',
  base_branch: 'main',
  scope: { allowed_providers: [] },
  bindings: [],
};

// The typed IPC error the Tauri commands reject with.
const unknownSession = { kind: 'api', status: 400, code: 'unknown_session', message: 'the session is not open' };
const nameEmpty = { kind: 'api', status: 422, code: 'name_empty', message: 'the name is empty' };
// A different error whose free-text detail mentions a look-alike token: it must
// not be read as a stale session and must not be retried.
const worktreeUncertain = {
  kind: 'api',
  status: 409,
  code: 'worktree_uncertain',
  message: "worktree 'unknown_session' is in an uncertain Git state",
};

describe('ipcGateway session recovery', () => {
  beforeEach(() => {
    h.invoke.mockReset();
    vi.resetModules();
  });

  afterEach(() => {
    vi.resetModules();
  });

  it('reopens the session and retries once after a daemon restart', async () => {
    const { ipcGateway } = await import('./gateway');

    let sessionCount = 0;
    let createCalls = 0;
    h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'open_session') {
        sessionCount += 1;
        return Promise.resolve({ session_id: `s${sessionCount}` });
      }
      if (cmd === 'create_project') {
        createCalls += 1;
        // The first session is from before the restart: the daemon refuses it.
        if (args?.sessionId === 's1') {
          return Promise.reject(unknownSession);
        }
        return Promise.resolve({ ...INPUT, id: 'p1', worktrees: [] });
      }
      return Promise.reject(new Error(`unexpected command ${cmd}`));
    });

    const project = await ipcGateway.create(INPUT);
    expect(project.id).toBe('p1');
    expect(sessionCount).toBe(2); // opened once, reopened after the refusal
    expect(createCalls).toBe(2); // the write ran only after a fresh session
  });

  it('does not retry on an unrelated validation error', async () => {
    const { ipcGateway } = await import('./gateway');

    let createCalls = 0;
    h.invoke.mockImplementation((cmd: string) => {
      if (cmd === 'open_session') {
        return Promise.resolve({ session_id: 's1' });
      }
      if (cmd === 'create_project') {
        createCalls += 1;
        return Promise.reject(nameEmpty);
      }
      return Promise.reject(new Error(`unexpected command ${cmd}`));
    });

    await expect(ipcGateway.create(INPUT)).rejects.toBeTruthy();
    expect(createCalls).toBe(1); // a validation error is not retried
  });

  it('does not retry an uncertain-outcome error that merely mentions a session', async () => {
    const { ipcGateway } = await import('./gateway');

    let removeCalls = 0;
    h.invoke.mockImplementation((cmd: string) => {
      if (cmd === 'open_session') {
        return Promise.resolve({ session_id: 's1' });
      }
      if (cmd === 'remove_worktree') {
        removeCalls += 1;
        return Promise.reject(worktreeUncertain);
      }
      return Promise.reject(new Error(`unexpected command ${cmd}`));
    });

    await expect(
      ipcGateway.removeWorktree('p1', 'w1', { kind: 'flow', id: 'f1' }),
    ).rejects.toBeTruthy();
    // A worktree_uncertain outcome is never replayed, even though its message
    // contains the substring "unknown_session".
    expect(removeCalls).toBe(1);
  });
});
