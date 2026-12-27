import { useCallback, useEffect, useState } from 'react';
import { Badge, Button, DataTable, StatusIndicator } from '../primitives';
import type { DataTableColumn, Status } from '../primitives';
import { listFlows } from '../api/flows';
import type { FlowRunView, FlowState } from '../api/types';
import styles from './ActiveFlowsScreen.module.css';

function statusOf(state: FlowState): Status {
  switch (state) {
    case 'running':
      return 'active';
    case 'paused':
      return 'waiting';
    case 'stopped':
      return 'offline';
    default:
      return 'idle';
  }
}

function messageOf(reason: unknown, fallback: string): string {
  if (reason instanceof Error && reason.message) {
    return reason.message;
  }
  if (typeof reason === 'string' && reason.trim() !== '') {
    return reason;
  }
  return fallback;
}

export function ActiveFlowsScreen() {
  const [flows, setFlows] = useState<FlowRunView[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const reload = useCallback(async () => {
    setBusy(true);
    try {
      setFlows(await listFlows());
      setError(null);
    } catch (reason) {
      setError(messageOf(reason, 'The active flows could not be loaded.'));
    } finally {
      setBusy(false);
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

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
      render: (f) => <StatusIndicator status={statusOf(f.state)} label={f.state} />,
    },
  ];

  return (
    <div className={styles.screen}>
      <header className={styles.header}>
        <h2 className={styles.heading}>Active flows</h2>
        <Button variant="default" onClick={() => void reload()} loading={busy}>
          Refresh
        </Button>
      </header>

      {error && (
        <p role="alert" className={styles.error}>
          {error}
        </p>
      )}

      <DataTable
        caption="Active flows"
        columns={columns}
        rows={flows}
        getRowId={(f) => f.run_id}
        loading={busy && flows.length === 0}
        emptyText="No active flows yet. Launch one from New flow."
      />
    </div>
  );
}
