import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { axe } from 'jest-axe';
import type { MultiAuditView } from '../api/types';

const h = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));

import { MultiAuditReviews } from './MultiAuditReviews';
import { useFlowReviews } from './useFlowReviews';
import { ThemeProvider } from '../theme';

const RUN = 'run-019';

// The decisive finding sits at the end of a long report body: the component
// must keep the whole text, so a test can find this line.
const LATE_FINDING = 'the attach guard must assert topology equality before approval';
const A2_BODY = `${Array.from({ length: 30 }, (_, i) => `line ${i + 1}`).join('\n')}\n\n${LATE_FINDING}\n`;

function unattached(): MultiAuditView {
  return {
    app_run_id: RUN,
    flow_id: RUN,
    attached: false,
    review_mode: 'multi',
    decomposition: 'us',
    supported: true,
    rounds: [],
  };
}

function attached(): MultiAuditView {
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
        kind: 'plan',
        index: 1,
        outer_request_id: 'evt-outer',
        status: 'processed',
        comparison: 'diverged',
        expected_roles: ['a1', 'a2'],
        leaves: [
          {
            role: 'a1',
            auditor: 'a2a-us-019-a1-claude',
            engine: 'claude',
            focus: 'functional_correctness_and_testing',
            verdict: 'approved',
            report_ref: 'audits/plan/revision-01/evt-outer/auditor-a1-claude.md',
            report_sha256: 'a'.repeat(64),
            available: true,
            body: '# Functional review\n\nApproved.\n',
          },
          {
            role: 'a2',
            auditor: 'a2a-us-019-a2-codex',
            engine: 'codex',
            focus: 'architecture_robustness_and_simplicity',
            verdict: 'changes_requested',
            report_ref: 'audits/plan/revision-01/evt-outer/auditor-a2-codex.md',
            report_sha256: 'b'.repeat(64),
            available: true,
            body: A2_BODY,
          },
        ],
        arbitration: {
          arbitrator: 'a2a-us-019-arb-codex',
          verdict: 'changes_requested',
          report_ref: 'audits/plan/revision-01/evt-outer/arbitration.md',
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

function Harness({ run = RUN }: { run?: string }) {
  const reviews = useFlowReviews(run);
  return <MultiAuditReviews reviews={reviews} />;
}

function renderScreen(run = RUN) {
  return render(
    <ThemeProvider>
      <Harness run={run} />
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

it('offers its own attach affordance when the multi run is not attached', async () => {
  h.invoke.mockResolvedValueOnce(unattached());
  renderScreen();
  expect(await screen.findByText('Attach a canonical run')).toBeInTheDocument();
  expect(screen.getByLabelText('Canonical run directory')).toBeInTheDocument();
  // The projection records no verdict: there is no approve or request-changes action.
  expect(screen.queryByRole('button', { name: /approve/i })).toBeNull();
});

it('renders both independent leaves and the arbiter decision after attaching', async () => {
  h.invoke.mockResolvedValueOnce(unattached()); // flow_audits on mount
  h.invoke.mockResolvedValueOnce({ app_run_id: RUN }); // attach_flow_run (cycle, ignored)
  h.invoke.mockResolvedValueOnce(attached()); // flow_audits re-read
  renderScreen();

  const field = await screen.findByLabelText('Canonical run directory');
  await userEvent.type(field, '/runs/019');
  await userEvent.click(screen.getByRole('button', { name: 'Attach' }));

  expect(await screen.findByText('Plan revision 1')).toBeInTheDocument();
  // Both auditors are identified from the pinned topology.
  expect(screen.getByText('a2a-us-019-a1-claude')).toBeInTheDocument();
  expect(screen.getByText('a2a-us-019-a2-codex')).toBeInTheDocument();
  // The divergence is surfaced, and the arbiter's resolution is shown.
  expect(screen.getByText('diverged')).toBeInTheDocument();
  expect(screen.getByText('Arbitration')).toBeInTheDocument();
});

it('keeps the whole report body with no preview truncation', async () => {
  h.invoke.mockResolvedValueOnce(attached()); // flow_audits on mount (already attached)
  renderScreen();
  // The decisive finding is placed late in a long body; it must still be present.
  expect(await screen.findByText(new RegExp(LATE_FINDING))).toBeInTheDocument();
});

it('names the reference and digest when a report body is unavailable', async () => {
  const view = attached();
  view.rounds![0].leaves![1].available = false;
  view.rounds![0].leaves![1].body = undefined;
  h.invoke.mockResolvedValueOnce(view);
  renderScreen();
  expect(await screen.findByText(/too large to show inline/)).toBeInTheDocument();
});

it('explains when the topology is not multi/us', async () => {
  h.invoke.mockResolvedValueOnce({
    ...unattached(),
    review_mode: 'single',
    supported: false,
  });
  renderScreen();
  expect(await screen.findByText(/shown for a multi\/us run/)).toBeInTheDocument();
});

it('does not leak the previous run when the next run fails to load', async () => {
  h.invoke.mockResolvedValueOnce(attached()); // run-A attached
  const { rerender } = render(
    <ThemeProvider>
      <Harness run="run-A" />
    </ThemeProvider>,
  );
  expect(await screen.findByText('Plan revision 1')).toBeInTheDocument();

  h.invoke.mockRejectedValueOnce({ code: 'unknown_run', message: 'no such run' });
  rerender(
    <ThemeProvider>
      <Harness run="run-B" />
    </ThemeProvider>,
  );
  expect(await screen.findByRole('alert')).toBeInTheDocument();
  expect(screen.queryByText('Plan revision 1')).toBeNull();
  expect(screen.queryByText('a2a-us-019-a1-claude')).toBeNull();
});

it('has no accessibility violations', async () => {
  h.invoke.mockResolvedValue(attached());
  const { container } = renderScreen();
  await waitFor(() => expect(screen.getByText('Plan revision 1')).toBeInTheDocument());
  expect(await axe(container)).toHaveNoViolations();
});
