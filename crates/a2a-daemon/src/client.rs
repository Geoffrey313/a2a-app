//! Loopback client for the desktop channel.
//!
//! The Tauri shell is the only component that opens this connection to the
//! daemon; the WebView drives it through typed IPC. The same client is used by
//! the cross-boundary integration tests, so they exercise the real wire.

use std::time::Duration;

use std::collections::BTreeSet;

use a2a_core::agents::{EngineType, ProfileTest, Role, RoleAssignments};
use a2a_core::hosts::{HostInput, HostPatch};
use a2a_core::preferences::{Preferences, PreferencesPatch};
use a2a_core::projects::{
    LaunchIntent, Project, ProjectInput, ProjectPatch, Worktree, WorktreeInput, WorktreeOwner,
};
use a2a_core::sessions::Session as ExecSession;
use a2a_core::skills::SkillValidation;
use a2a_core::tickets::Ticket;
use a2a_core::workflow::{Command, Event};
use futures_util::StreamExt;
use reqwest::Client;

use crate::agents_store::ProfileInput;
use crate::dto::{
    ApiError, ArtifactReadView, AttachRequest, AttachedSpec, AttachedSpecView, CommandRequest,
    ConcludeOutcome, ConcludeRequest, ControlView, DiagnosticsReport, EngineProfileDto, EventsPage,
    FlowLaunchRequest, FlowRunView, HostView, ImportWorkflowRequest, LaunchOutcome,
    LifecycleActionView, LifecycleRequest, MultiAuditView, NewVersionRequest, OverviewView,
    PreflightView, RecoveryView, ResolvedSpec, ReviewCycleView, RunArtifactsView, RunEventsView,
    SessionHandshake, SessionLogView, SkillDetail, SkillSummary, SpecResolveRequest, StateView,
    TestProfileRequest, ValidationOutcome, WorkflowBodyRequest, WorkflowDetail, WorkflowSummary,
    WorkflowVersionMeta, WorkspaceExport, WorktreeRemoveRequest,
};
use crate::skills_store::{RolesInput, SkillInput};
use crate::tickets_store::{TicketInput, TicketPatch};

const RECONNECT_BACKOFF: Duration = Duration::from_millis(200);

/// A finite ceiling for a single run or overview read. The shared async client
/// has no default timeout; without this a daemon that accepts the connection
/// then stops responding would leave a read in flight forever, and the live
/// views skip a tick while a read is in flight, so no later tick or Refresh
/// could recover. It bounds one read attempt only, not the event stream.
const READ_TIMEOUT: Duration = Duration::from_secs(8);

/// The finite deadline applied to each periodic read, so a daemon that accepts
/// the connection but stops responding cannot pin a read in flight forever and
/// block the next tick. Tests shorten it through an override to avoid waiting
/// the production deadline; release builds always use the constant.
fn read_timeout() -> Duration {
    #[cfg(test)]
    if let Some(d) = test_read_timeout::get() {
        return d;
    }
    READ_TIMEOUT
}

/// A desktop-channel client failure.
#[derive(Debug)]
pub enum ClientError {
    Http(reqwest::Error),
    Decode(serde_json::Error),
    Api { status: u16, error: ApiError },
    Timeout,
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http(e) => write!(f, "transport error: {e}"),
            Self::Decode(e) => write!(f, "decode error: {e}"),
            Self::Api { status, error } => {
                write!(f, "api error {status} ({}): {}", error.code, error.message)
            }
            Self::Timeout => write!(f, "timed out waiting for events"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<reqwest::Error> for ClientError {
    fn from(e: reqwest::Error) -> Self {
        Self::Http(e)
    }
}

impl From<serde_json::Error> for ClientError {
    fn from(e: serde_json::Error) -> Self {
        Self::Decode(e)
    }
}

/// Open a session and return the handshake snapshot.
pub async fn open_session(client: &Client, base: &str) -> Result<SessionHandshake, ClientError> {
    let resp = client.post(format!("{base}/api/v1/session")).send().await?;
    decode_json(resp).await
}

/// Read the current state and cursor.
pub async fn get_state(client: &Client, base: &str) -> Result<StateView, ClientError> {
    let resp = client.get(format!("{base}/api/v1/state")).send().await?;
    decode_json(resp).await
}

/// Read the current application preferences.
pub async fn get_preferences(client: &Client, base: &str) -> Result<Preferences, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/preferences"))
        .send()
        .await?;
    decode_json(resp).await
}

/// Apply a partial update to the application preferences, under a session.
pub async fn update_preferences(
    client: &Client,
    base: &str,
    session_id: &str,
    patch: &PreferencesPatch,
) -> Result<Preferences, ClientError> {
    let resp = client
        .put(format!("{base}/api/v1/preferences"))
        .header("x-a2a-session", session_id)
        .json(patch)
        .send()
        .await?;
    decode_json(resp).await
}

/// Read the daemon diagnostic report.
pub async fn get_diagnostics(
    client: &Client,
    base: &str,
) -> Result<DiagnosticsReport, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/diagnostics"))
        .send()
        .await?;
    decode_json(resp).await
}

/// Read a portable workspace export.
pub async fn export_workspace(client: &Client, base: &str) -> Result<WorkspaceExport, ClientError> {
    let resp = client.get(format!("{base}/api/v1/export")).send().await?;
    decode_json(resp).await
}

/// Submit a command under an opened session.
pub async fn send_command(
    client: &Client,
    base: &str,
    session_id: &str,
    command: Command,
) -> Result<Event, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/commands"))
        .header("x-a2a-session", session_id)
        .json(&CommandRequest { command })
        .send()
        .await?;
    decode_json(resp).await
}

/// Resolve a local specification and return its bounded preview.
pub async fn resolve_spec(
    client: &Client,
    base: &str,
    source: &str,
) -> Result<ResolvedSpec, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/spec/resolve"))
        .json(&SpecResolveRequest {
            source: source.to_string(),
        })
        .send()
        .await?;
    decode_json(resp).await
}

/// Attach a resolved specification to the flow under an opened session.
pub async fn attach_spec(
    client: &Client,
    base: &str,
    session_id: &str,
    source: &str,
) -> Result<AttachedSpec, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/spec/attach"))
        .header("x-a2a-session", session_id)
        .json(&SpecResolveRequest {
            source: source.to_string(),
        })
        .send()
        .await?;
    decode_json(resp).await
}

/// Read the specification currently attached to the flow, if any.
pub async fn get_attached_spec(
    client: &Client,
    base: &str,
) -> Result<AttachedSpecView, ClientError> {
    let resp = client.get(format!("{base}/api/v1/spec")).send().await?;
    decode_json(resp).await
}

/// Confirmed events with seq greater than `cursor`.
pub async fn events_since(
    client: &Client,
    base: &str,
    cursor: u64,
) -> Result<Vec<Event>, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/events/since?cursor={cursor}"))
        .send()
        .await?;
    let page: EventsPage = decode_json(resp).await?;
    Ok(page.events)
}

/// List the engine catalog (example models, decision D1).
pub async fn list_engine_types(
    client: &Client,
    base: &str,
) -> Result<Vec<EngineType>, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/engine-types"))
        .send()
        .await?;
    decode_json(resp).await
}

/// List the stored engine profiles.
pub async fn list_engines(
    client: &Client,
    base: &str,
) -> Result<Vec<EngineProfileDto>, ClientError> {
    let resp = client.get(format!("{base}/api/v1/engines")).send().await?;
    decode_json(resp).await
}

/// Create an engine profile.
pub async fn create_engine(
    client: &Client,
    base: &str,
    input: &ProfileInput,
) -> Result<EngineProfileDto, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/engines"))
        .json(input)
        .send()
        .await?;
    decode_json(resp).await
}

/// Replace the mutable fields of an engine profile.
pub async fn update_engine(
    client: &Client,
    base: &str,
    id: &str,
    input: &ProfileInput,
) -> Result<EngineProfileDto, ClientError> {
    let resp = client
        .patch(format!("{base}/api/v1/engines/{id}"))
        .json(input)
        .send()
        .await?;
    decode_json(resp).await
}

/// Evaluate an engine profile offline.
pub async fn test_engine(
    client: &Client,
    base: &str,
    id: &str,
    simulate_license_invalid: bool,
) -> Result<ProfileTest, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/engines/{id}/test"))
        .json(&TestProfileRequest {
            simulate_license_invalid,
        })
        .send()
        .await?;
    decode_json(resp).await
}

/// Read the role assignments.
pub async fn get_role_assignments(
    client: &Client,
    base: &str,
) -> Result<RoleAssignments, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/role-assignments"))
        .send()
        .await?;
    decode_json(resp).await
}

/// Replace the role assignments.
pub async fn set_role_assignments(
    client: &Client,
    base: &str,
    assignments: &RoleAssignments,
) -> Result<RoleAssignments, ClientError> {
    let resp = client
        .put(format!("{base}/api/v1/role-assignments"))
        .json(assignments)
        .send()
        .await?;
    decode_json(resp).await
}

/// List the skills catalog (metadata only, no bodies).
pub async fn list_skills(client: &Client, base: &str) -> Result<Vec<SkillSummary>, ClientError> {
    let resp = client.get(format!("{base}/api/v1/skills")).send().await?;
    decode_json(resp).await
}

/// Read one skill's bounded detail, including its body.
pub async fn get_skill(client: &Client, base: &str, id: &str) -> Result<SkillDetail, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/skills/{id}"))
        .send()
        .await?;
    decode_json(resp).await
}

/// Import a skill.
pub async fn import_skill(
    client: &Client,
    base: &str,
    input: &SkillInput,
) -> Result<SkillSummary, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/skills"))
        .json(input)
        .send()
        .await?;
    decode_json(resp).await
}

/// List the workflow templates.
pub async fn list_workflows(
    client: &Client,
    base: &str,
) -> Result<Vec<WorkflowSummary>, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/workflows"))
        .send()
        .await?;
    decode_json(resp).await
}

/// Replace a skill's role bindings.
pub async fn set_skill_roles(
    client: &Client,
    base: &str,
    id: &str,
    roles: &BTreeSet<Role>,
) -> Result<SkillSummary, ClientError> {
    let resp = client
        .put(format!("{base}/api/v1/skills/{id}/roles"))
        .json(&RolesInput {
            roles: roles.clone(),
        })
        .send()
        .await?;
    decode_json(resp).await
}

/// Read one workflow template's current version.
pub async fn get_workflow(
    client: &Client,
    base: &str,
    id: &str,
) -> Result<WorkflowDetail, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/workflows/{id}"))
        .send()
        .await?;
    decode_json(resp).await
}

/// Verify a skill's presence and fingerprint.
pub async fn validate_skill(
    client: &Client,
    base: &str,
    id: &str,
) -> Result<SkillValidation, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/skills/{id}/validate"))
        .send()
        .await?;
    decode_json(resp).await
}

/// Import a workflow template from manifest YAML and its files.
pub async fn import_workflow(
    client: &Client,
    base: &str,
    req: &ImportWorkflowRequest,
) -> Result<WorkflowDetail, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/workflows"))
        .json(req)
        .send()
        .await?;
    decode_json(resp).await
}

/// List a template's immutable version history.
pub async fn list_workflow_versions(
    client: &Client,
    base: &str,
    id: &str,
) -> Result<Vec<WorkflowVersionMeta>, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/workflows/{id}/versions"))
        .send()
        .await?;
    decode_json(resp).await
}

/// Append a new immutable version to a template.
pub async fn add_workflow_version(
    client: &Client,
    base: &str,
    id: &str,
    req: &NewVersionRequest,
) -> Result<WorkflowDetail, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/workflows/{id}/versions"))
        .json(req)
        .send()
        .await?;
    decode_json(resp).await
}

/// Validate a candidate body for a template.
pub async fn validate_workflow(
    client: &Client,
    base: &str,
    id: &str,
    req: &WorkflowBodyRequest,
) -> Result<ValidationOutcome, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/workflows/{id}/validate"))
        .json(req)
        .send()
        .await?;
    decode_json(resp).await
}

/// Collect up to `count` events from the SSE stream opened at `cursor`, bounded
/// by `within`. Used by tests and by any bounded catch-up read.
pub async fn read_events(
    client: &Client,
    base: &str,
    cursor: u64,
    count: usize,
    within: Duration,
) -> Result<Vec<Event>, ClientError> {
    let work = async {
        let resp = client
            .get(format!("{base}/api/v1/events?cursor={cursor}"))
            .send()
            .await?
            .error_for_status()?;
        let mut stream = resp.bytes_stream();
        let mut decoder = SseDecoder::default();
        let mut out = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            for event in decoder.push(&chunk)? {
                out.push(event);
                if out.len() >= count {
                    return Ok(out);
                }
            }
        }
        Ok(out)
    };
    match tokio::time::timeout(within, work).await {
        Ok(result) => result,
        Err(_) => Err(ClientError::Timeout),
    }
}

/// Follow the event stream, reconnecting from the last delivered seq.
///
/// This is the native relay used by the desktop shell: it remembers the last
/// seq delivered to the consumer and reopens the stream from that cursor after
/// a bounded backoff, so a reconnection resumes without a gap or a duplicate.
pub async fn follow_events<F>(client: &Client, base: &str, mut cursor: u64, mut on_event: F)
where
    F: FnMut(Event),
{
    loop {
        if let Ok(resp) = client
            .get(format!("{base}/api/v1/events?cursor={cursor}"))
            .send()
            .await
            .and_then(|r| r.error_for_status())
        {
            let mut stream = resp.bytes_stream();
            let mut decoder = SseDecoder::default();
            while let Some(Ok(chunk)) = stream.next().await {
                let Ok(events) = decoder.push(&chunk) else {
                    break;
                };
                for event in events {
                    if event.seq > cursor {
                        cursor = event.seq;
                        on_event(event);
                    }
                }
            }
        }
        tokio::time::sleep(RECONNECT_BACKOFF).await;
    }
}

/// All projects.
pub async fn list_projects(client: &Client, base: &str) -> Result<Vec<Project>, ClientError> {
    let resp = client.get(format!("{base}/api/v1/projects")).send().await?;
    decode_json(resp).await
}

/// One project by id.
pub async fn get_project(client: &Client, base: &str, id: &str) -> Result<Project, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/projects/{id}"))
        .send()
        .await?;
    decode_json(resp).await
}

/// Create a project under an opened session.
pub async fn create_project(
    client: &Client,
    base: &str,
    session_id: &str,
    input: &ProjectInput,
) -> Result<Project, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/projects"))
        .header("x-a2a-session", session_id)
        .json(input)
        .send()
        .await?;
    decode_json(resp).await
}

/// Import an existing local repository as a project under an opened session.
pub async fn import_project(
    client: &Client,
    base: &str,
    session_id: &str,
    input: &ProjectInput,
) -> Result<Project, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/projects/import"))
        .header("x-a2a-session", session_id)
        .json(input)
        .send()
        .await?;
    decode_json(resp).await
}

/// Update a project under an opened session.
pub async fn update_project(
    client: &Client,
    base: &str,
    session_id: &str,
    id: &str,
    patch: &ProjectPatch,
) -> Result<Project, ClientError> {
    let resp = client
        .put(format!("{base}/api/v1/projects/{id}"))
        .header("x-a2a-session", session_id)
        .json(patch)
        .send()
        .await?;
    decode_json(resp).await
}

/// Delete a project under an opened session.
pub async fn delete_project(
    client: &Client,
    base: &str,
    session_id: &str,
    id: &str,
) -> Result<(), ClientError> {
    let resp = client
        .delete(format!("{base}/api/v1/projects/{id}"))
        .header("x-a2a-session", session_id)
        .send()
        .await?;
    decode_empty(resp).await
}

/// Validate a project without mutating.
pub async fn validate_project(client: &Client, base: &str, id: &str) -> Result<(), ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/projects/{id}/validate"))
        .send()
        .await?;
    decode_empty(resp).await
}

/// Validate and obtain the launch handoff for the New Flow entry.
pub async fn project_launch_intent(
    client: &Client,
    base: &str,
    id: &str,
) -> Result<LaunchIntent, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/projects/{id}/launch-intent"))
        .send()
        .await?;
    decode_json(resp).await
}

/// Attach a worktree to a flow or ticket under an opened session.
pub async fn add_worktree(
    client: &Client,
    base: &str,
    session_id: &str,
    id: &str,
    input: &WorktreeInput,
) -> Result<Worktree, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/projects/{id}/worktrees"))
        .header("x-a2a-session", session_id)
        .json(input)
        .send()
        .await?;
    decode_json(resp).await
}

/// Remove a worktree attached to the given owner under an opened session.
pub async fn remove_worktree(
    client: &Client,
    base: &str,
    session_id: &str,
    id: &str,
    name: &str,
    owner: &WorktreeOwner,
) -> Result<(), ClientError> {
    let resp = client
        .delete(format!("{base}/api/v1/projects/{id}/worktrees/{name}"))
        .header("x-a2a-session", session_id)
        .json(&WorktreeRemoveRequest {
            owner: owner.clone(),
        })
        .send()
        .await?;
    decode_empty(resp).await
}

/// Every ticket, or only those attached to one flow when `run_id` is given.
pub async fn list_tickets(
    client: &Client,
    base: &str,
    run_id: Option<&str>,
) -> Result<Vec<Ticket>, ClientError> {
    // Build the URL (and percent-encode the optional filter) through reqwest's
    // re-exported Url. The base is a validated loopback URL, so parsing the
    // static path cannot fail.
    let raw = format!("{base}/api/v1/tickets");
    let url = match run_id {
        Some(flow) => reqwest::Url::parse_with_params(&raw, &[("run_id", flow)]),
        None => reqwest::Url::parse(&raw),
    }
    .expect("a validated loopback base yields a valid tickets URL");
    let resp = client.get(url).send().await?;
    decode_json(resp).await
}

/// One ticket by id.
pub async fn get_ticket(client: &Client, base: &str, id: &str) -> Result<Ticket, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/tickets/{id}"))
        .send()
        .await?;
    decode_json(resp).await
}

/// Create a ticket.
pub async fn create_ticket(
    client: &Client,
    base: &str,
    input: &TicketInput,
) -> Result<Ticket, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/tickets"))
        .json(input)
        .send()
        .await?;
    decode_json(resp).await
}

/// Apply a patch to a ticket.
pub async fn update_ticket(
    client: &Client,
    base: &str,
    id: &str,
    patch: &TicketPatch,
) -> Result<Ticket, ClientError> {
    let resp = client
        .patch(format!("{base}/api/v1/tickets/{id}"))
        .json(patch)
        .send()
        .await?;
    decode_json(resp).await
}

/// Delete a ticket.
pub async fn delete_ticket(client: &Client, base: &str, id: &str) -> Result<(), ClientError> {
    let resp = client
        .delete(format!("{base}/api/v1/tickets/{id}"))
        .send()
        .await?;
    decode_empty(resp).await
}

// --- Execution hosts and sessions ---

/// List the execution hosts with their derived capacity.
pub async fn list_hosts(client: &Client, base: &str) -> Result<Vec<HostView>, ClientError> {
    let resp = client.get(format!("{base}/api/v1/hosts")).send().await?;
    decode_json(resp).await
}

/// Preflight a flow launch without any effect.
pub async fn flow_preflight(
    client: &Client,
    base: &str,
    request: &FlowLaunchRequest,
) -> Result<PreflightView, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/flow/preflight"))
        .json(request)
        .send()
        .await?;
    decode_json(resp).await
}

/// Dry run a flow launch: the preflight with no effect.
pub async fn flow_dry_run(
    client: &Client,
    base: &str,
    request: &FlowLaunchRequest,
) -> Result<PreflightView, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/flow/dry-run"))
        .json(request)
        .send()
        .await?;
    decode_json(resp).await
}

/// Launch a flow. The outcome carries the run when it launched, or the preflight
/// that refused it.
pub async fn flow_launch(
    client: &Client,
    base: &str,
    session_id: &str,
    request: &FlowLaunchRequest,
) -> Result<LaunchOutcome, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/flow/launch"))
        .header("x-a2a-session", session_id)
        .json(request)
        .send()
        .await?;
    // A refused launch is a 409 carrying the outcome, not an error body, so it
    // is decoded like a success. Other non-success statuses are errors.
    let status = resp.status();
    if status.is_success() || status == reqwest::StatusCode::CONFLICT {
        let bytes = resp.bytes().await?;
        return Ok(serde_json::from_slice(&bytes)?);
    }
    let bytes = resp.bytes().await?;
    let error = serde_json::from_slice::<ApiError>(&bytes).unwrap_or(ApiError {
        code: "unknown".to_string(),
        message: format!("status {status}"),
    });
    Err(ClientError::Api {
        status: status.as_u16(),
        error,
    })
}

/// List the launched flows for the Active Flows view.
/// List the launched flows. Active Flows polls this periodically, so it carries
/// the finite read deadline too: a daemon that accepts the connection then stops
/// responding must not pin the list read in flight and starve the next tick.
pub async fn list_flows(client: &Client, base: &str) -> Result<Vec<FlowRunView>, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/flows"))
        .timeout(read_timeout())
        .send()
        .await?;
    decode_json(resp).await
}

/// Bind an application flow to a canonical harness run directory.
pub async fn attach_run(
    client: &Client,
    base: &str,
    run_id: &str,
    request: &AttachRequest,
) -> Result<ReviewCycleView, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/flows/{run_id}/attach"))
        .json(request)
        .send()
        .await?;
    decode_json(resp).await
}

/// Apply a lifecycle control command (pause/resume/cancel) to a run under the
/// optimistic version. A refusal (stale version, invalid transition, resume
/// before reconciliation) comes back as a typed `ClientError::Api`.
pub async fn flow_lifecycle(
    client: &Client,
    base: &str,
    session_id: &str,
    run_id: &str,
    command: &str,
    request: &LifecycleRequest,
) -> Result<LifecycleActionView, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/flows/{run_id}/{command}"))
        .header("x-a2a-session", session_id)
        .json(request)
        .send()
        .await?;
    decode_json(resp).await
}

/// Read the current control contract for a run: the applicable action a
/// coordinator must honor, or `no_applicable_action`.
pub async fn flow_control(
    client: &Client,
    base: &str,
    run_id: &str,
) -> Result<ControlView, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/flows/{run_id}/control"))
        .send()
        .await?;
    decode_json(resp).await
}

/// Read the recovery view for a run: restored state, current action, run-scoped
/// sessions with inventory freshness and the settled verdict.
pub async fn flow_recovery(
    client: &Client,
    base: &str,
    run_id: &str,
) -> Result<RecoveryView, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/flows/{run_id}/recovery"))
        .send()
        .await?;
    decode_json(resp).await
}

/// The single review cycle of a run.
pub async fn flow_cycle(
    client: &Client,
    base: &str,
    run_id: &str,
) -> Result<ReviewCycleView, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/flows/{run_id}/cycle"))
        .timeout(read_timeout())
        .send()
        .await?;
    decode_json(resp).await
}

/// The multi-audit projection of a run.
pub async fn flow_audits(
    client: &Client,
    base: &str,
    run_id: &str,
) -> Result<MultiAuditView, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/flows/{run_id}/audits"))
        .send()
        .await?;
    decode_json(resp).await
}

pub async fn overview(client: &Client, base: &str) -> Result<OverviewView, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/overview"))
        .timeout(read_timeout())
        .send()
        .await?;
    decode_json(resp).await
}

pub async fn flow_events(
    client: &Client,
    base: &str,
    run_id: &str,
) -> Result<RunEventsView, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/flows/{run_id}/events"))
        .timeout(read_timeout())
        .send()
        .await?;
    decode_json(resp).await
}

pub async fn flow_artifacts(
    client: &Client,
    base: &str,
    run_id: &str,
) -> Result<RunArtifactsView, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/flows/{run_id}/artifacts"))
        .timeout(read_timeout())
        .send()
        .await?;
    decode_json(resp).await
}

pub async fn read_artifact(
    client: &Client,
    base: &str,
    run_id: &str,
    artifact_ref: &str,
) -> Result<ArtifactReadView, ClientError> {
    let resp = client
        .get(format!(
            "{base}/api/v1/flows/{run_id}/artifacts/read?ref={}",
            encode_query(artifact_ref)
        ))
        .timeout(read_timeout())
        .send()
        .await?;
    decode_json(resp).await
}

/// Percent-encode a query value, keeping only the unreserved set literal. Used
/// for the artifact reference so a `/` in a report path is carried intact.
fn encode_query(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Conclude a run, naming the authorized writeback target.
pub async fn conclude_flow(
    client: &Client,
    base: &str,
    run_id: &str,
    request: &ConcludeRequest,
) -> Result<ConcludeOutcome, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/flows/{run_id}/conclude"))
        .json(request)
        .send()
        .await?;
    decode_json(resp).await
}

/// One host by id.
pub async fn get_host(client: &Client, base: &str, id: &str) -> Result<HostView, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/hosts/{id}"))
        .send()
        .await?;
    decode_json(resp).await
}

/// Register a host.
pub async fn create_host(
    client: &Client,
    base: &str,
    input: &HostInput,
) -> Result<HostView, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/hosts"))
        .json(input)
        .send()
        .await?;
    decode_json(resp).await
}

/// Apply a partial update to a host's configuration.
pub async fn update_host(
    client: &Client,
    base: &str,
    id: &str,
    patch: &HostPatch,
) -> Result<HostView, ClientError> {
    let resp = client
        .patch(format!("{base}/api/v1/hosts/{id}"))
        .json(patch)
        .send()
        .await?;
    decode_json(resp).await
}

/// Test a host's execution service and return the updated view.
pub async fn test_host(client: &Client, base: &str, id: &str) -> Result<HostView, ClientError> {
    let resp = client
        .post(format!("{base}/api/v1/hosts/{id}/test"))
        .send()
        .await?;
    decode_json(resp).await
}

/// The sessions on a host, refreshed from a live inventory when available.
pub async fn host_sessions(
    client: &Client,
    base: &str,
    id: &str,
) -> Result<Vec<ExecSession>, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/hosts/{id}/sessions"))
        .send()
        .await?;
    decode_json(resp).await
}

/// Every session currently within scope, across all hosts.
pub async fn list_sessions(client: &Client, base: &str) -> Result<Vec<ExecSession>, ClientError> {
    let resp = client.get(format!("{base}/api/v1/sessions")).send().await?;
    decode_json(resp).await
}

/// One session by id, when its host still authorizes it.
pub async fn get_session(
    client: &Client,
    base: &str,
    id: &str,
) -> Result<ExecSession, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/sessions/{id}"))
        .send()
        .await?;
    decode_json(resp).await
}

/// A redacted read of a session's visible terminal screen.
pub async fn session_logs(
    client: &Client,
    base: &str,
    id: &str,
) -> Result<SessionLogView, ClientError> {
    let resp = client
        .get(format!("{base}/api/v1/sessions/{id}/logs"))
        .send()
        .await?;
    decode_json(resp).await
}

async fn decode_json<T: serde::de::DeserializeOwned>(
    resp: reqwest::Response,
) -> Result<T, ClientError> {
    let status = resp.status();
    if status.is_success() {
        let bytes = resp.bytes().await?;
        Ok(serde_json::from_slice(&bytes)?)
    } else {
        let bytes = resp.bytes().await?;
        let error = serde_json::from_slice::<ApiError>(&bytes).unwrap_or(ApiError {
            code: "unknown".to_string(),
            message: format!("status {status}"),
        });
        Err(ClientError::Api {
            status: status.as_u16(),
            error,
        })
    }
}

async fn decode_empty(resp: reqwest::Response) -> Result<(), ClientError> {
    let status = resp.status();
    if status.is_success() {
        return Ok(());
    }
    let bytes = resp.bytes().await?;
    let error = serde_json::from_slice::<ApiError>(&bytes).unwrap_or(ApiError {
        code: "unknown".to_string(),
        message: format!("status {status}"),
    });
    Err(ClientError::Api {
        status: status.as_u16(),
        error,
    })
}

/// Incremental decoder for the `data:` payloads of an SSE byte stream.
#[derive(Default)]
struct SseDecoder {
    buffer: String,
    data: String,
}

impl SseDecoder {
    /// Feed a chunk, returning any complete events it completed.
    fn push(&mut self, chunk: &[u8]) -> Result<Vec<Event>, ClientError> {
        self.buffer.push_str(&String::from_utf8_lossy(chunk));
        let mut events = Vec::new();
        while let Some(nl) = self.buffer.find('\n') {
            let line = self.buffer[..nl].trim_end_matches('\r').to_string();
            self.buffer.drain(..=nl);
            if line.is_empty() {
                if !self.data.is_empty() {
                    events.push(serde_json::from_str::<Event>(&self.data)?);
                    self.data.clear();
                }
            } else if let Some(rest) = line.strip_prefix("data:") {
                self.data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
            }
        }
        Ok(events)
    }
}

#[cfg(test)]
mod test_read_timeout {
    use std::cell::Cell;
    use std::time::Duration;

    thread_local! {
        static OVERRIDE: Cell<Option<Duration>> = const { Cell::new(None) };
    }

    pub(super) fn get() -> Option<Duration> {
        OVERRIDE.with(|c| c.get())
    }

    /// Sets a shorter read deadline for the current thread and restores it on
    /// drop, so a timeout test does not wait the production deadline and does
    /// not leak the override into other tests.
    pub(super) struct Guard;

    pub(super) fn set(d: Duration) -> Guard {
        OVERRIDE.with(|c| c.set(Some(d)));
        Guard
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            OVERRIDE.with(|c| c.set(None));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::time::Duration;

    // Accepts one connection and holds it open without ever writing a response,
    // modelling a daemon that accepts the socket then stops responding.
    fn spawn_stalled_server() -> (String, mpsc::Sender<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            if let Ok((stream, _)) = listener.accept() {
                held.push(stream); // keep the connection alive, never respond
            }
            let _ = stop_rx.recv(); // park until the test releases the server
            drop(held);
        });
        (format!("http://127.0.0.1:{port}"), stop_tx)
    }

    // Accepts one connection, reads the request headers, then returns a valid
    // bounded events response, modelling the run becoming reachable again.
    fn spawn_responsive_server(body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                read_request_head(&mut stream);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    fn read_request_head(stream: &mut TcpStream) {
        let mut buf = [0u8; 1024];
        let mut seen = Vec::new();
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => seen.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
        }
    }

    #[tokio::test]
    async fn periodic_read_times_out_then_recovers_when_the_run_responds() {
        let client = Client::new();

        // A stalled daemon must not pin the read in flight: the bounded deadline
        // ends it as an error well before the production deadline.
        let (stalled_base, stop) = spawn_stalled_server();
        let _guard = test_read_timeout::set(Duration::from_millis(250));
        let started = std::time::Instant::now();
        let stalled = flow_events(&client, &stalled_base, "run-1").await;
        assert!(stalled.is_err(), "a stalled read must surface an error");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the read must end on its own deadline, not hang"
        );
        let _ = stop.send(());

        // The very next attempt against a responding run succeeds, so a timeout
        // does not wedge the view.
        let body = r#"{"app_run_id":"run-1","attached":false,"events":[],"truncated":false}"#;
        let ok_base = spawn_responsive_server(body);
        let recovered = flow_events(&client, &ok_base, "run-1")
            .await
            .expect("a responding run must read successfully after a timeout");
        assert_eq!(recovered.app_run_id, "run-1");
        assert!(!recovered.attached);
    }

    #[tokio::test]
    async fn active_flows_list_read_times_out_then_recovers() {
        let client = Client::new();

        // The Active Flows list read is periodic too: a stalled daemon must not
        // pin it in flight past the deadline.
        let (stalled_base, stop) = spawn_stalled_server();
        let _guard = test_read_timeout::set(Duration::from_millis(250));
        let started = std::time::Instant::now();
        let stalled = list_flows(&client, &stalled_base).await;
        assert!(
            stalled.is_err(),
            "a stalled list read must surface an error"
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the list read must end on its own deadline, not hang"
        );
        let _ = stop.send(());

        // The next attempt against a responding daemon reads the list.
        let ok_base = spawn_responsive_server("[]");
        let flows = list_flows(&client, &ok_base)
            .await
            .expect("a responding daemon must list flows after a timeout");
        assert!(flows.is_empty());
    }
}
