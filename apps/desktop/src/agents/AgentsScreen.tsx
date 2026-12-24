import { useCallback, useEffect, useMemo, useState } from 'react';
import { Button, Card, DataTable, Dialog, Input, Select, StatusIndicator } from '../primitives';
import type { DataTableColumn, Status } from '../primitives';
import {
  createEngine,
  getRoleAssignments,
  listEngineTypes,
  listEngines,
  setRoleAssignments,
  testEngine,
  updateEngine,
} from '../api/agents';
import type {
  EngineKind,
  EngineProfileDto,
  EngineType,
  ProfileInput,
  ProfileTest,
  ProfileTestStatus,
  ReasoningEffort,
  Role,
  RoleAssignments,
} from '../api/types';
import styles from './AgentsScreen.module.css';

const ROLES: Role[] = ['implementer', 'auditor', 'a1', 'a2', 'arbitrator'];

// Map a backend status to a design-system status and a visible label. The label
// is always shown next to the color, and unavailable (neutral) stays visually
// distinct from a license error (red).
const STATUS_UI: Record<ProfileTestStatus, { status: Status; label: string }> = {
  available: { status: 'verified', label: 'Available' },
  unavailable: { status: 'offline', label: 'Unavailable' },
  missing_credential: { status: 'waiting', label: 'Missing credential' },
  license_error: { status: 'error', label: 'License error' },
};

const EFFORTS: ReasoningEffort[] = ['low', 'medium', 'high'];

interface FormState {
  name: string;
  engine: EngineKind;
  model: string;
  effort: '' | ReasoningEffort;
  secretEnv: string;
}

const EMPTY_FORM: FormState = { name: '', engine: 'claude', model: '', effort: '', secretEnv: '' };

export function AgentsScreen() {
  const [engineTypes, setEngineTypes] = useState<EngineType[]>([]);
  const [profiles, setProfiles] = useState<EngineProfileDto[]>([]);
  const [roles, setRoles] = useState<RoleAssignments>({});
  const [results, setResults] = useState<Record<string, ProfileTest>>({});
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [dialogOpen, setDialogOpen] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [form, setForm] = useState<FormState>(EMPTY_FORM);
  const [simulateLicense, setSimulateLicense] = useState(false);

  const reloadProfiles = useCallback(async () => {
    const [list, assignments] = await Promise.all([listEngines(), getRoleAssignments()]);
    setProfiles(list);
    setRoles(assignments);
  }, []);

  useEffect(() => {
    let active = true;
    (async () => {
      try {
        const [types, list, assignments] = await Promise.all([
          listEngineTypes(),
          listEngines(),
          getRoleAssignments(),
        ]);
        if (!active) return;
        setEngineTypes(types);
        setProfiles(list);
        setRoles(assignments);
      } catch (e) {
        if (active) setError(e instanceof Error ? e.message : 'failed to load agents');
      } finally {
        if (active) setLoading(false);
      }
    })();
    return () => {
      active = false;
    };
  }, []);

  const engineOptions = useMemo(
    () => engineTypes.map((t) => ({ value: t.engine, label: t.display_name })),
    [engineTypes],
  );
  const profileOptions = useMemo(
    () => [{ value: '', label: '— none —' }, ...profiles.map((p) => ({ value: p.id, label: p.name }))],
    [profiles],
  );

  const openCreate = () => {
    setEditingId(null);
    setForm(EMPTY_FORM);
    setDialogOpen(true);
  };

  const openEdit = (p: EngineProfileDto) => {
    setEditingId(p.id);
    setForm({
      name: p.name,
      engine: p.engine,
      model: p.model,
      effort: p.reasoning_effort ?? '',
      secretEnv: p.secret_env ?? '',
    });
    setDialogOpen(true);
  };

  const save = useCallback(async () => {
    const input: ProfileInput = {
      name: form.name,
      engine: form.engine,
      model: form.model,
      reasoning_effort: form.effort === '' ? undefined : form.effort,
      secret_env: form.secretEnv.trim() === '' ? undefined : form.secretEnv.trim(),
    };
    try {
      if (editingId) {
        await updateEngine(editingId, input);
      } else {
        await createEngine(input);
      }
      await reloadProfiles();
      setDialogOpen(false);
    } catch (e) {
      setError(e instanceof Error ? e.message : 'failed to save profile');
    }
  }, [editingId, form, reloadProfiles]);

  const runTest = useCallback(
    async (p: EngineProfileDto) => {
      try {
        const result = await testEngine(p.id, simulateLicense);
        setResults((prev) => ({ ...prev, [p.id]: result }));
      } catch (e) {
        setError(e instanceof Error ? e.message : 'failed to test profile');
      }
    },
    [simulateLicense],
  );

  const assignRole = useCallback(
    async (role: Role, profileId: string) => {
      const next: RoleAssignments = { ...roles };
      if (profileId === '') {
        delete next[role];
      } else {
        next[role] = profileId;
      }
      try {
        const stored = await setRoleAssignments(next);
        setRoles(stored);
      } catch (e) {
        setError(e instanceof Error ? e.message : 'failed to assign role');
      }
    },
    [roles],
  );

  const columns: Array<DataTableColumn<EngineProfileDto>> = [
    { key: 'name', header: 'Name' },
    { key: 'engine', header: 'Engine', render: (p) => p.engine },
    { key: 'model', header: 'Model' },
    {
      key: 'credential',
      header: 'Credential',
      // Only the variable name and a presence flag, never the value.
      render: (p) =>
        p.secret_env ? `${p.secret_env} · ${p.secret_present ? 'configured' : 'not set'}` : '—',
    },
    {
      key: 'status',
      header: 'Test',
      render: (p) => {
        const r = results[p.id];
        if (!r) return '—';
        const ui = STATUS_UI[r.status];
        return <StatusIndicator status={ui.status} label={ui.label} />;
      },
    },
    {
      key: 'actions',
      header: 'Actions',
      render: (p) => (
        <div className={styles.rowActions}>
          <Button variant="ghost" onClick={() => openEdit(p)}>
            Edit
          </Button>
          <Button variant="default" onClick={() => void runTest(p)}>
            Test
          </Button>
        </div>
      ),
    },
  ];

  if (error) {
    return (
      <div className={styles.screen}>
        <p role="alert" className={styles.error}>
          {error}
        </p>
      </div>
    );
  }

  return (
    <div className={styles.screen}>
      <section aria-label="Engine catalog">
        <h2 className={styles.heading}>Engine catalog</h2>
        <div className={styles.catalog}>
          {engineTypes.map((t) => (
            <Card key={t.engine} header={t.display_name} loading={loading}>
              <p className={styles.muted}>Example models (not a guaranteed list):</p>
              <ul className={styles.models}>
                {t.example_models.map((m) => (
                  <li key={m}>{m}</li>
                ))}
              </ul>
            </Card>
          ))}
        </div>
      </section>

      <section aria-label="Model profiles">
        <div className={styles.sectionHead}>
          <h2 className={styles.heading}>Model profiles</h2>
          <label className={styles.simulate}>
            <input
              type="checkbox"
              checked={simulateLicense}
              onChange={(e) => setSimulateLicense(e.target.checked)}
            />
            Simulate license error on test
          </label>
          <Button variant="primary" onClick={openCreate}>
            New profile
          </Button>
        </div>
        <DataTable
          columns={columns}
          rows={profiles}
          getRowId={(p) => p.id}
          caption="Model profiles"
          loading={loading}
          emptyText="No model profiles yet. Create one to get started."
        />
      </section>

      <section aria-label="Role assignments">
        <h2 className={styles.heading}>Role assignments</h2>
        <div className={styles.roles}>
          {ROLES.map((role) => (
            <Select
              key={role}
              label={role}
              options={profileOptions}
              value={roles[role] ?? ''}
              onChange={(e) => void assignRole(role, e.target.value)}
            />
          ))}
        </div>
      </section>

      <Dialog
        open={dialogOpen}
        onClose={() => setDialogOpen(false)}
        title={editingId ? 'Edit profile' : 'New profile'}
        confirm={{ label: 'Save', onConfirm: () => void save() }}
      >
        <div className={styles.form}>
          <Input
            label="Name"
            value={form.name}
            onChange={(e) => setForm((f) => ({ ...f, name: e.target.value }))}
          />
          <Select
            label="Engine"
            options={engineOptions}
            value={form.engine}
            onChange={(e) => setForm((f) => ({ ...f, engine: e.target.value as EngineKind }))}
          />
          <Input
            label="Model"
            value={form.model}
            onChange={(e) => setForm((f) => ({ ...f, model: e.target.value }))}
          />
          <Select
            label="Reasoning effort"
            options={[{ value: '', label: '— default —' }, ...EFFORTS.map((x) => ({ value: x, label: x }))]}
            value={form.effort}
            onChange={(e) => setForm((f) => ({ ...f, effort: e.target.value as '' | ReasoningEffort }))}
          />
          <Input
            label="Credential variable name"
            value={form.secretEnv}
            placeholder="e.g. ANTHROPIC_API_KEY"
            onChange={(e) => setForm((f) => ({ ...f, secretEnv: e.target.value }))}
          />
          <p className={styles.muted}>Only the variable name is stored. The secret value is never entered or shown here.</p>
        </div>
      </Dialog>
    </div>
  );
}
