# a2a-daemon

The A2A Studio core daemon (`a2ad`): a loopback HTTP service that owns the flow
state machine, persists every transition to a durable journal, and streams
events to the desktop shell.

## Responsibilities

- **Service-owned state.** The flow state machine lives in `a2a-core::workflow`.
  The daemon is the only writer; the UI drives it through commands and observes
  state and events.
- **Durable, replayable history.** Every accepted transition is appended to a
  JSON-lines journal (`a2a-core::event_log`) before the in-memory state advances.
  State is rebuilt by replaying the journal at startup.
- **Loopback only.** The daemon binds a loopback address and refuses any other
  interface. The desktop shell reaches it through the client in
  [`src/client.rs`](src/client.rs); the WebView never opens a socket itself.

## HTTP API (`/api/v1`)

| Method & path            | Purpose                                                        |
| ------------------------ | -------------------------------------------------------------- |
| `GET  /health`           | Liveness and app metadata.                                     |
| `POST /session`          | Open a session; returns a token and the initial state snapshot.|
| `GET  /state`            | Current flow state and cursor.                                 |
| `GET  /events/since?cursor=N` | Confirmed events with `seq > N`, for bounded catch-up.    |
| `GET  /events?cursor=N`  | SSE stream: replay of `seq > N`, then live events.             |
| `POST /commands`         | Submit a command (requires the `X-A2A-Session` header).        |

Command outcomes: `200` with the committed event; `409` for an invalid
transition or a stopped flow; `422` for an unknown command; `503` when the
event could not be persisted (state is left untouched).

## State ordering guarantee

A command is applied in a fixed order: validate → **persist** → commit →
publish → respond. The event is durable before the in-memory transition
commits, so a failed append leaves state and cursor unchanged and the next
command starts from the last confirmed state. A partial append is rolled back
to the last confirmed byte boundary; a partial trailing line left by a crash is
truncated at startup, while corruption before the last complete line refuses to
start.

## Event continuity

A consumer subscribes to the SSE stream before reading the log, so no event
produced during replay is missed. Events carry a monotonic `seq` and the SSE
`id`, so a reconnection resumes from the last delivered seq (via `cursor` or
`Last-Event-ID`) with no gap and no duplicate.

## Configuration

Resolved once at startup (`src/config.rs`):

- `A2AD_ADDR` — loopback bind address (default `127.0.0.1:8787`).
- `A2AD_DATA_DIR` — journal directory; takes precedence over the registry.
- Otherwise the workspace registry (`a2a-core::config`) is **read and validated,
  never migrated**: the data directory is `<workspace.a2a>/daemon-state`. With
  no registry present, it falls back to `<cwd>/.a2ad-state`. A configuration
  path that is requested but unreadable fails startup.

## Build and test

```sh
# Backend only (no desktop toolchain required):
cargo test --workspace --exclude a2a-desktop
```

The desktop shell (`apps/desktop/src-tauri`) links WebKitGTK and is built and
tested as part of the full workspace in CI.
