import { useState } from 'react';
import { Badge, Button, Card, Input, StatusIndicator } from '../primitives';
import type { Status } from '../primitives';
import type { SingleReview } from './useSingleReview';
import { MultiAuditReviews } from '../reviews/MultiAuditReviews';
import type { FlowReviews } from '../reviews/useFlowReviews';
import type {
  MultiAuditView,
  PhaseStatus,
  ReviewCycleView,
  ReviewPhase,
  ReviewPhaseView,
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
  const { cycle, loadError, actionError, busy, reload, attach, conclude } = review;
  const [directory, setDirectory] = useState('');
  const isMulti = cycle?.review_mode === 'multi';

  // Refresh reloads the projection the active mode actually shows. The single
  // cycle is always reloaded (it carries the run's mode); for a multi review
  // the multi-audit projection is reloaded too, so a verdict that arrives while
  // this page stays open becomes visible without reopening the run.
  const refreshing = busy || (isMulti && reviews ? reviews.busy : false);
  const handleRefresh = () => {
    void reload();
    if (isMulti && reviews) {
      void reviews.reload();
    }
  };

  return (
    <div className={styles.screen}>
      <header className={styles.header}>
        <h2 className={styles.heading}>Run details</h2>
        <span className={styles.mono}>{runId}</span>
        <Button variant="default" onClick={handleRefresh} loading={refreshing}>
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
        </>
      )}
    </div>
  );
}
