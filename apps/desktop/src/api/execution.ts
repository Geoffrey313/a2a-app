// Typed execution data layer: host registry, capacity, a bounded connection
// test, the durable session inventory and a redacted log read. All calls go
// through the command bridge so the Execution screen works inside the Tauri
// shell and in a development browser preview.

import { invoke } from './bridge';
import type { ExecSession, HostInput, HostPatch, HostView, SessionLogView } from './types';

export function listHosts(): Promise<HostView[]> {
  return invoke<HostView[]>('list_hosts');
}

export function getHost(id: string): Promise<HostView> {
  return invoke<HostView>('get_host', { id });
}

export function createHost(input: HostInput): Promise<HostView> {
  return invoke<HostView>('create_host', { input });
}

export function updateHost(id: string, patch: HostPatch): Promise<HostView> {
  return invoke<HostView>('update_host', { id, patch });
}

export function testHost(id: string): Promise<HostView> {
  return invoke<HostView>('test_host', { id });
}

export function hostSessions(id: string): Promise<ExecSession[]> {
  return invoke<ExecSession[]>('host_sessions', { id });
}

export function listSessions(): Promise<ExecSession[]> {
  return invoke<ExecSession[]>('list_sessions');
}

export function getSession(id: string): Promise<ExecSession> {
  return invoke<ExecSession>('get_session', { id });
}

// The read is fixed to the visible screen on the daemon side, so there is no
// line count to pass: no caller can request scrolling history.
export function sessionLogs(id: string): Promise<SessionLogView> {
  return invoke<SessionLogView>('session_logs', { id });
}
