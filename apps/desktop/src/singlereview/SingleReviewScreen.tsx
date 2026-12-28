import { useEffect, useState } from 'react';
import { Badge, Button, Card, DataTable, Dialog, Input, StatusIndicator } from '../primitives';
import type { DataTableColumn, Status } from '../primitives';
import { LiveStatus } from '../LiveStatus';
import { listSessions } from '../api/execution';
import type { SingleReview } from './useSingleReview';
import type {
  ArtifactReadView,
  ArtifactRefView,
  ExecSession,
  PhaseStatus,
  ReviewCycleView,
  ReviewPhase,
  ReviewPhaseView,
  RunEventView,
  WritebackStateView,
} from '../api/types';
import styles from './SingleReviewScreen.module.css';

const PHASE_LABEL: Record<ReviewPhase, string> = {
  plan: 'Plan',
  review: 'Review',
  implementation: 'Implementation',
  audit: 'Audit',
  writeback: 'Writeback',
};

type Tab = 'timeline' | 'events' | 'artifacts' | 'agents';

const TABS: Array<{ id: Tab; label: string }> = [
  { id: 'timeline', label: 'Timeline' },
  { id: 'events', label: 'Events' },
  { id: 'artifacts', label: 'Artifacts' },
  { id: 'agents', label: 'Agents' },
];

function phasePresentation(status: PhaseStatus): { status: Status; label: string } {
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

function writebackPresentation(w: WritebackStateView): { status: Status; label: string } {
  switch (w.outcome) {
    case 'verified':
      return {
        status: 'verified',
        label: w.outline_revision != null ? `verified · Outline rev ${w.outline_revision}` : 'verified',
      };
    case 'skipped':
      return { status: 'idle', label: 'not applicable' };
    case 'pending':
      return { status: 'waiting', label: 'pending · performed by the harness' };
    case 'failed':
      return { status: 'error', label: 'failed' };
    case 'wrong_target':
      return { status: 'error', label: 'refused · wrong target' };
    default:
      return { status: 'idle', label: 'unknown' };
  }
}

function shortCommit(commit: string): string {
  return commit.length > 12 ? commit.slice(0, 12) : commit;
}

function PhaseRow({ phase }: { phase: ReviewPhaseView }) {
  const p = phasePresentation(phase.status);
  return (
    <li className={styles.phase}>
      <div className={styles.phaseHead}>
        <span className={styles.phaseName}>{PHASE_LABEL[phase.phase]}</span>
        <StatusIndicator status={p.status} label={p.label} />
      </div>
      {phase.evidence && phase.evidence.length > 0 && (
        <ul className={styles.evidence}>
          {phase.evidence.map((e, i) => (
            <li key={`${e.kind}-${i}`} className={styles.evidenceItem}>
              <Badge tone="neutral">{e.kind}</Badge>
              {e.iteration != null && <span>iteration {e.iteration}</span>}
              {e.auditor && <span>auditor {e.auditor}</span>}
              {e.commit && <span className={styles.mono}>{shortCommit(e.commit)}</span>}
              {e.request_event_id && (
                <span className={styles.mono}>request {e.request_event_id}</span>
              )}
              {e.report_ref && <span className={styles.mono}>{e.report_ref}</span>}
              {e.stale && <Badge tone="amber">stale</Badge>}
            </li>
          ))}
        </ul>
      )}
    </li>
  );
}

/// The attached run's context, shown in the shell inspector beside the
/// timeline (DD9): where the canonical run lives and its authorized target.
export function RunContextBody({ cycle }: { cycle: ReviewCycleView | null }) {
  if (!cycle || !cycle.attached) {
    return (
      <p className={styles.help}>
        Attach a canonical run to see its context here.
      </p>
    );
  }
  const w = writebackPresentation(cycle.writeback);
  return (
    <dl className={styles.context}>
      <dt>Flow</dt>
      <dd className={styles.mono}>{cycle.flow_id}</dd>
      <dt>Topology</dt>
      <dd>
        {cycle.review_mode} · {cycle.decomposition}
      </dd>
      {cycle.run_directory && (
        <>
          <dt>Run directory</dt>
          <dd className={styles.mono}>{cycle.run_directory}</dd>
        </>
      )}
      {cycle.writeback.authorized_target && (
        <>
          <dt>Writeback target</dt>
          <dd className={styles.mono}>{cycle.writeback.authorized_target}</dd>
        </>
      )}
      {cycle.writeback.published_document &&
        cycle.writeback.published_document !== cycle.writeback.authorized_target && (
          <>
            <dt>Published document</dt>
            <dd className={styles.mono}>{cycle.writeback.published_document}</dd>
          </>
        )}
      <dt>Writeback</dt>
      <dd>
        <StatusIndicator status={w.status} label={w.label} />
      </dd>
    </dl>
  );
}

function EventsTab({ events, truncated }: { events: RunEventView[]; truncated: boolean }) {
  const columns: Array<DataTableColumn<RunEventView>> = [
    { key: 'event_type', header: 'Event', render: (e) => <Badge tone="neutral">{e.event_type}</Badge> },
    {
      key: 'peers',
      header: 'From → To',
      render: (e) => (
        <span className={styles.mono}>
          {e.from ?? '—'} → {e.to ?? '—'}
        </span>
      ),
    },
    { key: 'iteration', header: 'Iter', render: (e) => (e.iteration != null ? String(e.iteration) : '—') },
    { key: 'commit', header: 'Commit', render: (e) => (e.commit ? <span className={styles.mono}>{shortCommit(e.commit)}</span> : '—') },
    { key: 'artifact', header: 'Artifact', render: (e) => (e.artifact ? <span className={styles.mono}>{e.artifact}</span> : '—') },
    { key: 'timestamp', header: 'Time', render: (e) => <span className={styles.mono}>{e.timestamp ?? '—'}</span> },
  ];
  return (
    <>
      <DataTable
        caption="Run events"
        columns={columns}
        rows={events}
        getRowId={(e) => e.event_id ?? `${e.event_type}-${e.timestamp ?? ''}`}
        emptyText="No events for this run yet."
      />
      {truncated && (
        <p className={styles.help}>Older events are not shown; the most recent are listed.</p>
      )}
    </>
  );
}

function ArtifactDialog({ read, onClose }: { read: ArtifactReadView | null; onClose: () => void }) {
  if (!read) {
    return null;
  }
  return (
    <Dialog open onClose={onClose} title={read.label}>
      {read.kind === 'fields' ? (
        <dl className={styles.fields}>
          {(read.fields ?? []).map((f) => (
            <div key={f.label} className={styles.fieldRow}>
              <dt>{f.label}</dt>
              <dd>{f.value}</dd>
            </div>
          ))}
        </dl>
      ) : (
        <div>
          <StatusIndicator status="idle" label="unavailable" />
          <p className={styles.help}>
            {read.reason ?? 'This artifact has no safe preview; its body is not transmitted.'}
          </p>
          <p className={styles.help}>
            Reference kept: <span className={styles.mono}>{read.artifact_ref}</span>.
          </p>
        </div>
      )}
    </Dialog>
  );
}

function ArtifactsTab({
  items,
  onOpen,
}: {
  items: ArtifactRefView[];
  onOpen: (ref: string) => void;
}) {
  if (items.length === 0) {
    return <p className={styles.help}>No artifact index for this run yet.</p>;
  }
  return (
    <ul className={styles.artifactList}>
      {items.map((item) => (
        <li key={item.artifact_ref} className={styles.artifactRow}>
          <Button
            variant="ghost"
            onClick={() => onOpen(item.artifact_ref)}
            disabled={!item.exists}
          >
            <span className={styles.mono}>{item.label}</span>
          </Button>
          <Badge tone={item.kind === 'fields' ? 'green' : 'neutral'}>
            {item.kind === 'fields' ? 'structured' : 'reference'}
          </Badge>
          {!item.exists && <span className={styles.help}>missing</span>}
        </li>
      ))}
    </ul>
  );
}

function AgentsTab({ runId }: { runId: string }) {
  const [sessions, setSessions] = useState<ExecSession[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let cancelled = false;
    setSessions(null);
    setError(null);
    listSessions()
      .then((all) => {
        if (!cancelled) {
          setSessions(all.filter((s) => s.run_id === runId));
        }
      })
      .catch(() => {
        if (!cancelled) {
          setError('The sessions could not be loaded.');
        }
      });
    return () => {
      cancelled = true;
    };
  }, [runId]);

  if (error) {
    return (
      <p role="alert" className={styles.error}>
        {error}
      </p>
    );
  }
  if (!sessions) {
    return <p className={styles.help}>Loading sessions…</p>;
  }
  if (sessions.length === 0) {
    return <p className={styles.help}>No execution session is associated with this run.</p>;
  }
  return (
    <ul className={styles.artifactList}>
      {sessions.map((s) => (
        <li key={s.id} className={styles.artifactRow}>
          <span className={styles.mono}>{s.synthetic_command ?? s.terminal_address}</span>
          <Badge tone="neutral">{s.role ?? '—'}</Badge>
          <StatusIndicator
            status={s.state === 'working' ? 'review' : s.state === 'exited' ? 'offline' : 'idle'}
            label={s.state}
          />
        </li>
      ))}
    </ul>
  );
}

export interface SingleReviewScreenProps {
  runId: string;
  review: SingleReview;
  onClose?: () => void;
}

export function SingleReviewScreen({ runId, review, onClose }: SingleReviewScreenProps) {
  const { cycle, events, artifacts, liveness, loadError, actionError, busy, refresh, attach, conclude, openArtifact } =
    review;
  const [directory, setDirectory] = useState('');
  const [tab, setTab] = useState<Tab>('timeline');
  const [openedArtifact, setOpenedArtifact] = useState<ArtifactReadView | null>(null);

  const open = (ref: string) => {
    void openArtifact(ref).then(setOpenedArtifact);
  };

  return (
    <div className={styles.screen}>
      <header className={styles.header}>
        <h2 className={styles.heading}>Run details</h2>
        <span className={styles.mono}>{runId}</span>
        <LiveStatus liveness={liveness} />
        <Button variant="default" onClick={() => void refresh()} loading={liveness.phase === 'loading'}>
          Refresh
        </Button>
        {onClose && (
          <Button variant="ghost" onClick={onClose}>
            Close
          </Button>
        )}
      </header>

      <p className={styles.note}>
        The workflow state is derived from the run’s correlated plan and audit
        evidence, not from terminal activity. This view does not record a verdict.
      </p>

      {liveness.connection === 'reconnecting' && cycle && (
        <p className={styles.help}>Showing the last-known data while reconnecting.</p>
      )}

      {loadError && (
        <p role="alert" className={styles.error}>
          {loadError}
        </p>
      )}

      {cycle && !cycle.supported && (
        <Card>
          <p role="alert" className={styles.error}>
            The single-review cycle is unavailable for this topology.
          </p>
        </Card>
      )}

      {cycle && cycle.supported && !cycle.attached && (
        <Card>
          <h3 className={styles.subheading}>Attach a canonical run</h3>
          <p className={styles.help}>
            Link this flow to the harness run directory that carries its review
            evidence. The daemon verifies the binding; a mismatch is refused.
            This links the run, it does not approve it.
          </p>
          <div className={styles.attachRow}>
            <Input
              aria-label="Canonical run directory"
              placeholder="/path/to/run"
              value={directory}
              onChange={(e) => setDirectory(e.target.value)}
            />
            <Button
              variant="primary"
              disabled={directory.trim() === ''}
              loading={busy}
              onClick={() => void attach(directory.trim())}
            >
              Attach
            </Button>
          </div>
          {actionError && (
            <p role="alert" className={styles.error}>
              {actionError}
            </p>
          )}
        </Card>
      )}

      {cycle && cycle.supported && cycle.attached && (
        <>
          <div className={styles.tabs} role="tablist" aria-label="Run details sections">
            {TABS.map((t) => (
              <button
                key={t.id}
                type="button"
                role="tab"
                id={`tab-${t.id}`}
                aria-selected={tab === t.id}
                aria-controls={`panel-${t.id}`}
                className={tab === t.id ? styles.tabActive : styles.tab}
                onClick={() => setTab(t.id)}
              >
                {t.label}
              </button>
            ))}
          </div>

          {tab === 'timeline' && (
            <div role="tabpanel" id="panel-timeline" aria-labelledby="tab-timeline" className={styles.panel}>
              <Card>
                <h3 className={styles.subheading}>Cycle</h3>
                <ul className={styles.phases}>
                  {(cycle.phases ?? []).map((phase) => (
                    <PhaseRow key={phase.phase} phase={phase} />
                  ))}
                </ul>
              </Card>

              <Card>
                <h3 className={styles.subheading}>Writeback</h3>
                {(() => {
                  const w = writebackPresentation(cycle.writeback);
                  return <StatusIndicator status={w.status} label={w.label} />;
                })()}
                {cycle.writeback.authorized_target && (
                  <p className={styles.help}>
                    Authorized target: <span className={styles.mono}>{cycle.writeback.authorized_target}</span>.
                    The harness is the sole executor; the app verifies the result.
                  </p>
                )}
              </Card>

              <Card>
                <h3 className={styles.subheading}>Conclusion</h3>
                {!cycle.conclusion_ready && cycle.blocks && cycle.blocks.length > 0 && (
                  <ul className={styles.blocks}>
                    {cycle.blocks.map((b) => (
                      <li key={b}>
                        <Badge tone="amber">{b}</Badge>
                      </li>
                    ))}
                  </ul>
                )}
                <p className={styles.help}>
                  Concluding requires an independent approval from the run’s auditor
                  and a source commit resolved in the repository.
                </p>
                <Button
                  variant="primary"
                  disabled={!cycle.conclusion_ready || cycle.concluded}
                  loading={busy}
                  onClick={() => void conclude()}
                >
                  {cycle.concluded ? 'Concluded' : 'Conclude'}
                </Button>
                {actionError && (
                  <p role="alert" className={styles.error}>
                    {actionError}
                  </p>
                )}
              </Card>
            </div>
          )}

          {tab === 'events' && (
            <div role="tabpanel" id="panel-events" aria-labelledby="tab-events" className={styles.panel}>
              <Card>
                <EventsTab events={events?.events ?? []} truncated={events?.truncated ?? false} />
              </Card>
            </div>
          )}

          {tab === 'artifacts' && (
            <div role="tabpanel" id="panel-artifacts" aria-labelledby="tab-artifacts" className={styles.panel}>
              <Card>
                <p className={styles.help}>
                  Structured artifacts open on controlled fields. A report without a
                  safe preview stays a kept reference: its body is not transmitted.
                </p>
                <ArtifactsTab items={artifacts?.items ?? []} onOpen={open} />
              </Card>
            </div>
          )}

          {tab === 'agents' && (
            <div role="tabpanel" id="panel-agents" aria-labelledby="tab-agents" className={styles.panel}>
              <Card>
                <AgentsTab runId={runId} />
              </Card>
            </div>
          )}
        </>
      )}

      <ArtifactDialog read={openedArtifact} onClose={() => setOpenedArtifact(null)} />
    </div>
  );
}
