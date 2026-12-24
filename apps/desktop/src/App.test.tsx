import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { FlowEvent } from './api/types';

type FlowListener = (event: { payload: FlowEvent }) => void;

const h = vi.hoisted(() => ({
  invoke: vi.fn(),
  unlisten: vi.fn(),
  listener: { current: null as FlowListener | null },
}));

vi.mock('@tauri-apps/api/core', () => ({
  invoke: h.invoke,
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: (...args: [string, FlowListener]) => {
    h.listener.current = args[1];
    return Promise.resolve(h.unlisten);
  },
}));

import App from './App';
import { APP_NAME } from './appInfo';

afterEach(() => {
  cleanup();
});

beforeEach(() => {
  h.listener.current = null;
  h.invoke.mockReset();
  h.invoke.mockImplementation((cmd: string) => {
    switch (cmd) {
      case 'open_session':
        return Promise.resolve({
          session_id: 's1',
          protocol_version: 1,
          state: 'idle',
          cursor: 0,
        });
      case 'get_state':
        return Promise.resolve({ state: 'idle', cursor: 0 });
      case 'events_since':
        return Promise.resolve([]);
      case 'send_command':
        return Promise.resolve({
          schema_version: 1,
          seq: 1,
          kind: 'started',
          state: 'running',
          at_ms: 0,
        });
      default:
        return Promise.reject(new Error(`unexpected command ${cmd}`));
    }
  });
});

describe('App', () => {
  it('renders the application name and the initial idle state', async () => {
    render(<App />);
    expect(screen.getByRole('heading', { name: APP_NAME })).toBeInTheDocument();
    await waitFor(() => expect(screen.getByTestId('flow-state')).toHaveTextContent('idle'));
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
  });

  it('submits a command and reflects the resulting state', async () => {
    render(<App />);
    const start = await screen.findByRole('button', { name: 'Start' });
    fireEvent.click(start);
    await waitFor(() => expect(screen.getByTestId('flow-state')).toHaveTextContent('running'));
    expect(h.invoke).toHaveBeenCalledWith('send_command', { sessionId: 's1', command: 'start' });
  });

  it('applies a relayed flow-event', async () => {
    render(<App />);
    await waitFor(() => expect(h.listener.current).not.toBeNull());
    // Wait for the join to finish so the live path is active.
    await waitFor(() => expect(h.invoke).toHaveBeenCalledWith('events_since', { cursor: 0 }));
    act(() => {
      h.listener.current?.({
        payload: { schema_version: 1, seq: 1, kind: 'started', state: 'running', at_ms: 0 },
      });
    });
    await waitFor(() => expect(screen.getByTestId('flow-state')).toHaveTextContent('running'));
  });
});
