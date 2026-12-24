// Typed agents data layer: engine catalog, editable profiles, offline test and
// role assignment. All calls go through the command bridge so the Agents screen
// works inside the Tauri shell and in a development browser preview.

import { invoke } from './bridge';
import type {
  EngineProfileDto,
  EngineType,
  ProfileInput,
  ProfileTest,
  RoleAssignments,
} from './types';

export function listEngineTypes(): Promise<EngineType[]> {
  return invoke<EngineType[]>('list_engine_types');
}

export function listEngines(): Promise<EngineProfileDto[]> {
  return invoke<EngineProfileDto[]>('list_engines');
}

export function createEngine(input: ProfileInput): Promise<EngineProfileDto> {
  return invoke<EngineProfileDto>('create_engine', { input });
}

export function updateEngine(id: string, input: ProfileInput): Promise<EngineProfileDto> {
  return invoke<EngineProfileDto>('update_engine', { id, input });
}

export function testEngine(id: string, simulateLicenseInvalid: boolean): Promise<ProfileTest> {
  return invoke<ProfileTest>('test_engine', { id, simulateLicenseInvalid });
}

export function getRoleAssignments(): Promise<RoleAssignments> {
  return invoke<RoleAssignments>('get_role_assignments');
}

export function setRoleAssignments(assignments: RoleAssignments): Promise<RoleAssignments> {
  return invoke<RoleAssignments>('set_role_assignments', { assignments });
}
