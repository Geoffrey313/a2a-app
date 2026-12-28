import { useMemo, useState } from 'react';
import { Badge, Button, DataTable, Input, Select, StatusIndicator } from '../primitives';
import type { DataTableColumn, SelectOption, Status } from '../primitives';
import { LiveStatus } from '../LiveStatus';
import { listFlows } from '../api/flows';
import { useLiveResource } from '../api/useLiveResource';
import type { FlowRunView, FlowState } from '../api/types';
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

type StateFilter = 'all' | 'running' | 'paused' | 'stopped';

const STATE_OPTIONS: SelectOption[] = [
  { value: 'all', label: 'All states' },
  { value: 'running', label: 'Running' },
  { value: 'paused', label: 'Paused' },
  { value: 'stopped', label: 'Stopped' },
];

export interface ActiveFlowsScreenProps {
  // Open a run in Run details. When set, rows become keyboard-activable.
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

  const filtered = rows.length !== flows.length || stateFilter !== 'all' || projectFilter !== 'all' || query.trim() !== '';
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

      <DataTable
        caption="Active flows"
        columns={columns}
        rows={rows}
        getRowId={(f) => f.run_id}
        loading={liveness.phase === 'loading' && flows.length === 0}
        emptyText={emptyText}
        onRowActivate={onOpenRun ? (f) => onOpenRun(f.run_id) : undefined}
      />
    </div>
  );
}
