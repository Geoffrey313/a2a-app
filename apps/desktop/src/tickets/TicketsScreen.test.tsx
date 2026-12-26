import { fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { axe } from 'jest-axe';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { Ticket, TicketInput, TicketPatch } from '../api/types';

const h = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock('@tauri-apps/api/core', () => ({ invoke: h.invoke }));

import { TicketsScreen } from './TicketsScreen';
import { ThemeProvider } from '../theme';

const FLOW = 'local';
let tickets: Ticket[];
// A hook to delay the next update_ticket response, to exercise overlap.
let updateGate: Promise<void> | null = null;
// When set, a flow-filtered list read fails, to exercise a scoped read failure.
let failFlowList = false;

function seed(
  id: string,
  title: string,
  deps: string[],
  state: Ticket['state'],
  runId: string | null,
): Ticket {
  return {
    id,
    title,
    state,
    deps,
    run_id: runId,
    acceptance: `${title} proof`,
    created_at_ms: 0,
    updated_at_ms: 0,
  };
}

// Cycle detection mirroring the daemon, so a refused edit rejects like the wire.
function hasCycle(set: Ticket[]): boolean {
  const byId = new Map(set.map((t) => [t.id, t]));
  const mark = new Map<string, number>();
  const visit = (id: string): boolean => {
    if (mark.get(id) === 1) return true;
    if (mark.get(id) === 2) return false;
    mark.set(id, 1);
    for (const d of byId.get(id)?.deps ?? []) if (visit(d)) return true;
    mark.set(id, 2);
    return false;
  };
  return set.some((t) => visit(t.id));
}

beforeEach(() => {
  (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {};
  updateGate = null;
  failFlowList = false;
  // Base is attached to the flow; Dependent is unattached and depends on Base.
  tickets = [
    seed('t1', 'Base', [], 'todo', FLOW),
    seed('t2', 'Dependent', ['t1'], 'in_progress', null),
  ];
  h.invoke.mockReset();
  // A Tauri command rejection crosses the boundary as a plain string.
  h.invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case 'get_state':
        return { state: 'idle', cursor: 0, flow_id: FLOW };
      case 'list_tickets': {
        const runId = (args?.runId as string | null) ?? null;
        if (runId && failFlowList) throw 'read_failed';
        return runId ? tickets.filter((t) => t.run_id === runId) : tickets.slice();
      }
      case 'get_ticket': {
        const t = tickets.find((x) => x.id === args?.id);
        if (!t) throw 'unknown_ticket';
        return t;
      }
      case 'create_ticket': {
        const input = args?.input as TicketInput;
        const created: Ticket = {
          id: `t${tickets.length + 1}`,
          title: input.title,
          state: input.state ?? 'todo',
          deps: input.deps ?? [],
          run_id: input.run_id && input.run_id.trim() !== '' ? input.run_id : null,
          acceptance: input.acceptance ?? '',
          created_at_ms: 0,
          updated_at_ms: 0,
        };
        const candidate = [...tickets, created];
        if (created.deps.some((d) => !candidate.some((t) => t.id === d))) throw 'unknown_dependency';
        if (hasCycle(candidate)) throw 'dependency_cycle';
        tickets = candidate;
        return created;
      }
      case 'update_ticket': {
        if (updateGate) {
          const gate = updateGate;
          updateGate = null;
          await gate;
        }
        const patch = args?.patch as TicketPatch;
        const index = tickets.findIndex((t) => t.id === args?.id);
        if (index === -1) throw 'unknown_ticket';
        const cur = tickets[index];
        const updated: Ticket = {
          ...cur,
          title: patch.title ?? cur.title,
          state: patch.state ?? cur.state,
          deps: patch.deps ?? cur.deps,
          acceptance: patch.acceptance ?? cur.acceptance,
          run_id:
            patch.run_id === undefined
              ? cur.run_id
              : patch.run_id && patch.run_id.trim() !== ''
                ? patch.run_id
                : null,
        };
        const candidate = tickets.map((t) => (t.id === cur.id ? updated : t));
        if (hasCycle(candidate)) throw 'dependency_cycle';
        tickets = candidate;
        return updated;
      }
      case 'delete_ticket': {
        const id = args?.id as string;
        if (!tickets.some((t) => t.id === id)) throw 'unknown_ticket';
        if (tickets.some((t) => t.id !== id && t.deps.includes(id))) throw 'ticket_referenced';
        tickets = tickets.filter((t) => t.id !== id);
        return undefined;
      }
      default:
        throw `no handler for ${cmd}`;
    }
  });
});

function renderScreen() {
  return render(
    <ThemeProvider defaultMode="light">
      <TicketsScreen />
    </ThemeProvider>,
  );
}

describe('TicketsScreen', () => {
  it('lists tickets with the dependency graph and the execution table', async () => {
    renderScreen();
    const list = await screen.findByLabelText('Tickets catalog');
    expect(within(list).getByText('Base')).toBeInTheDocument();
    expect(within(list).getByText('Dependent')).toBeInTheDocument();
    expect(screen.getByRole('region', { name: 'Dependency graph' })).toBeInTheDocument();
    const table = screen.getByRole('table', { name: 'Ticket execution' });
    expect(within(table).getByText('Dependent')).toBeInTheDocument();
    // Dependent names its prerequisite by title in the Dependency cell.
    expect(within(table).getAllByText('Base').length).toBeGreaterThanOrEqual(1);
  });

  it('creates a ticket from the screen and lists it (CA-01)', async () => {
    renderScreen();
    await screen.findByLabelText('Tickets catalog');
    await userEvent.click(screen.getByRole('button', { name: 'New ticket' }));
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'New work' } });
    await userEvent.click(screen.getByRole('button', { name: 'Create' }));
    await waitFor(() => expect(tickets).toHaveLength(3));
    await waitFor(() =>
      expect(
        within(screen.getByLabelText('Tickets catalog')).getByText('New work'),
      ).toBeInTheDocument(),
    );
  });

  it('changes a ticket state through the daemon (CA-01)', async () => {
    renderScreen();
    const list = await screen.findByLabelText('Tickets catalog');
    await userEvent.click(within(list).getByText('Base'));
    const inspector = await screen.findByLabelText('Inspector');
    fireEvent.change(within(inspector).getByLabelText('State'), { target: { value: 'done' } });
    await waitFor(() => expect(tickets.find((t) => t.id === 't1')?.state).toBe('done'));
  });

  it('refuses a cyclic dependency edit and keeps the graph (CA-02)', async () => {
    renderScreen();
    const list = await screen.findByLabelText('Tickets catalog');
    await userEvent.click(within(list).getByText('Base'));
    const inspector = await screen.findByLabelText('Inspector');
    const deps = within(inspector).getByRole('group', { name: 'Dependencies' });
    await userEvent.click(within(deps).getByLabelText('Dependent'));
    expect(await screen.findByRole('alert')).toHaveTextContent('dependency_cycle');
    expect(tickets.find((t) => t.id === 't1')?.deps).toEqual([]);
  });

  it('refuses deleting a still-referenced ticket, then deletes the leaf (CA-del)', async () => {
    renderScreen();
    const list = await screen.findByLabelText('Tickets catalog');
    await userEvent.click(within(list).getByText('Base'));
    let inspector = await screen.findByLabelText('Inspector');
    await userEvent.click(within(inspector).getByRole('button', { name: 'Delete ticket' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('ticket_referenced');
    expect(tickets.some((t) => t.id === 't1')).toBe(true);
    await userEvent.click(within(list).getByText('Dependent'));
    inspector = await screen.findByLabelText('Inspector');
    await userEvent.click(within(inspector).getByRole('button', { name: 'Delete ticket' }));
    await waitFor(() => expect(tickets.some((t) => t.id === 't2')).toBe(false));
  });

  it('consults the current flow and hides unattached tickets (L3)', async () => {
    renderScreen();
    const list = await screen.findByLabelText('Tickets catalog');
    await within(list).findByText('Dependent');
    fireEvent.change(screen.getByLabelText('Show'), { target: { value: 'flow' } });
    // The daemon is consulted by flow id, and only attached tickets remain.
    await waitFor(() =>
      expect(
        h.invoke.mock.calls.some(([cmd, a]) => cmd === 'list_tickets' && a?.runId === FLOW),
      ).toBe(true),
    );
    await waitFor(() => expect(within(list).queryByText('Dependent')).toBeNull());
    expect(within(list).getByText('Base')).toBeInTheDocument();
  });

  it('keeps a confirmed state when a later attach resolves first (out-of-order)', async () => {
    renderScreen();
    const list = await screen.findByLabelText('Tickets catalog');
    await userEvent.click(within(list).getByText('Dependent'));
    const inspector = await screen.findByLabelText('Inspector');
    // Hold the state-change response, then fire the attach before it resolves.
    let release!: () => void;
    updateGate = new Promise<void>((r) => (release = r));
    fireEvent.change(within(inspector).getByLabelText('State'), { target: { value: 'done' } });
    fireEvent.click(within(inspector).getByLabelText(`Attach to flow ${FLOW}`));
    release();
    // Both mutations land in order: the store ends with state done and attached.
    await waitFor(() => {
      const t = tickets.find((x) => x.id === 't2');
      expect(t?.state === 'done' && t?.run_id === FLOW).toBe(true);
    });
    // The UI reflects the confirmed attachment, not the stale earlier response.
    await waitFor(() =>
      expect(
        (within(inspector).getByLabelText(`Attach to flow ${FLOW}`) as HTMLInputElement).checked,
      ).toBe(true),
    );
  });

  it('creates only once when the button is double-clicked during a pending mutation (C020-05)', async () => {
    renderScreen();
    const list = await screen.findByLabelText('Tickets catalog');
    // Hold a prior mutation so the queued create cannot start yet.
    await userEvent.click(within(list).getByText('Base'));
    const inspector = await screen.findByLabelText('Inspector');
    let release!: () => void;
    updateGate = new Promise<void>((r) => (release = r));
    fireEvent.change(within(inspector).getByLabelText('State'), { target: { value: 'done' } });
    // Open the form and double-click Create while the update is pending.
    await userEvent.click(screen.getByRole('button', { name: 'New ticket' }));
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'Once' } });
    const createBtn = screen.getByRole('button', { name: 'Create' });
    fireEvent.click(createBtn);
    fireEvent.click(createBtn);
    release();
    await waitFor(() => expect(tickets.some((t) => t.title === 'Once')).toBe(true));
    const creates = h.invoke.mock.calls.filter(([cmd]) => cmd === 'create_ticket');
    expect(creates).toHaveLength(1);
    expect(tickets.filter((t) => t.title === 'Once')).toHaveLength(1);
  });

  it('keeps the confirmed scope and reports when a flow read fails (C020-06)', async () => {
    renderScreen();
    const list = await screen.findByLabelText('Tickets catalog');
    await within(list).findByText('Dependent');
    failFlowList = true;
    fireEvent.change(screen.getByLabelText('Show'), { target: { value: 'flow' } });
    // The failed read is reported and the previous scope is kept, so the
    // unattached ticket stays visible rather than lingering under a flow filter.
    expect(await screen.findByRole('alert')).toHaveTextContent('read_failed');
    expect((screen.getByLabelText('Show') as HTMLSelectElement).value).toBe('all');
    expect(within(list).getByText('Dependent')).toBeInTheDocument();
  });

  it('has no accessibility violations', async () => {
    const { container } = renderScreen();
    await screen.findByLabelText('Tickets catalog');
    expect(await axe(container)).toHaveNoViolations();
  });
});
