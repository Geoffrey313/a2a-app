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

// Which tickets the catalog, graph and table show: every ticket, or only those
// attached to the current flow.
type Scope = 'all' | 'flow';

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
  // `catalog` is every ticket, the source for dependency choices and name
  // resolution. `rows` is the scoped view the catalog/graph/table render.
  const [catalog, setCatalog] = useState<Ticket[]>([]);
  const [rows, setRows] = useState<Ticket[]>([]);
  const [scope, setScope] = useState<Scope>('all');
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
  // A failed scoped read keeps the last confirmed scope and reports here, so the
  // selector never shows a scope whose rows did not load.
  const [scopeError, setScopeError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  // Mutations of a ticket run one at a time on this chain, so a slower response
  // can never arrive after a later one and overwrite a confirmed state.
  const mutationChain = useRef<Promise<unknown>>(Promise.resolve());
  // Reserves the create submission from the first click until it completes, so a
  // double click while an earlier mutation is pending cannot create twice.
  const creatingRef = useRef(false);
  const catalogRef = useRef<Ticket[]>([]);
  const scopeRef = useRef<Scope>('all');
  const flowIdRef = useRef<string | null>(null);

  // Fetch the full catalog and, in flow scope, the flow's own tickets by asking
  // the daemon for that subset (a real consultation by flow, not a local filter).
  const load = useCallback(async (scopeArg: Scope) => {
    const full = await listTickets();
    const view = scopeArg === 'flow' && flowIdRef.current ? await listTickets(flowIdRef.current) : full;
    return { full, view };
  }, []);

  // Commit a scope and its rows together, only after both reads succeeded.
  const publish = useCallback((scopeArg: Scope, full: Ticket[], view: Ticket[]) => {
    catalogRef.current = full;
    scopeRef.current = scopeArg;
    setCatalog(full);
    setRows(view);
    setScope(scopeArg);
    setScopeError(null);
  }, []);

  // Re-read the confirmed scope after a mutation. A failed read keeps the last
  // confirmed view and surfaces the error rather than leaving a stale filter.
  const resync = useCallback(async () => {
    try {
      const { full, view } = await load(scopeRef.current);
      publish(scopeRef.current, full, view);
    } catch (e) {
      setScopeError(describeError(e));
    }
  }, [load, publish]);

  const enqueue = useCallback((task: () => Promise<void>) => {
    const next = mutationChain.current.then(() => task());
    mutationChain.current = next.catch(() => undefined);
    return next;
  }, []);

  useEffect(() => {
    let active = true;
    enqueue(async () => {
      try {
        // The flow identity is a convenience for attachment and the flow scope;
        // a daemon that cannot report it (a bare browser preview) disables both.
        try {
          const view = await getState();
          if (active) {
            flowIdRef.current = view.flow_id;
            setFlowId(view.flow_id);
          }
        } catch {
          /* attach and flow scope stay unavailable */
        }
        const { full, view } = await load('all');
        if (active) {
          publish('all', full, view);
          setSelectedId((cur) => cur ?? full[0]?.id ?? null);
        }
      } catch (e) {
        if (active) setLoadError(describeError(e));
      } finally {
        if (active) setLoading(false);
      }
    });
    return () => {
      active = false;
    };
  }, [enqueue, load, publish]);

  const selected = useMemo(
    () => catalog.find((t) => t.id === selectedId) ?? null,
    [catalog, selectedId],
  );
  const levels = useMemo(() => dependencyLevels(rows), [rows]);
  const titleOf = useCallback(
    (id: string) => catalog.find((t) => t.id === id)?.title ?? id,
    [catalog],
  );

  // The prerequisite columns of the dependency graph, lowest level first.
  const columns = useMemo(() => {
    const maxLevel = rows.reduce((m, t) => Math.max(m, levels.get(t.id) ?? 0), 0);
    return Array.from({ length: maxLevel + 1 }, (_, lvl) =>
      rows.filter((t) => (levels.get(t.id) ?? 0) === lvl),
    );
  }, [rows, levels]);

  const changeScope = useCallback(
    (next: Scope) => {
      // The selector stays on the confirmed scope until the new scope's rows
      // load; a failed read reports and leaves the previous scope in place.
      void enqueue(async () => {
        try {
          const { full, view } = await load(next);
          publish(next, full, view);
        } catch (e) {
          setScopeError(describeError(e));
        }
      });
    },
    [enqueue, load, publish],
  );

  const create = useCallback(() => {
    // Reserve the submission synchronously on the first click, so a second
    // click while the create is queued or in flight is ignored.
    if (creatingRef.current) return;
    creatingRef.current = true;
    setBusy(true);
    void enqueue(async () => {
      try {
        const input: TicketInput = {
          title: form.title,
          acceptance: form.acceptance,
          deps: form.deps,
          run_id: form.attach ? flowIdRef.current : null,
        };
        setFormError(null);
        let created: Ticket;
        try {
          created = await createTicket(input);
        } catch (e) {
          setFormError(describeError(e));
          return;
        }
        setSelectedId(created.id);
        setDialogOpen(false);
        await resync();
      } finally {
        creatingRef.current = false;
        setBusy(false);
      }
    });
  }, [enqueue, resync, form]);

  const changeState = useCallback(
    (id: string, state: TicketState) => {
      void enqueue(async () => {
        setActionError(null);
        try {
          await updateTicket(id, { state });
          await resync();
        } catch (e) {
          setActionError({ id, message: describeError(e) });
        }
      });
    },
    [enqueue, resync],
  );

  const toggleDep = useCallback(
    (id: string, dep: string) => {
      void enqueue(async () => {
        const current = catalogRef.current.find((t) => t.id === id);
        if (!current) return;
        const next = current.deps.includes(dep)
          ? current.deps.filter((d) => d !== dep)
          : [...current.deps, dep];
        setActionError(null);
        try {
          await updateTicket(id, { deps: next });
          await resync();
        } catch (e) {
          // A refused edit (e.g. a cycle) keeps the stored dependencies; surface
          // the daemon's reason against this ticket.
          setActionError({ id, message: describeError(e) });
        }
      });
    },
    [enqueue, resync],
  );

  const toggleAttach = useCallback(
    (id: string, attach: boolean) => {
      void enqueue(async () => {
        setActionError(null);
        try {
          await updateTicket(id, { run_id: attach ? flowIdRef.current : '' });
          await resync();
        } catch (e) {
          setActionError({ id, message: describeError(e) });
        }
      });
    },
    [enqueue, resync],
  );

  const remove = useCallback(
    (id: string) => {
      void enqueue(async () => {
        setActionError(null);
        try {
          await deleteTicket(id);
          setSelectedId((cur) => (cur === id ? null : cur));
          await resync();
        } catch (e) {
          setActionError({ id, message: describeError(e) });
        }
      });
    },
    [enqueue, resync],
  );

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

  const otherTickets = catalog.filter((t) => t.id !== selected?.id);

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
          {flowId && (
            <Select
              label="Show"
              value={scope}
              options={[
                { value: 'all', label: 'All tickets' },
                { value: 'flow', label: `Attached to flow ${flowId}` },
              ]}
              onChange={(e) => changeScope(e.target.value as Scope)}
            />
          )}
          {scopeError && (
            <p role="alert" className={styles.error}>
              {scopeError}
            </p>
          )}
          <ul className={styles.list} aria-label="Tickets catalog">
            {rows.length === 0 ? (
              <li className={styles.muted}>
                {scope === 'flow' ? 'No tickets attached to this flow.' : 'No tickets yet.'}
              </li>
            ) : (
              rows.map((t) => (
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
            {rows.length === 0 ? (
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
            rows={rows}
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
                      onChange={(e) => changeState(selected.id, e.target.value as TicketState)}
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
                          onChange={(e) => toggleAttach(selected.id, e.target.checked)}
                        />
                        Attach to flow {flowId}
                      </label>
                    )}
                  </dd>
                </dl>

                <fieldset className={styles.deps}>
                  <legend className={styles.legend}>Dependencies</legend>
                  {otherTickets.length === 0 ? (
                    <p className={styles.muted}>No other tickets to depend on.</p>
                  ) : (
                    otherTickets.map((t) => (
                      <label key={t.id} className={styles.depRow}>
                        <input
                          type="checkbox"
                          checked={selected.deps.includes(t.id)}
                          onChange={() => toggleDep(selected.id, t.id)}
                        />
                        {t.title}
                      </label>
                    ))
                  )}
                </fieldset>

                <div className={styles.actions}>
                  <Button variant="danger" onClick={() => remove(selected.id)}>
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
          {catalog.length > 0 && (
            <fieldset className={styles.deps}>
              <legend className={styles.legend}>Depends on</legend>
              {catalog.map((t) => (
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
            <Button variant="primary" disabled={busy} onClick={() => create()}>
              Create
            </Button>
          </div>
        </div>
      </Dialog>
    </div>
  );
}
