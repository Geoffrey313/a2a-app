// Wire types shared with the daemon. Field names match the daemon's JSON
// (snake_case), so these interfaces deserialize its payloads directly.

export type FlowState = 'idle' | 'running' | 'paused' | 'stopped';
export type Command = 'start' | 'pause' | 'resume' | 'stop';
export type EventKind = 'started' | 'paused' | 'resumed' | 'stopped';

export interface FlowEvent {
  schema_version: number;
  seq: number;
  kind: EventKind;
  state: FlowState;
  at_ms: number;
}

export interface StateView {
  state: FlowState;
  cursor: number;
  // Stable identity of the flow a ticket can be attached to and listed by.
  flow_id: string;
}

export interface SessionHandshake {
  session_id: string;
  protocol_version: number;
  state: FlowState;
  cursor: number;
}

// --- Agent engines and model profiles ---

export type EngineKind = 'claude' | 'codex' | 'qwen';
export type ReasoningEffort = 'low' | 'medium' | 'high';

export interface EngineType {
  engine: EngineKind;
  display_name: string;
  example_models: string[];
}

export interface EngineProfile {
  id: string;
  name: string;
  engine: EngineKind;
  model: string;
  reasoning_effort?: ReasoningEffort;
  // The environment-variable name of the provider credential, never its value.
  secret_env?: string;
}

// A profile as returned by the daemon: the secret is reported only as a
// presence flag over its variable name; no value ever crosses the boundary.
export type EngineProfileDto = EngineProfile & { secret_present: boolean };

export type ProfileTestStatus = 'available' | 'unavailable' | 'missing_credential' | 'license_error';

export interface ProfileTest {
  status: ProfileTestStatus;
  message: string;
}

export type Role = 'implementer' | 'auditor' | 'a1' | 'a2' | 'arbitrator';

// The daemon serializes this as a bare map from role to profile id.
export type RoleAssignments = Partial<Record<Role, string>>;

// The mutable fields sent to create or replace a profile.
export interface ProfileInput {
  name: string;
  engine: EngineKind;
  model: string;
  reasoning_effort?: ReasoningEffort;
  secret_env?: string;
}

// --- Local specification source ---

export interface SpecPreview {
  title: string;
  excerpt: string;
  line_count: number;
  byte_len: number;
  truncated: boolean;
}

export interface ResolvedSpec {
  id: string;
  title: string;
  source: string;
  preview: SpecPreview;
}

export interface AttachedSpec {
  id: string;
  title: string;
  source: string;
}

export interface AttachedSpecView {
  attached: AttachedSpec | null;
}

// --- Skills catalog ---

export type SkillOrigin = 'local' | 'remote';

export interface SkillProvenance {
  origin: SkillOrigin;
  // A manifest path for a local skill or a locator for a remote one, never
  // resolved over the network in this delivery.
  reference: string;
}

export type ValidationStatus = 'pending' | 'validated';

// A skill as listed in the catalog: metadata only, never the SKILL.md body.
export interface SkillSummary {
  id: string;
  name: string;
  version: string;
  provenance: SkillProvenance;
  description: string;
  content_hash: string;
  engines: EngineKind[];
  roles: Role[];
  status: ValidationStatus;
}

// A skill's bounded detail read: its metadata plus the SKILL.md body.
export interface SkillDetail extends SkillSummary {
  content: string;
}

// The outcome of verifying a skill's presence and fingerprint.
export interface SkillValidation {
  status: ValidationStatus;
  message: string;
}

// The fields sent to import a skill.
export interface SkillInput {
  name: string;
  version: string;
  provenance: SkillProvenance;
  description: string;
  content: string;
  engines?: EngineKind[];
  roles?: Role[];
}

// --- Workflow protocol templates ---

// A manifest parameter: a typed default and an optional closed set of values.
export interface WorkflowParameter {
  config_key?: string;
  default: unknown;
  allowed?: unknown[];
}

// One lifecycle state. A terminal or paused state may omit transitions. Other
// manifest fields on the state are preserved under the index signature.
export interface WorkflowStateDef {
  agent?: string;
  transitions?: Record<string, string>;
  [key: string]: unknown;
}

// The manifest. The fields the UI reads are typed; any other field is kept
// under the index signature so an edited manifest is sent back without loss.
export interface WorkflowManifest {
  name: string;
  version: number;
  description?: string;
  initial_state: string;
  terminal_states?: string[];
  paused_states?: string[];
  state_owner?: string;
  role_files?: Record<string, string>;
  protocol_file: string;
  parameters?: Record<string, WorkflowParameter>;
  states?: Record<string, WorkflowStateDef>;
  [key: string]: unknown;
}

export interface PipelineStage {
  label: string;
  review: boolean;
}

export interface WorkflowSummary {
  id: string;
  name: string;
  schema_version: number;
  revision: number;
  review_mode: string;
  decomposition: string;
  roles: string[];
  pipeline: PipelineStage[];
}

export interface WorkflowVersionMeta {
  revision: number;
  manifest_sha256: string;
  created_at_ms: number;
}

export interface WorkflowDetail {
  id: string;
  revision: number;
  manifest: WorkflowManifest;
  manifest_yaml: string;
  files: Record<string, string>;
  review_mode: string;
  decomposition: string;
  roles: string[];
  pipeline: PipelineStage[];
  versions: WorkflowVersionMeta[];
}

export interface ImportWorkflowRequest {
  manifest_yaml: string;
  files: Record<string, string>;
}

export interface NewVersionRequest {
  base_revision: number;
  manifest: WorkflowManifest;
  files: Record<string, string>;
}

export interface WorkflowBodyRequest {
  manifest: WorkflowManifest;
  files: Record<string, string>;
}

export interface ValidationOutcome {
  valid: boolean;
  message?: string;
}

// --- Local ticket tracker ---

// Ticket lifecycle, kept distinct from FlowState: a ticket's state never mixes
// with the flow's own state.
export type TicketState = 'todo' | 'in_progress' | 'blocked' | 'done' | 'cancelled';

export interface Ticket {
  id: string;
  title: string;
  state: TicketState;
  deps: string[];
  run_id: string | null;
  acceptance: string;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface TicketInput {
  title: string;
  state?: TicketState;
  deps?: string[];
  run_id?: string | null;
  acceptance?: string;
}

// An absent field is left unchanged. A blank run_id detaches the ticket.
export interface TicketPatch {
  title?: string;
  state?: TicketState;
  deps?: string[];
  run_id?: string | null;
  acceptance?: string;
}

// --- Execution hosts and sessions ---

export type HostKind = 'local' | 'remote';
export type Executor = 'herdr' | 'local_runner' | 'remote_daemon';

// Observed availability of a host. No variant encodes a licensing verdict:
// licensing is an engine concern, kept separate by design.
export type HostHealth =
  | 'unknown'
  | 'connected'
  | 'unreachable'
  | 'offline'
  | 'stale'
  | 'untested';

export interface Host {
  id: string;
  name: string;
  kind: HostKind;
  executor: Executor;
  address: string;
  os?: string | null;
  worktrees_root: string;
  concurrency_limit: number;
  // The single source of the host's A2A authorization scope. Sessions are
  // ingested and readable only for terminals whose labels match it.
  a2a_scope?: string | null;
  executor_version?: string | null;
  health: HostHealth;
  // When the service was last probed (a manual test or an inventory): drives the
  // displayed availability time.
  health_checked_at_ms?: number | null;
  // When a session inventory last succeeded: drives capacity freshness, not the
  // availability time, so a manual test does not move it.
  observed_at_ms?: number | null;
}

// A host as returned by the daemon: its record plus derived capacity. The host
// fields are flattened alongside used_slots and the staleness flag.
export interface HostView extends Host {
  used_slots: number;
  stale: boolean;
}

// The mutable fields sent to create a host.
export interface HostInput {
  name: string;
  kind: HostKind;
  executor: Executor;
  address: string;
  os?: string | null;
  worktrees_root: string;
  concurrency_limit: number;
  a2a_scope?: string | null;
}

// A partial update to a host. An omitted field is left unchanged; a null on os
// or a2a_scope clears it. The form sends the full set, which is a valid patch.
export interface HostPatch {
  name?: string;
  kind?: HostKind;
  executor?: Executor;
  address?: string;
  os?: string | null;
  worktrees_root?: string;
  concurrency_limit?: number;
  a2a_scope?: string | null;
}

export type SessionState = 'live' | 'idle' | 'working' | 'exited' | 'unavailable';

// A durable execution session: one terminal observed on a host, keyed by a
// stable composite id. Run, user story, role, engine and model come from the
// terminal's A2A labels; synthetic_command is built from whitelisted labels
// only, never from the terminal's raw argv.
export interface ExecSession {
  id: string;
  host_id: string;
  terminal_address: string;
  run_id?: string | null;
  us?: string | null;
  role?: string | null;
  engine?: string | null;
  model?: string | null;
  state: SessionState;
  last_seen_at_ms: number;
  exit_reason?: string | null;
  generation: number;
  worktree?: string | null;
  synthetic_command?: string | null;
}

// A bounded, redacted read of a session's terminal output. The text has been
// passed through secret redaction on the daemon before crossing the boundary.
export interface SessionLogView {
  text: string;
  truncated: boolean;
}

// --- New Flow (launch) ---

export type ReviewMode = 'single' | 'multi';
export type Decomposition = 'us' | 'tickets';

// A source resolved to a stable fingerprint, compared at launch against the
// value captured when the launch was prepared.
export interface ResolvedSource {
  project_id: string;
  repository: string;
  provider_id: string | null;
  locator: string;
  spec_sha256: string;
  base_branch: string;
  base_sha: string | null;
}

export type FailureCode =
  | 'project_invalid'
  | 'source_missing'
  | 'source_changed'
  | 'base_changed'
  | 'workflow_unknown'
  | 'workflow_version_conflict'
  | 'workflow_incompatible_topology'
  | 'roles_incomplete'
  | 'engine_unknown'
  | 'profile_missing'
  | 'skill_missing'
  | 'host_unreachable'
  | 'host_capacity_unverified'
  | 'host_at_capacity'
  | 'flow_already_active';

export interface Failure {
  code: FailureCode;
  message: string;
}

// The verdict of a preflight or dry run.
export interface PreflightView {
  ok: boolean;
  failures: Failure[];
  resolved_source: ResolvedSource;
  manifest_key: string;
}

// The body that drives preflight, dry run and launch.
export interface FlowLaunchRequest {
  project_id: string;
  spec_source: string;
  review_mode: ReviewMode;
  decomposition: Decomposition;
  host_id: string;
  template_id: string;
  template_revision: number;
  manifest_sha256: string;
  roles: Record<string, string>;
  tracker?: string | null;
  writeback?: boolean;
  prepared_source?: ResolvedSource | null;
}

// A launched flow as listed in Active Flows.
export interface FlowRunView {
  run_id: string;
  flow_id: string;
  state: FlowState;
  project_id: string;
  review_mode: ReviewMode;
  decomposition: Decomposition;
  host_id: string;
  template_id: string;
  template_revision: number;
  launched_at_ms: number;
}

// The outcome of a launch attempt: the run, or the preflight that refused it.
export interface LaunchOutcome {
  launched: boolean;
  run?: FlowRunView | null;
  preflight?: PreflightView | null;
}

// --- Single review cycle (derived read-only from canonical run artifacts) ---

// The five phases of a single review, in order.
export type ReviewPhase = 'plan' | 'review' | 'implementation' | 'audit' | 'writeback';

export type PhaseStatus =
  | 'pending'
  | 'in_progress'
  | 'changes_requested'
  | 'done'
  | 'stale';

// verified: the harness published and the revision is known; skipped: policy
// off; pending: a required writeback has not happened yet; failed: it failed;
// unknown: the policy and the recorded result disagree.
export type WritebackOutcome =
  | 'verified'
  | 'skipped'
  | 'pending'
  | 'failed'
  | 'wrong_target'
  | 'unknown';

// One piece of correlated phase evidence, read from the canonical run. It is
// never entered in the app: the producer is a peer, the harness or the operator.
export interface EvidenceView {
  phase: ReviewPhase;
  kind: string;
  iteration?: number;
  commit?: string;
  approved?: boolean;
  auditor?: string;
  request_event_id?: string;
  report_ref?: string;
  report_sha256?: string;
  stale: boolean;
}

// The WritebackOutcome union mirrors the daemon: pending, verified, skipped,
// failed, wrong_target (a result that targeted another document), unknown.

export interface ReviewPhaseView {
  phase: ReviewPhase;
  status: PhaseStatus;
  evidence?: EvidenceView[];
}

export interface WritebackStateView {
  enabled: boolean;
  authorized_target?: string;
  outcome: WritebackOutcome;
  outline_revision?: number;
  // The document actually published: the pinned source, or a managed child
  // established as an authorized child of it. Distinct from authorized_target
  // when the harness published a child of the pinned document.
  published_document?: string;
}

// The single review cycle of a run. Derived from launcher.json, state.json,
// events.jsonl and the immutable audit reports of the attached canonical run.
export interface ReviewCycleView {
  app_run_id: string;
  flow_id: string;
  attached: boolean;
  run_directory?: string;
  review_mode: ReviewMode;
  decomposition: Decomposition;
  supported: boolean;
  concluded: boolean;
  conclusion_ready: boolean;
  phases?: ReviewPhaseView[];
  blocks?: string[];
  writeback: WritebackStateView;
}

// The outcome of a conclude attempt. refusal carries a non-blocking reason
// (an unauthorized target, a pending or failed writeback).
export interface ConcludeOutcome {
  concluded: boolean;
  approved_commit?: string;
  writeback: WritebackOutcome;
  blocks?: string[];
  refusal?: string;
}

// --- Settings, preferences and observability ---

// The appearance the theme provider applies. Mirrors the daemon enum and the
// ThemeMode union, so a preference maps straight to the theme mode.
export type Appearance = 'system' | 'light' | 'dark';

export interface NotificationPreferences {
  stopped_flow: boolean;
  review_requested: boolean;
}

// The effective preferences, each with a named consumer in the app.
export interface Preferences {
  appearance: Appearance;
  default_review_mode: ReviewMode;
  default_decomposition: Decomposition;
  notifications: NotificationPreferences;
}

// A partial preferences update; an omitted field is unchanged.
export interface PreferencesPatch {
  appearance?: Appearance;
  default_review_mode?: ReviewMode;
  default_decomposition?: Decomposition;
  notifications?: NotificationPreferences;
}

// A diagnostic view of one host, by stable id and typed facts only.
export interface HostDiagnostic {
  id: string;
  kind: HostKind;
  executor: Executor;
  health: HostHealth;
  concurrency_limit: number;
  used_slots: number;
  stale: boolean;
  health_checked_at_ms?: number | null;
  observed_at_ms?: number | null;
}

// The daemon diagnostic report. reachable is false only in the report the UI
// synthesizes when the daemon does not answer.
export interface DiagnosticsReport {
  reachable: boolean;
  app: string;
  daemon_version: string;
  protocol_version: number;
  flow_state: FlowState;
  cursor: number;
  host_count: number;
  hosts: HostDiagnostic[];
  generated_at_ms: number;
}

export interface AgentExport {
  id: string;
  engine: EngineKind;
  secret_present: boolean;
}

export interface TemplateExport {
  id: string;
  revision: number;
  version_count: number;
}

export interface FlowExport {
  run_id: string;
  flow_id: string;
  state: FlowState;
  review_mode: ReviewMode;
  decomposition: Decomposition;
}

// A portable workspace snapshot, by stable id and typed facts; carries no
// free-text display field.
export interface WorkspaceExport {
  schema_version: number;
  generated_at_ms: number;
  app: string;
  daemon_version: string;
  preferences: Preferences;
  project_ids: string[];
  skill_ids: string[];
  hosts: HostDiagnostic[];
  agents: AgentExport[];
  templates: TemplateExport[];
  flows: FlowExport[];
}

// A read-only measurement of workspace storage.
export interface StorageUsage {
  active_bytes: number;
  reclaimable_bytes: number;
  reclaimable_count: number;
}

// The outcome of a storage reclaim, by count and bytes.
export interface StorageReclaim {
  removed: number;
  kept: number;
  skipped: number;
  freed_bytes: number;
}

// A leaf auditor's verdict within a multi-audit round, as the arbiter's
// topology assigned it. approved | changes_requested | blocked.
export type LeafVerdict = 'approved' | 'changes_requested' | 'blocked';

// collecting: the round is still gathering leaves; decided_local: the arbiter
// decided but the implementer has not processed the verdict yet; processed:
// the decision is confirmed received; blocked: the arbiter blocked the round.
export type RoundStatus = 'collecting' | 'decided_local' | 'processed' | 'blocked';

// converged: the leaves agree; diverged: they disagree (the arbiter resolves);
// incomplete: not every expected leaf is present yet.
export type Comparison = 'converged' | 'diverged' | 'incomplete';

// One independent auditor's report in a multi-audit round. available is false
// when the report exists but is too large to inline; body carries the full
// text otherwise (no preview truncation). Identity and focus come from the
// run's pinned topology, not from the report prose.
export interface LeafReportView {
  role: string;
  auditor: string;
  engine?: string;
  focus?: string;
  verdict: LeafVerdict;
  report_ref: string;
  report_sha256: string;
  available: boolean;
  body?: string;
}

// The arbiter's decision for a round: the outer verdict, the full arbitration
// report carrying the finding-level divergence trace, whether the implementer
// processed the outer verdict, and the roles the decision covers.
export interface ArbitrationReportView {
  arbitrator: string;
  verdict: LeafVerdict;
  report_ref: string;
  report_sha256: string;
  processed: boolean;
  covered_roles?: string[];
  available: boolean;
  body?: string;
}

// One multi-audit round: a plan revision or a code iteration.
export interface AuditRoundView {
  kind: 'plan' | 'code';
  index: number;
  outer_request_id: string;
  status: RoundStatus;
  comparison: Comparison;
  commit?: string;
  expected_roles?: string[];
  leaves?: LeafReportView[];
  arbitration?: ArbitrationReportView;
  // Consolidation blocks for this round, empty when it is a confirmed decision.
  blocks?: string[];
}

// The multi-audit projection of a run, derived read-only from its canonical
// harness artifacts (protocol section 10). supported is true only for a
// multi/us run; attached gates the Reviews section's own attach affordance.
export interface MultiAuditView {
  app_run_id: string;
  flow_id: string;
  attached: boolean;
  run_directory?: string;
  review_mode: ReviewMode;
  decomposition: Decomposition;
  supported: boolean;
  rounds?: AuditRoundView[];
}

// --- Overview, run events and artifact reads ---

// One projected event-journal entry. Every field is safe by type, format or
// provenance; a value that is not safe is omitted by the daemon, never shown.
export interface RunEventView {
  event_type: string;
  event_id?: string;
  in_reply_to?: string;
  from?: string;
  to?: string;
  iteration?: number;
  plan_revision?: number;
  commit?: string;
  timestamp?: string;
  artifact?: string;
}

export interface RunEventsView {
  app_run_id: string;
  attached: boolean;
  events?: RunEventView[];
  truncated: boolean;
}

// The preview class an artifact opens as: a structured field projection, or
// explicit unavailability that transmits no body.
export type ArtifactKind = 'fields' | 'unavailable';

export interface ArtifactRefView {
  artifact_ref: string;
  label: string;
  category: string;
  kind: ArtifactKind;
  exists: boolean;
}

export interface RunArtifactsView {
  app_run_id: string;
  attached: boolean;
  items?: ArtifactRefView[];
}

export interface ArtifactField {
  label: string;
  value: string;
}

// A read of one artifact. `fields` carries the controlled projection; for
// `unavailable`, `reason` says why and no body is ever present.
export interface ArtifactReadView {
  app_run_id: string;
  artifact_ref: string;
  label: string;
  kind: ArtifactKind;
  fields?: ArtifactField[];
  reason?: string;
}

export interface FlowCounts {
  total: number;
  idle: number;
  running: number;
  paused: number;
  stopped: number;
}

export type ActionReason = 'blocked' | 'changes_requested' | 'paused' | 'unavailable';

export interface ActionItem {
  run_id: string;
  project_id: string;
  reason: ActionReason;
  status_label: string;
}

export interface RunRefView {
  run_id: string;
  project_id: string;
  state: FlowState;
  launched_at_ms: number;
}

export interface HostSummary {
  total: number;
  connected: number;
  unreachable: number;
  stale: number;
}

// The honest local-first edition card. `integrated` never means deployed (D2).
export interface EditionView {
  name: string;
  mode: string;
  integrated: boolean;
  note: string;
}

// The Overview aggregate, composed server-side without Git resolution.
export interface OverviewView {
  flows: FlowCounts;
  action_required?: ActionItem[];
  in_progress?: RunRefView[];
  recent?: RunRefView[];
  hosts: HostSummary;
  sessions_working: number;
  edition: EditionView;
}

// Run lifecycle control (A2A-US-015). The command the UI publishes as a durable
// intent; ControlStatus is how far it has progressed, derived from the journal.
export type ControlCommand = 'pause' | 'resume' | 'cancel';
export type ControlStatus =
  | 'pending'
  | 'accepted'
  | 'succeeded'
  | 'needs_reconciliation'
  | 'superseded'
  | 'aborted';

// Body of a lifecycle control call: the optimistic version the UI last saw and
// an optional cancellation reason (ignored by pause/resume).
export interface LifecycleRequest {
  expected_version: number;
  reason?: string | null;
}

// The accepted-then-reconciled result of a lifecycle control action.
export interface LifecycleActionView {
  action_id: string;
  status: ControlStatus;
  applicable_at_cursor: number;
  state: FlowState;
  cursor: number;
}

// The applicable action a coordinator must honor.
export interface ControlActionView {
  action_id: string;
  command: ControlCommand;
  applicable_at_cursor: number;
  status: ControlStatus;
}

// The current control contract for a run, or no_applicable_action.
export interface ControlView {
  run_id: string;
  canonical_run_id?: string;
  action?: ControlActionView;
  no_applicable_action: boolean;
}

// How fresh the session inventory behind a recovery read is.
export type InventoryOutcome = 'observed' | 'served_from_cache' | 'no_transport';
// Whether a run's recovery is settled enough to resume.
export type RecoveryResult = 'complete' | 'incomplete' | 'unverifiable';
// How the run's pending demand correlates to its journal, a recovery proof.
export type PendingDemand = 'none' | 'correlated' | 'uncorrelated';

// The cancellation history restored from the journal: the operator's motive
// and the phase the run held just before it stopped.
export interface CancellationView {
  reason?: string | null;
  previous_state: FlowState;
}

// A read-only recovery view of a run. `state` and `pending_action` are the
// daemon's own committed intent; `pending_action.status === 'succeeded'` is the
// coordinator's observed acknowledgment. The UI must keep the two apart and not
// read `state` alone as proof the coordinator honored a command.
export interface RecoveryView {
  run_id: string;
  state: FlowState;
  cursor: number;
  attached: boolean;
  canonical_run_id?: string;
  pending_event_id?: string;
  pending_demand: PendingDemand;
  pending_action?: ControlActionView;
  cancellation?: CancellationView;
  inventory: InventoryOutcome;
  journal_repaired_bytes: number;
  sessions: ExecSession[];
  result: RecoveryResult;
  resume_condition?: string;
}
