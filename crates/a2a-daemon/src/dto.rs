//! Typed wire contracts shared by the HTTP server and the loopback client.

use std::collections::BTreeMap;

use a2a_core::agents::{EngineKind, EngineProfile, Role};
use a2a_core::flow_launch::{Decomposition, Failure, ResolvedSource, ReviewMode};
use a2a_core::hosts::Host;
use a2a_core::projects::WorktreeOwner;
use a2a_core::skills::{Skill, SkillProvenance, ValidationStatus};
use a2a_core::spec::SpecPreview;
use a2a_core::templates::{PipelineStage, WorkflowManifest};
use a2a_core::workflow::{Command, Event, FlowState};
use serde::{Deserialize, Serialize};

use a2a_core::sessions::Session as SessionView;

use crate::control_store::{ControlCommand, ControlStatus};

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
    /// Stable identity of the flow a ticket can be attached to and listed by.
    pub flow_id: String,
}

/// Body of a lifecycle control route (pause/resume/cancel). `expected_version`
/// is the optimistic-lock cursor the UI last saw; `reason` is an optional
/// cancellation motive (ignored by pause/resume).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LifecycleRequest {
    pub expected_version: u64,
    #[serde(default)]
    pub reason: Option<String>,
}

/// The accepted-then-reconciled result of a lifecycle control action.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LifecycleActionView {
    pub action_id: String,
    pub status: ControlStatus,
    /// The committed sequence that makes the action applicable (cursor N+1).
    pub applicable_at_cursor: u64,
    pub state: FlowState,
    pub cursor: u64,
}

/// The current applicable control action for a run, as a consumer reads it.
/// `action` is absent (`no_applicable_action`) when the run is not attached,
/// its identity no longer revalidates, or no committed action is live.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlView {
    pub run_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ControlActionView>,
    /// True when there is no applicable action to honor.
    pub no_applicable_action: bool,
    /// True when the journal could not be read to completion, so the current
    /// action cannot be decided. Distinct from `no_applicable_action`: the
    /// consumer must retry rather than read this as "no control". No action is
    /// ever published from a partial read.
    #[serde(default, skip_serializing_if = "is_false")]
    pub indeterminate: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The applicable action a consumer must honor, with the committed version that
/// makes it applicable and confirmable.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlActionView {
    pub action_id: String,
    pub command: ControlCommand,
    pub applicable_at_cursor: u64,
    pub status: ControlStatus,
}

/// How fresh the session inventory behind a recovery read is. Derived from the
/// outcome of that read's own inventory call, never from re-reading shared host
/// health a concurrent inventory may have advanced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InventoryOutcome {
    /// The host answered a live inventory in this call.
    Observed,
    /// The host was unreachable; the last known sessions were served from cache.
    ServedFromCache,
    /// The host speaks no inventory transport the daemon can read.
    NoTransport,
}

/// How the run's pending demand correlates to its journal, a phase evidence the
/// recovery verdict integrates. `None` is a legitimate "nothing pending";
/// `Correlated` ties a recorded pending request to a journal envelope of this
/// run; `Uncorrelated` is a recorded pending id with no matching envelope, which
/// recovery must not read as settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PendingDemand {
    None,
    Correlated,
    Uncorrelated,
}

/// Whether a run's recovery is settled enough to resume.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryResult {
    /// State, identity and a live inventory agree; a resume may proceed.
    Complete,
    /// Recoverable but not yet settled (for example a stale inventory); the
    /// resume condition says what is awaited.
    Incomplete,
    /// Recovery cannot be verified (no transport, or the attached identity no
    /// longer matches); the result is reported, never guessed.
    Unverifiable,
}

/// The cancellation history restored from the journal: the motive the operator
/// gave and the phase the run was in just before it stopped. Lets the card show
/// why a run was cancelled and what state it left, after a restart.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CancellationView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub previous_state: FlowState,
}

/// A read-only recovery view of a run: the restored business state, the current
/// control action if any, the run-scoped session inventory with its freshness,
/// and the settled verdict with the condition a resume awaits.
///
/// The view keeps the daemon's own intent separate from the coordinator's
/// confirmation: `state` and `pending_action` are what the daemon committed and
/// published, while `pending_action.status` moving to `succeeded` is the
/// coordinator's observed acknowledgment. The UI must not read `state` alone as
/// proof the coordinator honored the command.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryView {
    pub run_id: String,
    pub state: FlowState,
    pub cursor: u64,
    pub attached: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_run_id: Option<String>,
    /// The event id of the request the canonical run is waiting on, when it is
    /// waiting on one; absent is a legitimate "nothing pending" signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_event_id: Option<String>,
    /// How the pending demand correlates to the run journal (a recovery proof).
    pub pending_demand: PendingDemand,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_action: Option<ControlActionView>,
    /// Present once the run is cancelled: the motive and the prior phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancellation: Option<CancellationView>,
    pub inventory: InventoryOutcome,
    pub sessions: Vec<SessionView>,
    /// Bytes the local journal repaired at the last open (D3): nonzero means a
    /// restart truncated a partial tail, surfaced with the restored state.
    #[serde(default)]
    pub journal_repaired_bytes: u64,
    pub result: RecoveryResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_condition: Option<String>,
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

/// A request to resolve a local specification by its source locator.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecResolveRequest {
    pub source: String,
}

/// A resolved specification: its identity and a bounded preview. The full body
/// stays on the service side and is not sent to the client.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedSpec {
    pub id: String,
    pub title: String,
    pub source: String,
    pub preview: SpecPreview,
}

/// The specification currently attached to the flow, by identity only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachedSpec {
    pub id: String,
    pub title: String,
    pub source: String,
}

/// A read of the attached specification, absent until one is attached.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachedSpecView {
    pub attached: Option<AttachedSpec>,
}

/// Body of a worktree removal: the owner that must match the attachment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeRemoveRequest {
    pub owner: WorktreeOwner,
}

/// A skill as listed in the catalog: metadata only, never the body.
///
/// The body is omitted so a catalog read stays bounded; the full SKILL.md text
/// is returned only by the bounded detail read.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub provenance: SkillProvenance,
    pub description: String,
    pub content_hash: String,
    pub engines: Vec<EngineKind>,
    pub roles: Vec<Role>,
    pub status: ValidationStatus,
}

impl From<&Skill> for SkillSummary {
    fn from(skill: &Skill) -> Self {
        SkillSummary {
            id: skill.id.clone(),
            name: skill.name.clone(),
            version: skill.version.clone(),
            provenance: skill.provenance.clone(),
            description: skill.description.clone(),
            content_hash: skill.content_hash.clone(),
            engines: skill.engines.clone(),
            roles: skill.roles.iter().copied().collect(),
            status: skill.status,
        }
    }
}

/// A skill's bounded detail read: its metadata plus the SKILL.md body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillDetail {
    #[serde(flatten)]
    pub summary: SkillSummary,
    pub content: String,
}

impl From<&Skill> for SkillDetail {
    fn from(skill: &Skill) -> Self {
        SkillDetail {
            summary: SkillSummary::from(skill),
            content: skill.content.clone(),
        }
    }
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

// --- Execution hosts and sessions ---

/// A host as returned to the UI: its record plus derived capacity facts.
///
/// `used_slots` counts the sessions on the host that currently occupy a slot.
/// `stale` is true when the last observation is older than the freshness window
/// or the host was never observed, so the UI can mark the state as last known.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostView {
    #[serde(flatten)]
    pub host: Host,
    pub used_slots: u32,
    pub stale: bool,
}

/// A bounded, redacted read of a session's terminal output.
///
/// `text` has been passed through secret redaction before leaving the daemon.
/// `truncated` is true when the output was longer than the served limit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionLogView {
    pub text: String,
    pub truncated: bool,
}

/// A request to preflight, dry run or launch a flow. The same body serves all
/// three, so the wizard carries one shape through its steps.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowLaunchRequest {
    pub project_id: String,
    /// The specification locator chosen in the wizard, resolved to a fingerprint.
    #[serde(default)]
    pub spec_source: String,
    pub review_mode: ReviewMode,
    pub decomposition: Decomposition,
    pub host_id: String,
    pub template_id: String,
    pub template_revision: u32,
    pub manifest_sha256: String,
    /// Effective role key to profile id.
    #[serde(default)]
    pub roles: BTreeMap<String, String>,
    #[serde(default)]
    pub tracker: Option<String>,
    #[serde(default)]
    pub writeback: bool,
    /// The source fingerprint captured when the launch was prepared, echoed at
    /// launch to detect drift. Absent on a first preflight.
    #[serde(default)]
    pub prepared_source: Option<ResolvedSource>,
}

/// The verdict of a preflight or dry run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightView {
    pub ok: bool,
    pub failures: Vec<Failure>,
    /// The source resolved now, so the UI carries it into the launch request.
    pub resolved_source: ResolvedSource,
    /// The idempotency key of the normalized manifest.
    pub manifest_key: String,
}

/// A launched flow, as listed in Active Flows.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowRunView {
    pub run_id: String,
    pub flow_id: String,
    pub state: FlowState,
    pub project_id: String,
    pub review_mode: ReviewMode,
    pub decomposition: Decomposition,
    pub host_id: String,
    pub template_id: String,
    pub template_revision: u32,
    pub launched_at_ms: u64,
}

/// The outcome of a launch attempt: the run, or the preflight that refused it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchOutcome {
    pub launched: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<FlowRunView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preflight: Option<PreflightView>,
}

/// Request to bind an application flow to a canonical harness run directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachRequest {
    pub run_directory: String,
}

/// Request to conclude a run, naming the authorized writeback target.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConcludeRequest {
    pub target: String,
}

/// One piece of correlated phase evidence, read from the canonical run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceView {
    pub phase: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iteration: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auditor: Option<String>,
    /// The implementer's own request event that submitted this phase, when the
    /// phase is traceable to a submission (the Implementation phase).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_event_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report_sha256: Option<String>,
    pub stale: bool,
}

/// The status of one phase in the cycle timeline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewPhaseView {
    pub phase: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<EvidenceView>,
}

/// The writeback state derived from the canonical run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WritebackStateView {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorized_target: Option<String>,
    /// verified | skipped | pending | failed | unknown
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outline_revision: Option<u32>,
    /// The document actually published: the pinned source, or a managed child
    /// established as an authorized child of the source. Distinct from
    /// `authorized_target` when the harness published a child of the pinned doc.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_document: Option<String>,
}

/// The single review cycle of a run, derived read-only from its canonical
/// harness artifacts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewCycleView {
    pub app_run_id: String,
    pub flow_id: String,
    pub attached: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_directory: Option<String>,
    pub review_mode: ReviewMode,
    pub decomposition: Decomposition,
    pub supported: bool,
    pub concluded: bool,
    pub conclusion_ready: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phases: Vec<ReviewPhaseView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<String>,
    pub writeback: WritebackStateView,
}

/// The outcome of a conclude attempt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConcludeOutcome {
    pub concluded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved_commit: Option<String>,
    pub writeback: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
}
