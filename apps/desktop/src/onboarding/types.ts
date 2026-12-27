// Wire types for the onboarding IPC commands, mirroring the desktop shell's
// JSON. Enum string values match the Rust serde representation.

import type { Project } from '../projects/types';

export type SelectionMode = 'create' | 'import';

export type ExecutionMode = { kind: 'local' } | { kind: 'remote'; host: string };

export interface FirstProjectDraft {
  name: string;
  repository: string;
  // Empty adopts the repository's current branch.
  base_branch: string;
  story_prefix?: string | null;
}

export interface WorkspaceDraft {
  name: string;
  execution: ExecutionMode;
  spec_provider: string;
  tracker: string;
  implementer: string;
  auditor: string;
  first_project: FirstProjectDraft;
}

export interface WorkspaceSettings {
  name: string | null;
  implementer: string | null;
  auditor: string | null;
  spec_provider: string | null;
  tracker: string | null;
  execution: ExecutionMode | null;
}

export interface SelectionInfo {
  root: string;
  config_path: string;
  data_dir: string;
  config_exists: boolean;
}

export interface ImportPreview {
  version: number;
  migration_needed: boolean;
  preserved_sections: string[];
  projects_count: number;
  has_started_flow: boolean;
  last_cursor: number | null;
  resume_verified: boolean;
  data_dir: string;
}

export interface ImportOutcome {
  from_version: number;
  to_version: number;
  migrated: boolean;
  backup_path: string | null;
  preserved_keys: string[];
  config_path: string;
  data_dir: string;
}

export interface CreateOutcome {
  config_path: string;
  data_dir: string;
  project: Project;
}
