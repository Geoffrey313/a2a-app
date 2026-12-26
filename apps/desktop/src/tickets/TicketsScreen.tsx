import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Badge, Button, Card, DataTable, Dialog, Input, Select, StatusIndicator } from '../primitives';
import type { Status } from '../primitives';
import { InspectorPanel } from '../shell';
import { createTicket, deleteTicket, listTickets, updateTicket } from '../api/tickets';
import { getState } from '../api/ipc';
import { describeError } from '../api/errors';
import type { Ticket, TicketInput, TicketState } from '../api/types';
import styles from './TicketsScreen.module.css';

// Every lifecycle state maps to a design-system status and a visible label, so
// the colour always sits next to its text (blocked amber stays distinct from
// done green).
const STATE_UI: Record<TicketState, { status: Status; label: string }> = {
  todo: { status: 'idle', label: 'Todo' },
  in_progress: { status: 'active', label: 'In progress' },
  blocked: { status: 'waiting', label: 'Blocked' },
  done: { status: 'verified', label: 'Done' },
  cancelled: { status: 'offline', label: 'Cancelled' },
};

const STATE_OPTIONS = (Object.keys(STATE_UI) as TicketState[]).map((s) => ({
  value: s,
  label: STATE_UI[s].label,
}));

interface FormState {
  title: string;
  acceptance: string;
  deps: string[];
  attach: boolean;
}

const EMPTY_FORM: FormState = { title: '', acceptance: '', deps: [], attach: false };

// The dependency depth of each ticket: 0 when it has no prerequisite, otherwise
// one more than the deepest dependency. Used to lay the graph out in columns by
// prerequisite level. The set is acyclic (the daemon refuses a cycle), so the
// memoised walk terminates.
function dependencyLevels(tickets: Ticket[]): Map<string, number> {
  const byId = new Map(tickets.map((t) => [t.id, t]));
  const level = new Map<string, number>();
  const visit = (id: string, seen: Set<string>): number => {
    const cached = level.get(id);
    if (cached !== undefined) return cached;
    const t = byId.get(id);
    if (!t || t.deps.length === 0 || seen.has(id)) {
      level.set(id, 0);
      return 0;
    }
    seen.add(id);
    const depth = 1 + Math.max(...t.deps.map((d) => visit(d, seen)));
    seen.delete(id);
    level.set(id, depth);
    return depth;
  };
  for (const t of tickets) visit(t.id, new Set());
  return level;
}

export function TicketsScreen() {
  const [tickets, setTickets] = useState<Ticket[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [flowId, setFlowId] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  // Action errors are bound to the ticket they concern, so a refusal is never
  // shown under a different selection.
  const [actionError, setActionError] = useState<{ id: string; message: string } | null>(null);
  const [dialogOpen, setDialogOpen] = useState(false);
  const [form, setForm] = useState<FormState>(EMPTY_FORM);
  const [formError, setFormError] = useState<string | null>(null);
  const savingRef = useRef(false);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let active = true;
    (async () => {
      try {
        const list = await listTickets();
        if (!active) return;
        setTickets(list);
        setSelectedId((current) => current ?? list[0]?.id ?? null);
        // The flow identity is a convenience for attachment; a daemon that
        // cannot report it (e.g. a bare browser preview) just disables attach.
        try {
          const view = await getState();
          if (active) setFlowId(view.flow_id);
        } catch {
          /* attach stays disabled */
        }
      } catch (e) {
        if (active) setLoadError(describeError(e));
      } finally {
        if (active) setLoading(false);
      }
    })();
    return () => {
      active = false;
    };
  }, []);

  const selected = useMemo(
    () => tickets.find((t) => t.id === selectedId) ?? null,
    [tickets, selectedId],
  );
  const levels = useMemo(() => dependencyLevels(tickets), [tickets]);
  const titleOf = useCallback(
    (id: string) => tickets.find((t) => t.id === id)?.title ?? id,
    [tickets],
  );

  // The prerequisite columns of the dependency graph, lowest level first.
  const columns = useMemo(() => {
    const maxLevel = tickets.reduce((m, t) => Math.max(m, levels.get(t.id) ?? 0), 0);
    return Array.from({ length: maxLevel + 1 }, (_, lvl) =>
      tickets.filter((t) => (levels.get(t.id) ?? 0) === lvl),
    );
  }, [tickets, levels]);

  const replace = (updated: Ticket) =>
    setTickets((prev) => prev.map((t) => (t.id === updated.id ? updated : t)));

  const create = useCallback(async () => {
    if (savingRef.current) return;
    savingRef.current = true;
    setBusy(true);
    try {
      const input: TicketInput = {
        title: form.title,
        acceptance: form.acceptance,
        deps: form.deps,
        run_id: form.attach ? flowId : null,
      };
      setFormError(null);
      let created: Ticket;
      try {
        created = await createTicket(input);
      } catch (e) {
        setFormError(describeError(e));
        return;
      }
      setTickets((prev) => [...prev, created]);
      setSelectedId(created.id);
      setDialogOpen(false);
    } finally {
      savingRef.current = false;
      setBusy(false);
    }
  }, [form, flowId]);

  const changeState = useCallback(async (id: string, state: TicketState) => {
    setActionError(null);
    try {
      replace(await updateTicket(id, { state }));
    } catch (e) {
      setActionError({ id, message: describeError(e) });
    }
  }, []);

  const toggleDep = useCallback(
    async (id: string, dep: string) => {
      const current = tickets.find((t) => t.id === id);
      if (!current || busy) return;
      const next = current.deps.includes(dep)
        ? current.deps.filter((d) => d !== dep)
        : [...current.deps, dep];
      setBusy(true);
      setActionError(null);
      try {
        replace(await updateTicket(id, { deps: next }));
      } catch (e) {
        // A refused edit (e.g. a cycle) keeps the stored dependencies; surface
        // the daemon's reason against this ticket.
        setActionError({
          id,
          message: describeError(e),
        });
      } finally {
        setBusy(false);
      }
    },
    [tickets, busy],
  );

  const toggleAttach = useCallback(
    async (id: string, attach: boolean) => {
      setActionError(null);
      try {
        replace(await updateTicket(id, { run_id: attach ? flowId : '' }));
      } catch (e) {
        setActionError({ id, message: describeError(e) });
      }
    },
    [flowId],
  );

  const remove = useCallback(async (id: string) => {
    setActionError(null);
    try {
      await deleteTicket(id);
      setTickets((prev) => prev.filter((t) => t.id !== id));
      setSelectedId((cur) => (cur === id ? null : cur));
    } catch (e) {
      setActionError({ id, message: describeError(e) });
    }
  }, []);

  if (loadError) {
    return (
      <div className={styles.screen}>
        <p role="alert" className={styles.error}>
          {loadError}
        </p>
      </div>
    );
  }

  const openCreate = () => {
    setForm(EMPTY_FORM);
    setFormError(null);
    setDialogOpen(true);
  };

  return (
    <div className={styles.screen}>
      <div className={styles.head}>
        <div>
          <h2 className={styles.heading}>Tickets</h2>
          <p className={styles.muted}>
            Local tickets with distinct states and a dependency graph. {flowId ? `Flow ${flowId}.` : ''}
          </p>
        </div>
        <Button variant="primary" onClick={openCreate}>
          New ticket
        </Button>
      </div>

      {actionError && actionError.id === selectedId && (
        <p role="alert" className={styles.error}>
          {actionError.message}
        </p>
      )}

      <div className={styles.layout}>
        <Card header="Catalog" loading={loading}>
          <ul className={styles.list} aria-label="Tickets catalog">
            {tickets.length === 0 ? (
              <li className={styles.muted}>No tickets yet.</li>
            ) : (
              tickets.map((t) => (
                <li key={t.id}>
                  <button
                    type="button"
                    className={styles.item}
                    aria-pressed={t.id === selectedId}
                    onClick={() => setSelectedId(t.id)}
                  >
                    <span className={styles.itemName}>{t.title}</span>
                    <span className={styles.itemSub}>
                      {t.deps.length ? `Blocked by ${t.deps.length}` : 'No dependencies'}
                    </span>
                    <StatusIndicator status={STATE_UI[t.state].status} label={STATE_UI[t.state].label} />
                  </button>
                </li>
              ))
            )}
          </ul>
        </Card>

        <div className={styles.main}>
          <section aria-label="Dependency graph" className={styles.graph}>
            <h3 className={styles.subheading}>Dependency graph</h3>
            {tickets.length === 0 ? (
              <p className={styles.muted}>No tickets to graph.</p>
            ) : (
              <div className={styles.dag}>
                {columns.map((group, lvl) => (
                  <div key={lvl} className={styles.dagCol}>
                    <span className={styles.kicker}>{lvl === 0 ? 'Prerequisite' : `Level ${lvl + 1}`}</span>
                    {group.map((t) => (
                      <div key={t.id} className={styles.dagNode}>
                        <span className={styles.itemName}>{t.title}</span>
                        <StatusIndicator
                          status={STATE_UI[t.state].status}
                          label={STATE_UI[t.state].label}
                        />
                      </div>
                    ))}
                  </div>
                ))}
              </div>
            )}
          </section>

          <DataTable<Ticket>
            caption="Ticket execution"
            columns={[
              { key: 'title', header: 'Ticket', render: (t) => <b>{t.title}</b> },
              {
                key: 'deps',
                header: 'Dependency',
                render: (t) => (t.deps.length ? t.deps.map(titleOf).join(', ') : '—'),
              },
              {
                key: 'state',
                header: 'State',
                render: (t) => (
                  <StatusIndicator status={STATE_UI[t.state].status} label={STATE_UI[t.state].label} />
                ),
              },
              { key: 'proof', header: 'Proof', render: (t) => t.acceptance || '—' },
            ]}
            rows={tickets}
            getRowId={(t) => t.id}
            loading={loading}
            emptyText="No tickets yet."
            onRowActivate={(t) => setSelectedId(t.id)}
          />

          {selected && (
            <InspectorPanel title={selected.title}>
              <div className={styles.detail}>
                <dl className={styles.meta}>
                  <dt>State</dt>
                  <dd>
                    <Select
                      label="State"
                      value={selected.state}
                      options={STATE_OPTIONS}
                      onChange={(e) => void changeState(selected.id, e.target.value as TicketState)}
                    />
                  </dd>
                  <dt>Criterion</dt>
                  <dd>{selected.acceptance || '—'}</dd>
                  <dt>Flow</dt>
                  <dd>
                    {selected.run_id ? <Badge tone="accent">{selected.run_id}</Badge> : '—'}
                    {flowId && (
                      <label className={styles.attach}>
                        <input
                          type="checkbox"
                          checked={selected.run_id === flowId}
                          onChange={(e) => void toggleAttach(selected.id, e.target.checked)}
                        />
                        Attach to flow {flowId}
                      </label>
                    )}
                  </dd>
                </dl>

                <fieldset className={styles.deps}>
                  <legend className={styles.legend}>Dependencies</legend>
                  {tickets.filter((t) => t.id !== selected.id).length === 0 ? (
                    <p className={styles.muted}>No other tickets to depend on.</p>
                  ) : (
                    tickets
                      .filter((t) => t.id !== selected.id)
                      .map((t) => (
                        <label key={t.id} className={styles.depRow}>
                          <input
                            type="checkbox"
                            checked={selected.deps.includes(t.id)}
                            disabled={busy}
                            onChange={() => void toggleDep(selected.id, t.id)}
                          />
                          {t.title}
                        </label>
                      ))
                  )}
                </fieldset>

                <div className={styles.actions}>
                  <Button variant="danger" onClick={() => void remove(selected.id)}>
                    Delete ticket
                  </Button>
                </div>
              </div>
            </InspectorPanel>
          )}
        </div>
      </div>

      <Dialog open={dialogOpen} title="New ticket" onClose={() => setDialogOpen(false)}>
        <div className={styles.form}>
          <Input
            label="Title"
            value={form.title}
            onChange={(e) => setForm((f) => ({ ...f, title: e.target.value }))}
          />
          <label className={styles.formLabel} htmlFor="ticket-acceptance">
            Acceptance (proof)
          </label>
          <textarea
            id="ticket-acceptance"
            className={styles.textarea}
            value={form.acceptance}
            onChange={(e) => setForm((f) => ({ ...f, acceptance: e.target.value }))}
          />
          {tickets.length > 0 && (
            <fieldset className={styles.deps}>
              <legend className={styles.legend}>Depends on</legend>
              {tickets.map((t) => (
                <label key={t.id} className={styles.depRow}>
                  <input
                    type="checkbox"
                    checked={form.deps.includes(t.id)}
                    onChange={() =>
                      setForm((f) => ({
                        ...f,
                        deps: f.deps.includes(t.id)
                          ? f.deps.filter((d) => d !== t.id)
                          : [...f.deps, t.id],
                      }))
                    }
                  />
                  {t.title}
                </label>
              ))}
            </fieldset>
          )}
          {flowId && (
            <label className={styles.attach}>
              <input
                type="checkbox"
                checked={form.attach}
                onChange={(e) => setForm((f) => ({ ...f, attach: e.target.checked }))}
              />
              Attach to flow {flowId}
            </label>
          )}
          {formError && (
            <p role="alert" className={styles.error}>
              {formError}
            </p>
          )}
          <div className={styles.actions}>
            <Button variant="default" onClick={() => setDialogOpen(false)}>
              Cancel
            </Button>
            <Button variant="primary" disabled={busy} onClick={() => void create()}>
              Create
            </Button>
          </div>
        </div>
      </Dialog>
    </div>
  );
}
