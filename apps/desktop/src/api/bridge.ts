// Command bridge for the agents data layer. Inside the Tauri shell it forwards
// to the real IPC command; in a plain browser during development it serves
// in-memory fixtures so the Agents screen renders for a visual/theme review
// without a daemon. A production WebView always runs inside Tauri.

import { invoke as tauriInvoke } from '@tauri-apps/api/core';
import type {
  EngineProfileDto,
  EngineType,
  ProfileInput,
  ProfileTestStatus,
  Role,
  RoleAssignments,
  SkillDetail,
  SkillInput,
  SkillSummary,
  SkillValidation,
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

// --- Skills preview ---

const MAX_CONTENT_BYTES = 256 * 1024;

const STRUCTURE_BODY = '# clean-code-structure\n\nKeep a simple, readable project structure.\n';
const REVIEW_BODY =
  '---\nname: review-spec\ndescription: review against the pinned spec\n---\n\n# review-spec\n\nReview against the pinned specification and concrete evidence.\n';

function previewHash(content: string): string {
  let hash = 0;
  for (let i = 0; i < content.length; i += 1) {
    hash = (hash * 31 + content.charCodeAt(i)) >>> 0;
  }
  return hash.toString(16).padStart(8, '0');
}

// Mirror the daemon's import validation so the preview rejects the same inputs
// with a comparable reason. The real validation is the Rust daemon's.
function skillRejectReason(input: SkillInput): string | null {
  if (!input.name.trim()) return "skill field 'name' must not be empty";
  if (!input.version.trim()) return "skill field 'version' must not be empty";
  if (!input.provenance.reference.trim()) return "skill field 'reference' must not be empty";
  if (new TextEncoder().encode(input.content).length > MAX_CONTENT_BYTES) {
    return `skill content exceeds the maximum of ${MAX_CONTENT_BYTES} bytes`;
  }
  const lines = input.content.split('\n');
  const firstIdx = lines.findIndex((l) => l.trim() !== '');
  if (firstIdx === -1) return 'skill content is malformed: content is empty';
  // A frontmatter delimiter is exactly `---` at the start of the line (column
  // 0); an indented `---` inside a block scalar is content, not a terminator.
  const isDelimiter = (l: string) => /^---[ \t\r]*$/.test(l);
  let bodyStart = firstIdx;
  if (isDelimiter(lines[firstIdx])) {
    const closeRel = lines.slice(firstIdx + 1).findIndex((l) => isDelimiter(l));
    if (closeRel === -1) return 'skill content is malformed: unterminated YAML frontmatter';
    const close = firstIdx + 1 + closeRel;
    const frontmatter = lines.slice(firstIdx + 1, close).join('\n');
    if (!/^\s*name\s*:\s*\S/m.test(frontmatter)) {
      return 'skill content is malformed: YAML frontmatter must declare a non-empty name';
    }
    bodyStart = close + 1;
  }
  const bodyFirst = lines.slice(bodyStart).find((l) => l.trim() !== '');
  if (!bodyFirst || !bodyFirst.trimStart().startsWith('# ')) {
    return 'skill content is malformed: body must start with a level-1 Markdown heading';
  }
  return null;
}

let fixtureSkills: SkillDetail[] = [
  {
    id: 'preview-structure',
    name: 'clean-code-structure',
    version: '1.2',
    provenance: { origin: 'local', reference: 'clean-code-structure/SKILL.md' },
    description: 'Maintain a simple, readable project structure.',
    content_hash: previewHash(STRUCTURE_BODY),
    engines: [],
    roles: ['implementer'],
    status: 'validated',
    content: STRUCTURE_BODY,
  },
  {
    id: 'preview-review',
    name: 'review-spec',
    version: '2.0',
    provenance: { origin: 'remote', reference: 'review-spec/SKILL.md' },
    description: 'Review against the pinned specification and concrete evidence.',
    content_hash: previewHash(REVIEW_BODY),
    engines: [],
    roles: ['auditor'],
    status: 'pending',
    content: REVIEW_BODY,
  },
];

function toSummary(skill: SkillDetail): SkillSummary {
  return {
    id: skill.id,
    name: skill.name,
    version: skill.version,
    provenance: skill.provenance,
    description: skill.description,
    content_hash: skill.content_hash,
    engines: skill.engines,
    roles: skill.roles,
    status: skill.status,
  };
}

export function devInvoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  switch (cmd) {
    case 'list_skills':
      return Promise.resolve(fixtureSkills.map(toSummary) as unknown as T);
    case 'get_skill': {
      const skill = fixtureSkills.find((s) => s.id === (args?.id as string));
      if (!skill) return Promise.reject(new Error('unknown_skill'));
      return Promise.resolve(skill as unknown as T);
    }
    case 'import_skill': {
      const input = args?.input as SkillInput;
      const reason = skillRejectReason(input);
      if (reason) return Promise.reject(new Error(reason));
      const created: SkillDetail = {
        id: `preview-${Math.random().toString(36).slice(2, 8)}`,
        name: input.name,
        version: input.version,
        provenance: input.provenance,
        description: input.description,
        content_hash: previewHash(input.content),
        engines: input.engines ?? [],
        roles: input.roles ?? [],
        status: 'pending',
        content: input.content,
      };
      fixtureSkills = [...fixtureSkills, created];
      return Promise.resolve(toSummary(created) as unknown as T);
    }
    case 'set_skill_roles': {
      const id = args?.id as string;
      const roles = (args?.roles as Role[]) ?? [];
      const index = fixtureSkills.findIndex((s) => s.id === id);
      if (index === -1) return Promise.reject(new Error('unknown_skill'));
      fixtureSkills[index] = { ...fixtureSkills[index], roles };
      return Promise.resolve(toSummary(fixtureSkills[index]) as unknown as T);
    }
    case 'validate_skill': {
      const id = args?.id as string;
      const index = fixtureSkills.findIndex((s) => s.id === id);
      if (index === -1) return Promise.reject(new Error('unknown_skill'));
      const skill = fixtureSkills[index];
      const result: SkillValidation =
        skill.provenance.origin === 'local'
          ? { status: 'validated', message: 'presence and fingerprint verified' }
          : { status: 'pending', message: 'remote reference not verifiable in this delivery' };
      fixtureSkills[index] = { ...skill, status: result.status };
      return Promise.resolve(result as unknown as T);
    }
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
    default:
      return Promise.reject(new Error(`no preview fixture for command ${cmd}`));
  }
}
