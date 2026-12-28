// A single-resource live reader (A2A-US-014). It loads one resource, keeps the
// last-known value on failure, and exposes the shared liveness model. One read
// is in flight at a time: a tick during a read is skipped, and a late reply for
// a superseded key is dropped by a monotonic token. The periodic re-read catches
// a change the flow-event stream does not announce.
import { useCallback, useEffect, useRef, useState } from 'react';
import type { UnlistenFn } from '@tauri-apps/api/event';
import { onFlowEvent } from './ipc';
import { describeError } from './errors';
import { afterRead, initialLiveness, withFreshness, RUN_REFRESH_MS, type Liveness } from './live';

export interface LiveResource<T> {
  data: T | null;
  error: string | null;
  liveness: Liveness;
  refresh: () => Promise<void>;
}

// `key` identifies the current subject; a change resets the resource. `load` may
// change between renders without restarting the loop (the latest is always used).
export function useLiveResource<T>(key: string, load: () => Promise<T>): LiveResource<T> {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [liveness, setLiveness] = useState<Liveness>(initialLiveness);
  const token = useRef(0);
  const inFlight = useRef(false);
  const hasData = useRef(false);
  const loadRef = useRef(load);
  loadRef.current = load;

  const refresh = useCallback(async () => {
    if (inFlight.current) {
      return;
    }
    inFlight.current = true;
    const ticket = token.current;
    try {
      const next = await loadRef.current();
      if (ticket !== token.current) {
        return;
      }
      setData(next);
      hasData.current = true;
      setError(null);
      setLiveness((prev) => afterRead(prev, true, true, Date.now()));
    } catch (reason) {
      if (ticket !== token.current) {
        return;
      }
      if (!hasData.current) {
        setError(describeError(reason));
      }
      setLiveness((prev) => afterRead(prev, false, hasData.current, Date.now()));
    } finally {
      inFlight.current = false;
    }
  }, []);

  useEffect(() => {
    token.current += 1;
    hasData.current = false;
    setData(null);
    setError(null);
    setLiveness(initialLiveness());
    let cancelled = false;
    let unlisten: UnlistenFn | undefined;
    void refresh();
    const timer = setInterval(() => {
      setLiveness((prev) => withFreshness(prev, Date.now()));
      void refresh();
    }, RUN_REFRESH_MS);
    onFlowEvent(() => {
      void refresh();
    })
      .then((fn) => {
        if (cancelled) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
      clearInterval(timer);
      unlisten?.();
      token.current += 1;
    };
  }, [key, refresh]);

  return { data, error, liveness, refresh };
}
