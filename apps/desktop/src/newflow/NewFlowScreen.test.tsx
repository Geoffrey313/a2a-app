import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const h = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));

import { NewFlowScreen } from './NewFlowScreen';
import { ThemeProvider } from '../theme';

const project = {
  id: 'p1',
  name: 'Demo project',
  repository: '/repos/demo',
  base_branch: 'main',
  scope: { allowed_providers: [] },
  bindings: [],
  worktrees: [],
  created_at_ms: 0,
  updated_at_ms: 0,
};

const workflowSummary = {
  id: 'wf1',
  name: 'Demo review',
  schema_version: 1,
  revision: 2,
  review_mode: 'single',
  decomposition: 'us',
  roles: ['implementer', 'auditor'],
  pipeline: [{ label: 'Review', review: true }],
};

const workflowDetail = {
  id: 'wf1',
  revision: 2,
  manifest: {},
  manifest_yaml: '',
  files: {},
  review_mode: 'single',
  decomposition: 'us',
  roles: ['implementer', 'auditor'],
  pipeline: [{ label: 'Review', review: true }],
  versions: [{ revision: 2, manifest_sha256: 'sha-r2', created_at_ms: 0 }],
};

const engine = {
  id: 'eng1',
  name: 'Claude Opus',
  engine: 'claude',
  model: 'claude-opus-4-8',
  reasoning_effort: 'high',
  secret_env: 'ANTHROPIC_API_KEY',
  secret_present: true,
};

const host = { id: 'h1', name: 'Local host' };

function okVerdict() {
  return {
    ok: true,
    failures: [],
    resolved_source: {
      project_id: 'p1',
      repository: '/repos/demo',
      provider_id: null,
      locator: 'spec://demo',
      spec_sha256: 'abc',
      base_branch: 'main',
      base_sha: 'base',
    },
    manifest_key: 'k',
  };
}

function renderScreen() {
  return render(
    <ThemeProvider defaultMode="light">
      <NewFlowScreen />
    </ThemeProvider>,
  );
}

beforeEach(() => {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
  h.invoke.mockReset();
  h.invoke.mockImplementation((cmd: string) => {
    switch (cmd) {
      case 'list_projects':
        return Promise.resolve([project]);
      case 'list_workflows':
        return Promise.resolve([workflowSummary]);
      case 'list_hosts':
        return Promise.resolve([host]);
      case 'list_engines':
        return Promise.resolve([engine]);
      case 'get_role_assignments':
        return Promise.resolve({ implementer: 'eng1' });
      case 'get_workflow':
        return Promise.resolve(workflowDetail);
      case 'get_preferences':
        return Promise.resolve({
          appearance: 'system',
          default_review_mode: 'single',
          default_decomposition: 'us',
          notifications: { stopped_flow: true, review_requested: true },
        });
      default:
        return Promise.reject(`no handler for ${cmd}`);
    }
  });
});

async function advanceToReview(user: ReturnType<typeof userEvent.setup>) {
  await user.selectOptions(await screen.findByLabelText('Project'), 'p1');
  await user.type(screen.getByLabelText('Specification source'), 'spec://demo');
  await user.click(screen.getByRole('button', { name: 'Next' }));

  await user.selectOptions(await screen.findByLabelText('Workflow template'), 'wf1');
  // The revision selector appears once the workflow detail loads.
  await screen.findByLabelText('Revision');
  await user.click(screen.getByRole('button', { name: 'Next' }));

  await user.selectOptions(await screen.findByLabelText('implementer'), 'eng1');
  await user.selectOptions(screen.getByLabelText('auditor'), 'eng1');
  await user.selectOptions(screen.getByLabelText('Host'), 'h1');
  await user.click(screen.getByRole('button', { name: 'Next' }));
}

describe('NewFlowScreen', () => {
  it('walks the four steps, dry runs, then launches', async () => {
    const user = userEvent.setup();
    const launchedRun = {
      run_id: 'run-1',
      flow_id: 'local',
      state: 'running',
      project_id: 'p1',
      review_mode: 'single',
      decomposition: 'us',
      host_id: 'h1',
      template_id: 'wf1',
      template_revision: 2,
      launched_at_ms: 0,
    };
    h.invoke.mockImplementation((cmd: string) => {
      switch (cmd) {
        case 'list_projects':
          return Promise.resolve([project]);
        case 'list_workflows':
          return Promise.resolve([workflowSummary]);
        case 'list_hosts':
          return Promise.resolve([host]);
        case 'list_engines':
          return Promise.resolve([engine]);
        case 'get_role_assignments':
          return Promise.resolve({ implementer: 'eng1' });
        case 'get_workflow':
          return Promise.resolve(workflowDetail);
        case 'flow_dry_run':
          return Promise.resolve(okVerdict());
        case 'open_session':
          return Promise.resolve({ session_id: 's1', protocol_version: 1, state: 'idle', cursor: 0 });
        case 'flow_launch':
          return Promise.resolve({ launched: true, run: launchedRun, preflight: null });
        case 'get_preferences':
          return Promise.resolve({
            appearance: 'system',
            default_review_mode: 'single',
            default_decomposition: 'us',
            notifications: { stopped_flow: true, review_requested: true },
          });
        default:
          return Promise.reject(`no handler for ${cmd}`);
      }
    });

    const onLaunched = vi.fn();
    render(
      <ThemeProvider defaultMode="light">
        <NewFlowScreen onLaunched={onLaunched} />
      </ThemeProvider>,
    );

    await advanceToReview(user);

    await user.click(screen.getByRole('button', { name: 'Dry run' }));
    expect(await screen.findByText('Ready to launch')).toBeInTheDocument();

    await user.click(screen.getByRole('button', { name: 'Start' }));
    expect(await screen.findByText('run-1')).toBeInTheDocument();
    await waitFor(() => expect(onLaunched).toHaveBeenCalledTimes(1));
  });

  it('shows the refusal reasons when a dry run is not ready', async () => {
    const user = userEvent.setup();
    h.invoke.mockImplementationOnce(() => Promise.resolve([project]));
    h.invoke.mockImplementation((cmd: string) => {
      switch (cmd) {
        case 'list_projects':
          return Promise.resolve([project]);
        case 'list_workflows':
          return Promise.resolve([workflowSummary]);
        case 'list_hosts':
          return Promise.resolve([host]);
        case 'list_engines':
          return Promise.resolve([engine]);
        case 'get_role_assignments':
          return Promise.resolve({ implementer: 'eng1' });
        case 'get_workflow':
          return Promise.resolve(workflowDetail);
        case 'flow_dry_run':
          return Promise.resolve({
            ok: false,
            failures: [{ code: 'source_changed', message: 'The source moved.' }],
            resolved_source: okVerdict().resolved_source,
            manifest_key: 'k',
          });
        case 'get_preferences':
          return Promise.resolve({
            appearance: 'system',
            default_review_mode: 'single',
            default_decomposition: 'us',
            notifications: { stopped_flow: true, review_requested: true },
          });
        default:
          return Promise.reject(`no handler for ${cmd}`);
      }
    });

    renderScreen();
    await advanceToReview(user);

    await user.click(screen.getByRole('button', { name: 'Dry run' }));
    expect(await screen.findByText('Not ready')).toBeInTheDocument();
    expect(screen.getByText('source_changed')).toBeInTheDocument();
  });

  it('does not confirm a draft that a late dry run no longer matches', async () => {
    const user = userEvent.setup();
    const host2 = { id: 'h2', name: 'Second host' };
    let resolveDry: (value: unknown) => void = () => {};
    const deferred = new Promise((resolve) => {
      resolveDry = resolve;
    });
    const launch = vi.fn();
    h.invoke.mockImplementation((cmd: string) => {
      switch (cmd) {
        case 'list_projects':
          return Promise.resolve([project]);
        case 'list_workflows':
          return Promise.resolve([workflowSummary]);
        case 'list_hosts':
          return Promise.resolve([host, host2]);
        case 'list_engines':
          return Promise.resolve([engine]);
        case 'get_role_assignments':
          return Promise.resolve({ implementer: 'eng1' });
        case 'get_workflow':
          return Promise.resolve(workflowDetail);
        case 'flow_dry_run':
          return deferred;
        case 'open_session':
          return Promise.resolve({ session_id: 's1', protocol_version: 1, state: 'idle', cursor: 0 });
        case 'flow_launch':
          launch();
          return Promise.resolve({ launched: true, run: null, preflight: null });
        case 'get_preferences':
          return Promise.resolve({
            appearance: 'system',
            default_review_mode: 'single',
            default_decomposition: 'us',
            notifications: { stopped_flow: true, review_requested: true },
          });
        default:
          return Promise.reject(`no handler for ${cmd}`);
      }
    });

    renderScreen();
    await advanceToReview(user);
    // Issue a dry run for the host-h1 draft; the response is still in flight.
    await user.click(screen.getByRole('button', { name: 'Dry run' }));

    // Change the host while the dry run is in flight.
    await user.click(screen.getByRole('button', { name: 'Back' }));
    await user.selectOptions(screen.getByLabelText('Host'), 'h2');
    await user.click(screen.getByRole('button', { name: 'Next' }));

    // The late response for the previous draft resolves now.
    await act(async () => {
      resolveDry(okVerdict());
    });

    // It does not confirm the changed draft: Start stays disabled and launches
    // nothing.
    expect(screen.queryByText('Ready to launch')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Start' })).toBeDisabled();
    await user.click(screen.getByRole('button', { name: 'Start' }));
    expect(launch).not.toHaveBeenCalled();
  });

  it('seeds topology from the preference, a workflow overrides it, and an explicit choice reaches the request', async () => {
    const user = userEvent.setup();
    let dryRunRequest: { review_mode: string; decomposition: string } | null = null;
    h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
      switch (cmd) {
        case 'list_projects':
          return Promise.resolve([project]);
        case 'list_workflows':
          return Promise.resolve([workflowSummary]);
        case 'list_hosts':
          return Promise.resolve([host]);
        case 'list_engines':
          return Promise.resolve([engine]);
        case 'get_role_assignments':
          return Promise.resolve({ implementer: 'eng1' });
        case 'get_workflow':
          // The workflow's topology is single/us.
          return Promise.resolve(workflowDetail);
        case 'get_preferences':
          // The preference default is multi/tickets.
          return Promise.resolve({
            appearance: 'system',
            default_review_mode: 'multi',
            default_decomposition: 'tickets',
            notifications: { stopped_flow: true, review_requested: true },
          });
        case 'flow_dry_run': {
          const request = args?.request as { review_mode: string; decomposition: string };
          dryRunRequest = { review_mode: request.review_mode, decomposition: request.decomposition };
          return Promise.resolve(okVerdict());
        }
        default:
          return Promise.reject(`no handler for ${cmd}`);
      }
    });

    renderScreen();

    await user.selectOptions(await screen.findByLabelText('Project'), 'p1');
    await user.type(screen.getByLabelText('Specification source'), 'spec://demo');
    await user.click(screen.getByRole('button', { name: 'Next' }));

    // On the Workflow step, before a workflow is chosen, the preference seeds
    // the topology: multi and tickets.
    const reviewMode = await screen.findByLabelText('Review mode');
    await waitFor(() => expect((reviewMode as HTMLSelectElement).value).toBe('multi'));
    expect((screen.getByLabelText('Decomposition') as HTMLSelectElement).value).toBe('tickets');

    // Choosing a workflow overrides the preference with its own topology.
    await user.selectOptions(await screen.findByLabelText('Workflow template'), 'wf1');
    await screen.findByLabelText('Revision');
    await waitFor(() =>
      expect((screen.getByLabelText('Review mode') as HTMLSelectElement).value).toBe('single'),
    );
    expect((screen.getByLabelText('Decomposition') as HTMLSelectElement).value).toBe('us');

    // An explicit choice wins over both, and travels to the prepared request.
    await user.selectOptions(screen.getByLabelText('Review mode'), 'multi');
    await user.click(screen.getByRole('button', { name: 'Next' }));

    // Multi review needs the four roles assigned before the step can be left.
    for (const role of ['implementer', 'a1', 'a2', 'arbitrator']) {
      await user.selectOptions(await screen.findByLabelText(role), 'eng1');
    }
    await user.selectOptions(screen.getByLabelText('Host'), 'h1');
    await user.click(screen.getByRole('button', { name: 'Next' }));

    await user.click(screen.getByRole('button', { name: 'Dry run' }));
    await waitFor(() => expect(dryRunRequest).not.toBeNull());
    expect(dryRunRequest).toEqual({ review_mode: 'multi', decomposition: 'us' });
  });
});
