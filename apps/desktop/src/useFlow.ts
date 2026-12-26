// Flow view hook with a gapless join to the daemon:
//   1. subscribe to flow-event first (buffer while joining),
//   2. open a session for the authoritative snapshot and cursor,
//   3. catch up events since that cursor,
//   4. flush the buffered live events, then stay live.
// Every event is applied at most once, keyed by its seq. A transient failure
// during the catch-up does not strand the view: the join resumes from the last
// confirmed cursor with bounded backoff, keeping buffered events until it does.

import { useCallback, useEffect, useRef, useState } from 'react';
import type { UnlistenFn } from '@tauri-apps/api/event';
import { eventsSince, getState, onFlowEvent, openSession, sendCommand } from './api/ipc';
import { describeError } from './api/errors';
import type { Command, FlowEvent, FlowState } from './api/types';

const RETRY_BASE_MS = 200;
const RETRY_MAX_MS = 2000;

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
    let listening = false;
    const buffer: FlowEvent[] = [];
    let joined = false;

    // A single join attempt: subscribe first (so no live event is missed), take
    // the snapshot once, then catch up to the live edge. Safe to retry; it
    // resumes from the last confirmed cursor. A failure to register the listener
    // (for example the Vite browser preview with no Tauri runtime) is raised
    // here so the retry loop surfaces the unavailability instead of leaving an
    // unhandled rejection.
    const joinOnce = async () => {
      if (!listening) {
        unlisten = await onFlowEvent((event) => {
          if (joined) {
            apply(event);
          } else {
            buffer.push(event);
          }
        });
        listening = true;
        if (cancelled) {
          unlisten?.();
          unlisten = undefined;
          return;
        }
      }
      if (!sessionRef.current) {
        const handshake = await openSession();
        sessionRef.current = handshake.session_id;
        if (handshake.cursor > cursorRef.current) {
          cursorRef.current = handshake.cursor;
          setView({ state: handshake.state, cursor: handshake.cursor });
        }
        // getState confirms the snapshot the handshake already carried.
        await getState();
      }
      // Catch up in bounded pages until the journal has nothing newer; apply
      // advances the cursor, so pages stay contiguous and never overlap. Stop
      // if a page fails to advance the cursor, so a misbehaving server cannot
      // spin this loop.
      for (;;) {
        const from = cursorRef.current;
        const page = await eventsSince(from);
        if (page.length === 0) {
          break;
        }
        for (const event of page) {
          apply(event);
        }
        if (cursorRef.current <= from) {
          break;
        }
      }
      // Go live first, then flush buffered events; dedup by seq covers overlap.
      joined = true;
      for (const event of buffer.splice(0)) {
        apply(event);
      }
    };

    const run = async () => {
      // Resume the join after a transient failure, from the last confirmed
      // cursor, with bounded backoff, until it succeeds or the hook unmounts.
      // The listener registration is part of the attempt, so its failure is
      // handled here and never escapes as an unhandled rejection.
      let delayMs = RETRY_BASE_MS;
      while (!cancelled && !joined) {
        try {
          await joinOnce();
          if (!cancelled) {
            setError(null);
          }
        } catch (reason) {
          if (cancelled) {
            break;
          }
          setError(describeError(reason));
          await new Promise((resolve) => setTimeout(resolve, delayMs));
          delayMs = Math.min(delayMs * 2, RETRY_MAX_MS);
        }
      }
    };

    void run();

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
        setError(describeError(reason));
      }
    },
    [apply],
  );

  return { state: view.state, cursor: view.cursor, error, submit };
}
