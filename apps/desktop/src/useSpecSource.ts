// Local specification source: resolve a Markdown path to a bounded preview and
// attach it to the flow. All daemon access goes through the typed IPC bridge.

import { useCallback, useEffect, useRef, useState } from 'react';
import { attachSpec, getAttachedSpec, resolveSpec } from './api/ipc';
import type { AttachedSpec, ResolvedSpec } from './api/types';

export type SpecPhase = 'idle' | 'loading' | 'resolved' | 'error';

export interface SpecSource {
  source: string;
  setSource: (value: string) => void;
  phase: SpecPhase;
  resolved: ResolvedSpec | null;
  /** True once the input has changed since the resolved preview was produced. */
  stale: boolean;
  error: string | null;
  attached: AttachedSpec | null;
  attachError: string | null;
  attaching: boolean;
  canResolve: boolean;
  canAttach: boolean;
  resolve: () => Promise<void>;
  attach: () => Promise<void>;
}

/**
 * State for the local specification source.
 *
 * `resolve` previews the current path. `attach` binds the resolved spec to the
 * flow under the given session, then re-reads the attachment to confirm it. The
 * current attachment is also read once the session opens, so an attachment made
 * earlier is visible on load. Editing the path after a resolve marks the preview
 * stale: attach is disabled and never sends the previous path.
 */
export function useSpecSource(sessionId: string | null): SpecSource {
  const [source, setSource] = useState('');
  const [phase, setPhase] = useState<SpecPhase>('idle');
  const [resolved, setResolved] = useState<ResolvedSpec | null>(null);
  // The input value that produced `resolved`; used to detect a stale preview.
  const [resolvedFor, setResolvedFor] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [attached, setAttached] = useState<AttachedSpec | null>(null);
  const [attachError, setAttachError] = useState<string | null>(null);
  const [attaching, setAttaching] = useState(false);

  // Ordering guard: each attachment read or mutation takes a sequence number at
  // the moment it starts. A result is applied only if its sequence is at least
  // the highest already applied, so a slow initial read cannot clobber a newer
  // attachment confirmed while it was in flight.
  const opSeq = useRef(0);
  const appliedSeq = useRef(0);
  const applyAttached = useCallback((seq: number, value: AttachedSpec | null) => {
    if (seq >= appliedSeq.current) {
      appliedSeq.current = seq;
      setAttached(value);
    }
  }, []);

  // Surface an attachment made before this view loaded, once a session exists.
  useEffect(() => {
    if (!sessionId) {
      return;
    }
    const seq = (opSeq.current += 1);
    let cancelled = false;
    getAttachedSpec()
      .then((view) => {
        if (!cancelled) {
          applyAttached(seq, view.attached);
        }
      })
      .catch(() => {
        // Best-effort: a missing attachment read must not block the view.
      });
    return () => {
      cancelled = true;
    };
  }, [sessionId, applyAttached]);

  const resolve = useCallback(async () => {
    setPhase('loading');
    setError(null);
    try {
      const spec = await resolveSpec(source);
      setResolved(spec);
      setResolvedFor(source);
      setPhase('resolved');
    } catch (reason) {
      setResolved(null);
      setResolvedFor(null);
      setError(String(reason));
      setPhase('error');
    }
  }, [source]);

  const stale = phase === 'resolved' && source !== resolvedFor;

  const attach = useCallback(async () => {
    if (!sessionId || !resolved || source !== resolvedFor) {
      return;
    }
    const seq = (opSeq.current += 1);
    setAttaching(true);
    setAttachError(null);
    try {
      const mutated = await attachSpec(sessionId, resolved.source);
      applyAttached(seq, mutated);
      try {
        const view = await getAttachedSpec();
        applyAttached(seq, view.attached);
      } catch (reason) {
        // The attachment succeeded; only the confirming read-back failed.
        setAttachError(`Attached, but the state read-back failed: ${String(reason)}`);
      }
    } catch (reason) {
      setAttachError(`Attachment failed: ${String(reason)}`);
    } finally {
      setAttaching(false);
    }
  }, [sessionId, resolved, source, resolvedFor, applyAttached]);

  return {
    source,
    setSource,
    phase,
    resolved,
    stale,
    error,
    attached,
    attachError,
    attaching,
    canResolve: source.trim() !== '' && phase !== 'loading',
    canAttach: phase === 'resolved' && !stale && sessionId !== null && !attaching,
    resolve,
    attach,
  };
}
