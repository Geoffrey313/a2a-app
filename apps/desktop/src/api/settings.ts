// Settings and observability data layer: preferences, diagnostics, export and
// storage, over the shared invoke bridge so the browser preview and tests work.
// Preferences and diagnostics go through the daemon; storage acts on the
// natively confirmed workspace selection in the shell.
import { invoke } from './bridge';
import type {
  DiagnosticsReport,
  Preferences,
  PreferencesPatch,
  StorageReclaim,
  StorageUsage,
  WorkspaceExport,
} from './types';

// Read the effective preferences.
export function getPreferences(): Promise<Preferences> {
  return invoke<Preferences>('get_preferences');
}

// Apply a partial preferences update under an open session.
export function updatePreferences(
  sessionId: string,
  patch: PreferencesPatch,
): Promise<Preferences> {
  return invoke<Preferences>('update_preferences', { sessionId, patch });
}

// Read the daemon diagnostic report.
export function getDiagnostics(): Promise<DiagnosticsReport> {
  return invoke<DiagnosticsReport>('get_diagnostics');
}

// Read a portable workspace export.
export function exportWorkspace(): Promise<WorkspaceExport> {
  return invoke<WorkspaceExport>('export_workspace');
}

// Measure workspace storage for the confirmed selection.
export function getStorageOverview(): Promise<StorageUsage> {
  return invoke<StorageUsage>('get_storage_overview');
}

// Reclaim old migration backups of the confirmed selection.
export function reclaimStorage(): Promise<StorageReclaim> {
  return invoke<StorageReclaim>('reclaim_storage');
}
