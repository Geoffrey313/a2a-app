// Wire types shared with the daemon. Field names match the daemon's JSON
// (snake_case), so these interfaces deserialize its payloads directly.

export type FlowState = 'idle' | 'running' | 'paused' | 'stopped';
export type Command = 'start' | 'pause' | 'resume' | 'stop';
export type EventKind = 'started' | 'paused' | 'resumed' | 'stopped';

export interface FlowEvent {
  schema_version: number;
  seq: number;
  kind: EventKind;
  state: FlowState;
  at_ms: number;
}

export interface StateView {
  state: FlowState;
  cursor: number;
}

export interface SessionHandshake {
  session_id: string;
  protocol_version: number;
  state: FlowState;
  cursor: number;
}
