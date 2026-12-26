import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { axe } from 'jest-axe';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type {
  ImportWorkflowRequest,
  NewVersionRequest,
  PipelineStage,
  WorkflowBodyRequest,
  WorkflowDetail,
  WorkflowManifest,
  WorkflowSummary,
} from '../api/types';

const h = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));

import { WorkflowsScreen } from './WorkflowsScreen';
import { ThemeProvider } from '../theme';

interface Ver {
  revision: number;
  manifest: WorkflowManifest;
  files: Record<string, string>;
  sha: string;
}
let templates: { id: string; versions: Ver[] }[];

function demoManifest(name: string): WorkflowManifest {
  return {
    name,
    version: 1,
    description: 'A demo workflow',
    initial_state: 'START',
    terminal_states: ['DONE'],
    state_owner: 'implementer',
    role_files: { implementer: 'implementer.md', auditor: 'auditor.md' },
    protocol_file: 'protocol.md',
    parameters: {
      review_mode: { default: 'single', allowed: ['single', 'multi'] },
      decomposition: { default: 'us', allowed: ['us', 'tickets'] },
      max_plan_revisions: { default: 8 },
      outline_auto_writeback: { default: true },
    },
    states: {
      START: { agent: 'implementer', transitions: { GO: 'DONE' } },
      DONE: { agent: 'implementer' },
    },
  };
}

function demoFiles(): Record<string, string> {
  return { 'protocol.md': 'protocol', 'implementer.md': 'impl', 'auditor.md': 'audit' };
}

function pipeline(reviewMode: string): PipelineStage[] {
  return reviewMode === 'multi'
    ? [
        { label: 'Plan', review: false },
        { label: 'Multi review', review: true },
        { label: 'Implement', review: false },
        { label: 'Arbitrate', review: true },
        { label: 'Writeback', review: false },
      ]
    : [
        { label: 'Plan', review: false },
        { label: 'Review', review: true },
        { label: 'Implement', review: false },
        { label: 'Audit', review: true },
        { label: 'Writeback', review: false },
      ];
}

function summaryOf(t: { id: string; versions: Ver[] }): WorkflowSummary {
  const cur = t.versions[t.versions.length - 1];
  const reviewMode = String(cur.manifest.parameters?.review_mode?.default ?? 'single');
  return {
    id: t.id,
    name: cur.manifest.name,
    schema_version: cur.manifest.version,
    revision: cur.revision,
    review_mode: reviewMode,
    decomposition: String(cur.manifest.parameters?.decomposition?.default ?? 'us'),
    roles: Object.keys(cur.manifest.role_files ?? {}),
    pipeline: pipeline(reviewMode),
  };
}

function detailOf(t: { id: string; versions: Ver[] }): WorkflowDetail {
  const cur = t.versions[t.versions.length - 1];
  const reviewMode = String(cur.manifest.parameters?.review_mode?.default ?? 'single');
  return {
    id: t.id,
    revision: cur.revision,
    manifest: cur.manifest,
    manifest_yaml: `name: ${cur.manifest.name}`,
    files: cur.files,
    review_mode: reviewMode,
    decomposition: String(cur.manifest.parameters?.decomposition?.default ?? 'us'),
    roles: Object.keys(cur.manifest.role_files ?? {}),
    pipeline: pipeline(reviewMode),
    versions: t.versions.map((v) => ({ revision: v.revision, manifest_sha256: v.sha, created_at_ms: 0 })),
  };
}

function validateBody(manifest: WorkflowManifest, files: Record<string, string>): string | null {
  if (!(manifest.protocol_file in files)) {
    return `protocol file '${manifest.protocol_file}' is referenced but not provided`;
  }
  for (const [name, p] of Object.entries(manifest.parameters ?? {})) {
    if (p.allowed && !p.allowed.includes(p.default)) {
      return `parameter '${name}' default is not in its allowed set`;
    }
  }
  return null;
}

beforeEach(() => {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
  templates = [{ id: 't1', versions: [{ revision: 1, manifest: demoManifest('Demo review'), files: demoFiles(), sha: 'sha-r1' }] }];
  h.invoke.mockReset();
  h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      // A Tauri command error reaches the frontend as a plain string, not an
      // Error. The mock rejects with strings so the boundary is modelled.
      case 'list_workflows':
        return Promise.resolve(templates.map(summaryOf));
      case 'get_workflow': {
        const t = templates.find((x) => x.id === args?.id);
        return t ? Promise.resolve(detailOf(t)) : Promise.reject('unknown_workflow');
      }
      case 'import_workflow': {
        const req = args?.request as ImportWorkflowRequest;
        const refs = [...req.manifest_yaml.matchAll(/:\s*([\w./-]+\.md)\b/g)].map((m) => m[1]);
        const missing = refs.find((f) => !(f in req.files));
        if (missing) return Promise.reject(`protocol file '${missing}' is referenced but not provided`);
        const name = req.manifest_yaml.match(/name:\s*(.+)/)?.[1]?.trim() ?? 'Imported';
        const t = { id: `t${templates.length + 1}`, versions: [{ revision: 1, manifest: demoManifest(name), files: req.files, sha: 'sha-new' }] };
        templates = [...templates, t];
        return Promise.resolve(detailOf(t));
      }
      case 'list_workflow_versions': {
        const t = templates.find((x) => x.id === args?.id);
        return t ? Promise.resolve(detailOf(t).versions) : Promise.reject('unknown_workflow');
      }
      case 'add_workflow_version': {
        const t = templates.find((x) => x.id === args?.id);
        if (!t) return Promise.reject('unknown_workflow');
        const req = args?.request as NewVersionRequest;
        const cur = t.versions[t.versions.length - 1];
        if (req.base_revision !== cur.revision) {
          return Promise.reject(`expected base revision ${cur.revision}, got ${req.base_revision}`);
        }
        t.versions.push({ revision: cur.revision + 1, manifest: req.manifest, files: req.files, sha: `sha-r${cur.revision + 1}` });
        return Promise.resolve(detailOf(t));
      }
      case 'validate_workflow': {
        const t = templates.find((x) => x.id === args?.id);
        if (!t) return Promise.reject('unknown_workflow');
        const req = args?.request as WorkflowBodyRequest;
        const problem = validateBody(req.manifest, req.files);
        return Promise.resolve(problem ? { valid: false, message: problem } : { valid: true });
      }
      default:
        return Promise.reject(`no handler for ${cmd}`);
    }
  });
});

function renderScreen() {
  return render(
    <ThemeProvider defaultMode="light">
      <WorkflowsScreen />
    </ThemeProvider>,
  );
}

describe('WorkflowsScreen', () => {
  it('lists templates and shows the selected pipeline, roles and files', async () => {
    renderScreen();
    const inspector = await screen.findByLabelText('Workflow detail');
    await within(inspector).findByRole('heading', { name: 'Demo review', level: 3 });
    // The single-review pipeline is readable in the inspector.
    expect(within(inspector).getByText('Review')).toBeInTheDocument();
    expect(within(inspector).getByText('Audit')).toBeInTheDocument();
    expect(within(inspector).getByRole('button', { name: 'protocol.md' })).toBeInTheDocument();
    expect(within(inspector).getByText('implementer, auditor')).toBeInTheDocument();
  });

  it('keeps the native string reason of a refused import and leaves the list unchanged (CA-01)', async () => {
    renderScreen();
    await screen.findByLabelText('Workflow detail');
    await userEvent.click(screen.getByRole('button', { name: 'Import workflow' }));
    // A manifest that references protocol.md, with files that omit it.
    fireEvent.change(screen.getByLabelText('Manifest (workflow.yaml)'), {
      target: { value: 'name: Broken\nprotocol_file: protocol.md' },
    });
    fireEvent.change(screen.getByLabelText('Protocol files (JSON: name to content)'), {
      target: { value: '{"implementer.md":"impl"}' },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Import' }));
    // The daemon's reason (a string across the IPC boundary) reaches the alert.
    expect(await screen.findByRole('alert')).toHaveTextContent('protocol.md');
    expect(templates).toHaveLength(1);
  });

  it('imports a valid workflow and selects it', async () => {
    renderScreen();
    await screen.findByLabelText('Workflow detail');
    await userEvent.click(screen.getByRole('button', { name: 'Import workflow' }));
    fireEvent.change(screen.getByLabelText('Manifest (workflow.yaml)'), {
      target: { value: 'name: Fresh flow\nprotocol_file: protocol.md' },
    });
    fireEvent.change(screen.getByLabelText('Protocol files (JSON: name to content)'), {
      target: { value: '{"protocol.md":"p"}' },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Import' }));
    await waitFor(() => expect(templates).toHaveLength(2));
    const inspector = screen.getByLabelText('Workflow detail');
    expect(await within(inspector).findByRole('heading', { name: 'Fresh flow', level: 3 })).toBeInTheDocument();
  });

  it('edits a default and stores it as a new immutable version (CA-02, L2)', async () => {
    renderScreen();
    await screen.findByLabelText('Workflow detail');
    await userEvent.click(screen.getByRole('button', { name: 'Edit defaults' }));
    fireEvent.change(screen.getByLabelText('Description'), { target: { value: 'Edited copy' } });
    await userEvent.click(screen.getByRole('button', { name: 'Save new version' }));
    // The inspector now shows revision 2 and the history lists both versions.
    const inspector = await screen.findByLabelText('Workflow detail');
    // The current-version chip and the version history both read v2.
    await waitFor(() => expect(within(inspector).getAllByText('v2').length).toBeGreaterThan(0));
    expect(templates[0].versions).toHaveLength(2);
    // The first version body is untouched by the edit.
    expect(templates[0].versions[0].manifest.description).toBe('A demo workflow');
  });

  it('versions the template the dialog opened on, not a later selection', async () => {
    templates.push({
      id: 't2',
      versions: [{ revision: 1, manifest: demoManifest('Demo B'), files: demoFiles(), sha: 'b-r1' }],
    });
    renderScreen();
    const inspector = await screen.findByLabelText('Workflow detail');
    await within(inspector).findByRole('heading', { name: 'Demo review', level: 3 });
    // Open the edit dialog on template A, freezing its identity and revision.
    await userEvent.click(screen.getByRole('button', { name: 'Edit defaults' }));
    // The selection moves to B while the dialog stays open on A.
    await userEvent.click(screen.getByRole('button', { name: 'Select Demo B' }));
    await within(inspector).findByRole('heading', { name: 'Demo B', level: 3 });
    // Edit the frozen A form and save.
    fireEvent.change(screen.getByLabelText('Description'), { target: { value: 'A edited' } });
    await userEvent.click(screen.getByRole('button', { name: 'Save new version' }));
    // A is versioned with the edit; B is untouched.
    await waitFor(() => expect(templates[0].versions).toHaveLength(2));
    expect(templates[0].versions[1].manifest.description).toBe('A edited');
    expect(templates[1].versions).toHaveLength(1);
  });

  it('ignores a slow detail load for a superseded selection', async () => {
    templates.push({
      id: 't2',
      versions: [{ revision: 1, manifest: demoManifest('Demo B'), files: demoFiles(), sha: 'b-r1' }],
    });
    const pending: Record<string, () => void> = {};
    let detailCalls = 0;
    h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'list_workflows') return Promise.resolve(templates.map(summaryOf));
      if (cmd === 'get_workflow') {
        const id = String(args?.id);
        const t = templates.find((x) => x.id === id);
        if (!t) return Promise.reject('unknown_workflow');
        detailCalls += 1;
        // The mount auto-select resolves at once; later loads are held so the
        // test controls their resolution order.
        if (detailCalls === 1) return Promise.resolve(detailOf(t));
        return new Promise((resolve) => {
          pending[id] = () => resolve(detailOf(t));
        });
      }
      return Promise.reject(`no handler for ${cmd}`);
    });

    renderScreen();
    const inspector = await screen.findByLabelText('Workflow detail');
    await within(inspector).findByRole('heading', { name: 'Demo review', level: 3 });

    // Select A then B; both detail loads are held.
    await userEvent.click(screen.getByRole('button', { name: 'Select Demo review' }));
    await userEvent.click(screen.getByRole('button', { name: 'Select Demo B' }));
    await waitFor(() => expect(pending.t1).toBeDefined());
    await waitFor(() => expect(pending.t2).toBeDefined());

    // B resolves first and is shown.
    pending.t2();
    await within(inspector).findByRole('heading', { name: 'Demo B', level: 3 });

    // A resolves late: the superseded response must not replace B.
    pending.t1();
    await waitFor(() =>
      expect(within(inspector).getByRole('heading', { name: 'Demo B', level: 3 })).toBeInTheDocument(),
    );
    expect(
      within(inspector).queryByRole('heading', { name: 'Demo review', level: 3 }),
    ).not.toBeInTheDocument();
  });

  it('keeps an imported workflow shown when an earlier selection resolves late', async () => {
    templates.push({
      id: 't2',
      versions: [{ revision: 1, manifest: demoManifest('Demo B'), files: demoFiles(), sha: 'b-r1' }],
    });
    const fallback = h.invoke.getMockImplementation();
    let releaseB: (() => void) | undefined;
    let detailCalls = 0;
    h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'get_workflow' && args?.id === 't2') {
        detailCalls += 1;
        const t = templates[1];
        return new Promise((resolve) => {
          releaseB = () => resolve(detailOf(t));
        });
      }
      return fallback?.(cmd, args);
    });

    renderScreen();
    const inspector = await screen.findByLabelText('Workflow detail');
    await within(inspector).findByRole('heading', { name: 'Demo review', level: 3 });

    // Select B; its detail load is held while a workflow is imported.
    await userEvent.click(screen.getByRole('button', { name: 'Select Demo B' }));
    await waitFor(() => expect(detailCalls).toBe(1));
    await userEvent.click(screen.getByRole('button', { name: 'Import workflow' }));
    fireEvent.change(screen.getByLabelText('Manifest (workflow.yaml)'), {
      target: { value: 'name: Fresh flow\nprotocol_file: protocol.md' },
    });
    fireEvent.change(screen.getByLabelText('Protocol files (JSON: name to content)'), {
      target: { value: '{"protocol.md":"p"}' },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Import' }));
    await within(inspector).findByRole('heading', { name: 'Fresh flow', level: 3 });

    // B resolves after the import: the imported workflow stays in the inspector.
    releaseB?.();
    await waitFor(() =>
      expect(within(inspector).getByRole('heading', { name: 'Fresh flow', level: 3 })).toBeInTheDocument(),
    );
    expect(within(inspector).queryByRole('heading', { name: 'Demo B', level: 3 })).not.toBeInTheDocument();
  });

  it('edits the auto-writeback default and stores it in a new version', async () => {
    renderScreen();
    await screen.findByLabelText('Workflow detail');
    await userEvent.click(screen.getByRole('button', { name: 'Edit defaults' }));
    // The toggle exists because the manifest declares the parameter.
    fireEvent.change(screen.getByLabelText('Auto-writeback'), { target: { value: 'false' } });
    await userEvent.click(screen.getByRole('button', { name: 'Save new version' }));
    await waitFor(() => expect(templates[0].versions).toHaveLength(2));
    expect(templates[0].versions[1].manifest.parameters?.outline_auto_writeback?.default).toBe(false);
    // The earlier version keeps the original boolean.
    expect(templates[0].versions[0].manifest.parameters?.outline_auto_writeback?.default).toBe(true);
  });

  it('validates the current workflow and shows a status (L3)', async () => {
    renderScreen();
    await screen.findByLabelText('Workflow detail');
    await userEvent.click(screen.getByRole('button', { name: 'Validate' }));
    expect(await screen.findByText('Valid')).toBeInTheDocument();
  });

  it('has no accessibility violations', async () => {
    const { container } = renderScreen();
    await screen.findByLabelText('Workflow detail');
    expect(await axe(container)).toHaveNoViolations();
  });
});
