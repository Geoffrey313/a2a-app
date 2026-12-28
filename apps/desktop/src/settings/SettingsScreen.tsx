import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { Badge, Button, Card, Select, StatusIndicator } from '../primitives';
import type { Status } from '../primitives';
import { useTheme } from '../theme';
import { openSession } from '../api/ipc';
import { listFlows } from '../api/flows';
import { flowCycle } from '../api/review';
import { describeError } from '../api/errors';
import {
  exportWorkspace,
  getDiagnostics,
  getPreferences,
  getStorageOverview,
  reclaimStorage,
  updatePreferences,
} from '../api/settings';
import type {
  Appearance,
  Decomposition,
  DiagnosticsReport,
  FlowRunView,
  NotificationPreferences,
  Preferences,
  PreferencesPatch,
  ReviewCycleView,
  ReviewMode,
  StorageReclaim,
  StorageUsage,
} from '../api/types';
import { attentionItems, type AttentionItem } from './notifications';
import styles from './SettingsScreen.module.css';

const TABS = ['General', 'Defaults', 'Storage', 'Privacy', 'About'] as const;
type Tab = (typeof TABS)[number];

const APPEARANCE_OPTIONS = [
  { value: 'system', label: 'Match system' },
  { value: 'light', label: 'Light' },
  { value: 'dark', label: 'Dark' },
];
const REVIEW_MODE_OPTIONS = [
  { value: 'single', label: 'Single reviewer' },
  { value: 'multi', label: 'Multiple reviewers' },
];
const DECOMPOSITION_OPTIONS = [
  { value: 'us', label: 'User story' },
  { value: 'tickets', label: 'Tickets' },
];
const TOGGLE_OPTIONS = [
  { value: 'on', label: 'On' },
  { value: 'off', label: 'Off' },
];

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  const units = ['KB', 'MB', 'GB'];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(1)} ${units[unit]}`;
}

// A host's availability (last probe) and its freshness (last inventory) are
// reported apart, so a stale read is never mistaken for a current one.
function healthStatus(health: string): Status {
  switch (health) {
    case 'connected':
      return 'verified';
    case 'unreachable':
    case 'offline':
      return 'error';
    case 'stale':
      return 'waiting';
    default:
      return 'idle';
  }
}

function download(name: string, value: unknown): void {
  const blob = new Blob([JSON.stringify(value, null, 2)], { type: 'application/json' });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement('a');
  anchor.href = url;
  anchor.download = name;
  anchor.click();
  URL.revokeObjectURL(url);
}

export interface SettingsScreenProps {
  /** Open the Setup section, for the import flow referenced from Storage. */
  onOpenSetup?: () => void;
}

export function SettingsScreen({ onOpenSetup }: SettingsScreenProps = {}) {
  const { setMode } = useTheme();
  const [tab, setTab] = useState<Tab>('General');
  const [prefs, setPrefs] = useState<Preferences | null>(null);
  const [sessionId, setSessionId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let live = true;
    getPreferences()
      .then((p) => {
        if (live) setPrefs(p);
      })
      .catch((reason) => {
        if (live) setError(describeError(reason));
      });
    return () => {
      live = false;
    };
  }, []);

  // A session is opened lazily the first time a preference is written, because
  // the daemon requires one for the mutation but not for the reads.
  const ensureSession = useCallback(async (): Promise<string> => {
    if (sessionId) return sessionId;
    const handshake = await openSession();
    setSessionId(handshake.session_id);
    return handshake.session_id;
  }, [sessionId]);

  const save = useCallback(
    async (patch: PreferencesPatch) => {
      setBusy(true);
      setError(null);
      try {
        const session = await ensureSession();
        const next = await updatePreferences(session, patch);
        setPrefs(next);
        // Appearance has an immediate consumer: apply it to the live theme.
        if (patch.appearance) {
          setMode(patch.appearance);
        }
      } catch (reason) {
        setError(describeError(reason));
      } finally {
        setBusy(false);
      }
    },
    [ensureSession, setMode],
  );

  return (
    <section className={styles.screen} aria-label="Settings">
      <header className={styles.head}>
        <div>
          <h2 className={styles.heading}>Settings</h2>
          <p className={styles.muted}>Preferences, notifications, storage and diagnostics.</p>
        </div>
      </header>

      <div className={styles.body}>
        <nav className={styles.tabs} aria-label="Settings sections">
          {TABS.map((name) => (
            <button
              key={name}
              type="button"
              className={name === tab ? styles.tabCurrent : styles.tab}
              aria-current={name === tab ? 'page' : undefined}
              onClick={() => setTab(name)}
            >
              {name}
            </button>
          ))}
        </nav>

        <div className={styles.content}>
          {error && (
            <p role="alert" className={styles.error}>
              {error}
            </p>
          )}

          {tab === 'General' && <GeneralTab prefs={prefs} busy={busy} onSave={save} />}
          {tab === 'Defaults' && <DefaultsTab prefs={prefs} busy={busy} onSave={save} />}
          {tab === 'Storage' && <StorageTab onOpenSetup={onOpenSetup} />}
          {tab === 'Privacy' && <PrivacyTab />}
          {tab === 'About' && <AboutTab />}
        </div>
      </div>
    </section>
  );
}

interface TabProps {
  prefs: Preferences | null;
  busy: boolean;
  onSave: (patch: PreferencesPatch) => void;
}

function GeneralTab({ prefs, busy, onSave }: TabProps) {
  return (
    <div className={styles.sections}>
      <Card>
        <h3 className={styles.subheading}>Appearance</h3>
        <Select
          label="Theme"
          options={APPEARANCE_OPTIONS}
          value={prefs?.appearance ?? 'system'}
          disabled={busy || !prefs}
          onChange={(e) => onSave({ appearance: e.target.value as Appearance })}
        />
      </Card>
      <NotificationsCard prefs={prefs} busy={busy} onSave={onSave} />
      <Card>
        <h3 className={styles.subheading}>Language</h3>
        <p className={styles.readonly}>English. The interface is not translated in this delivery.</p>
      </Card>
    </div>
  );
}

function NotificationsCard({ prefs, busy, onSave }: TabProps) {
  const notifications = prefs?.notifications;
  const setCategory = (key: keyof NotificationPreferences, on: boolean) => {
    if (!notifications) return;
    onSave({ notifications: { ...notifications, [key]: on } });
  };
  return (
    <Card>
      <h3 className={styles.subheading}>Notifications</h3>
      <p className={styles.muted}>Which attention items the surface below shows.</p>
      <Select
        label="Stopped flows"
        options={TOGGLE_OPTIONS}
        value={notifications?.stopped_flow ? 'on' : 'off'}
        disabled={busy || !notifications}
        onChange={(e) => setCategory('stopped_flow', e.target.value === 'on')}
      />
      <Select
        label="Review changes requested"
        options={TOGGLE_OPTIONS}
        value={notifications?.review_requested ? 'on' : 'off'}
        disabled={busy || !notifications}
        onChange={(e) => setCategory('review_requested', e.target.value === 'on')}
      />
      {notifications && <AttentionSurface notifications={notifications} />}
    </Card>
  );
}

interface AttentionRead {
  flows: FlowRunView[];
  cycles: Record<string, ReviewCycleView | undefined>;
}

function AttentionSurface({ notifications }: { notifications: NotificationPreferences }) {
  const [read, setRead] = useState<AttentionRead | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Identifies the latest read, so a slower earlier response is discarded
  // instead of overwriting a newer one.
  const latest = useRef(0);

  // Read on open and on manual refresh only; there is no polling loop. The read
  // does not depend on the preferences: toggling a category re-filters the same
  // read rather than refetching.
  const refresh = useCallback(async () => {
    const id = latest.current + 1;
    latest.current = id;
    setError(null);
    try {
      const flows: FlowRunView[] = await listFlows();
      const cycles: Record<string, ReviewCycleView | undefined> = {};
      await Promise.all(
        flows.map(async (flow) => {
          try {
            cycles[flow.run_id] = await flowCycle(flow.run_id);
          } catch {
            // A cycle that cannot be read contributes no review notification.
            cycles[flow.run_id] = undefined;
          }
        }),
      );
      if (id !== latest.current) {
        // A newer refresh superseded this one; drop this result.
        return;
      }
      setRead({ flows, cycles });
      setLoaded(true);
    } catch (reason) {
      if (id !== latest.current) {
        return;
      }
      setError(describeError(reason));
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  // Items derive from the latest read and the preferences in force, so a
  // disabled category hides immediately and a superseded read never restores it.
  const items = useMemo(
    () => (read ? attentionItems(read.flows, read.cycles, notifications) : []),
    [read, notifications],
  );

  const label = (category: AttentionItem['category']): string =>
    category === 'stopped_flow' ? 'Stopped' : 'Changes requested';

  return (
    <div className={styles.surface} aria-label="Attention items">
      <div className={styles.surfaceHead}>
        <span className={styles.muted}>Attention</span>
        <Button variant="ghost" onClick={() => void refresh()}>
          Refresh
        </Button>
      </div>
      {error && (
        <p role="alert" className={styles.error}>
          {error}
        </p>
      )}
      {loaded && items.length === 0 && !error && (
        <p className={styles.muted}>Nothing needs attention.</p>
      )}
      <ul className={styles.items}>
        {items.map((item) => (
          <li key={`${item.runId}:${item.category}`} className={styles.item}>
            <Badge tone={item.category === 'stopped_flow' ? 'amber' : 'violet'}>
              {label(item.category)}
            </Badge>
            <span className={styles.mono}>{item.runId}</span>
          </li>
        ))}
      </ul>
    </div>
  );
}

function DefaultsTab({ prefs, busy, onSave }: TabProps) {
  return (
    <div className={styles.sections}>
      <Card>
        <h3 className={styles.subheading}>New flow defaults</h3>
        <p className={styles.muted}>Seed the New Flow wizard; a workflow or an explicit choice overrides them.</p>
        <Select
          label="Review mode"
          options={REVIEW_MODE_OPTIONS}
          value={prefs?.default_review_mode ?? 'single'}
          disabled={busy || !prefs}
          onChange={(e) => onSave({ default_review_mode: e.target.value as ReviewMode })}
        />
        <Select
          label="Decomposition"
          options={DECOMPOSITION_OPTIONS}
          value={prefs?.default_decomposition ?? 'us'}
          disabled={busy || !prefs}
          onChange={(e) => onSave({ default_decomposition: e.target.value as Decomposition })}
        />
      </Card>
      <Card>
        <h3 className={styles.subheading}>Launcher policy</h3>
        <p className={styles.readonly}>
          Concurrency, commit, source writeback and auto-push are set by the workflow and the
          launcher, and are shown here read-only.
        </p>
      </Card>
    </div>
  );
}

function StorageTab({ onOpenSetup }: { onOpenSetup?: () => void }) {
  const [usage, setUsage] = useState<StorageUsage | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [reclaimed, setReclaimed] = useState<StorageReclaim | null>(null);

  const load = useCallback(async () => {
    setError(null);
    try {
      setUsage(await getStorageOverview());
    } catch (reason) {
      setError(describeError(reason));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  const reclaim = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      setReclaimed(await reclaimStorage());
      await load();
    } catch (reason) {
      setError(describeError(reason));
    } finally {
      setBusy(false);
    }
  }, [load]);

  const exportNow = useCallback(async () => {
    setError(null);
    try {
      download('a2a-workspace-export.json', await exportWorkspace());
    } catch (reason) {
      setError(describeError(reason));
    }
  }, []);

  return (
    <div className={styles.sections}>
      <Card>
        <h3 className={styles.subheading}>Usage</h3>
        {error && (
          <p role="alert" className={styles.error}>
            {error}
          </p>
        )}
        {usage ? (
          <dl className={styles.meta}>
            <dt>Active state</dt>
            <dd>{formatBytes(usage.active_bytes)}</dd>
            <dt>Reclaimable backups</dt>
            <dd>
              {usage.reclaimable_count} ({formatBytes(usage.reclaimable_bytes)})
            </dd>
          </dl>
        ) : (
          !error && <p className={styles.muted}>Select and confirm a workspace to measure storage.</p>
        )}
        <div className={styles.actions}>
          <Button
            variant="default"
            onClick={() => void reclaim()}
            loading={busy}
            disabled={!usage || usage.reclaimable_count === 0}
          >
            Reclaim space
          </Button>
          <Button variant="ghost" onClick={() => void exportNow()}>
            Export data
          </Button>
        </div>
        {reclaimed && (
          <p role="status" className={styles.muted}>
            Reclaimed {formatBytes(reclaimed.freed_bytes)} from {reclaimed.removed} backup
            {reclaimed.removed === 1 ? '' : 's'}; {reclaimed.kept} kept as a rollback point.
          </p>
        )}
      </Card>
      <Card>
        <h3 className={styles.subheading}>Import</h3>
        <p className={styles.readonly}>
          Import an existing installation from the Setup section, which previews it before any
          change.
        </p>
        {onOpenSetup && (
          <div className={styles.actions}>
            <Button variant="default" onClick={onOpenSetup}>
              Open Setup to import
            </Button>
          </div>
        )}
      </Card>
    </div>
  );
}

type DaemonState = 'pending' | 'reachable' | 'unreachable';

function PrivacyTab() {
  const [report, setReport] = useState<DiagnosticsReport | null>(null);
  const [daemon, setDaemon] = useState<DaemonState>('pending');
  const [error, setError] = useState<string | null>(null);
  // Identifies the latest read, so a slow earlier response never resurrects a
  // stale report over a newer verdict.
  const latest = useRef(0);

  const load = useCallback(async () => {
    const id = latest.current + 1;
    latest.current = id;
    setError(null);
    try {
      const next = await getDiagnostics();
      if (id !== latest.current) {
        return;
      }
      setReport(next);
      setDaemon('reachable');
    } catch (reason) {
      if (id !== latest.current) {
        return;
      }
      // The daemon did not answer: drop the previous report so no stale detail
      // or export is offered, and report the unreachable state distinctly.
      setReport(null);
      setDaemon('unreachable');
      setError(describeError(reason));
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  return (
    <div className={styles.sections}>
      <Card>
        <h3 className={styles.subheading}>Diagnostics</h3>
        <div className={styles.actions}>
          <StatusIndicator
            status={daemon === 'reachable' ? 'verified' : daemon === 'unreachable' ? 'error' : 'waiting'}
            label={
              daemon === 'reachable'
                ? 'Daemon reachable'
                : daemon === 'unreachable'
                  ? 'Daemon unreachable'
                  : 'Checking daemon…'
            }
          />
          <Button variant="ghost" onClick={() => void load()}>
            Refresh
          </Button>
          {daemon === 'reachable' && report && (
            <Button
              variant="ghost"
              onClick={() => download('a2a-diagnostics.json', report)}
            >
              Export diagnostics
            </Button>
          )}
        </div>
        {daemon === 'unreachable' && error && <p className={styles.muted}>{error}</p>}
        {report && (
          <>
            <dl className={styles.meta}>
              <dt>Daemon version</dt>
              <dd className={styles.mono}>{report.daemon_version}</dd>
              <dt>Protocol</dt>
              <dd>v{report.protocol_version}</dd>
              <dt>Flow state</dt>
              <dd>{report.flow_state}</dd>
            </dl>
            <ul className={styles.items}>
              {report.hosts.map((host) => (
                <li key={host.id} className={styles.item}>
                  <StatusIndicator status={healthStatus(host.health)} label={host.health} />
                  <span className={styles.mono}>{host.id}</span>
                  {host.stale && <Badge tone="amber">last known</Badge>}
                  <span className={styles.muted}>
                    {host.used_slots}/{host.concurrency_limit} slots
                  </span>
                </li>
              ))}
            </ul>
          </>
        )}
      </Card>
      <Card>
        <h3 className={styles.subheading}>Credentials and telemetry</h3>
        <p className={styles.readonly}>
          Credentials are referenced by environment variable only; their values are never stored or
          exported. No telemetry is emitted.
        </p>
      </Card>
    </div>
  );
}

function AboutTab() {
  const [version, setVersion] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    getDiagnostics()
      .then((report) => {
        if (live) setVersion(report.daemon_version);
      })
      .catch(() => {
        // Version is best effort; the daemon may be unreachable.
      });
    return () => {
      live = false;
    };
  }, []);
  const appVersion = useMemo(() => version ?? 'unknown', [version]);
  return (
    <div className={styles.sections}>
      <Card>
        <h3 className={styles.subheading}>About</h3>
        <dl className={styles.meta}>
          <dt>Application</dt>
          <dd>A2A Studio</dd>
          <dt>Daemon version</dt>
          <dd className={styles.mono}>{appVersion}</dd>
        </dl>
      </Card>
    </div>
  );
}
