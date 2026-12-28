import { useState } from 'react';
import { Badge, Button, Card, Input, StatusIndicator } from '../primitives';
import type { Status } from '../primitives';
import type { FlowReviews } from './useFlowReviews';
import type {
  ArbitrationReportView,
  AuditRoundView,
  Comparison,
  LeafReportView,
  LeafVerdict,
  RoundStatus,
} from '../api/types';
import styles from './MultiAuditReviews.module.css';

const VERDICT_LABEL: Record<LeafVerdict, string> = {
  approved: 'approved',
  changes_requested: 'changes requested',
  blocked: 'blocked',
};

function verdictPresentation(v: LeafVerdict): { status: Status; label: string } {
  switch (v) {
    case 'approved':
      return { status: 'verified', label: VERDICT_LABEL.approved };
    case 'changes_requested':
      return { status: 'waiting', label: VERDICT_LABEL.changes_requested };
    default:
      return { status: 'error', label: VERDICT_LABEL.blocked };
  }
}

function comparisonPresentation(c: Comparison): { status: Status; label: string } {
  switch (c) {
    case 'converged':
      return { status: 'verified', label: 'converged' };
    case 'diverged':
      return { status: 'review', label: 'diverged' };
    default:
      return { status: 'idle', label: 'incomplete' };
  }
}

function statusPresentation(s: RoundStatus): { status: Status; label: string } {
  switch (s) {
    case 'processed':
      return { status: 'verified', label: 'decision received' };
    case 'decided_local':
      return { status: 'review', label: 'decided · not yet received' };
    case 'collecting':
      return { status: 'waiting', label: 'collecting' };
    default:
      return { status: 'error', label: 'blocked' };
  }
}

function roundTitle(round: AuditRoundView): string {
  const kind = round.kind === 'plan' ? 'Plan revision' : 'Code iteration';
  return `${kind} ${round.index}`;
}

// A report body is shown in full, never a preview: a divergence and its
// resolution can appear anywhere in the text, so truncating would hide the
// very thing the Reviews section exists to show. An unavailable body (a report
// too large to inline) names its reference and digest instead.
function ReportBody({
  available,
  body,
  reportRef,
  sha,
}: {
  available: boolean;
  body?: string;
  reportRef: string;
  sha: string;
}) {
  if (!available || body == null) {
    return (
      <p className={styles.help}>
        The report is too large to show inline. Open it from the run directory:{' '}
        <span className={styles.mono}>{reportRef}</span> (sha256{' '}
        <span className={styles.mono}>{sha.slice(0, 12)}</span>).
      </p>
    );
  }
  return (
    <details className={styles.reportDetails}>
      <summary className={styles.reportSummary}>Full report</summary>
      <pre className={styles.reportText}>{body}</pre>
    </details>
  );
}

function LeafCard({ leaf }: { leaf: LeafReportView }) {
  const v = verdictPresentation(leaf.verdict);
  return (
    <li className={styles.leaf}>
      <div className={styles.leafHead}>
        <span className={styles.role}>{leaf.role}</span>
        <StatusIndicator status={v.status} label={v.label} />
      </div>
      <dl className={styles.leafMeta}>
        <dt>Auditor</dt>
        <dd className={styles.mono}>{leaf.auditor}</dd>
        {leaf.engine && (
          <>
            <dt>Engine</dt>
            <dd>{leaf.engine}</dd>
          </>
        )}
        {leaf.focus && (
          <>
            <dt>Focus</dt>
            <dd>{leaf.focus}</dd>
          </>
        )}
      </dl>
      <ReportBody
        available={leaf.available}
        body={leaf.body}
        reportRef={leaf.report_ref}
        sha={leaf.report_sha256}
      />
    </li>
  );
}

function ArbitrationCard({ arbitration }: { arbitration: ArbitrationReportView }) {
  const v = verdictPresentation(arbitration.verdict);
  return (
    <div className={styles.arbitration}>
      <div className={styles.arbitrationHead}>
        <span className={styles.subheading}>Arbitration</span>
        <StatusIndicator status={v.status} label={v.label} />
        {arbitration.processed ? (
          <Badge tone="green">received by the implementer</Badge>
        ) : (
          <Badge tone="violet">decided locally</Badge>
        )}
      </div>
      <dl className={styles.leafMeta}>
        <dt>Arbiter</dt>
        <dd className={styles.mono}>{arbitration.arbitrator}</dd>
        {arbitration.covered_roles && arbitration.covered_roles.length > 0 && (
          <>
            <dt>Covers</dt>
            <dd>{arbitration.covered_roles.join(', ')}</dd>
          </>
        )}
      </dl>
      <ReportBody
        available={arbitration.available}
        body={arbitration.body}
        reportRef={arbitration.report_ref}
        sha={arbitration.report_sha256}
      />
    </div>
  );
}

function RoundCard({ round }: { round: AuditRoundView }) {
  const cmp = comparisonPresentation(round.comparison);
  const st = statusPresentation(round.status);
  return (
    <Card>
      <div className={styles.roundHead}>
        <h4 className={styles.roundTitle}>{roundTitle(round)}</h4>
        <StatusIndicator status={st.status} label={st.label} />
        <StatusIndicator status={cmp.status} label={cmp.label} />
        {round.commit && <span className={styles.mono}>{round.commit.slice(0, 12)}</span>}
      </div>

      {round.blocks && round.blocks.length > 0 && (
        <ul className={styles.blocks}>
          {round.blocks.map((b) => (
            <li key={b}>
              <Badge tone="amber">{b}</Badge>
            </li>
          ))}
        </ul>
      )}

      <ul className={styles.leaves}>
        {(round.leaves ?? []).map((leaf) => (
          <LeafCard key={leaf.role} leaf={leaf} />
        ))}
      </ul>

      {round.arbitration && <ArbitrationCard arbitration={round.arbitration} />}
    </Card>
  );
}

export interface MultiAuditReviewsProps {
  reviews: FlowReviews;
}

export function MultiAuditReviews({ reviews }: MultiAuditReviewsProps) {
  const { audit, loadError, actionError, busy, attach } = reviews;
  const [directory, setDirectory] = useState('');

  if (loadError) {
    return (
      <Card>
        <p role="alert" className={styles.error}>
          {loadError}
        </p>
      </Card>
    );
  }

  if (!audit) {
    return null;
  }

  if (!audit.supported) {
    return (
      <Card>
        <p className={styles.help}>
          Multi-audit reviews are shown for a multi/us run. This run’s topology is{' '}
          {audit.review_mode} · {audit.decomposition}.
        </p>
      </Card>
    );
  }

  if (!audit.attached) {
    return (
      <Card>
        <h3 className={styles.subheading}>Attach a canonical run</h3>
        <p className={styles.help}>
          Link this flow to the harness run directory that carries its multi-audit
          evidence. The daemon verifies the binding and that the topology matches;
          a mismatch is refused. This links the run, it does not approve it.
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
    );
  }

  const rounds = audit.rounds ?? [];
  return (
    <section className={styles.reviews} aria-label="Multi-audit reviews">
      <p className={styles.note}>
        Independent auditors review this run in parallel; the arbiter consolidates
        their verdicts. This view is derived read only from the canonical run and
        records no verdict of its own.
      </p>
      {rounds.length === 0 ? (
        <Card>
          <p className={styles.help}>No review round has started for this run yet.</p>
        </Card>
      ) : (
        rounds.map((round) => <RoundCard key={`${round.kind}-${round.index}`} round={round} />)
      )}
    </section>
  );
}
