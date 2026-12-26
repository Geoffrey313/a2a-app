// The Projects screen: list projects, create or import one, edit it and
// configure its provider associations, validate it, hand a validated launch
// intent to the New Flow entry, and manage its worktrees.
//
// This component is presentational: it holds only local UI state (selection and
// dialog forms) and calls the injected operations. The app renders it with
// operations backed by the Tauri IPC gateway; Storybook and tests render the
// same component with in-memory operations. That shared mount is why the
// browser recipe verifies the delivered screen, not a separate preview.

import { useEffect, useId, useRef, useState } from 'react';
import {
  Badge,
  Button,
  Card,
  DataTable,
  Dialog,
  Input,
  Select,
  StatusIndicator,
  type DataTableColumn,
  type SelectOption,
  type Status,
} from '../primitives';
import styles from './ProjectsView.module.css';
import type {
  LaunchIntent,
  OwnerKind,
  Project,
  ProjectInput,
  ProjectPatch,
  ProviderBinding,
  ProviderKind,
  Worktree,
  WorktreeInput,
  WorktreeOwner,
} from './types';

export interface ProjectsViewProps {
  projects: Project[];
  error?: string | null;
  busy?: boolean;
  onCreate: (input: ProjectInput) => Promise<unknown>;
  onImport: (input: ProjectInput) => Promise<unknown>;
  onUpdate: (id: string, patch: ProjectPatch) => Promise<unknown>;
  onValidate: (id: string) => Promise<void>;
  onLaunch: (id: string) => Promise<LaunchIntent>;
  onAddWorktree: (id: string, input: WorktreeInput) => Promise<unknown>;
  onRemoveWorktree: (id: string, name: string, owner: WorktreeOwner) => Promise<unknown>;
  onDelete: (id: string) => Promise<unknown>;
  /** Relay a validated launch intent to the New Flow entry. */
  onLaunchIntent?: (intent: LaunchIntent) => void;
  /** Pre-selects a project, so a story or test can render the inspector. */
  initialSelectedId?: string | null;
}

type FormMode = 'create' | 'import' | 'edit';

interface ProjectForm {
  mode: FormMode;
  projectId?: string;
  name: string;
  repository: string;
  baseBranch: string;
  allowedProviders: string[];
  bindings: ProviderBinding[];
  /** The repository and base branch are immutable while worktrees reference them. */
  lockRepo: boolean;
}

interface WorktreeForm {
  projectId: string;
  name: string;
  ownerKind: OwnerKind;
  ownerId: string;
}

const PROVIDER_KINDS: Array<SelectOption & { value: ProviderKind }> = [
  { value: 'git', label: 'Git' },
  { value: 'specs', label: 'Specs' },
  { value: 'tracker', label: 'Tracker' },
  { value: 'model', label: 'Model' },
];

// The worktree lifecycle drives a semantic status: an active checkout is
// active, an in-flight create or remove is waiting, no worktree is idle.
function projectStatus(project: Project): Status {
  if (project.worktrees.some((w) => w.status === 'active')) {
    return 'active';
  }
  if (project.worktrees.length > 0) {
    return 'waiting';
  }
  return 'idle';
}

export function ProjectsView({
  projects,
  error,
  busy = false,
  onCreate,
  onImport,
  onUpdate,
  onValidate,
  onLaunch,
  onAddWorktree,
  onRemoveWorktree,
  onDelete,
  onLaunchIntent,
  initialSelectedId = null,
}: ProjectsViewProps) {
  const [selectedId, setSelectedId] = useState<string | null>(initialSelectedId);
  const [form, setForm] = useState<ProjectForm | null>(null);
  const [providerDraft, setProviderDraft] = useState('');
  const [worktreeForm, setWorktreeForm] = useState<WorktreeForm | null>(null);
  // A status notice about one project. It is shown only while that project is
  // still listed, so a validate or launch response that arrives after the
  // project was deleted cannot report on a project that no longer exists.
  const [notice, setNotice] = useState<{ text: string; projectId: string } | null>(null);
  const statusId = useId();

  const selected = projects.find((p) => p.id === selectedId) ?? null;
  const shownNotice =
    notice && projects.some((p) => p.id === notice.projectId) ? notice.text : '';

  const columns: Array<DataTableColumn<Project>> = [
    {
      key: 'name',
      header: 'Project',
      render: (p) => (
        <span className={styles.cellPrimary}>
          <strong>{p.name}</strong>
          <span className={styles.mono}>{p.repository}</span>
        </span>
      ),
    },
    {
      key: 'base_branch',
      header: 'Base branch',
      render: (p) => <span className={styles.mono}>{p.base_branch}</span>,
    },
    {
      key: 'worktrees',
      header: 'Worktrees',
      render: (p) => <Badge tone="neutral">{String(p.worktrees.length)}</Badge>,
    },
    {
      key: 'state',
      header: 'State',
      render: (p) => <StatusIndicator status={projectStatus(p)} label={projectStatus(p)} />,
    },
  ];

  const openForm = (mode: 'create' | 'import') => {
    setNotice(null);
    setProviderDraft('');
    setForm({
      mode,
      name: '',
      repository: '',
      baseBranch: '',
      allowedProviders: [],
      bindings: [],
      lockRepo: false,
    });
  };

  const openEdit = (project: Project) => {
    setNotice(null);
    setProviderDraft('');
    setForm({
      mode: 'edit',
      projectId: project.id,
      name: project.name,
      repository: project.repository,
      baseBranch: project.base_branch,
      allowedProviders: [...project.scope.allowed_providers],
      bindings: project.bindings.map((b) => ({ ...b })),
      lockRepo: project.worktrees.length > 0,
    });
  };

  const addProvider = () => {
    if (!form) {
      return;
    }
    const id = providerDraft.trim();
    if (id === '' || form.allowedProviders.includes(id)) {
      return;
    }
    setForm({ ...form, allowedProviders: [...form.allowedProviders, id] });
    setProviderDraft('');
  };

  const removeProvider = (id: string) => {
    if (!form) {
      return;
    }
    setForm({ ...form, allowedProviders: form.allowedProviders.filter((p) => p !== id) });
  };

  const addBinding = () => {
    if (!form) {
      return;
    }
    setForm({ ...form, bindings: [...form.bindings, { provider_id: '', kind: 'git' }] });
  };

  const updateBinding = (index: number, patch: Partial<ProviderBinding>) => {
    if (!form) {
      return;
    }
    const bindings = form.bindings.map((b, i) => (i === index ? { ...b, ...patch } : b));
    setForm({ ...form, bindings });
  };

  const removeBinding = (index: number) => {
    if (!form) {
      return;
    }
    setForm({ ...form, bindings: form.bindings.filter((_, i) => i !== index) });
  };

  const submitForm = async () => {
    if (!form) {
      return;
    }
    const scope = { allowed_providers: form.allowedProviders };
    // Drop blank binding rows the user added but did not fill.
    const bindings = form.bindings.filter((b) => b.provider_id.trim() !== '');
    try {
      if (form.mode === 'edit' && form.projectId) {
        const patch: ProjectPatch = { name: form.name, scope, bindings };
        if (!form.lockRepo) {
          patch.repository = form.repository;
          patch.base_branch = form.baseBranch;
        }
        await onUpdate(form.projectId, patch);
      } else {
        const input: ProjectInput = {
          name: form.name,
          repository: form.repository,
          base_branch: form.baseBranch,
          scope,
          bindings,
        };
        await (form.mode === 'create' ? onCreate(input) : onImport(input));
      }
      setForm(null);
    } catch {
      // The failure surfaces through the `error` prop (including a server-side
      // out-of-scope binding refusal); keep the dialog open so the entered
      // values are preserved and can be corrected.
    }
  };

  // Validate and launch actions report their outcome only if no newer one was
  // started meanwhile, so a slow response for one project cannot replace the
  // notice or the New Flow entry of a project launched after it.
  const latestAction = useRef(0);
  // Leaving the view supersedes any action still pending in it.
  useEffect(() => {
    const actions = latestAction;
    return () => {
      actions.current += 1;
    };
  }, []);

  const validate = async (id: string) => {
    const action = ++latestAction.current;
    try {
      await onValidate(id);
      if (action !== latestAction.current) return;
      setNotice({ text: 'Project validated.', projectId: id });
    } catch {
      if (action !== latestAction.current) return;
      setNotice(null);
    }
  };

  const validateAndLaunch = async (id: string) => {
    const action = ++latestAction.current;
    try {
      await onValidate(id);
      const intent = await onLaunch(id);
      if (action !== latestAction.current) return;
      onLaunchIntent?.(intent);
      setNotice({ text: `Launch ready for ${intent.base_branch}.`, projectId: id });
    } catch {
      if (action !== latestAction.current) return;
      setNotice(null);
    }
  };

  const submitWorktree = async () => {
    if (!worktreeForm) {
      return;
    }
    const input: WorktreeInput = {
      name: worktreeForm.name,
      owner: { kind: worktreeForm.ownerKind, id: worktreeForm.ownerId },
    };
    try {
      await onAddWorktree(worktreeForm.projectId, input);
      setWorktreeForm(null);
    } catch {
      // Keep the dialog open; the failure is shown through the error region.
    }
  };

  const removeWorktree = (project: Project, worktree: Worktree) =>
    onRemoveWorktree(project.id, worktree.name, worktree.owner).catch(() => undefined);

  const formTitle =
    form?.mode === 'import'
      ? 'Import repository'
      : form?.mode === 'edit'
        ? 'Edit project'
        : 'New project';
  const formConfirm =
    form?.mode === 'import' ? 'Import' : form?.mode === 'edit' ? 'Save' : 'Create';

  return (
    <section className={styles.view} aria-label="Projects">
      <div className={styles.header}>
        <div>
          <h1 className={styles.heading}>Projects</h1>
          <p className={styles.subtitle}>
            Bind a Git repository and base branch, configure provider associations, then manage
            isolated worktrees per flow or ticket.
          </p>
        </div>
        <div className={styles.actions}>
          <Button variant="primary" onClick={() => openForm('create')}>
            New project
          </Button>
          <Button onClick={() => openForm('import')}>Import repository</Button>
        </div>
      </div>

      {error ? (
        <p role="alert">{error}</p>
      ) : (
        <p role="status" id={statusId}>
          {shownNotice}
        </p>
      )}

      <div className={selected ? styles.layout : `${styles.layout} ${styles.single}`}>
        <Card>
          <DataTable
            caption="Projects"
            columns={columns}
            rows={projects}
            getRowId={(p) => p.id}
            loading={busy && projects.length === 0}
            emptyText="No projects yet. Create or import one to begin."
            onRowActivate={(p) => setSelectedId(p.id)}
          />
        </Card>

        {selected && (
          <Card>
            <div className={styles.inspector}>
              <div>
                <h2 className={styles.heading}>{selected.name}</h2>
                <StatusIndicator
                  status={projectStatus(selected)}
                  label={projectStatus(selected)}
                />
              </div>
              <dl className={styles.meta}>
                <dt>Repository</dt>
                <dd className={styles.mono}>{selected.repository}</dd>
                <dt>Base branch</dt>
                <dd className={styles.mono}>{selected.base_branch}</dd>
                <dt>Allowed providers</dt>
                <dd>
                  {selected.scope.allowed_providers.length > 0
                    ? selected.scope.allowed_providers.join(', ')
                    : 'None'}
                </dd>
                <dt>Bindings</dt>
                <dd>
                  {selected.bindings.length > 0
                    ? selected.bindings.map((b) => `${b.provider_id} (${b.kind})`).join(', ')
                    : 'None'}
                </dd>
              </dl>

              <div>
                <h3 className={styles.heading}>Worktrees</h3>
                {selected.worktrees.length > 0 ? (
                  <ul className={styles.worktrees}>
                    {selected.worktrees.map((w) => (
                      <li key={w.name} className={styles.worktreeRow}>
                        <span>
                          <strong>{w.name}</strong> <span className={styles.mono}>{w.base}</span>{' '}
                          <Badge tone={w.status === 'active' ? 'green' : 'amber'}>{w.status}</Badge>
                        </span>
                        <Button
                          variant="ghost"
                          onClick={() => void removeWorktree(selected, w)}
                          aria-label={`Remove worktree ${w.name}`}
                        >
                          Remove
                        </Button>
                      </li>
                    ))}
                  </ul>
                ) : (
                  <p className={styles.subtitle}>No worktrees attached.</p>
                )}
              </div>

              <div className={styles.detailActions}>
                <Button variant="primary" onClick={() => void validateAndLaunch(selected.id)}>
                  Validate and launch
                </Button>
                <Button onClick={() => void validate(selected.id)}>Validate</Button>
                <Button onClick={() => openEdit(selected)}>Edit project</Button>
                <Button
                  onClick={() =>
                    setWorktreeForm({
                      projectId: selected.id,
                      name: '',
                      ownerKind: 'flow',
                      ownerId: '',
                    })
                  }
                >
                  Add worktree
                </Button>
                <Button variant="danger" onClick={() => void onDelete(selected.id)}>
                  Delete
                </Button>
              </div>
            </div>
          </Card>
        )}
      </div>

      <Dialog
        open={form !== null}
        onClose={() => setForm(null)}
        title={formTitle}
        loading={busy}
        confirm={{ label: formConfirm, onConfirm: () => void submitForm() }}
      >
        {form && (
          <div className={styles.form}>
            <Input
              label="Name"
              value={form.name}
              onChange={(e) => setForm({ ...form, name: e.target.value })}
            />
            <Input
              label="Repository path"
              value={form.repository}
              disabled={form.lockRepo}
              onChange={(e) => setForm({ ...form, repository: e.target.value })}
            />
            <Input
              label={form.mode === 'import' ? 'Base branch (optional)' : 'Base branch'}
              placeholder={form.mode === 'import' ? 'Defaults to current branch' : undefined}
              value={form.baseBranch}
              disabled={form.lockRepo}
              onChange={(e) => setForm({ ...form, baseBranch: e.target.value })}
            />
            {form.lockRepo && (
              <p className={styles.subtitle}>
                Repository and base branch are locked while worktrees are attached.
              </p>
            )}

            <fieldset className={styles.fieldset}>
              <legend className={styles.legend}>Allowed providers</legend>
              <div className={styles.inlineRow}>
                <Input
                  aria-label="Provider id"
                  placeholder="e.g. git-local"
                  value={providerDraft}
                  onChange={(e) => setProviderDraft(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') {
                      e.preventDefault();
                      addProvider();
                    }
                  }}
                />
                <Button onClick={addProvider}>Add provider</Button>
              </div>
              {form.allowedProviders.length > 0 ? (
                <ul className={styles.chips}>
                  {form.allowedProviders.map((id) => (
                    <li key={id}>
                      <Badge tone="neutral">{id}</Badge>
                      <Button
                        variant="ghost"
                        aria-label={`Remove provider ${id}`}
                        onClick={() => removeProvider(id)}
                      >
                        ×
                      </Button>
                    </li>
                  ))}
                </ul>
              ) : (
                <p className={styles.subtitle}>No providers allowed yet.</p>
              )}
            </fieldset>

            <fieldset className={styles.fieldset}>
              <legend className={styles.legend}>Provider bindings</legend>
              {form.bindings.map((binding, index) => (
                <div key={index} className={styles.inlineRow}>
                  <Input
                    aria-label={`Binding ${index + 1} provider id`}
                    placeholder="provider id"
                    value={binding.provider_id}
                    onChange={(e) => updateBinding(index, { provider_id: e.target.value })}
                  />
                  <Select
                    aria-label={`Binding ${index + 1} kind`}
                    value={binding.kind}
                    options={PROVIDER_KINDS}
                    onChange={(e) =>
                      updateBinding(index, { kind: e.target.value as ProviderKind })
                    }
                  />
                  <Button
                    variant="ghost"
                    aria-label={`Remove binding ${index + 1}`}
                    onClick={() => removeBinding(index)}
                  >
                    Remove
                  </Button>
                </div>
              ))}
              <Button onClick={addBinding}>Add binding</Button>
            </fieldset>
          </div>
        )}
      </Dialog>

      <Dialog
        open={worktreeForm !== null}
        onClose={() => setWorktreeForm(null)}
        title="Add worktree"
        loading={busy}
        confirm={{ label: 'Add worktree', onConfirm: () => void submitWorktree() }}
      >
        {worktreeForm && (
          <div className={styles.form}>
            <Input
              label="Worktree name"
              value={worktreeForm.name}
              onChange={(e) => setWorktreeForm({ ...worktreeForm, name: e.target.value })}
            />
            <Select
              label="Owner kind"
              value={worktreeForm.ownerKind}
              options={[
                { value: 'flow', label: 'Flow' },
                { value: 'ticket', label: 'Ticket' },
              ]}
              onChange={(e) =>
                setWorktreeForm({ ...worktreeForm, ownerKind: e.target.value as OwnerKind })
              }
            />
            <Input
              label="Owner id"
              value={worktreeForm.ownerId}
              onChange={(e) => setWorktreeForm({ ...worktreeForm, ownerId: e.target.value })}
            />
          </div>
        )}
      </Dialog>
    </section>
  );
}
