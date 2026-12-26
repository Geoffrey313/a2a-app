// View-state hook over a ProjectsGateway: the project list, a busy flag and the
// last error, with mutations that reload the list on success. The hook holds no
// transport detail, so it drives the same ProjectsView the app and Storybook
// render, differing only by the injected gateway.

import { useCallback, useEffect, useRef, useState } from 'react';
import { describeError } from '../api/errors';
import type { ProjectsGateway } from './gateway';
import type {
  LaunchIntent,
  Project,
  ProjectInput,
  ProjectPatch,
  Worktree,
  WorktreeInput,
  WorktreeOwner,
} from './types';

export interface ProjectsController {
  projects: Project[];
  error: string | null;
  busy: boolean;
  reload: () => Promise<void>;
  create: (input: ProjectInput) => Promise<Project>;
  importRepo: (input: ProjectInput) => Promise<Project>;
  update: (id: string, patch: ProjectPatch) => Promise<Project>;
  remove: (id: string) => Promise<void>;
  validate: (id: string) => Promise<void>;
  launch: (id: string) => Promise<LaunchIntent>;
  addWorktree: (id: string, input: WorktreeInput) => Promise<Worktree>;
  removeWorktree: (id: string, name: string, owner: WorktreeOwner) => Promise<void>;
}

export function useProjects(gateway: ProjectsGateway): ProjectsController {
  const [projects, setProjects] = useState<Project[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const latestLoad = useRef(0);

  // Load the list. Only the most recently started load applies its result or
  // error, so a slow earlier load cannot overwrite a newer list or raise a
  // stale alert above it.
  const reload = useCallback(async () => {
    const load = ++latestLoad.current;
    try {
      const listed = await gateway.list();
      if (load !== latestLoad.current) return;
      setProjects(listed);
      setError(null);
    } catch (reason) {
      if (load !== latestLoad.current) return;
      setError(describeError(reason));
    }
  }, [gateway]);

  useEffect(() => {
    void reload();
  }, [reload]);

  // Run a mutation: surface failures as the view error, and reload the list on
  // success so the table reflects the new state. The error is rethrown so a
  // caller that drives further UI (for example closing a dialog only on success)
  // can react to it.
  const mutate = useCallback(
    async <T,>(op: () => Promise<T>): Promise<T> => {
      setBusy(true);
      try {
        const result = await op();
        await reload();
        setError(null);
        return result;
      } catch (reason) {
        setError(describeError(reason));
        throw reason;
      } finally {
        setBusy(false);
      }
    },
    [reload],
  );

  // A read-only action: surface a failure as the view error without reloading.
  const read = useCallback(async <T,>(op: () => Promise<T>): Promise<T> => {
    try {
      const result = await op();
      setError(null);
      return result;
    } catch (reason) {
      setError(describeError(reason));
      throw reason;
    }
  }, []);

  return {
    projects,
    error,
    busy,
    reload,
    create: (input) => mutate(() => gateway.create(input)),
    importRepo: (input) => mutate(() => gateway.importRepo(input)),
    update: (id, patch) => mutate(() => gateway.update(id, patch)),
    remove: (id) => mutate(() => gateway.remove(id)),
    validate: (id) => read(() => gateway.validate(id)),
    launch: (id) => read(() => gateway.launch(id)),
    addWorktree: (id, input) => mutate(() => gateway.addWorktree(id, input)),
    removeWorktree: (id, name, owner) => mutate(() => gateway.removeWorktree(id, name, owner)),
  };
}
