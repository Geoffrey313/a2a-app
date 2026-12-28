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

type ProjectsState = 'loading' | 'ready' | 'empty' | 'error';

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
  const [projectsState, setProjectsState] = useState<ProjectsState>('loading');

  useEffect(() => {
    let cancelled = false;
    setProjectsState('loading');
    listFlowProjects()
      .then((list) => {
        if (cancelled) {
          return;
        }
        // Show the most recently updated projects, not the registry's insertion
        // order, so a recently touched project is never dropped past the cap.
        const sorted = [...list].sort((a, b) => b.updated_at_ms - a.updated_at_ms);
        setProjects(sorted);
        setProjectsState(sorted.length > 0 ? 'ready' : 'empty');
      })
      .catch(() => {
        if (!cancelled) {
          setProjectsState('error');
        }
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
        <>
          <section className={styles.statsBanner} aria-label="Flow statistics">
            <div className={styles.statTile}>
              <span className={styles.statLabel}>Total</span>
              <span className={styles.statValue}>{data.flows.total}</span>
            </div>
            <div className={styles.statTile}>
              <span className={styles.statLabel}>Running</span>
              <span className={styles.statValue}>{data.flows.running}</span>
            </div>
            <div className={styles.statTile}>
              <span className={styles.statLabel}>Paused</span>
              <span className={styles.statValue}>{data.flows.paused}</span>
            </div>
            <div className={styles.statTile}>
              <span className={styles.statLabel}>Stopped</span>
              <span className={styles.statValue}>{data.flows.stopped}</span>
            </div>
            <div className={styles.statTile}>
              <span className={styles.statLabel}>Working sessions</span>
              <span className={styles.statValue}>{data.sessions_working}</span>
            </div>
          </section>

          <div className={styles.columns}>
            <div className={styles.mainCol}>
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
            </div>

            <div className={styles.secondaryCol}>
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
                {projectsState === 'loading' && <p className={styles.help}>Loading projects…</p>}
                {projectsState === 'error' && (
                  <p role="alert" className={styles.error}>
                    The projects could not be loaded.
                  </p>
                )}
                {projectsState === 'empty' && <p className={styles.help}>No project yet.</p>}
                {projectsState === 'ready' && (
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
          </div>
        </>
      )}
    </div>
  );
}
