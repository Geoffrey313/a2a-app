// The typed IPC error shape shared by every Tauri command: the daemon's error
// code and message, or, for a transport/decode/timeout failure, a message
// alone. Both the flow hook and the projects gateway render rejections through
// describeError, so a structured server refusal never reaches the UI as
// "[object Object]".

export interface CommandError {
  kind?: string;
  code?: string;
  message?: string;
}

// The daemon error code of a rejection, when it carries one. Lets a caller act
// on a specific refusal (for example renewing a stale session) without parsing
// the rendered message.
export function errorCode(reason: unknown): string | null {
  if (reason && typeof reason === 'object') {
    const e = reason as CommandError;
    if (typeof e.code === 'string' && e.code.length > 0) {
      return e.code;
    }
  }
  return null;
}

// Render a rejection as a readable one-line message, keeping the daemon's error
// code when present so a server refusal (for example an invalid transition or
// an out-of-scope binding) stays legible.
export function describeError(reason: unknown): string {
  if (reason && typeof reason === 'object') {
    const e = reason as CommandError;
    if (typeof e.message === 'string' && e.message.length > 0) {
      return e.code ? `${e.code}: ${e.message}` : e.message;
    }
    if (typeof e.code === 'string') {
      return e.code;
    }
  }
  return String(reason);
}
