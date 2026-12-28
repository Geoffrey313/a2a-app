//! Typed wire contracts shared by the HTTP server and the loopback client.

use std::collections::BTreeMap;

use a2a_core::agents::{EngineKind, EngineProfile, Role};
use a2a_core::flow_launch::{Decomposition, Failure, ResolvedSource, ReviewMode};
use a2a_core::hosts::{Executor, Host, HostHealth, HostKind};
use a2a_core::preferences::Preferences;
use a2a_core::projects::WorktreeOwner;
use a2a_core::skills::{Skill, SkillProvenance, ValidationStatus};
use a2a_core::spec::SpecPreview;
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
    /// Stable identity of the flow a ticket can be attached to and listed by.
    pub flow_id: String,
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

// --- Diagnostics and export (by stable identity, never free text) ---

/// A diagnostic view of one host, by stable identity only.
///
/// No free-text field (name, address, scope or reported version) is included:
/// only the generated id, typed enums and the capacity and freshness
/// measurements. This keeps the report and the export free of sensitive or
/// user-entered text, so they satisfy the no-secret export rule by construction.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostDiagnostic {
    pub id: String,
    pub kind: HostKind,
    pub executor: Executor,
    pub health: HostHealth,
    pub concurrency_limit: u32,
    pub used_slots: u32,
    pub stale: bool,
    pub health_checked_at_ms: Option<u64>,
    pub observed_at_ms: Option<u64>,
}

impl From<&HostView> for HostDiagnostic {
    fn from(view: &HostView) -> Self {
        HostDiagnostic {
            id: view.host.id.clone(),
            kind: view.host.kind,
            executor: view.host.executor,
            health: view.host.health,
            concurrency_limit: view.host.concurrency_limit,
            used_slots: view.used_slots,
            stale: view.stale,
            health_checked_at_ms: view.host.health_checked_at_ms,
            observed_at_ms: view.host.observed_at_ms,
        }
    }
}

/// The daemon diagnostic report.
///
/// `app` and `daemon_version` are build metadata; `protocol_version` is the API
/// contract version. The flow state and cursor are the current typed state, and
/// `hosts` is the by-id availability of every registered host. `reachable` is
/// always true in a served report; the client synthesizes an unreachable report
/// when the daemon does not answer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticsReport {
    pub reachable: bool,
    pub app: String,
    pub daemon_version: String,
    pub protocol_version: u32,
    pub flow_state: FlowState,
    pub cursor: u64,
    pub host_count: usize,
    pub hosts: Vec<HostDiagnostic>,
    pub generated_at_ms: u64,
}

/// One agent profile in the export: identity, engine and whether a credential
/// variable is set, never its name or value.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentExport {
    pub id: String,
    pub engine: EngineKind,
    pub secret_present: bool,
}

/// One workflow template in the export: identity and current revision only.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemplateExport {
    pub id: String,
    pub revision: u32,
    pub version_count: u32,
}

/// One launched flow in the export: generated identities and typed topology.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlowExport {
    pub run_id: String,
    pub flow_id: String,
    pub state: FlowState,
    pub review_mode: ReviewMode,
    pub decomposition: Decomposition,
}

/// A portable snapshot of the workspace, by stable identity and typed facts.
///
/// Entities are reduced to their generated ids, enums, booleans, counts and
/// timestamps. Free-text display fields (names, labels, models, descriptions,
/// addresses, paths) are omitted because they carry no safe value domain, so the
/// export cannot leak a secret a user placed in one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceExport {
    pub schema_version: u32,
    pub generated_at_ms: u64,
    pub app: String,
    pub daemon_version: String,
    pub preferences: Preferences,
    pub project_ids: Vec<String>,
    pub skill_ids: Vec<String>,
    pub hosts: Vec<HostDiagnostic>,
    pub agents: Vec<AgentExport>,
    pub templates: Vec<TemplateExport>,
    pub flows: Vec<FlowExport>,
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

/// One independent leaf auditor's report in a multi-audit round. `body` is the
/// full report text within the reader's bound, `available` is false when the
/// report exceeds that bound and only its reference can be shown.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeafReportView {
    pub role: String,
    pub auditor: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
    /// approved | changes_requested | blocked
    pub verdict: String,
    pub report_ref: String,
    pub report_sha256: String,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// The arbiter's decision for a round: the outer verdict, the full arbitration
/// report (which carries the finding-level divergence trace), whether the
/// implementer has processed the outer verdict, and the roles it covers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArbitrationReportView {
    pub arbitrator: String,
    /// approved | changes_requested | blocked
    pub verdict: String,
    pub report_ref: String,
    pub report_sha256: String,
    pub processed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub covered_roles: Vec<String>,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// One multi-audit review round (a plan revision or a code iteration).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditRoundView {
    /// plan | code
    pub kind: String,
    pub index: u32,
    pub outer_request_id: String,
    /// collecting | decided_local | processed | blocked
    pub status: String,
    /// converged | diverged | incomplete
    pub comparison: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expected_roles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leaves: Vec<LeafReportView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arbitration: Option<ArbitrationReportView>,
    /// Consolidation blocks for this round, empty when it is a confirmed decision.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<String>,
}

/// The multi-audit projection of a run, derived read-only from its canonical
/// harness artifacts. `supported` is true only for a multi/us run; `attached`
/// gates the Reviews section's own attach affordance for an unattached flow.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MultiAuditView {
    pub app_run_id: String,
    pub flow_id: String,
    pub attached: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_directory: Option<String>,
    pub review_mode: ReviewMode,
    pub decomposition: Decomposition,
    pub supported: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rounds: Vec<AuditRoundView>,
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
