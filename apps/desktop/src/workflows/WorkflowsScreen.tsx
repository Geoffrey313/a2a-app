import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Badge, Button, Card, Dialog, Input, Select, StatusIndicator } from '../primitives';
import type { Status } from '../primitives';
import {
  addWorkflowVersion,
  getWorkflow,
  importWorkflow,
  listWorkflows,
  validateWorkflow,
} from '../api/workflows';
import type {
  ValidationOutcome,
  WorkflowDetail,
  WorkflowManifest,
  WorkflowSummary,
} from '../api/types';
import styles from './WorkflowsScreen.module.css';

// Parameters surfaced as editable defaults in the edit dialog.
const NUMERIC_PARAMS = ['max_plan_revisions', 'max_iterations'] as const;
const AUTO_WRITEBACK = 'outline_auto_writeback';
const BOOL_OPTIONS = [
  { value: 'true', label: 'true' },
  { value: 'false', label: 'false' },
];

// Preserve the reason text of a rejection. A Tauri command error reaches the
// frontend as a plain string, not an Error, so string rejections are kept too.
function messageOf(e: unknown, fallback: string): string {
  if (e instanceof Error && e.message) return e.message;
  if (typeof e === 'string' && e.trim() !== '') return e;
  return fallback;
}

// The edit form freezes the template it targets at the moment it opens: its id,
// base revision, source manifest and files. A later selection change cannot
// redirect the save to another template.
interface EditForm {
  targetId: string;
  baseRevision: number;
  manifest: WorkflowManifest;
  files: Record<string, string>;
  description: string;
  reviewMode: string;
  decomposition: string;
  autoWriteback: string;
  numeric: Record<string, string>;
}

function paramDefaultString(manifest: WorkflowManifest, key: string): string {
  const value = manifest.parameters?.[key]?.default;
  if (typeof value === 'string') return value;
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  return '';
}

function allowedOptions(manifest: WorkflowManifest, key: string, fallback: string[]): string[] {
  const allowed = manifest.parameters?.[key]?.allowed;
  const values = Array.isArray(allowed)
    ? allowed.filter((v): v is string => typeof v === 'string')
    : [];
  return values.length > 0 ? values : fallback;
}

function editFormFrom(detail: WorkflowDetail): EditForm {
  const manifest = detail.manifest;
  const numeric: Record<string, string> = {};
  for (const key of NUMERIC_PARAMS) {
    if (manifest.parameters?.[key]) numeric[key] = paramDefaultString(manifest, key);
  }
  return {
    targetId: detail.id,
    baseRevision: detail.revision,
    manifest,
    files: detail.files,
    description: manifest.description ?? '',
    reviewMode: manifest.parameters?.review_mode ? paramDefaultString(manifest, 'review_mode') : '',
    decomposition: manifest.parameters?.decomposition
      ? paramDefaultString(manifest, 'decomposition')
      : '',
    autoWriteback: manifest.parameters?.[AUTO_WRITEBACK]
      ? paramDefaultString(manifest, AUTO_WRITEBACK)
      : '',
    numeric,
  };
}

// Apply the edited defaults onto a copy of the frozen manifest, keeping every
// other field so a new version never drops manifest content.
function applyEdits(form: EditForm): WorkflowManifest {
  const next: WorkflowManifest = structuredClone(form.manifest);
  next.description = form.description;
  if (next.parameters?.review_mode && form.reviewMode) {
    next.parameters.review_mode.default = form.reviewMode;
  }
  if (next.parameters?.decomposition && form.decomposition) {
    next.parameters.decomposition.default = form.decomposition;
  }
  if (next.parameters?.[AUTO_WRITEBACK] && form.autoWriteback) {
    next.parameters[AUTO_WRITEBACK].default = form.autoWriteback === 'true';
  }
  for (const key of NUMERIC_PARAMS) {
    const raw = form.numeric[key];
    if (next.parameters?.[key] && raw !== undefined && raw.trim() !== '') {
      const parsed = Number(raw);
      if (Number.isFinite(parsed)) next.parameters[key].default = parsed;
    }
  }
  return next;
}

const IMPORT_PLACEHOLDER = '{\n  "protocol.md": "# Protocol",\n  "implementer.md": "# Implementer"\n}';

export function WorkflowsScreen() {
  const [workflows, setWorkflows] = useState<WorkflowSummary[]>([]);
  const [detail, setDetail] = useState<WorkflowDetail | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);

  const [importOpen, setImportOpen] = useState(false);
  const [importYaml, setImportYaml] = useState('');
  const [importFiles, setImportFiles] = useState(IMPORT_PLACEHOLDER);
  const [importError, setImportError] = useState<string | null>(null);
  const [importing, setImporting] = useState(false);

  const [editOpen, setEditOpen] = useState(false);
  const [editForm, setEditForm] = useState<EditForm | null>(null);
  const [editError, setEditError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  const [openFile, setOpenFile] = useState<string | null>(null);
  const [validation, setValidation] = useState<ValidationOutcome | null>(null);

  // Incremented each time the inspector is pointed at a template, by a selection
  // or by an import. A detail load applies only if no newer change happened
  // since it started, so a slow response cannot replace what is now shown.
  const detailGeneration = useRef(0);

  const selectWorkflow = useCallback(async (id: string) => {
    const generation = ++detailGeneration.current;
    setValidation(null);
    setActionError(null);
    try {
      const loaded = await getWorkflow(id);
      if (generation !== detailGeneration.current) return;
      setDetail(loaded);
    } catch (e) {
      if (generation !== detailGeneration.current) return;
      setActionError(messageOf(e, 'failed to load the workflow'));
    }
  }, []);

  useEffect(() => {
    let active = true;
    (async () => {
      try {
        const list = await listWorkflows();
        if (!active) return;
        setWorkflows(list);
        if (list.length > 0) await selectWorkflow(list[0].id);
      } catch (e) {
        if (active) setLoadError(messageOf(e, 'failed to load workflows'));
      } finally {
        if (active) setLoading(false);
      }
    })();
    return () => {
      active = false;
    };
  }, [selectWorkflow]);

  const refreshList = useCallback(async () => {
    setWorkflows(await listWorkflows());
  }, []);

  const runImport = useCallback(async () => {
    setImportError(null);
    let files: Record<string, string>;
    try {
      files = JSON.parse(importFiles) as Record<string, string>;
    } catch {
      setImportError('Files must be a JSON object mapping file name to content.');
      return;
    }
    setImporting(true);
    try {
      const created = await importWorkflow({ manifest_yaml: importYaml, files });
      detailGeneration.current += 1;
      await refreshList();
      setDetail(created);
      setImportOpen(false);
      setImportYaml('');
      setImportFiles(IMPORT_PLACEHOLDER);
    } catch (e) {
      setImportError(messageOf(e, 'failed to import the workflow'));
    } finally {
      setImporting(false);
    }
  }, [importYaml, importFiles, refreshList]);

  const openEdit = useCallback(() => {
    if (!detail) return;
    setEditForm(editFormFrom(detail));
    setEditError(null);
    setEditOpen(true);
  }, [detail]);

  const saveEdit = useCallback(async () => {
    if (!editForm) return;
    setSaving(true);
    setEditError(null);
    try {
      const manifest = applyEdits(editForm);
      const updated = await addWorkflowVersion(editForm.targetId, {
        base_revision: editForm.baseRevision,
        manifest,
        files: editForm.files,
      });
      // Reflect the new version only when the edited template is still shown.
      setDetail((cur) => (cur && cur.id === updated.id ? updated : cur));
      setEditOpen(false);
      setValidation(null);
      await refreshList();
    } catch (e) {
      setEditError(messageOf(e, 'failed to save a new version'));
    } finally {
      setSaving(false);
    }
  }, [editForm, refreshList]);

  const runValidate = useCallback(async () => {
    if (!detail) return;
    setActionError(null);
    try {
      setValidation(await validateWorkflow(detail.id, { manifest: detail.manifest, files: detail.files }));
    } catch (e) {
      setActionError(messageOf(e, 'failed to validate the workflow'));
    }
  }, [detail]);

  const reviewModeOptions = useMemo(
    () =>
      editForm
        ? allowedOptions(editForm.manifest, 'review_mode', ['single', 'multi']).map((v) => ({
            value: v,
            label: v,
          }))
        : [],
    [editForm],
  );
  const decompositionOptions = useMemo(
    () =>
      editForm
        ? allowedOptions(editForm.manifest, 'decomposition', ['us', 'tickets']).map((v) => ({
            value: v,
            label: v,
          }))
        : [],
    [editForm],
  );

  if (loadError) {
    return (
      <div className={styles.screen}>
        <p role="alert" className={styles.error}>
          {loadError}
        </p>
      </div>
    );
  }

  return (
    <div className={styles.screen}>
      <div className={styles.header}>
        <h2 className={styles.heading}>Workflows</h2>
        <Button variant="primary" onClick={() => setImportOpen(true)}>
          Import workflow
        </Button>
      </div>
      {actionError && (
        <p role="alert" className={styles.error}>
          {actionError}
        </p>
      )}

      <div className={styles.layout}>
        <section aria-label="Workflow templates" className={styles.list}>
          {!loading && workflows.length === 0 && (
            <p className={styles.muted}>No workflow templates yet. Import one to get started.</p>
          )}
          {workflows.map((w) => (
            <div
              key={w.id}
              className={detail?.id === w.id ? styles.selected : undefined}
              aria-current={detail?.id === w.id ? 'true' : undefined}
            >
              <Card
                interactive
                onActivate={() => void selectWorkflow(w.id)}
                aria-label={`Select ${w.name}`}
                disabled={loading}
              >
                <div className={styles.cardHead}>
                  <h3 className={styles.cardTitle}>{w.name}</h3>
                  <Badge tone="neutral">v{w.revision}</Badge>
                </div>
                <Pipeline stages={w.pipeline} />
                <p className={styles.muted}>
                  {w.review_mode} · {w.decomposition} · {w.roles.join(', ')}
                </p>
              </Card>
            </div>
          ))}
        </section>

        <section aria-label="Workflow detail" className={styles.inspector}>
          {detail ? (
            <>
              <div className={styles.cardHead}>
                <h3 className={styles.cardTitle}>{detail.manifest.name}</h3>
                <Badge tone="violet">v{detail.revision}</Badge>
              </div>
              {detail.manifest.description && (
                <p className={styles.muted}>{detail.manifest.description}</p>
              )}
              <Pipeline stages={detail.pipeline} />

              <dl className={styles.meta}>
                <Meta label="Review mode" value={detail.review_mode} />
                <Meta label="Decomposition" value={detail.decomposition} />
                <Meta label="Roles" value={detail.roles.join(', ')} />
                <Meta label="Max plan revisions" value={paramDefaultString(detail.manifest, 'max_plan_revisions') || '—'} />
                <Meta label="Max iterations" value={paramDefaultString(detail.manifest, 'max_iterations') || '—'} />
                <Meta label="Auto-writeback" value={paramDefaultString(detail.manifest, 'outline_auto_writeback') || '—'} />
              </dl>

              <h4 className={styles.subheading}>Protocol files</h4>
              <ul className={styles.files}>
                {Object.keys(detail.files).map((name) => (
                  <li key={name}>
                    <button type="button" className={styles.fileButton} onClick={() => setOpenFile(name)}>
                      {name}
                    </button>
                  </li>
                ))}
              </ul>

              <h4 className={styles.subheading}>Manifest (YAML)</h4>
              <pre className={styles.yaml} aria-label="Manifest YAML">
                {detail.manifest_yaml}
              </pre>

              <h4 className={styles.subheading}>Versions</h4>
              <ul className={styles.versions}>
                {detail.versions.map((v) => (
                  <li key={v.revision}>
                    <span className={styles.mono}>v{v.revision}</span> · {v.manifest_sha256.slice(0, 12)}
                  </li>
                ))}
              </ul>

              {validation && (
                <div className={styles.validation}>
                  <StatusIndicator
                    status={validation.valid ? ('verified' as Status) : ('error' as Status)}
                    label={validation.valid ? 'Valid' : 'Invalid'}
                  />
                  {validation.message && <span className={styles.muted}>{validation.message}</span>}
                </div>
              )}

              <div className={styles.actions}>
                <Button variant="primary" onClick={openEdit}>
                  Edit defaults
                </Button>
                <Button variant="default" onClick={() => void runValidate()}>
                  Validate
                </Button>
              </div>
            </>
          ) : (
            <p className={styles.muted}>{loading ? 'Loading…' : 'Select a workflow to inspect it.'}</p>
          )}
        </section>
      </div>

      <Dialog
        open={importOpen}
        onClose={() => setImportOpen(false)}
        title="Import workflow"
        confirm={{ label: 'Import', onConfirm: () => void runImport() }}
        loading={importing}
      >
        <div className={styles.form}>
          {importError && (
            <p role="alert" className={styles.error}>
              {importError}
            </p>
          )}
          <label className={styles.label} htmlFor="import-yaml">
            Manifest (workflow.yaml)
          </label>
          <textarea
            id="import-yaml"
            className={styles.textarea}
            rows={10}
            value={importYaml}
            onChange={(e) => setImportYaml(e.target.value)}
          />
          <label className={styles.label} htmlFor="import-files">
            Protocol files (JSON: name to content)
          </label>
          <textarea
            id="import-files"
            className={styles.textarea}
            rows={6}
            value={importFiles}
            onChange={(e) => setImportFiles(e.target.value)}
          />
        </div>
      </Dialog>

      <Dialog
        open={editOpen}
        onClose={() => setEditOpen(false)}
        title="Edit defaults: saves a new version"
        confirm={{ label: 'Save new version', onConfirm: () => void saveEdit() }}
        loading={saving}
      >
        <div className={styles.form}>
          {editError && (
            <p role="alert" className={styles.error}>
              {editError}
            </p>
          )}
          {editForm && (
            <>
              <Input
                label="Description"
                value={editForm.description}
                onChange={(e) => setEditForm({ ...editForm, description: e.target.value })}
              />
              {editForm.reviewMode !== '' && (
                <Select
                  label="Review mode"
                  options={reviewModeOptions}
                  value={editForm.reviewMode}
                  onChange={(e) => setEditForm({ ...editForm, reviewMode: e.target.value })}
                />
              )}
              {editForm.decomposition !== '' && (
                <Select
                  label="Decomposition"
                  options={decompositionOptions}
                  value={editForm.decomposition}
                  onChange={(e) => setEditForm({ ...editForm, decomposition: e.target.value })}
                />
              )}
              {editForm.autoWriteback !== '' && (
                <Select
                  label="Auto-writeback"
                  options={BOOL_OPTIONS}
                  value={editForm.autoWriteback}
                  onChange={(e) => setEditForm({ ...editForm, autoWriteback: e.target.value })}
                />
              )}
              {NUMERIC_PARAMS.filter((k) => k in editForm.numeric).map((key) => (
                <Input
                  key={key}
                  label={key}
                  type="number"
                  value={editForm.numeric[key]}
                  onChange={(e) =>
                    setEditForm({
                      ...editForm,
                      numeric: { ...editForm.numeric, [key]: e.target.value },
                    })
                  }
                />
              ))}
            </>
          )}
        </div>
      </Dialog>

      <Dialog
        open={openFile !== null}
        onClose={() => setOpenFile(null)}
        title={openFile ?? ''}
      >
        <pre className={styles.yaml} aria-label="File content">
          {openFile && detail ? detail.files[openFile] : ''}
        </pre>
      </Dialog>
    </div>
  );
}

function Pipeline({ stages }: { stages: { label: string; review: boolean }[] }) {
  return (
    <div className={styles.pipeline} aria-label="Pipeline">
      {stages.map((stage, i) => (
        <span key={stage.label} className={styles.stageWrap}>
          <span className={stage.review ? styles.stageReview : styles.stage}>{stage.label}</span>
          {i < stages.length - 1 && <span className={styles.arrow} aria-hidden="true">→</span>}
        </span>
      ))}
    </div>
  );
}

function Meta({ label, value }: { label: string; value: string }) {
  return (
    <div className={styles.metaRow}>
      <dt className={styles.metaLabel}>{label}</dt>
      <dd className={styles.metaValue}>{value}</dd>
    </div>
  );
}
