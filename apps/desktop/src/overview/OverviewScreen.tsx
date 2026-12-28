import { useEffect, useState } from 'react';
import { Badge, Button, Card, StatusIndicator } from '../primitives';
import type { BadgeTone, Status } from '../primitives';
import { LiveStatus } from '../LiveStatus';
import { listFlowProjects } from '../api/flows';
import { useOverviewLive } from './useOverviewLive';
import type { ActionItem, ActionReason, FlowState, RunRefView } from '../api/types';
import type { Project } from '../projects/types';
import styles from './OverviewScreen.module.css';

const REASON_LABEL: Record<ActionReason, { tone: BadgeTone; text: string }> = {
  blocked: { tone: 'red', text: 'blocked' },
  changes_requested: { tone: 'amber', text: 'changes requested' },
  paused: { tone: 'amber', text: 'paused' },
  unavailable: { tone: 'neutral', text: 'unavailable' },
};

function flowStatePresentation(state: FlowState): { status: Status; label: string } {
  switch (state) {
    case 'running':
      return { status: 'review', label: 'launched' };
    case 'paused':
      return { status: 'waiting', label: 'paused' };
    case 'stopped':
      return { status: 'offline', label: 'stopped' };
    default:
      return { status: 'idle', label: 'idle' };
  }
}

function RunRow({ run, onOpen }: { run: RunRefView; onOpen?: (id: string) => void }) {
  const p = flowStatePresentation(run.state);
  return (
    <li className={styles.runRow}>
      <Button variant="ghost" onClick={onOpen ? () => onOpen(run.run_id) : undefined} disabled={!onOpen}>
        <span className={styles.mono}>{run.run_id}</span>
      </Button>
      <span className={styles.project}>{run.project_id}</span>
      <StatusIndicator status={p.status} label={p.label} />
    </li>
  );
}

function ActionRow({ item, onOpen }: { item: ActionItem; onOpen?: (id: string) => void }) {
  const r = REASON_LABEL[item.reason];
  return (
    <li className={styles.runRow}>
      <Button variant="ghost" onClick={onOpen ? () => onOpen(item.run_id) : undefined} disabled={!onOpen}>
        <span className={styles.mono}>{item.run_id}</span>
      </Button>
      <span className={styles.project}>{item.project_id}</span>
      <Badge tone={r.tone}>{r.text}</Badge>
      {item.status_label && <span className={styles.statusLabel}>{item.status_label}</span>}
    </li>
  );
}

export interface OverviewScreenProps {
  // Open a run in Run details.
  onOpenRun?: (runId: string) => void;
}

export function OverviewScreen({ onOpenRun }: OverviewScreenProps = {}) {
  const { data, error, liveness, refresh } = useOverviewLive();
  const [projects, setProjects] = useState<Project[]>([]);

  useEffect(() => {
    let cancelled = false;
    listFlowProjects()
      .then((list) => {
        if (!cancelled) {
          setProjects(list);
        }
      })
      .catch(() => {
        // The projects card is best effort; a failure leaves it empty.
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const action = data?.action_required ?? [];
  const inProgress = data?.in_progress ?? [];
  const recent = data?.recent ?? [];

  return (
    <div className={styles.screen}>
      <header className={styles.header}>
        <h2 className={styles.heading}>Overview</h2>
        <LiveStatus liveness={liveness} />
        <Button variant="default" onClick={() => void refresh()} loading={liveness.phase === 'loading'}>
          Refresh
        </Button>
      </header>

      {error && liveness.phase === 'error' && (
        <p role="alert" className={styles.error}>
          {error}
        </p>
      )}

      {liveness.phase === 'loading' && !data && <p className={styles.help}>Loading the overview…</p>}

      {data && (
        <div className={styles.grid}>
          <Card>
            <h3 className={styles.subheading}>Flows</h3>
            <dl className={styles.stats}>
              <div>
                <dt>Total</dt>
                <dd>{data.flows.total}</dd>
              </div>
              <div>
                <dt>Running</dt>
                <dd>{data.flows.running}</dd>
              </div>
              <div>
                <dt>Paused</dt>
                <dd>{data.flows.paused}</dd>
              </div>
              <div>
                <dt>Stopped</dt>
                <dd>{data.flows.stopped}</dd>
              </div>
              <div>
                <dt>Working sessions</dt>
                <dd>{data.sessions_working}</dd>
              </div>
            </dl>
          </Card>

          <Card>
            <h3 className={styles.subheading}>Needs attention</h3>
            {action.length === 0 ? (
              <p className={styles.help}>Nothing needs attention.</p>
            ) : (
              <ul className={styles.runList}>
                {action.map((item) => (
                  <ActionRow key={item.run_id} item={item} onOpen={onOpenRun} />
                ))}
              </ul>
            )}
          </Card>

          <Card>
            <h3 className={styles.subheading}>In progress</h3>
            {inProgress.length === 0 ? (
              <p className={styles.help}>No run is in progress.</p>
            ) : (
              <ul className={styles.runList}>
                {inProgress.map((run) => (
                  <RunRow key={run.run_id} run={run} onOpen={onOpenRun} />
                ))}
              </ul>
            )}
          </Card>

          <Card>
            <h3 className={styles.subheading}>Recent</h3>
            {recent.length === 0 ? (
              <p className={styles.help}>No recent run.</p>
            ) : (
              <ul className={styles.runList}>
                {recent.map((run) => (
                  <RunRow key={run.run_id} run={run} onOpen={onOpenRun} />
                ))}
              </ul>
            )}
          </Card>

          <Card>
            <h3 className={styles.subheading}>Execution hosts</h3>
            <dl className={styles.stats}>
              <div>
                <dt>Total</dt>
                <dd>{data.hosts.total}</dd>
              </div>
              <div>
                <dt>Connected</dt>
                <dd>{data.hosts.connected}</dd>
              </div>
              <div>
                <dt>Unreachable</dt>
                <dd>{data.hosts.unreachable}</dd>
              </div>
              <div>
                <dt>Stale</dt>
                <dd>{data.hosts.stale}</dd>
              </div>
            </dl>
          </Card>

          <Card>
            <h3 className={styles.subheading}>Recent projects</h3>
            {projects.length === 0 ? (
              <p className={styles.help}>No project yet.</p>
            ) : (
              <ul className={styles.runList}>
                {projects.slice(0, 5).map((p) => (
                  <li key={p.id} className={styles.runRow}>
                    <span>{p.name}</span>
                    <span className={styles.mono}>{p.base_branch}</span>
                  </li>
                ))}
              </ul>
            )}
          </Card>

          <Card>
            <h3 className={styles.subheading}>Edition</h3>
            <p className={styles.edition}>
              <Badge tone="violet">{data.edition.name}</Badge>{' '}
              <span className={styles.project}>{data.edition.mode}</span>
            </p>
            <p className={styles.help}>{data.edition.note}</p>
          </Card>
        </div>
      )}
    </div>
  );
}
