// Command bridge for the agents data layer. Inside the Tauri shell it forwards
// to the real IPC command; in a plain browser during development it serves
// in-memory fixtures so the Agents screen renders for a visual/theme review
// without a daemon. A production WebView always runs inside Tauri.

import { invoke as tauriInvoke } from '@tauri-apps/api/core';
import type {
  EngineProfileDto,
  EngineType,
  ImportWorkflowRequest,
  NewVersionRequest,
  PipelineStage,
  ProfileInput,
  ProfileTestStatus,
  RoleAssignments,
  ValidationOutcome,
  WorkflowBodyRequest,
  WorkflowDetail,
  WorkflowManifest,
  WorkflowSummary,
  WorkflowVersionMeta,
} from './types';

export function hasTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (hasTauriRuntime()) {
    return tauriInvoke<T>(cmd, args);
  }
  if (import.meta.env.DEV) {
    return devInvoke<T>(cmd, args);
  }
  return tauriInvoke<T>(cmd, args);
}

// Engines reachable in the development preview host. Claude is absent so a
// Claude profile reports "unavailable", which stays distinct from a license error.
const PREVIEW_AVAILABLE: ReadonlySet<string> = new Set(['codex', 'qwen']);

const ENGINE_TYPES: EngineType[] = [
  { engine: 'claude', display_name: 'Claude', example_models: ['claude-opus-4-8', 'claude-sonnet-4-6'] },
  { engine: 'codex', display_name: 'Codex', example_models: ['gpt-6.2-sol', 'gpt-6.1-sol'] },
  { engine: 'qwen', display_name: 'Qwen', example_models: ['qwen3.8-27b'] },
];

let fixtureProfiles: EngineProfileDto[] = [
  {
    id: 'preview-claude',
    name: 'Claude Opus',
    engine: 'claude',
    model: 'claude-opus-4-8',
    reasoning_effort: 'high',
    secret_env: 'ANTHROPIC_API_KEY',
    secret_present: false,
  },
  {
    id: 'preview-codex',
    name: 'Codex Sol',
    engine: 'codex',
    model: 'gpt-6.2-sol',
    reasoning_effort: 'high',
    secret_env: 'OPENAI_API_KEY',
    secret_present: true,
  },
];

let fixtureRoles: RoleAssignments = { implementer: 'preview-codex' };

/** Reset the in-memory fixtures. Used by tests of the preview path. */
export function resetDevFixtures(): void {
  fixtureProfiles = [
    {
      id: 'preview-claude',
      name: 'Claude Opus',
      engine: 'claude',
      model: 'claude-opus-4-8',
      reasoning_effort: 'high',
      secret_env: 'ANTHROPIC_API_KEY',
      secret_present: false,
    },
    {
      id: 'preview-codex',
      name: 'Codex Sol',
      engine: 'codex',
      model: 'gpt-6.2-sol',
      reasoning_effort: 'high',
      secret_env: 'OPENAI_API_KEY',
      secret_present: true,
    },
  ];
  fixtureRoles = { implementer: 'preview-codex' };
  fixtureWorkflows = freshWorkflowFixtures();
}

/** Evaluate a fixture profile with the same precedence as the daemon. */
function previewStatus(profile: EngineProfileDto, simulateLicenseInvalid: boolean): ProfileTestStatus {
  if (!PREVIEW_AVAILABLE.has(profile.engine)) {
    return 'unavailable';
  }
  if (profile.secret_env && !profile.secret_present) {
    return 'missing_credential';
  }
  if (simulateLicenseInvalid) {
    return 'license_error';
  }
  return 'available';
}

const PREVIEW_MESSAGE: Record<ProfileTestStatus, string> = {
  available: 'engine reachable and credential present',
  unavailable: 'engine is not available',
  missing_credential: 'credential environment variable is not set',
  license_error: 'the engine license is not valid',
};

// --- Workflow templates preview fixtures ---
//
// These approximate the daemon so the Workflows screen renders in a browser
// without a backend. Import does not parse an arbitrary manifest here: it
// checks that referenced files are provided and seeds a template from a base
// manifest. The real daemon parses the manifest in full.

interface FixtureVersion {
  revision: number;
  manifest: WorkflowManifest;
  files: Record<string, string>;
  manifestSha: string;
}
interface FixtureTemplate {
  id: string;
  versions: FixtureVersion[];
}

function seedManifest(name: string, reviewMode: string): WorkflowManifest {
  const roleFiles: Record<string, string> =
    reviewMode === 'multi'
      ? { implementer: 'implementer.md', auditor: 'auditor.md', arbitrator: 'arbitrator.md' }
      : { implementer: 'implementer.md', auditor: 'auditor.md' };
  return {
    name,
    version: 1,
    description: 'Peer implementation and independent review of one User Story.',
    initial_state: 'INITIALIZING',
    terminal_states: ['COMPLETED'],
    paused_states: ['BLOCKED'],
    state_owner: 'implementer',
    role_files: roleFiles,
    protocol_file: 'protocol.md',
    parameters: {
      review_mode: {
        config_key: 'orchestration.review_mode',
        default: reviewMode,
        allowed: ['single', 'multi'],
      },
      decomposition: {
        config_key: 'orchestration.decomposition',
        default: 'us',
        allowed: ['us', 'tickets'],
      },
      max_plan_revisions: { config_key: 'orchestration.max_plan_revisions', default: 8 },
      max_iterations: { config_key: 'orchestration.max_iterations', default: 10 },
      outline_auto_writeback: { config_key: 'outline.auto_writeback', default: true },
    },
    states: {
      INITIALIZING: { agent: 'implementer', transitions: { ENVIRONMENT_READY: 'PLANNING' } },
      PLANNING: { agent: 'implementer', transitions: { PLAN_REVIEW_REQUEST: 'PLAN_REVIEW' } },
      PLAN_REVIEW: { agent: 'auditor', transitions: { PLAN_APPROVED: 'COMPLETED' } },
      COMPLETED: { agent: 'implementer' },
      BLOCKED: { agent: 'implementer' },
    },
  };
}

function seedFiles(reviewMode: string): Record<string, string> {
  const files: Record<string, string> = {
    'protocol.md': '# Protocol\n\nCoordination contract.',
    'implementer.md': '# Implementer\n\nImplementation role.',
    'auditor.md': '# Auditor\n\nReview role.',
  };
  if (reviewMode === 'multi') {
    files['arbitrator.md'] = '# Arbitrator\n\nConsolidates verdicts.';
  }
  return files;
}

function freshWorkflowFixtures(): FixtureTemplate[] {
  return [
    {
      id: 'preview-standard',
      versions: [
        {
          revision: 1,
          manifest: seedManifest('Implementation & review', 'single'),
          files: seedFiles('single'),
          manifestSha: 'preview-standard-r1',
        },
      ],
    },
    {
      id: 'preview-multi',
      versions: [
        {
          revision: 1,
          manifest: seedManifest('Multi-review & arbitration', 'multi'),
          files: seedFiles('multi'),
          manifestSha: 'preview-multi-r1',
        },
      ],
    },
  ];
}

let fixtureWorkflows: FixtureTemplate[] = freshWorkflowFixtures();

function paramDefault(manifest: WorkflowManifest, key: string): string | undefined {
  const value = manifest.parameters?.[key]?.default;
  return typeof value === 'string' ? value : undefined;
}

function previewPipeline(reviewMode: string, decomposition: string): PipelineStage[] {
  const stage = (label: string, review: boolean): PipelineStage => ({ label, review });
  if (decomposition === 'tickets') {
    return [
      stage('Plan', false),
      stage('DAG review', true),
      stage('Fan-out', false),
      stage('Integrate', false),
      stage('Final review', true),
      stage('Writeback', false),
    ];
  }
  if (reviewMode === 'multi') {
    return [
      stage('Plan', false),
      stage('Multi review', true),
      stage('Implement', false),
      stage('Arbitrate', true),
      stage('Writeback', false),
    ];
  }
  return [
    stage('Plan', false),
    stage('Review', true),
    stage('Implement', false),
    stage('Audit', true),
    stage('Writeback', false),
  ];
}

// A compact YAML rendering of a manifest for the read-only display.
function toYaml(value: unknown, indent = 0): string {
  const pad = '  '.repeat(indent);
  if (Array.isArray(value)) {
    if (value.length === 0) return '[]';
    return '\n' + value.map((v) => `${pad}- ${String(v)}`).join('\n');
  }
  if (value && typeof value === 'object') {
    const entries = Object.entries(value as Record<string, unknown>);
    return (
      '\n' +
      entries
        .map(([k, v]) => {
          const rendered =
            v && typeof v === 'object' ? toYaml(v, indent + 1) : ` ${String(v)}`;
          return `${pad}${k}:${rendered}`;
        })
        .join('\n')
    );
  }
  return ` ${String(value)}`;
}

function manifestYaml(manifest: WorkflowManifest): string {
  // Drop the leading newline produced by the object renderer.
  return toYaml(manifest).replace(/^\n/, '');
}

function previewSummary(t: FixtureTemplate): WorkflowSummary {
  const current = t.versions[t.versions.length - 1];
  const reviewMode = paramDefault(current.manifest, 'review_mode') ?? 'single';
  const decomposition = paramDefault(current.manifest, 'decomposition') ?? 'us';
  return {
    id: t.id,
    name: current.manifest.name,
    schema_version: current.manifest.version,
    revision: current.revision,
    review_mode: reviewMode,
    decomposition,
    roles: Object.keys(current.manifest.role_files ?? {}),
    pipeline: previewPipeline(reviewMode, decomposition),
  };
}

function previewDetail(t: FixtureTemplate): WorkflowDetail {
  const current = t.versions[t.versions.length - 1];
  const reviewMode = paramDefault(current.manifest, 'review_mode') ?? 'single';
  const decomposition = paramDefault(current.manifest, 'decomposition') ?? 'us';
  const versions: WorkflowVersionMeta[] = t.versions.map((v) => ({
    revision: v.revision,
    manifest_sha256: v.manifestSha,
    created_at_ms: 0,
  }));
  return {
    id: t.id,
    revision: current.revision,
    manifest: current.manifest,
    manifest_yaml: manifestYaml(current.manifest),
    files: current.files,
    review_mode: reviewMode,
    decomposition,
    roles: Object.keys(current.manifest.role_files ?? {}),
    pipeline: previewPipeline(reviewMode, decomposition),
    versions,
  };
}

// Mirror the daemon's structural validation closely enough for the preview.
function previewValidate(manifest: WorkflowManifest, files: Record<string, string>): string | null {
  if (!manifest.name?.trim()) return "manifest field 'name' must not be empty";
  if (!manifest.protocol_file || !(manifest.protocol_file in files)) {
    return `protocol file '${manifest.protocol_file}' is referenced but not provided`;
  }
  for (const [role, file] of Object.entries(manifest.role_files ?? {})) {
    if (!(file in files)) return `role '${role}' references file '${file}' which is not provided`;
  }
  const states = manifest.states ?? {};
  if (!(manifest.initial_state in states)) {
    return `initial_state '${manifest.initial_state}' is not declared in states`;
  }
  for (const [state, def] of Object.entries(states)) {
    for (const [event, target] of Object.entries(def.transitions ?? {})) {
      if (!(target in states)) {
        return `state '${state}' transition '${event}' targets unknown state '${target}'`;
      }
    }
  }
  for (const [name, param] of Object.entries(manifest.parameters ?? {})) {
    if (param.allowed && !param.allowed.includes(param.default)) {
      return `parameter '${name}' default is not in its allowed set`;
    }
  }
  return null;
}

function referencedFiles(yaml: string): string[] {
  const refs = new Set<string>();
  const matches = yaml.matchAll(/:\s*([\w./-]+\.md)\b/g);
  for (const m of matches) refs.add(m[1]);
  return [...refs];
}

export function devInvoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  switch (cmd) {
    case 'list_engine_types':
      return Promise.resolve(ENGINE_TYPES as unknown as T);
    case 'list_engines':
      return Promise.resolve(fixtureProfiles.slice() as unknown as T);
    case 'create_engine': {
      const input = args?.input as ProfileInput;
      const created: EngineProfileDto = {
        id: `preview-${Math.random().toString(36).slice(2, 8)}`,
        secret_present: false,
        ...input,
      };
      fixtureProfiles.push(created);
      return Promise.resolve(created as unknown as T);
    }
    case 'update_engine': {
      const id = args?.id as string;
      const input = args?.input as ProfileInput;
      const index = fixtureProfiles.findIndex((p) => p.id === id);
      if (index === -1) {
        return Promise.reject(new Error('unknown_engine'));
      }
      const updated: EngineProfileDto = {
        ...fixtureProfiles[index],
        ...input,
      };
      fixtureProfiles[index] = updated;
      return Promise.resolve(updated as unknown as T);
    }
    case 'test_engine': {
      const id = args?.id as string;
      const simulate = Boolean(args?.simulateLicenseInvalid);
      const profile = fixtureProfiles.find((p) => p.id === id);
      if (!profile) {
        return Promise.reject(new Error('unknown_engine'));
      }
      const status = previewStatus(profile, simulate);
      return Promise.resolve({ status, message: PREVIEW_MESSAGE[status] } as unknown as T);
    }
    case 'get_role_assignments':
      return Promise.resolve({ ...fixtureRoles } as unknown as T);
    case 'set_role_assignments': {
      fixtureRoles = { ...(args?.assignments as RoleAssignments) };
      return Promise.resolve({ ...fixtureRoles } as unknown as T);
    }
    case 'list_workflows':
      return Promise.resolve(fixtureWorkflows.map(previewSummary) as unknown as T);
    case 'get_workflow': {
      const t = fixtureWorkflows.find((w) => w.id === args?.id);
      if (!t) return Promise.reject(new Error('unknown_workflow'));
      return Promise.resolve(previewDetail(t) as unknown as T);
    }
    case 'import_workflow': {
      const req = args?.request as ImportWorkflowRequest;
      const refs = referencedFiles(req.manifest_yaml);
      const missing = refs.find((f) => !(f in (req.files ?? {})));
      if (missing) {
        return Promise.reject(new Error(`protocol file '${missing}' is referenced but not provided`));
      }
      const nameMatch = req.manifest_yaml.match(/^\s*name:\s*(.+)$/m);
      const name = nameMatch ? nameMatch[1].trim() : 'Imported workflow';
      const id = `preview-${Math.random().toString(36).slice(2, 8)}`;
      const created: FixtureTemplate = {
        id,
        versions: [
          {
            revision: 1,
            manifest: seedManifest(name, 'single'),
            files: req.files ?? {},
            manifestSha: `${id}-r1`,
          },
        ],
      };
      fixtureWorkflows = [...fixtureWorkflows, created];
      return Promise.resolve(previewDetail(created) as unknown as T);
    }
    case 'list_workflow_versions': {
      const t = fixtureWorkflows.find((w) => w.id === args?.id);
      if (!t) return Promise.reject(new Error('unknown_workflow'));
      return Promise.resolve(previewDetail(t).versions as unknown as T);
    }
    case 'add_workflow_version': {
      const t = fixtureWorkflows.find((w) => w.id === args?.id);
      if (!t) return Promise.reject(new Error('unknown_workflow'));
      const req = args?.request as NewVersionRequest;
      const current = t.versions[t.versions.length - 1];
      if (req.base_revision !== current.revision) {
        return Promise.reject(
          new Error(`expected base revision ${current.revision}, got ${req.base_revision}`),
        );
      }
      const problem = previewValidate(req.manifest, req.files ?? {});
      if (problem) return Promise.reject(new Error(problem));
      const revision = current.revision + 1;
      t.versions.push({
        revision,
        manifest: req.manifest,
        files: req.files ?? {},
        manifestSha: `${t.id}-r${revision}`,
      });
      return Promise.resolve(previewDetail(t) as unknown as T);
    }
    case 'validate_workflow': {
      const t = fixtureWorkflows.find((w) => w.id === args?.id);
      if (!t) return Promise.reject(new Error('unknown_workflow'));
      const req = args?.request as WorkflowBodyRequest;
      const problem = previewValidate(req.manifest, req.files ?? {});
      const outcome: ValidationOutcome = problem
        ? { valid: false, message: problem }
        : { valid: true };
      return Promise.resolve(outcome as unknown as T);
    }
    default:
      return Promise.reject(new Error(`no preview fixture for command ${cmd}`));
  }
}
