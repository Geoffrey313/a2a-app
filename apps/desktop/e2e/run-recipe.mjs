// Executable browser recipe for the Providers (local specification), Projects
// and Onboarding (workspace setup) views.
//
// It serves the production bundle in apps/desktop/dist, stubs the Tauri IPC
// boundary in the page (so the real React views run with no native shell), and
// drives the actual UI through the approved parcours: for Providers, resolve a
// disposable Markdown fixture, attach it, and trigger the explicit not-found
// error; for Projects, show the seeded list, select a project and relay a
// validated launch into the New Flow entry. Screenshots and assertions run in
// Light and Dark. A final pass shows an existing attachment surfaced on load.
// The stub honours the real IPC command contracts; the binding to the real
// daemon is covered by the native Tauri IPC tests.
//
// Prerequisites: `pnpm run build` (produces dist/) and a Chromium for
// Playwright (`pnpm exec playwright install chromium`).
//
// Output directory: $US006_EVIDENCE_DIR, else apps/desktop/e2e/.evidence.

import { chromium, expect } from '@playwright/test';
import { createServer } from 'node:http';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { dirname, extname, join, resolve } from 'node:path';
import { tmpdir } from 'node:os';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const appRoot = resolve(here, '..');
const distDir = join(appRoot, 'dist');
const outDir = process.env.US006_EVIDENCE_DIR
  ? resolve(process.env.US006_EVIDENCE_DIR)
  : join(here, '.evidence');

if (!existsSync(join(distDir, 'index.html'))) {
  console.error('dist/index.html not found. Run `pnpm run build` first.');
  process.exit(1);
}

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.json': 'application/json',
};

// Minimal static server for the built bundle. Root-absolute asset paths need an
// HTTP origin; file:// cannot serve them.
function serve() {
  return new Promise((resolveServer) => {
    const server = createServer(async (req, res) => {
      try {
        const path = decodeURIComponent((req.url ?? '/').split('?')[0]);
        const rel = path === '/' ? 'index.html' : path.replace(/^\/+/, '');
        const file = join(distDir, rel);
        if (!file.startsWith(distDir)) {
          res.statusCode = 403;
          res.end('forbidden');
          return;
        }
        const target = existsSync(file) ? file : join(distDir, 'index.html');
        const body = await readFile(target);
        res.setHeader('content-type', MIME[extname(target)] ?? 'application/octet-stream');
        res.end(body);
      } catch {
        res.statusCode = 500;
        res.end('error');
      }
    });
    server.listen(0, '127.0.0.1', () => resolveServer(server));
  });
}

// Injected before any app code: a fake Tauri runtime answering the IPC commands
// the view issues, from a fixture derived from a real disposable file. It tracks
// the attachment like the daemon would, and a source containing "missing" models
// CA-02. `fixture.preattached` seeds an attachment to show on load.
function tauriStub(fixture) {
  let attached = fixture.preattached
    ? { id: fixture.source, title: fixture.title, source: fixture.source }
    : null;
  let nextId = 0;
  const callbacks = {};
  // Local ticket tracker state, mirroring the daemon: a stable flow id, cycle
  // refusal and refusal to delete a still-referenced ticket.
  const LOCAL_FLOW = 'local';
  let tickets = (fixture.tickets ?? []).map((t) => ({ ...t }));
  // Launched flows, appended by a successful launch and read by Active flows.
  let flows = (fixture.flows ?? []).map((f) => ({ ...f }));
  // Runs attached to a canonical review directory, read by flow_cycle.
  const attachedRuns = new Set();
  const WRITEBACK_TARGET = 'doc-preview';
  const reviewCycle = (runId) => {
    // A daemon that cannot serve the cycle read: the inspector must show the
    // failure, not a perpetual "Loading the cycle…".
    if (fixture.failCycle) {
      throw new Error('cycle unavailable');
    }
    if (!attachedRuns.has(runId)) {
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
        {
          phase: 'implementation',
          status: 'done',
          evidence: [
            {
              phase: 'implementation',
              kind: 'implementation',
              iteration: 1,
              commit,
              request_event_id: 'evt-code-req',
              report_ref: 'implementation.md',
              stale: false,
            },
          ],
        },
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
              stale: false,
            },
          ],
        },
        { phase: 'writeback', status: 'in_progress' },
      ],
      writeback: { enabled: true, authorized_target: WRITEBACK_TARGET, outcome: 'pending' },
    };
  };
  const requiredRoles = (mode) =>
    mode === 'multi' ? ['implementer', 'a1', 'a2', 'arbitrator'] : ['implementer', 'auditor'];
  const preflightOf = (request) => {
    const failures = [];
    const project = (fixture.projects ?? []).find((p) => p.id === request.project_id);
    if (!project) failures.push({ code: 'project_invalid', message: 'Unknown project.' });
    if (!request.template_id) {
      failures.push({ code: 'workflow_unknown', message: 'No workflow selected.' });
    } else if (!request.manifest_sha256) {
      failures.push({ code: 'workflow_version_conflict', message: 'Workflow revision not pinned.' });
    }
    for (const role of requiredRoles(request.review_mode)) {
      if (!request.roles?.[role]) {
        failures.push({ code: 'roles_incomplete', message: `Role ${role} is unassigned.` });
      }
    }
    if (!request.host_id) failures.push({ code: 'host_unreachable', message: 'No host selected.' });
    return {
      ok: failures.length === 0,
      failures,
      resolved_source: {
        project_id: request.project_id ?? '',
        repository: project?.repository ?? '',
        provider_id: null,
        locator: request.spec_source ?? '',
        spec_sha256: `preview-${request.spec_source ?? ''}`,
        base_branch: project?.base_branch ?? '',
        base_sha: 'preview-base',
      },
      manifest_key: `preview-${request.project_id}-${request.template_id}`,
    };
  };
  const hasCycle = (set) => {
    const byId = new Map(set.map((t) => [t.id, t]));
    const mark = new Map();
    const visit = (id) => {
      if (mark.get(id) === 1) return true;
      if (mark.get(id) === 2) return false;
      mark.set(id, 1);
      for (const d of byId.get(id)?.deps ?? []) if (visit(d)) return true;
      mark.set(id, 2);
      return false;
    };
    return set.some((t) => visit(t.id));
  };
  const normRun = (v) => (v && String(v).trim() !== '' ? String(v).trim() : null);

  // A2A-US-014 live reads. The artifact index and the event list grow after a
  // fixed delay, with no user action, so the periodic re-read proves CA-01: a
  // newly available artifact and a new event appear without a click. The reveal
  // is wall-clock based so the transition is deterministic in the recipe.
  const stubStart = Date.now();
  const REVEAL_AT_MS = stubStart + 3000;
  const toRef = (f) => ({
    run_id: f.run_id,
    project_id: f.project_id,
    state: f.state,
    launched_at_ms: f.launched_at_ms,
  });
  const overviewView = () => {
    const counts = { total: flows.length, idle: 0, running: 0, paused: 0, stopped: 0 };
    for (const f of flows) {
      if (f.state === 'running') counts.running += 1;
      else if (f.state === 'paused') counts.paused += 1;
      else if (f.state === 'stopped') counts.stopped += 1;
      else counts.idle += 1;
    }
    const hostsArr = fixture.hosts ?? [];
    const sessionsArr = Object.values(fixture.sessions ?? {}).flat();
    const recent = flows
      .slice()
      .sort((a, b) => b.launched_at_ms - a.launched_at_ms)
      .slice(0, 8)
      .map(toRef);
    return {
      flows: counts,
      action_required: fixture.overviewAction ?? [],
      in_progress: flows.filter((f) => f.state === 'running').map(toRef),
      recent,
      hosts: {
        total: hostsArr.length,
        connected: hostsArr.filter((h) => h.health === 'connected').length,
        unreachable: hostsArr.filter((h) => h.health === 'offline' || h.health === 'unreachable')
          .length,
        stale: hostsArr.filter((h) => h.stale).length,
      },
      sessions_working: sessionsArr.filter((s) => s.state === 'working').length,
      edition: {
        name: 'Local',
        mode: 'local-first',
        integrated: true,
        note: 'Local execution. \u201cIntegrated\u201d does not mean deployed.',
      },
    };
  };
  const runEvents = (runId) => {
    // A daemon that cannot serve the events read, while the cycle stays
    // available: every events read fails, so the first read has no prior value
    // and the Events tab must show the failure rather than an empty result.
    if (fixture.failEvents) {
      throw new Error('events unavailable');
    }
    if (!attachedRuns.has(runId)) {
      return { app_run_id: runId, attached: false, events: [], truncated: false };
    }
    const events = [
      {
        event_type: 'PLAN_APPROVED',
        event_id: 'evt-plan',
        from: 'auditor',
        to: 'impl',
        plan_revision: 1,
        timestamp: '2026-12-28T00:00:00Z',
        artifact: 'audits/plan-r1.md',
      },
    ];
    if (Date.now() >= REVEAL_AT_MS) {
      events.push({
        event_type: 'CODE_APPROVED',
        event_id: 'evt-code',
        from: 'auditor',
        to: 'impl',
        iteration: 1,
        commit: 'a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0',
        timestamp: '2026-12-28T00:20:00Z',
        artifact: 'audits/code-i1.md',
      });
    }
    return { app_run_id: runId, attached: true, events, truncated: false };
  };
  const runArtifacts = (runId) => {
    if (!attachedRuns.has(runId)) {
      return { app_run_id: runId, attached: false, items: [] };
    }
    const items = [
      { artifact_ref: 'state.json', label: 'Workflow state', category: 'structured', kind: 'fields', exists: true },
      {
        artifact_ref: 'implementation.md',
        label: 'Implementation report',
        category: 'report',
        kind: 'unavailable',
        exists: true,
      },
    ];
    if (Date.now() >= REVEAL_AT_MS) {
      items.push({
        artifact_ref: 'audits/code-i1.md',
        label: 'code-i1.md',
        category: 'report',
        kind: 'unavailable',
        exists: true,
      });
    }
    return { app_run_id: runId, attached: true, items };
  };
  const readArtifact = (runId, ref) => {
    if (ref === 'state.json') {
      return {
        app_run_id: runId,
        artifact_ref: ref,
        label: 'Workflow state',
        kind: 'fields',
        fields: [
          { label: 'Status', value: 'CODE_APPROVED' },
          { label: 'Plan revision', value: '1' },
        ],
      };
    }
    // Every prose body is unavailable: the reference is kept, no body is sent.
    return {
      app_run_id: runId,
      artifact_ref: ref,
      label: ref,
      kind: 'unavailable',
      reason: 'free-form content has no safe preview; the body is not transmitted',
    };
  };

  window.__TAURI_INTERNALS__ = {
    transformCallback(cb) {
      const id = (nextId += 1);
      callbacks[id] = cb;
      return id;
    },
    async invoke(cmd, args = {}) {
      switch (cmd) {
        case 'plugin:event|listen':
          return 0;
        case 'plugin:event|unlisten':
          return null;
        case 'open_session':
          return { session_id: 'preview', protocol_version: 1, state: 'idle', cursor: 0 };
        case 'get_state':
          return { state: 'idle', cursor: 0, flow_id: LOCAL_FLOW };
        case 'list_tickets': {
          const runId = args.runId ?? null;
          return runId ? tickets.filter((t) => t.run_id === runId) : tickets.slice();
        }
        case 'get_ticket': {
          const t = tickets.find((x) => x.id === args.id);
          if (!t) throw 'unknown_ticket: no such ticket';
          return t;
        }
        case 'create_ticket': {
          const input = args.input ?? {};
          const created = {
            id: `t-${(nextId += 1)}`,
            title: input.title,
            state: input.state ?? 'todo',
            deps: input.deps ?? [],
            run_id: normRun(input.run_id),
            acceptance: input.acceptance ?? '',
            created_at_ms: 0,
            updated_at_ms: 0,
          };
          if (created.run_id && created.run_id !== LOCAL_FLOW)
            throw 'unknown_flow: no flow has that id';
          const candidate = [...tickets, created];
          if (created.deps.some((d) => !candidate.some((t) => t.id === d)))
            throw 'unknown_dependency: a dependency does not exist';
          if (hasCycle(candidate)) throw 'dependency_cycle: dependencies form a cycle';
          tickets = candidate;
          return created;
        }
        case 'update_ticket': {
          const patch = args.patch ?? {};
          const index = tickets.findIndex((t) => t.id === args.id);
          if (index === -1) throw 'unknown_ticket: no such ticket';
          const cur = tickets[index];
          const updated = {
            ...cur,
            title: patch.title ?? cur.title,
            state: patch.state ?? cur.state,
            deps: patch.deps ?? cur.deps,
            acceptance: patch.acceptance ?? cur.acceptance,
            run_id: patch.run_id === undefined ? cur.run_id : normRun(patch.run_id),
          };
          if (updated.run_id && updated.run_id !== LOCAL_FLOW)
            throw 'unknown_flow: no flow has that id';
          const candidate = tickets.map((t) => (t.id === cur.id ? updated : t));
          if (updated.deps.some((d) => !candidate.some((t) => t.id === d)))
            throw 'unknown_dependency: a dependency does not exist';
          if (hasCycle(candidate)) throw 'dependency_cycle: dependencies form a cycle';
          tickets = candidate;
          return updated;
        }
        case 'delete_ticket': {
          if (!tickets.some((t) => t.id === args.id)) throw 'unknown_ticket: no such ticket';
          if (tickets.some((t) => t.id !== args.id && t.deps.includes(args.id)))
            throw 'ticket_referenced: another ticket depends on it';
          tickets = tickets.filter((t) => t.id !== args.id);
          return null;
        }
        case 'events_since':
          return [];
        case 'resolve_spec':
          if (String(args.source).includes('missing')) {
            throw 'spec_not_found: no specification at that path';
          }
          return {
            id: fixture.source,
            title: fixture.title,
            source: fixture.source,
            preview: {
              title: fixture.title,
              excerpt: fixture.excerpt,
              line_count: fixture.line_count,
              byte_len: fixture.byte_len,
              truncated: fixture.truncated,
            },
          };
        case 'attach_spec':
          attached = { id: fixture.source, title: fixture.title, source: args.source };
          return attached;
        case 'get_attached_spec':
          return { attached };
        case 'list_projects':
          return fixture.projects ?? [];
        case 'get_project':
          return (fixture.projects ?? []).find((p) => p.id === args.id) ?? null;
        case 'validate_project':
          return null;
        case 'project_launch_intent': {
          const project = (fixture.projects ?? []).find((p) => p.id === args.id);
          return project
            ? {
                project_id: project.id,
                repository: project.repository,
                base_branch: project.base_branch,
              }
            : null;
        }
        case 'list_hosts':
          return fixture.hosts ?? [];
        case 'get_host':
          return (fixture.hosts ?? []).find((hostEntry) => hostEntry.id === args.id) ?? null;
        case 'host_sessions':
          return (fixture.sessions ?? {})[args.id] ?? [];
        case 'test_host': {
          const hostEntry = (fixture.hosts ?? []).find((entry) => entry.id === args.id);
          if (!hostEntry) return null;
          const connected = hostEntry.kind === 'local' && hostEntry.executor === 'herdr';
          return {
            ...hostEntry,
            health: connected ? 'connected' : 'offline',
            executor_version: connected ? '0.1.23' : null,
            stale: false,
          };
        }
        case 'session_logs': {
          // The stub stands in for the daemon, which redacts before returning;
          // the fixture screen text is therefore already redacted.
          const text = (fixture.screens ?? {})[args.id];
          if (text === undefined) throw 'unknown_session: no session has that id';
          return { text, truncated: false };
        }
        case 'confirm_workspace_folder':
          return { root: args.path };
        case 'select_workspace_target':
          return {
            root: args.path,
            config_path: `${args.path}/.a2a/config.yaml`,
            data_dir: `${args.path}/.a2a/daemon-state`,
            config_exists: false,
          };
        case 'create_workspace':
          return {
            config_path: '/home/you/ws/.a2a/config.yaml',
            data_dir: '/home/you/ws/.a2a/daemon-state',
            project: {
              id: 'first',
              name: args.draft?.first_project?.name ?? 'First Project',
              repository: args.draft?.first_project?.repository ?? '',
              base_branch: args.draft?.first_project?.base_branch ?? 'main',
              scope: { allowed_providers: [] },
              bindings: [],
              worktrees: [],
              created_at_ms: 0,
              updated_at_ms: 0,
            },
          };
        case 'preview_workspace_import':
          return {
            version: 1,
            migration_needed: false,
            preserved_sections: ['workspace'],
            projects_count: 0,
            has_started_flow: false,
            last_cursor: null,
            resume_verified: false,
            data_dir: '/home/you/ws/.a2a/daemon-state',
          };
        case 'import_workspace':
          return {
            from_version: 1,
            to_version: 1,
            migrated: false,
            backup_path: null,
            preserved_keys: ['workspace'],
            config_path: '/home/you/ws/.a2a/config.yaml',
            data_dir: '/home/you/ws/.a2a/daemon-state',
          };
        case 'read_workspace_settings':
          return {
            name: null,
            implementer: null,
            auditor: null,
            spec_provider: null,
            tracker: null,
            execution: null,
          };
        case 'list_workflows':
          return fixture.workflows ?? [];
        case 'get_workflow': {
          const detail = (fixture.workflows ?? []).find((w) => w.id === args.id);
          if (!detail) throw 'unknown_workflow: no such workflow';
          return {
            ...detail,
            manifest: {},
            manifest_yaml: '',
            files: {},
            versions: [
              { revision: detail.revision, manifest_sha256: `sha-${detail.id}`, created_at_ms: 0 },
            ],
          };
        }
        case 'list_engines':
          return fixture.engines ?? [];
        case 'list_engine_types':
          return [];
        case 'get_role_assignments':
          return fixture.roleAssignments ?? {};
        case 'flow_preflight':
        case 'flow_dry_run':
          return preflightOf(args.request ?? {});
        case 'flow_launch': {
          const request = args.request ?? {};
          const preflight = preflightOf(request);
          // The launch must carry the dry run's confirmation and still match it.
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
          if (!preflight.ok) return { launched: false, run: null, preflight };
          const run = {
            run_id: `preview-run-${flows.length + 1}`,
            flow_id: LOCAL_FLOW,
            state: 'running',
            project_id: request.project_id,
            review_mode: request.review_mode,
            decomposition: request.decomposition,
            host_id: request.host_id,
            template_id: request.template_id,
            template_revision: request.template_revision,
            launched_at_ms: 0,
          };
          flows = [...flows, run];
          return { launched: true, run, preflight: null };
        }
        case 'list_flows':
          return flows.slice();
        case 'overview':
          return overviewView();
        case 'flow_events':
          return runEvents(args.runId);
        case 'flow_artifacts':
          return runArtifacts(args.runId);
        case 'read_artifact':
          return readArtifact(args.runId, args.artifactRef);
        case 'list_sessions':
          return Object.values(fixture.sessions ?? {}).flat();
        case 'flow_cycle':
          return reviewCycle(args.runId);
        case 'attach_flow_run': {
          const dir = (args.runDirectory ?? '').trim();
          if (dir === '') throw 'path_not_allowed: choose the canonical run directory';
          attachedRuns.add(args.runId);
          return reviewCycle(args.runId);
        }
        case 'conclude_flow': {
          if (args.target !== WRITEBACK_TARGET) {
            throw 'writeback_target_unauthorized: not the authorized Outline document';
          }
          // The harness has not published the writeback yet, so the run cannot
          // conclude: the app reflects the wait rather than inventing a result.
          throw 'writeback_pending: the harness has not published the writeback yet';
        }
        default:
          return null;
      }
    },
  };
}

async function capture(page, name) {
  await mkdir(outDir, { recursive: true });
  const file = join(outDir, name);
  await page.screenshot({ path: file, fullPage: true });
  console.log(`captured ${file}`);
}

async function expectText(locator, needle) {
  await locator.waitFor();
  const text = await locator.innerText();
  if (!text.includes(needle)) {
    throw new Error(`expected "${needle}" in element text, got: ${text}`);
  }
}

async function main() {
  // Disposable Markdown fixture on disk; its content drives the stubbed preview.
  const fixtureDir = await mkdtemp(join(tmpdir(), 'us006-fixture-'));
  const fixturePath = join(fixtureDir, 'example.md');
  const content =
    '# Example Local Specification\n\n' +
    '- Goal: demonstrate the local provider.\n' +
    '- Source: a local Markdown file on disk.\n' +
    '- Preview is bounded to the first lines.\n';
  await writeFile(fixturePath, content, 'utf8');
  const projectName = 'Demo Review Project';
  const fixture = {
    source: fixturePath,
    title: 'Example Local Specification',
    excerpt: content.replace(/\n$/, ''),
    line_count: content.replace(/\n$/, '').split('\n').length,
    byte_len: Buffer.byteLength(content, 'utf8'),
    truncated: false,
    tickets: [
      {
        id: 'seed-1',
        title: 'Local ticket store',
        state: 'done',
        deps: [],
        run_id: 'local',
        acceptance: 'A ticket is created and reopened.',
        created_at_ms: 0,
        updated_at_ms: 0,
      },
      {
        id: 'seed-2',
        title: 'Dependency graph',
        state: 'in_progress',
        deps: ['seed-1'],
        run_id: 'local',
        acceptance: 'A cyclic dependency is refused.',
        created_at_ms: 0,
        updated_at_ms: 0,
      },
      {
        id: 'seed-3',
        title: 'Unattached note',
        state: 'todo',
        deps: [],
        run_id: null,
        acceptance: 'Not attached to the flow.',
        created_at_ms: 0,
        updated_at_ms: 0,
      },
    ],
    projects: [
      {
        id: 'demo',
        name: projectName,
        repository: '/repos/demo',
        base_branch: 'main',
        scope: { allowed_providers: ['git-local'] },
        bindings: [{ provider_id: 'git-local', kind: 'git' }],
        worktrees: [],
        created_at_ms: 0,
        updated_at_ms: 0,
      },
    ],
    hosts: [
      {
        id: 'local',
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
        observed_at_ms: 1,
        used_slots: 1,
        stale: false,
      },
      {
        id: 'remote',
        name: 'studio-linux',
        kind: 'remote',
        executor: 'remote_daemon',
        address: 'studio-linux:8787',
        os: 'Linux',
        worktrees_root: '/srv/worktrees',
        concurrency_limit: 8,
        a2a_scope: null,
        executor_version: null,
        health: 'offline',
        observed_at_ms: null,
        used_slots: 0,
        stale: true,
      },
    ],
    sessions: {
      local: [
        {
          id: 'local:t1',
          host_id: 'local',
          terminal_address: 't1',
          run_id: 'a2a-us-011-6071bcb1bd48',
          us: 'A2A-US-011',
          role: 'implementer',
          engine: 'claude',
          model: 'claude-opus-4-8',
          state: 'working',
          last_seen_at_ms: 1,
          exit_reason: null,
          generation: 1,
          worktree: '/ws/worktrees/a2a-us-011',
          synthetic_command: 'claude \u00b7 implementer \u00b7 A2A-US-011',
        },
        {
          id: 'local:t3',
          host_id: 'local',
          terminal_address: 't3',
          run_id: 'a2a-us-011-6071bcb1bd48',
          us: 'A2A-US-011',
          role: 'implementer',
          engine: 'claude',
          model: 'claude-opus-4-8',
          state: 'exited',
          last_seen_at_ms: 1,
          exit_reason: 'exited 0',
          generation: 1,
          worktree: '/ws/worktrees/a2a-us-011',
          synthetic_command: 'claude \u00b7 implementer \u00b7 A2A-US-011',
        },
      ],
      remote: [],
    },
    screens: {
      'local:t1':
        'TOKEN=\u00abredacted\u00bb\n$ cargo test --workspace\n   Finished test profile\ntest result: ok. 139 passed\ncargo test running\n',
    },
    workflows: [
      {
        id: 'wf-review',
        name: 'Implementation review',
        schema_version: 1,
        revision: 2,
        review_mode: 'single',
        decomposition: 'us',
        roles: ['implementer', 'auditor'],
        pipeline: [{ label: 'Review', review: true }],
      },
    ],
    engines: [
      {
        id: 'eng-claude',
        name: 'Claude Opus',
        engine: 'claude',
        model: 'claude-opus-4-8',
        reasoning_effort: 'high',
        secret_env: 'ANTHROPIC_API_KEY',
        secret_present: true,
      },
    ],
    roleAssignments: { implementer: 'eng-claude' },
    flows: [],
  };

  const server = await serve();
  const { port } = server.address();
  const url = `http://127.0.0.1:${port}/`;
  const browser = await chromium.launch();

  try {
    // Main parcours: resolve, attach, error in both themes. A fresh context per
    // scheme sets prefers-color-scheme before the app mounts, so the shell
    // resolves the theme from its first render (it tracks the system scheme).
    for (const colorScheme of ['light', 'dark']) {
      const context = await browser.newContext({
        viewport: { width: 1280, height: 860 },
        colorScheme,
      });
      await context.addInitScript(tauriStub, fixture);
      const page = await context.newPage();
      await page.goto(url);
      // The shell opens on the Flow view; switch to Providers before driving it.
      await page.getByRole('button', { name: 'Providers' }).click();
      const input = page.getByTestId('spec-source-input');
      await input.waitFor();

      await input.fill(fixture.source);
      await page.getByRole('button', { name: 'Resolve' }).click();
      await expectText(page.getByTestId('spec-preview'), 'Example Local Specification');
      await capture(page, `providers-resolved-${colorScheme}.png`);

      const attach = page.getByRole('button', { name: 'Attach to flow' });
      await attach.click();
      await expectText(page.getByTestId('spec-attached'), 'Example Local Specification');
      await capture(page, `providers-attached-${colorScheme}.png`);

      await input.fill('/specs/missing.md');
      await page.getByRole('button', { name: 'Resolve' }).click();
      await expectText(page.getByTestId('spec-error'), 'spec_not_found');
      await capture(page, `providers-error-${colorScheme}.png`);
      await context.close();
    }

    // Existing attachment surfaced on load, before any user action.
    const seeded = await browser.newContext({
      viewport: { width: 1280, height: 860 },
      colorScheme: 'light',
    });
    await seeded.addInitScript(tauriStub, { ...fixture, preattached: true });
    const seededPage = await seeded.newPage();
    await seededPage.goto(url);
    // Switching to Providers opens the session; the existing attachment then
    // surfaces without any interaction with the source input.
    await seededPage.getByRole('button', { name: 'Providers' }).click();
    await expectText(seededPage.getByTestId('spec-attached'), 'Example Local Specification');
    await capture(seededPage, 'providers-attachment-on-load-light.png');
    await seeded.close();

    // Projects parcours: the seeded list renders, a selected project shows its
    // detail, and "Validate and launch" relays a prepared New Flow entry.
    for (const colorScheme of ['light', 'dark']) {
      const context = await browser.newContext({
        viewport: { width: 1280, height: 860 },
        colorScheme,
      });
      await context.addInitScript(tauriStub, fixture);
      const page = await context.newPage();
      await page.goto(url);
      await page.getByRole('button', { name: 'Projects' }).click();
      await expectText(page.getByRole('heading', { name: 'Projects', level: 1 }), 'Projects');
      await page.getByText(projectName).first().waitFor();
      await capture(page, `projects-list-${colorScheme}.png`);

      await page.getByText(projectName).first().click();
      await expectText(page.getByRole('heading', { name: projectName }), projectName);
      await page.getByRole('button', { name: 'Validate and launch' }).click();
      await expectText(page.getByRole('region', { name: 'New flow entry' }), '/repos/demo');
      await capture(page, `projects-launch-${colorScheme}.png`);
      await context.close();
    }

    // Overview parcours (A2A-US-014 L1): the default view aggregates flows,
    // needs-attention, hosts and an honest Edition card ("Integrated" is not
    // deployed, D2); a run that needs attention opens Run details (CA-UI).
    const overviewFixture = {
      ...fixture,
      flows: [
        {
          run_id: 'ov-run-1',
          flow_id: 'local',
          state: 'running',
          project_id: 'demo',
          review_mode: 'single',
          decomposition: 'us',
          host_id: 'local',
          template_id: 'wf-review',
          template_revision: 2,
          launched_at_ms: 5,
        },
      ],
      overviewAction: [
        { run_id: 'ov-run-1', project_id: 'demo', reason: 'changes_requested', status_label: 'FIXING' },
      ],
    };
    for (const colorScheme of ['light', 'dark']) {
      const context = await browser.newContext({
        viewport: { width: 1280, height: 860 },
        colorScheme,
      });
      await context.addInitScript(tauriStub, overviewFixture);
      const page = await context.newPage();
      await page.goto(url);
      // Overview is the default view, with no navigation.
      await expectText(page.getByRole('heading', { name: 'Overview', level: 2 }), 'Overview');
      await expectText(page.getByText('changes requested'), 'changes requested');
      await expectText(page.getByText(/does not mean deployed/), 'does not mean deployed');
      await capture(page, `overview-${colorScheme}.png`);

      // Opening the needs-attention run lands on Run details.
      await page.getByRole('button', { name: /ov-run-1/ }).first().click();
      await expectText(page.getByRole('heading', { name: 'Run details' }), 'Run details');
      await context.close();
    }

    // Tickets parcours: the seeded catalog, dependency graph and execution
    // table render; a ticket is created and changes state with its real badge
    // asserted (CA-01); the dependency cell and detail criterion are read; a
    // cyclic edit is refused (CA-02); a referenced delete is refused and a leaf
    // deletes (CA-del); the flow scope consults the daemon and hides unattached
    // tickets (L3).
    for (const colorScheme of ['light', 'dark']) {
      const context = await browser.newContext({
        viewport: { width: 1280, height: 860 },
        colorScheme,
      });
      await context.addInitScript(tauriStub, fixture);
      const page = await context.newPage();
      await page.goto(url);
      await page.getByRole('button', { name: 'Tickets' }).click();
      const catalog = page.getByRole('list', { name: 'Tickets catalog' });
      const table = page.getByRole('table', { name: 'Ticket execution' });
      await expectText(catalog, 'Local ticket store');
      // The dependency cell of the dependent row names its prerequisite.
      await expect(table.getByRole('row', { name: /Dependency graph/ })).toContainText(
        'Local ticket store',
      );
      await capture(page, `tickets-overview-${colorScheme}.png`);

      // CA-01: create a ticket from the screen.
      await page.getByRole('button', { name: 'New ticket' }).click();
      await page.getByLabel('Title').fill('Execution screen');
      await page.getByRole('button', { name: 'Create' }).click();
      await expectText(catalog, 'Execution screen');

      // CA-01 + detail: select a ticket, read its criterion, change its state
      // and assert the real badge in the catalog (not the select option).
      const baseItem = catalog.getByRole('button', { name: /Local ticket store/ });
      await baseItem.click();
      const inspector = page.getByLabel('Inspector', { exact: true });
      await expect(inspector).toContainText('A ticket is created and reopened.');
      await inspector.getByLabel('State').selectOption('cancelled');
      await expect(baseItem).toContainText('Cancelled');
      await capture(page, `tickets-detail-${colorScheme}.png`);

      // CA-02: making the prerequisite depend on its dependent is refused.
      await inspector
        .getByRole('group', { name: 'Dependencies' })
        .getByText('Dependency graph')
        .click();
      await expectText(page.getByRole('alert'), 'dependency_cycle');
      await capture(page, `tickets-cycle-refused-${colorScheme}.png`);

      // CA-del: deleting a still-referenced ticket is refused.
      await page
        .getByLabel('Inspector', { exact: true })
        .getByRole('button', { name: 'Delete ticket' })
        .click();
      await expectText(page.getByRole('alert'), 'ticket_referenced');
      await expect(baseItem).toBeVisible();

      // CA-del: a leaf ticket deletes and leaves the catalog.
      await catalog.getByText('Execution screen').click();
      await page
        .getByLabel('Inspector', { exact: true })
        .getByRole('button', { name: 'Delete ticket' })
        .click();
      await expect(catalog.getByText('Execution screen')).toHaveCount(0);

      // L3: the flow scope consults the daemon and hides unattached tickets.
      await page.getByLabel('Show').selectOption('flow');
      await expect(catalog.getByText('Unattached note')).toHaveCount(0);
      await expect(catalog.getByRole('button', { name: /Local ticket store/ })).toBeVisible();
      await capture(page, `tickets-flow-${colorScheme}.png`);
      await context.close();
    }

    // Execution parcours: the host grid renders with capacity and status; the
    // connected host lists its in-scope sessions and a selected session shows a
    // redacted log; the disconnected host shows the retained-state and
    // scope-absent notices.
    for (const colorScheme of ['light', 'dark']) {
      const context = await browser.newContext({
        viewport: { width: 1280, height: 860 },
        colorScheme,
      });
      await context.addInitScript(tauriStub, fixture);
      const page = await context.newPage();
      await page.goto(url);
      await page.getByRole('button', { name: 'Execution' }).click();
      await expectText(page.getByRole('heading', { name: 'Execution', level: 2 }), 'Execution');
      // The connected local host is selected first; its sessions are listed.
      await page.getByText('claude \u00b7 implementer \u00b7 A2A-US-011').first().waitFor();
      await capture(page, `execution-hosts-${colorScheme}.png`);

      // Reading a session shows a redacted log: the secret is masked, the
      // ordinary output is kept.
      await page.getByText('claude \u00b7 implementer \u00b7 A2A-US-011').first().click();
      const log = page.getByText(/cargo test running/);
      await log.waitFor();
      await expectText(log, 'cargo test running');
      await expectText(page.getByText(/\u00abredacted\u00bb/), '\u00abredacted\u00bb');
      await capture(page, `execution-session-log-${colorScheme}.png`);

      // The disconnected remote host shows the retained-state and scope notices.
      await page.getByRole('button', { name: /studio-linux/ }).click();
      await expectText(
        page.getByText('Host disconnected. Existing workflow state is retained.'),
        'Existing workflow state is retained',
      );
      await expectText(
        page.getByText('No A2A scope configured. No session is authorized on this host.'),
        'No A2A scope configured',
      );
      await capture(page, `execution-offline-${colorScheme}.png`);
      await context.close();
    }

    // Onboarding parcours: select a folder, walk the five-step create wizard
    // (confirming the local-mode notice), and reach the ready confirmation.
    for (const colorScheme of ['light', 'dark']) {
      const context = await browser.newContext({
        viewport: { width: 1280, height: 860 },
        colorScheme,
      });
      await context.addInitScript(tauriStub, fixture);
      const page = await context.newPage();
      await page.goto(url);
      await page.getByRole('button', { name: 'Setup' }).click();
      await expectText(
        page.getByRole('heading', { name: 'Set up your workspace' }),
        'Set up your workspace',
      );
      await page.getByLabel('Workspace folder (new)').fill('/home/you/ws');
      await page.getByRole('button', { name: 'Select folder' }).click();
      await page.getByLabel('Workspace name').fill('Studio workspace');

      await page.getByRole('button', { name: 'Continue' }).click(); // execution
      await expectText(page.getByText(/cloud account/), 'cloud account');
      await capture(page, `onboarding-local-${colorScheme}.png`);

      await page.getByRole('button', { name: 'Continue' }).click(); // providers
      await page.getByRole('button', { name: 'Continue' }).click(); // project
      await page.getByLabel('Project name').fill('First Project');
      await page.getByLabel('Repository path').fill('/home/you/ws/repo');
      await page.getByRole('button', { name: 'Continue' }).click(); // review

      await page.getByRole('button', { name: 'Create workspace', exact: true }).click();
      await expectText(page.getByText('Workspace ready'), 'Workspace ready');
      await capture(page, `onboarding-ready-${colorScheme}.png`);
      await context.close();
    }

    // New flow parcours: walk the four-step wizard, dry run to a ready verdict,
    // start the flow, and land on Active flows showing the launched run.
    for (const colorScheme of ['light', 'dark']) {
      const context = await browser.newContext({
        viewport: { width: 1280, height: 860 },
        colorScheme,
      });
      await context.addInitScript(tauriStub, fixture);
      const page = await context.newPage();
      await page.goto(url);
      await page.getByRole('button', { name: 'New flow', exact: true }).click();
      await expectText(page.getByRole('heading', { name: 'New flow', level: 2 }), 'New flow');

      // Step 1: specification.
      await page.getByLabel('Project').selectOption('demo');
      await page.getByLabel('Specification source').fill('spec://demo');
      await page.getByRole('button', { name: 'Next' }).click();

      // Step 2: workflow and topology; the revision pins before Next enables.
      await page.getByLabel('Workflow template').selectOption('wf-review');
      await page.getByLabel('Revision').waitFor();
      await page.getByRole('button', { name: 'Next' }).click();

      // Step 3: roles, host.
      await page.getByLabel('implementer').selectOption('eng-claude');
      await page.getByLabel('auditor').selectOption('eng-claude');
      await page.getByLabel('Host').selectOption('local');
      await page.getByRole('button', { name: 'Next' }).click();

      // Step 4: a dry run reports the launch is ready.
      await page.getByRole('button', { name: 'Dry run' }).click();
      await expectText(page.getByLabel('Launch verdict'), 'Ready to launch');
      await capture(page, `newflow-review-${colorScheme}.png`);

      // Start launches the flow and the shell shows it in Active flows.
      await page.getByRole('button', { name: 'Start' }).click();
      await expectText(page.getByRole('heading', { name: 'Active flows', level: 2 }), 'Active flows');
      await expectText(page.getByText('preview-run-1'), 'preview-run-1');
      await capture(page, `activeflows-${colorScheme}.png`);
      await context.close();
    }

    // Single review parcours: launch a single/us flow, open its Run details from
    // Active flows (CA-UI), attach it to a canonical run, read the five-phase
    // timeline derived from correlated evidence (no verdict input), and see the
    // writeback refused because the harness has not published it yet
    // (CA-03). Light and dark.
    for (const colorScheme of ['light', 'dark']) {
      const context = await browser.newContext({
        viewport: { width: 1280, height: 860 },
        colorScheme,
      });
      await context.addInitScript(tauriStub, fixture);
      const page = await context.newPage();
      await page.goto(url);

      // Launch a flow so Active flows lists a run to open.
      await page.getByRole('button', { name: 'New flow', exact: true }).click();
      await page.getByLabel('Project').selectOption('demo');
      await page.getByLabel('Specification source').fill('spec://demo');
      await page.getByRole('button', { name: 'Next' }).click();
      await page.getByLabel('Workflow template').selectOption('wf-review');
      await page.getByLabel('Revision').waitFor();
      await page.getByRole('button', { name: 'Next' }).click();
      await page.getByLabel('implementer').selectOption('eng-claude');
      await page.getByLabel('auditor').selectOption('eng-claude');
      await page.getByLabel('Host').selectOption('local');
      await page.getByRole('button', { name: 'Next' }).click();
      await page.getByRole('button', { name: 'Dry run' }).click();
      await expectText(page.getByLabel('Launch verdict'), 'Ready to launch');
      await page.getByRole('button', { name: 'Start' }).click();
      await expectText(page.getByRole('heading', { name: 'Active flows', level: 2 }), 'Active flows');

      // Selecting the run row opens the in-list inspector (C014-01): its tabs
      // read the flow without navigating. Opening the run is a separate action.
      await page.getByText('preview-run-1').click();
      const inspector = page.getByRole('complementary', { name: 'Flow inspector' });
      await inspector.waitFor();
      await expectText(inspector, 'not attached');
      await inspector.getByRole('tab', { name: 'Tickets' }).click();
      await expectText(inspector, 'No ticket is attached to this flow.');
      await capture(page, `activeflows-inspector-${colorScheme}.png`);
      await inspector.getByRole('button', { name: 'Open run' }).click();
      await expectText(page.getByRole('heading', { name: 'Run details' }), 'Run details');
      await capture(page, `single-review-detail-${colorScheme}.png`);

      // Attach the canonical run; the five phases then render.
      await page.getByLabel('Canonical run directory').fill('/runs/preview/A2A-US-013');
      await page.getByRole('button', { name: 'Attach' }).click();
      // The phase heading, matched exactly so the "implementation" evidence badge
      // and the implementation.md reference do not make the locator ambiguous.
      await expectText(page.getByText('Implementation', { exact: true }), 'Implementation');
      await capture(page, `single-review-phases-${colorScheme}.png`);

      // Concluding is offered once the guard is satisfied, but the writeback is
      // still pending at the harness, so the attempt is refused.
      await page.getByRole('button', { name: 'Conclude' }).click();
      await expectText(page.getByRole('alert'), 'writeback_pending');
      await capture(page, `single-review-writeback-pending-${colorScheme}.png`);

      // Events tab: the run's events render. A later event the backend appended
      // after launch is surfaced by the live re-read, with no action on it
      // (CA-01).
      await page.getByRole('tab', { name: 'Events' }).click();
      await expectText(page.getByText('PLAN_APPROVED'), 'PLAN_APPROVED');
      await expect(page.getByText('CODE_APPROVED')).toBeVisible({ timeout: 9000 });
      await capture(page, `single-review-events-${colorScheme}.png`);

      // Artifacts tab (CA-03): a structured artifact opens on controlled fields;
      // a prose report opens as unavailable with no body transmitted.
      await page.getByRole('tab', { name: 'Artifacts' }).click();
      await page.getByRole('button', { name: /Workflow state/ }).click();
      await expectText(page.getByRole('dialog'), 'CODE_APPROVED');
      await capture(page, `single-review-artifact-fields-${colorScheme}.png`);
      await page.keyboard.press('Escape');

      await page.getByRole('button', { name: /Implementation report/ }).click();
      await expectText(page.getByRole('dialog'), 'the body is not transmitted');
      await capture(page, `single-review-artifact-unavailable-${colorScheme}.png`);
      await page.keyboard.press('Escape');

      // A newly available artifact is surfaced by the live re-read, no click.
      await expect(page.getByRole('button', { name: /code-i1\.md/ })).toBeVisible({ timeout: 9000 });
      await context.close();
    }

    // Partial-failure states (C014-03, CA-02): the cycle stays available while
    // the events read fails. The Events tab shows the failure, not an empty
    // "no events" result, and the header stops reading as a clean "live".
    {
      const failFixture = {
        ...fixture,
        failEvents: true,
        flows: [
          {
            run_id: 'fail-run-1',
            flow_id: 'local',
            state: 'running',
            project_id: 'demo',
            review_mode: 'single',
            decomposition: 'us',
            host_id: 'local',
            template_id: 'wf-review',
            template_revision: 2,
            launched_at_ms: 1,
          },
        ],
      };
      const context = await browser.newContext({
        viewport: { width: 1280, height: 860 },
        colorScheme: 'light',
      });
      await context.addInitScript(tauriStub, failFixture);
      const page = await context.newPage();
      await page.goto(url);
      await page.getByRole('button', { name: 'Active flows' }).click();
      await page.getByText('fail-run-1').click();
      const inspector = page.getByRole('complementary', { name: 'Flow inspector' });
      await inspector.waitFor();
      await inspector.getByRole('button', { name: 'Open run' }).click();
      await page.getByLabel('Canonical run directory').fill('/runs/preview/A2A-US-013');
      await page.getByRole('button', { name: 'Attach' }).click();
      await expectText(page.getByText('Implementation', { exact: true }), 'Implementation');
      await page.getByRole('tab', { name: 'Events' }).click();
      await expectText(page.getByRole('alert'), 'could not be loaded');
      await capture(page, 'single-review-events-error-light.png');
      await context.close();
    }

    // Inspector read states (C014-03, CA-02): a failed cycle read must show as an
    // error in the Active Flows inspector, not a perpetual "Loading the cycle…".
    {
      const failFixture = {
        ...fixture,
        failCycle: true,
        flows: [
          {
            run_id: 'nocycle-run-1',
            flow_id: 'local',
            state: 'running',
            project_id: 'demo',
            review_mode: 'single',
            decomposition: 'us',
            host_id: 'local',
            template_id: 'wf-review',
            template_revision: 2,
            launched_at_ms: 1,
          },
        ],
      };
      const context = await browser.newContext({
        viewport: { width: 1280, height: 860 },
        colorScheme: 'light',
      });
      await context.addInitScript(tauriStub, failFixture);
      const page = await context.newPage();
      await page.goto(url);
      await page.getByRole('button', { name: 'Active flows' }).click();
      await page.getByText('nocycle-run-1').click();
      const inspector = page.getByRole('complementary', { name: 'Flow inspector' });
      await inspector.waitFor();
      await expect(inspector.getByRole('alert')).toBeVisible({ timeout: 9000 });
      await expect(inspector.getByText('Loading the cycle…')).toHaveCount(0);
      await capture(page, 'activeflows-inspector-error-light.png');
      await context.close();
    }

    console.log('recipe ok');
  } finally {
    await browser.close();
    server.close();
    await rm(fixtureDir, { recursive: true, force: true });
  }
}

main().catch((reason) => {
  console.error(reason);
  process.exit(1);
});
