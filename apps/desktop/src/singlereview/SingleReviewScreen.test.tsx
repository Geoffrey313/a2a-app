import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { axe } from 'jest-axe';
import type {
  ArtifactReadView,
  ReviewCycleView,
  RunArtifactsView,
  RunEventsView,
} from '../api/types';

const h = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: h.listen }));

import { SingleReviewScreen, RunContextBody } from './SingleReviewScreen';
import { useSingleReview } from './useSingleReview';
import { ThemeProvider } from '../theme';

const RUN = 'run-013';

function unattached(): ReviewCycleView {
  return {
    app_run_id: RUN,
    flow_id: RUN,
    attached: false,
    review_mode: 'single',
    decomposition: 'us',
    supported: true,
    concluded: false,
    conclusion_ready: false,
    writeback: { enabled: true, outcome: 'unknown' },
  };
}

function attached(ready: boolean): ReviewCycleView {
  return {
    app_run_id: RUN,
    flow_id: RUN,
    attached: true,
    run_directory: '/runs/013',
    review_mode: 'single',
    decomposition: 'us',
    supported: true,
    concluded: false,
    conclusion_ready: ready,
    phases: [
      { phase: 'plan', status: 'done' },
      { phase: 'review', status: 'done' },
      { phase: 'implementation', status: 'done' },
      {
        phase: 'audit',
        status: ready ? 'done' : 'pending',
        evidence: ready
          ? [
              {
                phase: 'audit',
                kind: 'code_approved',
                iteration: 1,
                approved: true,
                auditor: 'a2a-us-013-codex',
                report_ref: 'audits/code-i1.md',
                stale: false,
              },
            ]
          : [],
      },
      { phase: 'writeback', status: 'in_progress' },
    ],
    blocks: ready ? [] : ['no_independent_approval'],
    writeback: { enabled: true, authorized_target: 'doc-013', outcome: 'pending' },
  };
}

function emptyEvents(attachedFlag = true): RunEventsView {
  return { app_run_id: RUN, attached: attachedFlag, events: [], truncated: false };
}

function emptyArtifacts(attachedFlag = true): RunArtifactsView {
  return { app_run_id: RUN, attached: attachedFlag, items: [] };
}

// Every run read fans out to flow_cycle + flow_events + flow_artifacts, so the
// tests dispatch by command rather than by call order. A handler may throw to
// reject that command; the rest use safe defaults.
interface Handlers {
  flow_cycle?: (runId: string) => ReviewCycleView;
  attach_flow_run?: (runId: string, runDirectory: string) => ReviewCycleView;
  conclude_flow?: (runId: string, target: string) => unknown;
  flow_events?: (runId: string) => RunEventsView;
  flow_artifacts?: (runId: string) => RunArtifactsView;
  read_artifact?: (runId: string, artifactRef: string) => ArtifactReadView;
  list_sessions?: () => unknown;
}

function install(handlers: Handlers) {
  h.invoke.mockImplementation((cmd: string, args: Record<string, unknown> = {}) => {
    const runId = args.runId as string;
    switch (cmd) {
      case 'flow_cycle':
        return Promise.resolve().then(() => (handlers.flow_cycle ?? (() => unattached()))(runId));
      case 'attach_flow_run':
        return Promise.resolve().then(() =>
          (handlers.attach_flow_run ?? (() => attached(true)))(runId, args.runDirectory as string),
        );
      case 'conclude_flow':
        return Promise.resolve().then(() =>
          (handlers.conclude_flow ?? (() => ({ outcome: 'verified' })))(runId, args.target as string),
        );
      case 'flow_events':
        return Promise.resolve().then(() => (handlers.flow_events ?? (() => emptyEvents()))(runId));
      case 'flow_artifacts':
        return Promise.resolve().then(() =>
          (handlers.flow_artifacts ?? (() => emptyArtifacts()))(runId),
        );
      case 'read_artifact':
        return Promise.resolve().then(() =>
          (handlers.read_artifact ??
            ((_r: string, ref: string): ArtifactReadView => ({
              app_run_id: RUN,
              artifact_ref: ref,
              label: ref,
              kind: 'unavailable',
              reason: 'no safe preview',
            })))(runId, args.artifactRef as string),
        );
      case 'list_sessions':
        return Promise.resolve().then(() => (handlers.list_sessions ?? (() => []))());
      default:
        return Promise.reject(new Error(`unexpected command ${cmd}`));
    }
  });
}

function Harness({ run = RUN }: { run?: string }) {
  const review = useSingleReview(run);
  return <SingleReviewScreen key={run} runId={run} review={review} />;
}

function renderScreen() {
  return render(
    <ThemeProvider>
      <Harness />
    </ThemeProvider>,
  );
}

beforeEach(() => {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
  h.invoke.mockReset();
  h.listen.mockReset();
  h.listen.mockResolvedValue(() => undefined);
});

afterEach(() => {
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
});

it('offers to attach a canonical run when the flow is not attached', async () => {
  install({ flow_cycle: () => unattached() });
  renderScreen();
  expect(await screen.findByText('Attach a canonical run')).toBeInTheDocument();
  // No verdict input exists: the only action is the attach link.
  expect(screen.getByRole('button', { name: 'Attach' })).toBeInTheDocument();
  expect(screen.queryByRole('button', { name: /approve/i })).toBeNull();
});

it('attaches and shows the five phases with a satisfied conclusion guard', async () => {
  let isAttached = false;
  install({
    flow_cycle: () => (isAttached ? attached(true) : unattached()),
    attach_flow_run: () => {
      isAttached = true;
      return attached(true);
    },
  });
  renderScreen();

  const field = await screen.findByLabelText('Canonical run directory');
  await userEvent.type(field, '/runs/013');
  await userEvent.click(screen.getByRole('button', { name: 'Attach' }));

  // The Overview tab lists every cycle phase and offers the conclusion guard.
  expect(await screen.findByText('Implementation')).toBeInTheDocument();
  expect(screen.getByRole('heading', { name: 'Conclusion' })).toBeInTheDocument();
  const conclude = screen.getByRole('button', { name: 'Conclude' });
  expect(conclude).toBeEnabled();

  // The Reviews tab keeps the review, audit and writeback evidence accessible.
  await userEvent.click(screen.getByRole('tab', { name: 'Reviews' }));
  expect(await screen.findByRole('heading', { name: 'Reviews and writeback' })).toBeInTheDocument();
  expect(screen.getByText('code_approved')).toBeInTheDocument();
});

it('keeps Conclude disabled and lists the blocks when the guard is not satisfied', async () => {
  install({ flow_cycle: () => attached(false) });
  renderScreen();
  expect(await screen.findByText('no_independent_approval')).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Conclude' })).toBeDisabled();
});

it('surfaces a writeback refusal from conclude as an alert', async () => {
  install({
    flow_cycle: () => attached(true),
    conclude_flow: () => {
      throw {
        code: 'writeback_pending',
        message: 'The writeback is required but has not been published yet.',
      };
    },
  });
  renderScreen();

  const conclude = await screen.findByRole('button', { name: 'Conclude' });
  await userEvent.click(conclude);
  const alert = await screen.findByRole('alert');
  expect(alert).toHaveTextContent('writeback_pending');
});

it('reports an unsupported topology', async () => {
  install({ flow_cycle: () => ({ ...unattached(), review_mode: 'multi', supported: false }) });
  renderScreen();
  expect(
    await screen.findByText('The single-review cycle is unavailable for this topology.'),
  ).toBeInTheDocument();
});

it('lists the run events in the Events tab', async () => {
  install({
    flow_cycle: () => attached(true),
    flow_events: () => ({
      app_run_id: RUN,
      attached: true,
      events: [
        {
          event_type: 'CODE_APPROVED',
          event_id: 'e1',
          from: 'auditor',
          to: 'impl',
          iteration: 1,
          commit: 'abcdef123456',
          timestamp: '2026-12-28T00:00:00Z',
          artifact: 'audits/code-i1.md',
        },
      ],
      truncated: false,
    }),
  });
  renderScreen();
  await screen.findByText('Implementation');
  await userEvent.click(screen.getByRole('tab', { name: 'Events' }));
  expect(await screen.findByText('CODE_APPROVED')).toBeInTheDocument();
});

it('opens a structured artifact and refuses a prose body (CA-03)', async () => {
  install({
    flow_cycle: () => attached(true),
    flow_artifacts: () => ({
      app_run_id: RUN,
      attached: true,
      items: [
        { artifact_ref: 'state.json', label: 'Workflow state', category: 'structured', kind: 'fields', exists: true },
        {
          artifact_ref: 'implementation.md',
          label: 'Implementation report',
          category: 'report',
          kind: 'unavailable',
          exists: true,
        },
      ],
    }),
    read_artifact: (_r, ref) =>
      ref === 'state.json'
        ? {
            app_run_id: RUN,
            artifact_ref: ref,
            label: 'Workflow state',
            kind: 'fields',
            fields: [{ label: 'Status', value: 'CODE_APPROVED' }],
          }
        : {
            app_run_id: RUN,
            artifact_ref: ref,
            label: ref,
            kind: 'unavailable',
            reason: 'free-form content has no safe preview; the body is not transmitted',
          },
  });
  renderScreen();
  await screen.findByText('Implementation');
  await userEvent.click(screen.getByRole('tab', { name: 'Artifacts' }));

  // A structured artifact opens on controlled fields.
  await userEvent.click(await screen.findByRole('button', { name: /Workflow state/ }));
  expect(await screen.findByText('Status')).toBeInTheDocument();
  expect(screen.getByText('CODE_APPROVED')).toBeInTheDocument();

  // A prose report opens as unavailable; its body is never transmitted.
  await userEvent.click(screen.getByRole('button', { name: /Implementation report/ }));
  expect(await screen.findByText(/the body is not transmitted/)).toBeInTheDocument();
});

it('shows a failed events read as an error, not an empty tab', async () => {
  // The cycle stays available while the events read fails. The Events tab must
  // show the failure, not substitute an empty "no events" result.
  let eventsOk = false;
  install({
    flow_cycle: () => attached(true),
    flow_events: () => {
      if (!eventsOk) {
        throw { code: 'transport', message: 'events read failed' };
      }
      return {
        app_run_id: RUN,
        attached: true,
        events: [
          { event_type: 'PLAN_APPROVED', event_id: 'e1', from: 'auditor', to: 'impl', timestamp: 't' },
        ],
        truncated: false,
      };
    },
  });
  renderScreen();
  await screen.findByText('Implementation');
  await userEvent.click(screen.getByRole('tab', { name: 'Events' }));
  expect(await screen.findByText(/could not be loaded/)).toBeInTheDocument();
  // The header reflects the partial failure rather than showing a clean "live".
  expect(screen.queryByText('live')).toBeNull();

  // Once the events read recovers, a later tick surfaces the data.
  eventsOk = true;
  expect(await screen.findByText('PLAN_APPROVED', {}, { timeout: 4000 })).toBeInTheDocument();
});

it('surfaces an artifact open failure with a retry', async () => {
  let openOk = false;
  install({
    flow_cycle: () => attached(true),
    flow_artifacts: () => ({
      app_run_id: RUN,
      attached: true,
      items: [
        { artifact_ref: 'state.json', label: 'Workflow state', category: 'structured', kind: 'fields', exists: true },
      ],
    }),
    read_artifact: (_r, ref) => {
      if (!openOk) {
        throw { code: 'transport', message: 'read failed' };
      }
      return { app_run_id: RUN, artifact_ref: ref, label: 'Workflow state', kind: 'fields', fields: [{ label: 'Status', value: 'REVIEWING' }] };
    },
  });
  renderScreen();
  await screen.findByText('Implementation');
  await userEvent.click(screen.getByRole('tab', { name: 'Artifacts' }));
  await userEvent.click(await screen.findByRole('button', { name: /Workflow state/ }));
  // The failed open is visible and replayable, not a silent rejection.
  expect(await screen.findByText(/could not be opened/)).toBeInTheDocument();
  openOk = true;
  await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
  expect(await screen.findByText('REVIEWING')).toBeInTheDocument();
});

it('does not leak the previous run when the next run fails to load', async () => {
  // The hook is keyed by runId and owned above the screen. Opening a second run
  // whose load fails must not keep the first run's phases, writeback or an
  // active Conclude button.
  install({
    flow_cycle: (runId) => {
      if (runId === 'run-A') {
        return attached(true);
      }
      throw { code: 'unknown_run', message: 'no such run' };
    },
  });
  const { rerender } = render(
    <ThemeProvider>
      <Harness run="run-A" />
    </ThemeProvider>,
  );
  expect(await screen.findByRole('button', { name: 'Conclude' })).toBeEnabled();

  // Select run-B; its cycle read fails.
  rerender(
    <ThemeProvider>
      <Harness run="run-B" />
    </ThemeProvider>,
  );
  // The error is shown and none of run-A's evidence or actions remain.
  expect(await screen.findByRole('alert')).toBeInTheDocument();
  expect(screen.queryByText('Implementation')).toBeNull();
  expect(screen.queryByRole('button', { name: 'Conclude' })).toBeNull();
  expect(screen.queryByText('audits/code-i1.md')).toBeNull();
});

it('shows the attached run context in the shell inspector', () => {
  render(
    <ThemeProvider>
      <RunContextBody cycle={attached(true)} />
    </ThemeProvider>,
  );
  expect(screen.getByText('/runs/013')).toBeInTheDocument();
  expect(screen.getByText('doc-013')).toBeInTheDocument();
});

it('prompts to attach when the inspector has no attached run', () => {
  render(
    <ThemeProvider>
      <RunContextBody cycle={unattached()} />
    </ThemeProvider>,
  );
  expect(screen.getByText(/Attach a canonical run to see its context/)).toBeInTheDocument();
});

it('has no accessibility violations', async () => {
  install({ flow_cycle: () => attached(true) });
  const { container } = renderScreen();
  await waitFor(() => expect(screen.getByText('Implementation')).toBeInTheDocument());
  expect(await axe(container)).toHaveNoViolations();
});
