import { useEffect, useMemo, useState } from 'react';
import { Badge, Button, DataTable, Input, Select, StatusIndicator } from '../primitives';
import type { DataTableColumn, SelectOption, Status } from '../primitives';
import { LiveStatus } from '../LiveStatus';
import { listFlows } from '../api/flows';
import { listTickets } from '../api/tickets';
import { useLiveResource } from '../api/useLiveResource';
import { useSingleReview } from '../singlereview/useSingleReview';
import type { FlowRunView, FlowState, PhaseStatus, Ticket } from '../api/types';
import styles from './ActiveFlowsScreen.module.css';

// A launched flow carries only its Started event; no agent runs yet in this
// scope, so its running state reads as launched with the plan still pending,
// never as agent activity. Pause and stop keep their lifecycle meaning.
function presentation(state: FlowState): { status: Status; label: string } {
  switch (state) {
    case 'running':
      return { status: 'review', label: 'launched · plan pending' };
    case 'paused':
      return { status: 'waiting', label: 'paused' };
    case 'stopped':
      return { status: 'offline', label: 'stopped' };
    default:
      return { status: 'idle', label: 'idle' };
  }
}

function phaseStatusPresentation(status: PhaseStatus): { status: Status; label: string } {
  switch (status) {
    case 'done':
      return { status: 'verified', label: 'done' };
    case 'in_progress':
      return { status: 'review', label: 'in progress' };
    case 'changes_requested':
      return { status: 'waiting', label: 'changes requested' };
    case 'stale':
      return { status: 'offline', label: 'stale' };
    default:
      return { status: 'idle', label: 'pending' };
  }
}

type StateFilter = 'all' | 'running' | 'paused' | 'stopped';

const STATE_OPTIONS: SelectOption[] = [
  { value: 'all', label: 'All states' },
  { value: 'running', label: 'Running' },
  { value: 'paused', label: 'Paused' },
  { value: 'stopped', label: 'Stopped' },
];

type InspectorTab = 'timeline' | 'tickets' | 'events';

const INSPECTOR_TABS: Array<{ id: InspectorTab; label: string }> = [
  { id: 'timeline', label: 'Timeline' },
  { id: 'tickets', label: 'Tickets' },
  { id: 'events', label: 'Events' },
];

// The in-list inspector for a selected flow: its cycle timeline, its tickets and
// its events, read with the existing interfaces. Opening the run is a separate,
// explicit action so inspecting the flow in the list never navigates away.
function ActiveFlowInspector({
  runId,
  onOpenRun,
  onClose,
}: {
  runId: string;
  onOpenRun?: (runId: string) => void;
  onClose: () => void;
}) {
  const { cycle, events, eventsState, loadError, liveness } = useSingleReview(runId);
  const [tab, setTab] = useState<InspectorTab>('timeline');
  const [tickets, setTickets] = useState<Ticket[] | null>(null);
  const [ticketsError, setTicketsError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    setTickets(null);
    setTicketsError(null);
    listTickets(runId)
      .then((list) => {
        if (!cancelled) {
          setTickets(list);
        }
      })
      .catch(() => {
        if (!cancelled) {
          setTicketsError('The tickets could not be loaded.');
        }
      });
    return () => {
      cancelled = true;
    };
  }, [runId]);

  return (
    <aside className={styles.inspector} aria-label="Flow inspector">
      <div className={styles.inspectorHead}>
        <span className={styles.mono}>{runId}</span>
        <LiveStatus liveness={liveness} />
        <Button variant="ghost" onClick={onClose}>
          Close
        </Button>
      </div>
      <div className={styles.tabs} role="tablist" aria-label="Flow inspector sections">
        {INSPECTOR_TABS.map((t) => (
          <button
            key={t.id}
            type="button"
            role="tab"
            aria-selected={tab === t.id}
            className={tab === t.id ? styles.tabActive : styles.tab}
            onClick={() => setTab(t.id)}
          >
            {t.label}
          </button>
        ))}
      </div>

      {tab === 'timeline' && (
        <div className={styles.inspectorBody}>
          {!cycle && loadError ? (
            <p role="alert" className={styles.error}>
              {loadError}
            </p>
          ) : !cycle ? (
            <p className={styles.help}>Loading the cycle…</p>
          ) : !cycle.attached ? (
            <p className={styles.help}>This flow is not attached to a canonical run.</p>
          ) : (
            <>
              {liveness.connection === 'reconnecting' && (
                <p className={styles.help}>
                  {liveness.freshness === 'stale'
                    ? 'Showing the last-known cycle; it is stale and reconnecting.'
                    : 'Showing the last-known cycle while reconnecting.'}
                </p>
              )}
              <ul className={styles.phaseList}>
                {(cycle.phases ?? []).map((phase) => {
                  const p = phaseStatusPresentation(phase.status);
                  return (
                    <li key={phase.phase} className={styles.phaseRow}>
                      <span className={styles.phaseName}>{phase.phase}</span>
                      <StatusIndicator status={p.status} label={p.label} />
                    </li>
                  );
                })}
              </ul>
            </>
          )}
        </div>
      )}

      {tab === 'tickets' && (
        <div className={styles.inspectorBody}>
          {ticketsError ? (
            <p role="alert" className={styles.error}>
              {ticketsError}
            </p>
          ) : !tickets ? (
            <p className={styles.help}>Loading tickets…</p>
          ) : tickets.length === 0 ? (
            <p className={styles.help}>No ticket is attached to this flow.</p>
          ) : (
            <ul className={styles.ticketList}>
              {tickets.map((t) => (
                <li key={t.id} className={styles.ticketRow}>
                  <span>{t.title}</span>
                  <Badge tone="neutral">{t.state}</Badge>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}

      {tab === 'events' && (
        <div className={styles.inspectorBody}>
          {eventsState === 'error' ? (
            <p role="alert" className={styles.error}>
              The events could not be loaded.
            </p>
          ) : !events || eventsState === 'loading' ? (
            <p className={styles.help}>Loading events…</p>
          ) : (events.events ?? []).length === 0 ? (
            <p className={styles.help}>No events for this flow yet.</p>
          ) : (
            <>
              {eventsState === 'stale' && (
                <p className={styles.help}>Showing the last-known events while reconnecting.</p>
              )}
              <ul className={styles.eventList}>
                {(events.events ?? []).map((e) => (
                  <li
                    key={e.event_id ?? `${e.event_type}-${e.timestamp ?? ''}`}
                    className={styles.eventRow}
                  >
                    <Badge tone="neutral">{e.event_type}</Badge>
                    <span className={styles.mono}>{e.timestamp ?? '—'}</span>
                  </li>
                ))}
              </ul>
            </>
          )}
        </div>
      )}

      {onOpenRun && (
        <div className={styles.inspectorFoot}>
          <Button variant="primary" onClick={() => onOpenRun(runId)}>
            Open run
          </Button>
        </div>
      )}
    </aside>
  );
}

export interface ActiveFlowsScreenProps {
  // Open a run in Run details. When set, the inspector offers an Open run action.
  onOpenRun?: (runId: string) => void;
}

export function ActiveFlowsScreen({ onOpenRun }: ActiveFlowsScreenProps = {}) {
  // Live, so a launch, pause, stop or a silent canonical change surfaces without
  // a manual refresh; the last-known list stays on a transient failure.
  const { data, error, liveness, refresh } = useLiveResource('flows', listFlows);
  const flows = useMemo(() => data ?? [], [data]);

  const [stateFilter, setStateFilter] = useState<StateFilter>('all');
  const [projectFilter, setProjectFilter] = useState('all');
  const [query, setQuery] = useState('');
  const [selected, setSelected] = useState<string | null>(null);

  const projectOptions = useMemo<SelectOption[]>(() => {
    const ids = Array.from(new Set(flows.map((f) => f.project_id))).sort();
    return [{ value: 'all', label: 'All projects' }, ...ids.map((id) => ({ value: id, label: id }))];
  }, [flows]);

  const rows = useMemo(() => {
    const needle = query.trim().toLowerCase();
    return flows.filter((f) => {
      if (stateFilter !== 'all' && f.state !== stateFilter) {
        return false;
      }
      if (projectFilter !== 'all' && f.project_id !== projectFilter) {
        return false;
      }
      if (needle !== '') {
        const hay = `${f.run_id} ${f.project_id} ${f.template_id} ${f.host_id ?? ''}`.toLowerCase();
        if (!hay.includes(needle)) {
          return false;
        }
      }
      return true;
    });
  }, [flows, stateFilter, projectFilter, query]);

  const columns: Array<DataTableColumn<FlowRunView>> = [
    {
      key: 'run_id',
      header: 'Run',
      render: (f) => <span className={styles.mono}>{f.run_id}</span>,
    },
    { key: 'project_id', header: 'Project', render: (f) => f.project_id },
    {
      key: 'workflow',
      header: 'Workflow',
      render: (f) => (
        <span className={styles.mono}>
          {f.template_id} v{f.template_revision}
        </span>
      ),
    },
    {
      key: 'topology',
      header: 'Topology',
      render: (f) => (
        <>
          <Badge tone="accent">{f.review_mode}</Badge> <Badge tone="neutral">{f.decomposition}</Badge>
        </>
      ),
    },
    { key: 'host_id', header: 'Host', render: (f) => f.host_id },
    {
      key: 'state',
      header: 'State',
      render: (f) => {
        const p = presentation(f.state);
        return <StatusIndicator status={p.status} label={p.label} />;
      },
    },
  ];

  const filtered =
    rows.length !== flows.length || stateFilter !== 'all' || projectFilter !== 'all' || query.trim() !== '';
  const emptyText =
    flows.length > 0 && filtered
      ? 'No flow matches the filters.'
      : 'No active flows yet. Launch one from New flow.';

  return (
    <div className={styles.screen}>
      <header className={styles.header}>
        <h2 className={styles.heading}>Active flows</h2>
        <LiveStatus liveness={liveness} />
        <Button variant="default" onClick={() => void refresh()} loading={liveness.phase === 'loading'}>
          Refresh
        </Button>
      </header>

      <div className={styles.filters}>
        <Select
          label="State"
          options={STATE_OPTIONS}
          value={stateFilter}
          onChange={(e) => setStateFilter(e.target.value as StateFilter)}
        />
        <Select
          label="Project"
          options={projectOptions}
          value={projectFilter}
          onChange={(e) => setProjectFilter(e.target.value)}
        />
        <Input
          aria-label="Search flows"
          placeholder="Search run, project, workflow or host"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
        />
      </div>

      {error && liveness.phase === 'error' && (
        <p role="alert" className={styles.error}>
          {error}
        </p>
      )}

      <div className={styles.body}>
        <div className={styles.listCol}>
          <DataTable
            caption="Active flows"
            columns={columns}
            rows={rows}
            getRowId={(f) => f.run_id}
            loading={liveness.phase === 'loading' && flows.length === 0}
            emptyText={emptyText}
            onRowActivate={(f) => setSelected(f.run_id)}
          />
        </div>
        {selected && (
          <ActiveFlowInspector
            runId={selected}
            onOpenRun={onOpenRun}
            onClose={() => setSelected(null)}
          />
        )}
      </div>
    </div>
  );
}
