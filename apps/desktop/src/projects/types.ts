// Wire types for the project API, mirroring the daemon's JSON (snake_case) so
// these interfaces deserialize its payloads and serialize its request bodies
// directly. Enum string values match the Rust `snake_case` serde representation.

export type ProviderKind = 'specs' | 'git' | 'tracker' | 'model';
export type OwnerKind = 'flow' | 'ticket';
export type WorktreeStatus = 'creating' | 'active' | 'removing';

export interface ProviderBinding {
  provider_id: string;
  kind: ProviderKind;
}

export interface ProjectScope {
  allowed_providers: string[];
}

export interface WorktreeOwner {
  kind: OwnerKind;
  id: string;
}

export interface Worktree {
  name: string;
  path: string;
  base: string;
  owner: WorktreeOwner;
  status: WorktreeStatus;
}

export interface Project {
  id: string;
  name: string;
  repository: string;
  base_branch: string;
  scope: ProjectScope;
  bindings: ProviderBinding[];
  worktrees: Worktree[];
  created_at_ms: number;
  updated_at_ms: number;
}

export interface LaunchIntent {
  project_id: string;
  repository: string;
  base_branch: string;
}

export interface ProjectInput {
  name: string;
  repository: string;
  // Empty on import means "use the repository's current branch".
  base_branch: string;
  scope: ProjectScope;
  bindings: ProviderBinding[];
}

export interface ProjectPatch {
  name?: string;
  repository?: string;
  base_branch?: string;
  scope?: ProjectScope;
  bindings?: ProviderBinding[];
}

export interface WorktreeInput {
  name: string;
  owner: WorktreeOwner;
  base?: string;
  path?: string;
}
