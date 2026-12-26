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

function seed(id: string, title: string, deps: string[], state: Ticket['state']): Ticket {
  return {
    id,
    title,
    state,
    deps,
    run_id: FLOW,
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
  tickets = [seed('t1', 'Base', [], 'todo'), seed('t2', 'Dependent', ['t1'], 'in_progress')];
  h.invoke.mockReset();
  // A Tauri command rejection crosses the boundary as a plain string.
  h.invoke.mockImplementation((cmd: string, args?: Record<string, unknown>) => {
    switch (cmd) {
      case 'get_state':
        return Promise.resolve({ state: 'idle', cursor: 0, flow_id: FLOW });
      case 'list_tickets': {
        const runId = (args?.runId as string | null) ?? null;
        return Promise.resolve(runId ? tickets.filter((t) => t.run_id === runId) : tickets.slice());
      }
      case 'get_ticket': {
        const t = tickets.find((x) => x.id === args?.id);
        return t ? Promise.resolve(t) : Promise.reject('unknown_ticket');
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
        if (created.deps.some((d) => !candidate.some((t) => t.id === d)))
          return Promise.reject('unknown_dependency');
        if (hasCycle(candidate)) return Promise.reject('dependency_cycle');
        tickets = candidate;
        return Promise.resolve(created);
      }
      case 'update_ticket': {
        const patch = args?.patch as TicketPatch;
        const index = tickets.findIndex((t) => t.id === args?.id);
        if (index === -1) return Promise.reject('unknown_ticket');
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
        if (hasCycle(candidate)) return Promise.reject('dependency_cycle');
        tickets = candidate;
        return Promise.resolve(updated);
      }
      case 'delete_ticket': {
        const id = args?.id as string;
        if (!tickets.some((t) => t.id === id)) return Promise.reject('unknown_ticket');
        if (tickets.some((t) => t.id !== id && t.deps.includes(id)))
          return Promise.reject('ticket_referenced');
        tickets = tickets.filter((t) => t.id !== id);
        return Promise.resolve(undefined);
      }
      default:
        return Promise.reject(`no handler for ${cmd}`);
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
    // The graph region and the execution table are both present.
    expect(screen.getByRole('region', { name: 'Dependency graph' })).toBeInTheDocument();
    const table = screen.getByRole('table', { name: 'Ticket execution' });
    // The dependent ticket is a row and names its prerequisite by title (so
    // "Base" appears both as its own row and in the dependency cell).
    expect(within(table).getByText('Dependent')).toBeInTheDocument();
    expect(within(table).getAllByText('Base').length).toBeGreaterThanOrEqual(1);
  });

  it('creates a ticket from the screen and lists it (CA-01)', async () => {
    renderScreen();
    await screen.findByLabelText('Tickets catalog');
    await userEvent.click(screen.getByRole('button', { name: 'New ticket' }));
    fireEvent.change(screen.getByLabelText('Title'), { target: { value: 'New work' } });
    await userEvent.click(screen.getByRole('button', { name: 'Create' }));
    await waitFor(() => expect(tickets).toHaveLength(3));
    expect(within(screen.getByLabelText('Tickets catalog')).getByText('New work')).toBeInTheDocument();
  });

  it('changes a ticket state and the badge label updates (CA-01)', async () => {
    renderScreen();
    const list = await screen.findByLabelText('Tickets catalog');
    await userEvent.click(within(list).getByText('Base'));
    const inspector = await screen.findByLabelText('Inspector');
    fireEvent.change(within(inspector).getByLabelText('State'), { target: { value: 'done' } });
    await waitFor(() => expect(tickets.find((t) => t.id === 't1')?.state).toBe('done'));
    // The status label is now visible for that ticket in the inspector.
    await waitFor(() => expect(within(inspector).getByText('Done')).toBeInTheDocument());
  });

  it('refuses a cyclic dependency edit and keeps the graph (CA-02)', async () => {
    renderScreen();
    const list = await screen.findByLabelText('Tickets catalog');
    // Select the prerequisite and try to make it depend on its dependent.
    await userEvent.click(within(list).getByText('Base'));
    const inspector = await screen.findByLabelText('Inspector');
    const deps = within(inspector).getByRole('group', { name: 'Dependencies' });
    await userEvent.click(within(deps).getByLabelText('Dependent'));
    // The refusal reason reaches the alert and the stored graph is unchanged.
    expect(await screen.findByRole('alert')).toHaveTextContent('dependency_cycle');
    expect(tickets.find((t) => t.id === 't1')?.deps).toEqual([]);
  });

  it('refuses deleting a still-referenced ticket, then deletes the leaf (CA-del)', async () => {
    renderScreen();
    const list = await screen.findByLabelText('Tickets catalog');
    // Base is referenced by Dependent: delete is refused.
    await userEvent.click(within(list).getByText('Base'));
    let inspector = await screen.findByLabelText('Inspector');
    await userEvent.click(within(inspector).getByRole('button', { name: 'Delete ticket' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('ticket_referenced');
    expect(tickets.some((t) => t.id === 't1')).toBe(true);
    // The leaf deletes and leaves the catalog.
    await userEvent.click(within(list).getByText('Dependent'));
    inspector = await screen.findByLabelText('Inspector');
    await userEvent.click(within(inspector).getByRole('button', { name: 'Delete ticket' }));
    await waitFor(() => expect(tickets.some((t) => t.id === 't2')).toBe(false));
  });

  it('has no accessibility violations', async () => {
    const { container } = renderScreen();
    await screen.findByLabelText('Tickets catalog');
    expect(await axe(container)).toHaveNoViolations();
  });
});
