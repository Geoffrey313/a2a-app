//! HTTP API: health, session handshake, state read, command submission, a
//! bounded events-since read and the live SSE event stream.

use std::collections::VecDeque;
use std::convert::Infallible;

use axum::body::Bytes;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use futures_util::stream;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use a2a_core::agents::{EngineProfile, RoleAssignments};
use a2a_core::templates::{self, TemplateBody, VersionedTemplate};
use a2a_core::workflow::{CommandError, Event};

use crate::agents_store::{ProfileInput, StoreError};
use crate::dto::{
    ApiError, CommandRequest, EngineProfileDto, EventsPage, ImportWorkflowRequest,
    NewVersionRequest, TestProfileRequest, ValidationOutcome, WorkflowBodyRequest, WorkflowDetail,
    WorkflowSummary, WorkflowVersionMeta,
};
use crate::state::{AppState, SubmitError};
use crate::templates_store::StoreError as TemplateStoreError;

const SESSION_HEADER: &str = "x-a2a-session";

/// Maximum events returned by one catch-up read or one SSE replay page. Reads
/// and the SSE replay are paged so neither memory nor a response grows with the
/// journal.
pub const EVENTS_PAGE_LIMIT: usize = 256;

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
        .route("/api/v1/engine-types", get(get_engine_types))
        .route("/api/v1/engines", get(get_engines).post(post_engine))
        .route("/api/v1/engines/{id}", patch(patch_engine))
        .route("/api/v1/engines/{id}/test", post(post_engine_test))
        .route("/api/v1/role-assignments", get(get_roles).put(put_roles))
        .route("/api/v1/workflows", get(get_workflows).post(post_workflow))
        .route("/api/v1/workflows/{id}", get(get_workflow))
        .route(
            "/api/v1/workflows/{id}/versions",
            get(get_workflow_versions).post(post_workflow_version),
        )
        .route(
            "/api/v1/workflows/{id}/validate",
            post(post_workflow_validate),
        )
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
    match app.events_since(q.cursor.unwrap_or(0), EVENTS_PAGE_LIMIT) {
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
    body: Result<Json<CommandRequest>, JsonRejection>,
) -> Response {
    // Keep the typed error contract even when the body is rejected before the
    // handler: a client always receives the ApiError DTO with a stable code.
    let req = match body {
        Ok(Json(req)) => req,
        Err(rejection) => {
            let (status, code) = match &rejection {
                JsonRejection::JsonDataError(_) => {
                    (StatusCode::UNPROCESSABLE_ENTITY, "unknown_command")
                }
                JsonRejection::JsonSyntaxError(_) => (StatusCode::BAD_REQUEST, "invalid_body"),
                JsonRejection::MissingJsonContentType(_) => {
                    (StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type")
                }
                _ => (StatusCode::BAD_REQUEST, "invalid_body"),
            };
            return error(status, code, &rejection.to_string());
        }
    };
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
) -> Response {
    let cursor = last_event_id(&headers).or(q.cursor).unwrap_or(0);
    // Subscribe before the first read so no event produced during replay is lost.
    let rx = app.subscribe();
    // A failed initial read is reported, never turned into a 200 that skips a
    // confirmed event.
    let first = match app.events_since(cursor, EVENTS_PAGE_LIMIT) {
        Ok(page) => page,
        Err(e) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "journal_read_failed",
                &e.to_string(),
            )
        }
    };
    let caught_up = first.len() < EVENTS_PAGE_LIMIT;
    let state = SseState {
        app,
        rx,
        replay: VecDeque::from(first),
        last_sent: cursor,
        caught_up,
    };
    Sse::new(stream::unfold(state, next_sse_event))
        .keep_alive(KeepAlive::default())
        .into_response()
}

struct SseState {
    app: AppState,
    rx: tokio::sync::broadcast::Receiver<Event>,
    replay: VecDeque<Event>,
    last_sent: u64,
    caught_up: bool,
}

/// Produce the next SSE event: drain the current replay page, page the journal
/// in bounded steps until caught up, then live events, deduped by seq. A read
/// error ends the stream so the client reconnects from the last delivered seq
/// rather than receiving a gap; a lag re-pages from the journal.
async fn next_sse_event(mut state: SseState) -> Option<(Result<SseEvent, Infallible>, SseState)> {
    loop {
        if let Some(event) = state.replay.pop_front() {
            if event.seq > state.last_sent {
                state.last_sent = event.seq;
                return Some((Ok(to_sse(&event)), state));
            }
            continue;
        }
        if !state.caught_up {
            match state.app.events_since(state.last_sent, EVENTS_PAGE_LIMIT) {
                Ok(page) if page.is_empty() => state.caught_up = true,
                Ok(page) => state.replay.extend(page),
                Err(_) => return None,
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
            // Re-page from the journal rather than skip the missed events.
            Err(RecvError::Lagged(_)) => {
                state.caught_up = false;
                state.replay.clear();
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

async fn get_engine_types(State(app): State<AppState>) -> Response {
    (StatusCode::OK, Json(app.agents().engine_types())).into_response()
}

async fn get_engines(State(app): State<AppState>) -> Response {
    let dtos: Vec<EngineProfileDto> = app.agents().profiles().into_iter().map(to_dto).collect();
    (StatusCode::OK, Json(dtos)).into_response()
}

async fn post_engine(
    State(app): State<AppState>,
    body: Result<Json<ProfileInput>, JsonRejection>,
) -> Response {
    let input = match json_or_error(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match app.agents().create_profile(input) {
        Ok(profile) => (StatusCode::OK, Json(to_dto(profile))).into_response(),
        Err(e) => store_error(e),
    }
}

async fn patch_engine(
    State(app): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<ProfileInput>, JsonRejection>,
) -> Response {
    let input = match json_or_error(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match app.agents().update_profile(&id, input) {
        Ok(profile) => (StatusCode::OK, Json(to_dto(profile))).into_response(),
        Err(e) => store_error(e),
    }
}

async fn post_engine_test(
    State(app): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    // A bare request with no body runs with default parameters. A body that is
    // present but malformed is a contract error, not a silent default.
    let req = if body.is_empty() {
        TestProfileRequest::default()
    } else {
        match serde_json::from_slice::<TestProfileRequest>(&body) {
            Ok(v) => v,
            Err(e) => {
                return error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_body",
                    &e.to_string(),
                );
            }
        }
    };
    match app.agents().test_profile(&id, req.simulate_license_invalid) {
        Ok(result) => (StatusCode::OK, Json(result)).into_response(),
        Err(e) => store_error(e),
    }
}

async fn get_roles(State(app): State<AppState>) -> Response {
    (StatusCode::OK, Json(app.agents().assignments())).into_response()
}

async fn put_roles(
    State(app): State<AppState>,
    body: Result<Json<RoleAssignments>, JsonRejection>,
) -> Response {
    let assignments = match json_or_error(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match app.agents().set_assignments(assignments) {
        Ok(stored) => (StatusCode::OK, Json(stored)).into_response(),
        Err(e) => store_error(e),
    }
}

/// Present only whether the credential variable is set, never its value.
fn to_dto(profile: EngineProfile) -> EngineProfileDto {
    let secret_present = profile
        .secret_env
        .as_ref()
        .map(|name| std::env::var_os(name).is_some())
        .unwrap_or(false);
    EngineProfileDto {
        profile,
        secret_present,
    }
}

/// Decode a JSON body, returning the typed ApiError response on rejection.
fn json_or_error<T: DeserializeOwned>(body: Result<Json<T>, JsonRejection>) -> Result<T, Response> {
    match body {
        Ok(Json(value)) => Ok(value),
        Err(rejection) => {
            let (status, code) = match &rejection {
                JsonRejection::JsonDataError(_) => {
                    (StatusCode::UNPROCESSABLE_ENTITY, "invalid_body")
                }
                JsonRejection::JsonSyntaxError(_) => (StatusCode::BAD_REQUEST, "invalid_body"),
                JsonRejection::MissingJsonContentType(_) => {
                    (StatusCode::UNSUPPORTED_MEDIA_TYPE, "unsupported_media_type")
                }
                _ => (StatusCode::BAD_REQUEST, "invalid_body"),
            };
            Err(error(status, code, &rejection.to_string()))
        }
    }
}

/// Map an agents-store failure to the typed HTTP error contract.
fn store_error(e: StoreError) -> Response {
    match e {
        StoreError::UnknownProfile => error(
            StatusCode::NOT_FOUND,
            "unknown_engine",
            "no engine profile has that id",
        ),
        StoreError::Invalid(err) => error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_engine",
            &err.to_string(),
        ),
        StoreError::UnknownEngineRef(id) => error(
            StatusCode::CONFLICT,
            "unknown_engine",
            &format!("assignment references unknown engine profile '{id}'"),
        ),
        StoreError::Io(err) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "persist_failed",
            &err.to_string(),
        ),
    }
}

async fn get_workflows(State(app): State<AppState>) -> Response {
    let summaries: Vec<WorkflowSummary> = app.templates().list().iter().map(to_summary).collect();
    (StatusCode::OK, Json(summaries)).into_response()
}

async fn post_workflow(
    State(app): State<AppState>,
    body: Result<Json<ImportWorkflowRequest>, JsonRejection>,
) -> Response {
    let req = match json_or_error(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let manifest = match templates::parse_manifest_yaml(&req.manifest_yaml) {
        Ok(m) => m,
        Err(e) => return error(StatusCode::BAD_REQUEST, "invalid_body", &e.to_string()),
    };
    let template_body = TemplateBody {
        manifest,
        files: req.files,
    };
    match app.templates().import(template_body) {
        Ok(template) => match to_detail(&template) {
            Ok(detail) => (StatusCode::OK, Json(detail)).into_response(),
            Err(r) => r,
        },
        Err(e) => template_store_error(e),
    }
}

async fn get_workflow(State(app): State<AppState>, Path(id): Path<String>) -> Response {
    match app.templates().get(&id) {
        Some(template) => match to_detail(&template) {
            Ok(detail) => (StatusCode::OK, Json(detail)).into_response(),
            Err(r) => r,
        },
        None => error(
            StatusCode::NOT_FOUND,
            "unknown_workflow",
            "no workflow template has that id",
        ),
    }
}

async fn get_workflow_versions(State(app): State<AppState>, Path(id): Path<String>) -> Response {
    match app.templates().get(&id) {
        Some(template) => {
            let versions: Vec<WorkflowVersionMeta> =
                template.versions.iter().map(to_version_meta).collect();
            (StatusCode::OK, Json(versions)).into_response()
        }
        None => error(
            StatusCode::NOT_FOUND,
            "unknown_workflow",
            "no workflow template has that id",
        ),
    }
}

async fn post_workflow_version(
    State(app): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<NewVersionRequest>, JsonRejection>,
) -> Response {
    let req = match json_or_error(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let template_body = TemplateBody {
        manifest: req.manifest,
        files: req.files,
    };
    match app
        .templates()
        .add_version(&id, template_body, req.base_revision)
    {
        Ok(template) => match to_detail(&template) {
            Ok(detail) => (StatusCode::OK, Json(detail)).into_response(),
            Err(r) => r,
        },
        Err(e) => template_store_error(e),
    }
}

async fn post_workflow_validate(
    State(app): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<WorkflowBodyRequest>, JsonRejection>,
) -> Response {
    let req = match json_or_error(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let template_body = TemplateBody {
        manifest: req.manifest,
        files: req.files,
    };
    match app.templates().validate_candidate(&id, &template_body) {
        Ok(Ok(())) => (
            StatusCode::OK,
            Json(ValidationOutcome {
                valid: true,
                message: None,
            }),
        )
            .into_response(),
        Ok(Err(e)) => (
            StatusCode::OK,
            Json(ValidationOutcome {
                valid: false,
                message: Some(e.to_string()),
            }),
        )
            .into_response(),
        Err(e) => template_store_error(e),
    }
}

/// Build the list summary of a template from its current version's manifest.
fn to_summary(template: &VersionedTemplate) -> WorkflowSummary {
    let current = template.current();
    let manifest = &current.body.manifest;
    WorkflowSummary {
        id: template.id.clone(),
        name: manifest.name.clone(),
        schema_version: manifest.version,
        revision: current.revision,
        review_mode: manifest.review_mode().to_string(),
        decomposition: manifest.decomposition().to_string(),
        roles: manifest.roles(),
        pipeline: templates::pipeline(manifest.review_mode(), manifest.decomposition()),
    }
}

fn to_version_meta(version: &templates::TemplateVersion) -> WorkflowVersionMeta {
    WorkflowVersionMeta {
        revision: version.revision,
        manifest_sha256: version.manifest_sha256.clone(),
        created_at_ms: version.created_at_ms,
    }
}

/// Build the detail view of a template's current version, including the
/// read-only YAML rendering and the derived pipeline and roles.
fn to_detail(template: &VersionedTemplate) -> Result<WorkflowDetail, Response> {
    let current = template.current();
    let manifest = &current.body.manifest;
    let manifest_yaml = templates::to_yaml(manifest).map_err(|e| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "render_failed",
            &e.to_string(),
        )
    })?;
    Ok(WorkflowDetail {
        id: template.id.clone(),
        revision: current.revision,
        manifest: manifest.clone(),
        manifest_yaml,
        files: current.body.files.clone(),
        review_mode: manifest.review_mode().to_string(),
        decomposition: manifest.decomposition().to_string(),
        roles: manifest.roles(),
        pipeline: templates::pipeline(manifest.review_mode(), manifest.decomposition()),
        versions: template.versions.iter().map(to_version_meta).collect(),
    })
}

/// Map a templates-store failure to the typed HTTP error contract.
fn template_store_error(e: TemplateStoreError) -> Response {
    match e {
        TemplateStoreError::UnknownTemplate => error(
            StatusCode::NOT_FOUND,
            "unknown_workflow",
            "no workflow template has that id",
        ),
        TemplateStoreError::Invalid(err) => error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_workflow",
            &err.to_string(),
        ),
        TemplateStoreError::RevisionConflict { expected, got } => error(
            StatusCode::CONFLICT,
            "revision_conflict",
            &format!("expected base revision {expected}, got {got}"),
        ),
        TemplateStoreError::Io(err) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "persist_failed",
            &err.to_string(),
        ),
    }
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
