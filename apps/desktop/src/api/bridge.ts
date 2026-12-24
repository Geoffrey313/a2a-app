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
  RoleAssignments,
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
    default:
      return Promise.reject(new Error(`no preview fixture for command ${cmd}`));
  }
}
