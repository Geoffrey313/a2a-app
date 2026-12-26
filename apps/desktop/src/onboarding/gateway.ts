// The onboarding data boundary. OnboardingView depends on this interface, never
// on the transport, so it renders in tests against an in-memory gateway and in
// the app against the real Tauri IPC gateway. These commands run entirely in the
// desktop process: they carry no session and reach no daemon HTTP route. Every
// file operation acts on the workspace the operator selected natively through
// `select`, stored in the shell, never on a path passed per operation.

import { invoke } from '@tauri-apps/api/core';
import { describeError } from '../api/errors';
import type {
  CreateOutcome,
  ImportOutcome,
  ImportPreview,
  SelectionInfo,
  SelectionMode,
  WorkspaceDraft,
  WorkspaceSettings,
} from './types';

export { describeError };

export interface ConfirmedFolder {
  root: string;
}

export interface OnboardingGateway {
  confirm(path: string): Promise<ConfirmedFolder>;
  select(path: string, mode: SelectionMode, configPath?: string): Promise<SelectionInfo>;
  preview(): Promise<ImportPreview>;
  importWorkspace(): Promise<ImportOutcome>;
  create(draft: WorkspaceDraft): Promise<CreateOutcome>;
  readSettings(): Promise<WorkspaceSettings>;
}

export const ipcGateway: OnboardingGateway = {
  confirm: (path) => invoke<ConfirmedFolder>('confirm_workspace_folder', { path }),
  select: (path, mode, configPath) =>
    invoke<SelectionInfo>('select_workspace_target', { path, mode, configPath }),
  preview: () => invoke<ImportPreview>('preview_workspace_import'),
  importWorkspace: () => invoke<ImportOutcome>('import_workspace'),
  create: (draft) => invoke<CreateOutcome>('create_workspace', { draft }),
  readSettings: () => invoke<WorkspaceSettings>('read_workspace_settings'),
};
