import { useState } from 'react';
import { Badge, Button, Card, Input, StatusIndicator } from '../primitives';
import type { Status } from '../primitives';
import type { SingleReview } from './useSingleReview';
import type { RunLifecycle } from './useRunLifecycle';
import type {
  ControlStatus,
  ExecSession,
  FlowState,
  InventoryOutcome,
  PendingDemand,
  PhaseStatus,
  RecoveryResult,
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

function flowStatePresentation(state: FlowState): { status: Status; label: string } {
  switch (state) {
    case 'running':
      return { status: 'active', label: 'running' };
    case 'paused':
      return { status: 'waiting', label: 'paused' };
    case 'stopped':
      return { status: 'offline', label: 'stopped' };
    default:
      return { status: 'idle', label: 'idle' };
  }
}

function recoveryPresentation(result: RecoveryResult): { status: Status; label: string } {
  switch (result) {
    case 'complete':
      return { status: 'verified', label: 'recovery complete' };
    case 'incomplete':
      return { status: 'waiting', label: 'recovery incomplete' };
    default:
      return { status: 'offline', label: 'recovery unverifiable' };
  }
}

const INVENTORY_LABEL: Record<InventoryOutcome, string> = {
  observed: 'sessions observed live',
  served_from_cache: 'sessions from cache · host unreachable',
  no_transport: 'no inventory transport',
};

// How the run's pending demand correlates to its journal, a recovery proof the
// card surfaces: an uncorrelated demand blocks resume until it is reconciled.
const PENDING_DEMAND_LABEL: Record<PendingDemand, string> = {
  none: 'none',
  correlated: 'correlated',
  uncorrelated: 'not correlated',
};

// Classify sessions from the outcome of the same inventory and their observed
// state (A2A-US-015 D3/D5). A cached or transportless inventory cannot verify
// any session now, so all are unverifiable. On a live observation, occupied
// sessions are kept and exited or missing ones are absent after the inventory.
function sessionBreakdown(
  sessions: ExecSession[],
  inventory: InventoryOutcome,
): { kept: number; absent: number; unverifiable: number } {
  if (inventory !== 'observed') {
    return { kept: 0, absent: 0, unverifiable: sessions.length };
  }
  let kept = 0;
  let absent = 0;
  for (const s of sessions) {
    if (s.state === 'live' || s.state === 'idle' || s.state === 'working') kept += 1;
    else absent += 1; // 'exited' or 'unavailable': gone from the live observation
  }
  return { kept, absent, unverifiable: 0 };
}

// How the coordinator's confirmation of a published action reads, kept distinct
// from the daemon's own committed state: an accepted action is published but
// not yet honored, a succeeded one has been acknowledged by the coordinator.
function confirmationLabel(status: ControlStatus): string {
  switch (status) {
    case 'succeeded':
      return 'honored by the coordinator';
    case 'accepted':
    case 'needs_reconciliation':
      return 'published · awaiting the coordinator’s acknowledgment';
    case 'superseded':
      return 'superseded by a later action';
    case 'aborted':
      return 'aborted';
    default:
      return 'preparing';
  }
}

// The lifecycle and recovery card. Pause, Resume and Cancel are the daemon's own
// committed, versioned intents; the card keeps the daemon's state separate from
// the coordinator's acknowledgment and never reads one as the other. Cancel asks
// for an inline confirmation because it is terminal.
function LifecycleCard({ runId, lifecycle }: { runId: string; lifecycle: RunLifecycle }) {
  const { recovery, control, loadError, actionError, busy, reload, pause, resume, cancel } =
    lifecycle;
  const [confirming, setConfirming] = useState(false);
  const [reason, setReason] = useState('');

  const state = recovery?.state ?? 'idle';
  const sp = flowStatePresentation(state);

  return (
    <Card>
      <div className={styles.phaseHead}>
        <h3 className={styles.subheading}>Lifecycle &amp; recovery</h3>
        <StatusIndicator status={sp.status} label={`daemon · ${sp.label}`} />
      </div>
      <p className={styles.help}>
        Pause, Resume and Cancel are the daemon’s own committed, versioned
        intents. The badge above is the daemon’s state. An attached run’s
        coordinator honors an intent only by acknowledging it; until it does, the
        action reads as awaiting confirmation below. This view never reports the
        coordinator’s effect as done from the daemon state alone.
      </p>

      {loadError && (
        <div role="alert" className={styles.error}>
          <p>{loadError}</p>
          {/* Keep a reload of the lifecycle context reachable even when the
              recovery view was invalidated (a stale-context refusal whose
              refresh failed): the operator can retry the read without any
              automatic replay of the refused command. */}
          <Button variant="default" onClick={() => void reload()} loading={busy}>
            Reload lifecycle
          </Button>
        </div>
      )}

      {recovery && (
        <>
          {(() => {
            const rp = recoveryPresentation(recovery.result);
            return <StatusIndicator status={rp.status} label={rp.label} />;
          })()}
          {(() => {
            // Classify the run's sessions from the outcome of this same
            // inventory, not the raw state alone (D3/D5). When the inventory was
            // only served from cache or had no transport, no session can be
            // verified now, so every one is unverifiable. On a live observation,
            // an occupied session is kept, and an exited or missing one is
            // absent after the inventory.
            const b = sessionBreakdown(recovery.sessions, recovery.inventory);
            return (
              <p className={styles.help}>
                {INVENTORY_LABEL[recovery.inventory]} · sessions: {b.kept} kept, {b.absent} absent,{' '}
                {b.unverifiable} unverifiable · pending request:{' '}
                {PENDING_DEMAND_LABEL[recovery.pending_demand]} · version {recovery.cursor}.
                {recovery.resume_condition ? ` ${recovery.resume_condition}.` : ''}
              </p>
            );
          })()}
          {recovery.journal_repaired_bytes > 0 && (
            <p className={styles.help}>
              Journal repaired on restart: {recovery.journal_repaired_bytes} byte
              {recovery.journal_repaired_bytes === 1 ? '' : 's'} of a partial tail were dropped before
              the state was restored.
            </p>
          )}
          {control && !control.no_applicable_action && control.action && (
            <p className={styles.help}>
              Daemon intent: <span className={styles.mono}>{control.action.command}</span> ·
              applicable at version {control.action.applicable_at_cursor}. Coordinator
              confirmation: {confirmationLabel(control.action.status)}.
            </p>
          )}
          {recovery.cancellation && (
            <p className={styles.help}>
              Cancelled from <span className={styles.mono}>{recovery.cancellation.previous_state}</span>
              {recovery.cancellation.reason
                ? `; reason: ${recovery.cancellation.reason}`
                : '; no reason recorded'}
              . Evidence, worktree and sessions are kept.
            </p>
          )}

          <div className={styles.attachRow}>
            <Button
              variant="default"
              disabled={state !== 'running'}
              loading={busy}
              onClick={() => void pause()}
            >
              Pause
            </Button>
            <Button
              variant="default"
              disabled={state !== 'paused' || recovery.result !== 'complete'}
              loading={busy}
              onClick={() => void resume()}
            >
              Resume
            </Button>
            <Button
              variant="ghost"
              disabled={state === 'stopped' || confirming}
              onClick={() => setConfirming(true)}
            >
              Cancel…
            </Button>
            <Button variant="default" onClick={() => void reload()} loading={busy}>
              Refresh
            </Button>
          </div>

          {confirming && (
            <div className={styles.attachRow}>
              <Input
                aria-label="Cancellation reason"
                placeholder="Reason (optional)"
                value={reason}
                onChange={(e) => setReason(e.target.value)}
              />
              <Button
                variant="primary"
                loading={busy}
                onClick={() => {
                  const r = reason.trim();
                  setConfirming(false);
                  setReason('');
                  void cancel(r === '' ? undefined : r);
                }}
              >
                Confirm cancel
              </Button>
              <Button variant="ghost" onClick={() => setConfirming(false)}>
                Keep running
              </Button>
            </div>
          )}

          {actionError && (
            <p role="alert" className={styles.error}>
              {actionError}
            </p>
          )}
        </>
      )}
      {!recovery && !loadError && <p className={styles.help}>Loading recovery for {runId}…</p>}
    </Card>
  );
}

export interface SingleReviewScreenProps {
  runId: string;
  review: SingleReview;
  lifecycle?: RunLifecycle;
  onClose?: () => void;
}

export function SingleReviewScreen({ runId, review, lifecycle, onClose }: SingleReviewScreenProps) {
  const { cycle, loadError, actionError, busy, reload, attach, conclude } = review;
  const [directory, setDirectory] = useState('');

  return (
    <div className={styles.screen}>
      <header className={styles.header}>
        <h2 className={styles.heading}>Run details</h2>
        <span className={styles.mono}>{runId}</span>
        <Button variant="default" onClick={() => void reload()} loading={busy}>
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

      {lifecycle && <LifecycleCard runId={runId} lifecycle={lifecycle} />}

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
