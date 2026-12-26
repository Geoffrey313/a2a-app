import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { WorkspaceDraft } from './types';

const h = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));

import { ipcGateway } from './gateway';

beforeEach(() => {
  h.invoke.mockReset();
  h.invoke.mockResolvedValue({});
});

describe('onboarding ipcGateway', () => {
  it('maps confirm to the native confirmation command with its path', async () => {
    await ipcGateway.confirm('/home/you/ws');
    expect(h.invoke).toHaveBeenCalledWith('confirm_workspace_folder', {
      path: '/home/you/ws',
    });
  });

  it('maps select to the native selection command with its path, mode and config', async () => {
    await ipcGateway.select('/home/you/ws', 'create');
    expect(h.invoke).toHaveBeenCalledWith('select_workspace_target', {
      path: '/home/you/ws',
      mode: 'create',
      configPath: undefined,
    });
    await ipcGateway.select('/home/you/ws', 'import', '/home/you/ws/custom.yaml');
    expect(h.invoke).toHaveBeenLastCalledWith('select_workspace_target', {
      path: '/home/you/ws',
      mode: 'import',
      configPath: '/home/you/ws/custom.yaml',
    });
  });

  it('maps the selection-scoped reads with no path argument', async () => {
    await ipcGateway.preview();
    expect(h.invoke).toHaveBeenCalledWith('preview_workspace_import');
    await ipcGateway.importWorkspace();
    expect(h.invoke).toHaveBeenCalledWith('import_workspace');
    await ipcGateway.readSettings();
    expect(h.invoke).toHaveBeenCalledWith('read_workspace_settings');
  });

  it('maps create to its command, passing the draft unchanged', async () => {
    const draft: WorkspaceDraft = {
      name: 'My Workspace',
      execution: { kind: 'local' },
      spec_provider: 'Local Markdown',
      tracker: 'None',
      implementer: 'Claude Code',
      auditor: 'Codex',
      first_project: {
        name: 'First Project',
        repository: '/home/you/ws/repo',
        base_branch: 'main',
        story_prefix: 'APP-US',
      },
    };
    await ipcGateway.create(draft);
    expect(h.invoke).toHaveBeenCalledWith('create_workspace', { draft });
  });
});
