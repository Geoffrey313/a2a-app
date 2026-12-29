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

/// One projected entry of a run's event journal (L3).
///
/// Every field published here is safe by its type, format or provenance, never
/// free text: `event_type` is a closed protocol set, `event_id`/`in_reply_to`
/// are opaque run identifiers, `from`/`to` are terminal names, `iteration` and
/// `plan_revision` are numbers, `commit` is a validated hexadecimal sha, and
/// `artifact` is included only when it is a confined run-relative path. A value
/// that does not meet its rule is omitted rather than passed through.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunEventView {
    pub event_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iteration: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan_revision: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact: Option<String>,
}

/// The projected event list of a run, newest last, bounded to the served limit.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunEventsView {
    pub app_run_id: String,
    pub attached: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<RunEventView>,
    /// true when the journal had more entries than the served bound.
    pub truncated: bool,
}

/// One entry in a run's curated artifact index (L3).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactRefView {
    /// The run-relative reference used to open the artifact.
    pub artifact_ref: String,
    pub label: String,
    /// structured | report | journal
    pub category: String,
    /// The preview class an open returns: `fields` or `unavailable`.
    pub kind: String,
    pub exists: bool,
}

/// The curated artifact index of a run. Only known references appear; opening
/// any of them is governed by the per-class content rule.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunArtifactsView {
    pub app_run_id: String,
    pub attached: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<ArtifactRefView>,
}

/// One controlled field of a structured artifact preview.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactField {
    pub label: String,
    pub value: String,
}

/// A read of one artifact, by preview class. Two classes only:
///
/// - `fields`: a structured projection of a known-schema artifact. `fields`
///   carries whitelisted values, each controlled by type, format or provenance.
///   No free-form body is ever transmitted.
/// - `unavailable`: no body is transmitted. `reason` says why: free-form prose
///   has no safe representation, the reference is not in the index, or the read
///   was unsafe. The reference stays consultable in the index.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactReadView {
    pub app_run_id: String,
    pub artifact_ref: String,
    pub label: String,
    /// `fields` | `unavailable`
    pub kind: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<ArtifactField>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Flow counts by engine state, for the Overview summary.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FlowCounts {
    pub total: u32,
    pub idle: u32,
    pub running: u32,
    pub paused: u32,
    pub stopped: u32,
}

/// One Overview "needs attention" item, derived from a canonical actionable
/// state of an attached run. Each item opens its run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionItem {
    pub run_id: String,
    pub project_id: String,
    /// blocked | changes_requested | paused | unavailable
    pub reason: String,
    /// The canonical status label, for transparency (empty when unavailable).
    #[serde(default)]
    pub status_label: String,
}

/// A named, openable run reference for the Overview lists.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRefView {
    pub run_id: String,
    pub project_id: String,
    pub state: FlowState,
    pub launched_at_ms: u64,
}

/// A compact host-health summary for the Overview.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HostSummary {
    pub total: u32,
    pub connected: u32,
    pub unreachable: u32,
    pub stale: u32,
}

/// The honest local-first edition card (L1). There is no
/// license, entitlement or deployment backend: `integrated` never means
/// deployed (D2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditionView {
    pub name: String,
    pub mode: String,
    pub integrated: bool,
    pub note: String,
}

/// The Overview aggregate (L1). Composed server-side from flow
/// records and cheap canonical status reads, with no Git resolution on this
/// frequent path.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverviewView {
    pub flows: FlowCounts,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub action_required: Vec<ActionItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub in_progress: Vec<RunRefView>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<RunRefView>,
    pub hosts: HostSummary,
    pub sessions_working: u32,
    pub edition: EditionView,
}
