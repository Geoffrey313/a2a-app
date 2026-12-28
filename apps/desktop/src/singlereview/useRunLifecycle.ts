// Run lifecycle hook (A2A-US-015): read a run's recovery view and control
// contract, and drive pause/resume/cancel as durable, versioned intents. The
// optimistic version a command carries is the cursor the recovery read last
// reported, so a command never races a state the UI has not seen. Every refusal
// (stale version, invalid transition, resume before reconciliation) surfaces as
// a described action error, never as a thrown value. The daemon records and
// publishes the intent; honoring it on an attached run's next unit is the
// coordinator's job, so this hook reports state and never claims the harness
// stopped.
import { useCallback, useEffect, useRef, useState } from 'react';
import { openSession } from '../api/ipc';
import { flowControl, flowLifecycle, flowRecovery } from '../api/review';
import { describeError, errorCode } from '../api/errors';
import type { ControlCommand, ControlView, RecoveryView } from '../api/types';

// Refusals that mean the command's context went stale under the open card: the
// daemon session was dropped (a restart) or the optimistic version moved. D4
// handling renews the context and reloads the version before the next action,
// and never replays the mutation on its own.
const SESSION_STALE_CODES = new Set(['unknown_session', 'missing_session']);
const VERSION_STALE_CODES = new Set(['stale']);

export interface RunLifecycle {
  recovery: RecoveryView | null;
  control: ControlView | null;
  loadError: string | null;
  actionError: string | null;
  busy: boolean;
  reload: () => Promise<void>;
  pause: () => Promise<void>;
  resume: () => Promise<void>;
  cancel: (reason?: string) => Promise<void>;
}

export function useRunLifecycle(runId: string): RunLifecycle {
  const [recovery, setRecovery] = useState<RecoveryView | null>(null);
  const [control, setControl] = useState<ControlView | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // A monotonic token identifies the run request in flight, so a late reply for
  // a previous run can never overwrite the selected run's state.
  const token = useRef(0);
  // One session for this hook's mutations, opened lazily and reused.
  const session = useRef<string | null>(null);

  const ensureSession = useCallback(async (): Promise<string> => {
    if (session.current) return session.current;
    const handshake = await openSession();
    session.current = handshake.session_id;
    return handshake.session_id;
  }, []);

  const reload = useCallback(async () => {
    const ticket = (token.current += 1);
    setRecovery(null);
    setControl(null);
    setLoadError(null);
    setActionError(null);
    if (runId === '') {
      return;
    }
    setBusy(true);
    try {
      const [nextRecovery, nextControl] = await Promise.all([
        flowRecovery(runId),
        flowControl(runId),
      ]);
      if (ticket !== token.current) return;
      setRecovery(nextRecovery);
      setControl(nextControl);
    } catch (reason) {
      if (ticket !== token.current) return;
      setLoadError(describeError(reason));
    } finally {
      if (ticket === token.current) setBusy(false);
    }
  }, [runId]);

  useEffect(() => {
    void reload();
  }, [reload]);

  const run = useCallback(
    async (command: ControlCommand, reason?: string) => {
      // Act only for the run whose recovery view is currently shown, using the
      // version it reported: a stale cursor is refused by the daemon.
      const current = recovery;
      if (!current || current.run_id !== runId) {
        setActionError('The run is not loaded yet.');
        return;
      }
      const ticket = token.current;
      setBusy(true);
      setActionError(null);
      try {
        const sessionId = await ensureSession();
        await flowLifecycle(sessionId, runId, command, current.cursor, reason ?? null);
        const [nextRecovery, nextControl] = await Promise.all([
          flowRecovery(runId),
          flowControl(runId),
        ]);
        if (ticket !== token.current) return;
        setRecovery(nextRecovery);
        setControl(nextControl);
      } catch (reason) {
        if (ticket !== token.current) return;
        setActionError(describeError(reason));
        // D4: after a restart (the daemon rejects the open session) or a version
        // that moved under the card, renew the context and reload the recovery
        // view so the next operator action uses a fresh session and version. The
        // mutation itself is never replayed automatically.
        const code = errorCode(reason);
        if (code && SESSION_STALE_CODES.has(code)) {
          session.current = null;
        }
        if (code && (SESSION_STALE_CODES.has(code) || VERSION_STALE_CODES.has(code))) {
          // The context is stale: the current recovery view (its cursor above
          // all) must not be reused. Invalidate it first, so a refresh that
          // fails leaves no stale version a next action could submit at. Only a
          // successful read restores a usable context. The mutation is never
          // replayed automatically.
          let refreshed: readonly [RecoveryView | null, ControlView | null] | null = null;
          try {
            refreshed = await Promise.all([flowRecovery(runId), flowControl(runId)]);
          } catch {
            refreshed = null;
          }
          if (ticket !== token.current) return;
          if (refreshed && refreshed[0]) {
            setRecovery(refreshed[0]);
            setControl(refreshed[1]);
          } else {
            setRecovery(null);
            setControl(null);
            setLoadError(
              'The run context is stale and could not be refreshed. Reload before acting again.',
            );
          }
        }
      } finally {
        if (ticket === token.current) setBusy(false);
      }
    },
    [runId, recovery, ensureSession],
  );

  const pause = useCallback(() => run('pause'), [run]);
  const resume = useCallback(() => run('resume'), [run]);
  const cancel = useCallback((reason?: string) => run('cancel', reason), [run]);

  return { recovery, control, loadError, actionError, busy, reload, pause, resume, cancel };
}
