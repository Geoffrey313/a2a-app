// Typed workflow-templates data layer: list, detail, import, immutable
// versioning and candidate validation. All calls go through the command bridge
// so the Workflows screen works inside the Tauri shell and in a browser preview.

import { invoke } from './bridge';
import type {
  ImportWorkflowRequest,
  NewVersionRequest,
  ValidationOutcome,
  WorkflowBodyRequest,
  WorkflowDetail,
  WorkflowSummary,
  WorkflowVersionMeta,
} from './types';

export function listWorkflows(): Promise<WorkflowSummary[]> {
  return invoke<WorkflowSummary[]>('list_workflows');
}

export function getWorkflow(id: string): Promise<WorkflowDetail> {
  return invoke<WorkflowDetail>('get_workflow', { id });
}

export function importWorkflow(request: ImportWorkflowRequest): Promise<WorkflowDetail> {
  return invoke<WorkflowDetail>('import_workflow', { request });
}

export function listWorkflowVersions(id: string): Promise<WorkflowVersionMeta[]> {
  return invoke<WorkflowVersionMeta[]>('list_workflow_versions', { id });
}

export function addWorkflowVersion(id: string, request: NewVersionRequest): Promise<WorkflowDetail> {
  return invoke<WorkflowDetail>('add_workflow_version', { id, request });
}

export function validateWorkflow(id: string, request: WorkflowBodyRequest): Promise<ValidationOutcome> {
  return invoke<ValidationOutcome>('validate_workflow', { id, request });
}
