import { useState } from 'react';
import { Check, FolderGit2 } from 'lucide-react';
import { Badge, Button, Card, Input, Select } from '../primitives';
import type { OnboardingGateway } from './gateway';
import { useOnboarding } from './useOnboarding';
import type { SelectionMode, WorkspaceDraft } from './types';
import styles from './OnboardingView.module.css';

const STEPS = ['Workspace', 'Execution', 'Providers', 'Project', 'Review'] as const;
const SOURCES = ['Local Markdown', 'Obsidian', 'Outline', 'Notion'];
const TRACKERS = ['None', 'Local tracker', 'GitHub Issues', 'GitLab Issues', 'Linear', 'Jira'];
const IMPLEMENTERS = ['Claude Code', 'Codex', 'Qwen Code', 'Custom CLI'];
const AUDITORS = ['Codex', 'Claude Code', 'Qwen Code'];

const asOptions = (values: string[]) => values.map((value) => ({ value, label: value }));

export interface OnboardingViewProps {
  gateway: OnboardingGateway;
}

/**
 * The guided workspace setup. Create walks the five-step wizard and publishes a
 * fresh configuration with a first project; Import previews an existing
 * installation and brings it in without destroying its data. Every file
 * operation runs against the natively selected target, never a typed path sent
 * per action. Visual reference: the `#onboarding` screen of the design
 * prototype (frontend visual reference).
 */
export function OnboardingView({ gateway }: OnboardingViewProps) {
  const onb = useOnboarding(gateway);
  const [mode, setMode] = useState<SelectionMode>('create');
  const [selectedMode, setSelectedMode] = useState<SelectionMode | null>(null);
  const [step, setStep] = useState(0);

  const [path, setPath] = useState('');
  const [name, setName] = useState('');
  const [execKind, setExecKind] = useState<'local' | 'remote'>('local');
  const [host, setHost] = useState('studio-linux');
  const [source, setSource] = useState(SOURCES[0]);
  const [tracker, setTracker] = useState(TRACKERS[0]);
  const [implementer, setImplementer] = useState(IMPLEMENTERS[0]);
  const [auditor, setAuditor] = useState(AUDITORS[0]);
  const [project, setProject] = useState('');
  const [repo, setRepo] = useState('');
  const [branch, setBranch] = useState('main');
  const [prefix, setPrefix] = useState('APP-US');

  const selection = onb.selection;
  const selectionReady = selection !== null && selectedMode === mode;
  const createTargetReady = selectionReady && selection !== null && !selection.config_exists;
  const canContinue =
    step === 0
      ? createTargetReady && name.trim().length > 0
      : step === 3
        ? project.trim().length > 0 && repo.trim().length > 0
        : true;
  const canCreate =
    createTargetReady &&
    name.trim().length > 0 &&
    project.trim().length > 0 &&
    repo.trim().length > 0;

  function chooseMode(next: SelectionMode) {
    setMode(next);
    setStep(0);
  }

  async function selectTarget() {
    const info = await onb.select(path.trim(), mode);
    if (info) {
      setSelectedMode(mode);
      if (mode === 'import' && info.config_exists) {
        await onb.runPreview();
      }
    }
  }

  function buildDraft(): WorkspaceDraft {
    return {
      name: name.trim(),
      execution: execKind === 'local' ? { kind: 'local' } : { kind: 'remote', host: host.trim() },
      spec_provider: source,
      tracker,
      implementer,
      auditor,
      first_project: {
        name: project.trim(),
        repository: repo.trim(),
        base_branch: branch.trim(),
        story_prefix: prefix.trim() || null,
      },
    };
  }

  // A created or imported workspace shows a terminal confirmation.
  if (onb.createOutcome || onb.importOutcome) {
    return (
      <section aria-label="Workspace setup" className="view" data-testid="onboarding">
        <Card header={<h2>Workspace ready</h2>}>
          {onb.createOutcome && (
            <dl className={styles.summary}>
              <Row label="Configuration" value={onb.createOutcome.config_path} mono />
              <Row label="State directory" value={onb.createOutcome.data_dir} mono />
              <Row label="First project" value={onb.createOutcome.project.name} />
            </dl>
          )}
          {onb.importOutcome && (
            <dl className={styles.summary}>
              <Row
                label="Schema"
                value={
                  onb.importOutcome.migrated
                    ? `migrated ${onb.importOutcome.from_version} → ${onb.importOutcome.to_version}`
                    : `version ${onb.importOutcome.to_version}, unchanged`
                }
              />
              {onb.importOutcome.backup_path && (
                <Row label="Backup" value={onb.importOutcome.backup_path} mono />
              )}
              <Row label="State directory" value={onb.importOutcome.data_dir} mono />
            </dl>
          )}
          <p className={styles.noticeGreen}>
            <Check size={14} aria-hidden /> Open the workspace from the daemon to start working.
          </p>
        </Card>
      </section>
    );
  }

  const importBranch = mode === 'import';

  return (
    <section aria-label="Workspace setup" className="view" data-testid="onboarding">
      <header className={styles.head}>
        <h2>Set up your workspace</h2>
        <p className={styles.sub}>Create a new workspace or import an existing installation.</p>
      </header>

      <div className={styles.modes} role="group" aria-label="Setup mode">
        <ModeOption
          active={mode === 'create'}
          title="Create workspace"
          detail="Start with your own local configuration."
          onSelect={() => chooseMode('create')}
        />
        <ModeOption
          active={mode === 'import'}
          title="Import existing A2A"
          detail="Preview a config.yaml and preserve existing runs."
          onSelect={() => chooseMode('import')}
        />
      </div>

      {!importBranch && (
        <ol className={styles.steps} aria-label="Setup steps">
          {STEPS.map((label, index) => (
            <li
              key={label}
              className={styles.step}
              aria-current={index === step ? 'step' : undefined}
              data-active={index === step || undefined}
              data-done={index < step || undefined}
            >
              <span className={styles.stepIndex}>{index + 1}</span>
              {label}
            </li>
          ))}
        </ol>
      )}

      <Card>
        <div className={styles.body}>
          <div className={styles.target}>
            <Input
              label={importBranch ? 'Workspace folder' : 'Workspace folder (new)'}
              placeholder="/home/you/workspace"
              value={path}
              onChange={(e) => setPath(e.target.value)}
            />
            <Button variant="default" onClick={selectTarget} loading={onb.busy} disabled={!path.trim()}>
              Select folder
            </Button>
          </div>
          {selectionReady && selection && (
            <p className={styles.resolved}>
              <FolderGit2 size={13} aria-hidden /> {selection.root}
              {selection.config_exists ? (
                <Badge tone="amber">configuration present</Badge>
              ) : (
                <Badge tone="green">empty</Badge>
              )}
            </p>
          )}

          {importBranch ? renderImport() : renderCreateStep()}

          {onb.error && (
            <p className={styles.error} role="alert">
              {onb.error}
            </p>
          )}

          {!importBranch && (
            <div className={styles.foot}>
              <Button variant="default" onClick={() => setStep((s) => Math.max(0, s - 1))} disabled={step === 0}>
                Back
              </Button>
              {step < STEPS.length - 1 ? (
                <Button variant="primary" onClick={() => setStep((s) => s + 1)} disabled={!canContinue}>
                  Continue
                </Button>
              ) : (
                <Button
                  variant="primary"
                  onClick={() => void onb.runCreate(buildDraft())}
                  loading={onb.busy}
                  disabled={!canCreate}
                >
                  Create workspace
                </Button>
              )}
            </div>
          )}
        </div>
      </Card>
    </section>
  );

  function renderImport() {
    if (!selectionReady || !selection) {
      return <p className={styles.sub}>Select a workspace folder that contains an A2A configuration.</p>;
    }
    if (!selection.config_exists) {
      return <p className={styles.error}>No configuration found in this folder.</p>;
    }
    const preview = onb.preview;
    return (
      <div className={styles.importPanel}>
        {preview ? (
          <dl className={styles.summary}>
            <Row
              label="Schema"
              value={
                preview.migration_needed
                  ? `version ${preview.version} (migrates on import)`
                  : `version ${preview.version}`
              }
            />
            <Row label="Projects" value={String(preview.projects_count)} />
            <Row
              label="Started flow"
              value={
                preview.has_started_flow
                  ? `yes, resumes at ${preview.last_cursor ?? 0}`
                  : 'none'
              }
            />
            <Row label="Preserved sections" value={preview.preserved_sections.join(', ') || '(none)'} />
          </dl>
        ) : (
          <Button variant="default" onClick={() => void onb.runPreview()} loading={onb.busy}>
            Preview installation
          </Button>
        )}
        {preview && (
          <Button variant="primary" onClick={() => void onb.runImport()} loading={onb.busy}>
            Import workspace
          </Button>
        )}
      </div>
    );
  }

  function renderCreateStep() {
    if (step === 0) {
      return (
        <div className={styles.fields}>
          <Input label="Workspace name" value={name} onChange={(e) => setName(e.target.value)} />
          {selectionReady && selection?.config_exists && (
            <p className={styles.error}>
              A configuration already exists here. Switch to Import to preserve it.
            </p>
          )}
        </div>
      );
    }
    if (step === 1) {
      return (
        <div className={styles.fields}>
          <div className={styles.modes} role="group" aria-label="Execution environment">
            <ModeOption
              active={execKind === 'local'}
              title="Local machine"
              detail="Run with the local daemon and configured CLI agents."
              onSelect={() => setExecKind('local')}
            />
            <ModeOption
              active={execKind === 'remote'}
              title="Remote host"
              detail="Connect to a configured Linux daemon or Herdr Core."
              onSelect={() => setExecKind('remote')}
            />
          </div>
          {execKind === 'remote' ? (
            <Input label="Host name" value={host} onChange={(e) => setHost(e.target.value)} />
          ) : (
            <p className={styles.noticeGreen}>
              <Check size={14} aria-hidden /> Local mode does not require an A2A cloud account.
            </p>
          )}
        </div>
      );
    }
    if (step === 2) {
      return (
        <div className={styles.fields}>
          <Select label="Specification provider" options={asOptions(SOURCES)} value={source} onChange={(e) => setSource(e.target.value)} />
          <Select label="Tracker" options={asOptions(TRACKERS)} value={tracker} onChange={(e) => setTracker(e.target.value)} />
          <Select label="Implementer" options={asOptions(IMPLEMENTERS)} value={implementer} onChange={(e) => setImplementer(e.target.value)} />
          <Select label="Auditor" options={asOptions(AUDITORS)} value={auditor} onChange={(e) => setAuditor(e.target.value)} />
        </div>
      );
    }
    if (step === 3) {
      return (
        <div className={styles.fields}>
          <Input label="Project name" value={project} onChange={(e) => setProject(e.target.value)} />
          <Input label="Repository path" placeholder="under the workspace folder" value={repo} onChange={(e) => setRepo(e.target.value)} />
          <Input label="Base branch" value={branch} onChange={(e) => setBranch(e.target.value)} />
          <Input label="Story ID prefix" value={prefix} onChange={(e) => setPrefix(e.target.value)} />
        </div>
      );
    }
    return (
      <dl className={styles.summary}>
        <Row label="Workspace" value={name || '(unnamed)'} />
        <Row label="Execution" value={execKind === 'local' ? 'Local' : `Remote · ${host}`} />
        <Row label="Spec provider" value={source} />
        <Row label="Tracker" value={tracker} />
        <Row label="Implementer" value={implementer} />
        <Row label="Auditor" value={auditor} />
        <Row label="Project" value={project || '(unnamed)'} />
        <Row label="Repository" value={repo || '(none)'} mono />
        <Row label="Base branch" value={branch} />
      </dl>
    );
  }
}

function Row({ label, value, mono }: { label: string; value: string; mono?: boolean }) {
  return (
    <div className={styles.row}>
      <dt>{label}</dt>
      <dd className={mono ? styles.mono : undefined}>{value}</dd>
    </div>
  );
}

function ModeOption({
  active,
  title,
  detail,
  onSelect,
}: {
  active: boolean;
  title: string;
  detail: string;
  onSelect: () => void;
}) {
  return (
    <button
      type="button"
      className={styles.option}
      data-active={active || undefined}
      aria-pressed={active}
      onClick={onSelect}
    >
      <span className={styles.optionTitle}>{title}</span>
      <span className={styles.optionDetail}>{detail}</span>
    </button>
  );
}
