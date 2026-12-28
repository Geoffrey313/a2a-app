import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { axe } from 'jest-axe';
import type { AuditRoundView, MultiAuditView, ReviewCycleView } from '../api/types';

const h = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));

import { SingleReviewScreen, RunContextBody } from './SingleReviewScreen';
import { useSingleReview } from './useSingleReview';
import { useFlowReviews } from '../reviews/useFlowReviews';
import { ThemeProvider } from '../theme';

const RUN = 'run-013';

// The single cycle a multi/us run reads as: the cycle is unsupported for a
// multi review, but it still carries review_mode 'multi' so the screen routes
// to the Reviews section instead of the single-cycle cards.
function multiCycle(): ReviewCycleView {
  return { ...unattached(), review_mode: 'multi', supported: false };
}

// A one-round multi-audit projection, attached, whose round status advances
// from a local decision to a received one between two reads.
function multiAudit(status: AuditRoundView['status']): MultiAuditView {
  const processed = status === 'processed';
  return {
    app_run_id: RUN,
    flow_id: RUN,
    attached: true,
    run_directory: '/runs/019',
    review_mode: 'multi',
    decomposition: 'us',
    supported: true,
    rounds: [
      {
        kind: 'code',
        index: 1,
        outer_request_id: 'evt-outer',
        status,
        comparison: 'diverged',
        expected_roles: ['a1', 'a2'],
        leaves: [
          {
            role: 'a1',
            auditor: 'agent-a1',
            verdict: 'approved',
            report_ref: 'audits/code/iteration-01/evt-outer/auditor-a1-claude.md',
            report_sha256: 'a1a1a1a1a1a1',
            available: true,
            body: 'Leaf a1 report',
          },
          {
            role: 'a2',
            auditor: 'agent-a2',
            verdict: 'changes_requested',
            report_ref: 'audits/code/iteration-01/evt-outer/auditor-a2-codex.md',
            report_sha256: 'a2a2a2a2a2a2',
            available: true,
            body: 'Leaf a2 report',
          },
        ],
        arbitration: {
          arbitrator: 'arb-agent',
          verdict: 'changes_requested',
          report_ref: 'audits/code/iteration-01/evt-outer/arbitration.md',
          report_sha256: 'arbarbarbarb',
          processed,
          covered_roles: ['a1', 'a2'],
          available: true,
          body: 'Arbitration decision',
        },
      },
    ],
  };
}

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

// Mirror App's wiring: the hook is owned above the screen and passed in, so the
// test exercises the real hook against the mocked IPC bridge.
function Harness() {
  const review = useSingleReview(RUN);
  return <SingleReviewScreen runId={RUN} review={review} />;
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
});

afterEach(() => {
  delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
});

it('offers to attach a canonical run when the flow is not attached', async () => {
  h.invoke.mockResolvedValueOnce(unattached());
  renderScreen();
  expect(await screen.findByText('Attach a canonical run')).toBeInTheDocument();
  // No verdict input exists: the only action is the attach link.
  expect(screen.getByRole('button', { name: 'Attach' })).toBeInTheDocument();
  expect(screen.queryByRole('button', { name: /approve/i })).toBeNull();
});

it('attaches and shows the five phases with a satisfied conclusion guard', async () => {
  h.invoke.mockResolvedValueOnce(unattached()); // initial flow_cycle
  h.invoke.mockResolvedValueOnce(attached(true)); // attach_flow_run
  renderScreen();

  const field = await screen.findByLabelText('Canonical run directory');
  await userEvent.type(field, '/runs/013');
  await userEvent.click(screen.getByRole('button', { name: 'Attach' }));

  expect(await screen.findByText('Implementation')).toBeInTheDocument();
  expect(screen.getByRole('heading', { name: 'Writeback' })).toBeInTheDocument();
  const conclude = screen.getByRole('button', { name: 'Conclude' });
  expect(conclude).toBeEnabled();
});

it('keeps Conclude disabled and lists the blocks when the guard is not satisfied', async () => {
  h.invoke.mockResolvedValueOnce(attached(false));
  renderScreen();
  expect(await screen.findByText('no_independent_approval')).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Conclude' })).toBeDisabled();
});

it('surfaces a writeback refusal from conclude as an alert', async () => {
  h.invoke.mockResolvedValueOnce(attached(true)); // flow_cycle
  h.invoke.mockRejectedValueOnce({
    code: 'writeback_pending',
    message: 'The writeback is required but has not been published yet.',
  });
  renderScreen();

  const conclude = await screen.findByRole('button', { name: 'Conclude' });
  await userEvent.click(conclude);
  const alert = await screen.findByRole('alert');
  expect(alert).toHaveTextContent('writeback_pending');
});

it('reports an unsupported topology', async () => {
  // A tickets-decomposed flow is neither single nor multi review: the single
  // cycle is unavailable and the multi Reviews section does not take over.
  h.invoke.mockResolvedValueOnce({
    ...unattached(),
    decomposition: 'tickets',
    supported: false,
  });
  renderScreen();
  expect(
    await screen.findByText('The single-review cycle is unavailable for this topology.'),
  ).toBeInTheDocument();
});

it('does not leak the previous run when the next run fails to load', async () => {
  // Mirror App: the hook is keyed by runId and owned above the screen. Opening a
  // second run whose load fails must not keep the first run's phases, writeback
  // or an active Conclude button.
  function SelectHarness({ run }: { run: string }) {
    const review = useSingleReview(run);
    return <SingleReviewScreen key={run} runId={run} review={review} />;
  }
  h.invoke.mockResolvedValueOnce(attached(true)); // run-A loads, concludable
  const { rerender } = render(
    <ThemeProvider>
      <SelectHarness run="run-A" />
    </ThemeProvider>,
  );
  expect(await screen.findByRole('button', { name: 'Conclude' })).toBeEnabled();

  // Select run-B; its cycle read fails.
  h.invoke.mockRejectedValueOnce({ code: 'unknown_run', message: 'no such run' });
  rerender(
    <ThemeProvider>
      <SelectHarness run="run-B" />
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

it('refreshes the multi projection and advances the verdict without changing screens', async () => {
  // Mirror App's inspector wiring: both hooks are owned above the screen, and
  // the inspector reads the multi projection for a multi run.
  function MultiHarness() {
    const review = useSingleReview(RUN);
    const reviews = useFlowReviews(RUN);
    return (
      <>
        <SingleReviewScreen runId={RUN} review={review} reviews={reviews} />
        <div aria-label="inspector">
          <RunContextBody cycle={review.cycle} audit={reviews.audit} />
        </div>
      </>
    );
  }

  let auditReads = 0;
  h.invoke.mockImplementation((cmd: string) => {
    if (cmd === 'flow_cycle') return Promise.resolve(multiCycle());
    if (cmd === 'flow_audits') {
      auditReads += 1;
      // A verdict arrives between the first and second read.
      return Promise.resolve(multiAudit(auditReads === 1 ? 'decided_local' : 'processed'));
    }
    return Promise.reject(new Error(`unexpected command ${cmd}`));
  });

  render(
    <ThemeProvider>
      <MultiHarness />
    </ThemeProvider>,
  );

  // The Reviews section is shown (not the single-cycle cards) and the round is
  // decided locally, not yet received.
  expect(await screen.findByText('decided · not yet received')).toBeInTheDocument();
  // The inspector agrees with the attached centre: it shows the run context,
  // not the attach prompt.
  const inspector = screen.getByLabelText('inspector');
  expect(inspector).toHaveTextContent('/runs/019');
  expect(inspector).not.toHaveTextContent(/Attach a canonical run to see its context/);

  // Refresh reloads the multi projection; the verdict becomes received.
  await userEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  expect(await screen.findByText('decision received')).toBeInTheDocument();
  expect(auditReads).toBeGreaterThanOrEqual(2);
});

it('shows the multi run context in the inspector when attached', () => {
  render(
    <ThemeProvider>
      <RunContextBody cycle={multiCycle()} audit={multiAudit('processed')} />
    </ThemeProvider>,
  );
  // The multi projection drives the panel, so it shows the run directory and
  // topology rather than contradicting the attached Reviews section.
  expect(screen.getByText('/runs/019')).toBeInTheDocument();
  expect(screen.getByText('multi · us')).toBeInTheDocument();
});

it('has no accessibility violations', async () => {
  h.invoke.mockResolvedValue(attached(true));
  const { container } = renderScreen();
  await waitFor(() => expect(screen.getByText('Implementation')).toBeInTheDocument());
  expect(await axe(container)).toHaveNoViolations();
});
