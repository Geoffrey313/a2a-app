import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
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
  // A load failure replaces the screen; action failures do not.
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [formError, setFormError] = useState<string | null>(null);
  const [dialogOpen, setDialogOpen] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [form, setForm] = useState<FormState>(EMPTY_FORM);
  const [simulateLicense, setSimulateLicense] = useState(false);

  // Optimistic, cumulative copy of the role map: the base every change builds
  // on, so two quick selections never overwrite one another.
  const assignmentsRef = useRef<RoleAssignments>({});
  // Role writes run one after another; only the last one's echo is applied.
  const assignChainRef = useRef<Promise<void>>(Promise.resolve());
  const assignSeqRef = useRef(0);
  // Per-profile generation: a test response is dropped if the profile was
  // edited while the test was in flight.
  const testGenRef = useRef<Record<string, number>>({});

  const applyRoles = useCallback((assignments: RoleAssignments) => {
    assignmentsRef.current = assignments;
    setRoles(assignments);
  }, []);

  // Reloads only the profile list. Role assignments are owned by the optimistic
  // ref and the write queue, so a reload must never overwrite a pending change.
  const reloadProfiles = useCallback(async () => {
    setProfiles(await listEngines());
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
        applyRoles(assignments);
      } catch (e) {
        if (active) setLoadError(e instanceof Error ? e.message : 'failed to load agents');
      } finally {
        if (active) setLoading(false);
      }
    })();
    return () => {
      active = false;
    };
  }, [applyRoles]);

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
    setFormError(null);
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
    setFormError(null);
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
    setFormError(null);
    const editId = editingId;
    let saved: EngineProfileDto;
    try {
      saved = editId ? await updateEngine(editId, input) : await createEngine(input);
    } catch (e) {
      // The mutation itself failed: keep the dialog and fields for a retry.
      setFormError(e instanceof Error ? e.message : 'failed to save profile');
      return;
    }
    // The mutation succeeded. Apply its returned profile locally and close the
    // dialog so a later reload failure can never resend the same mutation.
    if (editId) {
      // The profile changed, so any earlier test result no longer describes it.
      testGenRef.current[editId] = (testGenRef.current[editId] ?? 0) + 1;
      setResults((prev) => {
        const next = { ...prev };
        delete next[editId];
        return next;
      });
      setProfiles((prev) => prev.map((p) => (p.id === editId ? saved : p)));
    } else {
      setProfiles((prev) => [...prev, saved]);
    }
    setDialogOpen(false);
    // Best-effort resync with the server; a reload failure does not undo the
    // saved profile and must not reopen the editor.
    try {
      await reloadProfiles();
    } catch (e) {
      const detail = e instanceof Error ? e.message : 'unknown error';
      setActionError(`The profile was saved, but refreshing the list failed: ${detail}`);
    }
  }, [editingId, form, reloadProfiles]);

  const runTest = useCallback(
    async (p: EngineProfileDto) => {
      const gen = testGenRef.current[p.id] ?? 0;
      setActionError(null);
      try {
        const result = await testEngine(p.id, simulateLicense);
        // Drop the response if the profile was edited while the test ran.
        if ((testGenRef.current[p.id] ?? 0) !== gen) return;
        setResults((prev) => ({ ...prev, [p.id]: result }));
      } catch (e) {
        setActionError(e instanceof Error ? e.message : 'failed to test profile');
      }
    },
    [simulateLicense],
  );

  const assignRole = useCallback(
    (role: Role, profileId: string) => {
      const next: RoleAssignments = { ...assignmentsRef.current };
      if (profileId === '') {
        delete next[role];
      } else {
        next[role] = profileId;
      }
      // Apply optimistically and make this the base for any concurrent change.
      assignmentsRef.current = next;
      setRoles(next);
      setActionError(null);
      const seq = (assignSeqRef.current += 1);
      assignChainRef.current = assignChainRef.current
        .catch(() => undefined)
        .then(async () => {
          // Only the most recent write reconciles the view; an earlier write's
          // outcome is superseded and must not move a later optimistic change.
          try {
            const stored = await setRoleAssignments({ ...next });
            if (seq === assignSeqRef.current) {
              applyRoles(stored);
            }
          } catch (e) {
            if (seq === assignSeqRef.current) {
              setActionError(e instanceof Error ? e.message : 'failed to assign role');
              // The desired state was not stored. Reconcile the selectors with
              // the authoritative server state instead of leaving the rejected
              // value shown.
              try {
                applyRoles(await getRoleAssignments());
              } catch {
                // Keep the current view if the reconciling read also fails.
              }
            }
          }
        });
    },
    [applyRoles],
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
      {actionError && (
        <p role="alert" className={styles.error}>
          {actionError}
        </p>
      )}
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
              onChange={(e) => assignRole(role, e.target.value)}
            />
          ))}
        </div>
      </section>

      <Dialog
        open={dialogOpen}
        onClose={() => {
          setFormError(null);
          setDialogOpen(false);
        }}
        title={editingId ? 'Edit profile' : 'New profile'}
        confirm={{ label: 'Save', onConfirm: () => void save() }}
      >
        <div className={styles.form}>
          {formError && (
            <p role="alert" className={styles.error}>
              {formError}
            </p>
          )}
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
