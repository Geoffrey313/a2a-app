// Typed IPC bridge to the desktop shell. The WebView talks only to these
// commands and the flow-event stream; it never opens a socket itself.

import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type { Command, FlowEvent, SessionHandshake, StateView } from './types';

export function openSession(): Promise<SessionHandshake> {
  return invoke<SessionHandshake>('open_session');
}

export function getState(): Promise<StateView> {
  return invoke<StateView>('get_state');
}

export function sendCommand(sessionId: string, command: Command): Promise<FlowEvent> {
  return invoke<FlowEvent>('send_command', { sessionId, command });
}

export function eventsSince(cursor: number): Promise<FlowEvent[]> {
  return invoke<FlowEvent[]>('events_since', { cursor });
}

export function onFlowEvent(handler: (event: FlowEvent) => void): Promise<UnlistenFn> {
  return listen<FlowEvent>('flow-event', (event) => handler(event.payload));
}
