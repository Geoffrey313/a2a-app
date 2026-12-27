// Orchestrates the onboarding gateway calls and their busy/error state, so the
// view holds only form fields. Each action runs one gateway call, surfacing a
// rejection through describeError; a failed call leaves the prior result in
// place and never half-applies state.

import { useCallback, useState } from 'react';
import { describeError, type OnboardingGateway } from './gateway';
import type {
  CreateOutcome,
  ImportOutcome,
  ImportPreview,
  SelectionInfo,
  SelectionMode,
  WorkspaceDraft,
  WorkspaceSettings,
} from './types';

export interface UseOnboarding {
  selection: SelectionInfo | null;
  preview: ImportPreview | null;
  createOutcome: CreateOutcome | null;
  importOutcome: ImportOutcome | null;
  settings: WorkspaceSettings | null;
  error: string | null;
  busy: boolean;
  select(path: string, mode: SelectionMode, configPath?: string): Promise<SelectionInfo | null>;
  runPreview(): Promise<ImportPreview | null>;
  runImport(): Promise<ImportOutcome | null>;
  runCreate(draft: WorkspaceDraft): Promise<CreateOutcome | null>;
}

export function useOnboarding(gateway: OnboardingGateway): UseOnboarding {
  const [selection, setSelection] = useState<SelectionInfo | null>(null);
  const [preview, setPreview] = useState<ImportPreview | null>(null);
  const [createOutcome, setCreateOutcome] = useState<CreateOutcome | null>(null);
  const [importOutcome, setImportOutcome] = useState<ImportOutcome | null>(null);
  const [settings, setSettings] = useState<WorkspaceSettings | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  // Run one gateway call, reporting its outcome. Returns null on failure, so a
  // caller advances the wizard only on success without catching a rejection.
  const run = useCallback(async <T>(fn: () => Promise<T>): Promise<T | null> => {
    setBusy(true);
    setError(null);
    try {
      return await fn();
    } catch (reason) {
      setError(describeError(reason));
      return null;
    } finally {
      setBusy(false);
    }
  }, []);

  const select = useCallback(
    async (path: string, mode: SelectionMode, configPath?: string) => {
      // The folder is confirmed natively before it is selected; a failed
      // confirmation leaves no selection to act on.
      const info = await run(async () => {
        await gateway.confirm(path);
        return gateway.select(path, mode, configPath);
      });
      // A fresh selection, or a failed one, invalidates any earlier target and
      // its results: a stale selection must never drive a later create/import.
      setSelection(info);
      setPreview(null);
      setCreateOutcome(null);
      setImportOutcome(null);
      setSettings(null);
      return info;
    },
    [gateway, run],
  );

  // Read the persisted settings back, so a reopened workspace and the review
  // show the stored choices. A failed read-back is not fatal to the operation
  // that triggered it.
  const loadSettings = useCallback(async () => {
    try {
      setSettings(await gateway.readSettings());
    } catch {
      setSettings(null);
    }
  }, [gateway]);

  const runPreview = useCallback(async () => {
    const result = await run(() => gateway.preview());
    if (result) {
      setPreview(result);
      // Previewing an existing workspace makes its stored settings consultable
      // on reopen, without any migration or mutation.
      await loadSettings();
    }
    return result;
  }, [gateway, run, loadSettings]);

  const runImport = useCallback(async () => {
    const result = await run(() => gateway.importWorkspace());
    if (result) {
      setImportOutcome(result);
      await loadSettings();
    }
    return result;
  }, [gateway, run, loadSettings]);

  const runCreate = useCallback(
    async (draft: WorkspaceDraft) => {
      const result = await run(() => gateway.create(draft));
      if (result) {
        setCreateOutcome(result);
        await loadSettings();
      }
      return result;
    },
    [gateway, run, loadSettings],
  );

  return {
    selection,
    preview,
    createOutcome,
    importOutcome,
    settings,
    error,
    busy,
    select,
    runPreview,
    runImport,
    runCreate,
  };
}
