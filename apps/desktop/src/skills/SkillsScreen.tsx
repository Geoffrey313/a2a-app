import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Badge, Button, Card, Dialog, Input, Select, StatusIndicator } from '../primitives';
import type { Status } from '../primitives';
import { InspectorPanel } from '../shell';
import {
  getSkill,
  importSkill,
  listSkills,
  setSkillRoles,
  validateSkill,
} from '../api/skills';
import type {
  Role,
  SkillDetail,
  SkillInput,
  SkillOrigin,
  SkillSummary,
  SkillValidation,
  ValidationStatus,
} from '../api/types';
import styles from './SkillsScreen.module.css';

const ROLES: Role[] = ['implementer', 'auditor', 'a1', 'a2', 'arbitrator'];

const ORIGIN_OPTIONS: Array<{ value: SkillOrigin; label: string }> = [
  { value: 'local', label: 'Local' },
  { value: 'remote', label: 'Remote' },
];

// A validation status maps to a design-system status and a visible label. The
// label is always shown next to the colour: pending (amber) stays distinct from
// validated (green).
const STATUS_UI: Record<ValidationStatus, { status: Status; label: string }> = {
  pending: { status: 'waiting', label: 'Pending' },
  validated: { status: 'verified', label: 'Validated' },
};

interface FormState {
  name: string;
  version: string;
  origin: SkillOrigin;
  reference: string;
  description: string;
  content: string;
}

const EMPTY_FORM: FormState = {
  name: '',
  version: '',
  origin: 'local',
  reference: '',
  description: '',
  content: '',
};

function shortHash(hash: string): string {
  return hash.length > 12 ? `${hash.slice(0, 12)}…` : hash;
}

export function SkillsScreen() {
  const [summaries, setSummaries] = useState<SkillSummary[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [detail, setDetail] = useState<SkillDetail | null>(null);
  const [query, setQuery] = useState('');
  const [loading, setLoading] = useState(true);
  // A catalog load failure replaces the screen; a detail or action failure does
  // not. The detail failure is tracked separately from "not yet loaded" so the
  // inspector shows an error instead of a perpetual loading state.
  const [loadError, setLoadError] = useState<string | null>(null);
  const [detailError, setDetailError] = useState<string | null>(null);
  // Action errors and validation are bound to the skill they concern, so a late
  // response is never shown under a different selection.
  const [actionError, setActionError] = useState<{ id: string; message: string } | null>(null);
  const [validation, setValidation] = useState<{ id: string; result: SkillValidation } | null>(
    null,
  );
  const [dialogOpen, setDialogOpen] = useState(false);
  const [form, setForm] = useState<FormState>(EMPTY_FORM);
  const [formError, setFormError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [rolesBusy, setRolesBusy] = useState(false);

  // Blocks a repeated Save while its mutation is in flight.
  const savingRef = useRef(false);

  useEffect(() => {
    let active = true;
    (async () => {
      try {
        const list = await listSkills();
        if (!active) return;
        setSummaries(list);
        setSelectedId((current) => current ?? list[0]?.id ?? null);
      } catch (e) {
        if (active) setLoadError(e instanceof Error ? e.message : 'failed to load skills');
      } finally {
        if (active) setLoading(false);
      }
    })();
    return () => {
      active = false;
    };
  }, []);

  // Load the selected skill's bounded detail. The detail carries the body; the
  // catalog never does.
  useEffect(() => {
    // Drop the previous skill's detail, results and errors as soon as the
    // selection changes, so the inspector never shows a stale skill or offers
    // its actions while the new detail loads.
    setValidation(null);
    setActionError(null);
    setDetailError(null);
    setDetail(null);
    if (!selectedId) return;
    let active = true;
    (async () => {
      try {
        const got = await getSkill(selectedId);
        if (active) setDetail(got);
      } catch (e) {
        if (active) setDetailError(e instanceof Error ? e.message : 'failed to load the skill');
      }
    })();
    return () => {
      active = false;
    };
  }, [selectedId]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return summaries;
    return summaries.filter((s) =>
      `${s.name} ${s.version} ${s.roles.join(' ')} ${s.description}`.toLowerCase().includes(q),
    );
  }, [summaries, query]);

  const openImport = () => {
    setForm(EMPTY_FORM);
    setFormError(null);
    setDialogOpen(true);
  };

  const save = useCallback(async () => {
    if (savingRef.current) return;
    savingRef.current = true;
    setSaving(true);
    try {
      const input: SkillInput = {
        name: form.name,
        version: form.version,
        provenance: { origin: form.origin, reference: form.reference.trim() },
        description: form.description,
        content: form.content,
      };
      setFormError(null);
      let created: SkillSummary;
      try {
        created = await importSkill(input);
      } catch (e) {
        // The import was rejected (e.g. invalid format): keep the dialog and
        // fields and show the reason.
        setFormError(e instanceof Error ? e.message : 'failed to import skill');
        return;
      }
      setSummaries((prev) => [...prev, created]);
      setSelectedId(created.id);
      setDialogOpen(false);
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  }, [form]);

  const toggleRole = useCallback(
    async (role: Role) => {
      if (!detail || rolesBusy) return;
      const targetId = detail.id;
      const next = detail.roles.includes(role)
        ? detail.roles.filter((r) => r !== role)
        : [...detail.roles, role];
      setRolesBusy(true);
      setActionError(null);
      try {
        const updated = await setSkillRoles(targetId, next);
        // Merge only the roles into the catalog, never the whole summary: a role
        // response carries the status as it was when the request was made, so
        // replacing the summary could revert a newer status (e.g. a validation
        // that landed meanwhile). The inspector updates only while it still
        // shows that skill.
        setSummaries((prev) =>
          prev.map((s) => (s.id === updated.id ? { ...s, roles: updated.roles } : s)),
        );
        setDetail((d) => (d && d.id === targetId ? { ...d, roles: updated.roles } : d));
      } catch (e) {
        setActionError({
          id: targetId,
          message: e instanceof Error ? e.message : 'failed to update roles',
        });
      } finally {
        setRolesBusy(false);
      }
    },
    [detail, rolesBusy],
  );

  const runValidate = useCallback(async () => {
    if (!detail) return;
    const targetId = detail.id;
    setActionError(null);
    try {
      const result = await validateSkill(targetId);
      setSummaries((prev) =>
        prev.map((s) => (s.id === targetId ? { ...s, status: result.status } : s)),
      );
      // Bind the message and the status update to the validated skill, so a late
      // response never marks a different, now-selected skill as validated.
      setValidation({ id: targetId, result });
      setDetail((d) => (d && d.id === targetId ? { ...d, status: result.status } : d));
    } catch (e) {
      setActionError({
        id: targetId,
        message: e instanceof Error ? e.message : 'failed to validate skill',
      });
    }
  }, [detail]);

  if (loadError) {
    return (
      <div className={styles.screen}>
        <p role="alert" className={styles.error}>
          {loadError}
        </p>
      </div>
    );
  }

  // A validated skill is available only for the roles it is bound to.
  const availableRoles = detail && detail.status === 'validated' ? detail.roles : [];

  return (
    <div className={styles.screen}>
      <div className={styles.head}>
        <div>
          <h2 className={styles.heading}>Skills</h2>
          <p className={styles.muted}>Reusable, versioned instructions bound to workflow roles.</p>
        </div>
        <Button variant="primary" onClick={openImport}>
          Import skill
        </Button>
      </div>

      {actionError && actionError.id === selectedId && (
        <p role="alert" className={styles.error}>
          {actionError.message}
        </p>
      )}

      <div className={styles.layout}>
        <Card header="Catalog" loading={loading}>
          <Input
            label="Search skills"
            value={query}
            placeholder="Search skills…"
            onChange={(e) => setQuery(e.target.value)}
          />
          <ul className={styles.list} aria-label="Skills catalog">
            {filtered.length === 0 ? (
              <li className={styles.muted}>No matching skills.</li>
            ) : (
              filtered.map((s) => (
                <li key={s.id}>
                  <button
                    type="button"
                    className={styles.item}
                    aria-pressed={s.id === selectedId}
                    onClick={() => setSelectedId(s.id)}
                  >
                    <span className={styles.itemName}>{s.name}</span>
                    <span className={styles.itemSub}>
                      {(s.roles.length ? s.roles.join(', ') : 'no role')} · v{s.version}
                    </span>
                    <StatusIndicator
                      status={STATUS_UI[s.status].status}
                      label={STATUS_UI[s.status].label}
                    />
                  </button>
                </li>
              ))
            )}
          </ul>
        </Card>

        {selectedId &&
          (detail && detail.id === selectedId ? (
            <InspectorPanel title={detail.name}>
            <div className={styles.detail}>
              <p className={styles.muted}>{detail.description}</p>
              <dl className={styles.meta}>
                <dt>Version</dt>
                <dd>{detail.version}</dd>
                <dt>Source</dt>
                <dd>{`${detail.provenance.origin} · ${detail.provenance.reference}`}</dd>
                <dt>Fingerprint</dt>
                <dd className={styles.mono}>{shortHash(detail.content_hash)}</dd>
                <dt>Status</dt>
                <dd>
                  <StatusIndicator
                    status={STATUS_UI[detail.status].status}
                    label={STATUS_UI[detail.status].label}
                  />
                </dd>
                <dt>Available for</dt>
                <dd>
                  {availableRoles.length ? (
                    <span className={styles.badges}>
                      {availableRoles.map((r) => (
                        <Badge key={r} tone="green">
                          {r}
                        </Badge>
                      ))}
                    </span>
                  ) : (
                    '—'
                  )}
                </dd>
              </dl>

              <fieldset className={styles.roles}>
                <legend className={styles.legend}>Bind to roles</legend>
                {ROLES.map((role) => (
                  <label key={role} className={styles.roleRow}>
                    <input
                      type="checkbox"
                      checked={detail.roles.includes(role)}
                      disabled={rolesBusy}
                      onChange={() => void toggleRole(role)}
                    />
                    {role}
                  </label>
                ))}
              </fieldset>

              <h3 className={styles.subheading}>SKILL.md</h3>
              <pre className={styles.code}>{detail.content}</pre>

              <div className={styles.actions}>
                <Button variant="default" onClick={() => void runValidate()}>
                  Validate skill
                </Button>
                {validation && validation.id === detail.id && (
                  <span role="status" className={styles.muted}>
                    {validation.result.message}
                  </span>
                )}
              </div>
            </div>
          </InspectorPanel>
          ) : detailError ? (
            <InspectorPanel title="Unavailable">
              <p role="alert" className={styles.error}>
                {detailError}
              </p>
            </InspectorPanel>
          ) : (
            <InspectorPanel title="Loading…">
              <p className={styles.muted}>Loading skill…</p>
            </InspectorPanel>
          ))}
      </div>

      <Dialog
        open={dialogOpen}
        onClose={() => {
          setFormError(null);
          setDialogOpen(false);
        }}
        title="Import skill"
        confirm={{ label: 'Import', onConfirm: () => void save() }}
        loading={saving}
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
          <Input
            label="Version"
            value={form.version}
            placeholder="e.g. 1.0"
            onChange={(e) => setForm((f) => ({ ...f, version: e.target.value }))}
          />
          <Select
            label="Origin"
            options={ORIGIN_OPTIONS}
            value={form.origin}
            onChange={(e) => setForm((f) => ({ ...f, origin: e.target.value as SkillOrigin }))}
          />
          <Input
            label="Reference"
            value={form.reference}
            placeholder="e.g. clean-code-structure/SKILL.md"
            onChange={(e) => setForm((f) => ({ ...f, reference: e.target.value }))}
          />
          <Input
            label="Description"
            value={form.description}
            onChange={(e) => setForm((f) => ({ ...f, description: e.target.value }))}
          />
          <label className={styles.field}>
            <span className={styles.fieldLabel}>Content (SKILL.md)</span>
            <textarea
              className={styles.textarea}
              value={form.content}
              rows={8}
              placeholder={'# Title\n\nInstructions…'}
              onChange={(e) => setForm((f) => ({ ...f, content: e.target.value }))}
            />
          </label>
          <p className={styles.muted}>
            A skill starts with a Markdown heading, optionally after a YAML frontmatter block.
          </p>
        </div>
      </Dialog>
    </div>
  );
}
