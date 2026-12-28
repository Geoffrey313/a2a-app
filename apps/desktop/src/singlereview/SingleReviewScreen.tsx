import { useEffect, useState } from 'react';
import { Badge, Button, Card, DataTable, Dialog, Input, StatusIndicator } from '../primitives';
import type { DataTableColumn, Status } from '../primitives';
import { LiveStatus } from '../LiveStatus';
import { listSessions } from '../api/execution';
import { MultiAuditReviews } from '../reviews/MultiAuditReviews';
import type { FlowReviews } from '../reviews/useFlowReviews';
import type { SectionState, SingleReview } from './useSingleReview';
import type {
  ArtifactReadView,
  ArtifactRefView,
  ExecSession,
  MultiAuditView,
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

type Tab = 'overview' | 'plan' | 'reviews' | 'agents' | 'artifacts' | 'events';

const TABS: Array<{ id: Tab; label: string }> = [
  { id: 'overview', label: 'Overview' },
  { id: 'plan', label: 'Plan' },
  { id: 'reviews', label: 'Reviews' },
  { id: 'agents', label: 'Agents' },
  { id: 'artifacts', label: 'Artifacts' },
  { id: 'events', label: 'Events' },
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

function phaseOf(cycle: ReviewCycleView, phase: ReviewPhase): ReviewPhaseView | undefined {
  return (cycle.phases ?? []).find((p) => p.phase === phase);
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
/// The panel follows the run's active mode: for a multi review it reads the
/// multi-audit projection, so its attach state never contradicts the Reviews
/// section shown in the centre. For a single review it reads the single cycle.
export function RunContextBody({
  cycle,
  audit,
}: {
  cycle: ReviewCycleView | null;
  audit?: MultiAuditView | null;
}) {
  if (audit && audit.supported) {
    if (!audit.attached) {
      return (
        <p className={styles.help}>
          Attach a canonical run to see its context here.
        </p>
      );
    }
    return (
      <dl className={styles.context}>
        <dt>Flow</dt>
        <dd className={styles.mono}>{audit.flow_id}</dd>
        <dt>Topology</dt>
        <dd>
          {audit.review_mode} · {audit.decomposition}
        </dd>
        {audit.run_directory && (
          <>
            <dt>Run directory</dt>
            <dd className={styles.mono}>{audit.run_directory}</dd>
          </>
        )}
      </dl>
    );
  }
  if (!cycle || !cycle.attached) {
    return <p className={styles.help}>Attach a canonical run to see its context here.</p>;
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

// A section whose last read failed shows its reason or its retained data; an
// empty success and a first failure read differently (CA-02).
function SectionNotice({ state, noun }: { state: SectionState; noun: string }) {
  if (state === 'loading') {
    return <p className={styles.help}>Loading {noun}…</p>;
  }
  if (state === 'error') {
    return (
      <p role="alert" className={styles.error}>
        The {noun} could not be loaded. The view keeps retrying.
      </p>
    );
  }
  if (state === 'empty') {
    return <p className={styles.help}>No {noun} for this run yet.</p>;
  }
  return null;
}

function EventsTab({
  events,
  truncated,
  state,
}: {
  events: RunEventView[];
  truncated: boolean;
  state: SectionState;
}) {
  if (state === 'loading' || state === 'error' || (state === 'empty' && events.length === 0)) {
    return <SectionNotice state={state} noun="events" />;
  }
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
      {state === 'stale' && (
        <p className={styles.help}>Showing the last-known events while reconnecting.</p>
      )}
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
  state,
  openError,
  onOpen,
  onRetry,
}: {
  items: ArtifactRefView[];
  state: SectionState;
  openError: string | null;
  onOpen: (ref: string) => void;
  onRetry: () => void;
}) {
  if (state === 'loading' || state === 'error' || (state === 'empty' && items.length === 0)) {
    return <SectionNotice state={state} noun="artifacts" />;
  }
  return (
    <>
      {state === 'stale' && (
        <p className={styles.help}>Showing the last-known artifact index while reconnecting.</p>
      )}
      {openError && (
        <p role="alert" className={styles.error}>
          {openError}{' '}
          <Button variant="ghost" onClick={onRetry}>
            Retry
          </Button>
        </p>
      )}
      <ul className={styles.artifactList}>
        {items.map((item) => (
          <li key={item.artifact_ref} className={styles.artifactRow}>
            <Button variant="ghost" onClick={() => onOpen(item.artifact_ref)} disabled={!item.exists}>
              <span className={styles.mono}>{item.label}</span>
            </Button>
            <Badge tone={item.kind === 'fields' ? 'green' : 'neutral'}>
              {item.kind === 'fields' ? 'structured' : 'reference'}
            </Badge>
            {!item.exists && <span className={styles.help}>missing</span>}
          </li>
        ))}
      </ul>
    </>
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
  // The multi-audit projection for the same run. Rendered in place of the
  // single cycle when the run is a multi review; carries its own attach
  // affordance, so multi attachment is reachable from Run details.
  reviews?: FlowReviews;
  onClose?: () => void;
}

export function SingleReviewScreen({ runId, review, reviews, onClose }: SingleReviewScreenProps) {
  const {
    cycle,
    events,
    artifacts,
    eventsState,
    artifactsState,
    liveness,
    loadError,
    actionError,
    busy,
    refresh,
    attach,
    conclude,
    openArtifact,
  } = review;
  const [directory, setDirectory] = useState('');
  const [tab, setTab] = useState<Tab>('overview');
  const [openedArtifact, setOpenedArtifact] = useState<ArtifactReadView | null>(null);
  const [openError, setOpenError] = useState<string | null>(null);
  const [lastRef, setLastRef] = useState<string | null>(null);
  const isMulti = cycle?.review_mode === 'multi';

  // Refresh reloads the projection the active mode shows: the single run reader
  // always, and for a multi review the multi-audit projection too, so a verdict
  // arriving while this page is open becomes visible without reopening the run.
  const handleRefresh = () => {
    void refresh();
    if (isMulti && reviews) {
      void reviews.reload();
    }
  };

  const open = (ref: string) => {
    setLastRef(ref);
    setOpenError(null);
    void openArtifact(ref).then(
      setOpenedArtifact,
      () => setOpenError('The artifact could not be opened.'),
    );
  };

  return (
    <div className={styles.screen}>
      <header className={styles.header}>
        <h2 className={styles.heading}>Run details</h2>
        <span className={styles.mono}>{runId}</span>
        <LiveStatus liveness={liveness} />
        <Button
          variant="default"
          onClick={handleRefresh}
          loading={liveness.phase === 'loading' || (isMulti && reviews ? reviews.busy : false)}
        >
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

      {loadError && (
        <p role="alert" className={styles.error}>
          {loadError}
        </p>
      )}

      {cycle && isMulti && reviews && <MultiAuditReviews reviews={reviews} />}

      {cycle && !cycle.supported && !isMulti && (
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

          {tab === 'overview' && (
            <div role="tabpanel" id="panel-overview" aria-labelledby="tab-overview" className={styles.panel}>
              <Card>
                <h3 className={styles.subheading}>Context</h3>
                <RunContextBody cycle={cycle} />
              </Card>

              <Card>
                <h3 className={styles.subheading}>Cycle</h3>
                <ul className={styles.phases}>
                  {(cycle.phases ?? []).map((phase) => (
                    <li key={phase.phase} className={styles.phaseHead}>
                      <span className={styles.phaseName}>{PHASE_LABEL[phase.phase]}</span>
                      {(() => {
                        const p = phasePresentation(phase.status);
                        return <StatusIndicator status={p.status} label={p.label} />;
                      })()}
                    </li>
                  ))}
                </ul>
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

          {tab === 'plan' && (
            <div role="tabpanel" id="panel-plan" aria-labelledby="tab-plan" className={styles.panel}>
              <Card>
                <h3 className={styles.subheading}>Plan</h3>
                {(() => {
                  const plan = phaseOf(cycle, 'plan');
                  return plan ? (
                    <ul className={styles.phases}>
                      <PhaseRow phase={plan} />
                    </ul>
                  ) : (
                    <p className={styles.help}>No plan phase recorded for this run.</p>
                  );
                })()}
              </Card>
            </div>
          )}

          {tab === 'reviews' && (
            <div role="tabpanel" id="panel-reviews" aria-labelledby="tab-reviews" className={styles.panel}>
              <Card>
                <h3 className={styles.subheading}>Reviews and writeback</h3>
                <ul className={styles.phases}>
                  {(['review', 'implementation', 'audit', 'writeback'] as ReviewPhase[])
                    .map((name) => phaseOf(cycle, name))
                    .filter((p): p is ReviewPhaseView => !!p)
                    .map((phase) => (
                      <PhaseRow key={phase.phase} phase={phase} />
                    ))}
                </ul>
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

          {tab === 'artifacts' && (
            <div role="tabpanel" id="panel-artifacts" aria-labelledby="tab-artifacts" className={styles.panel}>
              <Card>
                <p className={styles.help}>
                  Structured artifacts open on controlled fields. A report without a
                  safe preview stays a kept reference: its body is not transmitted.
                </p>
                <ArtifactsTab
                  items={artifacts?.items ?? []}
                  state={artifactsState}
                  openError={openError}
                  onOpen={open}
                  onRetry={() => lastRef && open(lastRef)}
                />
              </Card>
            </div>
          )}

          {tab === 'events' && (
            <div role="tabpanel" id="panel-events" aria-labelledby="tab-events" className={styles.panel}>
              <Card>
                <EventsTab
                  events={events?.events ?? []}
                  truncated={events?.truncated ?? false}
                  state={eventsState}
                />
              </Card>
            </div>
          )}
        </>
      )}

      <ArtifactDialog read={openedArtifact} onClose={() => setOpenedArtifact(null)} />
    </div>
  );
}
