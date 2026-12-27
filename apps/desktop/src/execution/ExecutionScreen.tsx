import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Computer, Server } from 'lucide-react';
import { Badge, Button, Card, DataTable, Dialog, Input, Select, StatusIndicator } from '../primitives';
import type { DataTableColumn, Status } from '../primitives';
import { InspectorPanel } from '../shell';
import {
  createHost,
  getHost,
  hostSessions,
  listHosts,
  sessionLogs,
  testHost,
  updateHost,
} from '../api/execution';
import type {
  ExecSession,
  Executor,
  HostHealth,
  HostInput,
  HostKind,
  HostView,
  SessionLogView,
  SessionState,
} from '../api/types';
import styles from './ExecutionScreen.module.css';

const KIND_OPTIONS: Array<{ value: HostKind; label: string }> = [
  { value: 'local', label: 'Local' },
  { value: 'remote', label: 'Remote' },
];

const EXECUTOR_OPTIONS: Array<{ value: Executor; label: string }> = [
  { value: 'herdr', label: 'Herdr Core' },
  { value: 'local_runner', label: 'Local runner' },
  { value: 'remote_daemon', label: 'Remote daemon' },
];

const EXECUTOR_LABEL: Record<Executor, string> = {
  herdr: 'Herdr Core',
  local_runner: 'Local runner',
  remote_daemon: 'Remote daemon',
};

// A health state maps to a design-system status and a visible label. The label
// is always shown next to the colour, and no state is a licensing verdict.
const HEALTH_UI: Record<HostHealth, { status: Status; label: string }> = {
  connected: { status: 'verified', label: 'Connected' },
  unreachable: { status: 'error', label: 'Unreachable' },
  offline: { status: 'offline', label: 'Offline' },
  stale: { status: 'waiting', label: 'Stale' },
  untested: { status: 'idle', label: 'Untested' },
  unknown: { status: 'idle', label: 'Not tested' },
};

const SESSION_UI: Record<SessionState, { status: Status; label: string }> = {
  working: { status: 'active', label: 'Working' },
  live: { status: 'active', label: 'Live' },
  idle: { status: 'idle', label: 'Idle' },
  exited: { status: 'offline', label: 'Exited' },
  unavailable: { status: 'waiting', label: 'Unavailable' },
};

interface FormState {
  name: string;
  kind: HostKind;
  executor: Executor;
  address: string;
  os: string;
  worktreesRoot: string;
  concurrencyLimit: string;
  a2aScope: string;
}

const EMPTY_FORM: FormState = {
  name: '',
  kind: 'local',
  executor: 'herdr',
  address: '',
  os: '',
  worktreesRoot: '',
  concurrencyLimit: '4',
  a2aScope: '',
};

function formFromHost(host: HostView): FormState {
  return {
    name: host.name,
    kind: host.kind,
    executor: host.executor,
    address: host.address,
    os: host.os ?? '',
    worktreesRoot: host.worktrees_root,
    concurrencyLimit: String(host.concurrency_limit),
    a2aScope: host.a2a_scope ?? '',
  };
}

function inputFromForm(form: FormState): HostInput {
  const limit = Number.parseInt(form.concurrencyLimit, 10);
  return {
    name: form.name,
    kind: form.kind,
    executor: form.executor,
    address: form.address,
    os: form.os.trim() ? form.os.trim() : null,
    worktrees_root: form.worktreesRoot,
    concurrency_limit: Number.isFinite(limit) && limit >= 1 ? limit : 1,
    a2a_scope: form.a2aScope.trim() ? form.a2aScope.trim() : null,
  };
}

// When the host's availability was last probed. This is the health-check time,
// kept separate from the capacity-freshness time: a manual test updates it
// without making retained sessions read as freshly inventoried.
function healthCheckedLabel(host: HostView): string {
  if (host.health === 'unknown' || host.health_checked_at_ms == null) return 'Not yet tested';
  return new Date(host.health_checked_at_ms).toLocaleTimeString();
}

// When the host's sessions and capacity were last inventoried. When the daemon
// marks the capacity stale, the time is shown as last known, so retained
// capacity is never presented as freshly observed.
function capacityLabel(host: HostView): string {
  if (host.observed_at_ms == null) return 'Not yet inventoried';
  const when = new Date(host.observed_at_ms).toLocaleTimeString();
  return host.stale ? `Last known ${when}` : when;
}

export function ExecutionScreen() {
  const [hosts, setHosts] = useState<HostView[]>([]);
  const [selectedHostId, setSelectedHostId] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<{ id: string; message: string } | null>(null);
  const [testingId, setTestingId] = useState<string | null>(null);

  const [sessions, setSessions] = useState<ExecSession[]>([]);
  const [sessionsError, setSessionsError] = useState<string | null>(null);
  const [sessionsBusy, setSessionsBusy] = useState(false);

  const [selectedSessionId, setSelectedSessionId] = useState<string | null>(null);
  const [log, setLog] = useState<SessionLogView | null>(null);
  const [logError, setLogError] = useState<string | null>(null);

  const [dialogOpen, setDialogOpen] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [form, setForm] = useState<FormState>(EMPTY_FORM);
  const [formError, setFormError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const savingRef = useRef(false);
  // Monotonic token for session refreshes, so a slow response for a host that is
  // no longer selected cannot overwrite the current host's sessions.
  const sessionReqRef = useRef(0);

  const reloadHosts = useCallback(async () => {
    try {
      const list = await listHosts();
      setHosts(list);
      setSelectedHostId((current) => current ?? list[0]?.id ?? null);
    } catch (e) {
      setLoadError(e instanceof Error ? e.message : 'failed to load hosts');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void reloadHosts();
  }, [reloadHosts]);

  const selectedHost = useMemo(
    () => hosts.find((h) => h.id === selectedHostId) ?? null,
    [hosts, selectedHostId],
  );

  // Refresh a host's sessions and its card together, so health, capacity,
  // freshness and the session list always move as one. A late response for a
  // host that is no longer the latest request is discarded. A failed inventory
  // keeps the last set on the daemon and marks the host unreachable, which the
  // card refresh then reflects.
  const refreshSessions = useCallback(async (hostId: string) => {
    const token = (sessionReqRef.current += 1);
    const current = () => sessionReqRef.current === token;
    setSessionsBusy(true);
    setSessionsError(null);
    try {
      const list = await hostSessions(hostId);
      if (!current()) return;
      setSessions(list);
      try {
        const host = await getHost(hostId);
        if (!current()) return;
        setHosts((prev) => prev.map((h) => (h.id === host.id ? host : h)));
      } catch {
        // A card refresh failure is not fatal to showing the session list.
      }
    } catch (e) {
      if (!current()) return;
      setSessionsError(e instanceof Error ? e.message : 'failed to read sessions');
    } finally {
      if (current()) setSessionsBusy(false);
    }
  }, []);

  useEffect(() => {
    setSessions([]);
    setSessionsError(null);
    setSelectedSessionId(null);
    setLog(null);
    setLogError(null);
    if (!selectedHostId) return;
    void refreshSessions(selectedHostId);
  }, [selectedHostId, refreshSessions]);

  // Load the selected session's redacted log. The read is bounded and the text
  // is redacted of secrets by the daemon before it crosses the boundary.
  useEffect(() => {
    setLog(null);
    setLogError(null);
    if (!selectedSessionId) return;
    let active = true;
    (async () => {
      try {
        const view = await sessionLogs(selectedSessionId);
        if (active) setLog(view);
      } catch (e) {
        if (active) setLogError(e instanceof Error ? e.message : 'failed to read the log');
      }
    })();
    return () => {
      active = false;
    };
  }, [selectedSessionId]);

  const runTest = useCallback(
    async (hostId: string) => {
      setTestingId(hostId);
      setActionError(null);
      try {
        const updated = await testHost(hostId);
        setHosts((prev) => prev.map((h) => (h.id === updated.id ? updated : h)));
      } catch (e) {
        setActionError({
          id: hostId,
          message: e instanceof Error ? e.message : 'failed to test the host',
        });
      } finally {
        setTestingId(null);
      }
    },
    [],
  );

  const openCreate = () => {
    setEditingId(null);
    setForm(EMPTY_FORM);
    setFormError(null);
    setDialogOpen(true);
  };

  const openEdit = (host: HostView) => {
    setEditingId(host.id);
    setForm(formFromHost(host));
    setFormError(null);
    setDialogOpen(true);
  };

  const save = useCallback(async () => {
    if (savingRef.current) return;
    savingRef.current = true;
    setSaving(true);
    try {
      const input = inputFromForm(form);
      setFormError(null);
      try {
        if (editingId) {
          const updated = await updateHost(editingId, input);
          setHosts((prev) => prev.map((h) => (h.id === updated.id ? updated : h)));
          // An edit can narrow the A2A scope, which drops sessions it no longer
          // authorizes. Clear the open session and refresh so nothing out of
          // scope lingers on screen.
          if (editingId === selectedHostId) {
            setSelectedSessionId(null);
            setLog(null);
            setLogError(null);
            void refreshSessions(editingId);
          }
        } else {
          const created = await createHost(input);
          setHosts((prev) => [...prev, created]);
          setSelectedHostId(created.id);
        }
      } catch (e) {
        setFormError(e instanceof Error ? e.message : 'failed to save the host');
        return;
      }
      setDialogOpen(false);
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  }, [form, editingId, selectedHostId, refreshSessions]);

  const copyAddress = useCallback((address: string) => {
    void navigator.clipboard?.writeText(address);
  }, []);

  if (loadError) {
    return (
      <div className={styles.screen}>
        <p role="alert" className={styles.error}>
          {loadError}
        </p>
      </div>
    );
  }

  const sessionColumns: Array<DataTableColumn<ExecSession>> = [
    {
      key: 'session',
      header: 'Session',
      render: (s) => (
        <div>
          <span className={styles.itemName}>{s.synthetic_command ?? s.terminal_address}</span>
          <span className={styles.itemSub}>{s.engine ?? 'agent'}</span>
        </div>
      ),
    },
    { key: 'role', header: 'Role', render: (s) => s.role ?? '—' },
    {
      key: 'flow',
      header: 'Flow',
      render: (s) => <span className={styles.mono}>{s.us ?? s.run_id ?? '—'}</span>,
    },
    {
      key: 'status',
      header: 'Status',
      render: (s) => (
        <StatusIndicator status={SESSION_UI[s.state].status} label={SESSION_UI[s.state].label} />
      ),
    },
  ];

  const selectedSession = sessions.find((s) => s.id === selectedSessionId) ?? null;

  return (
    <div className={styles.screen}>
      <div className={styles.head}>
        <div>
          <h2 className={styles.heading}>Execution</h2>
          <p className={styles.muted}>
            Local and remote execution hosts, capacity and persistent sessions.
          </p>
        </div>
        <div className={styles.headActions}>
          <Button
            variant="default"
            onClick={() => selectedHostId && void refreshSessions(selectedHostId)}
            disabled={!selectedHostId || sessionsBusy}
          >
            Refresh
          </Button>
          <Button variant="primary" onClick={openCreate}>
            Add host
          </Button>
        </div>
      </div>

      {actionError && actionError.id === selectedHostId && (
        <p role="alert" className={styles.error}>
          {actionError.message}
        </p>
      )}

      <div className={styles.cards} aria-label="Execution hosts">
        {hosts.length === 0 && !loading ? (
          <p className={styles.muted}>No hosts yet. Add a host to run agents.</p>
        ) : (
          hosts.map((host) => {
            const pct =
              host.concurrency_limit > 0
                ? Math.min(100, Math.round((100 * host.used_slots) / host.concurrency_limit))
                : 0;
            return (
              <button
                key={host.id}
                type="button"
                className={styles.card}
                aria-pressed={host.id === selectedHostId}
                onClick={() => setSelectedHostId(host.id)}
              >
                <span className={styles.cardTop}>
                  <span className={styles.cardIcon} aria-hidden="true">
                    {host.kind === 'local' ? <Computer size={16} /> : <Server size={16} />}
                  </span>
                  <StatusIndicator
                    status={HEALTH_UI[host.health].status}
                    label={HEALTH_UI[host.health].label}
                  />
                </span>
                <span className={styles.cardName}>{host.name}</span>
                <span className={styles.itemSub}>
                  {(host.os ?? 'Unknown OS')} · {EXECUTOR_LABEL[host.executor]}
                </span>
                <span className={styles.capacityRow}>
                  <span className={styles.muted}>Capacity</span>
                  <b className={styles.capacityValue}>
                    {host.used_slots} / {host.concurrency_limit} slots
                  </b>
                </span>
                <span className={styles.progress}>
                  <span className={styles.progressFill} style={{ width: `${pct}%` }} />
                </span>
              </button>
            );
          })
        )}
      </div>

      <div className={styles.layout}>
        <Card header={selectedHost ? `Sessions on ${selectedHost.name}` : 'Sessions'} loading={sessionsBusy}>
          <p className={styles.muted}>Process status is independent of flow status.</p>
          {sessionsError && (
            <p role="alert" className={styles.error}>
              {sessionsError}
            </p>
          )}
          <DataTable
            columns={sessionColumns}
            rows={sessions}
            getRowId={(s) => s.id}
            caption={selectedHost ? `Sessions on ${selectedHost.name}` : 'Sessions'}
            emptyText="No sessions are currently registered on this host."
            onRowActivate={(s) => setSelectedSessionId(s.id)}
          />
          {selectedSession && (
            <div className={styles.logBlock}>
              <h3 className={styles.subheading}>Terminal log</h3>
              <p className={styles.muted}>
                A bounded read of the visible screen. Secrets are redacted before display.
              </p>
              {logError ? (
                <p role="alert" className={styles.error}>
                  {logError}
                </p>
              ) : log ? (
                <pre className={styles.code}>{log.text}</pre>
              ) : (
                <p className={styles.muted}>Loading log…</p>
              )}
            </div>
          )}
        </Card>

        {selectedHost && (
          <InspectorPanel title={selectedHost.name}>
            <div className={styles.detail}>
              <p className={styles.muted}>
                {selectedHost.os ?? 'Unknown OS'} · {selectedHost.kind === 'local' ? 'Local' : 'Remote'}
              </p>
              <dl className={styles.meta}>
                <dt>Adapter</dt>
                <dd>{EXECUTOR_LABEL[selectedHost.executor]}</dd>
                <dt>Daemon</dt>
                <dd>{selectedHost.executor_version ?? '—'}</dd>
                <dt>Address</dt>
                <dd className={styles.mono}>{selectedHost.address}</dd>
                <dt>Worktree root</dt>
                <dd className={styles.mono}>{selectedHost.worktrees_root}</dd>
                <dt>Capacity</dt>
                <dd>
                  {selectedHost.used_slots} / {selectedHost.concurrency_limit} slots
                </dd>
                <dt>Inventory</dt>
                <dd data-testid="host-inventory">{capacityLabel(selectedHost)}</dd>
                <dt>Health checked</dt>
                <dd data-testid="host-health-checked">{healthCheckedLabel(selectedHost)}</dd>
                <dt>A2A scope</dt>
                <dd>
                  {selectedHost.a2a_scope ? (
                    <Badge tone="violet">{selectedHost.a2a_scope}</Badge>
                  ) : (
                    'Not configured'
                  )}
                </dd>
              </dl>

              {selectedHost.health === 'connected' ? (
                <p role="status" className={styles.noticeGood}>
                  Daemon connected. Sessions persist when the desktop window closes.
                </p>
              ) : (
                <p role="status" className={styles.noticeWarn}>
                  Host disconnected. Existing workflow state is retained.
                </p>
              )}

              {!selectedHost.a2a_scope && (
                <p role="status" className={styles.noticeWarn}>
                  No A2A scope configured. No session is authorized on this host.
                </p>
              )}

              {selectedSession && (
                <div className={styles.terminalAccess}>
                  <h3 className={styles.subheading}>Session</h3>
                  <dl className={styles.meta}>
                    <dt>State</dt>
                    <dd>{SESSION_UI[selectedSession.state].label}</dd>
                    <dt>Role</dt>
                    <dd>{selectedSession.role ?? '—'}</dd>
                    <dt>Model</dt>
                    <dd>{selectedSession.model ?? '—'}</dd>
                    <dt>Worktree</dt>
                    <dd className={styles.mono}>{selectedSession.worktree ?? '—'}</dd>
                    <dt>Flow</dt>
                    <dd className={styles.mono}>
                      {selectedSession.us ?? selectedSession.run_id ?? '—'}
                    </dd>
                  </dl>
                  <h3 className={styles.subheading}>Operator access</h3>
                  <p className={styles.muted}>
                    Terminal address{' '}
                    <code className={styles.mono}>{selectedSession.terminal_address}</code>
                  </p>
                  <Button variant="default" onClick={() => copyAddress(selectedSession.terminal_address)}>
                    Copy address
                  </Button>
                  <p className={styles.muted}>
                    Attaching to the terminal is not available in this delivery.
                  </p>
                </div>
              )}

              <div className={styles.actions}>
                <Button variant="primary" onClick={() => openEdit(selectedHost)}>
                  Edit host
                </Button>
                <Button
                  variant="default"
                  onClick={() => void runTest(selectedHost.id)}
                  disabled={testingId === selectedHost.id}
                >
                  Test connection
                </Button>
              </div>
            </div>
          </InspectorPanel>
        )}
      </div>

      <Dialog
        open={dialogOpen}
        onClose={() => {
          setFormError(null);
          setDialogOpen(false);
        }}
        title={editingId ? 'Edit execution host' : 'Add execution host'}
        confirm={{ label: editingId ? 'Save' : 'Add host', onConfirm: () => void save() }}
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
          <Select
            label="Location"
            options={KIND_OPTIONS}
            value={form.kind}
            onChange={(e) => setForm((f) => ({ ...f, kind: e.target.value as HostKind }))}
          />
          <Select
            label="Execution adapter"
            options={EXECUTOR_OPTIONS}
            value={form.executor}
            onChange={(e) => setForm((f) => ({ ...f, executor: e.target.value as Executor }))}
          />
          <Input
            label="Connection address"
            value={form.address}
            placeholder="e.g. studio-linux:8787 or This device"
            onChange={(e) => setForm((f) => ({ ...f, address: e.target.value }))}
          />
          <Input
            label="Operating system"
            value={form.os}
            placeholder="e.g. Linux"
            onChange={(e) => setForm((f) => ({ ...f, os: e.target.value }))}
          />
          <Input
            label="Worktree root"
            value={form.worktreesRoot}
            placeholder="e.g. /srv/worktrees"
            onChange={(e) => setForm((f) => ({ ...f, worktreesRoot: e.target.value }))}
          />
          <Input
            label="Capacity (slots)"
            value={form.concurrencyLimit}
            placeholder="e.g. 4"
            onChange={(e) => setForm((f) => ({ ...f, concurrencyLimit: e.target.value }))}
          />
          <Input
            label="A2A scope"
            value={form.a2aScope}
            placeholder="e.g. A2A-US-011"
            onChange={(e) => setForm((f) => ({ ...f, a2aScope: e.target.value }))}
          />
          <p className={styles.muted}>
            The A2A scope authorizes which terminals appear as sessions and can be read.
          </p>
        </div>
      </Dialog>
    </div>
  );
}
