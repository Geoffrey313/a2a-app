import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { axe } from 'jest-axe';
import type { ReviewCycleView } from '../api/types';

const h = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));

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

it('has no accessibility violations', async () => {
  h.invoke.mockResolvedValue(attached(true));
  const { container } = renderScreen();
  await waitFor(() => expect(screen.getByText('Implementation')).toBeInTheDocument());
  expect(await axe(container)).toHaveNoViolations();
});
