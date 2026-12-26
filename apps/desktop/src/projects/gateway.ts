// The projects data boundary. ProjectsView depends on this interface, never on
// the transport, so it renders in Storybook and tests against an in-memory
// gateway and in the app against the real Tauri IPC gateway. Mutations carry a
// session, opened lazily and cached, matching the daemon's session requirement.
//
// A restarted daemon starts with an empty session registry, so a cached session
// becomes unknown. The daemon checks the session before acting, so an
// unknown-session rejection means the mutation never ran: the gateway discards
// the stale session, reopens one, and retries the operation exactly once. It
// never replays a write whose outcome is unknown.

import { invoke } from '@tauri-apps/api/core';
import { describeError } from '../api/errors';
import type {
  LaunchIntent,
  Project,
  ProjectInput,
  ProjectPatch,
  Worktree,
  WorktreeInput,
  WorktreeOwner,
} from './types';

// Re-exported so existing consumers of the projects module keep a stable import.
export { describeError };

export interface ProjectsGateway {
  list(): Promise<Project[]>;
  create(input: ProjectInput): Promise<Project>;
  importRepo(input: ProjectInput): Promise<Project>;
  update(id: string, patch: ProjectPatch): Promise<Project>;
  remove(id: string): Promise<void>;
  validate(id: string): Promise<void>;
  launch(id: string): Promise<LaunchIntent>;
  addWorktree(id: string, input: WorktreeInput): Promise<Worktree>;
  removeWorktree(id: string, name: string, owner: WorktreeOwner): Promise<void>;
}

interface Handshake {
  session_id: string;
}

let sessionPromise: Promise<string> | null = null;

// A session for mutations, opened once and reused. A failed attempt is not
// cached, so a later mutation retries the handshake.
function session(): Promise<string> {
  if (!sessionPromise) {
    sessionPromise = invoke<Handshake>('open_session')
      .then((h) => h.session_id)
      .catch((reason) => {
        sessionPromise = null;
        throw reason;
      });
  }
  return sessionPromise;
}

// Whether a rejection is the daemon refusing the session itself, which it does
// before performing any mutation. The decision uses the daemon's exact error
// code from the typed IPC error, never a substring of a free-text message: a
// different error (for example a `worktree_uncertain` whose detail happens to
// mention a session) must not be mistaken for a stale session and retried.
function isStaleSession(reason: unknown): boolean {
  if (reason && typeof reason === 'object' && 'code' in reason) {
    const code = (reason as { code?: unknown }).code;
    return code === 'unknown_session' || code === 'missing_session';
  }
  return false;
}

// Run a session-bearing mutation. On a stale-session rejection, which the daemon
// returns before acting, discard the session, reopen one and retry once.
async function withSession<T>(run: (sessionId: string) => Promise<T>): Promise<T> {
  try {
    return await run(await session());
  } catch (reason) {
    if (!isStaleSession(reason)) {
      throw reason;
    }
    sessionPromise = null;
    return run(await session());
  }
}

export const ipcGateway: ProjectsGateway = {
  list: () => invoke<Project[]>('list_projects'),
  create: (input) =>
    withSession((sessionId) => invoke<Project>('create_project', { sessionId, input })),
  importRepo: (input) =>
    withSession((sessionId) => invoke<Project>('import_project', { sessionId, input })),
  update: (id, patch) =>
    withSession((sessionId) => invoke<Project>('update_project', { sessionId, id, patch })),
  remove: (id) => withSession((sessionId) => invoke<void>('delete_project', { sessionId, id })),
  validate: (id) => invoke<void>('validate_project', { id }),
  launch: (id) => invoke<LaunchIntent>('project_launch_intent', { id }),
  addWorktree: (id, input) =>
    withSession((sessionId) => invoke<Worktree>('add_worktree', { sessionId, id, input })),
  removeWorktree: (id, name, owner) =>
    withSession((sessionId) => invoke<void>('remove_worktree', { sessionId, id, name, owner })),
};
