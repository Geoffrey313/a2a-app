//! Loopback client for the desktop channel.
//!
//! The Tauri shell is the only component that opens this connection to the
//! daemon; the WebView drives it through typed IPC. The same client is used by
//! the cross-boundary integration tests, so they exercise the real wire.

use std::time::Duration;

use a2a_core::agents::{EngineType, ProfileTest, RoleAssignments};
use a2a_core::workflow::{Command, Event};
use futures_util::StreamExt;
use reqwest::Client;

use crate::agents_store::ProfileInput;
use crate::dto::{
    ApiError, CommandRequest, EngineProfileDto, EventsPage, ImportWorkflowRequest,
    NewVersionRequest, SessionHandshake, StateView, TestProfileRequest, ValidationOutcome,
    WorkflowBodyRequest, WorkflowDetail, WorkflowSummary, WorkflowVersionMeta,
};

const RECONNECT_BACKOFF: Duration = Duration::from_millis(200);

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
