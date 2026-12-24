//! Typed wire contracts shared by the HTTP server and the loopback client.

use std::collections::BTreeMap;

use a2a_core::agents::EngineProfile;
use a2a_core::templates::{PipelineStage, WorkflowManifest};
use a2a_core::workflow::{Command, Event, FlowState};
use serde::{Deserialize, Serialize};

/// Version of the daemon API contract, returned at the handshake.
pub const PROTOCOL_VERSION: u32 = 1;

/// Response to opening a session: the token plus an initial state snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionHandshake {
    pub session_id: String,
    pub protocol_version: u32,
    pub state: FlowState,
    pub cursor: u64,
}

/// A read of the current flow state and cursor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateView {
    pub state: FlowState,
    pub cursor: u64,
}

/// A command submission body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandRequest {
    pub command: Command,
}

/// An ordered page of events with seq greater than a requested cursor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventsPage {
    pub events: Vec<Event>,
}

/// A typed error body with a stable code and a human-readable message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub code: String,
    pub message: String,
}

/// An engine profile as returned to the UI.
///
/// The profile carries the credential's environment-variable name, never its
/// value; `secret_present` reports only whether that variable is currently set.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineProfileDto {
    #[serde(flatten)]
    pub profile: EngineProfile,
    pub secret_present: bool,
}

/// The body of a profile test request. The license signal is simulated, so the
/// caller may ask for the invalid-license outcome explicitly.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TestProfileRequest {
    #[serde(default)]
    pub simulate_license_invalid: bool,
}

// --- Workflow templates ---

/// A workflow template in the list: identity, current revision and the facts
/// that drive the readable pipeline and role summary.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowSummary {
    pub id: String,
    pub name: String,
    pub schema_version: u32,
    pub revision: u32,
    pub review_mode: String,
    pub decomposition: String,
    pub roles: Vec<String>,
    pub pipeline: Vec<PipelineStage>,
}

/// Metadata of one immutable version, without its full body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowVersionMeta {
    pub revision: u32,
    pub manifest_sha256: String,
    pub created_at_ms: u64,
}

/// The current version of a template with its manifest, files and derivations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowDetail {
    pub id: String,
    pub revision: u32,
    pub manifest: WorkflowManifest,
    pub manifest_yaml: String,
    pub files: BTreeMap<String, String>,
    pub review_mode: String,
    pub decomposition: String,
    pub roles: Vec<String>,
    pub pipeline: Vec<PipelineStage>,
    pub versions: Vec<WorkflowVersionMeta>,
}

/// Import request: the real `workflow.yaml` text plus the referenced files.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportWorkflowRequest {
    pub manifest_yaml: String,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

/// A structured template body, used to validate or version an edited template.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowBodyRequest {
    pub manifest: WorkflowManifest,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

/// New-version request: the edited body plus the base revision it builds on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewVersionRequest {
    pub base_revision: u32,
    pub manifest: WorkflowManifest,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

/// The result of validating a candidate body: valid, or a reason message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationOutcome {
    pub valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}
