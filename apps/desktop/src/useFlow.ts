// Flow view hook with a gapless join to the daemon:
//   1. subscribe to flow-event first (buffer while joining),
//   2. open a session for the authoritative snapshot and cursor,
//   3. catch up events since that cursor,
//   4. flush the buffered live events, then stay live.
// Every event is applied at most once, keyed by its seq.

import { useCallback, useEffect, useRef, useState } from 'react';
import type { UnlistenFn } from '@tauri-apps/api/event';
import { eventsSince, getState, onFlowEvent, openSession, sendCommand } from './api/ipc';
import type { Command, FlowEvent, FlowState } from './api/types';

interface FlowView {
  state: FlowState;
  cursor: number;
}

export function useFlow() {
  const [view, setView] = useState<FlowView>({ state: 'idle', cursor: 0 });
  const [error, setError] = useState<string | null>(null);
  const sessionRef = useRef<string | null>(null);
  const cursorRef = useRef(0);

  const apply = useCallback((event: FlowEvent) => {
    if (event.seq <= cursorRef.current) {
      return;
    }
    cursorRef.current = event.seq;
    setView({ state: event.state, cursor: event.seq });
  }, []);

  useEffect(() => {
    let cancelled = false;
    let unlisten: UnlistenFn | undefined;
    const buffer: FlowEvent[] = [];
    let joined = false;

    const join = async () => {
      unlisten = await onFlowEvent((event) => {
        if (joined) {
          apply(event);
        } else {
          buffer.push(event);
        }
      });
      if (cancelled) {
        return;
      }
      const handshake = await openSession();
      sessionRef.current = handshake.session_id;
      cursorRef.current = handshake.cursor;
      setView({ state: handshake.state, cursor: handshake.cursor });
      // getState confirms the snapshot the handshake already carried.
      await getState();
      // Catch up in bounded pages until the journal has nothing newer; apply
      // advances the cursor, so pages stay contiguous and never overlap.
      for (;;) {
        const page = await eventsSince(cursorRef.current);
        if (page.length === 0) {
          break;
        }
        for (const event of page) {
          apply(event);
        }
      }
      for (const event of buffer) {
        apply(event);
      }
      joined = true;
    };

    join().catch((reason) => {
      if (!cancelled) {
        setError(String(reason));
      }
    });

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [apply]);

  const submit = useCallback(
    async (command: Command) => {
      const sessionId = sessionRef.current;
      if (!sessionId) {
        return;
      }
      try {
        apply(await sendCommand(sessionId, command));
      } catch (reason) {
        setError(String(reason));
      }
    },
    [apply],
  );

  return { state: view.state, cursor: view.cursor, error, submit };
}
