// Typed skills data layer: catalog metadata, bounded detail read, import with
// validation, role binding and presence/fingerprint validation. All calls go
// through the command bridge so the Skills screen works inside the Tauri shell
// and in a development browser preview.

import { invoke } from './bridge';
import type { Role, SkillDetail, SkillInput, SkillSummary, SkillValidation } from './types';

export function listSkills(): Promise<SkillSummary[]> {
  return invoke<SkillSummary[]>('list_skills');
}

export function getSkill(id: string): Promise<SkillDetail> {
  return invoke<SkillDetail>('get_skill', { id });
}

export function importSkill(input: SkillInput): Promise<SkillSummary> {
  return invoke<SkillSummary>('import_skill', { input });
}

export function setSkillRoles(id: string, roles: Role[]): Promise<SkillSummary> {
  return invoke<SkillSummary>('set_skill_roles', { id, roles });
}

export function validateSkill(id: string): Promise<SkillValidation> {
  return invoke<SkillValidation>('validate_skill', { id });
}
