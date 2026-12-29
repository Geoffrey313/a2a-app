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
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use futures_util::stream;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use a2a_core::agents::{EngineProfile, RoleAssignments};
use a2a_core::hosts::{HostInput, HostPatch};
use a2a_core::preferences::PreferencesPatch;
use a2a_core::projects::{ProjectError, ProjectInput, ProjectPatch, WorktreeInput};
use a2a_core::spec::{SpecError, DEFAULT_PREVIEW_BYTES, DEFAULT_PREVIEW_LINES};
use a2a_core::templates::{self, TemplateBody, VersionedTemplate};
use a2a_core::tickets::TicketError;
use a2a_core::workflow::{CommandError, Event};

use crate::agents_store::{ProfileInput, StoreError};
use crate::control_store::ControlCommand;
use crate::dto::{
    ApiError, AttachRequest, AttachedSpecView, CommandRequest, ConcludeRequest, EngineProfileDto,
    EventsPage, FlowLaunchRequest, ImportWorkflowRequest, LifecycleRequest, NewVersionRequest,
    ResolvedSpec, SkillDetail, SkillSummary, SpecResolveRequest, TestProfileRequest,
    ValidationOutcome, WorkflowBodyRequest, WorkflowDetail, WorkflowSummary, WorkflowVersionMeta,
    WorktreeRemoveRequest,
};
use crate::hosts_store::StoreError as HostStoreError;
use crate::preferences_store::StoreError as PreferencesStoreError;
use crate::skills_store::{RolesInput, SkillInput, StoreError as SkillStoreError};
use crate::state::{AppState, ExecError, FlowError, LifecycleError, ReviewError, SubmitError};
use crate::templates_store::StoreError as TemplateStoreError;
use crate::tickets_store::{StoreError as TicketStoreError, TicketInput, TicketPatch};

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

/// The artifact reference to open, named by the `ref` query parameter.
#[derive(Deserialize)]
struct ArtifactReadQuery {
    #[serde(rename = "ref")]
    reference: String,
}

/// Build the HTTP router exposed by the daemon.
pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/v1/session", post(post_session))
        .route("/api/v1/state", get(get_state))
        .route(
            "/api/v1/preferences",
            get(get_preferences).put(put_preferences),
        )
        .route("/api/v1/diagnostics", get(get_diagnostics))
        .route("/api/v1/export", get(get_export))
        .route("/api/v1/events/since", get(get_events_since))
        .route("/api/v1/events", get(get_events))
        .route("/api/v1/commands", post(post_commands))
        .route("/api/v1/engine-types", get(get_engine_types))
        .route("/api/v1/engines", get(get_engines).post(post_engine))
        .route("/api/v1/engines/{id}", patch(patch_engine))
        .route("/api/v1/engines/{id}/test", post(post_engine_test))
        .route("/api/v1/role-assignments", get(get_roles).put(put_roles))
        .route("/api/v1/spec/resolve", post(post_spec_resolve))
        .route("/api/v1/spec/attach", post(post_spec_attach))
        .route("/api/v1/spec", get(get_spec))
        .route("/api/v1/projects", get(list_projects).post(create_project))
        .route("/api/v1/projects/import", post(import_project))
        .route(
            "/api/v1/projects/{id}",
            get(get_project).put(update_project).delete(delete_project),
        )
        .route("/api/v1/projects/{id}/validate", post(validate_project))
        .route("/api/v1/projects/{id}/launch-intent", post(launch_intent))
        .route("/api/v1/projects/{id}/worktrees", post(add_worktree))
        .route(
            "/api/v1/projects/{id}/worktrees/{name}",
            delete(remove_worktree),
        )
        .route("/api/v1/skills", get(get_skills).post(post_skill))
        .route("/api/v1/skills/{id}", get(get_skill))
        .route("/api/v1/skills/{id}/validate", post(post_skill_validate))
        .route("/api/v1/skills/{id}/roles", put(put_skill_roles))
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
        .route("/api/v1/tickets", get(get_tickets).post(post_ticket))
        .route(
            "/api/v1/tickets/{id}",
            get(get_ticket).patch(patch_ticket).delete(delete_ticket),
        )
        .route("/api/v1/hosts", get(get_hosts).post(post_host))
        .route("/api/v1/hosts/{id}", get(get_host).patch(patch_host))
        .route("/api/v1/hosts/{id}/test", post(post_host_test))
        .route("/api/v1/hosts/{id}/sessions", get(get_host_sessions))
        .route("/api/v1/sessions", get(get_sessions))
        .route("/api/v1/sessions/{id}", get(get_session))
        .route("/api/v1/sessions/{id}/logs", get(get_session_logs))
        .route("/api/v1/flow/preflight", post(post_flow_preflight))
        .route("/api/v1/flow/dry-run", post(post_flow_dry_run))
        .route("/api/v1/flow/launch", post(post_flow_launch))
        .route("/api/v1/overview", get(get_overview))
        .route("/api/v1/flows", get(get_flows))
        .route("/api/v1/flows/{run_id}/attach", post(post_flow_attach))
        .route("/api/v1/flows/{run_id}/cycle", get(get_flow_cycle))
        .route("/api/v1/flows/{run_id}/audits", get(get_flow_audits))
        .route("/api/v1/flows/{run_id}/events", get(get_flow_events))
        .route("/api/v1/flows/{run_id}/artifacts", get(get_flow_artifacts))
        .route(
            "/api/v1/flows/{run_id}/artifacts/read",
            get(get_flow_artifact_read),
        )
        .route("/api/v1/flows/{run_id}/conclude", post(post_flow_conclude))
        .route("/api/v1/flows/{run_id}/pause", post(post_flow_pause))
        .route("/api/v1/flows/{run_id}/resume", post(post_flow_resume))
        .route("/api/v1/flows/{run_id}/cancel", post(post_flow_cancel))
        .route("/api/v1/flows/{run_id}/control", get(get_flow_control))
        .route("/api/v1/flows/{run_id}/recovery", get(get_flow_recovery))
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

async fn get_preferences(State(app): State<AppState>) -> Response {
    (StatusCode::OK, Json(app.preferences())).into_response()
}

async fn put_preferences(
    State(app): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<PreferencesPatch>, JsonRejection>,
) -> Response {
    if let Err(r) = require_session(&headers, &app) {
        return r;
    }
    let patch = match json_or_error(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match app.update_preferences(patch) {
        Ok(prefs) => (StatusCode::OK, Json(prefs)).into_response(),
        Err(PreferencesStoreError::Io(e)) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "persist_failed",
            &e.to_string(),
        ),
    }
}

// The diagnostic and export projections carry only generated identities, typed
// enums and numeric measurements, never a free-text field a caller could have
// typed a secret into. That allow-list is the no-secret guarantee: it is not
// re-filtered through the log-line secret redactor, which masks the generated
// UUID identities the export is keyed by and would corrupt the document.
async fn get_diagnostics(State(app): State<AppState>) -> Response {
    (StatusCode::OK, Json(app.diagnostics())).into_response()
}

async fn get_export(State(app): State<AppState>) -> Response {
    (StatusCode::OK, Json(app.export_workspace())).into_response()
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

async fn post_spec_resolve(
    State(app): State<AppState>,
    Json(req): Json<SpecResolveRequest>,
) -> Response {
    match app.resolve_document(req.source).await {
        Ok(document) => {
            let preview = document.preview(DEFAULT_PREVIEW_LINES, DEFAULT_PREVIEW_BYTES);
            let resolved = ResolvedSpec {
                id: document.id,
                title: preview.title.clone(),
                source: document.source,
                preview,
            };
            (StatusCode::OK, Json(resolved)).into_response()
        }
        Err(e) => spec_error(&e),
    }
}

async fn post_spec_attach(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SpecResolveRequest>,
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
    if !app.session_is_open(session_id) {
        return error(
            StatusCode::BAD_REQUEST,
            "unknown_session",
            "the session is not open",
        );
    }
    match app.attach_spec(req.source).await {
        Ok(attached) => (StatusCode::OK, Json(attached)).into_response(),
        Err(e) => spec_error(&e),
    }
}

async fn get_spec(State(app): State<AppState>) -> Response {
    (
        StatusCode::OK,
        Json(AttachedSpecView {
            attached: app.attached_spec(),
        }),
    )
        .into_response()
}

/// Map a specification failure to its HTTP status and stable error code.
fn spec_error(e: &SpecError) -> Response {
    let (status, code) = match e {
        SpecError::NotFound => (StatusCode::NOT_FOUND, "spec_not_found"),
        SpecError::NotMarkdown => (StatusCode::UNPROCESSABLE_ENTITY, "not_markdown"),
        SpecError::Empty => (StatusCode::UNPROCESSABLE_ENTITY, "spec_empty"),
        SpecError::Ambiguous => (StatusCode::CONFLICT, "ambiguous_source"),
        SpecError::TooLarge { .. } => (StatusCode::PAYLOAD_TOO_LARGE, "spec_too_large"),
        SpecError::NotRegularFile => (StatusCode::UNPROCESSABLE_ENTITY, "not_regular_file"),
        SpecError::Unreadable { .. } => (StatusCode::UNPROCESSABLE_ENTITY, "spec_unreadable"),
    };
    error(status, code, &e.to_string())
}

async fn list_projects(State(app): State<AppState>) -> Response {
    match blocking(move || app.list_projects()).await {
        Ok(list) => (StatusCode::OK, Json(list)).into_response(),
        Err(resp) => resp,
    }
}

async fn get_project(State(app): State<AppState>, Path(id): Path<String>) -> Response {
    match blocking(move || app.get_project(&id)).await {
        Ok(Ok(project)) => (StatusCode::OK, Json(project)).into_response(),
        Ok(Err(e)) => project_error(e),
        Err(resp) => resp,
    }
}

async fn create_project(
    State(app): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<ProjectInput>, JsonRejection>,
) -> Response {
    if let Err(resp) = require_session(&headers, &app) {
        return resp;
    }
    let input = match parse_body(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match blocking(move || app.create_project(input)).await {
        Ok(Ok(project)) => (StatusCode::CREATED, Json(project)).into_response(),
        Ok(Err(e)) => project_error(e),
        Err(resp) => resp,
    }
}

async fn import_project(
    State(app): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<ProjectInput>, JsonRejection>,
) -> Response {
    if let Err(resp) = require_session(&headers, &app) {
        return resp;
    }
    let input = match parse_body(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match blocking(move || app.import_project(input)).await {
        Ok(Ok(project)) => (StatusCode::CREATED, Json(project)).into_response(),
        Ok(Err(e)) => project_error(e),
        Err(resp) => resp,
    }
}

async fn update_project(
    State(app): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<ProjectPatch>, JsonRejection>,
) -> Response {
    if let Err(resp) = require_session(&headers, &app) {
        return resp;
    }
    let patch = match parse_body(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match blocking(move || app.update_project(&id, patch)).await {
        Ok(Ok(project)) => (StatusCode::OK, Json(project)).into_response(),
        Ok(Err(e)) => project_error(e),
        Err(resp) => resp,
    }
}

async fn delete_project(
    State(app): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = require_session(&headers, &app) {
        return resp;
    }
    match blocking(move || app.delete_project(&id)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(e)) => project_error(e),
        Err(resp) => resp,
    }
}

async fn validate_project(State(app): State<AppState>, Path(id): Path<String>) -> Response {
    match blocking(move || app.validate_project(&id)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(e)) => project_error(e),
        Err(resp) => resp,
    }
}

async fn launch_intent(State(app): State<AppState>, Path(id): Path<String>) -> Response {
    match blocking(move || app.project_launch_intent(&id)).await {
        Ok(Ok(intent)) => (StatusCode::OK, Json(intent)).into_response(),
        Ok(Err(e)) => project_error(e),
        Err(resp) => resp,
    }
}

async fn add_worktree(
    State(app): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Result<Json<WorktreeInput>, JsonRejection>,
) -> Response {
    if let Err(resp) = require_session(&headers, &app) {
        return resp;
    }
    let input = match parse_body(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match blocking(move || app.add_worktree(&id, input)).await {
        Ok(Ok(worktree)) => (StatusCode::CREATED, Json(worktree)).into_response(),
        Ok(Err(e)) => project_error(e),
        Err(resp) => resp,
    }
}

async fn remove_worktree(
    State(app): State<AppState>,
    Path((id, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<WorktreeRemoveRequest>, JsonRejection>,
) -> Response {
    if let Err(resp) = require_session(&headers, &app) {
        return resp;
    }
    let req = match parse_body(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match blocking(move || app.remove_worktree(&id, &name, &req.owner)).await {
        Ok(Ok(())) => StatusCode::NO_CONTENT.into_response(),
        Ok(Err(e)) => project_error(e),
        Err(resp) => resp,
    }
}

/// Run a blocking project operation off the async workers. The registry guards
/// Git I/O behind a mutex; holding it on a Tokio worker would stall unrelated
/// requests, so every project call is dispatched to the blocking pool.
async fn blocking<T, F>(f: F) -> Result<T, Response>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f).await.map_err(|_| {
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "project_worker_failed",
            "the project operation did not complete",
        )
    })
}

/// Require a valid open session for a project mutation.
fn require_session(headers: &HeaderMap, app: &AppState) -> Result<Uuid, Response> {
    match session_from_headers(headers) {
        None => Err(error(
            StatusCode::BAD_REQUEST,
            "missing_session",
            "a valid X-A2A-Session header is required",
        )),
        Some(id) if app.has_session(id) => Ok(id),
        Some(_) => Err(error(
            StatusCode::BAD_REQUEST,
            "unknown_session",
            "the session is not open",
        )),
    }
}

/// Decode a JSON body, keeping the typed error contract on a malformed body.
fn parse_body<T: DeserializeOwned>(body: Result<Json<T>, JsonRejection>) -> Result<T, Response> {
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

/// Map a project-domain error to a typed HTTP response.
fn project_error(e: ProjectError) -> Response {
    let message = e.to_string();
    let (status, code) = match e {
        ProjectError::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
        ProjectError::WorktreeNotFound(_) => (StatusCode::NOT_FOUND, "worktree_not_found"),
        ProjectError::NameEmpty => (StatusCode::UNPROCESSABLE_ENTITY, "name_empty"),
        ProjectError::RepositoryNotFound(_) => {
            (StatusCode::UNPROCESSABLE_ENTITY, "repository_not_found")
        }
        ProjectError::NotAGitRepository(_) => {
            (StatusCode::UNPROCESSABLE_ENTITY, "not_a_git_repository")
        }
        ProjectError::BaseBranchMissing { .. } => {
            (StatusCode::UNPROCESSABLE_ENTITY, "base_branch_missing")
        }
        ProjectError::ProviderOutOfScope { .. } => {
            (StatusCode::UNPROCESSABLE_ENTITY, "provider_out_of_scope")
        }
        ProjectError::PathOutsideHostScope(_) => (StatusCode::FORBIDDEN, "host_scope_denied"),
        ProjectError::WorktreeOwnerMismatch { .. } => {
            (StatusCode::FORBIDDEN, "worktree_owner_mismatch")
        }
        ProjectError::WorktreeExists(_) => (StatusCode::CONFLICT, "worktree_exists"),
        ProjectError::WorktreeForeign(_) => (StatusCode::CONFLICT, "worktree_foreign"),
        ProjectError::WorktreeModified { .. } => (StatusCode::CONFLICT, "worktree_modified"),
        ProjectError::WorktreeUncertain { .. } => (StatusCode::CONFLICT, "worktree_uncertain"),
        ProjectError::ProjectHasActiveWorktrees(_) => {
            (StatusCode::CONFLICT, "project_has_worktrees")
        }
        ProjectError::RepositoryLockedByWorktrees => (StatusCode::CONFLICT, "repository_locked"),
        ProjectError::Git(_) => (StatusCode::INTERNAL_SERVER_ERROR, "git_error"),
        ProjectError::Store(_) => (StatusCode::SERVICE_UNAVAILABLE, "persist_failed"),
    };
    error(status, code, &message)
}

async fn post_flow_preflight(
    State(app): State<AppState>,
    body: Result<Json<FlowLaunchRequest>, JsonRejection>,
) -> Response {
    let req = match json_or_error(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match app.preflight_flow(req).await {
        Ok(view) => (StatusCode::OK, Json(view)).into_response(),
        Err(e) => flow_error(e),
    }
}

async fn post_flow_dry_run(
    State(app): State<AppState>,
    body: Result<Json<FlowLaunchRequest>, JsonRejection>,
) -> Response {
    // A dry run is the preflight with no effect, so it runs exactly the same
    // read-only evaluation.
    let req = match json_or_error(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match app.preflight_flow(req).await {
        Ok(view) => (StatusCode::OK, Json(view)).into_response(),
        Err(e) => flow_error(e),
    }
}

async fn post_flow_launch(
    State(app): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<FlowLaunchRequest>, JsonRejection>,
) -> Response {
    if let Err(resp) = require_session(&headers, &app) {
        return resp;
    }
    let req = match json_or_error(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match app.launch_flow(req).await {
        // A launch that proceeds returns 200 with the run. A launch refused by
        // preflight, a confirmation conflict or occupancy returns 409 carrying
        // the same outcome, so a client can read the failures. Only a
        // persistence or engine fault is a different error status.
        Ok(outcome) if outcome.launched => (StatusCode::OK, Json(outcome)).into_response(),
        Ok(outcome) => (StatusCode::CONFLICT, Json(outcome)).into_response(),
        Err(e) => flow_error(e),
    }
}

async fn get_flows(State(app): State<AppState>) -> Response {
    (StatusCode::OK, Json(app.list_flows())).into_response()
}

async fn post_flow_attach(
    State(app): State<AppState>,
    Path(run_id): Path<String>,
    body: Result<Json<AttachRequest>, JsonRejection>,
) -> Response {
    let req = match parse_body(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match blocking(move || app.attach_run(&run_id, &req.run_directory)).await {
        Ok(Ok(view)) => (StatusCode::OK, Json(view)).into_response(),
        Ok(Err(e)) => review_error(e),
        Err(resp) => resp,
    }
}

async fn get_flow_cycle(State(app): State<AppState>, Path(run_id): Path<String>) -> Response {
    match blocking(move || app.flow_cycle(&run_id)).await {
        Ok(Ok(view)) => (StatusCode::OK, Json(view)).into_response(),
        Ok(Err(e)) => review_error(e),
        Err(resp) => resp,
    }
}

async fn get_flow_audits(State(app): State<AppState>, Path(run_id): Path<String>) -> Response {
    match blocking(move || app.flow_audits(&run_id)).await {
        Ok(Ok(view)) => (StatusCode::OK, Json(view)).into_response(),
        Ok(Err(e)) => review_error(e),
        Err(resp) => resp,
    }
}

async fn get_overview(State(app): State<AppState>) -> Response {
    // Reads attached runs' canonical status off the async workers; it never
    // resolves Git on this frequent path.
    match blocking(move || app.overview()).await {
        Ok(view) => (StatusCode::OK, Json(view)).into_response(),
        Err(resp) => resp,
    }
}

async fn get_flow_events(State(app): State<AppState>, Path(run_id): Path<String>) -> Response {
    match blocking(move || app.flow_events(&run_id)).await {
        Ok(Ok(view)) => (StatusCode::OK, Json(view)).into_response(),
        Ok(Err(e)) => review_error(e),
        Err(resp) => resp,
    }
}

async fn get_flow_artifacts(State(app): State<AppState>, Path(run_id): Path<String>) -> Response {
    match blocking(move || app.flow_artifacts(&run_id)).await {
        Ok(Ok(view)) => (StatusCode::OK, Json(view)).into_response(),
        Ok(Err(e)) => review_error(e),
        Err(resp) => resp,
    }
}

async fn get_flow_artifact_read(
    State(app): State<AppState>,
    Path(run_id): Path<String>,
    Query(q): Query<ArtifactReadQuery>,
) -> Response {
    match blocking(move || app.read_artifact(&run_id, &q.reference)).await {
        Ok(Ok(view)) => (StatusCode::OK, Json(view)).into_response(),
        Ok(Err(e)) => review_error(e),
        Err(resp) => resp,
    }
}

async fn post_flow_conclude(
    State(app): State<AppState>,
    Path(run_id): Path<String>,
    body: Result<Json<ConcludeRequest>, JsonRejection>,
) -> Response {
    let req = match parse_body(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    match blocking(move || app.conclude_flow(&run_id, &req.target)).await {
        Ok(Ok(outcome)) => (StatusCode::OK, Json(outcome)).into_response(),
        Ok(Err(e)) => review_error(e),
        Err(resp) => resp,
    }
}

async fn post_flow_pause(
    State(app): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    body: Result<Json<LifecycleRequest>, JsonRejection>,
) -> Response {
    lifecycle_command(app, headers, run_id, body, ControlCommand::Pause).await
}

async fn post_flow_resume(
    State(app): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    body: Result<Json<LifecycleRequest>, JsonRejection>,
) -> Response {
    lifecycle_command(app, headers, run_id, body, ControlCommand::Resume).await
}

async fn post_flow_cancel(
    State(app): State<AppState>,
    headers: HeaderMap,
    Path(run_id): Path<String>,
    body: Result<Json<LifecycleRequest>, JsonRejection>,
) -> Response {
    lifecycle_command(app, headers, run_id, body, ControlCommand::Cancel).await
}

/// Shared body of the three lifecycle control routes: parse the body, require a
/// valid session (X-A2A-Session), then apply the command run-scoped under the
/// optimistic version. The command itself is fixed by the route.
async fn lifecycle_command(
    app: AppState,
    headers: HeaderMap,
    run_id: String,
    body: Result<Json<LifecycleRequest>, JsonRejection>,
    command: ControlCommand,
) -> Response {
    let req = match parse_body(body) {
        Ok(v) => v,
        Err(resp) => return resp,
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
    match app
        .apply_lifecycle(
            session_id,
            &run_id,
            command,
            req.expected_version,
            req.reason,
        )
        .await
    {
        Ok(view) => (StatusCode::OK, Json(view)).into_response(),
        Err(e) => lifecycle_error(e),
    }
}

async fn get_flow_recovery(State(app): State<AppState>, Path(run_id): Path<String>) -> Response {
    match app.recovery_view(&run_id).await {
        Ok(view) => (StatusCode::OK, Json(view)).into_response(),
        Err(e) => review_error(e),
    }
}

async fn get_flow_control(State(app): State<AppState>, Path(run_id): Path<String>) -> Response {
    // Reading the contract is the point where the daemon observes the
    // coordinator's receipts and confirms matching actions; both the
    // reconciliation and the read are read-only on the canonical journal.
    match blocking(move || {
        app.reconcile_control_receipts(&run_id);
        app.current_control(&run_id)
    })
    .await
    {
        // A journal that could not be read to completion is an explicit retry
        // signal to the consumer, never a stale 200 that implies "no control".
        Ok(view) if view.indeterminate => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "control_read_incomplete",
            "the control journal could not be read to completion; retry",
        ),
        Ok(view) => (StatusCode::OK, Json(view)).into_response(),
        Err(resp) => resp,
    }
}

fn lifecycle_error(e: LifecycleError) -> Response {
    match e {
        LifecycleError::UnknownSession => error(
            StatusCode::BAD_REQUEST,
            "unknown_session",
            "the session is not open",
        ),
        LifecycleError::UnknownRun => error(StatusCode::NOT_FOUND, "unknown_run", "no such run"),
        LifecycleError::Stale { expected } => error(
            StatusCode::CONFLICT,
            "stale",
            &format!("the run has advanced; its current version is {expected}"),
        ),
        LifecycleError::ReconciliationIncomplete => error(
            StatusCode::CONFLICT,
            "reconciliation_incomplete",
            "resume requires a complete reconciliation of the run",
        ),
        LifecycleError::Rejected(CommandError::InvalidTransition { .. }) => error(
            StatusCode::CONFLICT,
            "invalid_transition",
            "the command is not allowed in the current state",
        ),
        LifecycleError::Rejected(CommandError::Terminal) => {
            error(StatusCode::CONFLICT, "terminal", "the flow is stopped")
        }
        LifecycleError::Persist => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "persist_failed",
            "the control action could not be persisted",
        ),
        LifecycleError::PersistIo(err) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "persist_failed",
            &err.to_string(),
        ),
    }
}

fn review_error(e: ReviewError) -> Response {
    match e {
        ReviewError::UnknownRun => error(StatusCode::NOT_FOUND, "unknown_run", "no such run"),
        ReviewError::NotAttached => error(
            StatusCode::CONFLICT,
            "not_attached",
            "the flow is not attached to a canonical run",
        ),
        ReviewError::UnsupportedTopology => error(
            StatusCode::CONFLICT,
            "unsupported_topology",
            "the single review cycle is only available for single/us runs",
        ),
        ReviewError::AttachMismatch(m) => {
            error(StatusCode::UNPROCESSABLE_ENTITY, "attach_mismatch", &m)
        }
        ReviewError::PathNotAllowed => error(
            StatusCode::FORBIDDEN,
            "path_not_allowed",
            "the run directory is outside the authorized root",
        ),
        ReviewError::Canonical(m) => {
            error(StatusCode::UNPROCESSABLE_ENTITY, "invalid_artifact", &m)
        }
        ReviewError::CannotConclude(blocks) => {
            let codes = blocks
                .iter()
                .map(|b| b.code())
                .collect::<Vec<_>>()
                .join(", ");
            error(StatusCode::CONFLICT, "cannot_conclude", &codes)
        }
        ReviewError::WritebackUnauthorized => error(
            StatusCode::FORBIDDEN,
            "writeback_target_unauthorized",
            "the named target is not the run's authorized writeback target",
        ),
        ReviewError::WritebackPending => error(
            StatusCode::CONFLICT,
            "writeback_pending",
            "the required writeback has not produced a verified result yet",
        ),
        ReviewError::WritebackFailed => error(
            StatusCode::CONFLICT,
            "writeback_failed",
            "the canonical writeback result is a failure or inconsistent with the policy",
        ),
        ReviewError::Persist(err) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "persist_failed",
            &err.to_string(),
        ),
    }
}

fn flow_error(e: FlowError) -> Response {
    match e {
        FlowError::Persist(err) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "persist_failed",
            &err.to_string(),
        ),
        FlowError::Rejected(_) => error(
            StatusCode::CONFLICT,
            "invalid_transition",
            "the flow cannot start in its current state",
        ),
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

async fn get_skills(State(app): State<AppState>) -> Response {
    let dtos: Vec<SkillSummary> = app
        .skills()
        .skills()
        .iter()
        .map(SkillSummary::from)
        .collect();
    (StatusCode::OK, Json(dtos)).into_response()
}

async fn post_skill(
    State(app): State<AppState>,
    body: Result<Json<SkillInput>, JsonRejection>,
) -> Response {
    let input = match json_or_error(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match app.skills().import_skill(input) {
        Ok(skill) => (StatusCode::OK, Json(SkillSummary::from(&skill))).into_response(),
        Err(e) => skill_store_error(e),
    }
}

async fn get_skill(State(app): State<AppState>, Path(id): Path<String>) -> Response {
    match app.skills().get(&id) {
        Some(skill) => (StatusCode::OK, Json(SkillDetail::from(&skill))).into_response(),
        None => error(
            StatusCode::NOT_FOUND,
            "unknown_skill",
            "no skill has that id",
        ),
    }
}

async fn post_skill_validate(State(app): State<AppState>, Path(id): Path<String>) -> Response {
    match app.skills().validate_skill(&id) {
        Ok(result) => (StatusCode::OK, Json(result)).into_response(),
        Err(e) => skill_store_error(e),
    }
}

async fn put_skill_roles(
    State(app): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<RolesInput>, JsonRejection>,
) -> Response {
    let input = match json_or_error(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match app.skills().set_roles(&id, input.roles) {
        Ok(skill) => (StatusCode::OK, Json(SkillSummary::from(&skill))).into_response(),
        Err(e) => skill_store_error(e),
    }
}

/// Map a skills-store failure to the typed HTTP error contract.
fn skill_store_error(e: SkillStoreError) -> Response {
    match e {
        SkillStoreError::UnknownSkill => error(
            StatusCode::NOT_FOUND,
            "unknown_skill",
            "no skill has that id",
        ),
        SkillStoreError::Invalid(err) => error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_skill",
            &err.to_string(),
        ),
        SkillStoreError::Io(err) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "persist_failed",
            &err.to_string(),
        ),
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

/// Optional filter for the ticket list: restrict to one flow by its identity.
#[derive(Deserialize)]
struct TicketsQuery {
    run_id: Option<String>,
}

async fn get_tickets(State(app): State<AppState>, Query(q): Query<TicketsQuery>) -> Response {
    let tickets = app.list_tickets(q.run_id.as_deref());
    (StatusCode::OK, Json(tickets)).into_response()
}

async fn post_ticket(
    State(app): State<AppState>,
    body: Result<Json<TicketInput>, JsonRejection>,
) -> Response {
    let input = match json_or_error(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match app.create_ticket(input) {
        Ok(ticket) => (StatusCode::OK, Json(ticket)).into_response(),
        Err(e) => ticket_store_error(e),
    }
}

async fn get_ticket(State(app): State<AppState>, Path(id): Path<String>) -> Response {
    match app.get_ticket(&id) {
        Some(ticket) => (StatusCode::OK, Json(ticket)).into_response(),
        None => error(
            StatusCode::NOT_FOUND,
            "unknown_ticket",
            "no ticket has that id",
        ),
    }
}

async fn patch_ticket(
    State(app): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<TicketPatch>, JsonRejection>,
) -> Response {
    let patch = match json_or_error(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match app.update_ticket(&id, patch) {
        Ok(ticket) => (StatusCode::OK, Json(ticket)).into_response(),
        Err(e) => ticket_store_error(e),
    }
}

async fn delete_ticket(State(app): State<AppState>, Path(id): Path<String>) -> Response {
    match app.delete_ticket(&id) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => ticket_store_error(e),
    }
}

/// Map a tickets-store failure to the typed HTTP error contract. A cycle or an
/// unknown dependency is a conflict in the submitted graph; other invalid
/// fields are unprocessable; a still-referenced delete is a conflict.
fn ticket_store_error(e: TicketStoreError) -> Response {
    match e {
        TicketStoreError::UnknownTicket => error(
            StatusCode::NOT_FOUND,
            "unknown_ticket",
            "no ticket has that id",
        ),
        TicketStoreError::Invalid(err) => {
            let (status, code) = match err {
                TicketError::DependencyCycle { .. } => (StatusCode::CONFLICT, "dependency_cycle"),
                TicketError::UnknownDependency { .. } => {
                    (StatusCode::CONFLICT, "unknown_dependency")
                }
                _ => (StatusCode::UNPROCESSABLE_ENTITY, "invalid_ticket"),
            };
            error(status, code, &err.to_string())
        }
        TicketStoreError::Referenced { by } => error(
            StatusCode::CONFLICT,
            "ticket_referenced",
            &format!("ticket is still a dependency of '{by}'"),
        ),
        TicketStoreError::UnknownFlow { flow } => error(
            StatusCode::CONFLICT,
            "unknown_flow",
            &format!("no flow has the id '{flow}'"),
        ),
        TicketStoreError::Io(err) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "persist_failed",
            &err.to_string(),
        ),
    }
}

// --- Execution hosts and sessions ---

async fn get_hosts(State(app): State<AppState>) -> Response {
    (StatusCode::OK, Json(app.list_host_views())).into_response()
}

async fn get_host(State(app): State<AppState>, Path(id): Path<String>) -> Response {
    match app.get_host_view(&id) {
        Some(view) => (StatusCode::OK, Json(view)).into_response(),
        None => error(StatusCode::NOT_FOUND, "unknown_host", "no host has that id"),
    }
}

async fn post_host(
    State(app): State<AppState>,
    body: Result<Json<HostInput>, JsonRejection>,
) -> Response {
    let input = match json_or_error(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match app.create_host(input) {
        Ok(view) => (StatusCode::CREATED, Json(view)).into_response(),
        Err(e) => host_store_error(e),
    }
}

async fn patch_host(
    State(app): State<AppState>,
    Path(id): Path<String>,
    body: Result<Json<HostPatch>, JsonRejection>,
) -> Response {
    let patch = match json_or_error(body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    match app.update_host(&id, patch) {
        Ok(view) => (StatusCode::OK, Json(view)).into_response(),
        Err(e) => host_store_error(e),
    }
}

async fn post_host_test(State(app): State<AppState>, Path(id): Path<String>) -> Response {
    match app.test_host(&id).await {
        Ok(view) => (StatusCode::OK, Json(view)).into_response(),
        Err(e) => exec_error(e),
    }
}

async fn get_host_sessions(State(app): State<AppState>, Path(id): Path<String>) -> Response {
    match app.host_sessions(&id).await {
        Ok(sessions) => (StatusCode::OK, Json(sessions)).into_response(),
        Err(e) => exec_error(e),
    }
}

async fn get_sessions(State(app): State<AppState>) -> Response {
    (StatusCode::OK, Json(app.list_sessions())).into_response()
}

async fn get_session(State(app): State<AppState>, Path(id): Path<String>) -> Response {
    match app.get_session(&id) {
        Ok(session) => (StatusCode::OK, Json(session)).into_response(),
        Err(e) => exec_error(e),
    }
}

async fn get_session_logs(State(app): State<AppState>, Path(id): Path<String>) -> Response {
    match app.session_logs(&id).await {
        Ok(view) => (StatusCode::OK, Json(view)).into_response(),
        Err(e) => exec_error(e),
    }
}

/// Map a hosts-store failure to the typed HTTP error contract.
fn host_store_error(e: HostStoreError) -> Response {
    match e {
        HostStoreError::UnknownHost => {
            error(StatusCode::NOT_FOUND, "unknown_host", "no host has that id")
        }
        HostStoreError::Invalid(err) => error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_host",
            &err.to_string(),
        ),
        HostStoreError::Io(err) => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "persist_failed",
            &err.to_string(),
        ),
    }
}

/// Map an execution orchestration failure to the typed HTTP error contract.
fn exec_error(e: ExecError) -> Response {
    match e {
        ExecError::UnknownHost => {
            error(StatusCode::NOT_FOUND, "unknown_host", "no host has that id")
        }
        ExecError::UnknownSession => error(
            StatusCode::NOT_FOUND,
            "unknown_session",
            "no session has that id",
        ),
        ExecError::OutOfScope => error(
            StatusCode::FORBIDDEN,
            "out_of_scope",
            "the terminal is outside the host's A2A scope",
        ),
        ExecError::LogsUnsupported => error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "logs_unsupported",
            "this host's executor has no log transport",
        ),
        ExecError::CoreUnavailable(msg) => {
            error(StatusCode::SERVICE_UNAVAILABLE, "core_unavailable", &msg)
        }
        ExecError::ProbeUnavailable => error(
            StatusCode::SERVICE_UNAVAILABLE,
            "probe_unavailable",
            "the host could not be tested right now; the last known state is kept, please retry",
        ),
        ExecError::Persist(err) => error(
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
