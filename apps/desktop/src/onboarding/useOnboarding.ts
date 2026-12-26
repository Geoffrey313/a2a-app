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
} from './types';

export interface UseOnboarding {
  selection: SelectionInfo | null;
  preview: ImportPreview | null;
  createOutcome: CreateOutcome | null;
  importOutcome: ImportOutcome | null;
  error: string | null;
  busy: boolean;
  select(path: string, mode: SelectionMode): Promise<SelectionInfo | null>;
  runPreview(): Promise<ImportPreview | null>;
  runImport(): Promise<ImportOutcome | null>;
  runCreate(draft: WorkspaceDraft): Promise<CreateOutcome | null>;
}

export function useOnboarding(gateway: OnboardingGateway): UseOnboarding {
  const [selection, setSelection] = useState<SelectionInfo | null>(null);
  const [preview, setPreview] = useState<ImportPreview | null>(null);
  const [createOutcome, setCreateOutcome] = useState<CreateOutcome | null>(null);
  const [importOutcome, setImportOutcome] = useState<ImportOutcome | null>(null);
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
    async (path: string, mode: SelectionMode) => {
      const info = await run(() => gateway.select(path, mode));
      if (info) {
        // A fresh selection invalidates any result from a previous target.
        setSelection(info);
        setPreview(null);
        setCreateOutcome(null);
        setImportOutcome(null);
      }
      return info;
    },
    [gateway, run],
  );

  const runPreview = useCallback(async () => {
    const result = await run(() => gateway.preview());
    if (result) {
      setPreview(result);
    }
    return result;
  }, [gateway, run]);

  const runImport = useCallback(async () => {
    const result = await run(() => gateway.importWorkspace());
    if (result) {
      setImportOutcome(result);
    }
    return result;
  }, [gateway, run]);

  const runCreate = useCallback(
    async (draft: WorkspaceDraft) => {
      const result = await run(() => gateway.create(draft));
      if (result) {
        setCreateOutcome(result);
      }
      return result;
    },
    [gateway, run],
  );

  return {
    selection,
    preview,
    createOutcome,
    importOutcome,
    error,
    busy,
    select,
    runPreview,
    runImport,
    runCreate,
  };
}
