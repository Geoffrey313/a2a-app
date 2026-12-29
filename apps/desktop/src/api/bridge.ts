// Command bridge for the agents data layer. Inside the Tauri shell it forwards
// to the real IPC command; in a plain browser during development it serves
// in-memory fixtures so the Agents screen renders for a visual/theme review
// without a daemon. A production WebView always runs inside Tauri.

import { invoke as tauriInvoke } from '@tauri-apps/api/core';
import type { Project } from '../projects/types';
import type {
  ActionItem,
  ArtifactReadView,
  ControlActionView,
  ControlCommand,
  ControlView,
  DiagnosticsReport,
  EngineProfileDto,
  EngineType,
  ExecSession,
  Failure,
  FlowLaunchRequest,
  FlowRunView,
  FlowState,
  HostDiagnostic,
  LifecycleActionView,
  RecoveryView,
  HostInput,
  HostView,
  ImportWorkflowRequest,
  LaunchOutcome,
  MultiAuditView,
  NewVersionRequest,
  OverviewView,
  PipelineStage,
  Preferences,
  PreferencesPatch,
  PreflightView,
  ProfileInput,
  ProfileTestStatus,
  ReviewCycleView,
  Role,
  RoleAssignments,
  RunArtifactsView,
  RunEventsView,
  RunRefView,
  SessionHandshake,
  SessionLogView,
  SkillDetail,
  SkillInput,
  SkillSummary,
  SkillValidation,
  StateView,
  StorageReclaim,
  StorageUsage,
  Ticket,
  TicketInput,
  TicketPatch,
  ValidationOutcome,
  WorkflowBodyRequest,
  WorkflowDetail,
  WorkflowManifest,
  WorkflowSummary,
  WorkflowVersionMeta,
  WorkspaceExport,
} from './types';

export function hasTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

export function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  if (hasTauriRuntime()) {
    return tauriInvoke<T>(cmd, args);
  }
  if (import.meta.env.DEV) {
    return devInvoke<T>(cmd, args);
  }
  return tauriInvoke<T>(cmd, args);
}

// Engines reachable in the development preview host. Claude is absent so a
// Claude profile reports "unavailable", which stays distinct from a license error.
const PREVIEW_AVAILABLE: ReadonlySet<string> = new Set(['codex', 'qwen']);

const ENGINE_TYPES: EngineType[] = [
  { engine: 'claude', display_name: 'Claude', example_models: ['claude-opus-4-8', 'claude-sonnet-4-6'] },
  { engine: 'codex', display_name: 'Codex', example_models: ['gpt-6.2-sol', 'gpt-6.1-sol'] },
  { engine: 'qwen', display_name: 'Qwen', example_models: ['qwen3.8-27b'] },
];

let fixtureProfiles: EngineProfileDto[] = [
  {
    id: 'preview-claude',
    name: 'Claude Opus',
    engine: 'claude',
    model: 'claude-opus-4-8',
    reasoning_effort: 'high',
    secret_env: 'ANTHROPIC_API_KEY',
    secret_present: false,
  },
  {
    id: 'preview-codex',
    name: 'Codex Sol',
    engine: 'codex',
    model: 'gpt-6.2-sol',
    reasoning_effort: 'high',
    secret_env: 'OPENAI_API_KEY',
    secret_present: true,
  },
];

let fixtureRoles: RoleAssignments = { implementer: 'preview-codex' };

function freshPreferences(): Preferences {
  return {
    appearance: 'system',
    default_review_mode: 'single',
    default_decomposition: 'us',
    notifications: { stopped_flow: true, review_requested: true },
  };
}

let fixturePreferences: Preferences = freshPreferences();

function freshFlowProjectFixtures(): Project[] {
  return [
    {
      id: 'preview-project',
      name: 'Demo project',
      repository: '/repos/demo',
      base_branch: 'main',
      scope: { allowed_providers: [] },
      bindings: [],
      worktrees: [],
      created_at_ms: 0,
      updated_at_ms: 0,
    },
  ];
}

let fixtureFlowProjects: Project[] = freshFlowProjectFixtures();
let fixtureFlows: FlowRunView[] = [];
// Runs the preview has attached to a canonical review directory, so flow_cycle
// reads them as attached after attach_flow_run.
let attachedPreviewRuns: Set<string> = new Set();
// The single authorized writeback target in the preview.
const PREVIEW_WRITEBACK_TARGET = 'doc-preview';
// The canonical run id an attached preview run pairs with, so the control read
// reports an identity a coordinator would check.
const PREVIEW_CANONICAL_RUN = 'canon-preview';
// Per-run lifecycle state for the preview, so pause/resume/cancel and the
// recovery read reflect the commands a review drives, with an optimistic
// version the next command must match.
interface PreviewLifecycle {
  state: FlowState;
  cursor: number;
  action?: ControlActionView;
  cancelledFrom?: FlowState;
  cancelReason?: string | null;
}
let previewLifecycle: Map<string, PreviewLifecycle> = new Map();
// Control actions the preview coordinator has honored (a correlated receipt).
// Recovery is Complete, and Resume is authorized, only once the run's current
// action is honored, exactly as the daemon requires a coordinator ack before it
// reads a published action as settled. Attachment alone never settles it.
let previewHonoredActions: Set<string> = new Set();

// The preview lifecycle state for a run, defaulting to a freshly launched run
// (running at version 1), matching a launch's single committed Started.
function previewRunLifecycle(runId: string): PreviewLifecycle {
  return previewLifecycle.get(runId) ?? { state: 'running', cursor: 1 };
}

// Simulate the coordinator honoring the run's current action with a correlated
// receipt, so its status becomes `succeeded` and recovery can settle. A
// developer (or the e2e recipe) calls this to stand in for the coordinator; it
// is never automatic, so the preview never equates attachment with a receipt.
function honorPreviewAction(runId: string): void {
  const current = previewRunLifecycle(runId);
  if (current.action) previewHonoredActions.add(current.action.action_id);
}

if (typeof window !== 'undefined') {
  (window as unknown as { __a2aPreviewHonor?: (runId: string) => void }).__a2aPreviewHonor =
    honorPreviewAction;
}

// The run's current action as a consumer reads it, with its status reflecting
// whether the coordinator has honored it. Absent when there is no action.
function previewCurrentAction(runId: string): ControlActionView | undefined {
  const action = previewRunLifecycle(runId).action;
  if (!action) return undefined;
  const honored = previewHonoredActions.has(action.action_id);
  return { ...action, status: honored ? 'succeeded' : action.status };
}

// The preview recovery verdict, derived from the same acknowledgment state as
// the control read: Unverifiable when unattached, Incomplete while a published
// action still awaits the coordinator's receipt, Complete only once there is no
// pending action or it has been honored.
function previewRecoveryResult(runId: string): {
  result: RecoveryView['result'];
  resume_condition?: string;
} {
  if (!attachedPreviewRuns.has(runId)) {
    return {
      result: 'unverifiable',
      resume_condition: 'the run is not attached to a coordinator; attach it before resuming',
    };
  }
  const action = previewCurrentAction(runId);
  if (action && action.status !== 'succeeded') {
    return {
      result: 'incomplete',
      resume_condition:
        'a published control action awaits the coordinator’s acknowledgment; resume once it is honored',
    };
  }
  return { result: 'complete' };
}

/** Reset the in-memory fixtures. Used by tests of the preview path. */
export function resetDevFixtures(): void {
  fixtureProfiles = [
    {
      id: 'preview-claude',
      name: 'Claude Opus',
      engine: 'claude',
      model: 'claude-opus-4-8',
      reasoning_effort: 'high',
      secret_env: 'ANTHROPIC_API_KEY',
      secret_present: false,
    },
    {
      id: 'preview-codex',
      name: 'Codex Sol',
      engine: 'codex',
      model: 'gpt-6.2-sol',
      reasoning_effort: 'high',
      secret_env: 'OPENAI_API_KEY',
      secret_present: true,
    },
  ];
  fixtureRoles = { implementer: 'preview-codex' };
  fixturePreferences = freshPreferences();
  fixtureWorkflows = freshWorkflowFixtures();
  fixtureTickets = freshTicketFixtures();
  fixtureHosts = freshHostFixtures();
  fixtureSessions = freshSessionFixtures();
  fixtureFlowProjects = freshFlowProjectFixtures();
  fixtureFlows = [];
  attachedPreviewRuns = new Set();
  previewLifecycle = new Map();
  previewHonoredActions = new Set();
}

// The derived single-review cycle a run reads as in the preview. Before an
// attachment it is unattached but supported; once attached the five phases are
// done, the conclusion guard is satisfied, and the writeback is still pending
// because only the harness performs it.
function previewFlowMode(runId: string): 'single' | 'multi' {
  return fixtureFlows.find((f) => f.run_id === runId)?.review_mode === 'multi'
    ? 'multi'
    : 'single';
}

function previewReviewCycle(runId: string): ReviewCycleView {
  const attached = attachedPreviewRuns.has(runId);
  // A multi/us run surfaces through flow_audits; its single cycle reads
  // supported:false so Run details switches to the Reviews section.
  if (previewFlowMode(runId) === 'multi') {
    return {
      app_run_id: runId,
      flow_id: runId,
      attached,
      review_mode: 'multi',
      decomposition: 'us',
      supported: false,
      concluded: false,
      conclusion_ready: false,
      writeback: { enabled: false, outcome: 'unknown' },
    };
  }
  if (!attached) {
    return {
      app_run_id: runId,
      flow_id: runId,
      attached: false,
      review_mode: 'single',
      decomposition: 'us',
      supported: true,
      concluded: false,
      conclusion_ready: false,
      writeback: { enabled: true, outcome: 'unknown' },
    };
  }
  const commit = 'a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0';
  return {
    app_run_id: runId,
    flow_id: runId,
    attached: true,
    run_directory: '/runs/preview/A2A-US-013',
    review_mode: 'single',
    decomposition: 'us',
    supported: true,
    concluded: false,
    conclusion_ready: true,
    phases: [
      { phase: 'plan', status: 'done' },
      { phase: 'review', status: 'done' },
      { phase: 'implementation', status: 'done', evidence: [{ phase: 'implementation', kind: 'commit', commit, stale: false }] },
      {
        phase: 'audit',
        status: 'done',
        evidence: [
          {
            phase: 'audit',
            kind: 'code_approved',
            iteration: 1,
            commit,
            approved: true,
            auditor: 'a2a-us-013-codex',
            report_ref: 'audits/code-i1.md',
            report_sha256: 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855',
            stale: false,
          },
        ],
      },
      { phase: 'writeback', status: 'in_progress' },
    ],
    writeback: { enabled: true, authorized_target: PREVIEW_WRITEBACK_TARGET, outcome: 'pending' },
  };
}

// The multi-audit projection a multi/us run reads as in the preview. Before an
// attachment it is unattached but supported; once attached it carries a diverged
// plan round (a1 approves, a2 requests changes) that the arbiter resolves.
function previewMultiAudit(runId: string): MultiAuditView {
  const supported = previewFlowMode(runId) === 'multi';
  const base = {
    app_run_id: runId,
    flow_id: runId,
    review_mode: 'multi' as const,
    decomposition: 'us' as const,
    supported,
  };
  if (!supported || !attachedPreviewRuns.has(runId)) {
    return { ...base, attached: false, rounds: [] };
  }
  return {
    ...base,
    attached: true,
    run_directory: '/runs/preview/A2A-US-019',
    rounds: [
      {
        kind: 'plan',
        index: 1,
        outer_request_id: 'evt-outer-plan',
        status: 'processed',
        comparison: 'diverged',
        expected_roles: ['a1', 'a2'],
        leaves: [
          {
            role: 'a1',
            auditor: 'preview-a1-claude',
            engine: 'claude',
            focus: 'functional_correctness_and_testing',
            verdict: 'approved',
            report_ref: 'audits/plan/revision-01/evt-outer-plan/auditor-a1-claude.md',
            report_sha256: 'a'.repeat(64),
            available: true,
            body: '# Functional review\n\nThe behaviour and tests check out. Approved.\n',
          },
          {
            role: 'a2',
            auditor: 'preview-a2-codex',
            engine: 'codex',
            focus: 'architecture_robustness_and_simplicity',
            verdict: 'changes_requested',
            report_ref: 'audits/plan/revision-01/evt-outer-plan/auditor-a2-codex.md',
            report_sha256: 'b'.repeat(64),
            available: true,
            body: '# Architecture review\n\nThe attach guard must assert topology equality. Changes requested.\n',
          },
        ],
        arbitration: {
          arbitrator: 'preview-arb-codex',
          verdict: 'changes_requested',
          report_ref: 'audits/plan/revision-01/evt-outer-plan/arbitration.md',
          report_sha256: 'c'.repeat(64),
          processed: true,
          covered_roles: ['a1', 'a2'],
          available: true,
          body: '# Arbitration\n\nThe auditors diverge; a2 is right. Changes requested.\n',
        },
      },
    ],
  };
}

// --- Overview aggregate and run reads (preview) ---

function previewRunRef(f: FlowRunView): RunRefView {
  return {
    run_id: f.run_id,
    project_id: f.project_id,
    state: f.state,
    launched_at_ms: f.launched_at_ms,
  };
}

function previewOverview(): OverviewView {
  const counts = { total: fixtureFlows.length, idle: 0, running: 0, paused: 0, stopped: 0 };
  for (const f of fixtureFlows) {
    const state: FlowState = f.state;
    if (state === 'running') counts.running += 1;
    else if (state === 'paused') counts.paused += 1;
    else if (state === 'stopped') counts.stopped += 1;
    else counts.idle += 1;
  }
  // An attached preview run is shown as needing a correction, so the Overview
  // demonstrates the needs-attention path.
  const action: ActionItem[] = [...attachedPreviewRuns]
    .map((id) => fixtureFlows.find((f) => f.run_id === id))
    .filter((f): f is FlowRunView => !!f)
    .map((f) => ({
      run_id: f.run_id,
      project_id: f.project_id,
      reason: 'changes_requested',
      status_label: 'FIXING',
    }));
  const inProgress = fixtureFlows.filter((f) => f.state === 'running').map(previewRunRef);
  const recent = [...fixtureFlows]
    .sort((a, b) => b.launched_at_ms - a.launched_at_ms)
    .slice(0, 8)
    .map(previewRunRef);
  return {
    flows: counts,
    action_required: action,
    in_progress: inProgress,
    recent,
    hosts: {
      total: fixtureHosts.length,
      connected: fixtureHosts.filter((h) => h.health === 'connected').length,
      unreachable: fixtureHosts.filter((h) => h.health === 'offline' || h.health === 'unreachable').length,
      stale: fixtureHosts.filter((h) => h.stale).length,
    },
    sessions_working: fixtureHosts
      .flatMap((h) => previewScopedSessions(h))
      .filter((s) => s.state === 'working').length,
    edition: {
      name: 'Local',
      mode: 'local-first',
      integrated: true,
      note: 'Local execution. “Integrated” does not mean deployed.',
    },
  };
}

function previewRunEvents(runId: string): RunEventsView {
  if (!attachedPreviewRuns.has(runId)) {
    return { app_run_id: runId, attached: false, events: [], truncated: false };
  }
  const commit = 'a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0';
  return {
    app_run_id: runId,
    attached: true,
    events: [
      {
        event_type: 'PLAN_REVIEW_REQUEST',
        event_id: 'evt-plan-req',
        from: 'impl',
        to: 'auditor',
        plan_revision: 5,
        timestamp: '2026-12-28T00:00:00Z',
        artifact: 'plan.md',
      },
      {
        event_type: 'PLAN_APPROVED',
        event_id: 'evt-plan',
        in_reply_to: 'evt-plan-req',
        from: 'auditor',
        to: 'impl',
        plan_revision: 5,
        timestamp: '2026-12-28T00:05:00Z',
        artifact: 'audits/plan-r5.md',
      },
      {
        event_type: 'CODE_APPROVED',
        event_id: 'evt-code',
        in_reply_to: 'evt-code-req',
        from: 'auditor',
        to: 'impl',
        iteration: 1,
        commit,
        timestamp: '2026-12-28T00:20:00Z',
        artifact: 'audits/code-i1.md',
      },
    ],
    truncated: false,
  };
}

function previewRunArtifacts(runId: string): RunArtifactsView {
  if (!attachedPreviewRuns.has(runId)) {
    return { app_run_id: runId, attached: false, items: [] };
  }
  return {
    app_run_id: runId,
    attached: true,
    items: [
      { artifact_ref: 'launcher.json', label: 'Launcher manifest', category: 'structured', kind: 'fields', exists: true },
      { artifact_ref: 'state.json', label: 'Workflow state', category: 'structured', kind: 'fields', exists: true },
      { artifact_ref: 'requirements.md', label: 'Frozen requirements', category: 'report', kind: 'unavailable', exists: true },
      { artifact_ref: 'plan.md', label: 'Plan', category: 'report', kind: 'unavailable', exists: true },
      { artifact_ref: 'implementation.md', label: 'Implementation report', category: 'report', kind: 'unavailable', exists: true },
      { artifact_ref: 'audits/code-i1.md', label: 'code-i1.md', category: 'report', kind: 'unavailable', exists: true },
    ],
  };
}

function previewReadArtifact(runId: string, ref: string): ArtifactReadView {
  if (ref === 'state.json') {
    return {
      app_run_id: runId,
      artifact_ref: ref,
      label: 'Workflow state',
      kind: 'fields',
      fields: [
        { label: 'Status', value: 'CODE_APPROVED' },
        { label: 'Plan revision', value: '5' },
        { label: 'Code iteration', value: '1' },
      ],
    };
  }
  if (ref === 'launcher.json') {
    return {
      app_run_id: runId,
      artifact_ref: ref,
      label: 'Launcher manifest',
      kind: 'fields',
      fields: [
        { label: 'User story', value: 'A2A-US-013' },
        { label: 'Project', value: 'Demo' },
        { label: 'Review mode', value: 'single' },
        { label: 'Decomposition', value: 'us' },
      ],
    };
  }
  return {
    app_run_id: runId,
    artifact_ref: ref,
    label: ref,
    kind: 'unavailable',
    reason:
      'free-form content has no safe preview representation; the reference is kept, the body is not transmitted',
  };
}

/** The roles a review topology needs, mirroring the daemon. */
function previewRequiredRoles(mode: string): string[] {
  return mode === 'multi'
    ? ['implementer', 'a1', 'a2', 'arbitrator']
    : ['implementer', 'auditor'];
}

/** Evaluate a launch request with the same shape of verdict as the daemon. */
function previewPreflight(request: FlowLaunchRequest): PreflightView {
  const failures: Failure[] = [];
  const project = fixtureFlowProjects.find((p) => p.id === request.project_id) ?? null;
  if (!project) {
    failures.push({ code: 'project_invalid', message: 'Unknown project.' });
  }
  if (request.template_id.trim() === '') {
    failures.push({ code: 'workflow_unknown', message: 'No workflow selected.' });
  } else if (request.manifest_sha256.trim() === '') {
    failures.push({ code: 'workflow_version_conflict', message: 'Workflow revision not pinned.' });
  }
  for (const role of previewRequiredRoles(request.review_mode)) {
    if (!request.roles[role]) {
      failures.push({ code: 'roles_incomplete', message: `Role ${role} is unassigned.` });
    }
  }
  if (request.host_id.trim() === '') {
    failures.push({ code: 'host_unreachable', message: 'No host selected.' });
  }
  return {
    ok: failures.length === 0,
    failures,
    resolved_source: {
      project_id: request.project_id,
      repository: project?.repository ?? '',
      provider_id: null,
      locator: request.spec_source,
      spec_sha256: `preview-${request.spec_source}`,
      base_branch: project?.base_branch ?? '',
      base_sha: 'preview-base',
    },
    manifest_key: `preview-${request.project_id}-${request.template_id}`,
  };
}

/** Evaluate a fixture profile with the same precedence as the daemon. */
function previewStatus(profile: EngineProfileDto, simulateLicenseInvalid: boolean): ProfileTestStatus {
  if (!PREVIEW_AVAILABLE.has(profile.engine)) {
    return 'unavailable';
  }
  if (profile.secret_env && !profile.secret_present) {
    return 'missing_credential';
  }
  if (simulateLicenseInvalid) {
    return 'license_error';
  }
  return 'available';
}

const PREVIEW_MESSAGE: Record<ProfileTestStatus, string> = {
  available: 'engine reachable and credential present',
  unavailable: 'engine is not available',
  missing_credential: 'credential environment variable is not set',
  license_error: 'the engine license is not valid',
};

// --- Skills preview ---

const MAX_CONTENT_BYTES = 256 * 1024;

const STRUCTURE_BODY = '# clean-code-structure\n\nKeep a simple, readable project structure.\n';
const REVIEW_BODY =
  '---\nname: review-spec\ndescription: review against the pinned spec\n---\n\n# review-spec\n\nReview against the pinned specification and concrete evidence.\n';

function previewHash(content: string): string {
  let hash = 0;
  for (let i = 0; i < content.length; i += 1) {
    hash = (hash * 31 + content.charCodeAt(i)) >>> 0;
  }
  return hash.toString(16).padStart(8, '0');
}

// Mirror the daemon's import validation so the preview rejects the same inputs
// with a comparable reason. The real validation is the Rust daemon's.
function skillRejectReason(input: SkillInput): string | null {
  if (!input.name.trim()) return "skill field 'name' must not be empty";
  if (!input.version.trim()) return "skill field 'version' must not be empty";
  if (!input.provenance.reference.trim()) return "skill field 'reference' must not be empty";
  if (new TextEncoder().encode(input.content).length > MAX_CONTENT_BYTES) {
    return `skill content exceeds the maximum of ${MAX_CONTENT_BYTES} bytes`;
  }
  const lines = input.content.split('\n');
  const firstIdx = lines.findIndex((l) => l.trim() !== '');
  if (firstIdx === -1) return 'skill content is malformed: content is empty';
  // A frontmatter delimiter is exactly `---` at the start of the line (column
  // 0); an indented `---` inside a block scalar is content, not a terminator.
  const isDelimiter = (l: string) => /^---[ \t\r]*$/.test(l);
  let bodyStart = firstIdx;
  if (isDelimiter(lines[firstIdx])) {
    const closeRel = lines.slice(firstIdx + 1).findIndex((l) => isDelimiter(l));
    if (closeRel === -1) return 'skill content is malformed: unterminated YAML frontmatter';
    const close = firstIdx + 1 + closeRel;
    const frontmatter = lines.slice(firstIdx + 1, close).join('\n');
    if (!/^\s*name\s*:\s*\S/m.test(frontmatter)) {
      return 'skill content is malformed: YAML frontmatter must declare a non-empty name';
    }
    bodyStart = close + 1;
  }
  const bodyFirst = lines.slice(bodyStart).find((l) => l.trim() !== '');
  if (!bodyFirst || !bodyFirst.trimStart().startsWith('# ')) {
    return 'skill content is malformed: body must start with a level-1 Markdown heading';
  }
  return null;
}

// --- Workflow templates preview fixtures ---
//
// These approximate the daemon so the Workflows screen renders in a browser
// without a backend. Import does not parse an arbitrary manifest here: it
// checks that referenced files are provided and seeds a template from a base
// manifest. The real daemon parses the manifest in full.

interface FixtureVersion {
  revision: number;
  manifest: WorkflowManifest;
  files: Record<string, string>;
  manifestSha: string;
}
interface FixtureTemplate {
  id: string;
  versions: FixtureVersion[];
}

function seedManifest(name: string, reviewMode: string): WorkflowManifest {
  const roleFiles: Record<string, string> =
    reviewMode === 'multi'
      ? { implementer: 'implementer.md', auditor: 'auditor.md', arbitrator: 'arbitrator.md' }
      : { implementer: 'implementer.md', auditor: 'auditor.md' };
  return {
    name,
    version: 1,
    description: 'Peer implementation and independent review of one User Story.',
    initial_state: 'INITIALIZING',
    terminal_states: ['COMPLETED'],
    paused_states: ['BLOCKED'],
    state_owner: 'implementer',
    role_files: roleFiles,
    protocol_file: 'protocol.md',
    parameters: {
      review_mode: {
        config_key: 'orchestration.review_mode',
        default: reviewMode,
        allowed: ['single', 'multi'],
      },
      decomposition: {
        config_key: 'orchestration.decomposition',
        default: 'us',
        allowed: ['us', 'tickets'],
      },
      max_plan_revisions: { config_key: 'orchestration.max_plan_revisions', default: 8 },
      max_iterations: { config_key: 'orchestration.max_iterations', default: 10 },
      outline_auto_writeback: { config_key: 'outline.auto_writeback', default: true },
    },
    states: {
      INITIALIZING: { agent: 'implementer', transitions: { ENVIRONMENT_READY: 'PLANNING' } },
      PLANNING: { agent: 'implementer', transitions: { PLAN_REVIEW_REQUEST: 'PLAN_REVIEW' } },
      PLAN_REVIEW: { agent: 'auditor', transitions: { PLAN_APPROVED: 'COMPLETED' } },
      COMPLETED: { agent: 'implementer' },
      BLOCKED: { agent: 'implementer' },
    },
  };
}

function seedFiles(reviewMode: string): Record<string, string> {
  const files: Record<string, string> = {
    'protocol.md': '# Protocol\n\nCoordination contract.',
    'implementer.md': '# Implementer\n\nImplementation role.',
    'auditor.md': '# Auditor\n\nReview role.',
  };
  if (reviewMode === 'multi') {
    files['arbitrator.md'] = '# Arbitrator\n\nConsolidates verdicts.';
  }
  return files;
}

function freshWorkflowFixtures(): FixtureTemplate[] {
  return [
    {
      id: 'preview-standard',
      versions: [
        {
          revision: 1,
          manifest: seedManifest('Implementation & review', 'single'),
          files: seedFiles('single'),
          manifestSha: 'preview-standard-r1',
        },
      ],
    },
    {
      id: 'preview-multi',
      versions: [
        {
          revision: 1,
          manifest: seedManifest('Multi-review & arbitration', 'multi'),
          files: seedFiles('multi'),
          manifestSha: 'preview-multi-r1',
        },
      ],
    },
  ];
}

let fixtureWorkflows: FixtureTemplate[] = freshWorkflowFixtures();

// --- Local ticket tracker preview fixtures ---

// Stable identity of the single flow the preview reports, mirroring the daemon.
const PREVIEW_FLOW_ID = 'local';

function freshTicketFixtures(): Ticket[] {
  return [
    {
      id: 'preview-t1',
      title: 'Local ticket store',
      state: 'done',
      deps: [],
      run_id: PREVIEW_FLOW_ID,
      acceptance: 'A ticket is created and reopened.',
      created_at_ms: 0,
      updated_at_ms: 0,
    },
    {
      id: 'preview-t2',
      title: 'Dependency graph',
      state: 'in_progress',
      deps: ['preview-t1'],
      run_id: PREVIEW_FLOW_ID,
      acceptance: 'A cyclic dependency is refused.',
      created_at_ms: 0,
      updated_at_ms: 0,
    },
  ];
}

let fixtureTickets: Ticket[] = freshTicketFixtures();

// Preview-side cycle detection, mirroring the daemon so a refused edit shows
// the same reason. Returns the offending ticket id, or null when acyclic.
function previewCycle(tickets: Ticket[]): boolean {
  const byId = new Map(tickets.map((t) => [t.id, t]));
  const mark = new Map<string, number>(); // 1 = on path, 2 = done
  const visit = (id: string): boolean => {
    if (mark.get(id) === 1) return true;
    if (mark.get(id) === 2) return false;
    mark.set(id, 1);
    for (const dep of byId.get(id)?.deps ?? []) {
      if (visit(dep)) return true;
    }
    mark.set(id, 2);
    return false;
  };
  return tickets.some((t) => visit(t.id));
}

function paramDefault(manifest: WorkflowManifest, key: string): string | undefined {
  const value = manifest.parameters?.[key]?.default;
  return typeof value === 'string' ? value : undefined;
}

function previewPipeline(reviewMode: string, decomposition: string): PipelineStage[] {
  const stage = (label: string, review: boolean): PipelineStage => ({ label, review });
  if (decomposition === 'tickets') {
    return [
      stage('Plan', false),
      stage('DAG review', true),
      stage('Fan-out', false),
      stage('Integrate', false),
      stage('Final review', true),
      stage('Writeback', false),
    ];
  }
  if (reviewMode === 'multi') {
    return [
      stage('Plan', false),
      stage('Multi review', true),
      stage('Implement', false),
      stage('Arbitrate', true),
      stage('Writeback', false),
    ];
  }
  return [
    stage('Plan', false),
    stage('Review', true),
    stage('Implement', false),
    stage('Audit', true),
    stage('Writeback', false),
  ];
}

// A compact YAML rendering of a manifest for the read-only display.
function toYaml(value: unknown, indent = 0): string {
  const pad = '  '.repeat(indent);
  if (Array.isArray(value)) {
    if (value.length === 0) return '[]';
    return '\n' + value.map((v) => `${pad}- ${String(v)}`).join('\n');
  }
  if (value && typeof value === 'object') {
    const entries = Object.entries(value as Record<string, unknown>);
    return (
      '\n' +
      entries
        .map(([k, v]) => {
          const rendered =
            v && typeof v === 'object' ? toYaml(v, indent + 1) : ` ${String(v)}`;
          return `${pad}${k}:${rendered}`;
        })
        .join('\n')
    );
  }
  return ` ${String(value)}`;
}

function manifestYaml(manifest: WorkflowManifest): string {
  // Drop the leading newline produced by the object renderer.
  return toYaml(manifest).replace(/^\n/, '');
}

function previewSummary(t: FixtureTemplate): WorkflowSummary {
  const current = t.versions[t.versions.length - 1];
  const reviewMode = paramDefault(current.manifest, 'review_mode') ?? 'single';
  const decomposition = paramDefault(current.manifest, 'decomposition') ?? 'us';
  return {
    id: t.id,
    name: current.manifest.name,
    schema_version: current.manifest.version,
    revision: current.revision,
    review_mode: reviewMode,
    decomposition,
    roles: Object.keys(current.manifest.role_files ?? {}),
    pipeline: previewPipeline(reviewMode, decomposition),
  };
}

function previewDetail(t: FixtureTemplate): WorkflowDetail {
  const current = t.versions[t.versions.length - 1];
  const reviewMode = paramDefault(current.manifest, 'review_mode') ?? 'single';
  const decomposition = paramDefault(current.manifest, 'decomposition') ?? 'us';
  const versions: WorkflowVersionMeta[] = t.versions.map((v) => ({
    revision: v.revision,
    manifest_sha256: v.manifestSha,
    created_at_ms: 0,
  }));
  return {
    id: t.id,
    revision: current.revision,
    manifest: current.manifest,
    manifest_yaml: manifestYaml(current.manifest),
    files: current.files,
    review_mode: reviewMode,
    decomposition,
    roles: Object.keys(current.manifest.role_files ?? {}),
    pipeline: previewPipeline(reviewMode, decomposition),
    versions,
  };
}

// Mirror the daemon's structural validation closely enough for the preview.
function previewValidate(manifest: WorkflowManifest, files: Record<string, string>): string | null {
  if (!manifest.name?.trim()) return "manifest field 'name' must not be empty";
  if (!manifest.protocol_file || !(manifest.protocol_file in files)) {
    return `protocol file '${manifest.protocol_file}' is referenced but not provided`;
  }
  for (const [role, file] of Object.entries(manifest.role_files ?? {})) {
    if (!(file in files)) return `role '${role}' references file '${file}' which is not provided`;
  }
  const states = manifest.states ?? {};
  if (!(manifest.initial_state in states)) {
    return `initial_state '${manifest.initial_state}' is not declared in states`;
  }
  for (const [state, def] of Object.entries(states)) {
    for (const [event, target] of Object.entries(def.transitions ?? {})) {
      if (!(target in states)) {
        return `state '${state}' transition '${event}' targets unknown state '${target}'`;
      }
    }
  }
  for (const [name, param] of Object.entries(manifest.parameters ?? {})) {
    if (param.allowed && !param.allowed.includes(param.default)) {
      return `parameter '${name}' default is not in its allowed set`;
    }
  }
  return null;
}

let fixtureSkills: SkillDetail[] = [
  {
    id: 'preview-structure',
    name: 'clean-code-structure',
    version: '1.2',
    provenance: { origin: 'local', reference: 'clean-code-structure/SKILL.md' },
    description: 'Maintain a simple, readable project structure.',
    content_hash: previewHash(STRUCTURE_BODY),
    engines: [],
    roles: ['implementer'],
    status: 'validated',
    content: STRUCTURE_BODY,
  },
  {
    id: 'preview-review',
    name: 'review-spec',
    version: '2.0',
    provenance: { origin: 'remote', reference: 'review-spec/SKILL.md' },
    description: 'Review against the pinned specification and concrete evidence.',
    content_hash: previewHash(REVIEW_BODY),
    engines: [],
    roles: ['auditor'],
    status: 'pending',
    content: REVIEW_BODY,
  },
];

function toSummary(skill: SkillDetail): SkillSummary {
  return {
    id: skill.id,
    name: skill.name,
    version: skill.version,
    provenance: skill.provenance,
    description: skill.description,
    content_hash: skill.content_hash,
    engines: skill.engines,
    roles: skill.roles,
    status: skill.status,
  };
}

function referencedFiles(yaml: string): string[] {
  const refs = new Set<string>();
  const matches = yaml.matchAll(/:\s*([\w./-]+\.md)\b/g);
  for (const m of matches) refs.add(m[1]);
  return [...refs];
}

// --- Execution hosts and sessions preview fixtures ---
//
// These approximate the daemon so the Execution screen renders in a browser
// without a backend. One local Herdr host is connected with live sessions; one
// remote host is offline, so the screen can show the populated, offline and
// scope-absent states. The real observation is the Rust daemon's.

function freshHostFixtures(): HostView[] {
  return [
    {
      id: 'preview-local',
      name: 'This device',
      kind: 'local',
      executor: 'herdr',
      address: 'This device',
      os: 'Linux',
      worktrees_root: '/ws/worktrees',
      concurrency_limit: 4,
      a2a_scope: 'A2A-US-011',
      executor_version: '0.1.23',
      health: 'connected',
      health_checked_at_ms: Date.now(),
      observed_at_ms: Date.now(),
      used_slots: 2,
      stale: false,
    },
    {
      id: 'preview-remote',
      name: 'studio-linux',
      kind: 'remote',
      executor: 'remote_daemon',
      address: 'studio-linux:8787',
      os: 'Linux',
      worktrees_root: '/srv/worktrees',
      concurrency_limit: 8,
      // No scope configured: the screen shows that no session is authorized.
      a2a_scope: null,
      executor_version: null,
      health: 'offline',
      health_checked_at_ms: null,
      observed_at_ms: null,
      used_slots: 0,
      stale: true,
    },
  ];
}

function freshSessionFixtures(): Record<string, ExecSession[]> {
  const base = (over: Partial<ExecSession>): ExecSession => ({
    id: 'preview-local:t1',
    host_id: 'preview-local',
    terminal_address: 't1',
    run_id: 'a2a-us-011-6071bcb1bd48',
    us: 'A2A-US-011',
    role: 'implementer',
    engine: 'claude',
    model: 'claude-opus-4-8',
    state: 'working',
    last_seen_at_ms: Date.now(),
    exit_reason: null,
    generation: 1,
    worktree: '/ws/worktrees/a2a-us-011',
    synthetic_command: 'claude · implementer · A2A-US-011',
    ...over,
  });
  return {
    'preview-local': [
      base({}),
      base({
        id: 'preview-local:t2',
        terminal_address: 't2',
        role: 'auditor',
        engine: 'codex',
        state: 'idle',
        synthetic_command: 'codex · auditor · A2A-US-011',
      }),
      base({
        id: 'preview-local:t3',
        terminal_address: 't3',
        state: 'exited',
        exit_reason: 'exited 0',
        synthetic_command: 'claude · implementer · A2A-US-011',
      }),
    ],
    'preview-remote': [],
  };
}

const PREVIEW_SCREENS: Record<string, string> = {
  'preview-local:t1':
    'OPENAI_API_KEY=sk-preview0123456789ABCDEFghij\n$ cargo test --workspace\n   Compiling a2a-core\n   Finished test profile\ntest result: ok. 139 passed\n',
  'preview-local:t2': '$ waiting for the next review request\n',
  'preview-local:t3': '$ cargo fmt --check\nok\n[process exited with code 0]\n',
};

let fixtureHosts: HostView[] = freshHostFixtures();
let fixtureSessions: Record<string, ExecSession[]> = freshSessionFixtures();

function previewRedact(text: string): string {
  return text
    .split('\n')
    .map((line) =>
      line.replace(/\b(sk-|ghp_|gho_)[A-Za-z0-9_-]{8,}\b/g, '«redacted»').replace(
        /\b([A-Za-z0-9_]*(?:KEY|TOKEN|SECRET|PASSWORD)[A-Za-z0-9_]*)=(\S+)/gi,
        '$1=«redacted»',
      ),
    )
    .join('\n');
}

// Mirror the daemon's scope authorization in the preview, so a scope change in
// the UI drops the sessions it no longer authorizes and the capacity follows.
function previewInScope(scope: string | null | undefined, s: ExecSession): boolean {
  if (!scope || !scope.trim()) return false;
  const sc = scope.trim();
  if (s.us === sc) return true;
  if (s.us && s.us.startsWith(sc)) return true;
  return !!s.run_id && s.run_id.startsWith(sc);
}

function previewOccupies(state: ExecSession['state']): boolean {
  return state === 'live' || state === 'idle' || state === 'working';
}

function previewScopedSessions(host: HostView): ExecSession[] {
  return (fixtureSessions[host.id] ?? []).filter((s) => previewInScope(host.a2a_scope, s));
}

function previewWithCapacity(host: HostView): HostView {
  return {
    ...host,
    used_slots: previewScopedSessions(host).filter((s) => previewOccupies(s.state)).length,
  };
}

export function devInvoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  switch (cmd) {
    case 'list_hosts':
      return Promise.resolve(fixtureHosts.map(previewWithCapacity) as unknown as T);
    case 'get_host': {
      const host = fixtureHosts.find((h) => h.id === (args?.id as string));
      if (!host) return Promise.reject(new Error('unknown_host'));
      return Promise.resolve(previewWithCapacity(host) as unknown as T);
    }
    case 'create_host': {
      const input = args?.input as HostInput;
      const created: HostView = {
        id: `preview-${Math.random().toString(36).slice(2, 8)}`,
        ...input,
        executor_version: null,
        health: 'unknown',
        health_checked_at_ms: null,
        observed_at_ms: null,
        used_slots: 0,
        stale: true,
      };
      fixtureHosts = [...fixtureHosts, created];
      fixtureSessions[created.id] = [];
      return Promise.resolve(created as unknown as T);
    }
    case 'update_host': {
      const id = args?.id as string;
      // A partial patch: omitted fields keep their value, a null clears an
      // optional one, mirroring the daemon's HostPatch semantics.
      const patch = (args?.patch ?? {}) as Partial<HostInput>;
      const index = fixtureHosts.findIndex((h) => h.id === id);
      if (index === -1) return Promise.reject(new Error('unknown_host'));
      fixtureHosts[index] = { ...fixtureHosts[index], ...patch };
      return Promise.resolve(previewWithCapacity(fixtureHosts[index]) as unknown as T);
    }
    case 'test_host': {
      const id = args?.id as string;
      const index = fixtureHosts.findIndex((h) => h.id === id);
      if (index === -1) return Promise.reject(new Error('unknown_host'));
      const host = fixtureHosts[index];
      // A local Herdr host answers in the preview; a remote host stays offline.
      const connected = host.kind === 'local' && host.executor === 'herdr';
      // A manual test is a health probe: it moves the health-check time, not the
      // capacity-freshness time, so observed_at_ms and stale are left as they are.
      fixtureHosts[index] = {
        ...host,
        health: connected ? 'connected' : 'offline',
        executor_version: connected ? '0.1.23' : null,
        health_checked_at_ms: Date.now(),
      };
      return Promise.resolve(previewWithCapacity(fixtureHosts[index]) as unknown as T);
    }
    case 'host_sessions': {
      const id = args?.id as string;
      const host = fixtureHosts.find((h) => h.id === id);
      if (!host) return Promise.reject(new Error('unknown_host'));
      return Promise.resolve(previewScopedSessions(host) as unknown as T);
    }
    case 'list_sessions':
      return Promise.resolve(
        fixtureHosts.flatMap((h) => previewScopedSessions(h)) as unknown as T,
      );
    case 'get_session': {
      const id = args?.id as string;
      const host = fixtureHosts.find((h) => id.startsWith(`${h.id}:`));
      const session = host
        ? previewScopedSessions(host).find((s) => s.id === id)
        : undefined;
      if (!session) return Promise.reject(new Error('unknown_session'));
      return Promise.resolve(session as unknown as T);
    }
    case 'session_logs': {
      const id = args?.id as string;
      // A readable screen requires an in-scope session, mirroring the daemon.
      const host = fixtureHosts.find((h) => id.startsWith(`${h.id}:`));
      const authorized = host && previewScopedSessions(host).some((s) => s.id === id);
      const raw = authorized ? PREVIEW_SCREENS[id] : undefined;
      if (raw === undefined) return Promise.reject(new Error('unknown_session'));
      const view: SessionLogView = { text: previewRedact(raw), truncated: false };
      return Promise.resolve(view as unknown as T);
    }
    case 'list_skills':
      return Promise.resolve(fixtureSkills.map(toSummary) as unknown as T);
    case 'get_skill': {
      const skill = fixtureSkills.find((s) => s.id === (args?.id as string));
      if (!skill) return Promise.reject(new Error('unknown_skill'));
      return Promise.resolve(skill as unknown as T);
    }
    case 'import_skill': {
      const input = args?.input as SkillInput;
      const reason = skillRejectReason(input);
      if (reason) return Promise.reject(new Error(reason));
      const created: SkillDetail = {
        id: `preview-${Math.random().toString(36).slice(2, 8)}`,
        name: input.name,
        version: input.version,
        provenance: input.provenance,
        description: input.description,
        content_hash: previewHash(input.content),
        engines: input.engines ?? [],
        roles: input.roles ?? [],
        status: 'pending',
        content: input.content,
      };
      fixtureSkills = [...fixtureSkills, created];
      return Promise.resolve(toSummary(created) as unknown as T);
    }
    case 'set_skill_roles': {
      const id = args?.id as string;
      const roles = (args?.roles as Role[]) ?? [];
      const index = fixtureSkills.findIndex((s) => s.id === id);
      if (index === -1) return Promise.reject(new Error('unknown_skill'));
      fixtureSkills[index] = { ...fixtureSkills[index], roles };
      return Promise.resolve(toSummary(fixtureSkills[index]) as unknown as T);
    }
    case 'validate_skill': {
      const id = args?.id as string;
      const index = fixtureSkills.findIndex((s) => s.id === id);
      if (index === -1) return Promise.reject(new Error('unknown_skill'));
      const skill = fixtureSkills[index];
      const result: SkillValidation =
        skill.provenance.origin === 'local'
          ? { status: 'validated', message: 'presence and fingerprint verified' }
          : { status: 'pending', message: 'remote reference not verifiable in this delivery' };
      fixtureSkills[index] = { ...skill, status: result.status };
      return Promise.resolve(result as unknown as T);
    }
    case 'list_engine_types':
      return Promise.resolve(ENGINE_TYPES as unknown as T);
    case 'list_engines':
      return Promise.resolve(fixtureProfiles.slice() as unknown as T);
    case 'create_engine': {
      const input = args?.input as ProfileInput;
      const created: EngineProfileDto = {
        id: `preview-${Math.random().toString(36).slice(2, 8)}`,
        secret_present: false,
        ...input,
      };
      fixtureProfiles.push(created);
      return Promise.resolve(created as unknown as T);
    }
    case 'update_engine': {
      const id = args?.id as string;
      const input = args?.input as ProfileInput;
      const index = fixtureProfiles.findIndex((p) => p.id === id);
      if (index === -1) {
        return Promise.reject(new Error('unknown_engine'));
      }
      const updated: EngineProfileDto = {
        ...fixtureProfiles[index],
        ...input,
      };
      fixtureProfiles[index] = updated;
      return Promise.resolve(updated as unknown as T);
    }
    case 'test_engine': {
      const id = args?.id as string;
      const simulate = Boolean(args?.simulateLicenseInvalid);
      const profile = fixtureProfiles.find((p) => p.id === id);
      if (!profile) {
        return Promise.reject(new Error('unknown_engine'));
      }
      const status = previewStatus(profile, simulate);
      return Promise.resolve({ status, message: PREVIEW_MESSAGE[status] } as unknown as T);
    }
    case 'get_role_assignments':
      return Promise.resolve({ ...fixtureRoles } as unknown as T);
    case 'set_role_assignments': {
      fixtureRoles = { ...(args?.assignments as RoleAssignments) };
      return Promise.resolve({ ...fixtureRoles } as unknown as T);
    }
    case 'list_workflows':
      return Promise.resolve(fixtureWorkflows.map(previewSummary) as unknown as T);
    case 'get_workflow': {
      const t = fixtureWorkflows.find((w) => w.id === args?.id);
      if (!t) return Promise.reject(new Error('unknown_workflow'));
      return Promise.resolve(previewDetail(t) as unknown as T);
    }
    case 'import_workflow': {
      const req = args?.request as ImportWorkflowRequest;
      const refs = referencedFiles(req.manifest_yaml);
      const missing = refs.find((f) => !(f in (req.files ?? {})));
      if (missing) {
        return Promise.reject(new Error(`protocol file '${missing}' is referenced but not provided`));
      }
      const nameMatch = req.manifest_yaml.match(/^\s*name:\s*(.+)$/m);
      const name = nameMatch ? nameMatch[1].trim() : 'Imported workflow';
      const id = `preview-${Math.random().toString(36).slice(2, 8)}`;
      const created: FixtureTemplate = {
        id,
        versions: [
          {
            revision: 1,
            manifest: seedManifest(name, 'single'),
            files: req.files ?? {},
            manifestSha: `${id}-r1`,
          },
        ],
      };
      fixtureWorkflows = [...fixtureWorkflows, created];
      return Promise.resolve(previewDetail(created) as unknown as T);
    }
    case 'list_workflow_versions': {
      const t = fixtureWorkflows.find((w) => w.id === args?.id);
      if (!t) return Promise.reject(new Error('unknown_workflow'));
      return Promise.resolve(previewDetail(t).versions as unknown as T);
    }
    case 'add_workflow_version': {
      const t = fixtureWorkflows.find((w) => w.id === args?.id);
      if (!t) return Promise.reject(new Error('unknown_workflow'));
      const req = args?.request as NewVersionRequest;
      const current = t.versions[t.versions.length - 1];
      if (req.base_revision !== current.revision) {
        return Promise.reject(
          new Error(`expected base revision ${current.revision}, got ${req.base_revision}`),
        );
      }
      const problem = previewValidate(req.manifest, req.files ?? {});
      if (problem) return Promise.reject(new Error(problem));
      const revision = current.revision + 1;
      t.versions.push({
        revision,
        manifest: req.manifest,
        files: req.files ?? {},
        manifestSha: `${t.id}-r${revision}`,
      });
      return Promise.resolve(previewDetail(t) as unknown as T);
    }
    case 'validate_workflow': {
      const t = fixtureWorkflows.find((w) => w.id === args?.id);
      if (!t) return Promise.reject(new Error('unknown_workflow'));
      const req = args?.request as WorkflowBodyRequest;
      const problem = previewValidate(req.manifest, req.files ?? {});
      const outcome: ValidationOutcome = problem
        ? { valid: false, message: problem }
        : { valid: true };
      return Promise.resolve(outcome as unknown as T);
    }
    case 'get_state':
      return Promise.resolve({
        state: 'idle',
        cursor: 0,
        flow_id: PREVIEW_FLOW_ID,
      } as StateView as unknown as T);
    case 'get_preferences':
      return Promise.resolve({ ...fixturePreferences } as unknown as T);
    case 'update_preferences': {
      const patch = (args?.patch ?? {}) as PreferencesPatch;
      fixturePreferences = {
        ...fixturePreferences,
        ...patch,
        notifications: patch.notifications ?? fixturePreferences.notifications,
      };
      return Promise.resolve({ ...fixturePreferences } as unknown as T);
    }
    case 'get_diagnostics': {
      const hosts: HostDiagnostic[] = fixtureHosts.map((h) => ({
        id: h.id,
        kind: h.kind,
        executor: h.executor,
        health: h.health,
        concurrency_limit: h.concurrency_limit,
        used_slots: previewWithCapacity(h).used_slots,
        stale: h.stale,
        health_checked_at_ms: h.health_checked_at_ms ?? null,
        observed_at_ms: h.observed_at_ms ?? null,
      }));
      const report: DiagnosticsReport = {
        reachable: true,
        app: 'A2A Studio',
        daemon_version: '0.1.0',
        protocol_version: 1,
        flow_state: 'idle',
        cursor: 0,
        host_count: hosts.length,
        hosts,
        generated_at_ms: Date.now(),
      };
      return Promise.resolve(report as unknown as T);
    }
    case 'export_workspace': {
      const report: WorkspaceExport = {
        schema_version: 1,
        generated_at_ms: Date.now(),
        app: 'A2A Studio',
        daemon_version: '0.1.0',
        preferences: { ...fixturePreferences },
        project_ids: fixtureFlowProjects.map((p) => p.id),
        skill_ids: fixtureSkills.map((s) => s.id),
        hosts: fixtureHosts.map((h) => ({
          id: h.id,
          kind: h.kind,
          executor: h.executor,
          health: h.health,
          concurrency_limit: h.concurrency_limit,
          used_slots: previewWithCapacity(h).used_slots,
          stale: h.stale,
          health_checked_at_ms: h.health_checked_at_ms ?? null,
          observed_at_ms: h.observed_at_ms ?? null,
        })),
        agents: fixtureProfiles.map((p) => ({
          id: p.id,
          engine: p.engine,
          secret_present: p.secret_present,
        })),
        templates: fixtureWorkflows.map((t) => ({
          id: t.id,
          revision: t.versions[t.versions.length - 1].revision,
          version_count: t.versions.length,
        })),
        flows: fixtureFlows.map((f) => ({
          run_id: f.run_id,
          flow_id: f.flow_id,
          state: f.state,
          review_mode: f.review_mode,
          decomposition: f.decomposition,
        })),
      };
      return Promise.resolve(report as unknown as T);
    }
    case 'get_storage_overview': {
      const usage: StorageUsage = {
        active_bytes: 48_128,
        reclaimable_bytes: 2_048,
        reclaimable_count: 2,
      };
      return Promise.resolve(usage as unknown as T);
    }
    case 'reclaim_storage': {
      const reclaim: StorageReclaim = {
        removed: 1,
        kept: 1,
        skipped: 0,
        freed_bytes: 1_024,
      };
      return Promise.resolve(reclaim as unknown as T);
    }
    case 'list_tickets': {
      const runId = (args?.runId as string | null) ?? null;
      const rows = runId ? fixtureTickets.filter((t) => t.run_id === runId) : fixtureTickets;
      return Promise.resolve(rows.slice() as unknown as T);
    }
    case 'get_ticket': {
      const t = fixtureTickets.find((x) => x.id === (args?.id as string));
      if (!t) return Promise.reject(new Error('unknown_ticket'));
      return Promise.resolve(t as unknown as T);
    }
    case 'create_ticket': {
      const input = args?.input as TicketInput;
      const runId = input.run_id && input.run_id.trim() !== '' ? input.run_id.trim() : null;
      if (runId && runId !== PREVIEW_FLOW_ID) return Promise.reject(new Error('unknown_flow'));
      const created: Ticket = {
        id: `preview-${Math.random().toString(36).slice(2, 8)}`,
        title: input.title,
        state: input.state ?? 'todo',
        deps: input.deps ?? [],
        run_id: runId,
        acceptance: input.acceptance ?? '',
        created_at_ms: 0,
        updated_at_ms: 0,
      };
      const candidate = [...fixtureTickets, created];
      const unknown = created.deps.find((d) => !candidate.some((t) => t.id === d));
      if (unknown) return Promise.reject(new Error('unknown_dependency'));
      if (previewCycle(candidate)) return Promise.reject(new Error('dependency_cycle'));
      fixtureTickets = candidate;
      return Promise.resolve(created as unknown as T);
    }
    case 'update_ticket': {
      const id = args?.id as string;
      const patch = args?.patch as TicketPatch;
      const index = fixtureTickets.findIndex((t) => t.id === id);
      if (index === -1) return Promise.reject(new Error('unknown_ticket'));
      const current = fixtureTickets[index];
      const nextRunId =
        patch.run_id === undefined
          ? current.run_id
          : patch.run_id && patch.run_id.trim() !== ''
            ? patch.run_id.trim()
            : null;
      if (nextRunId && nextRunId !== PREVIEW_FLOW_ID) {
        return Promise.reject(new Error('unknown_flow'));
      }
      const updated: Ticket = {
        ...current,
        title: patch.title ?? current.title,
        state: patch.state ?? current.state,
        deps: patch.deps ?? current.deps,
        acceptance: patch.acceptance ?? current.acceptance,
        run_id: nextRunId,
      };
      const candidate = fixtureTickets.map((t) => (t.id === id ? updated : t));
      const unknown = updated.deps.find((d) => !candidate.some((t) => t.id === d));
      if (unknown) return Promise.reject(new Error('unknown_dependency'));
      if (previewCycle(candidate)) return Promise.reject(new Error('dependency_cycle'));
      fixtureTickets = candidate;
      return Promise.resolve(updated as unknown as T);
    }
    case 'delete_ticket': {
      const id = args?.id as string;
      if (!fixtureTickets.some((t) => t.id === id)) {
        return Promise.reject(new Error('unknown_ticket'));
      }
      if (fixtureTickets.some((t) => t.id !== id && t.deps.includes(id))) {
        return Promise.reject(new Error('ticket_referenced'));
      }
      fixtureTickets = fixtureTickets.filter((t) => t.id !== id);
      return Promise.resolve(undefined as unknown as T);
    }
    case 'open_session':
      return Promise.resolve({
        session_id: 'preview',
        protocol_version: 1,
        state: 'idle',
        cursor: 0,
      } as SessionHandshake as unknown as T);
    case 'list_projects':
      return Promise.resolve(fixtureFlowProjects.slice() as unknown as T);
    case 'flow_preflight':
    case 'flow_dry_run':
      return Promise.resolve(
        previewPreflight(args?.request as FlowLaunchRequest) as unknown as T,
      );
    case 'flow_launch': {
      const request = args?.request as FlowLaunchRequest;
      const preflight = previewPreflight(request);
      // A launch must carry the confirmation a dry run captured, and it must
      // still match the current resolution, like the daemon.
      const prepared = request.prepared_source ?? null;
      const current = preflight.resolved_source;
      const drifted =
        !prepared ||
        prepared.spec_sha256 !== current.spec_sha256 ||
        prepared.base_sha !== current.base_sha ||
        prepared.locator !== current.locator;
      if (drifted) {
        preflight.ok = false;
        preflight.failures = [
          ...preflight.failures,
          {
            code: 'source_changed',
            message: prepared
              ? 'The source changed since the dry run; run a dry run again.'
              : 'The launch was not prepared; run a dry run first.',
          },
        ];
      }
      if (!preflight.ok) {
        const outcome: LaunchOutcome = { launched: false, run: null, preflight };
        return Promise.resolve(outcome as unknown as T);
      }
      const run: FlowRunView = {
        run_id: `preview-run-${fixtureFlows.length + 1}`,
        flow_id: PREVIEW_FLOW_ID,
        state: 'running',
        project_id: request.project_id,
        review_mode: request.review_mode,
        decomposition: request.decomposition,
        host_id: request.host_id,
        template_id: request.template_id,
        template_revision: request.template_revision,
        launched_at_ms: 0,
      };
      fixtureFlows = [...fixtureFlows, run];
      const outcome: LaunchOutcome = { launched: true, run, preflight: null };
      return Promise.resolve(outcome as unknown as T);
    }
    case 'list_flows':
      return Promise.resolve(fixtureFlows.slice() as unknown as T);
    case 'flow_cycle': {
      const runId = args?.runId as string;
      return Promise.resolve(previewReviewCycle(runId) as unknown as T);
    }
    case 'flow_audits': {
      const runId = args?.runId as string;
      return Promise.resolve(previewMultiAudit(runId) as unknown as T);
    }
    case 'overview':
      return Promise.resolve(previewOverview() as unknown as T);
    case 'flow_events':
      return Promise.resolve(previewRunEvents(args?.runId as string) as unknown as T);
    case 'flow_artifacts':
      return Promise.resolve(previewRunArtifacts(args?.runId as string) as unknown as T);
    case 'read_artifact':
      return Promise.resolve(
        previewReadArtifact(args?.runId as string, args?.artifactRef as string) as unknown as T,
      );
    case 'attach_flow_run': {
      const runId = args?.runId as string;
      const dir = (args?.runDirectory as string) ?? '';
      if (dir.trim() === '') {
        return Promise.reject({
          code: 'path_not_allowed',
          message: 'Choose the canonical run directory to attach.',
        });
      }
      attachedPreviewRuns.add(runId);
      return Promise.resolve(previewReviewCycle(runId) as unknown as T);
    }
    case 'flow_lifecycle': {
      const runId = args?.runId as string;
      const command = args?.command as ControlCommand;
      const expected = args?.expectedVersion as number;
      const current = previewRunLifecycle(runId);
      if (expected !== current.cursor) {
        return Promise.reject({
          kind: 'api',
          code: 'stale',
          message: `The run has advanced; its current version is ${current.cursor}.`,
        });
      }
      if (current.state === 'stopped') {
        return Promise.reject({ kind: 'api', code: 'terminal', message: 'The flow is stopped.' });
      }
      // The run-scoped Resume route consumes a Complete recovery (D1/D3). It is
      // Complete only once the run is attached and its published action has been
      // honored by the coordinator; attachment alone (before the receipt) leaves
      // it Incomplete, so the route refuses, matching the daemon. Pause and
      // Cancel do not reconcile.
      if (command === 'resume' && previewRecoveryResult(runId).result !== 'complete') {
        return Promise.reject({
          kind: 'api',
          code: 'reconciliation_incomplete',
          message: 'Recovery is not complete for this run; reconcile before resuming.',
        });
      }
      const next: FlowState =
        command === 'pause' ? 'paused' : command === 'resume' ? 'running' : 'stopped';
      const allowed =
        (command === 'pause' && current.state === 'running') ||
        (command === 'resume' && current.state === 'paused') ||
        command === 'cancel';
      if (!allowed) {
        return Promise.reject({
          kind: 'api',
          code: 'invalid_transition',
          message: 'The command is not allowed in the current state.',
        });
      }
      const cursor = current.cursor + 1;
      const action: ControlActionView = {
        action_id: `preview-action-${cursor}`,
        command,
        applicable_at_cursor: cursor,
        status: 'accepted',
      };
      previewLifecycle.set(runId, {
        state: next,
        cursor,
        action,
        cancelledFrom: command === 'cancel' ? current.state : current.cancelledFrom,
        cancelReason:
          command === 'cancel' ? ((args?.reason as string | null) ?? null) : current.cancelReason,
      });
      const view: LifecycleActionView = {
        action_id: action.action_id,
        status: 'accepted',
        applicable_at_cursor: cursor,
        state: next,
        cursor,
      };
      return Promise.resolve(view as unknown as T);
    }
    case 'flow_control': {
      const runId = args?.runId as string;
      const attached = attachedPreviewRuns.has(runId);
      const action = previewCurrentAction(runId);
      const view: ControlView =
        attached && action
          ? {
              run_id: runId,
              canonical_run_id: PREVIEW_CANONICAL_RUN,
              action,
              no_applicable_action: false,
            }
          : { run_id: runId, no_applicable_action: true };
      return Promise.resolve(view as unknown as T);
    }
    case 'flow_recovery': {
      const runId = args?.runId as string;
      const current = previewRunLifecycle(runId);
      const attached = attachedPreviewRuns.has(runId);
      const { result, resume_condition } = previewRecoveryResult(runId);
      const view: RecoveryView = {
        run_id: runId,
        state: current.state,
        cursor: current.cursor,
        attached,
        canonical_run_id: attached ? PREVIEW_CANONICAL_RUN : undefined,
        pending_demand: 'none',
        journal_repaired_bytes: 0,
        pending_action: previewCurrentAction(runId),
        cancellation:
          current.state === 'stopped'
            ? {
                reason: current.cancelReason ?? null,
                previous_state: current.cancelledFrom ?? 'running',
              }
            : undefined,
        inventory: 'observed',
        sessions: [],
        result,
        resume_condition,
      };
      return Promise.resolve(view as unknown as T);
    }
    case 'conclude_flow': {
      const runId = args?.runId as string;
      const target = args?.target as string;
      if (target !== PREVIEW_WRITEBACK_TARGET) {
        return Promise.reject({
          code: 'writeback_target_unauthorized',
          message: 'The target is not the run’s authorized Outline document.',
        });
      }
      // The harness has not published yet, so the cycle cannot conclude.
      void runId;
      return Promise.reject({
        code: 'writeback_pending',
        message: 'The writeback is required but the harness has not published it yet.',
      });
    }
    default:
      return Promise.reject(new Error(`no preview fixture for command ${cmd}`));
  }
}
