//! HTTP API: health, session handshake, state read, command submission, a
//! bounded events-since read and the live SSE event stream.

use std::collections::VecDeque;
use std::convert::Infallible;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{self, Stream};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use a2a_core::workflow::{CommandError, Event};

use crate::dto::{ApiError, CommandRequest, EventsPage};
use crate::state::{AppState, SubmitError};

const SESSION_HEADER: &str = "x-a2a-session";

#[derive(Serialize)]
struct Health {
    status: &'static str,
    app: &'static str,
    version: &'static str,
}

#[derive(Deserialize)]
struct CursorQuery {
    cursor: Option<u64>,
}

/// Build the HTTP router exposed by the daemon.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/v1/session", post(post_session))
        .route("/api/v1/state", get(get_state))
        .route("/api/v1/events/since", get(get_events_since))
        .route("/api/v1/events", get(get_events))
        .route("/api/v1/commands", post(post_commands))
        .with_state(state)
}

async fn health() -> Json<Health> {
    Json(Health {
        status: "ok",
        app: a2a_core::APP_NAME,
        version: a2a_core::version(),
    })
}

async fn post_session(State(app): State<AppState>) -> Response {
    (StatusCode::OK, Json(app.open_session())).into_response()
}

async fn get_state(State(app): State<AppState>) -> Response {
    (StatusCode::OK, Json(app.state_view())).into_response()
}

async fn get_events_since(State(app): State<AppState>, Query(q): Query<CursorQuery>) -> Response {
    match app.events_since(q.cursor.unwrap_or(0)) {
        Ok(events) => (StatusCode::OK, Json(EventsPage { events })).into_response(),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "journal_read_failed",
            &e.to_string(),
        ),
    }
}

async fn post_commands(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CommandRequest>,
) -> Response {
    let session_id = match session_from_headers(&headers) {
        Some(id) => id,
        None => {
            return error(
                StatusCode::BAD_REQUEST,
                "missing_session",
                "a valid X-A2A-Session header is required",
            )
        }
    };
    match app.submit(session_id, req.command) {
        Ok(event) => (StatusCode::OK, Json(event)).into_response(),
        Err(SubmitError::UnknownSession) => error(
            StatusCode::BAD_REQUEST,
            "unknown_session",
            "the session is not open",
        ),
        Err(SubmitError::Rejected(CommandError::InvalidTransition { .. })) => error(
            StatusCode::CONFLICT,
            "invalid_transition",
            "the command is not allowed in the current state",
        ),
        Err(SubmitError::Rejected(CommandError::Terminal)) => {
            error(StatusCode::CONFLICT, "terminal", "the flow is stopped")
        }
        Err(SubmitError::Persist(e)) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "persist_failed",
            &e.to_string(),
        ),
    }
}

async fn get_events(
    State(app): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<CursorQuery>,
) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let cursor = last_event_id(&headers).or(q.cursor).unwrap_or(0);
    // Subscribe before reading the log so no event produced during replay is lost.
    let rx = app.subscribe();
    let replay: VecDeque<Event> = app
        .load_events()
        .unwrap_or_default()
        .into_iter()
        .filter(|e| e.seq > cursor)
        .collect();
    let state = SseState {
        app,
        rx,
        replay,
        last_sent: cursor,
    };
    Sse::new(stream::unfold(state, next_sse_event)).keep_alive(KeepAlive::default())
}

struct SseState {
    app: AppState,
    rx: tokio::sync::broadcast::Receiver<Event>,
    replay: VecDeque<Event>,
    last_sent: u64,
}

/// Produce the next SSE event: drain the replay queue first, then live events,
/// never below the last sent seq. On lag, resync from the durable log.
async fn next_sse_event(mut state: SseState) -> Option<(Result<SseEvent, Infallible>, SseState)> {
    loop {
        if let Some(event) = state.replay.pop_front() {
            if event.seq > state.last_sent {
                state.last_sent = event.seq;
                return Some((Ok(to_sse(&event)), state));
            }
            continue;
        }
        match state.rx.recv().await {
            Ok(event) => {
                if event.seq > state.last_sent {
                    state.last_sent = event.seq;
                    return Some((Ok(to_sse(&event)), state));
                }
            }
            Err(RecvError::Lagged(_)) => {
                state.replay = state
                    .app
                    .load_events()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|e| e.seq > state.last_sent)
                    .collect();
            }
            Err(RecvError::Closed) => return None,
        }
    }
}

fn to_sse(event: &Event) -> SseEvent {
    SseEvent::default()
        .id(event.seq.to_string())
        .json_data(event)
        .expect("event serializes to JSON")
}

fn session_from_headers(headers: &HeaderMap) -> Option<Uuid> {
    headers
        .get(SESSION_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| Uuid::parse_str(s).ok())
}

fn last_event_id(headers: &HeaderMap) -> Option<u64> {
    headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok())
}

fn error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(ApiError {
            code: code.to_string(),
            message: message.to_string(),
        }),
    )
        .into_response()
}
