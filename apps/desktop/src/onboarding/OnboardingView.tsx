import { useState } from 'react';
import { Check, FolderGit2 } from 'lucide-react';
import { Badge, Button, Card, Input, Select } from '../primitives';
import type { OnboardingGateway } from './gateway';
import { useOnboarding } from './useOnboarding';
import { buildOpenCommand } from './openCommand';
import type { SelectionMode, WorkspaceDraft, WorkspaceSettings } from './types';
import styles from './OnboardingView.module.css';

const STEPS = ['Workspace', 'Execution', 'Providers', 'Project', 'Review'] as const;
const SOURCES = ['Local Markdown', 'Obsidian', 'Outline', 'Notion'];
const TRACKERS = ['None', 'Local tracker', 'GitHub Issues', 'GitLab Issues', 'Linear', 'Jira'];
const IMPLEMENTERS = ['Claude Code', 'Codex', 'Qwen Code', 'Custom CLI'];
const AUDITORS = ['Codex', 'Claude Code', 'Qwen Code'];

const asOptions = (values: string[]) => values.map((value) => ({ value, label: value }));

const defaultConfigPath = (folder: string) =>
  folder.trim() ? `${folder.trim().replace(/\/+$/, '')}/.a2a/config.yaml` : '';

export interface OnboardingViewProps {
  gateway: OnboardingGateway;
}

/**
 * The guided workspace setup. Create walks the five-step wizard and publishes a
 * fresh configuration with a first project; Import previews an existing
 * installation and brings it in without destroying its data. Every file
 * operation runs against the natively selected target, never a typed path sent
 * per action; a target edited or re-selected after the fact invalidates the
 * confirmed selection, so create and import always act on what is shown.
 * Visual reference: the `#onboarding` screen of the design prototype.
 */
export function OnboardingView({ gateway }: OnboardingViewProps) {
  const onb = useOnboarding(gateway);
  const [mode, setMode] = useState<SelectionMode>('create');
  const [step, setStep] = useState(0);

  // What the last successful selection confirmed, so a later edit of the path
  // or config field is detected as a divergence from the active target.
  const [selected, setSelected] = useState<{
    mode: SelectionMode;
    path: string;
    config: string;
  } | null>(null);

  const [path, setPath] = useState('');
  const [configPath, setConfigPath] = useState('');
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

  const importBranch = mode === 'import';
  const effectiveConfig = configPath.trim() || defaultConfigPath(path);
  const selection = onb.selection;
  // The selection is current only if it matches the mode and the fields as they
  // stand now; editing the folder or config after selecting makes it stale.
  const selectionReady =
    selection !== null &&
    selected !== null &&
    selected.mode === mode &&
    selected.path === path.trim() &&
    (mode !== 'import' || selected.config === effectiveConfig);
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
    const configArg = importBranch ? effectiveConfig || undefined : undefined;
    const info = await onb.select(path.trim(), mode, configArg);
    if (info) {
      setSelected({ mode, path: path.trim(), config: effectiveConfig });
      if (importBranch && info.config_exists) {
        await onb.runPreview();
      }
    } else {
      setSelected(null);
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

  if (onb.createOutcome || onb.importOutcome) {
    const configOut = onb.createOutcome?.config_path ?? onb.importOutcome?.config_path ?? '';
    const dataOut = onb.createOutcome?.data_dir ?? onb.importOutcome?.data_dir ?? '';
    return (
      <section aria-label="Workspace setup" className="view" data-testid="onboarding">
        <Card header={<h2>Workspace ready</h2>}>
          <dl className={styles.summary}>
            <Row label="Configuration" value={configOut} mono />
            <Row label="State directory" value={dataOut} mono />
            {onb.createOutcome && (
              <Row label="First project" value={onb.createOutcome.project.name} />
            )}
            {onb.importOutcome && (
              <Row
                label="Schema"
                value={
                  onb.importOutcome.migrated
                    ? `migrated ${onb.importOutcome.from_version} → ${onb.importOutcome.to_version}`
                    : `version ${onb.importOutcome.to_version}, unchanged`
                }
              />
            )}
            {onb.importOutcome?.backup_path && (
              <Row label="Backup" value={onb.importOutcome.backup_path} mono />
            )}
          </dl>

          {onb.settings && <StoredSettings settings={onb.settings} />}

          <h3 className={styles.subhead}>Open the workspace</h3>
          <p className={styles.sub}>Start the daemon with these aligned, then point the app at it:</p>
          <pre className={styles.command} data-testid="open-command">
            {buildOpenCommand(configOut, dataOut)}
          </pre>
        </Card>
      </section>
    );
  }

  return (
    <section aria-label="Workspace setup" className="view" data-testid="onboarding">
      <header className={styles.head}>
        <h2>Set up your workspace</h2>
        <p className={styles.sub}>Create a new workspace or import an existing installation.</p>
      </header>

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
          {step === 0 && (
            <>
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

              <div className={styles.target}>
                <Input
                  label={importBranch ? 'Workspace folder' : 'Workspace folder (new)'}
                  placeholder="/home/you/workspace"
                  value={path}
                  onChange={(e) => setPath(e.target.value)}
                />
                <Button
                  variant="default"
                  onClick={selectTarget}
                  loading={onb.busy}
                  disabled={!path.trim()}
                >
                  Select folder
                </Button>
              </div>

              {importBranch && (
                <Input
                  label="Configuration file"
                  placeholder={defaultConfigPath(path) || '/home/you/workspace/.a2a/config.yaml'}
                  value={configPath}
                  onChange={(e) => setConfigPath(e.target.value)}
                />
              )}

              {selectionReady && selection && (
                <p className={styles.resolved} data-testid="selection-resolved">
                  <FolderGit2 size={13} aria-hidden /> {selection.root}
                  {selection.config_exists ? (
                    <Badge tone="amber">configuration present</Badge>
                  ) : (
                    <Badge tone="green">empty</Badge>
                  )}
                </p>
              )}
            </>
          )}

          {importBranch ? renderImport() : renderCreateStep()}

          {onb.error && (
            <p className={styles.error} role="alert">
              {onb.error}
            </p>
          )}

          {!importBranch && (
            <div className={styles.foot}>
              <Button
                variant="default"
                onClick={() => setStep((s) => Math.max(0, s - 1))}
                disabled={step === 0}
              >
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
      return (
        <p className={styles.sub}>
          Select a workspace folder that contains an A2A configuration.
        </p>
      );
    }
    if (!selection.config_exists) {
      return <p className={styles.error}>No configuration found at that path.</p>;
    }
    const preview = onb.preview;
    return (
      <div className={styles.importPanel}>
        {preview && (
          <dl className={styles.summary}>
            <Row label="Configuration" value={selection.config_path} mono />
            <Row label="State directory" value={preview.data_dir} mono />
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
                !preview.has_started_flow
                  ? 'none'
                  : preview.resume_verified
                    ? `resumes at ${preview.last_cursor ?? 0}`
                    : `observed cursor ${preview.last_cursor ?? 0}, not resumable`
              }
            />
            <Row label="Preserved sections" value={preview.preserved_sections.join(', ') || '(none)'} />
          </dl>
        )}
        {preview && onb.settings && <StoredSettings settings={onb.settings} />}
        {!preview && (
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
        <Row label="Destination" value={selection?.root ?? '(not selected)'} mono />
        <Row label="Configuration" value={selection?.config_path ?? '(not selected)'} mono />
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

function StoredSettings({ settings }: { settings: WorkspaceSettings }) {
  return (
    <div data-testid="stored-settings">
      <h3 className={styles.subhead}>Stored settings</h3>
      <dl className={styles.summary}>
        <Row label="Implementer" value={settings.implementer ?? '(default)'} />
        <Row label="Auditor" value={settings.auditor ?? '(default)'} />
        <Row label="Spec provider" value={settings.spec_provider ?? '(default)'} />
        <Row label="Tracker" value={settings.tracker ?? '(default)'} />
        <Row
          label="Execution"
          value={
            settings.execution?.kind === 'remote'
              ? `Remote · ${settings.execution.host}`
              : 'Local'
          }
        />
      </dl>
    </div>
  );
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
