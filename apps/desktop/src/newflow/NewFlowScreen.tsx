import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Badge, Button, Card, Input, Select, StatusIndicator } from '../primitives';
import type { Status } from '../primitives';
import { getRoleAssignments, listEngines } from '../api/agents';
import { listHosts } from '../api/execution';
import { getPreferences } from '../api/settings';
import { getWorkflow, listWorkflows } from '../api/workflows';
import {
  flowDryRun,
  flowLaunch,
  listFlowProjects,
  openFlowSession,
} from '../api/flows';
import type {
  Decomposition,
  EngineProfileDto,
  FlowLaunchRequest,
  HostView,
  LaunchOutcome,
  Preferences,
  PreflightView,
  ReviewMode,
  WorkflowDetail,
  WorkflowSummary,
} from '../api/types';
import type { LaunchIntent, Project } from '../projects/types';
import styles from './NewFlowScreen.module.css';

export interface NewFlowScreenProps {
  /** Seed from a project handed off by the Projects screen. */
  intent?: LaunchIntent | null;
  /** Called after a flow launches, so the shell can show Active Flows. */
  onLaunched?: () => void;
}

const STEPS = ['Specification', 'Workflow', 'Agents & execution', 'Review & launch'];

/** The roles a review topology actually needs. */
function effectiveRoles(mode: ReviewMode): string[] {
  return mode === 'multi'
    ? ['implementer', 'a1', 'a2', 'arbitrator']
    : ['implementer', 'auditor'];
}

/**
 * The values a workflow permits for a topology axis, or null when it declares no
 * closed set. The daemon admits a value that equals the default or appears in
 * the declared set; a parameter with no set admits only its default. This mirror
 * lets the launch wizard keep a compatible preference instead of forcing the
 * workflow default on every pick.
 */
function allowedValues(detail: WorkflowDetail, key: 'review_mode' | 'decomposition'): string[] | null {
  const allowed = detail.manifest.parameters?.[key]?.allowed;
  if (!Array.isArray(allowed)) {
    return null;
  }
  return allowed.filter((v): v is string => typeof v === 'string');
}

/** Whether the workflow permits `value`: it is the default, or in the set. */
function permits<T extends string>(value: T, wfDefault: T, allowed: string[] | null): boolean {
  return value === wfDefault || (allowed !== null && allowed.includes(value));
}

/**
 * Resolve one topology axis after a workflow is chosen: an explicit operator
 * choice wins when permitted, else a compatible preference, else the workflow's
 * own default. The result is always a value the workflow permits.
 */
function resolveTopology<T extends string>(
  choice: T | null,
  preference: T | null,
  wfDefault: T,
  allowed: string[] | null,
): T {
  if (choice !== null && permits(choice, wfDefault, allowed)) {
    return choice;
  }
  if (preference !== null && permits(preference, wfDefault, allowed)) {
    return preference;
  }
  return wfDefault;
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

export function NewFlowScreen({ intent, onLaunched }: NewFlowScreenProps) {
  const [step, setStep] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  // Catalogs loaded once, to populate the selects.
  const [projects, setProjects] = useState<Project[]>([]);
  const [workflows, setWorkflows] = useState<WorkflowSummary[]>([]);
  const [hosts, setHosts] = useState<HostView[]>([]);
  const [engines, setEngines] = useState<EngineProfileDto[]>([]);

  // Step 1: specification.
  const [projectId, setProjectId] = useState(intent?.project_id ?? '');
  const [specSource, setSpecSource] = useState('');

  // Step 2: workflow and topology.
  const [workflowId, setWorkflowId] = useState('');
  const [detail, setDetail] = useState<WorkflowDetail | null>(null);
  const [revision, setRevision] = useState(0);
  const [reviewMode, setReviewMode] = useState<ReviewMode>('single');
  const [decomposition, setDecomposition] = useState<Decomposition>('us');
  // The loaded preference defaults, once read, as state so a late read
  // re-resolves the topology. Preferences are optional: a read failure leaves
  // this null and the existing defaults stand.
  const [prefs, setPrefs] = useState<Preferences | null>(null);
  // An explicit operator choice on each axis, which outranks the preference and
  // is preserved across a workflow choice whenever the workflow permits it.
  const reviewChoice = useRef<ReviewMode | null>(null);
  const decompChoice = useRef<Decomposition | null>(null);

  // Step 3: roles, host, tracker, writeback.
  const [roles, setRoles] = useState<Record<string, string>>({});
  const [hostId, setHostId] = useState('');
  const [tracker, setTracker] = useState('');
  const [writeback, setWriteback] = useState(false);

  // Step 4: verdicts. The dry run is kept with the signature of the exact
  // request it was computed for, so a response that arrives after the draft
  // changed is recognized as stale and can neither confirm nor launch.
  const [dryRun, setDryRun] = useState<{ view: PreflightView; sig: string } | null>(null);
  const [outcome, setOutcome] = useState<LaunchOutcome | null>(null);

  useEffect(() => {
    let live = true;
    // The catalogs are what a launch depends on; they load on their own so a
    // failure to read the optional preferences never blocks them.
    Promise.all([listFlowProjects(), listWorkflows(), listHosts(), listEngines(), getRoleAssignments()])
      .then(([p, w, h, e, assigned]) => {
        if (!live) {
          return;
        }
        setProjects(p);
        setWorkflows(w);
        setHosts(h);
        setEngines(e);
        setRoles((current) => ({ ...assigned, ...current }));
      })
      .catch((reason) => {
        if (live) {
          setError(messageOf(reason, 'The launch catalogs could not be loaded.'));
        }
      });
    // Preferences are a separate, non-blocking read. They feed the topology
    // resolution below; a failure leaves the existing defaults.
    getPreferences()
      .then((loaded) => {
        if (live) {
          setPrefs(loaded);
        }
      })
      .catch(() => {
        // Preferences are optional; the existing defaults stand.
      });
    return () => {
      live = false;
    };
  }, []);

  // When a workflow is picked, load its detail to pin the revision and digest.
  // The topology itself is resolved reactively below, so the resolution tracks
  // the preference and the selected revision whatever the order they settle in.
  useEffect(() => {
    if (!workflowId) {
      setDetail(null);
      return;
    }
    let live = true;
    getWorkflow(workflowId)
      .then((d) => {
        if (!live) {
          return;
        }
        setDetail(d);
        setRevision(d.revision);
      })
      .catch((reason) => {
        if (live) {
          setError(messageOf(reason, 'The workflow could not be read.'));
        }
      });
    return () => {
      live = false;
    };
  }, [workflowId]);

  // Resolve the topology from the preference, the explicit choice and the
  // constraints of the revision actually in use. Reactive, so it settles
  // correctly whether the preference arrives before or after the workflow, and
  // re-runs when the operator changes the revision.
  useEffect(() => {
    if (!detail) {
      // No workflow chosen yet: seed each axis from the preference unless the
      // operator has already chosen it.
      if (prefs) {
        if (reviewChoice.current === null) {
          setReviewMode(prefs.default_review_mode);
        }
        if (decompChoice.current === null) {
          setDecomposition(prefs.default_decomposition);
        }
      }
      return;
    }
    const wfReview: ReviewMode = detail.review_mode === 'multi' ? 'multi' : 'single';
    const wfDecomp: Decomposition = detail.decomposition === 'tickets' ? 'tickets' : 'us';
    // The detail carries only the current revision's manifest, so its allowed
    // sets bind only when that revision is the one in use. For any other
    // revision the manifest is unknown here, so a compatible preference is not
    // auto-applied: the explicit choice stands if made, else the workflow
    // default, which the engine then validates against the chosen revision.
    if (revision === detail.revision) {
      setReviewMode(
        resolveTopology(reviewChoice.current, prefs?.default_review_mode ?? null, wfReview, allowedValues(detail, 'review_mode')),
      );
      setDecomposition(
        resolveTopology(decompChoice.current, prefs?.default_decomposition ?? null, wfDecomp, allowedValues(detail, 'decomposition')),
      );
    } else {
      setReviewMode(reviewChoice.current ?? wfReview);
      setDecomposition(decompChoice.current ?? wfDecomp);
    }
  }, [detail, revision, prefs]);

  const selectedProject = useMemo(
    () => projects.find((p) => p.id === projectId) ?? null,
    [projects, projectId],
  );

  const manifestSha = useMemo(() => {
    if (!detail) {
      return '';
    }
    return detail.versions.find((v) => v.revision === revision)?.manifest_sha256 ?? '';
  }, [detail, revision]);

  const requiredRoles = useMemo(() => effectiveRoles(reviewMode), [reviewMode]);

  const buildRequest = useCallback((): FlowLaunchRequest => {
    const picked: Record<string, string> = {};
    for (const role of requiredRoles) {
      if (roles[role]) {
        picked[role] = roles[role];
      }
    }
    return {
      project_id: projectId,
      spec_source: specSource,
      review_mode: reviewMode,
      decomposition,
      host_id: hostId,
      template_id: workflowId,
      template_revision: revision,
      manifest_sha256: manifestSha,
      roles: picked,
      tracker: tracker.trim() === '' ? null : tracker.trim(),
      writeback,
    };
  }, [
    requiredRoles,
    roles,
    projectId,
    specSource,
    reviewMode,
    decomposition,
    hostId,
    workflowId,
    revision,
    manifestSha,
    tracker,
    writeback,
  ]);

  // Every launch field feeds this signature. The dry run is valid only while
  // its captured signature still matches the current draft, so any edit, even
  // one made while a dry run is in flight, invalidates the confirmation.
  const requestSignature = useMemo(() => JSON.stringify(buildRequest()), [buildRequest]);
  const dryRunValid = dryRun !== null && dryRun.sig === requestSignature;

  // A stale launch outcome must not linger once the draft changes.
  useEffect(() => {
    setOutcome(null);
  }, [requestSignature]);

  const runDryRun = useCallback(async () => {
    setBusy(true);
    setError(null);
    setOutcome(null);
    const request = buildRequest();
    const sig = JSON.stringify(request);
    try {
      const view = await flowDryRun(request);
      setDryRun({ view, sig });
    } catch (reason) {
      setError(messageOf(reason, 'The dry run did not complete.'));
    } finally {
      setBusy(false);
    }
  }, [buildRequest]);

  // Start launches only the draft the valid dry run confirmed; its captured
  // resolution travels as prepared_source so the daemon compares it.
  const start = useCallback(async () => {
    if (!dryRunValid || !dryRun || !dryRun.view.ok) {
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const session = await openFlowSession();
      const request = { ...buildRequest(), prepared_source: dryRun.view.resolved_source };
      const result = await flowLaunch(session.session_id, request);
      setOutcome(result);
      if (result.launched) {
        onLaunched?.();
      }
    } catch (reason) {
      setError(messageOf(reason, 'The launch did not complete.'));
    } finally {
      setBusy(false);
    }
  }, [buildRequest, dryRunValid, dryRun, onLaunched]);

  const canLeaveStep = (index: number): boolean => {
    if (index === 0) {
      return projectId !== '' && specSource.trim() !== '';
    }
    if (index === 1) {
      return workflowId !== '' && manifestSha !== '';
    }
    if (index === 2) {
      return hostId !== '' && requiredRoles.every((r) => Boolean(roles[r]));
    }
    return true;
  };

  const hint = (label: string, opts: Array<{ value: string; label: string }>) => [
    { value: '', label },
    ...opts,
  ];
  const projectOptions = hint(
    'Select a project',
    projects.map((p) => ({ value: p.id, label: p.name })),
  );
  const workflowOptions = hint(
    'Select a workflow',
    workflows.map((w) => ({ value: w.id, label: `${w.name} v${w.revision}` })),
  );
  const hostOptions = hint(
    'Select a host',
    hosts.map((h) => ({ value: h.id, label: h.name })),
  );
  const engineOptions = hint(
    'Select an engine profile',
    engines.map((e) => ({ value: e.id, label: `${e.name} (${e.engine})` })),
  );
  const verdict = outcome?.preflight ?? (dryRunValid ? dryRun!.view : null);

  return (
    <div className={styles.screen}>
      <header className={styles.header}>
        <h2 className={styles.heading}>New flow</h2>
        <p className={styles.subheading}>Prepare a flow, dry run it, then launch.</p>
      </header>

      <ol className={styles.stepper} aria-label="Steps">
        {STEPS.map((label, index) => (
          <li
            key={label}
            className={index === step ? styles.stepCurrent : styles.step}
            aria-current={index === step ? 'step' : undefined}
          >
            <span className={styles.stepIndex}>{index + 1}</span>
            {label}
          </li>
        ))}
      </ol>

      {error && (
        <p role="alert" className={styles.error}>
          {error}
        </p>
      )}

      <Card>
        <section className={styles.panel} aria-label={STEPS[step]}>
          {step === 0 && (
            <div className={styles.form}>
              <Select
                label="Project"
                options={projectOptions}
                value={projectId}
                onChange={(e) => setProjectId(e.target.value)}
              />
              {selectedProject && (
                <dl className={styles.meta}>
                  <dt>Repository</dt>
                  <dd className={styles.mono}>{selectedProject.repository}</dd>
                  <dt>Base branch</dt>
                  <dd className={styles.mono}>{selectedProject.base_branch}</dd>
                </dl>
              )}
              <Input
                label="Specification source"
                value={specSource}
                onChange={(e) => setSpecSource(e.target.value)}
                placeholder="Locator of the specification document"
              />
            </div>
          )}

          {step === 1 && (
            <div className={styles.form}>
              <Select
                label="Workflow template"
                options={workflowOptions}
                value={workflowId}
                onChange={(e) => setWorkflowId(e.target.value)}
              />
              {detail && (
                <Select
                  label="Revision"
                  options={detail.versions
                    .map((v) => ({
                      value: String(v.revision),
                      label: v.revision === detail.revision ? `v${v.revision} (latest)` : `v${v.revision}`,
                    }))
                    .reverse()}
                  value={String(revision)}
                  onChange={(e) => setRevision(Number(e.target.value))}
                />
              )}
              <Select
                label="Review mode"
                options={[
                  { value: 'single', label: 'Single reviewer' },
                  { value: 'multi', label: 'Multiple reviewers' },
                ]}
                value={reviewMode}
                onChange={(e) => {
                  const next = e.target.value as ReviewMode;
                  reviewChoice.current = next;
                  setReviewMode(next);
                }}
              />
              <Select
                label="Decomposition"
                options={[
                  { value: 'us', label: 'User story' },
                  { value: 'tickets', label: 'Tickets' },
                ]}
                value={decomposition}
                onChange={(e) => {
                  const next = e.target.value as Decomposition;
                  decompChoice.current = next;
                  setDecomposition(next);
                }}
              />
            </div>
          )}

          {step === 2 && (
            <div className={styles.form}>
              <p className={styles.muted}>Assign an engine to each role of the chosen topology.</p>
              {requiredRoles.map((role) => (
                <Select
                  key={role}
                  label={role}
                  options={engineOptions}
                  value={roles[role] ?? ''}
                  onChange={(e) => setRoles((current) => ({ ...current, [role]: e.target.value }))}
                />
              ))}
              <Select
                label="Host"
                options={hostOptions}
                value={hostId}
                onChange={(e) => setHostId(e.target.value)}
              />
              <Input
                label="Tracker (optional)"
                value={tracker}
                onChange={(e) => setTracker(e.target.value)}
                placeholder="Ticket tracker reference"
              />
              <Select
                label="Writeback"
                options={[
                  { value: 'no', label: 'Off' },
                  { value: 'yes', label: 'On' },
                ]}
                value={writeback ? 'yes' : 'no'}
                onChange={(e) => setWriteback(e.target.value === 'yes')}
              />
            </div>
          )}

          {step === 3 && (
            <div className={styles.form}>
              <dl className={styles.meta}>
                <dt>Project</dt>
                <dd className={styles.mono}>{projectId}</dd>
                <dt>Source</dt>
                <dd className={styles.mono}>{specSource}</dd>
                <dt>Workflow</dt>
                <dd className={styles.mono}>
                  {workflowId} v{revision || '-'}
                </dd>
                <dt>Topology</dt>
                <dd>
                  <Badge tone="accent">{reviewMode}</Badge> <Badge tone="neutral">{decomposition}</Badge>
                </dd>
                <dt>Host</dt>
                <dd className={styles.mono}>{hostId}</dd>
                <dt>Roles</dt>
                <dd className={styles.mono}>
                  {requiredRoles.map((r) => `${r}=${roles[r] ?? '-'}`).join(', ')}
                </dd>
                <dt>Writeback</dt>
                <dd>{writeback ? 'on' : 'off'}</dd>
                {dryRunValid && dryRun && (
                  <>
                    <dt>Resolved source</dt>
                    <dd className={styles.mono}>{dryRun.view.resolved_source.locator}</dd>
                    <dt>Base</dt>
                    <dd className={styles.mono}>
                      {dryRun.view.resolved_source.base_branch} @{' '}
                      {dryRun.view.resolved_source.base_sha ?? '-'}
                    </dd>
                  </>
                )}
              </dl>

              <div className={styles.actions}>
                <Button variant="default" onClick={() => void runDryRun()} loading={busy}>
                  Dry run
                </Button>
                <Button
                  variant="primary"
                  onClick={() => void start()}
                  loading={busy}
                  disabled={!dryRunValid || !dryRun?.view.ok}
                >
                  Start
                </Button>
              </div>
              {!(dryRunValid && dryRun?.view.ok) && (
                <p className={styles.muted}>Run a passing dry run before starting the flow.</p>
              )}

              {verdict && (
                <div className={styles.verdict} aria-label="Launch verdict">
                  <StatusIndicator
                    status={verdict.ok ? ('verified' as Status) : ('error' as Status)}
                    label={verdict.ok ? 'Ready to launch' : 'Not ready'}
                  />
                  {verdict.failures.length > 0 && (
                    <ul className={styles.failures}>
                      {verdict.failures.map((f) => (
                        <li key={f.code}>
                          <span className={styles.failureCode}>{f.code}</span>: {f.message}
                        </li>
                      ))}
                    </ul>
                  )}
                </div>
              )}

              {outcome?.launched && outcome.run && (
                <p className={styles.launched} role="status">
                  Launched run <span className={styles.mono}>{outcome.run.run_id}</span> in state{' '}
                  <Badge tone="green">{outcome.run.state}</Badge>.
                </p>
              )}
            </div>
          )}
        </section>
      </Card>

      <div className={styles.nav}>
        <Button variant="ghost" onClick={() => setStep((s) => Math.max(0, s - 1))} disabled={step === 0}>
          Back
        </Button>
        {step < STEPS.length - 1 && (
          <Button
            variant="primary"
            onClick={() => setStep((s) => Math.min(STEPS.length - 1, s + 1))}
            disabled={!canLeaveStep(step)}
          >
            Next
          </Button>
        )}
      </div>
    </div>
  );
}
