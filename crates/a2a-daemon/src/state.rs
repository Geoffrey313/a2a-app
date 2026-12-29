//! Shared daemon state: the service-owned engine, the durable store, the event
//! broadcast channel and the session registry.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use a2a_core::agents::{EngineKind, EngineProfile, Role, RoleAssignments};
use a2a_core::event_log::{EventStore, FileEventLog};
use a2a_core::flow_launch::{
    effective_roles, Decomposition, Failure, FailureCode, HostFacts, LaunchManifest, Occupancy,
    Preflight, PreflightReport, ResolvedSource, ReviewMode, WorkflowResolution,
};
use a2a_core::hosts::{
    health_from_probe, is_stale, Executor, Host, HostHealth, HostInput, HostKind, HostPatch,
    ProbeOutcome,
};
use a2a_core::multi_audit::MultiAuditRound;
use a2a_core::preferences::{Preferences, PreferencesPatch};
use a2a_core::projects::{
    HostPolicy, LaunchIntent, Project, ProjectError, ProjectInput, ProjectPatch, ProjectRegistry,
    ProjectStore, ProviderKind, Worktree, WorktreeInput, WorktreeOwner,
};
use a2a_core::review_cycle::{
    classify_writeback, ConclusionBlock, Phase, PhaseStatus as ReviewPhaseStatus, ReviewCycle,
    WritebackOutcome,
};
use a2a_core::sessions::{
    in_scope, reconcile, redact_secrets, session_in_scope, used_slots, Session as ExecSession,
};
use a2a_core::skills::Skill;
use a2a_core::spec::{LocalSpecProvider, SpecDocument, SpecError, SpecProvider};
use a2a_core::templates::VersionedTemplate;
use a2a_core::tickets::Ticket;
use a2a_core::workflow::{Command, CommandError, Engine, Event, EventKind, FlowState};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::agents_store::AgentsStore;
use crate::canonical_run::{CanonicalError, CanonicalRun, PendingDemandKind};
use crate::config::DaemonConfig;
use crate::control_store::{
    AckDecision, ControlAction, ControlCommand, ControlStatus, ControlStore,
};
use crate::dto::{
    ActionItem, AgentExport, ArbitrationReportView, ArtifactReadView, AttachedSpec, AuditRoundView,
    CancellationView, ConcludeOutcome, ControlActionView, ControlView, DiagnosticsReport,
    EditionView, EvidenceView, FlowCounts, FlowExport, FlowLaunchRequest, FlowRunView,
    HostDiagnostic, HostSummary, HostView, InventoryOutcome, LaunchOutcome, LeafReportView,
    LifecycleActionView, MultiAuditView, OverviewView, PendingDemand, PreflightView,
    RecoveryResult, RecoveryView, ReviewCycleView, ReviewPhaseView, RunArtifactsView,
    RunEventsView, RunRefView, SessionHandshake, SessionLogView, StateView, TemplateExport,
    WorkspaceExport, WritebackStateView, PROTOCOL_VERSION,
};
use crate::flow_store::{FlowRecord, FlowStatus, FlowStore};
use crate::herdr::{
    executor_installed, HerdrControl, HerdrError, OfflineHerdr, SocketHerdrControl,
};
use crate::hosts_store::{self, HostsStore};
use crate::preferences_store::{PreferencesStore, StoreError as PreferencesStoreError};
use crate::review_store::{Attachment, ConclusionRecord, ReviewStore, TraceOutcome};
use crate::sessions_store::{self, SessionsStore};
use crate::skills_store::SkillsStore;
use crate::templates_store::TemplatesStore;
use crate::tickets_store::{
    StoreError as TicketStoreError, TicketInput, TicketPatch, TicketsStore,
};

const EVENT_CHANNEL_CAPACITY: usize = 256;

/// Stable identity of the single flow the daemon currently manages, surfaced in
/// the state view so a ticket can be attached to the flow and listed back by it.
pub const LOCAL_FLOW_ID: &str = "local";

/// How long a host observation is considered current before it is shown as last
/// known (stale). Beyond this window the UI marks the state accordingly.
const HOST_FRESHNESS_TTL_MS: u64 = 60_000;

/// The maximum size, in bytes, of a served log read after redaction. A longer
/// read is truncated and flagged, so the response stays bounded.
const MAX_LOG_BYTES: usize = 256 * 1024;

/// How long a remote TCP reachability probe may take.
const REMOTE_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);
/// Budget for the read-only Git reconciliation a recovery read runs (D3).
const GIT_RECONCILE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// An opened UI session.
#[derive(Debug, Clone)]
pub struct Session {
    pub created_at_ms: u64,
}

/// Why a command submission was not applied.
#[derive(Debug)]
pub enum SubmitError {
    UnknownSession,
    Rejected(CommandError),
    Persist(io::Error),
}

/// How a run's required Git evidence stands at a recovery read (A2A-US-015 D3).
/// `Concordant`: the base pinned at attach still matches the run's current base.
/// `Divergent`: the base moved since attachment. `Unverifiable`: a required base
/// is missing, so the context cannot be reconciled at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GitEvidence {
    Concordant,
    Divergent,
    Unverifiable,
}

/// The authoritative control-recovery status of a run, decided under the engine
/// lock so a concurrent lifecycle commit cannot change the run's latest
/// committed control between the journal read and the receipt confirmation
/// (D1/§3bis). The recovery verdict rests on this, not on the projection alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ControlRecovery {
    /// The control journal could not be read to the end: nothing may be
    /// confirmed, and recovery cannot settle on an unverifiable control.
    Indeterminate,
    /// The run has no committed control action.
    Absent,
    /// The latest committed control action is not yet honored by a receipt.
    Pending,
    /// The latest committed control action is honored by a compatible receipt.
    Honored,
}

/// Why a run-scoped lifecycle control action (pause/resume/cancel) was refused.
/// The API layer maps each to a status.
#[derive(Debug)]
pub enum LifecycleError {
    /// The caller's session is not open.
    UnknownSession,
    /// No committed launched run has the requested id.
    UnknownRun,
    /// The submitted optimistic-lock version is not the run's current cursor.
    Stale { expected: u64 },
    /// Resume was refused because reconciliation is not complete for this run.
    ReconciliationIncomplete,
    /// The command is not allowed in the current state (or the flow is stopped).
    Rejected(CommandError),
    /// The control projection could not be persisted; the action did not commit.
    Persist,
    /// The journal append failed; the action did not commit.
    PersistIo(io::Error),
}

/// Why an execution host or session operation did not complete.
#[derive(Debug)]
pub enum ExecError {
    /// No host has the requested id.
    UnknownHost,
    /// No session has the requested id (an out-of-scope terminal has none).
    UnknownSession,
    /// The session's terminal is no longer within the host's A2A scope.
    OutOfScope,
    /// The host's executor has no log transport in this delivery.
    LogsUnsupported,
    /// The execution core could not be reached for a live read.
    CoreUnavailable(String),
    /// The probe could not run locally (the resolver was saturated); no host
    /// observation was made and the last known state is unchanged. Transient:
    /// the operator may retry.
    ProbeUnavailable,
    /// The candidate state could not be persisted; memory is unchanged.
    Persist(io::Error),
}

/// Cloneable handle to the daemon's shared state.
#[derive(Clone)]
pub struct AppState {
    inner: Arc<Inner>,
}

struct Inner {
    engine: Mutex<Engine>,
    store: Arc<dyn EventStore>,
    events_tx: broadcast::Sender<Event>,
    sessions: Mutex<HashMap<Uuid, Session>>,
    agents: AgentsStore,
    provider: LocalSpecProvider,
    attached: Mutex<Option<AttachedSpec>>,
    projects: Mutex<ProjectRegistry>,
    skills: SkillsStore,
    templates: TemplatesStore,
    tickets: TicketsStore,
    hosts: HostsStore,
    exec_sessions: SessionsStore,
    herdr: Arc<dyn HerdrControl>,
    flows: FlowStore,
    reviews: ReviewStore,
    preferences: PreferencesStore,
    control: ControlStore,
    /// Bytes the local event journal dropped repairing a partial tail at open
    /// (A2A-US-015 D3). Captured by the daemon bootstrap and surfaced in the
    /// recovery view so the operator sees that a restart repaired the journal.
    /// Zero in constructors that do not open a durable journal.
    journal_repaired_bytes: AtomicU64,
}

impl AppState {
    /// Build state around a restored engine and its durable store, with
    /// in-memory agents, an empty project registry and an in-memory skills
    /// store. Use the other constructors to inject prepared or persistent
    /// stores.
    pub fn new(engine: Engine, store: Arc<dyn EventStore>) -> Self {
        let available = [EngineKind::Claude, EngineKind::Codex, EngineKind::Qwen]
            .into_iter()
            .collect();
        Self::build(
            engine,
            store,
            AgentsStore::in_memory(available),
            ProjectRegistry::in_memory(),
            SkillsStore::in_memory(),
            TemplatesStore::in_memory(),
            TicketsStore::in_memory(),
        )
    }

    /// Build state with an explicit agents store, an empty project registry and
    /// in-memory skills and templates stores.
    pub fn new_with_agents(
        engine: Engine,
        store: Arc<dyn EventStore>,
        agents: AgentsStore,
    ) -> Self {
        Self::build(
            engine,
            store,
            agents,
            ProjectRegistry::in_memory(),
            SkillsStore::in_memory(),
            TemplatesStore::in_memory(),
            TicketsStore::in_memory(),
        )
    }

    /// Build state with an explicit project registry.
    pub fn new_with_projects(
        engine: Engine,
        store: Arc<dyn EventStore>,
        projects: ProjectRegistry,
    ) -> Self {
        let available = [EngineKind::Claude, EngineKind::Codex, EngineKind::Qwen]
            .into_iter()
            .collect();
        Self::build(
            engine,
            store,
            AgentsStore::in_memory(available),
            projects,
            SkillsStore::in_memory(),
            TemplatesStore::in_memory(),
            TicketsStore::in_memory(),
        )
    }

    /// Assemble the shared state with in-memory execution stores and no
    /// reachable execution core. Callers that need persistent execution stores
    /// or a real transport use [`AppState::build_full`].
    fn build(
        engine: Engine,
        store: Arc<dyn EventStore>,
        agents: AgentsStore,
        projects: ProjectRegistry,
        skills: SkillsStore,
        templates: TemplatesStore,
        tickets: TicketsStore,
    ) -> Self {
        Self::build_full(
            engine,
            store,
            agents,
            projects,
            skills,
            templates,
            tickets,
            HostsStore::in_memory(),
            SessionsStore::in_memory(),
            Arc::new(OfflineHerdr),
            FlowStore::in_memory(),
            ReviewStore::in_memory(),
            PreferencesStore::in_memory(),
            ControlStore::in_memory(),
        )
    }

    /// Assemble the shared state from its fully resolved parts, execution
    /// included.
    #[allow(clippy::too_many_arguments)]
    fn build_full(
        engine: Engine,
        store: Arc<dyn EventStore>,
        agents: AgentsStore,
        projects: ProjectRegistry,
        skills: SkillsStore,
        templates: TemplatesStore,
        tickets: TicketsStore,
        hosts: HostsStore,
        exec_sessions: SessionsStore,
        herdr: Arc<dyn HerdrControl>,
        flows: FlowStore,
        reviews: ReviewStore,
        preferences: PreferencesStore,
        control: ControlStore,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            inner: Arc::new(Inner {
                engine: Mutex::new(engine),
                store,
                events_tx,
                sessions: Mutex::new(HashMap::new()),
                agents,
                provider: LocalSpecProvider::new(),
                attached: Mutex::new(None),
                projects: Mutex::new(projects),
                skills,
                templates,
                tickets,
                hosts,
                exec_sessions,
                herdr,
                flows,
                reviews,
                preferences,
                control,
                journal_repaired_bytes: AtomicU64::new(0),
            }),
        }
    }

    /// Record the bytes the local journal repaired at open, from the daemon
    /// bootstrap's `FileEventLog::open` outcome, so recovery can report it.
    pub fn record_journal_repaired(&self, bytes: u64) {
        self.inner
            .journal_repaired_bytes
            .store(bytes, Ordering::Relaxed);
    }

    /// Build state with explicit execution stores and transport, used by tests
    /// that exercise host probing, session reconciliation and log reads.
    pub fn with_execution(
        engine: Engine,
        store: Arc<dyn EventStore>,
        hosts: HostsStore,
        exec_sessions: SessionsStore,
        herdr: Arc<dyn HerdrControl>,
    ) -> Self {
        let available = [EngineKind::Claude, EngineKind::Codex, EngineKind::Qwen]
            .into_iter()
            .collect();
        Self::build_full(
            engine,
            store,
            AgentsStore::in_memory(available),
            ProjectRegistry::in_memory(),
            SkillsStore::in_memory(),
            TemplatesStore::in_memory(),
            TicketsStore::in_memory(),
            hosts,
            exec_sessions,
            herdr,
            FlowStore::in_memory(),
            ReviewStore::in_memory(),
            PreferencesStore::in_memory(),
            ControlStore::in_memory(),
        )
    }

    /// The editable engine profiles and role assignments.
    pub fn agents(&self) -> &AgentsStore {
        &self.inner.agents
    }

    /// Whether a session is currently open.
    pub fn session_is_open(&self, session_id: Uuid) -> bool {
        self.inner
            .sessions
            .lock()
            .expect("sessions mutex poisoned")
            .contains_key(&session_id)
    }

    /// Resolve a local specification by its source locator.
    ///
    /// The file-system read runs on a blocking worker so a slow or large read
    /// does not stall the async reactor serving flow commands and events.
    pub async fn resolve_document(&self, source: String) -> Result<SpecDocument, SpecError> {
        let provider = self.inner.provider.clone();
        tokio::task::spawn_blocking(move || provider.resolve(&source))
            .await
            .map_err(|e| SpecError::Unreadable {
                reason: e.to_string(),
            })?
    }

    /// Resolve a locator to the final specification file path without reading
    /// its content, so a caller can scope that destination before any read.
    pub async fn locate_document(&self, source: String) -> Result<String, SpecError> {
        let provider = self.inner.provider.clone();
        tokio::task::spawn_blocking(move || provider.locate(&source))
            .await
            .map_err(|e| SpecError::Unreadable {
                reason: e.to_string(),
            })?
    }

    /// Resolve a launch's specification locator within the project repository
    /// and return its canonical in-repository path and content hash, or None if
    /// the destination escapes the repository, is missing, or is unreadable. The
    /// final Markdown file is scoped before any content read.
    async fn resolve_in_scope_source(
        &self,
        repository: &str,
        locator_input: &str,
    ) -> Option<(String, String)> {
        let scoped = scoped_source_path(repository, locator_input)?;
        let final_path = self.locate_document(scoped).await.ok()?;
        let in_scope = scoped_source_path(repository, &final_path)?;
        let doc = self.resolve_document(in_scope).await.ok()?;
        Some((doc.source, a2a_core::skills::content_hash(&doc.body)))
    }

    /// Resolve a specification and attach it to the flow, replacing any current
    /// attachment. The attachment is held in memory and resets on restart.
    pub async fn attach_spec(&self, source: String) -> Result<AttachedSpec, SpecError> {
        let document = self.resolve_document(source).await?;
        let title = document.display_title();
        let attached = AttachedSpec {
            id: document.id,
            title,
            source: document.source,
        };
        *self.inner.attached.lock().expect("attached mutex poisoned") = Some(attached.clone());
        Ok(attached)
    }

    /// The specification currently attached to the flow, if any.
    pub fn attached_spec(&self) -> Option<AttachedSpec> {
        self.inner
            .attached
            .lock()
            .expect("attached mutex poisoned")
            .clone()
    }

    /// The skills catalog and role bindings.
    pub fn skills(&self) -> &SkillsStore {
        &self.inner.skills
    }

    /// The workflow protocol templates and their immutable versions.
    pub fn templates(&self) -> &TemplatesStore {
        &self.inner.templates
    }

    /// Every ticket, or only those attached to `run_id` when one is given.
    pub fn list_tickets(&self, run_id: Option<&str>) -> Vec<Ticket> {
        self.inner.tickets.list(run_id)
    }

    /// One ticket by id.
    pub fn get_ticket(&self, id: &str) -> Option<Ticket> {
        self.inner.tickets.get(id)
    }

    /// Create a ticket (mutation). The optional flow link is validated against
    /// the flow identity this daemon serves before the store is touched.
    pub fn create_ticket(&self, input: TicketInput) -> Result<Ticket, TicketStoreError> {
        Self::ensure_known_flow(input.run_id.as_deref())?;
        self.inner.tickets.create(input, now_ms())
    }

    /// Update a ticket (mutation). A supplied flow link is validated against the
    /// served flow identity; a blank value still detaches the ticket.
    pub fn update_ticket(&self, id: &str, patch: TicketPatch) -> Result<Ticket, TicketStoreError> {
        Self::ensure_known_flow(patch.run_id.as_deref())?;
        self.inner.tickets.update(id, patch, now_ms())
    }

    /// Accept only a flow link this daemon serves. An absent or blank value is a
    /// detach and is allowed; any other value must equal the served flow id.
    fn ensure_known_flow(run_id: Option<&str>) -> Result<(), TicketStoreError> {
        if let Some(flow) = run_id {
            let trimmed = flow.trim();
            if !trimmed.is_empty() && trimmed != LOCAL_FLOW_ID {
                return Err(TicketStoreError::UnknownFlow {
                    flow: trimmed.to_string(),
                });
            }
        }
        Ok(())
    }

    /// Delete a ticket (mutation).
    pub fn delete_ticket(&self, id: &str) -> Result<(), TicketStoreError> {
        self.inner.tickets.delete(id)
    }

    /// Register a session and return the initial state snapshot.
    pub fn open_session(&self) -> SessionHandshake {
        let session_id = Uuid::new_v4();
        let (state, cursor) = {
            let engine = self.inner.engine.lock().expect("engine mutex poisoned");
            (engine.state(), engine.cursor())
        };
        self.inner
            .sessions
            .lock()
            .expect("sessions mutex poisoned")
            .insert(
                session_id,
                Session {
                    created_at_ms: now_ms(),
                },
            );
        SessionHandshake {
            session_id: session_id.to_string(),
            protocol_version: PROTOCOL_VERSION,
            state,
            cursor,
        }
    }

    /// Current flow state and cursor.
    pub fn state_view(&self) -> StateView {
        let engine = self.inner.engine.lock().expect("engine mutex poisoned");
        StateView {
            state: engine.state(),
            cursor: engine.cursor(),
            flow_id: LOCAL_FLOW_ID.to_string(),
        }
    }

    /// Validate and apply a command from an opened session.
    ///
    /// The event is persisted durably before the in-memory transition is
    /// committed, so a failed append leaves state and cursor untouched and the
    /// next command starts from the last confirmed state.
    pub fn submit(&self, session_id: Uuid, command: Command) -> Result<Event, SubmitError> {
        if !self
            .inner
            .sessions
            .lock()
            .expect("sessions mutex poisoned")
            .contains_key(&session_id)
        {
            return Err(SubmitError::UnknownSession);
        }
        let mut engine = self.inner.engine.lock().expect("engine mutex poisoned");
        let event = engine
            .prepare(command, now_ms())
            .map_err(SubmitError::Rejected)?;
        self.inner
            .store
            .append(&event)
            .map_err(SubmitError::Persist)?;
        engine
            .commit(&event)
            .expect("a prepared event always follows the cursor");
        let _ = self.inner.events_tx.send(event.clone());
        Ok(event)
    }

    /// A bounded, ordered page of confirmed events with seq greater than
    /// `cursor`: at most `limit`, read without loading the whole journal.
    pub fn events_since(&self, cursor: u64, limit: usize) -> io::Result<Vec<Event>> {
        self.inner.store.load_from(cursor, limit)
    }

    /// Subscribe to live events. Subscribe before reading the log to avoid a
    /// gap between the replayed history and the live stream.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.events_tx.subscribe()
    }

    /// Whether a session id is currently open. Project mutations require one.
    pub fn has_session(&self, session_id: Uuid) -> bool {
        self.inner
            .sessions
            .lock()
            .expect("sessions mutex poisoned")
            .contains_key(&session_id)
    }

    fn projects(&self) -> std::sync::MutexGuard<'_, ProjectRegistry> {
        self.inner.projects.lock().expect("projects mutex poisoned")
    }

    /// All projects.
    pub fn list_projects(&self) -> Vec<Project> {
        self.projects().list().to_vec()
    }

    /// One project by id.
    pub fn get_project(&self, id: &str) -> Result<Project, ProjectError> {
        self.projects().get(id).cloned()
    }

    /// Create a project (mutation).
    pub fn create_project(&self, input: ProjectInput) -> Result<Project, ProjectError> {
        self.projects().create(input, now_ms())
    }

    /// Import an existing local repository as a project (mutation).
    pub fn import_project(&self, input: ProjectInput) -> Result<Project, ProjectError> {
        self.projects().import(input, now_ms())
    }

    /// Update a project (mutation).
    pub fn update_project(&self, id: &str, patch: ProjectPatch) -> Result<Project, ProjectError> {
        self.projects().update(id, patch, now_ms())
    }

    /// Delete a project (mutation).
    pub fn delete_project(&self, id: &str) -> Result<(), ProjectError> {
        self.projects().delete(id)
    }

    /// Validate a project without mutating.
    pub fn validate_project(&self, id: &str) -> Result<(), ProjectError> {
        self.projects().validate(id)
    }

    /// Validate and produce the launch handoff for the New Flow entry.
    pub fn project_launch_intent(&self, id: &str) -> Result<LaunchIntent, ProjectError> {
        self.projects().launch_intent(id)
    }

    /// Attach a worktree to a flow or ticket (mutation).
    pub fn add_worktree(&self, id: &str, input: WorktreeInput) -> Result<Worktree, ProjectError> {
        self.projects().add_worktree(id, input)
    }

    /// Remove a worktree attached to the given owner (mutation).
    pub fn remove_worktree(
        &self,
        id: &str,
        name: &str,
        owner: &WorktreeOwner,
    ) -> Result<(), ProjectError> {
        self.projects().remove_worktree(id, name, owner)
    }

    // --- Execution hosts and sessions ---

    /// The host's stored sessions that still fall within its current A2A scope.
    /// A scope change or removal drops the sessions it no longer authorizes, so
    /// capacity and listings always reflect the scope as configured now.
    fn in_scope_sessions(&self, host: &Host) -> Vec<ExecSession> {
        let scope = host.a2a_scope.as_deref();
        self.inner
            .exec_sessions
            .by_host(&host.id)
            .into_iter()
            .filter(|s| session_in_scope(scope, s))
            .collect()
    }

    /// Build the UI view of a host: its record plus derived capacity. The used
    /// slots are counted only from sessions within the host's current scope.
    fn host_view(&self, host: Host, now: u64) -> HostView {
        let used = used_slots(&self.in_scope_sessions(&host));
        let stale = is_stale(host.observed_at_ms, now, HOST_FRESHNESS_TTL_MS);
        HostView {
            host,
            used_slots: used,
            stale,
        }
    }

    /// Every host with its derived capacity.
    pub fn list_host_views(&self) -> Vec<HostView> {
        let now = now_ms();
        self.inner
            .hosts
            .hosts()
            .into_iter()
            .map(|h| self.host_view(h, now))
            .collect()
    }

    /// One host view by id.
    pub fn get_host_view(&self, id: &str) -> Option<HostView> {
        self.inner
            .hosts
            .get(id)
            .map(|h| self.host_view(h, now_ms()))
    }

    /// The current application preferences.
    pub fn preferences(&self) -> Preferences {
        self.inner.preferences.get()
    }

    /// Apply a partial update to the application preferences.
    pub fn update_preferences(
        &self,
        patch: PreferencesPatch,
    ) -> Result<Preferences, PreferencesStoreError> {
        self.inner.preferences.update(patch)
    }

    /// A by-id diagnostic view of every registered host, with no free-text field.
    fn host_diagnostics(&self) -> Vec<HostDiagnostic> {
        self.list_host_views()
            .iter()
            .map(HostDiagnostic::from)
            .collect()
    }

    /// A diagnostic snapshot: build and protocol versions, the current flow
    /// state and cursor, and the by-id availability of every host. No host
    /// name, address, scope or reported version is included.
    pub fn diagnostics(&self) -> DiagnosticsReport {
        let state = self.state_view();
        let hosts = self.host_diagnostics();
        DiagnosticsReport {
            reachable: true,
            app: a2a_core::APP_NAME.to_string(),
            daemon_version: a2a_core::version().to_string(),
            protocol_version: PROTOCOL_VERSION,
            flow_state: state.state,
            cursor: state.cursor,
            host_count: hosts.len(),
            hosts,
            generated_at_ms: now_ms(),
        }
    }

    /// A portable workspace snapshot by stable identity and typed facts.
    ///
    /// Every entity is reduced to its generated id, enums, booleans, counts and
    /// timestamps. No free-text display field (name, model, label, description,
    /// address or path) is read, so a secret a user placed in one cannot leave
    /// through the export.
    pub fn export_workspace(&self) -> WorkspaceExport {
        let agents = self
            .agents()
            .profiles()
            .into_iter()
            .map(|p| AgentExport {
                secret_present: p
                    .secret_env
                    .as_ref()
                    .map(|name| std::env::var_os(name).is_some())
                    .unwrap_or(false),
                id: p.id,
                engine: p.engine,
            })
            .collect();
        let templates = self
            .templates()
            .list()
            .into_iter()
            .map(|t| TemplateExport {
                revision: t.versions.last().map(|v| v.revision).unwrap_or(0),
                version_count: t.versions.len() as u32,
                id: t.id,
            })
            .collect();
        let flows = self
            .list_flows()
            .into_iter()
            .map(|f| FlowExport {
                run_id: f.run_id,
                flow_id: f.flow_id,
                state: f.state,
                review_mode: f.review_mode,
                decomposition: f.decomposition,
            })
            .collect();
        WorkspaceExport {
            schema_version: 1,
            generated_at_ms: now_ms(),
            app: a2a_core::APP_NAME.to_string(),
            daemon_version: a2a_core::version().to_string(),
            preferences: self.preferences(),
            project_ids: self.list_projects().into_iter().map(|p| p.id).collect(),
            skill_ids: self.skills().skills().into_iter().map(|s| s.id).collect(),
            hosts: self.host_diagnostics(),
            agents,
            templates,
            flows,
        }
    }

    /// Register a host (mutation).
    pub fn create_host(&self, input: HostInput) -> Result<HostView, hosts_store::StoreError> {
        let host = self.inner.hosts.create(input)?;
        Ok(self.host_view(host, now_ms()))
    }

    /// Apply a partial update to a host's configuration (mutation).
    pub fn update_host(
        &self,
        id: &str,
        patch: HostPatch,
    ) -> Result<HostView, hosts_store::StoreError> {
        let host = self.inner.hosts.update(id, patch)?;
        Ok(self.host_view(host, now_ms()))
    }

    /// Test a host's execution service and record the observation.
    ///
    /// The probe is a bounded, read-only connection to an already-listening
    /// service: a local Herdr core's control socket or a remote address. It
    /// never starts a core and never launches a terminal. A host with no
    /// verification path is recorded as untested, a state distinct from any
    /// licensing outcome.
    pub async fn test_host(&self, id: &str) -> Result<HostView, ExecError> {
        let host = self.inner.hosts.get(id).ok_or(ExecError::UnknownHost)?;
        let herdr = self.inner.herdr.clone();
        let outcome = tokio::task::spawn_blocking(move || probe_host(&host, herdr.as_ref()))
            .await
            .map_err(|e| ExecError::CoreUnavailable(e.to_string()))?;
        // A locally refused probe made no observation of the host: keep the last
        // known state untouched and report a transient condition, so saturation is
        // never recorded as a reachability result.
        if matches!(outcome, ProbeOutcome::ProbeUnavailable) {
            return Err(ExecError::ProbeUnavailable);
        }
        let version = match &outcome {
            ProbeOutcome::Reachable { version } => version.clone(),
            _ => None,
        };
        let health = health_from_probe(&outcome);
        // A manual test is a health probe, not a session inventory: it records
        // health and version at the probe time but must not advance the
        // capacity-freshness time, so retained capacity stays last known.
        let updated = self
            .inner
            .hosts
            .record_probe(id, health, version, now_ms())
            .map_err(map_host_store_error)?;
        Ok(self.host_view(updated, now_ms()))
    }

    /// Every session currently within scope, across all hosts. A session whose
    /// host no longer authorizes it is not listed.
    pub fn list_sessions(&self) -> Vec<ExecSession> {
        let mut out = Vec::new();
        for host in self.inner.hosts.hosts() {
            out.extend(self.in_scope_sessions(&host));
        }
        out
    }

    /// One session by id, only if its host still authorizes it. An unknown or
    /// out-of-scope id is reported the same way, so the boundary stays opaque.
    pub fn get_session(&self, session_id: &str) -> Result<ExecSession, ExecError> {
        let session = self
            .inner
            .exec_sessions
            .get(session_id)
            .ok_or(ExecError::UnknownSession)?;
        let host = self
            .inner
            .hosts
            .get(&session.host_id)
            .ok_or(ExecError::UnknownSession)?;
        if !session_in_scope(host.a2a_scope.as_deref(), &session) {
            return Err(ExecError::UnknownSession);
        }
        Ok(session)
    }

    /// The sessions on a host, refreshing them from a live inventory when the
    /// host speaks a transport the daemon can read.
    ///
    /// Only terminals within the host's current A2A scope are ingested and
    /// returned, so a terminal the core lists outside the scope never becomes a
    /// session, and a scope change drops the sessions it no longer authorizes.
    /// A successful inventory records the host as connected; a failed one records
    /// it as unreachable and keeps the last known sessions, their last-seen times
    /// frozen, so the refresh reflects the loss without inventing fresh detail.
    pub async fn host_sessions(&self, id: &str) -> Result<Vec<ExecSession>, ExecError> {
        self.refresh_host_inventory(id).await.map(|(s, _)| s)
    }

    /// The host's sessions together with the outcome of this call's own
    /// inventory, so a caller that needs the freshness (a recovery read) learns
    /// it from the same call rather than from re-reading shared host health a
    /// concurrent inventory may have advanced.
    async fn refresh_host_inventory(
        &self,
        id: &str,
    ) -> Result<(Vec<ExecSession>, InventoryOutcome), ExecError> {
        let host = self.inner.hosts.get(id).ok_or(ExecError::UnknownHost)?;
        // Only a local Herdr host has a session inventory transport here.
        if !(host.kind == HostKind::Local && host.executor == Executor::Herdr) {
            return Ok((self.in_scope_sessions(&host), InventoryOutcome::NoTransport));
        }
        let herdr = self.inner.herdr.clone();
        let listed = tokio::task::spawn_blocking(move || herdr.list())
            .await
            .map_err(|e| ExecError::CoreUnavailable(e.to_string()))?;
        // Re-read the host after the await: a concurrent edit may have changed
        // its scope while the inventory was in flight. The configuration current
        // at publish time governs the result, not the one captured before the I/O.
        let host = self.inner.hosts.get(id).ok_or(ExecError::UnknownHost)?;
        let observations = match listed {
            Ok(observations) => observations,
            Err(_) => {
                // Inventory unavailable: mark the host unreachable without moving
                // its last successful observation time, so retained sessions and
                // capacity read as last known rather than freshly observed.
                let _ = self.inner.hosts.mark_health(id, HostHealth::Unreachable);
                return Ok((
                    self.in_scope_sessions(&host),
                    InventoryOutcome::ServedFromCache,
                ));
            }
        };
        let scope = host.a2a_scope.as_deref();
        let authorized: Vec<_> = observations
            .into_iter()
            .filter(|o| in_scope(scope, &o.labels))
            .collect();
        // Reconcile only over the prior sessions still in scope, so a narrowed
        // scope cannot carry a now-foreign session forward.
        let prior = self.in_scope_sessions(&host);
        let reconciled = reconcile(id, now_ms(), &prior, &authorized);
        self.inner
            .exec_sessions
            .replace_host(id, reconciled.clone())
            .map_err(map_sessions_store_error)?;
        // A successful inventory is a fresh observation that the core is up.
        let _ = self
            .inner
            .hosts
            .record_observation(id, HostHealth::Connected, None, now_ms());
        Ok((reconciled, InventoryOutcome::Observed))
    }

    /// A redacted read of a session's visible terminal screen.
    ///
    /// The session is resolved by id, so a terminal outside the host's scope,
    /// which was never ingested, has no session and cannot be read. The stored
    /// session is re-checked against the host's current scope, and before the
    /// read the live terminal's labels are re-checked too, so a terminal that has
    /// drifted out of scope is refused. The read is fixed to the visible screen
    /// by the transport; the output is redacted and size bounded, and any
    /// transport failure is reported with a controlled message that never carries
    /// core-side text.
    pub async fn session_logs(&self, session_id: &str) -> Result<SessionLogView, ExecError> {
        let session = self
            .inner
            .exec_sessions
            .get(session_id)
            .ok_or(ExecError::UnknownSession)?;
        let host = self
            .inner
            .hosts
            .get(&session.host_id)
            .ok_or(ExecError::UnknownSession)?;
        if !session_in_scope(host.a2a_scope.as_deref(), &session) {
            return Err(ExecError::UnknownSession);
        }
        if !(host.kind == HostKind::Local && host.executor == Executor::Herdr) {
            return Err(ExecError::LogsUnsupported);
        }
        let address = session.terminal_address.clone();
        let herdr = self.inner.herdr.clone();
        // First fetch only the live terminal's labels, so authorization can run
        // before any screen content is requested.
        let labels = {
            let herdr = herdr.clone();
            let address = address.clone();
            tokio::task::spawn_blocking(move || fetch_labels(herdr.as_ref(), &address))
                .await
                .map_err(|e| ExecError::CoreUnavailable(e.to_string()))??
        };
        // Authorize against the scope current now, using the live labels, BEFORE
        // the screen is read. A terminal that drifted out of scope, or a scope a
        // concurrent edit narrowed or cleared, is refused with no content read.
        let host = self
            .inner
            .hosts
            .get(&session.host_id)
            .ok_or(ExecError::UnknownSession)?;
        let scope = host.a2a_scope.as_deref();
        if !session_in_scope(scope, &session) {
            return Err(ExecError::UnknownSession);
        }
        if !in_scope(scope, &labels) {
            return Err(ExecError::OutOfScope);
        }
        // Only now read the visible screen.
        let text = {
            tokio::task::spawn_blocking(move || read_screen(herdr.as_ref(), &address))
                .await
                .map_err(|e| ExecError::CoreUnavailable(e.to_string()))??
        };
        // Re-check the current scope before returning: a concurrent edit during
        // the read refuses the already-read text rather than returning it stale.
        let host = self
            .inner
            .hosts
            .get(&session.host_id)
            .ok_or(ExecError::UnknownSession)?;
        let scope = host.a2a_scope.as_deref();
        if !session_in_scope(scope, &session) {
            return Err(ExecError::UnknownSession);
        }
        if !in_scope(scope, &labels) {
            return Err(ExecError::OutOfScope);
        }
        let redacted = redact_secrets(&text);
        let (text, truncated) = bound_text(redacted);
        Ok(SessionLogView { text, truncated })
    }

    // --- New Flow: preflight, dry run, launch, and Active Flows ---

    /// Run the launch preflight without any effect. Resolves the source and
    /// reads the stores, then evaluates the pure validator. A dry run calls
    /// exactly this, so it cannot change any state.
    pub async fn preflight_flow(&self, req: FlowLaunchRequest) -> Result<PreflightView, FlowError> {
        let facts = self.gather_launch_facts(req).await?;
        let occupancy = self.occupancy_for(&facts.manifest_key);
        Ok(self.preflight_view(&facts, occupancy))
    }

    /// Launch a flow: an atomic preflight, then a single durable commit. The
    /// `Started` event carries the run id, so the launch is matched to its exact
    /// event and never to a sequence a failed append may leave reusable. A
    /// replay of the same request returns the run already launched rather than
    /// starting a second one.
    pub async fn launch_flow(&self, req: FlowLaunchRequest) -> Result<LaunchOutcome, FlowError> {
        // A launch must carry the confirmation captured at a dry run. A request
        // without it was never prepared and is refused rather than silently
        // launched on the current resolution.
        let prepared = req.prepared_source.is_some();
        let facts = self.gather_launch_facts(req).await?;
        let now = now_ms();
        let run_id = Uuid::new_v4().to_string();
        // Every launch decision is serialized under the engine lock: the replay
        // lookup, the occupancy check and the single commit, so two concurrent
        // requests never decide on different states, and the `Started` is
        // broadcast in commit order like `submit`.
        let mut engine = self.inner.engine.lock().expect("engine mutex poisoned");
        // Idempotent replay: the same request already committed returns its run,
        // even if the source has since changed, because the launch already ran.
        // The committed record is chosen among all of the key's records, so an
        // earlier failed attempt never masks a later success.
        if let Some(existing) = self.committed_launch_for_key(&facts.manifest_key) {
            let state = engine.state();
            return Ok(LaunchOutcome {
                launched: true,
                run: Some(self.flow_run_view_with_state(&existing, state)),
                preflight: None,
            });
        }
        let occupancy = if engine.state() == FlowState::Idle {
            Occupancy::Available
        } else {
            Occupancy::OtherFlowActive
        };
        let mut report = facts.report(occupancy);
        if report.ok && !prepared {
            report.ok = false;
            report.failures.push(Failure::new(
                FailureCode::SourceChanged,
                "the launch was not prepared; run a dry run first",
            ));
        }
        if !report.ok {
            return Ok(LaunchOutcome {
                launched: false,
                run: None,
                preflight: Some(PreflightView {
                    ok: report.ok,
                    failures: report.failures,
                    resolved_source: facts.current_source.clone(),
                    manifest_key: facts.manifest_key.clone(),
                }),
            });
        }
        // The pending manifest is written before the append. The append is the
        // single durable commit; a crash before finalize still leaves the run
        // launched, derived from the journal. The `run_id` is carried on the
        // event, so only this launch's event can confirm this manifest.
        let event = engine
            .prepare_labeled(Command::Start, now, Some(run_id.clone()))
            .map_err(FlowError::Rejected)?;
        let record = FlowRecord {
            run_id: run_id.clone(),
            key: facts.manifest_key.clone(),
            launch_seq: event.seq,
            manifest: facts.manifest.clone(),
            status: FlowStatus::Pending,
            created_at_ms: now,
        };
        self.inner
            .flows
            .put_pending(record.clone())
            .map_err(flow_store_error)?;
        self.inner
            .store
            .append(&event)
            .map_err(FlowError::Persist)?;
        engine
            .commit(&event)
            .expect("a prepared event always follows the cursor");
        // Broadcast under the lock, so a concurrent command cannot publish the
        // next sequence before this `Started` reaches subscribers in order.
        let _ = self.inner.events_tx.send(event.clone());
        let state = engine.state();
        drop(engine);
        // Finalizing the status is cosmetic and off the critical path: the
        // launched outcome is derived from the journal, so a failed finalize
        // does not change it.
        let _ = self.inner.flows.set_status(&run_id, FlowStatus::Launched);
        Ok(LaunchOutcome {
            launched: true,
            run: Some(self.flow_run_view_with_state(&record, state)),
            preflight: None,
        })
    }

    /// The committed record for a key, chosen among all of the key's records so
    /// an earlier failed attempt never hides a later success. Does not lock the
    /// engine, so a caller may hold that lock.
    fn committed_launch_for_key(&self, key: &str) -> Option<FlowRecord> {
        self.inner
            .flows
            .records_for_key(key)
            .into_iter()
            .find(|r| self.launch_committed(r))
    }

    /// Every launched flow, for the Active Flows view. A record is listed only
    /// when the journal holds its committing `Started`; its state is the
    /// engine's current state.
    pub fn list_flows(&self) -> Vec<FlowRunView> {
        self.inner
            .flows
            .runs()
            .into_iter()
            .filter(|r| self.launch_committed(r))
            .map(|r| self.flow_run_view(&r))
            .collect()
    }

    /// The committed record for a run id, or None when the run is unknown or its
    /// launch never committed.
    fn committed_flow(&self, run_id: &str) -> Option<FlowRecord> {
        self.inner
            .flows
            .get(run_id)
            .filter(|r| self.launch_committed(r))
    }

    fn is_single_us(manifest: &LaunchManifest) -> bool {
        manifest.review_mode == ReviewMode::Single && manifest.decomposition == Decomposition::Us
    }

    fn is_multi_us(manifest: &LaunchManifest) -> bool {
        manifest.review_mode == ReviewMode::Multi && manifest.decomposition == Decomposition::Us
    }

    /// Whether the flow is us-decomposed (single or multi), the topologies the
    /// review features attach. Tickets decomposition stays out of scope.
    fn is_us(manifest: &LaunchManifest) -> bool {
        manifest.decomposition == Decomposition::Us
            && (manifest.review_mode == ReviewMode::Single
                || manifest.review_mode == ReviewMode::Multi)
    }

    /// Bind an application flow to a canonical harness run directory. The
    /// binding is verified by content: the run's frozen requirements snapshot
    /// must re-hash to the launch-pinned `spec_sha256`, and the canonical
    /// identifiers (repository, project, base, topology) must agree. The run
    /// directory is confined under the authorized host root. Returns the derived
    /// cycle on success.
    pub fn attach_run(
        &self,
        app_run_id: &str,
        run_directory: &str,
    ) -> Result<ReviewCycleView, ReviewError> {
        let record = self
            .committed_flow(app_run_id)
            .ok_or(ReviewError::UnknownRun)?;
        // Only us-decomposed flows attach, in single or multi mode. Tickets
        // decomposition stays out of scope.
        if !Self::is_us(&record.manifest) {
            return Err(ReviewError::UnsupportedTopology);
        }
        let root = std::fs::canonicalize(run_directory).map_err(|_| ReviewError::PathNotAllowed)?;
        let project_name = {
            let projects = self.inner.projects.lock().expect("projects mutex poisoned");
            if !projects.path_in_scope(&root) {
                return Err(ReviewError::PathNotAllowed);
            }
            projects
                .get(&record.manifest.source.project_id)
                .ok()
                .map(|p| p.name.clone())
        };
        let run = CanonicalRun::load(&root)?;
        if !run.is_us() {
            return Err(ReviewError::UnsupportedTopology);
        }
        // The flow and the canonical run must share the exact topology, so a flow
        // launched single is never bound to a multi run or the reverse.
        if run.review_mode() != record.manifest.review_mode.as_str()
            || run.decomposition() != record.manifest.decomposition.as_str()
        {
            return Err(ReviewError::AttachMismatch(
                "review topology differs".into(),
            ));
        }
        let src = &record.manifest.source;
        let launcher = run.launcher();
        if !same_path(&launcher.repository, &src.repository) {
            return Err(ReviewError::AttachMismatch("repository differs".into()));
        }
        // The harness names the project; the manifest carries its id. Bind them
        // through the registry: the launcher's project name must be the name of
        // the flow's project.
        if project_name.as_deref() != Some(launcher.project.as_str()) {
            return Err(ReviewError::AttachMismatch("project differs".into()));
        }
        if launcher.base_branch != src.base_branch {
            return Err(ReviewError::AttachMismatch("base branch differs".into()));
        }
        if let (Some(run_base), Some(src_base)) =
            (run.state().git_base_sha(), src.base_sha.as_deref())
        {
            if run_base != src_base {
                return Err(ReviewError::AttachMismatch("base commit differs".into()));
            }
        }
        let frozen = run.frozen_requirements_hash()?;
        if frozen != src.spec_sha256 {
            return Err(ReviewError::AttachMismatch(
                "frozen requirements content does not match the launch-pinned source".into(),
            ));
        }
        // Pin the canonical run id, so a later read can tell this run from one
        // that reused the directory after archival.
        let canonical_run_id = run
            .run_id()
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| ReviewError::AttachMismatch("canonical run has no run id".into()))?
            .to_string();
        // Validate the candidate fully BEFORE any durable effect: reading the
        // cycle fails on a missing-but-inconsistent plan or unreadable evidence.
        // So a refused candidate never replaces the attachment or drops a trace.
        let repo = Path::new(&record.manifest.source.repository);
        run.cycle_inputs(repo)?;
        // A multi run must also read as a multi-audit projection before any
        // durable effect, so a malformed review-local journal is refused here.
        if run.is_multi_us() {
            run.multi_audit(repo)?;
        }

        // Re-pointing a flow at a different canonical run is refused, not silently
        // swapped. The store compares and inserts under one lock, so the decision
        // and the write cannot be split by a concurrent bind: two concurrent
        // binds to distinct runs can never both succeed and strand a conclusion
        // on a changed attachment. Re-binding to the same run is idempotent;
        // rebinding to another is a human recovery action.
        let outcome = self
            .inner
            .reviews
            .attach(Attachment {
                app_run_id: app_run_id.to_string(),
                run_directory: root.to_string_lossy().into_owned(),
                canonical_run_id,
                outline_document_id: run.authorized_target().to_string(),
                base_sha: run.state().git_base_sha().map(str::to_string),
                attached_at_ms: now_ms(),
            })
            .map_err(persist_error)?;
        if outcome == crate::review_store::AttachOutcome::Conflict {
            return Err(ReviewError::AttachMismatch(
                "the flow is already attached to a different canonical run".into(),
            ));
        }
        self.flow_cycle(app_run_id)
    }

    /// Re-open an attached canonical run, revalidating on every read: the
    /// directory must still be within the authorized root, still hold the pinned
    /// run id, and still carry the pinned Outline document. A directory reused by
    /// another run, moved out of scope, or re-pointed at another target is
    /// refused rather than read as the attached run.
    fn reopen_attached(&self, att: &Attachment) -> Result<CanonicalRun, ReviewError> {
        {
            let projects = self.inner.projects.lock().expect("projects mutex poisoned");
            if !projects.path_in_scope(Path::new(&att.run_directory)) {
                return Err(ReviewError::PathNotAllowed);
            }
        }
        let run = CanonicalRun::load(Path::new(&att.run_directory))?;
        if run.run_id() != Some(att.canonical_run_id.as_str()) {
            return Err(ReviewError::AttachMismatch(
                "the attached run directory no longer holds the pinned run".into(),
            ));
        }
        if run.authorized_target() != att.outline_document_id {
            return Err(ReviewError::AttachMismatch(
                "the attached run no longer pins the authorized Outline document".into(),
            ));
        }
        Ok(run)
    }

    /// Derive the single review cycle of a run from its attached canonical run
    /// An unsupported topology or an unattached flow returns a view
    /// that says so rather than an error, so the UI can guide the user.
    pub fn flow_cycle(&self, app_run_id: &str) -> Result<ReviewCycleView, ReviewError> {
        let record = self
            .committed_flow(app_run_id)
            .ok_or(ReviewError::UnknownRun)?;
        let view = self.flow_run_view(&record);
        let supported = Self::is_single_us(&record.manifest);
        let attachment = self.inner.reviews.attachment(app_run_id);

        let mut cycle_view = ReviewCycleView {
            app_run_id: app_run_id.to_string(),
            flow_id: view.flow_id.clone(),
            attached: false,
            run_directory: None,
            review_mode: view.review_mode,
            decomposition: view.decomposition,
            supported,
            concluded: false,
            conclusion_ready: false,
            phases: Vec::new(),
            blocks: Vec::new(),
            writeback: WritebackStateView {
                enabled: false,
                authorized_target: None,
                outcome: "unknown".to_string(),
                outline_revision: None,
                published_document: None,
            },
        };

        let (Some(att), true) = (attachment, supported) else {
            return Ok(cycle_view);
        };

        let run = self.reopen_attached(&att)?;
        let repo = Path::new(&record.manifest.source.repository);
        let inputs = run.cycle_inputs(repo)?;
        let cycle = ReviewCycle::from_inputs(inputs);
        let conclusion = cycle.conclusion();
        let (conclusion_ready, blocks) = match &conclusion {
            Ok(_) => (true, Vec::new()),
            Err(b) => (false, b.iter().map(|x| x.code().to_string()).collect()),
        };

        // The writeback result is correlated to the current approved audit, and
        // that audit must be the exact approval the projection concludes on (same
        // request), so a historical, unrelated, or different-request event can
        // never read as this run's writeback.
        let approved = current_approval(&run, repo, &cycle)?;
        let (approved_commit, audit_event_id) = match &approved {
            Some(a) => (Some(a.commit.as_str()), Some(a.verdict_event_id.as_str())),
            None => (None, None),
        };
        let wb_result = run.writeback_result(approved_commit, audit_event_id)?;
        let wb_outcome = classify_writeback(run.writeback_policy(), &wb_result);
        let wb_event = run.correlated_writeback_event(audit_event_id);
        let (outline_revision, published_document) = match &wb_outcome {
            WritebackOutcome::Verified { revision, document } => (*revision, document.clone()),
            _ => (None, None),
        };

        // Concluded only when a stored trace matches this run's identity, current
        // chain, approved commit and the exact validated writeback event: a trace
        // from a superseded chain or a changed writeback never shows here.
        let concluded = conclusion.as_ref().is_ok_and(|c| {
            self.inner
                .reviews
                .conclusion(app_run_id)
                .is_some_and(|t| trace_matches(&t, c, &att, &wb_outcome, wb_event.as_deref()))
        });

        cycle_view.attached = true;
        cycle_view.run_directory = Some(att.run_directory.clone());
        cycle_view.concluded = concluded;
        cycle_view.conclusion_ready = conclusion_ready;
        cycle_view.blocks = blocks;
        cycle_view.phases = build_phase_views(&cycle, &wb_outcome);
        cycle_view.writeback = WritebackStateView {
            enabled: run.launcher().outline_auto_writeback,
            authorized_target: Some(run.authorized_target().to_string()),
            outcome: wb_outcome.code().to_string(),
            outline_revision,
            published_document,
        };
        Ok(cycle_view)
    }

    /// Derive the multi-audit projection of a run from its attached canonical
    /// run (protocol section 10). An unsupported topology (not multi/us) or an
    /// unattached flow returns a view that says so rather than an error, so the
    /// Reviews section can offer its own attach affordance and guide the user.
    pub fn flow_audits(&self, app_run_id: &str) -> Result<MultiAuditView, ReviewError> {
        let record = self
            .committed_flow(app_run_id)
            .ok_or(ReviewError::UnknownRun)?;
        let view = self.flow_run_view(&record);
        let supported = Self::is_multi_us(&record.manifest);
        let attachment = self.inner.reviews.attachment(app_run_id);

        let mut audit_view = MultiAuditView {
            app_run_id: app_run_id.to_string(),
            flow_id: view.flow_id.clone(),
            attached: false,
            run_directory: None,
            review_mode: view.review_mode,
            decomposition: view.decomposition,
            supported,
            rounds: Vec::new(),
        };

        let (Some(att), true) = (attachment, supported) else {
            return Ok(audit_view);
        };

        let run = self.reopen_attached(&att)?;
        // The attached run's topology must still be multi/us.
        if !run.is_multi_us() {
            return Ok(audit_view);
        }
        let repo = Path::new(&record.manifest.source.repository);
        let multi = run.multi_audit(repo)?;

        audit_view.attached = true;
        audit_view.run_directory = Some(att.run_directory.clone());
        audit_view.rounds = multi.rounds().iter().map(build_audit_round_view).collect();
        Ok(audit_view)
    }

    /// The projected event journal of an attached run (L3). An
    /// unattached or unsupported flow returns an empty, `attached: false` view
    /// rather than an error, so the UI can say so. A directory moved out of
    /// scope, reused by another run, or re-pointed at another target is refused
    /// through [`Self::reopen_attached`].
    pub fn flow_events(&self, app_run_id: &str) -> Result<RunEventsView, ReviewError> {
        let record = self
            .committed_flow(app_run_id)
            .ok_or(ReviewError::UnknownRun)?;
        let (Some(att), true) = (
            self.inner.reviews.attachment(app_run_id),
            Self::is_single_us(&record.manifest),
        ) else {
            return Ok(RunEventsView {
                app_run_id: app_run_id.to_string(),
                attached: false,
                events: Vec::new(),
                truncated: false,
            });
        };
        let run = self.reopen_attached(&att)?;
        Ok(run.run_events(app_run_id))
    }

    /// The curated artifact index of an attached run (L3). Behaves
    /// like [`Self::flow_events`] for an unattached or unsupported flow.
    pub fn flow_artifacts(&self, app_run_id: &str) -> Result<RunArtifactsView, ReviewError> {
        let record = self
            .committed_flow(app_run_id)
            .ok_or(ReviewError::UnknownRun)?;
        let (Some(att), true) = (
            self.inner.reviews.attachment(app_run_id),
            Self::is_single_us(&record.manifest),
        ) else {
            return Ok(RunArtifactsView {
                app_run_id: app_run_id.to_string(),
                attached: false,
                items: Vec::new(),
            });
        };
        let run = self.reopen_attached(&att)?;
        Ok(run.artifacts(app_run_id))
    }

    /// Open one artifact of an attached run under the per-class content rule
    ///. A flow that is unattached, unsupported, or whose reopen fails
    /// safely returns an `unavailable` read: no body is ever transmitted.
    pub fn read_artifact(
        &self,
        app_run_id: &str,
        artifact_ref: &str,
    ) -> Result<ArtifactReadView, ReviewError> {
        let record = self
            .committed_flow(app_run_id)
            .ok_or(ReviewError::UnknownRun)?;
        let (Some(att), true) = (
            self.inner.reviews.attachment(app_run_id),
            Self::is_single_us(&record.manifest),
        ) else {
            return Ok(unavailable_artifact(
                app_run_id,
                artifact_ref,
                "the flow is not attached to a canonical run",
            ));
        };
        match self.reopen_attached(&att) {
            Ok(run) => Ok(run.read_artifact(app_run_id, artifact_ref)),
            Err(ReviewError::Canonical(_))
            | Err(ReviewError::AttachMismatch(_))
            | Err(ReviewError::PathNotAllowed) => Ok(unavailable_artifact(
                app_run_id,
                artifact_ref,
                "the attached run cannot be opened safely",
            )),
            Err(e) => Err(e),
        }
    }

    /// The Overview aggregate (L1). Composed from flow records and
    /// cheap per-run canonical status reads. This frequent path never resolves
    /// Git: the action-required signal comes from the attached run's canonical
    /// `status` read through [`Self::reopen_attached`] (attachment, confinement
    /// and bounds reused, but no `cycle_inputs`), so an Overview refresh is
    /// bounded to the attached runs and a handful of bounded file reads each
    ///.
    pub fn overview(&self) -> OverviewView {
        let engine_state = self
            .inner
            .engine
            .lock()
            .expect("engine mutex poisoned")
            .state();
        let records: Vec<FlowRecord> = self
            .inner
            .flows
            .runs()
            .into_iter()
            .filter(|r| self.launch_committed(r))
            .collect();
        let views: Vec<FlowRunView> = records
            .iter()
            .map(|r| self.flow_run_view_with_state(r, engine_state))
            .collect();

        let mut flows = FlowCounts {
            total: views.len() as u32,
            ..Default::default()
        };
        for v in &views {
            match v.state {
                FlowState::Idle => flows.idle += 1,
                FlowState::Running => flows.running += 1,
                FlowState::Paused => flows.paused += 1,
                FlowState::Stopped => flows.stopped += 1,
            }
        }

        // Action required: a canonical actionable status of an attached run, read
        // cheaply (no Git). An attached run that will not reopen needs attention.
        let mut action_required: Vec<ActionItem> = Vec::new();
        for v in &views {
            let Some(att) = self.inner.reviews.attachment(&v.run_id) else {
                continue;
            };
            match self.reopen_attached(&att) {
                Ok(run) => {
                    let status = run.status();
                    let reason = match status {
                        "BLOCKED" => Some("blocked"),
                        "FIXING" => Some("changes_requested"),
                        _ => None,
                    };
                    if let Some(reason) = reason {
                        action_required.push(ActionItem {
                            run_id: v.run_id.clone(),
                            project_id: v.project_id.clone(),
                            reason: reason.to_string(),
                            status_label: status.to_string(),
                        });
                    }
                }
                Err(_) => action_required.push(ActionItem {
                    run_id: v.run_id.clone(),
                    project_id: v.project_id.clone(),
                    reason: "unavailable".to_string(),
                    status_label: String::new(),
                }),
            }
        }
        // A paused engine surfaces one paused item for the most recent committed
        // flow not already flagged, so pause is visible without marking every
        // historical run paused (the engine state is shared, not per-run).
        if engine_state == FlowState::Paused {
            if let Some(v) = views.iter().max_by_key(|v| v.launched_at_ms) {
                if !action_required.iter().any(|a| a.run_id == v.run_id) {
                    action_required.push(ActionItem {
                        run_id: v.run_id.clone(),
                        project_id: v.project_id.clone(),
                        reason: "paused".to_string(),
                        status_label: "PAUSED".to_string(),
                    });
                }
            }
        }

        let in_progress: Vec<RunRefView> = views
            .iter()
            .filter(|v| v.state == FlowState::Running)
            .map(run_ref)
            .collect();
        let mut recent_src = views.clone();
        recent_src.sort_by_key(|a| std::cmp::Reverse(a.launched_at_ms));
        let recent: Vec<RunRefView> = recent_src
            .iter()
            .take(OVERVIEW_RECENT)
            .map(run_ref)
            .collect();

        let host_views = self.list_host_views();
        let mut hosts = HostSummary {
            total: host_views.len() as u32,
            ..Default::default()
        };
        for h in &host_views {
            match h.host.health {
                a2a_core::hosts::HostHealth::Connected => hosts.connected += 1,
                a2a_core::hosts::HostHealth::Unreachable | a2a_core::hosts::HostHealth::Offline => {
                    hosts.unreachable += 1
                }
                _ => {}
            }
            if h.stale {
                hosts.stale += 1;
            }
        }

        let sessions_working = self
            .list_sessions()
            .iter()
            .filter(|s| s.state == a2a_core::sessions::SessionState::Working)
            .count() as u32;

        OverviewView {
            flows,
            action_required,
            in_progress,
            recent,
            hosts,
            sessions_working,
            edition: EditionView {
                name: "Local".to_string(),
                mode: "local-first".to_string(),
                integrated: true,
                note: "Local execution. Integrated does not mean deployed.".to_string(),
            },
        }
    }

    /// Conclude a run by verifying the canonical writeback result and recording
    /// a local trace. The daemon never publishes to Outline: the harness
    /// is the sole executor. A required-but-absent writeback is pending and is
    /// not concluded.
    pub fn conclude_flow(
        &self,
        app_run_id: &str,
        target: &str,
    ) -> Result<ConcludeOutcome, ReviewError> {
        let record = self
            .committed_flow(app_run_id)
            .ok_or(ReviewError::UnknownRun)?;
        if !Self::is_single_us(&record.manifest) {
            return Err(ReviewError::UnsupportedTopology);
        }
        let att = self
            .inner
            .reviews
            .attachment(app_run_id)
            .ok_or(ReviewError::NotAttached)?;
        let run = self.reopen_attached(&att)?;
        let repo = Path::new(&record.manifest.source.repository);
        let inputs = run.cycle_inputs(repo)?;
        let cycle = ReviewCycle::from_inputs(inputs);
        let conclusion = cycle.conclusion().map_err(ReviewError::CannotConclude)?;

        let authorized = run.authorized_target().to_string();
        if target != authorized {
            return Err(ReviewError::WritebackUnauthorized);
        }
        let policy = run.writeback_policy();
        // Correlate the writeback result to the exact approved audit and commit,
        // and only to the approval the projection concludes on (same request); an
        // absent, historical, or different-request event never confirms.
        let approved = current_approval(&run, repo, &cycle)?;
        let (approved_commit, audit_event_id) = match &approved {
            Some(a) => (Some(a.commit.as_str()), Some(a.verdict_event_id.as_str())),
            None => (None, None),
        };
        let wb_result = run.writeback_result(approved_commit, audit_event_id)?;
        let wb_event = run.correlated_writeback_event(audit_event_id);
        let (outcome, writeback_str) = match classify_writeback(policy, &wb_result) {
            WritebackOutcome::Verified { revision, document } => (
                TraceOutcome::Verified {
                    outline_revision: revision,
                    published_document: document,
                },
                "verified",
            ),
            WritebackOutcome::Skipped => (TraceOutcome::Skipped, "skipped"),
            WritebackOutcome::Pending => return Err(ReviewError::WritebackPending),
            // A canonical result that targeted another document is a D2 violation:
            // refuse it as unauthorized rather than report a plain failure.
            WritebackOutcome::WrongTarget => return Err(ReviewError::WritebackUnauthorized),
            WritebackOutcome::Failed | WritebackOutcome::Unknown => {
                return Err(ReviewError::WritebackFailed)
            }
        };

        self.inner
            .reviews
            .put_conclusion(ConclusionRecord {
                app_run_id: app_run_id.to_string(),
                run_directory: att.run_directory.clone(),
                canonical_run_id: att.canonical_run_id.clone(),
                approved_commit: conclusion.approved_commit.clone(),
                approval_report_ref: conclusion.approval_report_ref.clone(),
                approval_report_sha256: conclusion.approval_report_sha256.clone(),
                requirements_sha256: conclusion.chain.requirements_sha256.clone(),
                plan_revision: conclusion.chain.plan_revision,
                plan_sha256: conclusion.chain.plan_sha256.clone(),
                outline_target: authorized,
                writeback_event_id: wb_event,
                outcome,
                concluded_at_ms: now_ms(),
            })
            .map_err(persist_error)?;

        // Re-read the trace to confirm it persisted before reporting a
        // conclusion.
        let stored = self.inner.reviews.conclusion(app_run_id).ok_or_else(|| {
            ReviewError::Persist(io::Error::other("conclusion trace did not persist"))
        })?;

        Ok(ConcludeOutcome {
            concluded: true,
            approved_commit: Some(stored.approved_commit),
            writeback: writeback_str.to_string(),
            blocks: Vec::new(),
            refusal: None,
        })
    }

    /// At startup, mark aborted any pending manifest whose committing event is
    /// absent, so an interrupted launch is never shown as a run.
    pub fn reconcile_launches(&self) {
        for record in self.inner.flows.runs() {
            if record.status != FlowStatus::Aborted && !self.launch_committed(&record) {
                let _ = self
                    .inner
                    .flows
                    .set_status(&record.run_id, FlowStatus::Aborted);
            }
        }
    }

    /// Whether the journal holds the exact `Started` that commits a record: an
    /// event at the recorded sequence whose `launch_id` is the record's run id.
    /// The sequence only locates the event; the id decides.
    fn launch_committed(&self, record: &FlowRecord) -> bool {
        let before = record.launch_seq.saturating_sub(1);
        match self.events_since(before, 1) {
            Ok(events) => events.first().is_some_and(|e| {
                e.seq == record.launch_seq
                    && e.kind == EventKind::Started
                    && e.launch_id.as_deref() == Some(record.run_id.as_str())
            }),
            Err(_) => false,
        }
    }

    /// At startup, reconcile the control-action projection against the journal,
    /// mirroring [`AppState::reconcile_launches`]. The journal, not the
    /// possibly-unwritten projection, is the authority: a pending record whose
    /// committing lifecycle event is absent never applied and is marked
    /// `Aborted`; a pending record whose event is present is committed at the
    /// event's own sequence; a committed record whose event vanished is aborted.
    /// Because the projection is always written pending before the append, a
    /// committed event never lacks a record, so no record is fabricated here.
    pub fn reconcile_control_actions(&self) {
        for action in self.inner.control.actions() {
            match action.status {
                ControlStatus::Pending
                | ControlStatus::Accepted
                | ControlStatus::NeedsReconciliation => {
                    match self.control_event_seq(&action.action_id) {
                        Ok(Some(seq)) => {
                            if action.applicable_at_cursor != Some(seq) {
                                let _ = self.inner.control.set_committed(&action.action_id, seq);
                            }
                        }
                        Ok(None) => {
                            // Proven absent by a complete scan: a prepared write
                            // whose append never happened. At startup no commit is
                            // in flight, so this abort is safe.
                            let _ = self
                                .inner
                                .control
                                .set_status(&action.action_id, ControlStatus::Aborted);
                        }
                        Err(_) => {
                            // The journal could not be read to the end: absence is
                            // not proven, so the durable status is preserved and
                            // nothing is aborted from a partial read.
                        }
                    }
                }
                ControlStatus::Succeeded | ControlStatus::Superseded | ControlStatus::Aborted => {}
            }
        }
        // The journal is the authority: a committed lifecycle event whose
        // projection row is missing (an append that outlived its side write)
        // must still restore the action and its run binding (D1). The event
        // carries both the action id and, in launch_id, the run it targets, so
        // the row is rebuilt and re-reconciled from the commit alone.
        let _ = self.rebuild_control_actions_from_journal();
    }

    /// Bring the projection in line with the journal on a read path, without
    /// ever aborting. Commit any action the journal shows committed, reactivating
    /// a row an earlier pass wrongly aborted, and rebuild a committed action the
    /// projection is missing. It never marks an action `Aborted`: proving a
    /// prepared action never appended is reserved for startup reconciliation,
    /// where no commit can be in flight, so a concurrent read during a commit
    /// window can never abort an action whose append then lands (D1/§3bis).
    /// Returns the journal-read outcome, so a caller can refuse to publish from
    /// an incomplete read instead of trusting a partial prefix.
    fn refresh_control_from_journal(&self) -> io::Result<()> {
        for action in self.inner.control.actions() {
            if matches!(
                action.status,
                ControlStatus::Succeeded | ControlStatus::Superseded
            ) {
                continue;
            }
            if let Some(seq) = self.control_event_seq(&action.action_id)? {
                if action.applicable_at_cursor != Some(seq)
                    || action.status == ControlStatus::Aborted
                {
                    let _ = self.inner.control.set_committed(&action.action_id, seq);
                }
            }
        }
        self.rebuild_control_actions_from_journal()
    }

    /// Rebuild any committed control action the projection is missing, reading
    /// the run binding and command from the journal. Idempotent: an action
    /// already projected is left untouched, so this never double-applies.
    fn rebuild_control_actions_from_journal(&self) -> io::Result<()> {
        let mut cursor = 0u64;
        loop {
            let events = self.events_since(cursor, 256)?;
            if events.is_empty() {
                return Ok(());
            }
            for event in &events {
                let (Some(action_id), Some(run_id)) =
                    (event.action_id.as_deref(), event.launch_id.as_deref())
                else {
                    continue;
                };
                let Some(command) = control_command_of(event.kind) else {
                    continue;
                };
                if self.inner.control.get(action_id).is_some() {
                    continue;
                }
                let rebuilt = ControlAction {
                    action_id: action_id.to_string(),
                    run_id: run_id.to_string(),
                    command,
                    requested_cursor: event.seq.saturating_sub(1),
                    applicable_at_cursor: None,
                    status: ControlStatus::Pending,
                    receiver_ack: None,
                    created_at_ms: event.at_ms,
                };
                if self.inner.control.put_pending(rebuilt).is_ok() {
                    let _ = self.inner.control.set_committed(action_id, event.seq);
                }
            }
            cursor = match events.last() {
                Some(last) => last.seq,
                None => return Ok(()),
            };
        }
    }

    /// Locate the committed lifecycle event carrying `action_id` in the journal,
    /// as a tri-state: `Ok(Some(seq))` found at that sequence, `Ok(None)` proven
    /// absent by a complete scan, `Err` when the journal could not be read to the
    /// end. The caller must not read `Err` as absence: a partial read never
    /// proves an action never committed, so it must never trigger an abort.
    fn control_event_seq(&self, action_id: &str) -> io::Result<Option<u64>> {
        let mut cursor = 0u64;
        loop {
            let events = self.events_since(cursor, 256)?;
            if events.is_empty() {
                return Ok(None);
            }
            for event in &events {
                if event.action_id.as_deref() == Some(action_id) {
                    return Ok(Some(event.seq));
                }
            }
            cursor = match events.last() {
                Some(last) => last.seq,
                None => return Ok(None),
            };
        }
    }

    /// Apply a lifecycle control command to a launched run as a typed,
    /// published intent, then reconcile. Order mirrors a launch: validate the
    /// session, the run and the optimistic version; write the control
    /// projection pending; append the lifecycle event carrying the action id
    /// (the single durable commit); commit the engine; mark the projection
    /// committed at that sequence. The daemon records, commits and publishes
    /// the intent; the real holding of an attached run's next unit is the
    /// coordinator's job (integration), not performed here. `launch_flow` is
    /// unchanged: no admission precontrol is added to it.
    pub async fn apply_lifecycle(
        &self,
        session_id: Uuid,
        run_id: &str,
        command: ControlCommand,
        expected_version: u64,
        reason: Option<String>,
    ) -> Result<LifecycleActionView, LifecycleError> {
        if !self.session_is_open(session_id) {
            return Err(LifecycleError::UnknownSession);
        }
        if self.committed_flow(run_id).is_none() {
            return Err(LifecycleError::UnknownRun);
        }
        // Resume on the run-scoped route is opposable to the same recovery
        // verdict the view reports (D1 step 4 / D3), not a weaker predicate:
        // refuse unless recovery is Complete for this version. This gate applies
        // to EVERY run-scoped Resume, attached or not: an unattached run yields
        // an Unverifiable recovery, so this route refuses it rather than resuming
        // on an unverified state. Local resume keeps its own contract through the
        // historical `POST /api/v1/commands` path (D6), which this gate does not
        // touch.
        if command == ControlCommand::Resume {
            // D1 validates the version BEFORE the reconciliation precondition: a
            // command carrying a stale version surfaces as `stale` with the
            // current version (which makes the card refresh its context) in every
            // case, never masked as `reconciliation_incomplete` by an incomplete
            // recovery. The engine lock below stays the final authority.
            let current_cursor = {
                let engine = self.inner.engine.lock().expect("engine mutex poisoned");
                engine.cursor()
            };
            if expected_version != current_cursor {
                return Err(LifecycleError::Stale {
                    expected: current_cursor,
                });
            }
            // Only once the version is current: Resume is opposable to the same
            // recovery verdict the view reports (D3), so refuse unless recovery
            // is Complete for this run.
            let recovery = self
                .recovery_view(run_id)
                .await
                .map_err(|_| LifecycleError::ReconciliationIncomplete)?;
            // The recovery read awaits the inventory; a concurrent command (for
            // instance a Cancel) can commit and move the version during that
            // await. Re-validate the version under the lock BEFORE any
            // reconciliation refusal, so a version that went stale mid-read
            // surfaces as `stale` with the current version (D1/D4), never masked
            // as reconciliation_incomplete.
            let current_after = {
                let engine = self.inner.engine.lock().expect("engine mutex poisoned");
                engine.cursor()
            };
            if expected_version != current_after {
                return Err(LifecycleError::Stale {
                    expected: current_after,
                });
            }
            if recovery.result != RecoveryResult::Complete {
                return Err(LifecycleError::ReconciliationIncomplete);
            }
        }
        let core_command = match command {
            ControlCommand::Pause => Command::Pause,
            ControlCommand::Resume => Command::Resume,
            ControlCommand::Cancel => Command::Stop,
        };
        let mut engine = self.inner.engine.lock().expect("engine mutex poisoned");
        if engine.cursor() != expected_version {
            return Err(LifecycleError::Stale {
                expected: engine.cursor(),
            });
        }
        // Validate the transition before any durable write, so an invalid
        // command never leaves an orphan pending record.
        let action_id = Uuid::new_v4().to_string();
        let event = engine
            .prepare_control(
                core_command,
                now_ms(),
                Some(run_id.to_string()),
                Some(action_id.clone()),
                reason,
            )
            .map_err(LifecycleError::Rejected)?;
        let seq = event.seq;
        // Pending projection is written before the append, like a launch
        // manifest; the append is the single durable commit.
        self.inner
            .control
            .put_pending(ControlAction {
                action_id: action_id.clone(),
                run_id: run_id.to_string(),
                command,
                requested_cursor: expected_version,
                applicable_at_cursor: None,
                status: ControlStatus::Pending,
                receiver_ack: None,
                created_at_ms: now_ms(),
            })
            .map_err(|_| LifecycleError::Persist)?;
        self.inner
            .store
            .append(&event)
            .map_err(LifecycleError::PersistIo)?;
        engine
            .commit(&event)
            .expect("a prepared event always follows the cursor");
        let state = engine.state();
        let cursor = engine.cursor();
        // Publish the committed action while the engine lock is still held, so
        // two concurrent commands cannot interleave their commit and their
        // projection update out of order. A set_committed failure here is
        // harmless: the journal already committed the action and startup
        // reconciliation rebuilds the projection from it.
        let _ = self.inner.control.set_committed(&action_id, seq);
        let _ = self.inner.events_tx.send(event);
        drop(engine);
        Ok(LifecycleActionView {
            action_id,
            status: ControlStatus::Accepted,
            applicable_at_cursor: seq,
            state,
            cursor,
        })
    }

    /// The current applicable control action for a run, as a consumer reads it.
    /// Resolves the attachment and revalidates the UUID-to-canonical pairing
    /// through [`AppState::reopen_attached`]; a run that is not attached or no
    /// longer revalidates reports `no_applicable_action` (never another run's
    /// action). A merely-prepared or superseded action is not applicable, so
    /// the consumer only ever sees a live committed action.
    pub fn current_control(&self, app_run_id: &str) -> ControlView {
        let none = |canonical: Option<String>| ControlView {
            run_id: app_run_id.to_string(),
            canonical_run_id: canonical,
            action: None,
            no_applicable_action: true,
            indeterminate: false,
        };
        // The journal could not be read to completion: publish no action from a
        // partial prefix, and make the failure explicit so the consumer retries.
        let indeterminate = |canonical: Option<String>| ControlView {
            run_id: app_run_id.to_string(),
            canonical_run_id: canonical,
            action: None,
            no_applicable_action: false,
            indeterminate: true,
        };
        let Some(attachment) = self.inner.reviews.attachment(app_run_id) else {
            return none(None);
        };
        // Revalidate the UUID-to-canonical binding before exposing anything.
        if self.reopen_attached(&attachment).is_err() {
            return none(None);
        }
        // The journal is the authority (D1, §3bis): reconcile the projection from
        // it first (read path, never aborting an in-flight action), so a
        // committed action whose projection side-write failed is rebuilt and
        // supersedes the earlier one it replaced. A journal that cannot be read
        // to the end yields no publication from its partial prefix.
        if self.refresh_control_from_journal().is_err() {
            return indeterminate(Some(attachment.canonical_run_id));
        }
        // The run's latest committed control action, read from the journal
        // itself. A later committed action makes an earlier one inapplicable at
        // the next append, so the latest in the journal is the only one a
        // consumer may see. When there is none, there is no control to publish;
        // when the journal read fails, the result is indeterminate, not absent.
        let journal_latest = match self.latest_control_in_journal(app_run_id) {
            Ok(latest) => latest,
            Err(_) => return indeterminate(Some(attachment.canonical_run_id)),
        };
        let Some((journal_action_id, journal_command, journal_seq)) = journal_latest else {
            return none(Some(attachment.canonical_run_id));
        };
        // Prefer the projection row when it already reflects that latest action
        // (it carries the full status, including any acknowledgment). Otherwise
        // publish the journal's latest action directly, marked as needing
        // reconciliation, so a superseded earlier action is never published and
        // an unpublishable committed control stays distinct from no control.
        let action = match self.inner.control.get(&journal_action_id) {
            Some(a)
                if a.applicable_at_cursor == Some(journal_seq)
                    && matches!(
                        a.status,
                        ControlStatus::Accepted
                            | ControlStatus::Succeeded
                            | ControlStatus::NeedsReconciliation
                    ) =>
            {
                ControlActionView {
                    action_id: a.action_id,
                    command: a.command,
                    applicable_at_cursor: a.applicable_at_cursor.unwrap_or(journal_seq),
                    status: a.status,
                }
            }
            _ => ControlActionView {
                action_id: journal_action_id,
                command: journal_command,
                applicable_at_cursor: journal_seq,
                status: ControlStatus::NeedsReconciliation,
            },
        };
        ControlView {
            run_id: app_run_id.to_string(),
            canonical_run_id: Some(attachment.canonical_run_id.clone()),
            action: Some(action),
            no_applicable_action: false,
            indeterminate: false,
        }
    }

    /// The run's latest committed control action read from the journal itself
    /// (the highest-sequence lifecycle event bound to this run), as action id,
    /// command and committing cursor. The journal is the authority for which
    /// action is current, independent of the projection's side writes.
    fn latest_control_in_journal(
        &self,
        app_run_id: &str,
    ) -> io::Result<Option<(String, ControlCommand, u64)>> {
        let mut cursor = 0u64;
        let mut latest: Option<(String, ControlCommand, u64)> = None;
        loop {
            let events = self.events_since(cursor, 256)?;
            if events.is_empty() {
                return Ok(latest);
            }
            for event in &events {
                let (Some(action_id), Some(run_id)) =
                    (event.action_id.as_deref(), event.launch_id.as_deref())
                else {
                    continue;
                };
                if run_id != app_run_id {
                    continue;
                }
                if let Some(command) = control_command_of(event.kind) {
                    latest = Some((action_id.to_string(), command, event.seq));
                }
            }
            cursor = match events.last() {
                Some(last) => last.seq,
                None => return Ok(latest),
            };
        }
    }

    /// Observe the coordinator's acknowledgments for a run and confirm the
    /// control actions they answer. Read-only on the canonical journal: an
    /// acknowledgment confirms an action only when it is written under this
    /// run's verified identity, cites the exact committed version that made the
    /// action applicable, and carries a decision compatible with the command.
    /// An unmatched, cross-run or incompatible acknowledgment confirms nothing.
    pub(crate) fn reconcile_control_receipts(&self, app_run_id: &str) -> ControlRecovery {
        let Some(attachment) = self.inner.reviews.attachment(app_run_id) else {
            // Unattached: no coordinator control to reconcile against.
            return ControlRecovery::Absent;
        };
        let Ok(run) = self.reopen_attached(&attachment) else {
            // The attachment exists but the canonical run cannot be reopened or
            // revalidated right now: the control status is unknowable, not
            // absent. Returning Absent here would let recovery settle Complete
            // if a later reopen in the same read happens to succeed, resuming
            // over an unhonored control. Indeterminate forces recovery to refuse.
            return ControlRecovery::Indeterminate;
        };
        // Decide on one authoritative version: hold the engine lock across the
        // journal read AND the receipt confirmation, so a concurrent lifecycle
        // command cannot commit a newer control action in between (D1/§3bis).
        // The commit path appends under this same lock and only side-writes the
        // projection after releasing it, so this critical section either sees a
        // committed action already in the journal (and refresh pulls it into the
        // projection, superseding the earlier one) or runs entirely before the
        // next commit. A late receipt can therefore never confirm an action a
        // committed Cancel has superseded, whatever the projection lag. No await
        // occurs while the guard is held.
        let _engine = self.inner.engine.lock().expect("engine mutex poisoned");
        // Bring the projection in line with the journal before judging any
        // receipt. If the journal cannot be read to the end, the control is
        // indeterminate: confirm nothing and let recovery refuse to settle on it
        // rather than read a partial prefix as honored.
        if self.refresh_control_from_journal().is_err() {
            return ControlRecovery::Indeterminate;
        }
        // Only the run's latest committed control action (the journal authority)
        // may ever be confirmed; an earlier, superseded action never is, even if
        // the projection has not yet caught up. A journal that cannot be read
        // leaves the control indeterminate for this pass.
        let latest = match self.latest_control_in_journal(app_run_id) {
            Ok(latest) => latest.map(|(id, _, seq)| (id, seq)),
            Err(_) => return ControlRecovery::Indeterminate,
        };
        let Some((latest_id, latest_seq)) = latest else {
            return ControlRecovery::Absent;
        };
        let acks = run.control_acks();
        // The author a receipt must carry is the coordinator pinned from the
        // canonical reopen. When the launcher names no coordinator, no author
        // can be verified and no receipt confirms.
        let coordinator = run.coordinator().map(str::to_string);
        // Whether the run's LATEST committed control action is honored decides
        // the recovery status; a superseded earlier action never counts.
        let mut honored = false;
        for action in self.inner.control.actions_for_run(app_run_id) {
            let is_latest =
                action.action_id == latest_id && action.applicable_at_cursor == Some(latest_seq);
            if action.status == ControlStatus::Succeeded {
                // An already-confirmed action counts as honored only when it is
                // still the journal's latest committed control.
                honored |= is_latest;
                continue;
            }
            if !action.status.is_applicable() {
                continue;
            }
            let Some(applicable_at) = action.applicable_at_cursor else {
                continue;
            };
            if !is_latest {
                // Superseded by a later committed action: no receipt confirms it,
                // whatever the projection says.
                let _ = self
                    .inner
                    .control
                    .mark_needs_reconciliation_if_accepted(&action.action_id, applicable_at);
                continue;
            }
            // An acknowledgment confirms the action only when it matches the
            // verified run identity, is authored by the pinned coordinator,
            // cites the exact applicable version and carries a decision
            // compatible with the command. Matching on all of these means a
            // receipt with no author, a different author, a stale version or an
            // incompatible decision never confirms the action.
            let confirmed = acks.iter().find_map(|a| {
                let decision = AckDecision::from_wire(&a.decision)?;
                let author_ok = coordinator.is_some() && a.from == coordinator;
                let matches = a.action_id == action.action_id
                    && a.applicable_at_cursor == Some(applicable_at)
                    && a.run_id.as_deref() == Some(attachment.canonical_run_id.as_str())
                    && author_ok
                    && decision.is_compatible_with(action.command);
                matches.then_some(decision)
            });
            match confirmed {
                Some(decision) => {
                    let _ = self.inner.control.set_ack(
                        &action.action_id,
                        decision,
                        ControlStatus::Succeeded,
                    );
                    honored = true;
                }
                None => {
                    // An applicable action observed without a confirming receipt
                    // is left pending reconciliation (§3bis), so recovery does
                    // not read it as honored. The downgrade is conditional under
                    // the store lock: a receipt that confirmed this action
                    // concurrently is never overwritten by this stale snapshot.
                    let _ = self
                        .inner
                        .control
                        .mark_needs_reconciliation_if_accepted(&action.action_id, applicable_at);
                }
            }
        }
        if honored {
            ControlRecovery::Honored
        } else {
            ControlRecovery::Pending
        }
    }

    /// Reconcile a run's Git evidence for recovery (D3): the base pinned at
    /// attach, and the manifest's repository, branch and base, read-only under
    /// Git. `Unverifiable` when a required piece is missing or cannot be read (no
    /// pinned base, the run's base gone, the repository unreadable, the base no
    /// longer resolvable); `Divergent` when a piece moved (the re-read base no
    /// longer matches the pin, the branch no longer exists, or the base is no
    /// longer an ancestor of the branch); `Concordant` only when all three hold.
    /// No write ever touches the repository.
    fn reconcile_git_evidence(
        &self,
        pinned_base: Option<&str>,
        run: Option<&CanonicalRun>,
        source: &ResolvedSource,
    ) -> GitEvidence {
        use a2a_core::projects::{
            branch_exists, current_branch, is_ancestor, is_git_repository, resolve_commit,
            worktree_registered,
        };
        // The base pinned at attach versus the run's re-read base: a missing pin
        // or re-read base is unverifiable; a changed base is divergent (this also
        // catches a base that moved during the inventory await).
        match (pinned_base, run.and_then(|r| r.state().git_base_sha())) {
            (Some(pinned), Some(current)) if pinned == current => {}
            (Some(_), Some(_)) => return GitEvidence::Divergent,
            _ => return GitEvidence::Unverifiable,
        }
        let base = match pinned_base {
            Some(base) => base,
            None => return GitEvidence::Unverifiable,
        };
        let repo = Path::new(&source.repository);
        let timeout = GIT_RECONCILE_TIMEOUT;
        // The worktree: the manifest's repository must still be a Git work tree.
        if !is_git_repository(repo, timeout) {
            return GitEvidence::Unverifiable;
        }
        // The base must still resolve in the repository.
        match resolve_commit(repo, base, timeout) {
            Ok(Some(_)) => {}
            Ok(None) => return GitEvidence::Divergent,
            Err(_) => return GitEvidence::Unverifiable,
        }
        // The branch: the manifest's base branch must still exist.
        if !branch_exists(repo, &source.base_branch, timeout) {
            return GitEvidence::Divergent;
        }
        // The base must still descend into the branch (not diverged away).
        match is_ancestor(repo, base, &source.base_branch, timeout) {
            Ok(true) => {}
            Ok(false) => return GitEvidence::Divergent,
            Err(_) => return GitEvidence::Unverifiable,
        }
        // The run's OWN working references, recorded in its canonical state, are
        // required evidence at an applicable phase and must be concordant (D3/T3):
        // both the branch and the worktree must be recorded, the worktree must be
        // a Git work tree registered in the expected repository (not merely some
        // Git repository), and that worktree's active branch must be the recorded
        // one (so a detached HEAD or a different checkout does not settle). A
        // missing required reference is Unverifiable; a reference that does not
        // reconcile is Divergent.
        if let Some(run) = run {
            let (Some(worktree), Some(branch)) =
                (run.state().git_worktree(), run.state().git_branch())
            else {
                return GitEvidence::Unverifiable;
            };
            let worktree_path = Path::new(worktree);
            if !is_git_repository(worktree_path, timeout) {
                return GitEvidence::Divergent;
            }
            match worktree_registered(repo, worktree_path, timeout) {
                Ok(true) => {}
                Ok(false) => return GitEvidence::Divergent,
                Err(_) => return GitEvidence::Unverifiable,
            }
            match current_branch(worktree_path, timeout) {
                Some(active) if active == branch => {}
                _ => return GitEvidence::Divergent,
            }
            // The pinned base must be contained in the run's OWN working branch,
            // not only in the source base branch: a working branch whose history
            // does not descend from the base is divergent (D3/T3).
            match is_ancestor(repo, base, branch, timeout) {
                Ok(true) => {}
                Ok(false) => return GitEvidence::Divergent,
                Err(_) => return GitEvidence::Unverifiable,
            }
        }
        GitEvidence::Concordant
    }

    /// A read-only recovery view of a run: the business state restored from the
    /// journal, the current control action if any, the run-scoped session
    /// inventory with the freshness of this read's own inventory call, and a
    /// settled verdict with the condition a resume awaits. This observability
    /// read may consult the live inventory; the pause/resume/cancel commands
    /// never do (D2).
    #[allow(clippy::too_many_lines)]
    pub async fn recovery_view(&self, app_run_id: &str) -> Result<RecoveryView, ReviewError> {
        let record = self
            .committed_flow(app_run_id)
            .ok_or(ReviewError::UnknownRun)?;
        let (state, cursor) = {
            let engine = self.inner.engine.lock().expect("engine mutex poisoned");
            (engine.state(), engine.cursor())
        };
        let attachment = self.inner.reviews.attachment(app_run_id);
        let canonical = attachment.as_ref().map(|a| a.canonical_run_id.clone());

        // Re-observe any durable receipt from the canonical journal before
        // reading the control projection, so a coordinator acknowledgment
        // written while the daemon was down is honored at recovery without a
        // prior GET /control (D1/D3). The reconciliation is read-only on the
        // journal and no-ops when there is no attachment or no applicable action.
        // Its authoritative status (decided under the engine lock) is what the
        // verdict rests on: a partial journal read is Indeterminate, not honored.
        let control_recovery = self.reconcile_control_receipts(app_run_id);

        let current = self.inner.control.current_for_run(app_run_id);
        let pending_action = current.as_ref().map(|a| ControlActionView {
            action_id: a.action_id.clone(),
            command: a.command,
            applicable_at_cursor: a.applicable_at_cursor.unwrap_or(0),
            status: a.status,
        });

        let (sessions, inventory) = self
            .refresh_host_inventory(&record.manifest.host_id)
            .await
            .unwrap_or_else(|_| (Vec::new(), InventoryOutcome::NoTransport));
        // Re-open the canonical proof AFTER the inventory await, so the evidence
        // the verdict rests on is the proof as it stands at the decision, not a
        // copy read before a potentially slow inventory (D3): a canonical run
        // whose base changed during the await is caught here, because the pinned
        // attachment base no longer matches the re-read base. The reopen also
        // revalidates the UUID-to-canonical identity without a live call.
        let run = attachment
            .as_ref()
            .and_then(|a| self.reopen_attached(a).ok());
        let attached = attachment.is_some() && run.is_some();
        let pending_event_id = run
            .as_ref()
            .and_then(|r| r.state().pending_event_id().map(str::to_string));
        // Correlate the pending demand to the journal (D3). A recorded demand is
        // read as settled only when it is a genuine, still-open request of this
        // run whose type and roles match the phase; a missing id, a historical
        // verdict, a wrong-role or wrong-phase envelope is Uncorrelated. Whether a
        // legitimate absence (None) settles recovery is a per-phase decision.
        let pending_kind = run
            .as_ref()
            .map(CanonicalRun::pending_demand)
            .unwrap_or(PendingDemandKind::None);
        let pending_demand = match pending_kind {
            PendingDemandKind::None => PendingDemand::None,
            PendingDemandKind::Correlated => PendingDemand::Correlated,
            PendingDemandKind::Uncorrelated => PendingDemand::Uncorrelated,
        };
        // A pending request is required evidence only at phases that await a
        // verdict; elsewhere its legitimate absence is the evidence.
        let awaits_request = run
            .as_ref()
            .is_some_and(CanonicalRun::awaits_pending_request);
        // Git evidence (D3): reconcile base, branch and worktree. The base pinned
        // at attach must still match the run's re-read base (a missing pin or a
        // vanished base is Unverifiable; a moved base is Divergent), and the
        // manifest's repository, branch and base must still reconcile under Git.
        let git_evidence = self.reconcile_git_evidence(
            attachment.as_ref().and_then(|a| a.base_sha.as_deref()),
            run.as_ref(),
            &record.manifest.source,
        );
        // Scope the inventory to this run when it is attached: only sessions the
        // canonical run owns. An unattached local run keeps the host's sessions.
        let sessions = match &canonical {
            Some(canonical_id) => sessions
                .into_iter()
                .filter(|s| s.run_id.as_deref() == Some(canonical_id.as_str()))
                .collect(),
            None => sessions,
        };

        // The cancellation history is restored from the journal: the motive and
        // the phase the run held just before it stopped, so the card can show
        // them after a restart.
        let cancellation = if state == FlowState::Stopped {
            self.cancellation_from_journal()
        } else {
            None
        };

        // The recovery verdict is the single result the Resume gate consumes
        // (D3). For an attached run it is Complete only when the identity
        // revalidates, this call observed a live inventory, the per-phase
        // pending-demand evidence holds (a correlated request where one is
        // awaited, a legitimate absence elsewhere), the control action the run
        // published has been honored by the coordinator (or there is none), and
        // the required Git evidence is present and concordant. A cached or absent
        // inventory does not settle recovery: the call does not know the live
        // sessions. Missing required Git evidence is Unverifiable, not Complete.
        // A locally-driven run has no coordinator to reconcile with, so its
        // lifecycle is governed by the local engine, not this verdict.
        let phase_demand_ok = if awaits_request {
            pending_kind == PendingDemandKind::Correlated
        } else {
            pending_kind != PendingDemandKind::Uncorrelated
        };
        let (result, resume_condition) = if attachment.is_none() {
            (
                RecoveryResult::Unverifiable,
                Some(
                    "the run is not attached to a coordinator; only local lifecycle applies".into(),
                ),
            )
        } else if !attached {
            (
                RecoveryResult::Unverifiable,
                Some(
                    "the attached run identity no longer matches; re-attach before resuming".into(),
                ),
            )
        } else if inventory != InventoryOutcome::Observed {
            let condition = if inventory == InventoryOutcome::ServedFromCache {
                "the host is unreachable; the session inventory is stale, retry when it reconnects"
            } else {
                "no live session inventory is available to verify this run; retry when its host reconnects"
            };
            (RecoveryResult::Incomplete, Some(condition.into()))
        } else if !phase_demand_ok {
            let condition = if awaits_request {
                "this phase awaits a verdict but no correlated pending request is recorded; reconcile before resuming"
            } else {
                "a recorded pending request is not correlated in the run journal; reconcile before resuming"
            };
            (RecoveryResult::Incomplete, Some(condition.into()))
        } else if control_recovery == ControlRecovery::Indeterminate {
            (
                RecoveryResult::Incomplete,
                Some(
                    "the control journal could not be read to the end; the latest control action cannot be verified, retry once the journal is readable"
                        .into(),
                ),
            )
        } else if control_recovery == ControlRecovery::Pending {
            (
                RecoveryResult::Incomplete,
                Some(
                    "a published control action awaits the coordinator's acknowledgment; resume once it is honored"
                        .into(),
                ),
            )
        } else if git_evidence == GitEvidence::Unverifiable {
            (
                RecoveryResult::Unverifiable,
                Some(
                    "the run's base commit cannot be verified against the attachment; re-attach before resuming"
                        .into(),
                ),
            )
        } else if git_evidence == GitEvidence::Divergent {
            (
                RecoveryResult::Incomplete,
                Some(
                    "the run's base commit diverged from the attachment; verify the worktree before resuming"
                        .into(),
                ),
            )
        } else {
            (RecoveryResult::Complete, None)
        };

        Ok(RecoveryView {
            run_id: app_run_id.to_string(),
            state,
            cursor,
            attached,
            canonical_run_id: canonical,
            pending_event_id,
            pending_demand,
            pending_action,
            cancellation,
            inventory,
            sessions,
            journal_repaired_bytes: self.inner.journal_repaired_bytes.load(Ordering::Relaxed),
            result,
            resume_condition,
        })
    }

    /// The cancellation motive and the phase just before the stop, read from the
    /// journal in bounded pages. The last `Stopped` event decides, so a replayed
    /// journal restores the same history after a restart.
    fn cancellation_from_journal(&self) -> Option<CancellationView> {
        let mut cursor = 0u64;
        let mut prev_state = FlowState::Idle;
        let mut found: Option<(Option<String>, FlowState)> = None;
        loop {
            let events = self.events_since(cursor, 256).ok()?;
            if events.is_empty() {
                break;
            }
            for event in &events {
                if event.kind == EventKind::Stopped {
                    found = Some((event.reason.clone(), prev_state));
                }
                prev_state = event.state;
            }
            cursor = events.last().map(|e| e.seq)?;
        }
        found.map(|(reason, previous_state)| CancellationView {
            reason,
            previous_state,
        })
    }

    /// Whether the single flow is free for a launch of the given key: idle, or
    /// already holding this exact committed launch.
    fn occupancy_for(&self, key: &str) -> Occupancy {
        let idle = {
            let engine = self.inner.engine.lock().expect("engine mutex poisoned");
            engine.state() == FlowState::Idle
        };
        if idle {
            return Occupancy::Available;
        }
        match self.committed_launch_for_key(key) {
            Some(_) => Occupancy::Available,
            None => Occupancy::OtherFlowActive,
        }
    }

    fn preflight_view(&self, facts: &LaunchFacts, occupancy: Occupancy) -> PreflightView {
        let report = facts.report(occupancy);
        PreflightView {
            ok: report.ok,
            failures: report.failures,
            resolved_source: facts.current_source.clone(),
            manifest_key: facts.manifest_key.clone(),
        }
    }

    fn flow_run_view(&self, record: &FlowRecord) -> FlowRunView {
        let state = self
            .inner
            .engine
            .lock()
            .expect("engine mutex poisoned")
            .state();
        self.flow_run_view_with_state(record, state)
    }

    /// Build a run view with an already-read engine state, so a caller holding
    /// the engine lock does not deadlock.
    fn flow_run_view_with_state(&self, record: &FlowRecord, state: FlowState) -> FlowRunView {
        let m = &record.manifest;
        FlowRunView {
            run_id: record.run_id.clone(),
            flow_id: LOCAL_FLOW_ID.to_string(),
            state,
            project_id: m.project_id.clone(),
            review_mode: m.review_mode,
            decomposition: m.decomposition,
            host_id: m.host_id.clone(),
            template_id: m.template_id.clone(),
            template_revision: m.template_revision,
            launched_at_ms: record.created_at_ms,
        }
    }

    fn host_facts(&self, host_id: &str) -> HostFacts {
        let now = now_ms();
        match self.inner.hosts.get(host_id) {
            Some(host) => {
                let used = used_slots(&self.in_scope_sessions(&host));
                HostFacts {
                    health: host.health,
                    observed_at_ms: host.observed_at_ms,
                    concurrency_limit: host.concurrency_limit,
                    used_slots: used,
                    now_ms: now,
                    capacity_ttl_ms: HOST_FRESHNESS_TTL_MS,
                }
            }
            None => HostFacts {
                health: HostHealth::Offline,
                observed_at_ms: None,
                concurrency_limit: 0,
                used_slots: 0,
                now_ms: now,
                capacity_ttl_ms: HOST_FRESHNESS_TTL_MS,
            },
        }
    }

    /// Resolve the source and read every store the launch validator needs, so
    /// it can borrow the owned facts together. Read-only.
    async fn gather_launch_facts(&self, req: FlowLaunchRequest) -> Result<LaunchFacts, FlowError> {
        let project_id = req.project_id.clone();
        let (project_valid, project) = {
            let projects = self.projects();
            let valid = projects.validate(&project_id).is_ok();
            let project = projects.get(&project_id).ok().cloned();
            (valid, project)
        };
        let provider_id = project.as_ref().and_then(|p| {
            p.bindings
                .iter()
                .find(|b| b.kind == ProviderKind::Specs)
                .map(|b| b.provider_id.clone())
        });
        let provider_in_scope = match (&project, &provider_id) {
            (Some(p), Some(id)) => p.scope.permits(id),
            _ => false,
        };
        let base_branch = project
            .as_ref()
            .map(|p| p.base_branch.clone())
            .unwrap_or_default();
        let repository = project
            .as_ref()
            .map(|p| canonical_path(&p.repository.to_string_lossy()))
            .unwrap_or_default();
        let locator_input = req.spec_source.trim().to_string();
        // Bind the source to the project before any content read. The input
        // locator is scoped to the repository, then the provider resolves the
        // final Markdown destination (a directory to its file) without reading
        // it, and that destination is scoped again: a directory whose file is a
        // symlink out of the repository is caught here. Only an in-scope final
        // path is read. Anything out of scope or missing leaves the source
        // unresolved without a content read.
        let (locator, spec_sha256) = if project_valid
            && provider_in_scope
            && !repository.is_empty()
            && !locator_input.is_empty()
        {
            self.resolve_in_scope_source(&repository, &locator_input)
                .await
                .unwrap_or_default()
        } else {
            (String::new(), String::new())
        };
        let base_sha = {
            let projects = self.projects();
            projects.resolve_base_commit(&project_id).ok().flatten()
        };
        let current_source = ResolvedSource {
            project_id: project_id.clone(),
            repository,
            provider_id,
            locator,
            spec_sha256,
            base_branch,
            base_sha,
        };
        // The confirmation captured at the dry run is frozen into the manifest,
        // so the idempotency key is stable even if the content later drifts; the
        // current resolution is kept only to detect that drift at launch.
        let prepared_source = req
            .prepared_source
            .clone()
            .unwrap_or_else(|| current_source.clone());
        let template = self.inner.templates.get(&req.template_id);
        // The run's effective assignments: the chosen profiles, with the global
        // preferences as defaults, not the global assignments alone. These are
        // validated and persisted in the manifest, so the record shows every
        // profile the flow will use, including those filled from globals.
        let assignments = effective_assignments(&self.inner.agents.assignments(), &req.roles);
        let effective_roles_map = effective_roles(req.review_mode)
            .into_iter()
            .filter_map(|r| {
                assignments
                    .by_role
                    .get(&r)
                    .map(|id| (role_key(r).to_string(), id.clone()))
            })
            .collect::<BTreeMap<String, String>>();
        // The replay identity carries only the roles the request stated
        // explicitly, not the globally resolved defaults, so the idempotency key
        // stays stable when a global preference later changes.
        let requested_roles = effective_roles(req.review_mode)
            .into_iter()
            .filter_map(|r| {
                req.roles
                    .get(role_key(r))
                    .filter(|id| !id.trim().is_empty())
                    .map(|id| (role_key(r).to_string(), id.clone()))
            })
            .collect::<BTreeMap<String, String>>();
        let profiles = self.inner.agents.profiles();
        let available = self.inner.agents.available_engines();
        let skills = self.inner.skills.skills();
        let host = self.host_facts(&req.host_id);
        let manifest = LaunchManifest {
            project_id: req.project_id.clone(),
            source: prepared_source.clone(),
            review_mode: req.review_mode,
            decomposition: req.decomposition,
            host_id: req.host_id.clone(),
            template_id: req.template_id.clone(),
            template_revision: req.template_revision,
            manifest_sha256: req.manifest_sha256.clone(),
            roles: effective_roles_map,
            requested_roles,
            tracker: req.tracker.clone(),
            writeback: req.writeback,
        };
        let manifest_key = manifest.idempotency_key();
        Ok(LaunchFacts {
            project_valid,
            prepared_source,
            current_source,
            provider_in_scope,
            template,
            requested_revision: req.template_revision,
            expected_manifest_sha256: req.manifest_sha256,
            review_mode: req.review_mode,
            decomposition: req.decomposition,
            assignments,
            profiles,
            available,
            skills,
            host,
            manifest,
            manifest_key,
        })
    }
}

/// Why a flow launch could not be evaluated or committed, apart from the
/// preflight refusals it returns in its report.
#[derive(Debug)]
pub enum FlowError {
    /// The engine refused the start command. Preflight prevents this in normal
    /// operation; it is kept as a typed outcome rather than a panic.
    Rejected(CommandError),
    /// The manifest or event could not be persisted; state is unchanged.
    Persist(io::Error),
}

/// The snake_case key a role is addressed by in a launch request.
fn role_key(role: Role) -> &'static str {
    match role {
        Role::Implementer => "implementer",
        Role::Auditor => "auditor",
        Role::A1 => "a1",
        Role::A2 => "a2",
        Role::Arbitrator => "arbitrator",
    }
}

/// Parse a launch request's role key back to a role.
fn role_from_key(key: &str) -> Option<Role> {
    match key {
        "implementer" => Some(Role::Implementer),
        "auditor" => Some(Role::Auditor),
        "a1" => Some(Role::A1),
        "a2" => Some(Role::A2),
        "arbitrator" => Some(Role::Arbitrator),
        _ => None,
    }
}

/// The assignments a launch is validated against: the chosen profiles, with the
/// global preferences as defaults for any role the request left unset.
fn effective_assignments(
    global: &RoleAssignments,
    chosen: &BTreeMap<String, String>,
) -> RoleAssignments {
    let mut by_role = global.by_role.clone();
    for (key, profile_id) in chosen {
        if profile_id.trim().is_empty() {
            continue;
        }
        if let Some(role) = role_from_key(key) {
            by_role.insert(role, profile_id.clone());
        }
    }
    RoleAssignments { by_role }
}

/// Canonicalize a path to an absolute form, falling back to the input when the
/// path does not yet resolve on disk.
fn canonical_path(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    std::fs::canonicalize(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string())
}

/// Resolve a launch locator within the project repository before any read: an
/// absolute locator must already lie inside the repository, a relative one is
/// joined to it. Returns the canonical in-repository path, or None when the
/// destination does not resolve inside the repository, so the provider is never
/// handed a path outside the project's authorized space.
fn scoped_source_path(repository: &str, locator: &str) -> Option<String> {
    let candidate = {
        let p = Path::new(locator);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            Path::new(repository).join(p)
        }
    };
    let repo_canon = std::fs::canonicalize(repository).ok()?;
    let canon = std::fs::canonicalize(&candidate).ok()?;
    if canon.starts_with(&repo_canon) {
        Some(canon.to_string_lossy().into_owned())
    } else {
        None
    }
}

fn flow_store_error(err: crate::flow_store::StoreError) -> FlowError {
    match err {
        crate::flow_store::StoreError::Io(e) => FlowError::Persist(e),
        crate::flow_store::StoreError::UnknownRun => {
            FlowError::Persist(io::Error::new(io::ErrorKind::NotFound, "unknown run"))
        }
    }
}

/// The owned facts a launch needs, gathered from the stores so the pure
/// validator can borrow them together.
struct LaunchFacts {
    project_valid: bool,
    prepared_source: ResolvedSource,
    current_source: ResolvedSource,
    provider_in_scope: bool,
    template: Option<VersionedTemplate>,
    requested_revision: u32,
    expected_manifest_sha256: String,
    review_mode: ReviewMode,
    decomposition: Decomposition,
    assignments: RoleAssignments,
    profiles: Vec<EngineProfile>,
    available: BTreeSet<EngineKind>,
    skills: Vec<Skill>,
    host: HostFacts,
    manifest: LaunchManifest,
    manifest_key: String,
}

impl LaunchFacts {
    fn workflow_resolution(&self) -> WorkflowResolution<'_> {
        match &self.template {
            None => WorkflowResolution::Unknown,
            Some(template) => match template
                .versions
                .iter()
                .find(|v| v.revision == self.requested_revision)
            {
                None => WorkflowResolution::RevisionNotFound,
                Some(version) => WorkflowResolution::Resolved {
                    manifest: &version.body.manifest,
                    manifest_sha_matches: version.manifest_sha256 == self.expected_manifest_sha256,
                },
            },
        }
    }

    fn report(&self, occupancy: Occupancy) -> PreflightReport {
        Preflight {
            project_valid: self.project_valid,
            prepared_source: &self.prepared_source,
            current_source: &self.current_source,
            provider_in_scope: self.provider_in_scope,
            workflow: self.workflow_resolution(),
            review_mode: self.review_mode,
            decomposition: self.decomposition,
            assignments: &self.assignments,
            profiles: &self.profiles,
            available_engines: &self.available,
            skills: &self.skills,
            host: &self.host,
            occupancy,
        }
        .run()
    }
}

/// Probe a host's execution service without side effects. A local Herdr host is
/// probed by a handshake over its control socket; a remote daemon host by a
/// bounded TCP connect to its address. Any other combination has no verification
/// path yet, which is reported as untested, never as a licensing verdict.
fn probe_host(host: &Host, herdr: &dyn HerdrControl) -> ProbeOutcome {
    match (host.kind, host.executor) {
        (HostKind::Local, Executor::Herdr) => match herdr.hello() {
            Ok(info) => ProbeOutcome::Reachable {
                version: Some(info.version).filter(|v| !v.is_empty()),
            },
            // Socket absent or refused: the executor may be installed but its
            // core is not running. A missing binary is a distinct, offline state.
            Err(HerdrError::Absent) => {
                if executor_installed() {
                    ProbeOutcome::ExecutorStopped
                } else {
                    ProbeOutcome::NotInstalled
                }
            }
            // A connection that failed mid-exchange: the service is not answering.
            Err(_) => ProbeOutcome::ExecutorStopped,
        },
        (HostKind::Remote, Executor::RemoteDaemon) => probe_remote(&host.address),
        _ => ProbeOutcome::NoVerificationPath,
    }
}

/// A bounded, read-only TCP reachability check for a remote address. Name
/// resolution and the connect share a single deadline and are each bounded by
/// the time left, so neither phase runs unbounded: resolution waits at most the
/// remaining budget, then the connect is given what is left. The probe socket is
/// shut down immediately, so no connection is left open. A resolved address that
/// accepts a connection is reachable; a refusal or timeout means the service is
/// not answering; an address that cannot be resolved has no verification path.
fn probe_remote(address: &str) -> ProbeOutcome {
    let deadline = Instant::now() + REMOTE_PROBE_TIMEOUT;
    let addr = match resolve_bounded(address, remaining_until(deadline)) {
        Resolved::Addr(addr) => addr,
        Resolved::None => return ProbeOutcome::NoVerificationPath,
        Resolved::TimedOut => return ProbeOutcome::ExecutorStopped,
        // The local resolver was saturated, so no connection was attempted: this
        // is not an observation of the host and must not overwrite its state.
        Resolved::Saturated => return ProbeOutcome::ProbeUnavailable,
    };
    let remaining = remaining_until(deadline);
    if remaining.is_zero() {
        return ProbeOutcome::ExecutorStopped;
    }
    match std::net::TcpStream::connect_timeout(&addr, remaining) {
        Ok(stream) => {
            // The probe only checks reachability; release the socket at once.
            let _ = stream.shutdown(std::net::Shutdown::Both);
            ProbeOutcome::Reachable { version: None }
        }
        Err(_) => ProbeOutcome::ExecutorStopped,
    }
}

/// The time left before `deadline`, never negative.
fn remaining_until(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

/// The outcome of a bounded name resolution.
enum Resolved {
    Addr(std::net::SocketAddr),
    None,
    TimedOut,
    /// The local resolver was saturated: no permit became free within the bounded
    /// acquire wait, so no resolution was attempted. This is a local refusal, not
    /// an observation of the host.
    Saturated,
}

/// How long a resolution waits for a free resolver permit before reporting the
/// resolver saturated. A short bounded retry absorbs a transient burst without
/// turning a local shortage into a host observation.
const RESOLVER_ACQUIRE_WAIT: Duration = Duration::from_millis(250);
const RESOLVER_ACQUIRE_STEP: Duration = Duration::from_millis(10);

/// The number of resolver worker threads currently outstanding, and the cap on
/// them. `std` cannot cancel a blocking `getaddrinfo`, so a slow resolver thread
/// may outlive its caller's wait. The permit is held by the worker and released
/// only when the worker actually ends, so the count reflects the work still
/// retained, and the cap bounds it: once the cap is reached a further resolution
/// is refused at once rather than spawning another thread. The caller's wait is
/// bounded separately by the deadline, so a stuck resolver never holds a probe.
static ACTIVE_RESOLVERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
const MAX_ACTIVE_RESOLVERS: usize = 8;

/// A resolver-worker permit, released when the worker thread exits (including on
/// unwind), bounding the number of retained resolver threads to the cap.
struct ResolverPermit;

impl ResolverPermit {
    /// Reserve a permit if the cap is not reached.
    fn acquire() -> Option<Self> {
        use std::sync::atomic::Ordering;
        let mut cur = ACTIVE_RESOLVERS.load(Ordering::Acquire);
        loop {
            if cur >= MAX_ACTIVE_RESOLVERS {
                return None;
            }
            match ACTIVE_RESOLVERS.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(ResolverPermit),
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for ResolverPermit {
    fn drop(&mut self) {
        ACTIVE_RESOLVERS.fetch_sub(1, std::sync::atomic::Ordering::Release);
    }
}

/// Resolve the first address for `address`, waiting at most `budget`.
///
/// A literal `ip:port` is parsed directly, with no name resolution and no worker
/// thread, so the common configured address is fully bounded. A hostname needs
/// the blocking system resolver, which `std` cannot cancel. Both the wait and
/// the retained work are bounded: the caller waits at most `budget`, and the
/// resolver runs under a worker permit so outstanding resolver threads never
/// exceed the cap. A timeout or an exhausted cap is reported as not answering
/// rather than as an unresolved address.
fn resolve_bounded(address: &str, budget: Duration) -> Resolved {
    use std::net::{SocketAddr, ToSocketAddrs};
    if budget.is_zero() {
        return Resolved::TimedOut;
    }
    if let Ok(addr) = address.parse::<SocketAddr>() {
        return Resolved::Addr(addr);
    }
    let address = address.to_string();
    resolve_with(budget, move || {
        address.to_socket_addrs().ok().and_then(|mut a| a.next())
    })
}

/// Wait at most `budget` for `resolver`. The resolver runs on a worker thread
/// that holds a permit for its whole life, so the caller returns at the deadline
/// even if the resolver is stuck, while the retained worker count stays within
/// the cap. If the cap is reached, a short bounded retry waits for a permit to
/// free; if none frees within that wait, the resolver is reported saturated (a
/// local refusal), not timed out.
fn resolve_with<F>(budget: Duration, resolver: F) -> Resolved
where
    F: FnOnce() -> Option<std::net::SocketAddr> + Send + 'static,
{
    use std::sync::mpsc::{sync_channel, RecvTimeoutError};
    let deadline = Instant::now() + budget;
    let permit = match acquire_resolver_permit_bounded(deadline) {
        Some(permit) => permit,
        None => return Resolved::Saturated,
    };
    let (tx, rx) = sync_channel::<Option<std::net::SocketAddr>>(1);
    std::thread::spawn(move || {
        // The permit is released only when this worker ends, so a stuck resolver
        // keeps counting against the cap until its system call returns.
        let _permit = permit;
        let _ = tx.send(resolver());
    });
    // Whatever the bounded acquire used is already spent; wait only what is left.
    match rx.recv_timeout(remaining_until(deadline)) {
        Ok(Some(addr)) => Resolved::Addr(addr),
        Ok(None) => Resolved::None,
        Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => Resolved::TimedOut,
    }
}

/// Acquire a resolver permit, retrying for a short bounded window (capped by the
/// resolution deadline) so a transient saturation does not refuse at once.
/// Returns `None` if no permit frees within that window.
fn acquire_resolver_permit_bounded(deadline: Instant) -> Option<ResolverPermit> {
    let wait_until = (Instant::now() + RESOLVER_ACQUIRE_WAIT).min(deadline);
    loop {
        if let Some(permit) = ResolverPermit::acquire() {
            return Some(permit);
        }
        if Instant::now() >= wait_until {
            return None;
        }
        std::thread::sleep(RESOLVER_ACQUIRE_STEP.min(remaining_until(wait_until)));
    }
}

/// Fetch only a live terminal's labels, so the caller can authorize against the
/// current scope before any screen content is requested. This performs no screen
/// read, so a terminal that fails authorization is never read.
fn fetch_labels(
    herdr: &dyn HerdrControl,
    address: &str,
) -> Result<std::collections::BTreeMap<String, String>, ExecError> {
    let terminal = herdr.get(address).map_err(map_herdr_error)?;
    Ok(terminal.labels)
}

/// Read a terminal's visible screen. Called only after authorization has passed
/// on the live labels, never before.
fn read_screen(herdr: &dyn HerdrControl, address: &str) -> Result<String, ExecError> {
    herdr.read(address).map_err(map_herdr_error)
}

fn bound_text(text: String) -> (String, bool) {
    if text.len() <= MAX_LOG_BYTES {
        return (text, false);
    }
    // Keep the tail, which holds the most recent output, on a char boundary.
    let start = text.len() - MAX_LOG_BYTES;
    let start = (start..text.len())
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(text.len());
    (text[start..].to_string(), true)
}

fn map_host_store_error(err: hosts_store::StoreError) -> ExecError {
    match err {
        hosts_store::StoreError::UnknownHost => ExecError::UnknownHost,
        hosts_store::StoreError::Invalid(_) => {
            ExecError::Persist(io::Error::new(io::ErrorKind::InvalidData, err_text(&err)))
        }
        hosts_store::StoreError::Io(e) => ExecError::Persist(e),
    }
}

fn err_text(err: &hosts_store::StoreError) -> String {
    match err {
        hosts_store::StoreError::Invalid(e) => e.to_string(),
        other => format!("{other:?}"),
    }
}

fn map_sessions_store_error(err: sessions_store::StoreError) -> ExecError {
    match err {
        sessions_store::StoreError::Io(e) => ExecError::Persist(e),
    }
}

/// Map a transport failure to a controlled, public reason. The core's own error
/// text is never forwarded, so terminal content cannot leak through an error
/// path that bypasses redaction.
fn map_herdr_error(err: HerdrError) -> ExecError {
    match err {
        HerdrError::NotFound => ExecError::UnknownSession,
        HerdrError::Absent => {
            ExecError::CoreUnavailable("the execution core is not reachable".to_string())
        }
        HerdrError::Transport(_) => {
            ExecError::CoreUnavailable("the execution core did not respond".to_string())
        }
        HerdrError::Protocol(_) => ExecError::CoreUnavailable(
            "the execution core returned an unexpected response".to_string(),
        ),
    }
}

/// Current UNIX time in milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The most runs the Overview "recent" list carries.
const OVERVIEW_RECENT: usize = 8;

/// Project a flow view into an openable Overview run reference.
fn run_ref(v: &FlowRunView) -> RunRefView {
    RunRefView {
        run_id: v.run_id.clone(),
        project_id: v.project_id.clone(),
        state: v.state,
        launched_at_ms: v.launched_at_ms,
    }
}

/// An `unavailable` artifact read assembled without opening a canonical run, for
/// a flow that is unattached or cannot be reopened. No body is transmitted.
fn unavailable_artifact(app_run_id: &str, artifact_ref: &str, reason: &str) -> ArtifactReadView {
    ArtifactReadView {
        app_run_id: app_run_id.to_string(),
        artifact_ref: artifact_ref.to_string(),
        label: artifact_ref.to_string(),
        kind: "unavailable".to_string(),
        fields: Vec::new(),
        reason: Some(reason.to_string()),
    }
}

/// The control command a lifecycle event kind corresponds to, for rebuilding a
/// control action from the journal. `Started` is a launch, not a control
/// command, so it maps to `None`.
fn control_command_of(kind: EventKind) -> Option<ControlCommand> {
    match kind {
        EventKind::Paused => Some(ControlCommand::Pause),
        EventKind::Resumed => Some(ControlCommand::Resume),
        EventKind::Stopped => Some(ControlCommand::Cancel),
        EventKind::Started => None,
    }
}

/// Open the journal under the configured data directory, replay it and build
/// the shared state. A journal that cannot be restored to a consistent history
/// fails startup rather than resuming on corrupt data.
pub fn startup(config: &DaemonConfig) -> io::Result<AppState> {
    let opened = FileEventLog::open(&config.data_dir)?;
    let repaired_bytes = opened.repaired_bytes;
    let engine = Engine::replay(&opened.events)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let agents = AgentsStore::open(&config.data_dir)?;
    let host = HostPolicy {
        allowed_root: config.allowed_root.clone(),
        worktrees_root: config.worktrees_root.clone(),
    };
    let projects = ProjectRegistry::load(ProjectStore::new(&config.data_dir), host)
        .map_err(|e| io::Error::other(e.to_string()))?;
    let skills = SkillsStore::open(&config.data_dir)?;
    let templates = TemplatesStore::open(&config.data_dir)?;
    let tickets = TicketsStore::open(&config.data_dir)?;
    let hosts = HostsStore::open(&config.data_dir)?;
    let exec_sessions = SessionsStore::open(&config.data_dir)?;
    let flows = FlowStore::open(&config.data_dir)?;
    let reviews = ReviewStore::open(&config.data_dir)?;
    let preferences = PreferencesStore::open(&config.data_dir)?;
    let control = ControlStore::open(&config.data_dir)?;
    let app = AppState::build_full(
        engine,
        Arc::new(opened.log),
        agents,
        projects,
        skills,
        templates,
        tickets,
        hosts,
        exec_sessions,
        Arc::new(SocketHerdrControl::from_env()),
        flows,
        reviews,
        preferences,
        control,
    );
    app.record_journal_repaired(repaired_bytes);
    app.reconcile_launches();
    app.reconcile_control_actions();
    Ok(app)
}

/// Why a review-cycle operation failed. The API layer maps each to a status.
#[derive(Debug)]
pub enum ReviewError {
    /// No committed flow has the requested id.
    UnknownRun,
    /// The flow is not bound to a canonical run yet.
    NotAttached,
    /// The flow or the canonical run is not single/us.
    UnsupportedTopology,
    /// The canonical run does not match the flow it would attach to.
    AttachMismatch(String),
    /// The run directory is outside the authorized host root.
    PathNotAllowed,
    /// A canonical artifact is missing or malformed.
    Canonical(String),
    /// The conclusion guard is not satisfied.
    CannotConclude(Vec<ConclusionBlock>),
    /// The named target is not the run's authorized writeback target.
    WritebackUnauthorized,
    /// A required writeback has not produced a verified result yet.
    WritebackPending,
    /// The canonical writeback result is a failure or inconsistent.
    WritebackFailed,
    /// The conclusion trace could not be persisted.
    Persist(io::Error),
}

impl From<CanonicalError> for ReviewError {
    fn from(e: CanonicalError) -> Self {
        match e {
            CanonicalError::Io(io) => ReviewError::Canonical(io.to_string()),
            CanonicalError::Malformed(m) => ReviewError::Canonical(m),
        }
    }
}

fn persist_error(e: crate::review_store::StoreError) -> ReviewError {
    match e {
        crate::review_store::StoreError::Io(io) => ReviewError::Persist(io),
    }
}

/// Whether a stored conclusion trace is the one for this run's current chain,
/// approved commit, attached directory, authorized target, backing report and
/// writeback outcome. Binding the display to the exact result and report keeps
/// `flow_cycle` from showing a run as concluded after its writeback proof is
/// invalidated, or a trace left by a superseded chain that shares the flow id.
fn trace_matches(
    trace: &ConclusionRecord,
    conclusion: &a2a_core::review_cycle::Conclusion,
    att: &Attachment,
    wb: &WritebackOutcome,
    wb_event: Option<&str>,
) -> bool {
    trace.approved_commit == conclusion.approved_commit
        && trace.requirements_sha256 == conclusion.chain.requirements_sha256
        && trace.plan_revision == conclusion.chain.plan_revision
        && trace.plan_sha256 == conclusion.chain.plan_sha256
        && trace.approval_report_sha256 == conclusion.approval_report_sha256
        && trace.run_directory == att.run_directory
        && trace.canonical_run_id == att.canonical_run_id
        && trace.outline_target == att.outline_document_id
        // The trace binds to the exact validated writeback source event: if the
        // current correlated writeback event differs (a changed or absent
        // publication), the recorded conclusion no longer holds.
        && trace.writeback_event_id.as_deref() == wb_event
        && outcome_matches(&trace.outcome, wb)
}

/// Whether a recorded trace outcome still matches the current writeback outcome.
/// If the canonical writeback result later changes (for example a verified
/// result becomes pending again), the recorded conclusion no longer holds.
fn outcome_matches(trace: &TraceOutcome, wb: &WritebackOutcome) -> bool {
    match (trace, wb) {
        (
            TraceOutcome::Verified {
                outline_revision,
                published_document,
            },
            WritebackOutcome::Verified { revision, document },
        ) => outline_revision == revision && published_document == document,
        (TraceOutcome::Skipped, WritebackOutcome::Skipped) => true,
        _ => false,
    }
}

/// The current approved audit, but only when it is the exact approval the
/// projection concludes on: its request is the one carrying the shown
/// submission. Sharing this one decision between the displayed writeback and the
/// conclusion keeps a timeline or writeback from attesting an approval the guard
/// does not rattach to the current implementation (C013-05).
fn current_approval(
    run: &CanonicalRun,
    repo: &Path,
    cycle: &ReviewCycle,
) -> Result<Option<crate::canonical_run::ApprovedAudit>, ReviewError> {
    let approved = run.approved_audit(repo)?;
    Ok(approved.filter(|a| cycle.current_approval_request() == Some(a.request_event_id.as_str())))
}

/// Whether two repository paths denote the same location, resolving symlinks
/// when both exist, otherwise comparing the strings.
fn same_path(a: &str, b: &str) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => a == b,
    }
}

fn phase_status_str(status: ReviewPhaseStatus) -> &'static str {
    match status {
        ReviewPhaseStatus::Pending => "pending",
        ReviewPhaseStatus::InProgress => "in_progress",
        ReviewPhaseStatus::ChangesRequested => "changes_requested",
        ReviewPhaseStatus::Done => "done",
        ReviewPhaseStatus::Stale => "stale",
    }
}

/// Map the canonical writeback outcome to a phase status for the timeline.
fn writeback_phase_status(outcome: &WritebackOutcome) -> &'static str {
    match outcome {
        WritebackOutcome::Verified { .. } | WritebackOutcome::Skipped => "done",
        WritebackOutcome::Pending => "pending",
        WritebackOutcome::Failed | WritebackOutcome::WrongTarget | WritebackOutcome::Unknown => {
            "changes_requested"
        }
    }
}

/// `Some(s)` when `s` is non-empty, else `None`, so an absent proof field is
/// omitted from the view rather than shown as an empty string.
fn non_empty(s: &str) -> Option<String> {
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

/// Build the per-phase timeline, with the evidence read from the canonical run.
/// Project one validated multi-audit round into its wire view, computing the
/// verdict comparison, the processing status and the consolidation blocks from
/// the pure `multi_audit` module.
fn build_audit_round_view(round: &MultiAuditRound) -> AuditRoundView {
    let blocks = match round.consolidation() {
        Ok(_) => Vec::new(),
        Err(bs) => bs.iter().map(|b| b.code().to_string()).collect(),
    };
    let leaves = round
        .leaves
        .iter()
        .map(|l| LeafReportView {
            role: l.role.clone(),
            auditor: l.auditor.clone(),
            engine: l.engine.clone(),
            focus: l.focus.clone(),
            verdict: l.verdict.code().to_string(),
            report_ref: l.report_ref.clone(),
            report_sha256: l.report_sha256.clone(),
            available: l.body.is_some(),
            body: l.body.clone(),
        })
        .collect();
    let arbitration = round.arbitration.as_ref().map(|a| ArbitrationReportView {
        arbitrator: a.arbitrator.clone(),
        verdict: a.verdict.code().to_string(),
        report_ref: a.report_ref.clone(),
        report_sha256: a.report_sha256.clone(),
        processed: a.processed,
        covered_roles: a.covered_roles.clone(),
        available: a.body.is_some(),
        body: a.body.clone(),
    });
    AuditRoundView {
        kind: round.kind.code().to_string(),
        index: round.index,
        outer_request_id: round.outer_request_id.clone(),
        status: round.status().code().to_string(),
        comparison: round.comparison().code().to_string(),
        commit: round.commit.clone(),
        expected_roles: round.expected_roles.clone(),
        leaves,
        arbitration,
        blocks,
    }
}

fn build_phase_views(cycle: &ReviewCycle, wb: &WritebackOutcome) -> Vec<ReviewPhaseView> {
    let inputs = cycle.inputs();
    Phase::ORDER
        .iter()
        .map(|&phase| {
            let status = if phase == Phase::Writeback {
                writeback_phase_status(wb).to_string()
            } else {
                phase_status_str(cycle.phase_status(phase)).to_string()
            };
            let mut evidence = Vec::new();
            match phase {
                // Plan phase: the submitted plan artifact and its digest.
                Phase::Plan => {
                    if let Some(p) = &inputs.plan {
                        evidence.push(EvidenceView {
                            phase: phase_name(phase).to_string(),
                            kind: "plan".to_string(),
                            iteration: Some(p.chain.plan_revision),
                            commit: None,
                            approved: None,
                            auditor: None,
                            request_event_id: None,
                            report_ref: Some(p.report_ref.clone()),
                            report_sha256: Some(p.report_sha256.clone()),
                            stale: false,
                        });
                    }
                }
                // Review phase: the independent plan-review verdict.
                Phase::Review => {
                    if let Some(r) = &inputs.review {
                        evidence.push(EvidenceView {
                            phase: phase_name(phase).to_string(),
                            kind: "plan_review".to_string(),
                            iteration: None,
                            commit: None,
                            approved: Some(r.approved),
                            auditor: Some(r.auditor.clone()),
                            request_event_id: None,
                            report_ref: Some(r.report_ref.clone()),
                            report_sha256: Some(r.report_sha256.clone()),
                            stale: cycle.phase_status(Phase::Review) == ReviewPhaseStatus::Stale,
                        });
                    }
                }
                Phase::Implementation => {
                    if let Some(i) = &inputs.implementation {
                        evidence.push(EvidenceView {
                            phase: phase_name(phase).to_string(),
                            kind: "implementation".to_string(),
                            iteration: Some(i.iteration),
                            commit: Some(i.commit.clone()),
                            approved: None,
                            auditor: None,
                            request_event_id: non_empty(&i.request_event_id),
                            report_ref: non_empty(&i.report_ref),
                            report_sha256: non_empty(&i.report_sha256),
                            stale: cycle.phase_status(Phase::Implementation)
                                == ReviewPhaseStatus::Stale,
                        });
                    }
                }
                Phase::Audit => {
                    if let Some(a) = &inputs.audit {
                        evidence.push(EvidenceView {
                            phase: phase_name(phase).to_string(),
                            kind: "code_review".to_string(),
                            iteration: Some(a.iteration),
                            commit: Some(a.commit.clone()),
                            approved: Some(a.approved),
                            auditor: Some(a.auditor.clone()),
                            request_event_id: None,
                            report_ref: Some(a.report_ref.clone()),
                            report_sha256: Some(a.report_sha256.clone()),
                            stale: cycle.phase_status(Phase::Audit) == ReviewPhaseStatus::Stale,
                        });
                    }
                }
                Phase::Writeback => {}
            }
            ReviewPhaseView {
                phase: phase_name(phase).to_string(),
                status,
                evidence,
            }
        })
        .collect()
}

fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Plan => "plan",
        Phase::Review => "review",
        Phase::Implementation => "implementation",
        Phase::Audit => "audit",
        Phase::Writeback => "writeback",
    }
}

/// Seeding helpers for a fully valid New Flow launch, shared by this crate's
/// tests and the desktop IPC test. Compiled only under `cfg(test)` or the
/// `test-support` feature, so none of it enters the release binary.
#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::*;
    use crate::agents_store::ProfileInput;
    use crate::dto::FlowLaunchRequest;
    use a2a_core::agents::ReasoningEffort;
    use a2a_core::projects::{ProjectScope, ProviderBinding};
    use a2a_core::templates::{Parameter, StateDef, TemplateBody, WorkflowManifest};
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::process::{Command as SysCommand, Stdio};

    /// The specs provider id bound in the seeded project.
    pub const PROVIDER: &str = "specs";

    fn git(path: &Path, args: &[&str]) {
        let status = SysCommand::new("git")
            .args(args)
            .current_dir(path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?} failed");
    }

    /// Initialize a git repository with one commit on `main`.
    pub fn init_repo(path: &Path) {
        std::fs::create_dir_all(path).unwrap();
        git(path, &["init", "-b", "main"]);
        git(path, &["config", "user.email", "it@example.com"]);
        git(path, &["config", "user.name", "it"]);
        git(path, &["commit", "--allow-empty", "-m", "root"]);
    }

    fn demo_manifest() -> WorkflowManifest {
        let states = BTreeMap::from([
            (
                "planning".to_string(),
                StateDef {
                    agent: Some("implementer".to_string()),
                    agent_by_mode: BTreeMap::new(),
                    transitions: BTreeMap::from([("go".to_string(), "completed".to_string())]),
                    extra: BTreeMap::new(),
                },
            ),
            (
                "completed".to_string(),
                StateDef {
                    agent: Some("implementer".to_string()),
                    agent_by_mode: BTreeMap::new(),
                    transitions: BTreeMap::new(),
                    extra: BTreeMap::new(),
                },
            ),
        ]);
        let parameters = BTreeMap::from([(
            "review_mode".to_string(),
            Parameter {
                config_key: None,
                default: serde_json::json!("single"),
                allowed: Some(vec![
                    serde_json::json!("single"),
                    serde_json::json!("multi"),
                ]),
            },
        )]);
        WorkflowManifest {
            name: "implementation-review".to_string(),
            version: 1,
            description: None,
            initial_state: "planning".to_string(),
            terminal_states: vec!["completed".to_string()],
            paused_states: vec![],
            state_owner: Some("implementer".to_string()),
            role_files: BTreeMap::from([
                ("implementer".to_string(), "implementer.md".to_string()),
                ("auditor".to_string(), "auditor.md".to_string()),
                ("arbitrator".to_string(), "arbitrator.md".to_string()),
            ]),
            protocol_file: "protocol.md".to_string(),
            parameters,
            states,
            extra: BTreeMap::new(),
        }
    }

    fn template_files() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("protocol.md".to_string(), "protocol".to_string()),
            ("implementer.md".to_string(), "impl".to_string()),
            ("auditor.md".to_string(), "audit".to_string()),
            ("arbitrator.md".to_string(), "arbitrate".to_string()),
        ])
    }

    fn profile(name: &str, engine: EngineKind) -> ProfileInput {
        ProfileInput {
            name: name.to_string(),
            engine,
            model: "m".to_string(),
            reasoning_effort: Some(ReasoningEffort::Medium),
            secret_env: None,
        }
    }

    /// A seeded daemon and the facts a launch request pins.
    pub struct SeededLaunch {
        pub app: AppState,
        pub dir: PathBuf,
        pub repo: PathBuf,
        pub spec_path: String,
        pub project_id: String,
        pub template_id: String,
        pub manifest_sha: String,
        pub host_id: String,
    }

    impl SeededLaunch {
        /// A single/us launch request for the seeded facts, with the given role
        /// overrides and prepared confirmation.
        pub fn request(
            &self,
            roles: BTreeMap<String, String>,
            prepared: Option<ResolvedSource>,
        ) -> FlowLaunchRequest {
            self.request_with_source(&self.spec_path, roles, prepared)
        }

        /// As `request`, but addressing a specific spec locator, so a test can
        /// use a locator relative to the project repository.
        pub fn request_with_source(
            &self,
            spec_source: &str,
            roles: BTreeMap<String, String>,
            prepared: Option<ResolvedSource>,
        ) -> FlowLaunchRequest {
            FlowLaunchRequest {
                project_id: self.project_id.clone(),
                spec_source: spec_source.to_string(),
                review_mode: ReviewMode::Single,
                decomposition: Decomposition::Us,
                host_id: self.host_id.clone(),
                template_id: self.template_id.clone(),
                template_revision: 1,
                manifest_sha256: self.manifest_sha.clone(),
                roles,
                tracker: None,
                writeback: false,
                prepared_source: prepared,
            }
        }

        /// A multi/us launch request for the seeded facts. Multi review resolves
        /// the implementer, two independent auditors and the arbitrator from the
        /// global engine preferences the seeding assigns.
        pub fn request_multi(&self, prepared: Option<ResolvedSource>) -> FlowLaunchRequest {
            FlowLaunchRequest {
                project_id: self.project_id.clone(),
                spec_source: self.spec_path.clone(),
                review_mode: ReviewMode::Multi,
                decomposition: Decomposition::Us,
                host_id: self.host_id.clone(),
                template_id: self.template_id.clone(),
                template_revision: 1,
                manifest_sha256: self.manifest_sha.clone(),
                roles: BTreeMap::new(),
                tracker: None,
                writeback: false,
                prepared_source: prepared,
            }
        }

        /// Remove the whole temporary workspace.
        pub fn cleanup(&self) {
            if let Some(parent) = self.dir.parent() {
                std::fs::remove_dir_all(parent).ok();
            }
        }
    }

    /// Build a daemon over the given directories with the event store the
    /// factory returns, seeding every store a valid launch needs. Reused across
    /// a simulated restart, and with an injected store for failure tests.
    pub fn build_over_with_store(
        dir: &Path,
        repo: &Path,
        make_store: impl FnOnce(FileEventLog) -> Arc<dyn EventStore>,
    ) -> SeededLaunch {
        build_over_seeded(dir, repo, make_store, Arc::new(OfflineHerdr))
    }

    /// As `build_over`, but with a reachable in-memory Herdr, so a recovery read
    /// yields a live (`Observed`) inventory rather than a cached one.
    pub fn build_over_reachable(dir: &Path, repo: &Path) -> SeededLaunch {
        build_over_seeded(
            dir,
            repo,
            |log| Arc::new(log),
            Arc::new(crate::herdr::MemoryHerdr::reachable("0.1.23", Vec::new())),
        )
    }

    /// As `build_over_reachable`, but with the event store the factory returns,
    /// so a test can combine a live (`Observed`) inventory with a journal read
    /// that faults partway, to exercise an indeterminate control at recovery.
    pub fn build_over_reachable_with_store(
        dir: &Path,
        repo: &Path,
        make_store: impl FnOnce(FileEventLog) -> Arc<dyn EventStore>,
    ) -> SeededLaunch {
        build_over_seeded(
            dir,
            repo,
            make_store,
            Arc::new(crate::herdr::MemoryHerdr::reachable("0.1.23", Vec::new())),
        )
    }

    /// As `build_over`, but with a caller-supplied Herdr, so a test can observe
    /// or delay the inventory call the recovery read makes.
    pub fn build_over_with_herdr(
        dir: &Path,
        repo: &Path,
        herdr: Arc<dyn HerdrControl>,
    ) -> SeededLaunch {
        build_over_seeded(dir, repo, |log| Arc::new(log), herdr)
    }

    /// A fresh seeded daemon whose host Herdr is the supplied one.
    pub fn seeded_with_herdr(herdr: Arc<dyn HerdrControl>) -> SeededLaunch {
        let base = std::env::temp_dir().join(format!("a2a-flow-svc-{}", Uuid::new_v4()));
        let dir = base.join("state");
        let repo = base.join("repo");
        std::fs::create_dir_all(&dir).unwrap();
        init_repo(&repo);
        std::fs::write(repo.join("US.md"), "# Spec\n\nInitial.\n").unwrap();
        build_over_with_herdr(&dir, &repo, herdr)
    }

    fn build_over_seeded(
        dir: &Path,
        repo: &Path,
        make_store: impl FnOnce(FileEventLog) -> Arc<dyn EventStore>,
        herdr: Arc<dyn HerdrControl>,
    ) -> SeededLaunch {
        let opened = FileEventLog::open(dir).unwrap();
        let engine = Engine::replay(&opened.events).unwrap();
        std::fs::create_dir_all(dir.join("projects")).unwrap();
        std::fs::create_dir_all(dir.join("flows")).unwrap();

        // The repository lives under the temporary base, so the policy's allowed
        // root is that base; project creation refuses anything else.
        let allowed = repo.parent().unwrap().to_path_buf();
        let mut projects = ProjectRegistry::load(
            ProjectStore::new(&dir.join("projects")),
            HostPolicy {
                allowed_root: Some(allowed.clone()),
                worktrees_root: Some(allowed.join("wt")),
            },
        )
        .unwrap();
        // Reuse a persisted project on a restart; the id must be stable because
        // the idempotency key depends on it.
        let project = match projects.list().first() {
            Some(existing) => existing.clone(),
            None => projects
                .create(
                    ProjectInput {
                        name: "Demo".to_string(),
                        repository: repo.to_path_buf(),
                        base_branch: "main".to_string(),
                        scope: ProjectScope {
                            allowed_providers: vec![PROVIDER.to_string()],
                        },
                        bindings: vec![ProviderBinding {
                            provider_id: PROVIDER.to_string(),
                            kind: ProviderKind::Specs,
                        }],
                    },
                    now_ms(),
                )
                .unwrap(),
        };

        std::fs::create_dir_all(dir.join("templates")).unwrap();
        let templates = TemplatesStore::open(&dir.join("templates")).unwrap();
        let template = match templates.list().into_iter().next() {
            Some(existing) => existing,
            None => templates
                .import(TemplateBody {
                    manifest: demo_manifest(),
                    files: template_files(),
                })
                .unwrap(),
        };
        let version = template.current();
        let manifest_sha = version.manifest_sha256.clone();
        let template_id = template.id.clone();

        // Persist the profiles and assignments so a simulated restart reopens the
        // same profile ids.
        let available = [EngineKind::Claude, EngineKind::Codex]
            .into_iter()
            .collect();
        std::fs::create_dir_all(dir.join("agents")).unwrap();
        let agents = AgentsStore::open_with(&dir.join("agents"), available).unwrap();
        if agents.profiles().is_empty() {
            let p1 = agents
                .create_profile(profile("impl", EngineKind::Claude))
                .unwrap();
            let p2 = agents
                .create_profile(profile("aud", EngineKind::Codex))
                .unwrap();
            // Assign every product role an engine, so a multi launch (which needs
            // A1, A2 and the arbitrator in addition to the single roles) resolves
            // from the global preferences just as a single launch does.
            let by_role = BTreeMap::from([
                (Role::Implementer, p1.id.clone()),
                (Role::Auditor, p2.id.clone()),
                (Role::A1, p1.id.clone()),
                (Role::A2, p2.id.clone()),
                (Role::Arbitrator, p2.id.clone()),
            ]);
            agents.set_assignments(RoleAssignments { by_role }).unwrap();
        }

        std::fs::create_dir_all(dir.join("hosts")).unwrap();
        let hosts = HostsStore::open(&dir.join("hosts")).unwrap();
        let host = match hosts.hosts().into_iter().next() {
            Some(existing) => existing,
            None => hosts
                .create(HostInput {
                    name: "local".to_string(),
                    kind: HostKind::Local,
                    executor: Executor::Herdr,
                    address: "local".to_string(),
                    os: Some("Linux".to_string()),
                    worktrees_root: repo.join("wt").to_string_lossy().into_owned(),
                    concurrency_limit: 4,
                    a2a_scope: Some("demo-scope".to_string()),
                })
                .unwrap(),
        };
        // Fresh capacity so the preflight host check passes.
        hosts
            .record_observation(
                &host.id,
                HostHealth::Connected,
                Some("0.1.23".to_string()),
                now_ms(),
            )
            .unwrap();

        let flows = FlowStore::open(&dir.join("flows")).unwrap();
        let reviews = ReviewStore::open(dir).unwrap();
        // The control projection lives alongside the review store at the data
        // root, matching the daemon bootstrap's `ControlStore::open(data_dir)`.
        let control = ControlStore::open(dir).unwrap();
        let app = AppState::build_full(
            engine,
            make_store(opened.log),
            agents,
            projects,
            SkillsStore::in_memory(),
            templates,
            TicketsStore::in_memory(),
            hosts,
            SessionsStore::in_memory(),
            herdr,
            flows,
            reviews,
            PreferencesStore::in_memory(),
            control,
        );
        app.reconcile_launches();

        SeededLaunch {
            app,
            dir: dir.to_path_buf(),
            repo: repo.to_path_buf(),
            spec_path: repo.join("US.md").to_string_lossy().into_owned(),
            project_id: project.id,
            template_id,
            manifest_sha,
            host_id: host.id,
        }
    }

    /// Build a daemon over the given directories on the durable journal.
    pub fn build_over(dir: &Path, repo: &Path) -> SeededLaunch {
        build_over_with_store(dir, repo, |log| Arc::new(log))
    }

    /// A fresh seeded daemon in a new temporary workspace with an initial spec.
    pub fn seeded() -> SeededLaunch {
        let base = std::env::temp_dir().join(format!("a2a-flow-svc-{}", Uuid::new_v4()));
        let dir = base.join("state");
        let repo = base.join("repo");
        std::fs::create_dir_all(&dir).unwrap();
        init_repo(&repo);
        std::fs::write(repo.join("US.md"), "# Spec\n\nInitial.\n").unwrap();
        build_over(&dir, &repo)
    }

    /// As `seeded`, but the host's Herdr is reachable, so a recovery read sees a
    /// live inventory.
    pub fn seeded_reachable() -> SeededLaunch {
        let base = std::env::temp_dir().join(format!("a2a-flow-svc-{}", Uuid::new_v4()));
        let dir = base.join("state");
        let repo = base.join("repo");
        std::fs::create_dir_all(&dir).unwrap();
        init_repo(&repo);
        std::fs::write(repo.join("US.md"), "# Spec\n\nInitial.\n").unwrap();
        build_over_reachable(&dir, &repo)
    }
}

#[cfg(test)]
mod review_tests {
    use super::test_support::{seeded, seeded_reachable};
    use super::*;
    use crate::client;
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    use a2a_core::skills::content_hash;

    const RUN_ID: &str = "canon-run-013";
    const IMPL: &str = "impl-agent";
    const DOC: &str = "doc-013";
    const PLAN_BODY: &str = "# Plan\n\nApproved plan r5.\n";

    /// How the fixture's canonical run should present its writeback. In the real
    /// harness the `OUTLINE_UPDATED`/`OUTLINE_WRITEBACK_SKIPPED` event is bare and
    /// correlates to the accepted audit by `in_reply_to`; the §12 proof (document,
    /// revision, read-back) lives in completion.md.
    enum WbEvent {
        None,
        Updated,
        Skipped,
    }

    /// Options for the canonical-run fixture. Defaults describe a complete,
    /// concludable single/us run with full request and verdict envelopes, audit
    /// reports whose embedded envelopes back the verdicts, and a verified
    /// writeback correlated to the approved audit.
    struct Fixture {
        run_id: String,
        status: String,
        review_mode: String,
        decomposition: String,
        auditor: String,
        code_approver: String,
        plan_approved: bool,
        include_code_approved: bool,
        commit_rev: String,
        requirements_body: String,
        plan_body: String,
        writeback_enabled: bool,
        writeback: WbEvent,
        /// The Outline document the run froze its source from (the authorized
        /// target). A different id models a writeback to an unauthorized target.
        requirements_doc: String,
        /// Whether the structured writeback result reports a verified publication.
        writeback_verified: bool,
        /// Whether the structured `outline_writeback` result is present at all (an
        /// update event without it is an incomplete, pending proof).
        include_writeback_struct: bool,
        /// How the structured result handled the pinned source: "UPDATED" (the
        /// source itself is the published document) or "SOURCE_UNCHANGED" (a
        /// managed child is published instead).
        source_action: String,
        /// The managed child document the harness published, when the source is
        /// preserved. The fixture writes a matching `outline-progress.json`.
        progress_doc: Option<String>,
        /// The parent the child's receipt names. Defaults to the pinned source; a
        /// different value models a child published under another document's tree.
        receipt_parent: String,
        /// Whether the receipt carries its run id and user story. When false, the
        /// receipt cannot prove it belongs to this run and US (an incomplete
        /// proof), which must stay pending.
        receipt_identity: bool,
        /// The document id the receipt names. Defaults to the published child; a
        /// different value models a receipt relative to another document, which
        /// does not describe this publication.
        receipt_document: Option<String>,
        /// A pending request id to write into the canonical state, for recovery
        /// correlation tests. `None` is the default (nothing pending).
        pending_event_id: Option<String>,
    }

    impl Fixture {
        fn complete(repo: &Path, spec_body: &str) -> Self {
            // Pin impl and audit to the repository's real HEAD commit.
            Self {
                run_id: RUN_ID.into(),
                status: "CODE_APPROVED".into(),
                review_mode: "single".into(),
                decomposition: "us".into(),
                auditor: "aud-agent".into(),
                code_approver: "aud-agent".into(),
                plan_approved: true,
                include_code_approved: true,
                commit_rev: head_sha(repo),
                requirements_body: spec_body.to_string(),
                plan_body: PLAN_BODY.into(),
                writeback_enabled: true,
                writeback: WbEvent::Updated,
                requirements_doc: DOC.into(),
                writeback_verified: true,
                include_writeback_struct: true,
                source_action: "UPDATED".into(),
                progress_doc: None,
                receipt_parent: DOC.into(),
                receipt_identity: true,
                receipt_document: None,
                pending_event_id: None,
            }
        }

        fn write(&self, dir: &Path, repo: &Path) -> PathBuf {
            std::fs::create_dir_all(dir.join("audits")).unwrap();
            std::fs::write(dir.join("requirements.md"), &self.requirements_body).unwrap();
            std::fs::write(dir.join("plan.md"), &self.plan_body).unwrap();
            // The implementation submission report the code-review request cites.
            std::fs::write(
                dir.join("implementation.md"),
                "# Implementation\n\nSubmission.\n",
            )
            .unwrap();
            let req_sha = content_hash(&self.requirements_body);
            let plan_sha = content_hash(&self.plan_body);
            let impl_sha = content_hash("# Implementation\n\nSubmission.\n");

            let launcher = serde_json::json!({
                "run_id": self.run_id,
                "user_story": "A2A-US-013",
                "project": "Demo",
                "repository": repo.to_string_lossy(),
                "base_branch": "main",
                "outline": { "document_id": DOC },
                "agents": { "implementer": IMPL, "auditor": self.auditor },
                "review_mode": self.review_mode,
                "decomposition": self.decomposition,
                "outline_auto_writeback": self.writeback_enabled,
            });
            std::fs::write(
                dir.join("launcher.json"),
                serde_json::to_vec_pretty(&launcher).unwrap(),
            )
            .unwrap();

            // Both verdict ids are processed by the implementer.
            let mut processed = vec!["evt-plan"];
            if self.include_code_approved {
                processed.push("evt-code");
            }
            // The structured writeback result the harness records (§12), present
            // only for a verified/attempted update with the structure written.
            let outline_writeback =
                if matches!(self.writeback, WbEvent::Updated) && self.include_writeback_struct {
                    serde_json::json!({
                        "action": "UPDATED",
                        "verified": self.writeback_verified,
                        "requirements_action": self.source_action,
                        "requirements_revision": 8,
                        "progress_document_id": self.progress_doc,
                    })
                } else {
                    serde_json::Value::Null
                };
            // The receipt for a published managed child (outline-progress.json).
            if let Some(child) = &self.progress_doc {
                let mut receipt = serde_json::json!({
                    "schema_version": 1,
                    "parent_id": self.receipt_parent,
                    "status": "PUBLISHED",
                    "document_id": self.receipt_document.as_deref().unwrap_or(child),
                    "revision": serde_json::Value::Null,
                });
                if self.receipt_identity {
                    receipt["user_story"] = serde_json::json!("A2A-US-013");
                    receipt["run_id"] = serde_json::json!(self.run_id);
                }
                std::fs::write(
                    dir.join("outline-progress.json"),
                    serde_json::to_vec_pretty(&receipt).unwrap(),
                )
                .unwrap();
            }
            let state = serde_json::json!({
                "status": self.status,
                "requirements": {
                    "sha256": req_sha,
                    "snapshot": "requirements.md",
                    "document_id": self.requirements_doc,
                },
                "git": { "base_sha": self.commit_rev, "submitted_sha": self.commit_rev, "branch": "main", "worktree": repo.to_string_lossy() },
                "plan": {
                    "revision": 5,
                    "sha256": plan_sha,
                    "approved_sha256": if self.plan_approved { Some(plan_sha.clone()) } else { None },
                },
                "code": {
                    "iteration": 1,
                    "approved_commit": if self.include_code_approved { Some(self.commit_rev.clone()) } else { None },
                },
                "processed_event_ids": processed,
                "pending_event_id": self.pending_event_id,
                "outline_writeback": outline_writeback,
            });
            std::fs::write(
                dir.join("state.json"),
                serde_json::to_vec_pretty(&state).unwrap(),
            )
            .unwrap();

            // The implementer's plan-review request and the auditor's reply.
            let mut events = vec![
                serde_json::json!({
                    "event_id": "evt-plan-req", "type": "PLAN_REVIEW_REQUEST",
                    "run_id": self.run_id.as_str(), "from": IMPL, "to": self.auditor,
                    "user_story": "A2A-US-013", "base_sha": self.commit_rev,
                    "requirements_sha256": req_sha, "plan_revision": 5, "plan_sha256": plan_sha,
                }),
                serde_json::json!({
                    "event_id": "evt-plan", "type": "PLAN_APPROVED",
                    "run_id": self.run_id.as_str(), "from": self.auditor, "to": IMPL,
                    "in_reply_to": "evt-plan-req",
                    "requirements_sha256": req_sha, "plan_revision": 5, "plan_sha256": plan_sha,
                    "artifact": "audits/plan-r5-evt-plan-req.md",
                }),
            ];
            self.write_report(ReportSpec {
                rel: "audits/plan-r5-evt-plan-req.md",
                event_id: "evt-plan",
                kind: "PLAN_APPROVED",
                reply: "evt-plan-req",
                from: &self.auditor,
                req_sha: &req_sha,
                plan_sha: &plan_sha,
                code_commit: None,
                dir,
            });

            // The implementer's code-review request and the auditor's verdict.
            if self.include_code_approved {
                events.push(serde_json::json!({
                    "event_id": "evt-code-req", "type": "CODE_REVIEW_REQUEST",
                    "run_id": self.run_id.as_str(), "from": IMPL, "to": self.auditor,
                    "user_story": "A2A-US-013", "base_sha": self.commit_rev,
                    "requirements_sha256": req_sha, "plan_revision": 5, "plan_sha256": plan_sha,
                    "iteration": 1, "commit_sha": self.commit_rev, "artifact": "implementation.md",
                    "artifact_sha256": impl_sha,
                }));
                events.push(serde_json::json!({
                    "event_id": "evt-code", "type": "CODE_APPROVED",
                    "run_id": self.run_id.as_str(), "from": self.code_approver, "to": IMPL,
                    "in_reply_to": "evt-code-req",
                    "requirements_sha256": req_sha, "plan_revision": 5, "plan_sha256": plan_sha,
                    "iteration": 1, "commit_sha": self.commit_rev, "artifact": "audits/code-i1-evt-code-req.md",
                }));
                self.write_report(ReportSpec {
                    rel: "audits/code-i1-evt-code-req.md",
                    event_id: "evt-code",
                    kind: "CODE_APPROVED",
                    reply: "evt-code-req",
                    from: &self.code_approver,
                    req_sha: &req_sha,
                    plan_sha: &plan_sha,
                    code_commit: Some(&self.commit_rev),
                    dir,
                });
            }

            // The writeback event is bare and correlates to the accepted audit by
            // in_reply_to; the structured result lives in state.json (§12).
            match &self.writeback {
                WbEvent::Updated => events.push(serde_json::json!({
                    "event_id": "evt-wb", "type": "OUTLINE_UPDATED",
                    "run_id": self.run_id.as_str(), "from": IMPL,
                    "in_reply_to": "evt-code", "internal": true,
                })),
                WbEvent::Skipped => events.push(serde_json::json!({
                    "event_id": "evt-wb", "type": "OUTLINE_WRITEBACK_SKIPPED",
                    "run_id": self.run_id.as_str(), "from": IMPL,
                    "in_reply_to": "evt-code", "internal": true,
                })),
                WbEvent::None => {}
            }
            let mut jsonl = String::new();
            for e in events {
                jsonl.push_str(&serde_json::to_string(&e).unwrap());
                jsonl.push('\n');
            }
            std::fs::write(dir.join("events.jsonl"), jsonl).unwrap();
            dir.to_path_buf()
        }

        /// Write an immutable report whose last line is the verdict envelope,
        /// carrying every decision field (digests, plan revision, and for a code
        /// verdict the iteration and commit) so the reader can tie the report
        /// bytes to the exact submission, not merely to the verdict id.
        fn write_report(&self, spec: ReportSpec) {
            let mut envelope = serde_json::json!({
                "event_id": spec.event_id, "type": spec.kind,
                "run_id": self.run_id.as_str(), "user_story": "A2A-US-013",
                "from": spec.from, "to": IMPL, "in_reply_to": spec.reply,
                "base_sha": self.commit_rev,
                "requirements_sha256": spec.req_sha, "plan_revision": 5,
                "plan_sha256": spec.plan_sha, "artifact": spec.rel,
            });
            if let Some(commit) = spec.code_commit {
                envelope["iteration"] = serde_json::json!(1);
                envelope["commit_sha"] = serde_json::json!(commit);
            }
            let body = format!(
                "# Independent review\n\nVerdict {}.\n\n{}\n",
                spec.kind,
                serde_json::to_string(&envelope).unwrap()
            );
            std::fs::write(spec.dir.join(spec.rel), body).unwrap();
        }
    }

    /// The fields of one immutable report the fixture writes.
    struct ReportSpec<'a> {
        rel: &'a str,
        event_id: &'a str,
        kind: &'a str,
        reply: &'a str,
        from: &'a str,
        req_sha: &'a str,
        plan_sha: &'a str,
        code_commit: Option<&'a str>,
        dir: &'a Path,
    }

    fn head_sha(repo: &Path) -> String {
        let out = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo)
            .output()
            .expect("git rev-parse");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// Seed a daemon, launch a committed single/us flow, and return the run id,
    /// the resolved spec body (whose content hash the launch pinned), the
    /// workspace base directory and the repository.
    async fn launched() -> (AppState, String, String, PathBuf, PathBuf) {
        let s = seeded();
        let dry = s
            .app
            .preflight_flow(s.request(BTreeMap::new(), None))
            .await
            .unwrap();
        let outcome = s
            .app
            .launch_flow(s.request(BTreeMap::new(), Some(dry.resolved_source.clone())))
            .await
            .unwrap();
        let run_id = outcome.run.expect("launched").run_id;
        let base = s.dir.parent().unwrap().to_path_buf();
        // The frozen snapshot must reproduce the launch-pinned spec_sha256,
        // which hashes the resolved body, not the raw file.
        let body = s
            .app
            .resolve_document(s.spec_path.clone())
            .await
            .unwrap()
            .body;
        assert_eq!(
            a2a_core::skills::content_hash(&body),
            dry.resolved_source.spec_sha256
        );
        (s.app, run_id, body, base, s.repo.clone())
    }

    /// As `launched`, but on a host whose Herdr is reachable, so a recovery read
    /// yields a live (`Observed`) inventory.
    async fn launched_reachable() -> (AppState, String, String, PathBuf, PathBuf) {
        let s = seeded_reachable();
        let dry = s
            .app
            .preflight_flow(s.request(BTreeMap::new(), None))
            .await
            .unwrap();
        let outcome = s
            .app
            .launch_flow(s.request(BTreeMap::new(), Some(dry.resolved_source.clone())))
            .await
            .unwrap();
        let run_id = outcome.run.expect("launched").run_id;
        let base = s.dir.parent().unwrap().to_path_buf();
        let body = s
            .app
            .resolve_document(s.spec_path.clone())
            .await
            .unwrap()
            .body;
        (s.app, run_id, body, base, s.repo.clone())
    }

    fn canon_dir(base: &Path) -> PathBuf {
        let dir = base.join(format!("canon-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Append a coordinator `held` acknowledgment to a canonical run's journal,
    /// authored by the pinned coordinator, so a pause confirms on reconcile.
    fn append_control_ack(dir: &Path, canonical: &str, action_id: &str, applicable_at: u64) {
        use std::io::Write;
        let line = serde_json::json!({
            "type": "control_ack",
            "run_id": canonical,
            "action_id": action_id,
            "applicable_at_cursor": applicable_at,
            "decision": "held",
            "from": IMPL,
        });
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(dir.join("events.jsonl"))
            .unwrap();
        writeln!(f, "{line}").unwrap();
    }

    /// Append a review request to a canonical run's journal, with chosen roles,
    /// to model the pending demand a phase may or may not legitimately await.
    fn append_review_request(
        dir: &Path,
        canonical: &str,
        event_id: &str,
        kind: &str,
        from: &str,
        to: &str,
    ) {
        use std::io::Write;
        let line = serde_json::json!({
            "event_id": event_id,
            "type": kind,
            "run_id": canonical,
            "from": from,
            "to": to,
        });
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(dir.join("events.jsonl"))
            .unwrap();
        writeln!(f, "{line}").unwrap();
    }

    /// Append a review request that carries no run id, to model a demand from the
    /// right roles that names no run (which must not correlate).
    fn append_review_request_without_run(
        dir: &Path,
        event_id: &str,
        kind: &str,
        from: &str,
        to: &str,
    ) {
        use std::io::Write;
        let line = serde_json::json!({
            "event_id": event_id,
            "type": kind,
            "from": from,
            "to": to,
        });
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(dir.join("events.jsonl"))
            .unwrap();
        writeln!(f, "{line}").unwrap();
    }

    /// Rewrite a canonical run's recorded working branch, to model a branch that
    /// no longer matches the repository.
    fn rewrite_canonical_branch(dir: &Path, branch: &str) {
        let mut state: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("state.json")).unwrap())
                .unwrap();
        state["git"]["branch"] = serde_json::Value::String(branch.to_string());
        std::fs::write(
            dir.join("state.json"),
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .unwrap();
    }

    /// Rewrite a canonical run's recorded worktree, to model a worktree that
    /// points at an absent or non-Git directory.
    fn rewrite_canonical_worktree(dir: &Path, worktree: &str) {
        let mut state: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("state.json")).unwrap())
                .unwrap();
        state["git"]["worktree"] = serde_json::Value::String(worktree.to_string());
        std::fs::write(
            dir.join("state.json"),
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .unwrap();
    }

    /// Remove a canonical run's recorded working references, to model a run with
    /// no branch or worktree recorded.
    fn clear_canonical_worktree_branch(dir: &Path) {
        let mut state: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("state.json")).unwrap())
                .unwrap();
        if let Some(git) = state.get_mut("git").and_then(|g| g.as_object_mut()) {
            git.remove("branch");
            git.remove("worktree");
        }
        std::fs::write(
            dir.join("state.json"),
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .unwrap();
    }

    /// Rewrite a canonical run's recorded base commit, to model a base that
    /// diverged from the one pinned at attach time.
    fn rewrite_canonical_base(dir: &Path, new_base: &str) {
        let mut state: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("state.json")).unwrap())
                .unwrap();
        state["git"]["base_sha"] = serde_json::Value::String(new_base.to_string());
        std::fs::write(
            dir.join("state.json"),
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .unwrap();
    }

    /// Remove a canonical run's recorded base commit, to model required Git
    /// evidence that disappeared after the attachment pinned it.
    fn clear_canonical_base(dir: &Path) {
        let mut state: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("state.json")).unwrap())
                .unwrap();
        state["git"] = serde_json::json!({});
        std::fs::write(
            dir.join("state.json"),
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .unwrap();
    }

    /// Overwrite a canonical run's recorded status, to drive the per-phase
    /// recovery evidence rule.
    fn rewrite_canonical_status(dir: &Path, status: &str) {
        let mut state: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("state.json")).unwrap())
                .unwrap();
        state["status"] = serde_json::Value::String(status.to_string());
        std::fs::write(
            dir.join("state.json"),
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn attach_binds_by_content_and_cycle_is_traceable() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);

        let view = app
            .attach_run(&run_id, &dir.to_string_lossy())
            .expect("attach");
        assert!(view.attached && view.supported);
        assert!(view.conclusion_ready, "blocks: {:?}", view.blocks);
        assert_eq!(view.phases.len(), 5);
        assert_eq!(view.writeback.outcome, "verified");

        // Each phase carries its own canonical proof (C013-05).
        let phase = |name: &str| {
            view.phases
                .iter()
                .find(|p| p.phase == name)
                .unwrap()
                .clone()
        };
        let plan = phase("plan");
        assert_eq!(plan.status, "done");
        assert_eq!(plan.evidence[0].report_ref.as_deref(), Some("plan.md"));
        let review = phase("review");
        assert_eq!(review.status, "done");
        assert_eq!(review.evidence[0].auditor.as_deref(), Some("aud-agent"));
        assert_eq!(
            review.evidence[0].report_ref.as_deref(),
            Some("audits/plan-r5-evt-plan-req.md")
        );
        let implementation = phase("implementation");
        assert_eq!(implementation.status, "done");
        assert!(implementation.evidence[0].commit.is_some());
        let audit = phase("audit");
        assert_eq!(audit.status, "done");
        assert_eq!(audit.evidence[0].approved, Some(true));
        assert_eq!(
            audit.evidence[0].report_ref.as_deref(),
            Some("audits/code-i1-evt-code-req.md")
        );
        assert!(!audit.evidence[0]
            .report_sha256
            .as_deref()
            .unwrap()
            .is_empty());

        // The nominal journey concludes through the same entry point, verified.
        let outcome = app.conclude_flow(&run_id, DOC).expect("concluded");
        assert!(outcome.concluded);
        assert_eq!(outcome.writeback, "verified");
        assert!(app.flow_cycle(&run_id).unwrap().concluded);
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn attach_refuses_mismatched_content() {
        let (app, run_id, _body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        let fx = Fixture::complete(&repo, "different spec body\n");
        fx.write(&dir, &repo);
        let err = app.attach_run(&run_id, &dir.to_string_lossy()).unwrap_err();
        assert!(matches!(err, ReviewError::AttachMismatch(_)), "{err:?}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn attach_refuses_a_directory_outside_the_authorized_root() {
        let (app, run_id, body, base, repo) = launched().await;
        let outside = std::env::temp_dir().join(format!("a2a-outside-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&outside).unwrap();
        Fixture::complete(&repo, &body).write(&outside, &repo);
        let err = app
            .attach_run(&run_id, &outside.to_string_lossy())
            .unwrap_err();
        assert!(matches!(err, ReviewError::PathNotAllowed), "{err:?}");
        std::fs::remove_dir_all(&outside).ok();
        std::fs::remove_dir_all(&base).ok();
    }

    // Launch a committed multi/us flow and return the run id, the resolved spec
    // body whose hash the launch pinned, the workspace base and the repository,
    // mirroring `launched()` for the single topology.
    async fn launched_multi() -> (AppState, String, String, PathBuf, PathBuf) {
        let s = seeded();
        let dry = s.app.preflight_flow(s.request_multi(None)).await.unwrap();
        assert!(dry.ok, "multi dry run: {:?}", dry.failures);
        let outcome = s
            .app
            .launch_flow(s.request_multi(Some(dry.resolved_source.clone())))
            .await
            .unwrap();
        let run_id = outcome.run.expect("launched").run_id;
        let base = s.dir.parent().unwrap().to_path_buf();
        let body = s
            .app
            .resolve_document(s.spec_path.clone())
            .await
            .unwrap()
            .body;
        (s.app, run_id, body, base, s.repo.clone())
    }

    // Write a complete multi/us canonical run (protocol section 10) that binds to
    // the launched flow: a review-local journal with two independent leaf reports
    // and an arbitral decision whose body cites each leaf's digest, the outer
    // request and verdict logged globally, and a frozen snapshot that reproduces
    // the launch-pinned spec hash. Returns the review-local directory.
    fn write_multi_run(dir: &Path, repo: &Path, body: &str) {
        const ARB: &str = "arb-agent";
        const A1: &str = "leaf-one";
        const A2: &str = "leaf-two";
        const CANON: &str = "canon-multi-019";
        const US: &str = "A2A-US-019";
        let round_dir = "audits/plan/revision-01/evt-outer";
        std::fs::create_dir_all(dir.join(round_dir)).unwrap();
        std::fs::write(dir.join("requirements.md"), body).unwrap();
        std::fs::write(dir.join("plan.md"), PLAN_BODY).unwrap();
        let req_sha = content_hash(body);
        let plan_sha = content_hash(PLAN_BODY);
        let base = head_sha(repo);

        let launcher = serde_json::json!({
            "run_id": CANON,
            "user_story": US,
            "project": "Demo",
            "repository": repo.to_string_lossy(),
            "base_branch": "main",
            "outline": { "document_id": DOC },
            "agents": {
                "implementer": IMPL, "auditor": ARB, "arbitrator": ARB,
                "auditors": { "a1": A1, "a2": A2 },
            },
            "review_mode": "multi",
            "decomposition": "us",
            "agent_roles": {
                "a1": { "engine": "claude", "focus": "functional_correctness" },
                "a2": { "engine": "codex", "focus": "architecture_robustness" },
            },
            "outline_auto_writeback": false,
        });
        std::fs::write(
            dir.join("launcher.json"),
            serde_json::to_vec_pretty(&launcher).unwrap(),
        )
        .unwrap();

        let state = serde_json::json!({
            "status": "REVIEWING",
            "requirements": { "sha256": req_sha, "snapshot": "requirements.md", "document_id": DOC },
            "git": { "base_sha": base },
            "plan": { "revision": 1, "sha256": plan_sha },
            "code": { "iteration": 0 },
            "processed_event_ids": ["evt-final"],
        });
        std::fs::write(
            dir.join("state.json"),
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .unwrap();

        let outer = serde_json::json!({
            "event_id": "evt-outer", "type": "PLAN_REVIEW_REQUEST",
            "run_id": CANON, "from": IMPL, "to": ARB, "user_story": US,
            "requirements_sha256": req_sha, "plan_revision": 1, "plan_sha256": plan_sha,
        });
        let final_env = serde_json::json!({
            "event_id": "evt-final", "type": "PLAN_CHANGES_REQUESTED",
            "run_id": CANON, "from": ARB, "to": IMPL, "in_reply_to": "evt-outer",
            "user_story": US, "requirements_sha256": req_sha,
            "plan_revision": 1, "plan_sha256": plan_sha,
            "artifact": format!("{round_dir}/arbitration.md"),
        });
        let wrapped_outer = serde_json::json!({
            "logged_at": "2026-12-28T00:00:00Z", "direction": "outbound", "event": outer.clone(),
        });
        std::fs::write(
            dir.join("events.jsonl"),
            format!(
                "{}\n{}\n",
                serde_json::to_string(&wrapped_outer).unwrap(),
                serde_json::to_string(&final_env).unwrap(),
            ),
        )
        .unwrap();

        // One leaf: its response, immutable report embedding that exact response,
        // and the digest the journal records. Returns (response, child, digest).
        let leaf = |role: &str, name: &str, file: &str, kind: &str| {
            let resp = serde_json::json!({
                "event_id": format!("evt-{role}-resp"), "type": kind,
                "run_id": CANON, "from": name, "to": ARB,
                "in_reply_to": format!("evt-{role}-req"),
                "parent_request_id": "evt-outer", "review_role": role,
                "user_story": US, "requirements_sha256": req_sha,
                "plan_revision": 1, "plan_sha256": plan_sha,
                "artifact": format!("{round_dir}/{file}"),
            });
            let report = format!(
                "# Leaf {role}\n\nFindings and rationale.\n\n```json\n{}\n```\n",
                serde_json::to_string_pretty(&resp).unwrap()
            );
            std::fs::write(dir.join(round_dir).join(file), &report).unwrap();
            let request = serde_json::json!({
                "event_id": format!("evt-{role}-req"), "type": "PLAN_REVIEW_REQUEST",
                "run_id": CANON, "from": ARB, "to": name,
                "parent_request_id": "evt-outer", "review_role": role,
                "user_story": US, "requirements_sha256": req_sha,
                "plan_revision": 1, "plan_sha256": plan_sha,
            });
            let child = serde_json::json!({
                "request": request, "delivery": "SENT", "response": resp,
                "report_sha256": content_hash(&report),
            });
            (child, content_hash(&report))
        };

        let (a1_child, a1_sha) = leaf("a1", A1, "auditor-a1-claude.md", "PLAN_APPROVED");
        let (a2_child, a2_sha) = leaf("a2", A2, "auditor-a2-codex.md", "PLAN_CHANGES_REQUESTED");

        let arb_body = format!(
            "# Arbitration\n\nLeaf a1 report auditor-a1-claude.md sha256 {a1_sha}\nLeaf a2 report auditor-a2-codex.md sha256 {a2_sha}\n\n```json\n{}\n```\n",
            serde_json::to_string_pretty(&final_env).unwrap()
        );
        std::fs::write(dir.join(round_dir).join("arbitration.md"), &arb_body).unwrap();

        let review = serde_json::json!({
            "run_id": CANON,
            "status": "DECIDED",
            "parent_request": outer,
            "final_response": final_env,
            "children": { "a1": a1_child, "a2": a2_child },
        });
        std::fs::write(
            dir.join(round_dir).join("review.json"),
            serde_json::to_vec_pretty(&review).unwrap(),
        )
        .unwrap();
    }

    // The successful native path for a multi review: a committed multi/us flow is
    // attached to a canonical multi run, and the multi-audit projection reads
    // back over the same boundary with two independent leaves and a confirmed
    // arbitral decision. This exercises attach_run and flow_audits together, not
    // the round reader alone.
    #[tokio::test]
    async fn attach_multi_binds_and_flow_audits_reads_two_leaves_and_a_decision() {
        let (app, run_id, body, base, repo) = launched_multi().await;
        let dir = canon_dir(&base);
        write_multi_run(&dir, &repo, &body);

        // Attach binds the flow to the canonical multi run. The returned single
        // cycle reads unsupported for a multi topology; the multi projection is
        // the view that reflects the binding.
        app.attach_run(&run_id, &dir.to_string_lossy())
            .expect("attach a multi run");

        let audit = app.flow_audits(&run_id).expect("read the multi projection");
        assert!(audit.supported && audit.attached);
        assert_eq!(audit.review_mode, ReviewMode::Multi);
        assert_eq!(audit.rounds.len(), 1, "one plan round");
        let round = &audit.rounds[0];
        assert_eq!(round.leaves.len(), 2, "two independent leaves");
        assert!(round.leaves.iter().any(|l| l.role == "a1" && l.available));
        assert!(round.leaves.iter().any(|l| l.role == "a2" && l.available));
        assert_eq!(round.comparison, "diverged");
        let arb = round.arbitration.as_ref().expect("an arbitral decision");
        assert!(arb.available, "the arbitral report is readable in full");
        assert!(
            arb.covered_roles.contains(&"a1".to_string())
                && arb.covered_roles.contains(&"a2".to_string()),
            "the decision covers both leaves"
        );
        // The verdict is logged globally and processed, so it reads as confirmed.
        assert!(arb.processed);
        assert_eq!(round.status, "processed");

        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn attach_refuses_a_topology_the_flow_does_not_share() {
        // The launched flow is single/us. A tickets-decomposed run is out of
        // scope entirely; a multi run is us-decomposed but the wrong review mode,
        // so it is refused as a topology mismatch rather than bound to a single
        // flow.
        let (app, run_id, body, base, repo) = launched().await;

        let tickets_dir = canon_dir(&base);
        let mut tickets = Fixture::complete(&repo, &body);
        tickets.decomposition = "tickets".into();
        tickets.write(&tickets_dir, &repo);
        let err = app
            .attach_run(&run_id, &tickets_dir.to_string_lossy())
            .unwrap_err();
        assert!(matches!(err, ReviewError::UnsupportedTopology), "{err:?}");

        let multi_dir = canon_dir(&base);
        let mut multi = Fixture::complete(&repo, &body);
        multi.review_mode = "multi".into();
        multi.write(&multi_dir, &repo);
        let err = app
            .attach_run(&run_id, &multi_dir.to_string_lossy())
            .unwrap_err();
        assert!(matches!(err, ReviewError::AttachMismatch(_)), "{err:?}");

        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn conclude_blocks_without_an_independent_approval() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        let mut fx = Fixture::complete(&repo, &body);
        fx.include_code_approved = false;
        fx.write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let err = app.conclude_flow(&run_id, "doc-013").unwrap_err();
        match err {
            ReviewError::CannotConclude(blocks) => {
                assert!(blocks.contains(&ConclusionBlock::NoIndependentApproval));
            }
            other => panic!("{other:?}"),
        }
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn a_verdict_from_a_non_auditor_is_not_independent() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        let mut fx = Fixture::complete(&repo, &body);
        fx.code_approver = "impl-agent".into(); // not the assigned auditor
        fx.write(&dir, &repo);
        let view = app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        assert!(!view.conclusion_ready);
        let err = app.conclude_flow(&run_id, "doc-013").unwrap_err();
        assert!(matches!(err, ReviewError::CannotConclude(_)), "{err:?}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn conclude_refuses_an_unauthorized_target() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let err = app.conclude_flow(&run_id, "some-other-doc").unwrap_err();
        assert!(matches!(err, ReviewError::WritebackUnauthorized), "{err:?}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn a_required_writeback_not_yet_done_is_pending() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        let mut fx = Fixture::complete(&repo, &body);
        fx.writeback_enabled = true;
        fx.writeback = WbEvent::None;
        fx.write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let err = app.conclude_flow(&run_id, "doc-013").unwrap_err();
        assert!(matches!(err, ReviewError::WritebackPending), "{err:?}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn conclude_is_verified_and_the_trace_persists() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let outcome = app.conclude_flow(&run_id, "doc-013").expect("concluded");
        assert!(outcome.concluded);
        assert_eq!(outcome.writeback, "verified");
        // The trace is persisted and re-read as part of the cycle view.
        let view = app.flow_cycle(&run_id).unwrap();
        assert!(view.concluded);
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn a_disabled_policy_concludes_as_not_applicable() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        let mut fx = Fixture::complete(&repo, &body);
        fx.writeback_enabled = false;
        fx.writeback = WbEvent::Skipped;
        fx.write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let outcome = app.conclude_flow(&run_id, "doc-013").expect("concluded");
        assert!(outcome.concluded);
        assert_eq!(outcome.writeback, "skipped");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn a_report_reference_that_escapes_audits_is_refused() {
        let (app, run_id, body, base, repo) = launched().await;
        // Plant a sensitive file beside the run, then point the verdict's report
        // outside audits/ at it. Reading the cycle must refuse, not read it.
        std::fs::write(base.join("secret.md"), "secret\n").unwrap();
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        let journal = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
        std::fs::write(
            dir.join("events.jsonl"),
            journal.replace("audits/code-i1-evt-code-req.md", "../secret.md"),
        )
        .unwrap();
        let err = app.attach_run(&run_id, &dir.to_string_lossy()).unwrap_err();
        assert!(matches!(err, ReviewError::Canonical(_)), "{err:?}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn reattaching_to_a_different_run_is_refused() {
        let (app, run_id, body, base, repo) = launched().await;
        // Attach and conclude against the first canonical run.
        let dir_a = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir_a, &repo);
        app.attach_run(&run_id, &dir_a.to_string_lossy()).unwrap();
        app.conclude_flow(&run_id, "doc-013").expect("concluded");
        assert!(app.flow_cycle(&run_id).unwrap().concluded);

        // Re-pointing the same flow at a different canonical run is refused:
        // rebinding is a human recovery action, not a silent two-step swap that
        // could drop a trace without writing the new attachment. The original
        // attachment and its conclusion survive unchanged.
        let dir_b = canon_dir(&base);
        fixture_other_run(&repo, &body).write(&dir_b, &repo);
        let err = app
            .attach_run(&run_id, &dir_b.to_string_lossy())
            .unwrap_err();
        assert!(matches!(err, ReviewError::AttachMismatch(_)), "{err:?}");
        let view = app.flow_cycle(&run_id).unwrap();
        assert_eq!(
            view.run_directory.as_deref(),
            Some(dir_a.to_string_lossy().as_ref())
        );
        assert!(view.concluded, "the original conclusion must remain");
        std::fs::remove_dir_all(&base).ok();
    }

    fn fixture_other_run(repo: &Path, body: &str) -> Fixture {
        let mut fx = Fixture::complete(repo, body);
        fx.run_id = "canon-run-014".into();
        fx.plan_body = "# Plan\n\nA different plan.\n".into();
        fx
    }

    #[tokio::test]
    async fn a_writeback_to_another_document_is_refused_as_unauthorized() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        // The run's frozen source document is not the authorized target, so the
        // writeback concerns another document and is refused (D2).
        let mut fx = Fixture::complete(&repo, &body);
        fx.requirements_doc = "11111111-1111-1111-1111-111111111111".into();
        fx.write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        // The cycle shows the target violation, and concluding on the authorized
        // target is refused with 403, not left pending (DD3).
        assert_eq!(
            app.flow_cycle(&run_id).unwrap().writeback.outcome,
            "wrong_target"
        );
        let err = app.conclude_flow(&run_id, "doc-013").unwrap_err();
        assert!(matches!(err, ReviewError::WritebackUnauthorized), "{err:?}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn a_preserved_source_with_a_published_child_concludes_on_the_child() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        // The real US-012 shape: the pinned source is preserved (SOURCE_UNCHANGED)
        // and a managed child is published, its receipt tying it to the pinned
        // parent, this run and this user story. The outcome carries the child.
        let mut fx = Fixture::complete(&repo, &body);
        fx.source_action = "SOURCE_UNCHANGED".into();
        fx.progress_doc = Some("22222222-2222-2222-2222-222222222222".into());
        fx.receipt_parent = DOC.into();
        fx.write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let view = app.flow_cycle(&run_id).unwrap();
        assert_eq!(view.writeback.outcome, "verified");
        assert_eq!(
            view.writeback.published_document.as_deref(),
            Some("22222222-2222-2222-2222-222222222222"),
        );
        assert_eq!(view.writeback.authorized_target.as_deref(), Some(DOC));
        let outcome = app.conclude_flow(&run_id, "doc-013").expect("concluded");
        assert_eq!(outcome.writeback, "verified");
        assert!(app.flow_cycle(&run_id).unwrap().concluded);
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn a_child_published_under_another_parent_is_refused() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        // The source is the authorized one, but the published child's receipt names
        // a different parent: the publication landed in another document's tree, a
        // target violation refused at conclusion (D2), not a pending result.
        let mut fx = Fixture::complete(&repo, &body);
        fx.source_action = "SOURCE_UNCHANGED".into();
        fx.progress_doc = Some("33333333-3333-3333-3333-333333333333".into());
        fx.receipt_parent = "99999999-9999-9999-9999-999999999999".into();
        fx.write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        assert_eq!(
            app.flow_cycle(&run_id).unwrap().writeback.outcome,
            "wrong_target"
        );
        let err = app.conclude_flow(&run_id, "doc-013").unwrap_err();
        assert!(matches!(err, ReviewError::WritebackUnauthorized), "{err:?}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn a_published_child_receipt_without_run_and_us_stays_pending() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        // The receipt names the child and the pinned parent and is PUBLISHED, but
        // omits its run id and user story: it cannot prove it belongs to this run
        // and US, so the publication stays pending, not verified.
        let mut fx = Fixture::complete(&repo, &body);
        fx.source_action = "SOURCE_UNCHANGED".into();
        fx.progress_doc = Some("44444444-4444-4444-4444-444444444444".into());
        fx.receipt_parent = DOC.into();
        fx.receipt_identity = false;
        fx.write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        assert_eq!(
            app.flow_cycle(&run_id).unwrap().writeback.outcome,
            "pending"
        );
        let err = app.conclude_flow(&run_id, "doc-013").unwrap_err();
        assert!(matches!(err, ReviewError::WritebackPending), "{err:?}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn a_correlated_receipt_without_a_parent_stays_pending_not_a_violation() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        // The receipt is correlated to this publication (child, run and US), is
        // PUBLISHED, but records no parent. It states no destination, so the
        // publication stays pending (409), not a target violation (403): 403 is
        // reserved for a parent actually recorded and different.
        let mut fx = Fixture::complete(&repo, &body);
        fx.source_action = "SOURCE_UNCHANGED".into();
        fx.progress_doc = Some("77777777-7777-7777-7777-777777777777".into());
        fx.receipt_parent = String::new();
        fx.write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        assert_eq!(
            app.flow_cycle(&run_id).unwrap().writeback.outcome,
            "pending"
        );
        let err = app.conclude_flow(&run_id, "doc-013").unwrap_err();
        assert!(matches!(err, ReviewError::WritebackPending), "{err:?}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn a_receipt_for_another_document_does_not_trigger_a_target_violation() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        // A receipt exists but describes a different document under a different
        // parent: it says nothing about this publication's destination, so the
        // child stays pending rather than falsely producing a target violation.
        let mut fx = Fixture::complete(&repo, &body);
        fx.source_action = "SOURCE_UNCHANGED".into();
        fx.progress_doc = Some("55555555-5555-5555-5555-555555555555".into());
        fx.receipt_document = Some("66666666-6666-6666-6666-666666666666".into());
        fx.receipt_parent = "99999999-9999-9999-9999-999999999999".into();
        fx.write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        assert_eq!(
            app.flow_cycle(&run_id).unwrap().writeback.outcome,
            "pending"
        );
        let err = app.conclude_flow(&run_id, "doc-013").unwrap_err();
        assert!(matches!(err, ReviewError::WritebackPending), "{err:?}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn a_preserved_source_without_a_child_stays_pending() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        // The source is preserved and no managed child was published: nothing was
        // written, so the required writeback is pending, not verified.
        let mut fx = Fixture::complete(&repo, &body);
        fx.source_action = "SOURCE_UNCHANGED".into();
        fx.progress_doc = None;
        fx.write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        assert_eq!(
            app.flow_cycle(&run_id).unwrap().writeback.outcome,
            "pending"
        );
        let err = app.conclude_flow(&run_id, "doc-013").unwrap_err();
        assert!(matches!(err, ReviewError::WritebackPending), "{err:?}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn a_writeback_tied_to_an_earlier_review_of_the_same_commit_is_excluded() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        // Re-point the publication at an earlier code verdict (same commit). Its
        // in_reply_to contradicts the current audit, so it is not this run's
        // writeback: the conclusion is pending, not verified on a stale result.
        let journal = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
        // The writeback's reply is the only `"in_reply_to":"evt-code"` (the code
        // verdict replies to `evt-code-req`), so this re-points just the update.
        std::fs::write(
            dir.join("events.jsonl"),
            journal.replace(
                "\"in_reply_to\":\"evt-code\"",
                "\"in_reply_to\":\"evt-code-earlier\"",
            ),
        )
        .unwrap();
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let err = app.conclude_flow(&run_id, "doc-013").unwrap_err();
        assert!(matches!(err, ReviewError::WritebackPending), "{err:?}");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn the_last_applicable_writeback_wins_so_a_retry_succeeds() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        // An earlier skip for the current audit precedes the verified update (the
        // run first mis-skipped, then performed the writeback). Among events
        // correlated to the accepted audit the last one wins, so the conclusion
        // is verified, not skipped.
        let journal = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
        let skipped = serde_json::json!({
            "event_id": "evt-wb-skip", "type": "OUTLINE_WRITEBACK_SKIPPED",
            "run_id": RUN_ID, "from": IMPL, "in_reply_to": "evt-code", "internal": true,
        });
        let mut lines: Vec<String> = journal.lines().map(str::to_string).collect();
        let at = lines
            .iter()
            .position(|l| l.contains("OUTLINE_UPDATED"))
            .expect("update line");
        lines.insert(at, serde_json::to_string(&skipped).unwrap());
        std::fs::write(dir.join("events.jsonl"), lines.join("\n") + "\n").unwrap();
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let outcome = app.conclude_flow(&run_id, "doc-013").expect("concluded");
        assert_eq!(outcome.writeback, "verified");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn a_refused_reattach_keeps_the_existing_attachment_and_trace() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir_a = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir_a, &repo);
        app.attach_run(&run_id, &dir_a.to_string_lossy()).unwrap();
        app.conclude_flow(&run_id, "doc-013").expect("concluded");

        // A re-attach to a run whose frozen content does not bind is refused
        // before any durable effect, so the prior attachment and trace survive.
        let dir_b = canon_dir(&base);
        Fixture::complete(&repo, "a different spec body\n").write(&dir_b, &repo);
        let err = app
            .attach_run(&run_id, &dir_b.to_string_lossy())
            .unwrap_err();
        assert!(matches!(err, ReviewError::AttachMismatch(_)), "{err:?}");
        let view = app.flow_cycle(&run_id).unwrap();
        assert_eq!(
            view.run_directory.as_deref(),
            Some(dir_a.to_string_lossy().as_ref())
        );
        assert!(view.concluded, "the original conclusion must remain");
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn a_run_is_not_concluded_after_its_writeback_result_changes() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        app.conclude_flow(&run_id, "doc-013").expect("concluded");
        assert!(app.flow_cycle(&run_id).unwrap().concluded);

        // The canonical writeback result later changes: the structured result
        // loses its verification, so the update is no longer verified. The
        // recorded trace no longer matches, so the run is no longer shown as
        // concluded even though the trace still exists.
        let state = std::fs::read_to_string(dir.join("state.json")).unwrap();
        let mut state: serde_json::Value = serde_json::from_str(&state).unwrap();
        state["outline_writeback"]["verified"] = serde_json::Value::Bool(false);
        std::fs::write(
            dir.join("state.json"),
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .unwrap();
        let view = app.flow_cycle(&run_id).unwrap();
        assert_eq!(view.writeback.outcome, "pending");
        assert!(
            !view.concluded,
            "an invalidated writeback must drop the conclusion"
        );
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn an_unverified_submission_report_is_not_concludable() {
        // The code-review request commits to a report digest, but the report's
        // bytes differ (the request's artifact_sha256 is wrong). The submission
        // is not verified, so the Implementation phase is in progress and the run
        // cannot conclude, even though an approval exists.
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        let journal = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
        let real = content_hash("# Implementation\n\nSubmission.\n");
        std::fs::write(
            dir.join("events.jsonl"),
            journal.replace(&real, &"0".repeat(64)),
        )
        .unwrap();
        let view = app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let impl_phase = view
            .phases
            .iter()
            .find(|p| p.phase == "implementation")
            .unwrap();
        assert_eq!(impl_phase.status, "in_progress");
        assert!(!view.conclusion_ready);
        let err = app.conclude_flow(&run_id, "doc-013").unwrap_err();
        assert!(matches!(err, ReviewError::CannotConclude(_)), "{err:?}");
        std::fs::remove_dir_all(&base).ok();
    }

    async fn serve_app(app: AppState) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(listener, crate::api::router(app))
                .await
                .unwrap();
        });
        (format!("http://{addr}"), handle)
    }

    // C013-05 / T6: the nominal journey runs through the production HTTP entry
    // points with a canonical-run fixture in the real harness formats: launch
    // (US-012), attach, read the derived cycle, and conclude, all over the same
    // router and client the desktop uses, with no self-approval anywhere.
    #[tokio::test]
    async fn the_nominal_journey_runs_over_http_end_to_end() {
        use crate::dto::{AttachRequest, ConcludeRequest};

        let s = seeded();
        let base_dir = s.dir.parent().unwrap().to_path_buf();
        let (url, _server) = serve_app(s.app.clone()).await;
        let client = reqwest::Client::new();

        // Launch over HTTP: open a session, preflight, then launch with the
        // preflight-resolved source, exactly as the desktop does.
        let session = client::open_session(&client, &url).await.unwrap();
        let req = s.request(BTreeMap::new(), None);
        let pre = client::flow_preflight(&client, &url, &req).await.unwrap();
        assert!(pre.ok, "preflight: {:?}", pre.failures);
        let launch_req = s.request(BTreeMap::new(), Some(pre.resolved_source.clone()));
        let outcome = client::flow_launch(&client, &url, &session.session_id, &launch_req)
            .await
            .unwrap();
        let run_id = outcome.run.expect("launched").run_id;

        // Write a canonical run whose frozen requirements bind to the launch.
        let spec_body = s
            .app
            .resolve_document(s.spec_path.clone())
            .await
            .unwrap()
            .body;
        let dir = canon_dir(&base_dir);
        Fixture::complete(&s.repo, &spec_body).write(&dir, &s.repo);

        // Attach, read the cycle and conclude over HTTP.
        let attached = client::attach_run(
            &client,
            &url,
            &run_id,
            &AttachRequest {
                run_directory: dir.to_string_lossy().into_owned(),
            },
        )
        .await
        .unwrap();
        assert!(attached.attached && attached.supported);
        assert!(attached.conclusion_ready, "blocks: {:?}", attached.blocks);

        let cycle = client::flow_cycle(&client, &url, &run_id).await.unwrap();
        assert_eq!(cycle.phases.len(), 5);
        assert_eq!(cycle.writeback.outcome, "verified");

        let concluded = client::conclude_flow(
            &client,
            &url,
            &run_id,
            &ConcludeRequest {
                target: DOC.to_string(),
            },
        )
        .await
        .unwrap();
        assert!(concluded.concluded);
        assert_eq!(concluded.writeback, "verified");
        assert!(
            client::flow_cycle(&client, &url, &run_id)
                .await
                .unwrap()
                .concluded
        );
        std::fs::remove_dir_all(&base_dir).ok();
    }

    #[tokio::test]
    async fn overview_events_and_artifact_reads_run_over_http() {
        use crate::dto::AttachRequest;

        let s = seeded();
        let base_dir = s.dir.parent().unwrap().to_path_buf();
        let (url, _server) = serve_app(s.app.clone()).await;
        let client = reqwest::Client::new();

        let session = client::open_session(&client, &url).await.unwrap();
        let pre = client::flow_preflight(&client, &url, &s.request(BTreeMap::new(), None))
            .await
            .unwrap();
        let launch_req = s.request(BTreeMap::new(), Some(pre.resolved_source.clone()));
        let outcome = client::flow_launch(&client, &url, &session.session_id, &launch_req)
            .await
            .unwrap();
        let run_id = outcome.run.expect("launched").run_id;

        let spec_body = s
            .app
            .resolve_document(s.spec_path.clone())
            .await
            .unwrap()
            .body;
        let dir = canon_dir(&base_dir);
        let mut fx = Fixture::complete(&s.repo, &spec_body);
        fx.status = "FIXING".into();
        fx.write(&dir, &s.repo);
        let secret = "the staging passphrase is correct-horse-battery-HTTP";
        std::fs::write(
            dir.join("implementation.md"),
            format!("# Implementation\n\nNote: {secret}.\n"),
        )
        .unwrap();
        client::attach_run(
            &client,
            &url,
            &run_id,
            &AttachRequest {
                run_directory: dir.to_string_lossy().into_owned(),
            },
        )
        .await
        .unwrap();

        // Overview: the FIXING run needs attention and is openable as recent.
        let ov = client::overview(&client, &url).await.unwrap();
        assert!(ov
            .action_required
            .iter()
            .any(|a| a.run_id == run_id && a.reason == "changes_requested"));
        assert!(ov.recent.iter().any(|r| r.run_id == run_id));
        assert_eq!(ov.edition.name, "Local");

        // Events: projected and attached.
        let events = client::flow_events(&client, &url, &run_id).await.unwrap();
        assert!(events.attached && !events.events.is_empty());

        // A structured artifact opens on fields; a known prose report transmits
        // no body and the secret never crosses the HTTP boundary (CA-03).
        let state_view = client::read_artifact(&client, &url, &run_id, "state.json")
            .await
            .unwrap();
        assert_eq!(state_view.kind, "fields");
        let prose = client::read_artifact(&client, &url, &run_id, "implementation.md")
            .await
            .unwrap();
        assert_eq!(prose.kind, "unavailable");
        let prose_json = serde_json::to_string(&prose).unwrap();
        assert!(!prose_json.contains("correct-horse-battery-HTTP"));

        // An out-of-index reference is unavailable, not an error.
        let bad = client::read_artifact(&client, &url, &run_id, "../escape.md")
            .await
            .unwrap();
        assert_eq!(bad.kind, "unavailable");
        std::fs::remove_dir_all(&base_dir).ok();
    }

    #[tokio::test]
    async fn a_run_before_its_first_plan_submission_shows_the_plan_pending() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        // Remove the plan artifact and its approval, as before the first plan
        // submission: the Plan phase is pending, not an error, and the run is
        // not concludable.
        std::fs::remove_file(dir.join("plan.md")).unwrap();
        let state = std::fs::read_to_string(dir.join("state.json")).unwrap();
        let mut state: serde_json::Value = serde_json::from_str(&state).unwrap();
        state["plan"]["approved_sha256"] = serde_json::Value::Null;
        state["git"]["submitted_sha"] = serde_json::Value::Null;
        std::fs::write(
            dir.join("state.json"),
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .unwrap();

        let view = app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let plan = view.phases.iter().find(|p| p.phase == "plan").unwrap();
        assert_eq!(plan.status, "pending");
        assert!(!view.conclusion_ready);
        std::fs::remove_dir_all(&base).ok();
    }

    // L1/L3: Overview aggregate, run event projection and artifact
    // reads (CA-01/02/03).

    #[tokio::test]
    async fn overview_derives_action_required_from_canonical_status() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        let mut fx = Fixture::complete(&repo, &body);
        // An auditor-requested correction leaves the run in FIXING: a canonical
        // actionable state that must surface in Overview.
        fx.status = "FIXING".into();
        fx.write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();

        let ov = app.overview();
        assert_eq!(ov.flows.total, 1);
        let item = ov
            .action_required
            .iter()
            .find(|a| a.run_id == run_id)
            .expect("the FIXING run needs attention");
        assert_eq!(item.reason, "changes_requested");
        assert_eq!(item.status_label, "FIXING");
        // The run is openable from the recent list even without a prior action.
        assert!(ov.recent.iter().any(|r| r.run_id == run_id));
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn overview_aggregate_never_resolves_git() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        // A default run is CODE_APPROVED: no action required, but listed as recent.
        Fixture::complete(&repo, &body).write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();

        // The cycle resolves commits, so it needs the repository.
        assert!(app.flow_cycle(&run_id).is_ok());

        // Remove the repository: any Git resolution now fails. The cycle fails,
        // proving it needs Git; the Overview still succeeds and still lists the
        // run, proving the frequent aggregate path resolves no commit.
        std::fs::remove_dir_all(&repo).unwrap();
        assert!(app.flow_cycle(&run_id).is_err());
        let ov = app.overview();
        assert!(ov.recent.iter().any(|r| r.run_id == run_id));
        assert!(ov.action_required.iter().all(|a| a.reason != "unavailable"));
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn read_artifact_projects_structured_fields_and_hides_prose_bodies() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        // A confidential datum written as an ordinary sentence in a known prose
        // report. It has no credential-looking form.
        let secret = "the staging passphrase is correct-horse-battery-SYNTH";
        std::fs::write(
            dir.join("implementation.md"),
            format!("# Implementation\n\nNote: {secret}.\n"),
        )
        .unwrap();
        // A value placed in a launcher field outside the whitelist.
        let launcher_secret = "LAUNCHER-FIELD-SYNTH-TOKEN";
        let raw = std::fs::read_to_string(dir.join("launcher.json")).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        value["notes"] = serde_json::json!(launcher_secret);
        std::fs::write(
            dir.join("launcher.json"),
            serde_json::to_vec_pretty(&value).unwrap(),
        )
        .unwrap();
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();

        // A structured artifact opens on controlled fields.
        let state_view = app.read_artifact(&run_id, "state.json").unwrap();
        assert_eq!(state_view.kind, "fields");
        assert!(state_view.fields.iter().any(|f| f.label == "Status"));

        // The launcher projection carries only the whitelist; the extra field is
        // never emitted, at the daemon response.
        let launcher_view = app.read_artifact(&run_id, "launcher.json").unwrap();
        assert_eq!(launcher_view.kind, "fields");
        let launcher_json = serde_json::to_string(&launcher_view).unwrap();
        assert!(!launcher_json.contains(launcher_secret));

        // A known prose report transmits no body: unavailable, and the secret
        // never appears in the daemon response.
        let prose = app.read_artifact(&run_id, "implementation.md").unwrap();
        assert_eq!(prose.kind, "unavailable");
        assert!(prose.fields.is_empty());
        assert!(prose.reason.is_some());
        let prose_json = serde_json::to_string(&prose).unwrap();
        assert!(!prose_json.contains("correct-horse-battery-SYNTH"));

        // The journal and an out-of-index reference are both unavailable.
        assert_eq!(
            app.read_artifact(&run_id, "events.jsonl").unwrap().kind,
            "unavailable"
        );
        assert_eq!(
            app.read_artifact(&run_id, "../escape.md").unwrap().kind,
            "unavailable"
        );
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn run_events_projection_omits_unsafe_commit_and_path() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        // Append an event carrying an unsafe artifact path and a non-hex commit.
        let bad = serde_json::json!({
            "event_id": "evt-bad", "type": "NOTE", "run_id": RUN_ID,
            "from": "x", "to": "y", "timestamp": "2026-12-28T00:00:00Z",
            "commit_sha": "not-a-commit", "artifact": "/etc/passwd",
        });
        let mut journal = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
        journal.push_str(&serde_json::to_string(&bad).unwrap());
        journal.push('\n');
        std::fs::write(dir.join("events.jsonl"), journal).unwrap();
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();

        let view = app.flow_events(&run_id).unwrap();
        assert!(view.attached);
        let note = view
            .events
            .iter()
            .find(|e| e.event_id.as_deref() == Some("evt-bad"))
            .expect("the note event is projected");
        // A journal type outside the closed set is shown as a placeholder.
        assert_eq!(note.event_type, "unrecognized");
        assert!(note.commit.is_none(), "a non-hex commit is omitted");
        assert!(note.artifact.is_none(), "an unsafe path is omitted");
        // A real verdict keeps its confined report reference and hex commit.
        let code = view
            .events
            .iter()
            .find(|e| e.event_type == "CODE_APPROVED")
            .expect("the code verdict is projected");
        assert_eq!(
            code.artifact.as_deref(),
            Some("audits/code-i1-evt-code-req.md")
        );
        assert!(code.commit.is_some());
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn projections_constrain_selected_values_by_closed_set_and_format() {
        // an authorized field whose value is free text or out of its
        // closed set must not carry that value into a projection. Craft invalid
        // values in selected fields and verify the daemon response drops or
        // replaces them, while a valid run keeps its nominal values.
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);

        // A confidential datum smuggled into the status string and into an event
        // type, and an identifier/timestamp field with invalid content.
        let status_secret = "RUNNING; token=SYNTH-STATUS-LEAK";
        let raw = std::fs::read_to_string(dir.join("state.json")).unwrap();
        let mut st: serde_json::Value = serde_json::from_str(&raw).unwrap();
        st["status"] = serde_json::json!(status_secret);
        std::fs::write(
            dir.join("state.json"),
            serde_json::to_vec_pretty(&st).unwrap(),
        )
        .unwrap();

        let crafted = serde_json::json!({
            "event_id": "evt crafted SYNTH-ID-LEAK",
            "type": "LEAK token=SYNTH-TYPE-LEAK",
            "run_id": RUN_ID,
            "from": "impl secret=SYNTH-FROM-LEAK",
            "to": "auditor",
            "timestamp": "not-a-timestamp SYNTH-TS-LEAK",
        });
        let mut journal = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
        journal.push_str(&serde_json::to_string(&crafted).unwrap());
        journal.push('\n');
        std::fs::write(dir.join("events.jsonl"), journal).unwrap();
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();

        // The status projection replaces the free value with the placeholder.
        let state_view = app.read_artifact(&run_id, "state.json").unwrap();
        let state_json = serde_json::to_string(&state_view).unwrap();
        assert!(!state_json.contains("SYNTH-STATUS-LEAK"));
        let status = state_view
            .fields
            .iter()
            .find(|f| f.label == "Status")
            .unwrap();
        assert_eq!(status.value, "unrecognized");

        // The event projection drops or replaces every crafted field; no leak
        // survives in the raw daemon response.
        let events = app.flow_events(&run_id).unwrap();
        let events_json = serde_json::to_string(&events).unwrap();
        for leak in [
            "SYNTH-TYPE-LEAK",
            "SYNTH-ID-LEAK",
            "SYNTH-FROM-LEAK",
            "SYNTH-TS-LEAK",
        ] {
            assert!(!events_json.contains(leak), "{leak} must not be projected");
        }
        // A valid run keeps its nominal values.
        assert!(events
            .events
            .iter()
            .any(|e| e.event_type == "CODE_APPROVED"));
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn flow_artifacts_indexes_known_files_and_cited_reports() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();

        let view = app.flow_artifacts(&run_id).unwrap();
        assert!(view.attached);
        let launcher = view
            .items
            .iter()
            .find(|i| i.artifact_ref == "launcher.json")
            .unwrap();
        assert_eq!(launcher.kind, "fields");
        assert!(launcher.exists);
        let prose = view
            .items
            .iter()
            .find(|i| i.artifact_ref == "implementation.md")
            .unwrap();
        assert_eq!(prose.kind, "unavailable");
        // An audit report the journal cites is indexed as a kept reference.
        assert!(
            view.items
                .iter()
                .any(|i| i.artifact_ref == "audits/code-i1-evt-code-req.md"
                    && i.kind == "unavailable")
        );
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn projections_publish_only_qualified_artifact_references() {
        // An audit reference is published only when it correlates to a review
        // request of this run: the verdict's author (the pinned auditor), its
        // family, that request's revision or iteration, and a well-formed request
        // event id. A free-text name, a wrong request kind, a wrong iteration, a
        // verdict from a non-auditor, and an out-of-format request id must all be
        // omitted from the Events projection and the index, while the nominal
        // report stays. The pinned identities are IMPL "impl-agent" and auditor
        // "aud-agent".
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);

        // 1. A free-text name under audits/ on a lifecycle event.
        let freetext = serde_json::json!({
            "event_id": "evt-free", "type": "ENVIRONMENT_READY", "run_id": RUN_ID,
            "from": "aud-agent", "to": IMPL, "timestamp": "2026-12-28T00:00:00Z",
            "artifact": "audits/leak-SYNTH-NAME-LEAK.md",
        });
        // 2. A code verdict whose in_reply_to is a real event of the run, but a
        // PLAN request rather than a code review request.
        let wrong_kind = serde_json::json!({
            "event_id": "evt-wrongkind", "type": "CODE_CHANGES_REQUESTED", "run_id": RUN_ID,
            "from": "aud-agent", "to": IMPL, "in_reply_to": "evt-plan-req",
            "timestamp": "2026-12-28T00:00:01Z", "artifact": "audits/code-i1-evt-plan-req.md",
        });
        // 3. A code verdict correlated to the real code request but citing the
        // wrong iteration in the name.
        let wrong_iter = serde_json::json!({
            "event_id": "evt-wrongiter", "type": "CODE_CHANGES_REQUESTED", "run_id": RUN_ID,
            "from": "aud-agent", "to": IMPL, "in_reply_to": "evt-code-req",
            "iteration": 7, "timestamp": "2026-12-28T00:00:02Z",
            "artifact": "audits/code-i7-evt-code-req.md",
        });
        // 4. A verdict with the correct name and request, but from a non-auditor:
        // the role that cited the report is not attested.
        let bad_author = serde_json::json!({
            "event_id": "evt-badauthor", "type": "CODE_CHANGES_REQUESTED", "run_id": RUN_ID,
            "from": "intruder-agent", "to": IMPL, "in_reply_to": "evt-code-req",
            "iteration": 1, "timestamp": "2026-12-28T00:00:03Z",
            "artifact": "audits/code-i1-evt-code-req.md",
        });
        // 5. A request whose own event id is out of format, and a well-formed
        // auditor verdict citing the name derived from it.
        let bad_id_req = serde_json::json!({
            "event_id": "evt-SYNTH-IDFORM-LEAK!", "type": "CODE_REVIEW_REQUEST", "run_id": RUN_ID,
            "from": IMPL, "to": "aud-agent", "iteration": 2,
            "timestamp": "2026-12-28T00:00:04Z", "artifact": "implementation.md",
        });
        let bad_id_verdict = serde_json::json!({
            "event_id": "evt-badidverdict", "type": "CODE_CHANGES_REQUESTED", "run_id": RUN_ID,
            "from": "aud-agent", "to": IMPL, "in_reply_to": "evt-SYNTH-IDFORM-LEAK!",
            "iteration": 2, "timestamp": "2026-12-28T00:00:05Z",
            "artifact": "audits/code-i2-evt-SYNTH-IDFORM-LEAK!.md",
        });
        let mut journal = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
        for e in [
            &freetext,
            &wrong_kind,
            &wrong_iter,
            &bad_author,
            &bad_id_req,
            &bad_id_verdict,
        ] {
            journal.push_str(&serde_json::to_string(e).unwrap());
            journal.push('\n');
        }
        std::fs::write(dir.join("events.jsonl"), journal).unwrap();
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();

        let events = app.flow_events(&run_id).unwrap();
        let events_json = serde_json::to_string(&events).unwrap();
        let artifacts = app.flow_artifacts(&run_id).unwrap();
        let artifacts_json = serde_json::to_string(&artifacts).unwrap();
        // None of the uncorrelated references reaches either response.
        for bad in [
            "SYNTH-NAME-LEAK",
            "audits/code-i1-evt-plan-req.md",
            "audits/code-i7-evt-code-req.md",
            "SYNTH-IDFORM-LEAK",
        ] {
            assert!(!events_json.contains(bad), "{bad} must not be projected");
            assert!(!artifacts_json.contains(bad), "{bad} must not be indexed");
        }
        // Each uncorrelated verdict is still projected, but with no reference.
        // evt-badauthor cites the nominal name, so it is checked per-event only.
        for id in [
            "evt-free",
            "evt-wrongkind",
            "evt-wrongiter",
            "evt-badauthor",
            "evt-badidverdict",
        ] {
            let e = events
                .events
                .iter()
                .find(|e| e.event_id.as_deref() == Some(id))
                .unwrap_or_else(|| panic!("{id} is projected"));
            assert!(
                e.artifact.is_none(),
                "{id}: an uncorrelated reference is omitted"
            );
        }
        // The lifecycle type stays recognized.
        assert_eq!(
            events
                .events
                .iter()
                .find(|e| e.event_id.as_deref() == Some("evt-free"))
                .map(|e| e.event_type.as_str()),
            Some("ENVIRONMENT_READY")
        );
        // Nominal: the real verdict keeps its correlated audit reference, indexed.
        assert!(
            artifacts
                .items
                .iter()
                .any(|i| i.artifact_ref == "audits/code-i1-evt-code-req.md"),
            "the run-cited audit report stays indexed"
        );
        assert_eq!(
            events
                .events
                .iter()
                .find(|e| e.event_type == "CODE_APPROVED")
                .and_then(|e| e.artifact.as_deref()),
            Some("audits/code-i1-evt-code-req.md")
        );
        std::fs::remove_dir_all(&base).ok();
    }

    #[tokio::test]
    async fn run_reads_on_an_unattached_flow_are_empty_or_unavailable() {
        let (app, run_id, _body, base, _repo) = launched().await;
        // No attachment is created.
        let events = app.flow_events(&run_id).unwrap();
        assert!(!events.attached);
        assert!(events.events.is_empty());
        let artifacts = app.flow_artifacts(&run_id).unwrap();
        assert!(!artifacts.attached);
        assert!(artifacts.items.is_empty());
        let read = app.read_artifact(&run_id, "state.json").unwrap();
        assert_eq!(read.kind, "unavailable");
        assert!(read.reason.is_some());
        std::fs::remove_dir_all(&base).ok();
    }

    fn session_of(app: &AppState) -> Uuid {
        Uuid::parse_str(&app.open_session().session_id).unwrap()
    }

    // A lifecycle command commits one journaled event that carries the action
    // id and refuses the out-of-band cases (CA-01/CA-03, a2a-app side): the
    // command is published as a durable intent, versioned, session-scoped.
    #[tokio::test]
    async fn lifecycle_commands_commit_and_refuse_out_of_band() {
        let (app, run_id, _body, base, _repo) = launched().await;
        let session = session_of(&app);
        // A launch leaves the single flow Running at cursor 1.
        assert_eq!(app.state_view().state, FlowState::Running);
        let v1 = app.state_view().cursor;

        // Pause commits one event carrying the action id at cursor N+1.
        let paused = app
            .apply_lifecycle(session, &run_id, ControlCommand::Pause, v1, None)
            .await
            .expect("pause accepted");
        assert_eq!(paused.state, FlowState::Paused);
        assert_eq!(paused.status, ControlStatus::Accepted);
        assert_eq!(paused.applicable_at_cursor, v1 + 1);
        let committing = app.events_since(v1, 1).unwrap().into_iter().next().unwrap();
        assert_eq!(committing.seq, paused.applicable_at_cursor);
        assert_eq!(
            committing.action_id.as_deref(),
            Some(paused.action_id.as_str())
        );

        // A stale optimistic version is refused.
        match app
            .apply_lifecycle(session, &run_id, ControlCommand::Resume, v1, None)
            .await
        {
            Err(LifecycleError::Stale { expected }) => assert_eq!(expected, v1 + 1),
            other => panic!("expected stale, got {other:?}"),
        }
        // An unknown run and an unknown session are refused before any commit.
        assert!(matches!(
            app.apply_lifecycle(session, "no-such-run", ControlCommand::Pause, v1 + 1, None)
                .await,
            Err(LifecycleError::UnknownRun)
        ));
        assert!(matches!(
            app.apply_lifecycle(Uuid::new_v4(), &run_id, ControlCommand::Pause, v1 + 1, None)
                .await,
            Err(LifecycleError::UnknownSession)
        ));

        // The run-scoped Resume route requires a verified recovery (D1/D3). An
        // unattached, app-launched run yields an Unverifiable recovery, so this
        // route refuses it rather than resuming on an unverified state; local
        // resume uses POST /commands (D6). The run stays Paused.
        assert!(matches!(
            app.apply_lifecycle(session, &run_id, ControlCommand::Resume, v1 + 1, None)
                .await,
            Err(LifecycleError::ReconciliationIncomplete)
        ));

        // Cancel carries its reason and is terminal; a later command is refused.
        let cancelled = app
            .apply_lifecycle(
                session,
                &run_id,
                ControlCommand::Cancel,
                v1 + 1,
                Some("operator stopped".into()),
            )
            .await
            .expect("cancel accepted");
        assert_eq!(cancelled.state, FlowState::Stopped);
        let stop_event = app
            .events_since(v1 + 1, 1)
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(stop_event.reason.as_deref(), Some("operator stopped"));
        assert!(matches!(
            app.apply_lifecycle(
                session,
                &run_id,
                ControlCommand::Pause,
                cancelled.cursor,
                None
            )
            .await,
            Err(LifecycleError::Rejected(CommandError::Terminal))
        ));
        std::fs::remove_dir_all(&base).ok();
    }

    // After a restart the journal is the authority: the committed pause replays
    // (CA-02) and its projection survives, while a prepared record whose append
    // never happened is reconciled to Aborted, never double-applied.
    #[tokio::test]
    async fn control_actions_reconcile_from_the_journal_after_restart() {
        let s = seeded();
        let dry = s
            .app
            .preflight_flow(s.request(BTreeMap::new(), None))
            .await
            .unwrap();
        let run_id = s
            .app
            .launch_flow(s.request(BTreeMap::new(), Some(dry.resolved_source.clone())))
            .await
            .unwrap()
            .run
            .expect("launched")
            .run_id;
        let session = session_of(&s.app);
        let cursor = s.app.state_view().cursor;
        let paused = s
            .app
            .apply_lifecycle(session, &run_id, ControlCommand::Pause, cursor, None)
            .await
            .expect("pause accepted");
        // Simulate a crash after writing the projection pending but before the
        // append: a prepared record with no committing event.
        s.app
            .inner
            .control
            .put_pending(ControlAction {
                action_id: "orphan-prepared".into(),
                run_id: run_id.clone(),
                command: ControlCommand::Cancel,
                requested_cursor: cursor,
                applicable_at_cursor: None,
                status: ControlStatus::Pending,
                receiver_ack: None,
                created_at_ms: 0,
            })
            .unwrap();
        let dir = s.dir.clone();
        let repo = s.repo.clone();
        drop(s);

        // Reopen over the same durable journal and reconcile at startup.
        let s2 = super::test_support::build_over(&dir, &repo);
        s2.app.reconcile_control_actions();
        assert_eq!(s2.app.state_view().state, FlowState::Paused);
        assert_eq!(
            s2.app.inner.control.get(&paused.action_id).unwrap().status,
            ControlStatus::Accepted
        );
        assert_eq!(
            s2.app.inner.control.get("orphan-prepared").unwrap().status,
            ControlStatus::Aborted
        );
        std::fs::remove_dir_all(dir.parent().unwrap()).ok();
    }

    // The journal is the authority even when the side projection is lost: a
    // committed control action whose control.json row is missing at startup is
    // rebuilt from the journal commit (its action id and target run), restored
    // Accepted at the committed cursor, and never double-applied (C015-03, D1).
    #[tokio::test]
    async fn a_committed_action_with_no_projection_is_rebuilt_from_the_journal() {
        let s = seeded();
        let dry = s
            .app
            .preflight_flow(s.request(BTreeMap::new(), None))
            .await
            .unwrap();
        let run_id = s
            .app
            .launch_flow(s.request(BTreeMap::new(), Some(dry.resolved_source.clone())))
            .await
            .unwrap()
            .run
            .expect("launched")
            .run_id;
        let session = session_of(&s.app);
        let cursor = s.app.state_view().cursor;
        let paused = s
            .app
            .apply_lifecycle(session, &run_id, ControlCommand::Pause, cursor, None)
            .await
            .expect("pause accepted");
        let dir = s.dir.clone();
        let repo = s.repo.clone();
        drop(s);

        // Drop the projection entirely, keeping the durable journal, to model an
        // append that outlived its side write.
        std::fs::remove_file(dir.join("control.json")).unwrap();

        let s2 = super::test_support::build_over(&dir, &repo);
        s2.app.reconcile_control_actions();
        assert_eq!(s2.app.state_view().state, FlowState::Paused);
        let rebuilt = s2
            .app
            .inner
            .control
            .get(&paused.action_id)
            .expect("the committed action is rebuilt from the journal");
        assert_eq!(rebuilt.status, ControlStatus::Accepted);
        assert_eq!(rebuilt.command, ControlCommand::Pause);
        assert_eq!(rebuilt.run_id, run_id);
        assert_eq!(
            rebuilt.applicable_at_cursor,
            Some(paused.applicable_at_cursor)
        );
        // A second reconcile makes no further change: rebuild is idempotent.
        s2.app.reconcile_control_actions();
        assert_eq!(
            s2.app.inner.control.get(&paused.action_id).unwrap().status,
            ControlStatus::Accepted
        );
        std::fs::remove_dir_all(dir.parent().unwrap()).ok();
    }

    // Resume on an attached run consumes the same recovery verdict the view
    // reports (C015-01, D3): it is refused while the published pause still
    // awaits the coordinator's acknowledgment, and allowed once the coordinator
    // has honored it under the verified identity.
    #[tokio::test]
    async fn resume_on_an_attached_run_consumes_the_recovery_verdict() {
        let (app, run_id, body, base, repo) = launched_reachable().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let canonical = app
            .inner
            .reviews
            .attachment(&run_id)
            .unwrap()
            .canonical_run_id;
        let session = session_of(&app);
        let cursor = app.state_view().cursor;
        let paused = app
            .apply_lifecycle(session, &run_id, ControlCommand::Pause, cursor, None)
            .await
            .expect("pause accepted");

        // The pause is published but not yet acknowledged: recovery is Incomplete
        // and Resume is refused.
        assert_eq!(
            app.recovery_view(&run_id).await.unwrap().result,
            RecoveryResult::Incomplete
        );
        assert!(matches!(
            app.apply_lifecycle(
                session,
                &run_id,
                ControlCommand::Resume,
                paused.applicable_at_cursor,
                None
            )
            .await,
            Err(LifecycleError::ReconciliationIncomplete)
        ));

        // The coordinator honors the pause under its pinned identity.
        use std::io::Write;
        let line = serde_json::json!({
            "type": "control_ack",
            "run_id": canonical,
            "action_id": paused.action_id,
            "applicable_at_cursor": paused.applicable_at_cursor,
            "decision": "held",
            "from": IMPL,
        });
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(dir.join("events.jsonl"))
            .unwrap();
        writeln!(f, "{line}").unwrap();
        app.reconcile_control_receipts(&run_id);
        assert_eq!(
            app.recovery_view(&run_id).await.unwrap().result,
            RecoveryResult::Complete
        );

        // Now Resume is accepted and the run returns to Running.
        let resumed = app
            .apply_lifecycle(
                session,
                &run_id,
                ControlCommand::Resume,
                paused.applicable_at_cursor,
                None,
            )
            .await
            .expect("resume accepted after reconciliation");
        assert_eq!(resumed.state, FlowState::Running);
        std::fs::remove_dir_all(&base).ok();
    }

    // The recovery verdict refuses to settle on a cached inventory, a pending
    // demand absent from the journal, or a canonical base that diverged after
    // attachment (C015-01, D3), even once the control action is acknowledged.
    #[tokio::test]
    async fn recovery_refuses_to_settle_on_missing_or_divergent_evidence() {
        // 1) A cached inventory (unreachable host) never settles recovery, even
        //    with an empty session cache: the call does not know the live set.
        {
            let (app, run_id, body, base, repo) = launched().await; // offline Herdr
            let dir = canon_dir(&base);
            Fixture::complete(&repo, &body).write(&dir, &repo);
            app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
            let canonical = app
                .inner
                .reviews
                .attachment(&run_id)
                .unwrap()
                .canonical_run_id;
            let session = session_of(&app);
            let cursor = app.state_view().cursor;
            let paused = app
                .apply_lifecycle(session, &run_id, ControlCommand::Pause, cursor, None)
                .await
                .expect("pause accepted");
            append_control_ack(
                &dir,
                &canonical,
                &paused.action_id,
                paused.applicable_at_cursor,
            );
            app.reconcile_control_receipts(&run_id);
            let view = app.recovery_view(&run_id).await.unwrap();
            assert_eq!(view.inventory, InventoryOutcome::ServedFromCache);
            assert_eq!(view.result, RecoveryResult::Incomplete);
            std::fs::remove_dir_all(&base).ok();
        }

        // 2) A recorded pending_event_id with no matching journal envelope does
        //    not correlate, so recovery stays Incomplete on a live inventory.
        {
            let (app, run_id, body, base, repo) = launched_reachable().await;
            let dir = canon_dir(&base);
            let mut fixture = Fixture::complete(&repo, &body);
            fixture.pending_event_id = Some("evt-not-in-journal".into());
            fixture.write(&dir, &repo);
            app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
            let view = app.recovery_view(&run_id).await.unwrap();
            assert_eq!(view.pending_demand, PendingDemand::Uncorrelated);
            assert_eq!(view.result, RecoveryResult::Incomplete);
            std::fs::remove_dir_all(&base).ok();
        }

        // 3) A canonical base that diverges after attachment is not concordant,
        //    so recovery stays Incomplete even with a live inventory.
        {
            let (app, run_id, body, base, repo) = launched_reachable().await;
            let dir = canon_dir(&base);
            Fixture::complete(&repo, &body).write(&dir, &repo);
            app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
            rewrite_canonical_base(&dir, "0000000000000000000000000000000000000000");
            let view = app.recovery_view(&run_id).await.unwrap();
            assert_eq!(view.result, RecoveryResult::Incomplete);
            assert!(view
                .resume_condition
                .as_deref()
                .is_some_and(|c| c.contains("diverged")));
            std::fs::remove_dir_all(&base).ok();
        }
    }

    // The recovery verdict applies per-phase evidence and refuses a bogus
    // demand or a vanished Git base (C015-01, D3), on a live inventory.
    #[tokio::test]
    async fn recovery_refuses_a_bogus_demand_or_vanished_base() {
        // 1) A phase that awaits a verdict (REVIEWING) with no pending demand is
        //    not settled: the absence is not legitimate there.
        {
            let (app, run_id, body, base, repo) = launched_reachable().await;
            let dir = canon_dir(&base);
            Fixture::complete(&repo, &body).write(&dir, &repo);
            app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
            rewrite_canonical_status(&dir, "REVIEWING");
            let view = app.recovery_view(&run_id).await.unwrap();
            assert_eq!(view.pending_demand, PendingDemand::None);
            assert_eq!(view.result, RecoveryResult::Incomplete);
            std::fs::remove_dir_all(&base).ok();
        }

        // 2) A pending id that points at a historical verdict (CODE_APPROVED),
        //    not a request, does not correlate: Uncorrelated, Incomplete.
        {
            let (app, run_id, body, base, repo) = launched_reachable().await;
            let dir = canon_dir(&base);
            let mut fixture = Fixture::complete(&repo, &body);
            fixture.pending_event_id = Some("evt-code".into()); // the journaled CODE_APPROVED
            fixture.write(&dir, &repo);
            app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
            let view = app.recovery_view(&run_id).await.unwrap();
            assert_eq!(view.pending_demand, PendingDemand::Uncorrelated);
            assert_eq!(view.result, RecoveryResult::Incomplete);
            std::fs::remove_dir_all(&base).ok();
        }

        // 3) The Git base pinned at attach then disappears: required evidence is
        //    missing, so recovery is Unverifiable (not Complete).
        {
            let (app, run_id, body, base, repo) = launched_reachable().await;
            let dir = canon_dir(&base);
            Fixture::complete(&repo, &body).write(&dir, &repo);
            app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
            clear_canonical_base(&dir);
            let view = app.recovery_view(&run_id).await.unwrap();
            assert_eq!(view.result, RecoveryResult::Unverifiable);
            std::fs::remove_dir_all(&base).ok();
        }
    }

    // The verdict rejects a demand whose roles do not match the phase, an open
    // demand at a phase that awaits none, and a branch or worktree that no longer
    // reconciles under Git (C015-01, D3).
    #[tokio::test]
    async fn recovery_rejects_role_phase_and_git_mismatches() {
        // 1) REVIEWING with a review request whose roles are reversed (auditor to
        //    implementer): not the demand this phase awaits, so Uncorrelated.
        {
            let (app, run_id, body, base, repo) = launched_reachable().await;
            let dir = canon_dir(&base);
            let mut fixture = Fixture::complete(&repo, &body);
            fixture.pending_event_id = Some("evt-rev".into());
            fixture.write(&dir, &repo);
            rewrite_canonical_status(&dir, "REVIEWING");
            append_review_request(
                &dir,
                RUN_ID,
                "evt-rev",
                "CODE_REVIEW_REQUEST",
                "aud-agent",
                IMPL,
            );
            app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
            let view = app.recovery_view(&run_id).await.unwrap();
            assert_eq!(view.pending_demand, PendingDemand::Uncorrelated);
            assert_eq!(view.result, RecoveryResult::Incomplete);
            std::fs::remove_dir_all(&base).ok();
        }

        // 2) A phase that awaits no verdict (IMPLEMENTING) but records an open,
        //    well-formed request: the legitimate evidence is absence, so a
        //    recorded demand there is not settled.
        {
            let (app, run_id, body, base, repo) = launched_reachable().await;
            let dir = canon_dir(&base);
            let mut fixture = Fixture::complete(&repo, &body);
            fixture.pending_event_id = Some("evt-open".into());
            fixture.write(&dir, &repo);
            rewrite_canonical_status(&dir, "IMPLEMENTING");
            append_review_request(
                &dir,
                RUN_ID,
                "evt-open",
                "CODE_REVIEW_REQUEST",
                IMPL,
                "aud-agent",
            );
            app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
            let view = app.recovery_view(&run_id).await.unwrap();
            assert_eq!(view.result, RecoveryResult::Incomplete);
            std::fs::remove_dir_all(&base).ok();
        }

        // 3) The manifest's base branch no longer exists in the repository: the
        //    Git context is divergent.
        {
            let (app, run_id, body, base, repo) = launched_reachable().await;
            let dir = canon_dir(&base);
            Fixture::complete(&repo, &body).write(&dir, &repo);
            app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
            std::process::Command::new("git")
                .args([
                    "-C",
                    &repo.to_string_lossy(),
                    "branch",
                    "-m",
                    "main",
                    "gone",
                ])
                .output()
                .unwrap();
            let view = app.recovery_view(&run_id).await.unwrap();
            assert_eq!(view.result, RecoveryResult::Incomplete);
            std::fs::remove_dir_all(&base).ok();
        }

        // 4) The worktree (the manifest's repository) is no longer a Git work
        //    tree: the context cannot be verified at all.
        {
            let (app, run_id, body, base, repo) = launched_reachable().await;
            let dir = canon_dir(&base);
            Fixture::complete(&repo, &body).write(&dir, &repo);
            app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
            std::fs::remove_dir_all(repo.join(".git")).unwrap();
            let view = app.recovery_view(&run_id).await.unwrap();
            assert_eq!(view.result, RecoveryResult::Unverifiable);
            std::fs::remove_dir_all(&base).ok();
        }
    }

    // A Resume whose version is stale is refused as `stale` with the current
    // version, not as reconciliation_incomplete, so the card refreshes its
    // context before the next action (C015-04, D1/D4). The protection against a
    // verdict computed for another version is kept.
    #[tokio::test]
    async fn resume_with_a_stale_version_is_refused_as_stale() {
        let (app, run_id, body, base, repo) = launched_reachable().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let canonical = app
            .inner
            .reviews
            .attachment(&run_id)
            .unwrap()
            .canonical_run_id;
        let session = session_of(&app);
        let cursor = app.state_view().cursor;
        let paused = app
            .apply_lifecycle(session, &run_id, ControlCommand::Pause, cursor, None)
            .await
            .expect("pause accepted");
        append_control_ack(
            &dir,
            &canonical,
            &paused.action_id,
            paused.applicable_at_cursor,
        );
        app.reconcile_control_receipts(&run_id);
        // Recovery is Complete, but the command carries the pre-pause version: a
        // stale version, surfaced as Stale (not ReconciliationIncomplete).
        let err = app
            .apply_lifecycle(session, &run_id, ControlCommand::Resume, cursor, None)
            .await
            .expect_err("stale resume refused");
        assert!(matches!(err, LifecycleError::Stale { .. }));
        std::fs::remove_dir_all(&base).ok();
    }

    // The verdict also reconciles the run's OWN branch and worktree, and refuses
    // a demand that names no run (C015-01 i6). The Git-divergence cases use the
    // canonical run's recorded working references, not only the source repo.
    #[tokio::test]
    async fn recovery_checks_run_worktree_branch_and_demand_identity() {
        // 1) The run's recorded branch no longer exists in the repository.
        {
            let (app, run_id, body, base, repo) = launched_reachable().await;
            let dir = canon_dir(&base);
            Fixture::complete(&repo, &body).write(&dir, &repo);
            app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
            rewrite_canonical_branch(&dir, "feature/vanished");
            let view = app.recovery_view(&run_id).await.unwrap();
            assert_eq!(view.result, RecoveryResult::Incomplete);
            std::fs::remove_dir_all(&base).ok();
        }

        // 2) The run's recorded worktree points at an absent directory.
        {
            let (app, run_id, body, base, repo) = launched_reachable().await;
            let dir = canon_dir(&base);
            Fixture::complete(&repo, &body).write(&dir, &repo);
            app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
            rewrite_canonical_worktree(&dir, &base.join("absent-worktree").to_string_lossy());
            let view = app.recovery_view(&run_id).await.unwrap();
            assert_eq!(view.result, RecoveryResult::Incomplete);
            std::fs::remove_dir_all(&base).ok();
        }

        // 3) A demand from the right roles that names no run must not correlate.
        {
            let (app, run_id, body, base, repo) = launched_reachable().await;
            let dir = canon_dir(&base);
            let mut fixture = Fixture::complete(&repo, &body);
            fixture.pending_event_id = Some("evt-norun".into());
            fixture.write(&dir, &repo);
            rewrite_canonical_status(&dir, "REVIEWING");
            append_review_request_without_run(
                &dir,
                "evt-norun",
                "CODE_REVIEW_REQUEST",
                IMPL,
                "aud-agent",
            );
            app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
            let view = app.recovery_view(&run_id).await.unwrap();
            assert_eq!(view.pending_demand, PendingDemand::Uncorrelated);
            assert_eq!(view.result, RecoveryResult::Incomplete);
            std::fs::remove_dir_all(&base).ok();
        }
    }

    // After a restart, recovery re-observes a durable coordinator receipt from
    // the canonical journal on its own, without a prior GET /control, so the
    // action reads Succeeded and Resume is accepted (C015-01 i6, D1/D3).
    #[tokio::test]
    async fn recovery_reobserves_a_durable_receipt_after_restart() {
        let (app, run_id, body, base, repo) = launched_reachable().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let canonical = app
            .inner
            .reviews
            .attachment(&run_id)
            .unwrap()
            .canonical_run_id;
        let session = session_of(&app);
        let cursor = app.state_view().cursor;
        let paused = app
            .apply_lifecycle(session, &run_id, ControlCommand::Pause, cursor, None)
            .await
            .expect("pause accepted");
        // The coordinator writes a valid held receipt to the canonical journal.
        append_control_ack(
            &dir,
            &canonical,
            &paused.action_id,
            paused.applicable_at_cursor,
        );
        drop(app);

        // Restart the daemon over the same durable state, reachable inventory,
        // and read recovery WITHOUT any prior GET /control.
        let s2 = super::test_support::build_over_reachable(&base.join("state"), &repo);
        let view = s2.app.recovery_view(&run_id).await.unwrap();
        assert_eq!(view.result, RecoveryResult::Complete);
        assert_eq!(
            s2.app.inner.control.get(&paused.action_id).unwrap().status,
            ControlStatus::Succeeded
        );
        // Resume is accepted at the restored version (no ReconciliationIncomplete).
        let session2 = session_of(&s2.app);
        let cursor2 = s2.app.state_view().cursor;
        s2.app
            .apply_lifecycle(session2, &run_id, ControlCommand::Resume, cursor2, None)
            .await
            .expect("resume after restart");
        std::fs::remove_dir_all(&base).ok();
    }

    // A stale version is refused as `stale` even when the recovery verdict is
    // itself Incomplete, so the client always refreshes its context rather than
    // reading reconciliation_incomplete (C015-04 i6).
    #[tokio::test]
    async fn a_stale_resume_is_stale_even_when_recovery_is_incomplete() {
        let (app, run_id, body, base, repo) = launched_reachable().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let session = session_of(&app);
        let cursor = app.state_view().cursor;
        // Pause with no coordinator receipt: recovery stays Incomplete (the
        // published action still awaits acknowledgment).
        app.apply_lifecycle(session, &run_id, ControlCommand::Pause, cursor, None)
            .await
            .expect("pause accepted");
        // Resume with the pre-pause (stale) version → Stale, not
        // ReconciliationIncomplete, despite the incomplete recovery.
        let err = app
            .apply_lifecycle(session, &run_id, ControlCommand::Resume, cursor, None)
            .await
            .expect_err("stale resume refused");
        assert!(matches!(err, LifecycleError::Stale { .. }));
        std::fs::remove_dir_all(&base).ok();
    }

    // The run's recorded references must be present and demonstrably the run's
    // own: a run in a work phase with no references is Unverifiable, a worktree
    // in a different repository or on a detached head is Divergent (C015-01 i7).
    #[tokio::test]
    async fn recovery_requires_concordant_run_references() {
        // 1) A work-phase run with no branch/worktree recorded is not settled.
        {
            let (app, run_id, body, base, repo) = launched_reachable().await;
            let dir = canon_dir(&base);
            Fixture::complete(&repo, &body).write(&dir, &repo);
            app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
            rewrite_canonical_status(&dir, "IMPLEMENTING");
            clear_canonical_worktree_branch(&dir);
            let view = app.recovery_view(&run_id).await.unwrap();
            assert_eq!(view.result, RecoveryResult::Unverifiable);
            std::fs::remove_dir_all(&base).ok();
        }

        // 2) The recorded worktree is a Git repository, but not one registered in
        //    the run's own repository.
        {
            let (app, run_id, body, base, repo) = launched_reachable().await;
            let dir = canon_dir(&base);
            Fixture::complete(&repo, &body).write(&dir, &repo);
            app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
            let other = base.join("other-repo");
            super::test_support::init_repo(&other);
            rewrite_canonical_worktree(&dir, &other.to_string_lossy());
            let view = app.recovery_view(&run_id).await.unwrap();
            assert_eq!(view.result, RecoveryResult::Incomplete);
            std::fs::remove_dir_all(&base).ok();
        }

        // 3) The worktree is the run's own, but its head is detached: it is not
        //    on the recorded branch.
        {
            let (app, run_id, body, base, repo) = launched_reachable().await;
            let dir = canon_dir(&base);
            Fixture::complete(&repo, &body).write(&dir, &repo);
            app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
            std::process::Command::new("git")
                .args(["-C", &repo.to_string_lossy(), "checkout", "--detach"])
                .output()
                .unwrap();
            let view = app.recovery_view(&run_id).await.unwrap();
            assert_eq!(view.result, RecoveryResult::Incomplete);
            std::fs::remove_dir_all(&base).ok();
        }
    }

    // A Resume whose version is current when the gate opens but goes stale during
    // the recovery read's inventory await (a concurrent Cancel commits) is
    // refused as `stale` with the current version, not masked as
    // reconciliation_incomplete (C015-04 i7). A barrier Herdr holds the inventory
    // open until the concurrent Cancel has committed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_resume_going_stale_during_recovery_is_stale() {
        use std::sync::mpsc;
        use std::sync::Mutex as StdMutex;

        struct BarrierHerdr {
            inner: crate::herdr::MemoryHerdr,
            started: mpsc::SyncSender<()>,
            proceed: StdMutex<mpsc::Receiver<()>>,
        }
        impl crate::herdr::HerdrControl for BarrierHerdr {
            fn hello(&self) -> Result<crate::herdr::HerdrInfo, crate::herdr::HerdrError> {
                self.inner.hello()
            }
            fn list(
                &self,
            ) -> Result<Vec<a2a_core::sessions::TerminalObservation>, crate::herdr::HerdrError>
            {
                let _ = self.started.send(());
                let _ = self.proceed.lock().unwrap().recv();
                self.inner.list()
            }
            fn get(
                &self,
                addr: &str,
            ) -> Result<a2a_core::sessions::TerminalObservation, crate::herdr::HerdrError>
            {
                self.inner.get(addr)
            }
            fn read(&self, addr: &str) -> Result<String, crate::herdr::HerdrError> {
                self.inner.read(addr)
            }
        }

        let (started_tx, started_rx) = mpsc::sync_channel::<()>(1);
        let (proceed_tx, proceed_rx) = mpsc::channel::<()>();
        let herdr = Arc::new(BarrierHerdr {
            inner: crate::herdr::MemoryHerdr::reachable("0.1.23", Vec::new()),
            started: started_tx,
            proceed: StdMutex::new(proceed_rx),
        });
        let s = super::test_support::seeded_with_herdr(herdr);
        let dry = s
            .app
            .preflight_flow(s.request(BTreeMap::new(), None))
            .await
            .unwrap();
        let run_id = s
            .app
            .launch_flow(s.request(BTreeMap::new(), Some(dry.resolved_source.clone())))
            .await
            .unwrap()
            .run
            .expect("launched")
            .run_id;
        let body = s
            .app
            .resolve_document(s.spec_path.clone())
            .await
            .unwrap()
            .body;
        let base = s.dir.parent().unwrap().to_path_buf();
        let dir = canon_dir(&base);
        Fixture::complete(&s.repo, &body).write(&dir, &s.repo);
        s.app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let session = session_of(&s.app);
        let cursor0 = s.app.state_view().cursor;
        let paused = s
            .app
            .apply_lifecycle(session, &run_id, ControlCommand::Pause, cursor0, None)
            .await
            .expect("pause accepted");
        let current = paused.applicable_at_cursor;

        // Resume at the current version; its recovery read blocks in the barrier.
        let app_resume = s.app.clone();
        let run_resume = run_id.clone();
        let resume = tokio::spawn(async move {
            app_resume
                .apply_lifecycle(session, &run_resume, ControlCommand::Resume, current, None)
                .await
        });
        // Once the inventory call has begun, commit a Cancel so the version moves
        // while Resume is parked in the await, then let the inventory return.
        started_rx.recv().unwrap();
        s.app
            .apply_lifecycle(session, &run_id, ControlCommand::Cancel, current, None)
            .await
            .expect("cancel accepted");
        proceed_tx.send(()).unwrap();

        let err = resume.await.unwrap().expect_err("stale resume refused");
        assert!(matches!(err, LifecycleError::Stale { .. }));
        std::fs::remove_dir_all(&base).ok();
    }

    // The pinned base must be contained in the run's OWN working branch, not
    // only in the source base branch: a working branch with an independent
    // history does not settle recovery (C015-01 i8).
    #[tokio::test]
    async fn recovery_requires_the_base_in_the_working_branch() {
        let (app, run_id, body, base, repo) = launched_reachable().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        // A working branch whose history does not descend from the pinned base.
        let repo_arg = repo.to_string_lossy().into_owned();
        std::process::Command::new("git")
            .args(["-C", &repo_arg, "checkout", "--orphan", "feature/indep"])
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["-C", &repo_arg, "commit", "--allow-empty", "-m", "indep"])
            .output()
            .unwrap();
        rewrite_canonical_branch(&dir, "feature/indep");
        let view = app.recovery_view(&run_id).await.unwrap();
        assert_eq!(view.result, RecoveryResult::Incomplete);
        std::fs::remove_dir_all(&base).ok();
    }

    // The run-scoped Resume route refuses a run whose recovery is Unverifiable,
    // even for an app-launched run after a restart (no attachment): the route
    // consumes a Complete recovery for this version, never resumes on an
    // unverified state (C015-01 i8, D1 step 4 / D3). Local resume uses /commands.
    #[tokio::test]
    async fn run_scoped_resume_refuses_an_unverifiable_recovery() {
        let (app, run_id, _body, base, repo) = launched_reachable().await;
        let session = session_of(&app);
        let cursor = app.state_view().cursor;
        app.apply_lifecycle(session, &run_id, ControlCommand::Pause, cursor, None)
            .await
            .expect("pause accepted");
        drop(app);

        // Restart over the same durable state: the run replays Paused, but it has
        // no attachment, so its recovery is Unverifiable.
        let s2 = super::test_support::build_over_reachable(&base.join("state"), &repo);
        let view = s2.app.recovery_view(&run_id).await.unwrap();
        assert_eq!(view.state, FlowState::Paused);
        assert_eq!(view.result, RecoveryResult::Unverifiable);
        // The run-scoped Resume route refuses it at the restored version.
        let session2 = session_of(&s2.app);
        let cursor2 = s2.app.state_view().cursor;
        let err = s2
            .app
            .apply_lifecycle(session2, &run_id, ControlCommand::Resume, cursor2, None)
            .await
            .expect_err("resume refused on unverifiable recovery");
        assert!(matches!(err, LifecycleError::ReconciliationIncomplete));
        std::fs::remove_dir_all(&base).ok();
    }

    // When a later control action is committed to the journal but its projection
    // side-write did not land, the read point publishes the journal's latest
    // action, never the superseded earlier one, and a late receipt for that
    // superseded action confirms nothing (C015-03 i9, D1/§3bis).
    #[tokio::test]
    async fn current_control_publishes_the_journal_latest_not_a_superseded_action() {
        let (app, run_id, body, base, repo) = launched_reachable().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let canonical = app
            .inner
            .reviews
            .attachment(&run_id)
            .unwrap()
            .canonical_run_id;
        let session = session_of(&app);
        let v1 = app.state_view().cursor;
        let paused = app
            .apply_lifecycle(session, &run_id, ControlCommand::Pause, v1, None)
            .await
            .expect("pause accepted");
        assert_eq!(paused.applicable_at_cursor, v1 + 1);

        // Commit a Cancel to the journal only, bypassing the control projection:
        // this models a projection side-write that failed after a durable append.
        let cancel_id = "cancel-lost-projection".to_string();
        {
            let mut engine = app.inner.engine.lock().unwrap();
            let event = engine
                .prepare_control(
                    Command::Stop,
                    now_ms(),
                    Some(run_id.clone()),
                    Some(cancel_id.clone()),
                    None,
                )
                .expect("cancel prepares from paused");
            app.inner.store.append(&event).unwrap();
            engine.commit(&event).unwrap();
        }

        // The read point publishes the journal's latest action (Cancel at v1+2),
        // never the superseded Pause at v1+1.
        let view = app.current_control(&run_id);
        assert_eq!(view.canonical_run_id.as_deref(), Some(canonical.as_str()));
        let action = view.action.expect("an action is published");
        assert_eq!(action.command, ControlCommand::Cancel);
        assert_eq!(action.action_id, cancel_id);
        assert_eq!(action.applicable_at_cursor, v1 + 2);

        // A late receipt for the superseded Pause confirms nothing.
        append_control_ack(
            &dir,
            &canonical,
            &paused.action_id,
            paused.applicable_at_cursor,
        );
        app.reconcile_control_receipts(&run_id);
        assert_ne!(
            app.inner.control.get(&paused.action_id).unwrap().status,
            ControlStatus::Succeeded
        );
        std::fs::remove_dir_all(&base).ok();
    }

    /// An event store whose journal can be cut short on demand, so a test can
    /// model a read that succeeds up to a cursor and then fails on the next
    /// page. Appends always succeed; only reads past the armed cut fault.
    struct PartialReadLog {
        inner: FileEventLog,
        cut_after: std::sync::Arc<std::sync::atomic::AtomicU64>,
    }

    impl EventStore for PartialReadLog {
        fn append(&self, event: &Event) -> io::Result<()> {
            self.inner.append(event)
        }

        fn load(&self) -> io::Result<Vec<Event>> {
            self.inner.load()
        }

        fn load_from(&self, after_seq: u64, limit: usize) -> io::Result<Vec<Event>> {
            let cut = self.cut_after.load(Ordering::Relaxed);
            // A request for events past the cut is the next page the reader
            // cannot get: a read fault, never a clean end of journal.
            if after_seq >= cut {
                return Err(io::Error::other("partial read fault (test)"));
            }
            let mut events = self.inner.load_from(after_seq, limit)?;
            // Hand back only what is within the cut; the reader's next page then
            // asks past the cut and faults.
            events.retain(|e| e.seq <= cut);
            Ok(events)
        }
    }

    // A journal that cannot be read to the end must not publish a stale prefix
    // action and must not abort a prepared action it simply could not reach: an
    // incomplete read is reported as indeterminate, durable statuses are kept
    // (C015-03 i10, D1/§3bis).
    #[tokio::test]
    async fn an_incomplete_journal_read_is_indeterminate_and_aborts_nothing() {
        let cut = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
        let cut_for_store = cut.clone();
        let base = std::env::temp_dir().join(format!("a2a-flow-svc-{}", Uuid::new_v4()));
        let dir = base.join("state");
        let repo = base.join("repo");
        std::fs::create_dir_all(&dir).unwrap();
        super::test_support::init_repo(&repo);
        std::fs::write(repo.join("US.md"), "# Spec\n\nInitial.\n").unwrap();
        let s = super::test_support::build_over_with_store(&dir, &repo, move |log| {
            std::sync::Arc::new(PartialReadLog {
                inner: log,
                cut_after: cut_for_store,
            })
        });
        let dry = s
            .app
            .preflight_flow(s.request(BTreeMap::new(), None))
            .await
            .unwrap();
        let run_id = s
            .app
            .launch_flow(s.request(BTreeMap::new(), Some(dry.resolved_source.clone())))
            .await
            .unwrap()
            .run
            .expect("launched")
            .run_id;
        let body = s
            .app
            .resolve_document(s.spec_path.clone())
            .await
            .unwrap()
            .body;
        let canon_base = s.dir.parent().unwrap().to_path_buf();
        let cdir = canon_dir(&canon_base);
        Fixture::complete(&repo, &body).write(&cdir, &repo);
        s.app.attach_run(&run_id, &cdir.to_string_lossy()).unwrap();
        let session = session_of(&s.app);
        let v1 = s.app.state_view().cursor;
        let paused = s
            .app
            .apply_lifecycle(session, &run_id, ControlCommand::Pause, v1, None)
            .await
            .expect("pause accepted");
        let pause_seq = paused.applicable_at_cursor;

        // A Cancel is prepared (projection Pending) and its event is committed to
        // the journal at the next cursor, but its projection side-write does not
        // land: exactly the lost-projection window.
        let cancel_id = "cancel-unreachable".to_string();
        s.app
            .inner
            .control
            .put_pending(ControlAction {
                action_id: cancel_id.clone(),
                run_id: run_id.clone(),
                command: ControlCommand::Cancel,
                requested_cursor: pause_seq,
                applicable_at_cursor: None,
                status: ControlStatus::Pending,
                receiver_ack: None,
                created_at_ms: now_ms(),
            })
            .unwrap();
        {
            let mut engine = s.app.inner.engine.lock().unwrap();
            let event = engine
                .prepare_control(
                    Command::Stop,
                    now_ms(),
                    Some(run_id.clone()),
                    Some(cancel_id.clone()),
                    None,
                )
                .expect("cancel prepares from paused");
            s.app.inner.store.append(&event).unwrap();
            engine.commit(&event).unwrap();
        }

        // Arm the cut so the journal reads only up to the Pause; the Cancel at
        // the next cursor is beyond reach.
        cut.store(pause_seq, Ordering::Relaxed);

        let view = s.app.current_control(&run_id);
        // No action is published from the readable prefix, and the failure is
        // explicit, not reported as "no control".
        assert!(view.indeterminate, "an incomplete read is indeterminate");
        assert!(view.action.is_none(), "no prefix action is published");
        assert!(!view.no_applicable_action);
        // The committed Cancel the read could not reach is never aborted.
        assert_eq!(
            s.app.inner.control.get(&cancel_id).unwrap().status,
            ControlStatus::Pending,
        );
        // The earlier Pause keeps its durable, applicable status.
        assert_eq!(
            s.app.inner.control.get(&paused.action_id).unwrap().status,
            ControlStatus::Accepted,
        );

        // Once the journal is readable again, the read resolves to the journal's
        // latest committed action, the Cancel, with no lingering abort.
        cut.store(u64::MAX, Ordering::Relaxed);
        let view = s.app.current_control(&run_id);
        assert!(!view.indeterminate);
        let action = view.action.expect("an action is published once readable");
        assert_eq!(action.action_id, cancel_id);
        assert_eq!(action.command, ControlCommand::Cancel);
        std::fs::remove_dir_all(&base).ok();
    }

    // A read-path reconcile never aborts a prepared action whose append is still
    // in flight; once that append commits, the action still becomes applicable
    // (C015-03 i10: absence is proven only at startup, not on a read).
    #[tokio::test]
    async fn a_read_never_aborts_a_prepared_action_then_it_still_commits() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let session = session_of(&app);
        let v1 = app.state_view().cursor;
        let paused = app
            .apply_lifecycle(session, &run_id, ControlCommand::Pause, v1, None)
            .await
            .expect("pause accepted");

        // A Cancel is prepared but its append has not happened yet: the window
        // between put_pending and the journal append.
        let cancel_id = "cancel-in-flight".to_string();
        app.inner
            .control
            .put_pending(ControlAction {
                action_id: cancel_id.clone(),
                run_id: run_id.clone(),
                command: ControlCommand::Cancel,
                requested_cursor: paused.applicable_at_cursor,
                applicable_at_cursor: None,
                status: ControlStatus::Pending,
                receiver_ack: None,
                created_at_ms: now_ms(),
            })
            .unwrap();

        // A concurrent /control read reconciles from the journal. It must leave
        // the in-flight action Pending, not abort it, and publish the Pause that
        // is still current.
        let view = app.current_control(&run_id);
        assert_eq!(
            view.action.expect("pause is current").action_id,
            paused.action_id,
        );
        assert_eq!(
            app.inner.control.get(&cancel_id).unwrap().status,
            ControlStatus::Pending,
        );

        // The append then lands and the projection commits: the action is
        // applicable and supersedes the Pause.
        {
            let mut engine = app.inner.engine.lock().unwrap();
            let event = engine
                .prepare_control(
                    Command::Stop,
                    now_ms(),
                    Some(run_id.clone()),
                    Some(cancel_id.clone()),
                    None,
                )
                .expect("cancel prepares from paused");
            app.inner.store.append(&event).unwrap();
            engine.commit(&event).unwrap();
            let seq = engine.cursor();
            app.inner.control.set_committed(&cancel_id, seq).unwrap();
        }
        let current = app.inner.control.current_for_run(&run_id).unwrap();
        assert_eq!(current.action_id, cancel_id);
        assert_eq!(
            app.inner.control.get(&paused.action_id).unwrap().status,
            ControlStatus::Superseded,
        );
        std::fs::remove_dir_all(&base).ok();
    }

    // A late receipt for a Pause that a later committed Cancel replaced must not
    // confirm the Pause, even when the control projection still lags behind the
    // journal at the moment the receipt is observed (C015-03 i10). This exercises
    // the real /control order: receipts are reconciled, then the action is read.
    #[tokio::test]
    async fn a_late_receipt_never_confirms_a_pause_a_committed_cancel_replaced() {
        let (app, run_id, body, base, repo) = launched_reachable().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let canonical = app
            .inner
            .reviews
            .attachment(&run_id)
            .unwrap()
            .canonical_run_id;
        let session = session_of(&app);
        let v1 = app.state_view().cursor;
        let paused = app
            .apply_lifecycle(session, &run_id, ControlCommand::Pause, v1, None)
            .await
            .expect("pause accepted");

        // A Cancel is committed to the journal only, so the projection still has
        // the Pause as its current applicable action (a lagging projection).
        let cancel_id = "cancel-ahead-of-projection".to_string();
        {
            let mut engine = app.inner.engine.lock().unwrap();
            let event = engine
                .prepare_control(
                    Command::Stop,
                    now_ms(),
                    Some(run_id.clone()),
                    Some(cancel_id.clone()),
                    None,
                )
                .expect("cancel prepares from paused");
            app.inner.store.append(&event).unwrap();
            engine.commit(&event).unwrap();
        }
        // The projection still shows the Pause as current before reconciliation.
        assert_eq!(
            app.inner
                .control
                .current_for_run(&run_id)
                .unwrap()
                .action_id,
            paused.action_id,
        );

        // A late, otherwise-valid held receipt for the superseded Pause arrives.
        append_control_ack(
            &dir,
            &canonical,
            &paused.action_id,
            paused.applicable_at_cursor,
        );
        // The real /control order: reconcile receipts, then read the action.
        app.reconcile_control_receipts(&run_id);
        let view = app.current_control(&run_id);

        // The Pause is not confirmed: the journal's latest committed action is
        // the Cancel, which supersedes it before any receipt is judged.
        assert_ne!(
            app.inner.control.get(&paused.action_id).unwrap().status,
            ControlStatus::Succeeded,
        );
        assert_eq!(
            app.inner
                .control
                .get(&paused.action_id)
                .unwrap()
                .receiver_ack,
            None
        );
        let action = view.action.expect("an action is published");
        assert_eq!(action.action_id, cancel_id);
        assert_eq!(action.command, ControlCommand::Cancel);
        std::fs::remove_dir_all(&base).ok();
    }

    // A recovery read must never settle Complete when the control journal cannot
    // be read to its end. An indeterminate control is Incomplete and the Resume
    // gate refuses it, even with nominal inventory, demand and Git evidence and a
    // projection that still shows the last control honored (C015-03 i11,
    // finding 1: propagate the scan failure to the recovery verdict).
    #[tokio::test]
    async fn recovery_does_not_settle_on_an_indeterminate_control_journal() {
        let cut = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX));
        let cut_for_store = cut.clone();
        let base = std::env::temp_dir().join(format!("a2a-flow-svc-{}", Uuid::new_v4()));
        let dir = base.join("state");
        let repo = base.join("repo");
        std::fs::create_dir_all(&dir).unwrap();
        super::test_support::init_repo(&repo);
        std::fs::write(repo.join("US.md"), "# Spec\n\nInitial.\n").unwrap();
        let s = super::test_support::build_over_reachable_with_store(&dir, &repo, move |log| {
            std::sync::Arc::new(PartialReadLog {
                inner: log,
                cut_after: cut_for_store,
            })
        });
        let dry = s
            .app
            .preflight_flow(s.request(BTreeMap::new(), None))
            .await
            .unwrap();
        let run_id = s
            .app
            .launch_flow(s.request(BTreeMap::new(), Some(dry.resolved_source.clone())))
            .await
            .unwrap()
            .run
            .expect("launched")
            .run_id;
        let body = s
            .app
            .resolve_document(s.spec_path.clone())
            .await
            .unwrap()
            .body;
        let canon_base = s.dir.parent().unwrap().to_path_buf();
        let cdir = canon_dir(&canon_base);
        Fixture::complete(&repo, &body).write(&cdir, &repo);
        s.app.attach_run(&run_id, &cdir.to_string_lossy()).unwrap();
        let canonical = s
            .app
            .inner
            .reviews
            .attachment(&run_id)
            .unwrap()
            .canonical_run_id;
        let session = session_of(&s.app);
        let v1 = s.app.state_view().cursor;
        let paused = s
            .app
            .apply_lifecycle(session, &run_id, ControlCommand::Pause, v1, None)
            .await
            .expect("pause accepted");

        // With a fully readable journal and a valid held receipt, recovery
        // settles Complete and the pause is confirmed.
        append_control_ack(
            &cdir,
            &canonical,
            &paused.action_id,
            paused.applicable_at_cursor,
        );
        let complete = s.app.recovery_view(&run_id).await.expect("recovery view");
        assert_eq!(
            complete.result,
            RecoveryResult::Complete,
            "nominal evidence settles Complete: {:?}",
            complete.resume_condition,
        );
        assert_eq!(
            s.app.inner.control.get(&paused.action_id).unwrap().status,
            ControlStatus::Succeeded,
        );

        // Now the journal can be read only up to the pause: the latest committed
        // control can no longer be verified. Even though the projection still
        // holds the pause as Succeeded, recovery must not settle Complete.
        cut.store(paused.applicable_at_cursor, Ordering::Relaxed);
        let view = s.app.recovery_view(&run_id).await.expect("recovery view");
        assert_eq!(
            view.result,
            RecoveryResult::Incomplete,
            "an unreadable control journal is not Complete",
        );
        assert!(
            view.resume_condition
                .as_deref()
                .unwrap_or_default()
                .contains("journal"),
            "the resume condition names the unreadable journal: {:?}",
            view.resume_condition,
        );

        // The run-scoped Resume gate refuses on that same verdict.
        let v = s.app.state_view().cursor;
        let refused = s
            .app
            .apply_lifecycle(session, &run_id, ControlCommand::Resume, v, None)
            .await;
        assert!(
            matches!(refused, Err(LifecycleError::ReconciliationIncomplete)),
            "resume refused while the control journal is indeterminate: {refused:?}",
        );
        std::fs::remove_dir_all(&base).ok();
    }

    // The confirmation of a receipt and a concurrent lifecycle commit are decided
    // against one authoritative version. Reconcile holds the engine lock across
    // the journal read AND the confirmation, so a Cancel committing concurrently
    // supersedes the pause before any receipt can confirm it, whatever the
    // projection lag (C015-03 i11, finding 2). The commit here happens under the
    // held engine lock while the reconcile waits on it, so the ordering is
    // deterministic: the commit is visible to the reconcile's journal read.
    #[tokio::test(flavor = "multi_thread", worker_threads = 3)]
    async fn a_concurrent_cancel_is_serialized_against_receipt_confirmation() {
        let (app, run_id, body, base, repo) = launched_reachable().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let canonical = app
            .inner
            .reviews
            .attachment(&run_id)
            .unwrap()
            .canonical_run_id;
        let session = session_of(&app);
        let v1 = app.state_view().cursor;
        let paused = app
            .apply_lifecycle(session, &run_id, ControlCommand::Pause, v1, None)
            .await
            .expect("pause accepted");

        // A valid held receipt for the pause is already observable.
        append_control_ack(
            &dir,
            &canonical,
            &paused.action_id,
            paused.applicable_at_cursor,
        );

        // Hold the engine lock, start a reconcile (which must block on that lock),
        // then commit a Cancel under the held lock before releasing it. The
        // commit therefore happens-before the reconcile reads the journal.
        let cancel_id = "cancel-during-reconcile".to_string();
        let outcome = std::thread::scope(|scope| {
            let mut engine = app.inner.engine.lock().expect("engine mutex poisoned");
            let handle = scope.spawn(|| app.reconcile_control_receipts(&run_id));
            // Let the reconcile reach the lock it must wait on. Even if it has
            // not yet, the commit still happens-before its journal read, which is
            // taken only after acquiring this same lock.
            std::thread::sleep(std::time::Duration::from_millis(50));
            let event = engine
                .prepare_control(
                    Command::Stop,
                    now_ms(),
                    Some(run_id.clone()),
                    Some(cancel_id.clone()),
                    None,
                )
                .expect("cancel prepares from paused");
            app.inner.store.append(&event).unwrap();
            engine.commit(&event).unwrap();
            drop(engine);
            handle.join().expect("reconcile thread")
        });

        // The pause is never confirmed: the reconcile saw the Cancel as the
        // journal's latest committed control and refused the superseded pause.
        assert_ne!(
            app.inner.control.get(&paused.action_id).unwrap().status,
            ControlStatus::Succeeded,
            "a superseded pause must not be confirmed by a late receipt",
        );
        assert_eq!(
            app.inner
                .control
                .get(&paused.action_id)
                .unwrap()
                .receiver_ack,
            None,
        );
        // The run's latest committed control (the Cancel) carries no receipt, so
        // the authoritative control-recovery status is Pending, never Honored.
        assert_eq!(outcome, ControlRecovery::Pending);
        std::fs::remove_dir_all(&base).ok();
    }

    // A canonical reopen that fails while reconciling the control, then succeeds
    // later in the same recovery read, must not let recovery settle Complete over
    // an unhonored control (C015-03 i11 re-open: a failed reopen is Indeterminate,
    // never Absent). The inventory call restores the canonical journal mid-read,
    // so reconcile's reopen (before the inventory) fails while recovery_view's
    // reopen (after it) succeeds: the exact first-fails-then-succeeds window.
    #[tokio::test]
    async fn a_reopen_failing_mid_recovery_does_not_settle_complete() {
        use std::sync::Mutex as StdMutex;

        struct RestoreDuringInventoryHerdr {
            inner: crate::herdr::MemoryHerdr,
            restore: std::sync::Arc<StdMutex<Option<(PathBuf, PathBuf)>>>,
        }
        impl crate::herdr::HerdrControl for RestoreDuringInventoryHerdr {
            fn hello(&self) -> Result<crate::herdr::HerdrInfo, crate::herdr::HerdrError> {
                self.inner.hello()
            }
            fn list(
                &self,
            ) -> Result<Vec<a2a_core::sessions::TerminalObservation>, crate::herdr::HerdrError>
            {
                // Restore the canonical journal exactly once, during the
                // inventory await, so the reopen after it can succeed.
                if let Some((from, to)) = self.restore.lock().unwrap().take() {
                    std::fs::rename(from, to).ok();
                }
                self.inner.list()
            }
            fn get(
                &self,
                addr: &str,
            ) -> Result<a2a_core::sessions::TerminalObservation, crate::herdr::HerdrError>
            {
                self.inner.get(addr)
            }
            fn read(&self, addr: &str) -> Result<String, crate::herdr::HerdrError> {
                self.inner.read(addr)
            }
        }

        let restore = std::sync::Arc::new(StdMutex::new(None));
        let herdr = Arc::new(RestoreDuringInventoryHerdr {
            inner: crate::herdr::MemoryHerdr::reachable("0.1.23", Vec::new()),
            restore: restore.clone(),
        });
        let s = super::test_support::seeded_with_herdr(herdr);
        let dry = s
            .app
            .preflight_flow(s.request(BTreeMap::new(), None))
            .await
            .unwrap();
        let run_id = s
            .app
            .launch_flow(s.request(BTreeMap::new(), Some(dry.resolved_source.clone())))
            .await
            .unwrap()
            .run
            .expect("launched")
            .run_id;
        let body = s
            .app
            .resolve_document(s.spec_path.clone())
            .await
            .unwrap()
            .body;
        let canon_base = s.dir.parent().unwrap().to_path_buf();
        let cdir = canon_dir(&canon_base);
        Fixture::complete(&s.repo, &body).write(&cdir, &s.repo);
        s.app.attach_run(&run_id, &cdir.to_string_lossy()).unwrap();
        let session = session_of(&s.app);
        let v1 = s.app.state_view().cursor;
        let paused = s
            .app
            .apply_lifecycle(session, &run_id, ControlCommand::Pause, v1, None)
            .await
            .expect("pause accepted");
        // No held receipt: the pause is unhonored, so an honest recovery cannot
        // settle Complete.

        // Hide the canonical state.json (which CanonicalRun::load reads first)
        // so the reopen inside reconcile (before the inventory) fails; arm the
        // inventory to restore it so the reopen after the inventory succeeds.
        let canonical_state = cdir.join("state.json");
        let hidden = cdir.join("state.json.hidden");
        std::fs::rename(&canonical_state, &hidden).unwrap();
        *restore.lock().unwrap() = Some((hidden.clone(), canonical_state.clone()));

        let view = s.app.recovery_view(&run_id).await.expect("recovery view");
        assert_ne!(
            view.result,
            RecoveryResult::Complete,
            "a reopen that failed during reconcile must not settle Complete: {:?}",
            view.resume_condition,
        );
        assert_eq!(view.result, RecoveryResult::Incomplete);
        assert_ne!(
            s.app.inner.control.get(&paused.action_id).unwrap().status,
            ControlStatus::Succeeded,
            "the unhonored pause stays unconfirmed",
        );
        s.cleanup();
    }

    // A coordinator's acknowledgment confirms the action only under the
    // verified run identity, the exact applicable version and a compatible
    // decision; an incompatible decision confirms nothing.
    #[tokio::test]
    async fn a_receipt_confirms_only_a_compatible_acknowledgment() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let canonical = app
            .inner
            .reviews
            .attachment(&run_id)
            .unwrap()
            .canonical_run_id;
        let session = session_of(&app);
        let cursor = app.state_view().cursor;
        let paused = app
            .apply_lifecycle(session, &run_id, ControlCommand::Pause, cursor, None)
            .await
            .expect("pause accepted");

        let append_ack = |run: &str, action: &str, at: u64, decision: &str, from: &str| {
            use std::io::Write;
            let line = serde_json::json!({
                "type": "control_ack",
                "run_id": run,
                "action_id": action,
                "applicable_at_cursor": at,
                "decision": decision,
                "from": from,
            });
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(dir.join("events.jsonl"))
                .unwrap();
            writeln!(f, "{line}").unwrap();
        };

        // An incompatible decision (resumed, for a pause) confirms nothing, and
        // an applicable action observed without a confirming receipt is left
        // NeedsReconciliation (§3bis), not read as honored.
        append_ack(
            &canonical,
            &paused.action_id,
            paused.applicable_at_cursor,
            "resumed",
            IMPL,
        );
        app.reconcile_control_receipts(&run_id);
        assert_eq!(
            app.inner.control.get(&paused.action_id).unwrap().status,
            ControlStatus::NeedsReconciliation
        );

        // A compatible decision from the wrong author confirms nothing either.
        append_ack(
            &canonical,
            &paused.action_id,
            paused.applicable_at_cursor,
            "held",
            "someone-else",
        );
        app.reconcile_control_receipts(&run_id);
        assert_eq!(
            app.inner.control.get(&paused.action_id).unwrap().status,
            ControlStatus::NeedsReconciliation
        );

        // The compatible decision from the pinned coordinator confirms it.
        append_ack(
            &canonical,
            &paused.action_id,
            paused.applicable_at_cursor,
            "held",
            IMPL,
        );
        app.reconcile_control_receipts(&run_id);
        let confirmed = app.inner.control.get(&paused.action_id).unwrap();
        assert_eq!(confirmed.status, ControlStatus::Succeeded);
        assert_eq!(confirmed.receiver_ack, Some(AckDecision::Held));
        std::fs::remove_dir_all(&base).ok();
    }

    // The recovery read reports the restored state, the current control action
    // and the run's inventory freshness, and reports an unknown run rather than
    // guessing.
    #[tokio::test]
    async fn recovery_view_reports_state_pending_action_and_freshness() {
        let (app, run_id, body, base, repo) = launched().await;
        let dir = canon_dir(&base);
        Fixture::complete(&repo, &body).write(&dir, &repo);
        app.attach_run(&run_id, &dir.to_string_lossy()).unwrap();
        let session = session_of(&app);
        let cursor = app.state_view().cursor;
        let paused = app
            .apply_lifecycle(session, &run_id, ControlCommand::Pause, cursor, None)
            .await
            .expect("pause accepted");

        let view = app.recovery_view(&run_id).await.expect("recovery view");
        assert_eq!(view.state, FlowState::Paused);
        assert_eq!(view.cursor, paused.applicable_at_cursor);
        assert!(view.attached);
        assert_eq!(
            view.canonical_run_id.as_deref(),
            Some(RUN_ID),
            "the attached canonical identity is reported"
        );
        assert_eq!(
            view.pending_action.expect("a current action").action_id,
            paused.action_id
        );
        assert!(matches!(
            app.recovery_view("no-such-run").await,
            Err(ReviewError::UnknownRun)
        ));
        std::fs::remove_dir_all(&base).ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::herdr::{HerdrInfo, MemoryHerdr};
    use a2a_core::sessions::TerminalObservation;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A transport whose inventory can be switched off at runtime, to drive the
    /// host_sessions failure branch after sessions have been seeded.
    struct FlippableHerdr {
        inner: MemoryHerdr,
        list_ok: AtomicBool,
    }

    impl HerdrControl for FlippableHerdr {
        fn hello(&self) -> Result<HerdrInfo, HerdrError> {
            self.inner.hello()
        }
        fn list(&self) -> Result<Vec<TerminalObservation>, HerdrError> {
            if self.list_ok.load(Ordering::SeqCst) {
                self.inner.list()
            } else {
                Err(HerdrError::Absent)
            }
        }
        fn get(&self, terminal_address: &str) -> Result<TerminalObservation, HerdrError> {
            self.inner.get(terminal_address)
        }
        fn read(&self, terminal_address: &str) -> Result<String, HerdrError> {
            self.inner.read(terminal_address)
        }
    }

    fn obs(addr: &str) -> TerminalObservation {
        let mut labels = BTreeMap::new();
        labels.insert("a2a.us".to_string(), "A2A-US-011".to_string());
        TerminalObservation {
            terminal_address: addr.to_string(),
            labels,
            finished: false,
            exit_reason: None,
            agent_word: Some("working".to_string()),
            worktree: Some("/ws/wt".to_string()),
        }
    }

    fn host_input() -> HostInput {
        HostInput {
            name: "Local".to_string(),
            kind: HostKind::Local,
            executor: Executor::Herdr,
            address: "This device".to_string(),
            os: Some("Linux".to_string()),
            worktrees_root: "/ws/wt".to_string(),
            concurrency_limit: 4,
            a2a_scope: Some("A2A-US-011".to_string()),
        }
    }

    #[tokio::test]
    async fn a_lost_inventory_marks_the_host_unreachable_and_keeps_the_last_sessions() {
        let herdr = Arc::new(FlippableHerdr {
            inner: MemoryHerdr::reachable("0.1.23", vec![obs("t1")]),
            list_ok: AtomicBool::new(true),
        });
        let hosts = HostsStore::in_memory();
        let id = hosts.create(host_input()).unwrap().id;
        let store = Arc::new(EventLogStub);
        let engine = Engine::default();
        let state = AppState::with_execution(
            engine,
            store,
            hosts,
            SessionsStore::in_memory(),
            herdr.clone(),
        );

        // A first refresh seeds one session and records the host connected with
        // a fresh observation time.
        let seeded = state.host_sessions(&id).await.unwrap();
        assert_eq!(seeded.len(), 1);
        let connected = state.get_host_view(&id).unwrap();
        assert_eq!(connected.host.health, HostHealth::Connected);
        let last_success = connected.host.observed_at_ms;
        assert!(last_success.is_some());

        // The core goes away: the next inventory fails. The host is published as
        // unreachable, the last known session is kept, and the observation time
        // is NOT advanced, so retained capacity reads as last known.
        herdr.list_ok.store(false, Ordering::SeqCst);
        let kept = state.host_sessions(&id).await.unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].id, format!("{id}:t1"));
        let lost = state.get_host_view(&id).unwrap();
        assert_eq!(lost.host.health, HostHealth::Unreachable);
        assert_eq!(lost.host.observed_at_ms, last_success);
    }

    /// A transport that seeds an in-scope session through `list`, but whose live
    /// `get` reports a drifted, out-of-scope label set, and that records whether
    /// `read` was ever called, to prove authorization runs before any content is
    /// fetched.
    struct RecordingHerdr {
        seed: Vec<TerminalObservation>,
        live_labels: BTreeMap<String, String>,
        read_called: Arc<AtomicBool>,
    }

    impl HerdrControl for RecordingHerdr {
        fn hello(&self) -> Result<HerdrInfo, HerdrError> {
            Ok(HerdrInfo {
                version: "0.1.23".to_string(),
            })
        }
        fn list(&self) -> Result<Vec<TerminalObservation>, HerdrError> {
            Ok(self.seed.clone())
        }
        fn get(&self, terminal_address: &str) -> Result<TerminalObservation, HerdrError> {
            Ok(TerminalObservation {
                terminal_address: terminal_address.to_string(),
                labels: self.live_labels.clone(),
                finished: false,
                exit_reason: None,
                agent_word: Some("working".to_string()),
                worktree: Some("/ws/wt".to_string()),
            })
        }
        fn read(&self, _terminal_address: &str) -> Result<String, HerdrError> {
            self.read_called.store(true, Ordering::SeqCst);
            Ok("secret on screen".to_string())
        }
    }

    #[tokio::test]
    async fn a_terminal_that_drifted_out_of_scope_is_refused_before_its_screen_is_read() {
        // The cache is seeded in scope, but the live labels now fall outside it.
        let read_called = Arc::new(AtomicBool::new(false));
        let mut drifted = BTreeMap::new();
        drifted.insert("a2a.us".to_string(), "A2A-US-999".to_string());
        let herdr = Arc::new(RecordingHerdr {
            seed: vec![obs("t1")],
            live_labels: drifted,
            read_called: read_called.clone(),
        });
        let hosts = HostsStore::in_memory();
        let id = hosts.create(host_input()).unwrap().id;
        let state = AppState::with_execution(
            Engine::default(),
            Arc::new(EventLogStub),
            hosts,
            SessionsStore::in_memory(),
            herdr,
        );
        // Seed the in-scope session from the inventory.
        let seeded = state.host_sessions(&id).await.unwrap();
        assert_eq!(seeded.len(), 1);

        let err = state.session_logs(&format!("{id}:t1")).await.unwrap_err();
        assert!(matches!(err, ExecError::OutOfScope));
        // The screen was never read: authorization precedes any content fetch.
        assert!(!read_called.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_manual_test_updates_health_without_moving_the_capacity_time() {
        let herdr = Arc::new(MemoryHerdr::reachable("0.1.23", vec![obs("t1")]));
        let hosts = HostsStore::in_memory();
        let id = hosts.create(host_input()).unwrap().id;
        let state = AppState::with_execution(
            Engine::default(),
            Arc::new(EventLogStub),
            hosts,
            SessionsStore::in_memory(),
            herdr,
        );

        // A successful inventory sets the capacity-freshness time.
        state.host_sessions(&id).await.unwrap();
        let inventoried = state.get_host_view(&id).unwrap().host;
        let capacity_time = inventoried.observed_at_ms;
        assert!(capacity_time.is_some());

        // A manual test probes health. It records health and the probe time but
        // must not move the capacity-freshness time, even though it succeeds.
        let tested = state.test_host(&id).await.unwrap().host;
        assert_eq!(tested.health, HostHealth::Connected);
        assert_eq!(tested.observed_at_ms, capacity_time);
        assert!(tested.health_checked_at_ms.is_some());
    }

    // Serialize the tests that assert on the process-wide resolver counter, so a
    // concurrent resolver test cannot perturb the count they observe.
    static RESOLVER_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn a_literal_address_resolves_without_a_resolver_thread() {
        use std::sync::atomic::Ordering;
        let _gate = RESOLVER_GATE.lock().unwrap_or_else(|e| e.into_inner());
        let before = ACTIVE_RESOLVERS.load(Ordering::SeqCst);
        // A literal ip:port takes the fast path: resolved directly, no worker.
        match resolve_bounded("127.0.0.1:8787", Duration::from_secs(1)) {
            Resolved::Addr(addr) => assert_eq!(addr.port(), 8787),
            other => panic!(
                "expected an address, got {:?}",
                matches!(other, Resolved::None)
            ),
        }
        assert_eq!(ACTIVE_RESOLVERS.load(Ordering::SeqCst), before);
    }

    #[test]
    fn a_zero_budget_resolution_reports_timed_out() {
        assert!(matches!(
            resolve_bounded("example.test:8787", Duration::ZERO),
            Resolved::TimedOut
        ));
    }

    #[test]
    fn a_hostname_resolution_releases_its_permit() {
        use std::sync::atomic::Ordering;
        let _gate = RESOLVER_GATE.lock().unwrap_or_else(|e| e.into_inner());
        let before = ACTIVE_RESOLVERS.load(Ordering::SeqCst);
        // localhost resolves quickly; whatever the outcome, the permit is released
        // once the wait returns.
        let _ = resolve_bounded("localhost:8787", Duration::from_secs(2));
        assert_eq!(ACTIVE_RESOLVERS.load(Ordering::SeqCst), before);
    }

    #[test]
    fn a_slow_resolution_bounds_both_the_wait_and_the_retained_work() {
        use std::sync::atomic::Ordering;
        use std::sync::{Arc, Condvar, Mutex};
        let _gate = RESOLVER_GATE.lock().unwrap_or_else(|e| e.into_inner());
        let before = ACTIVE_RESOLVERS.load(Ordering::SeqCst);

        // A gate the test keeps closed, so every resolver worker stays blocked,
        // standing in for a stuck system resolver that keeps its permit.
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let budget = Duration::from_millis(100);
        let block_on = |gate: Arc<(Mutex<bool>, Condvar)>| {
            move || -> Option<std::net::SocketAddr> {
                let (lock, cv) = &*gate;
                let mut done = lock.lock().unwrap();
                while !*done {
                    done = cv.wait(done).unwrap();
                }
                "127.0.0.1:8787".parse().ok()
            }
        };

        // Fill the cap. Each wait returns at the deadline (bounded wait), leaving
        // a worker blocked and holding its permit (retained work).
        for _ in 0..MAX_ACTIVE_RESOLVERS {
            let started = Instant::now();
            let outcome = resolve_with(budget, block_on(release.clone()));
            assert!(matches!(outcome, Resolved::TimedOut));
            assert!(started.elapsed() < Duration::from_secs(1));
        }
        assert_eq!(
            ACTIVE_RESOLVERS.load(Ordering::SeqCst),
            before + MAX_ACTIVE_RESOLVERS
        );

        // With the cap full of stuck workers, a further resolution waits a short
        // bounded window for a permit, then reports Saturated: a local refusal,
        // distinct from a timed-out resolution, and no new thread is spawned.
        let started = Instant::now();
        assert!(matches!(
            resolve_with(budget, || "127.0.0.1:8787".parse().ok()),
            Resolved::Saturated
        ));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(
            ACTIVE_RESOLVERS.load(Ordering::SeqCst),
            before + MAX_ACTIVE_RESOLVERS
        );

        // Release the workers; every permit drains back to the baseline.
        {
            let (lock, cv) = &*release;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while ACTIVE_RESOLVERS.load(Ordering::SeqCst) != before {
            assert!(Instant::now() < deadline, "resolver permits did not drain");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn remote_host_input() -> HostInput {
        HostInput {
            name: "Remote".to_string(),
            kind: HostKind::Remote,
            executor: Executor::RemoteDaemon,
            address: "saturated.invalid:9999".to_string(),
            os: Some("Linux".to_string()),
            worktrees_root: "/ws/wt".to_string(),
            concurrency_limit: 4,
            a2a_scope: Some("A2A-US-011".to_string()),
        }
    }

    // Held across the single `await` below. The test runs on tokio's default
    // current-thread runtime, so the guard never moves between threads; the lock
    // only serializes the process-wide resolver counter against the other
    // resolver tests.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn a_locally_refused_probe_keeps_the_last_known_observation() {
        use std::sync::atomic::Ordering;
        use std::sync::{Arc, Condvar, Mutex};

        let _gate = RESOLVER_GATE.lock().unwrap_or_else(|e| e.into_inner());

        let hosts = HostsStore::in_memory();
        let id = hosts.create(remote_host_input()).unwrap().id;
        // A prior observation to protect: a locally refused probe must not change
        // the recorded health or its timestamp.
        let prior_ts = 1_700_000_000_000u64;
        hosts
            .record_probe(
                &id,
                HostHealth::Connected,
                Some("1.2.3".to_string()),
                prior_ts,
            )
            .unwrap();

        // Saturate the resolver with blocked workers that hold every permit, so
        // the cap stays full for the probe below.
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let before = ACTIVE_RESOLVERS.load(Ordering::SeqCst);
        for _ in 0..MAX_ACTIVE_RESOLVERS {
            let gate = release.clone();
            std::thread::spawn(move || {
                let _ = resolve_with(Duration::from_secs(10), move || {
                    let (lock, cv) = &*gate;
                    let mut done = lock.lock().unwrap();
                    while !*done {
                        done = cv.wait(done).unwrap();
                    }
                    None
                });
            });
        }
        let fill_deadline = Instant::now() + Duration::from_secs(5);
        while ACTIVE_RESOLVERS.load(Ordering::SeqCst) != before + MAX_ACTIVE_RESOLVERS {
            assert!(Instant::now() < fill_deadline, "resolver cap did not fill");
            std::thread::sleep(Duration::from_millis(5));
        }

        let state = AppState::with_execution(
            Engine::default(),
            Arc::new(EventLogStub),
            hosts,
            SessionsStore::in_memory(),
            Arc::new(MemoryHerdr::reachable("0.1.23", vec![])),
        );

        // The probe is refused locally: a transient error, and the stored
        // observation is left exactly as it was.
        let err = state.test_host(&id).await.unwrap_err();
        assert!(matches!(err, ExecError::ProbeUnavailable));
        let kept = state.get_host_view(&id).unwrap().host;
        assert_eq!(kept.health, HostHealth::Connected);
        assert_eq!(kept.health_checked_at_ms, Some(prior_ts));
        assert_eq!(kept.executor_version.as_deref(), Some("1.2.3"));

        // Release the workers so the permits drain for later tests.
        {
            let (lock, cv) = &*release;
            *lock.lock().unwrap() = true;
            cv.notify_all();
        }
        let drain_deadline = Instant::now() + Duration::from_secs(5);
        while ACTIVE_RESOLVERS.load(Ordering::SeqCst) != before {
            assert!(
                Instant::now() < drain_deadline,
                "resolver permits did not drain"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A minimal event store for state tests that do not exercise the journal.
    struct EventLogStub;

    impl EventStore for EventLogStub {
        fn append(&self, _event: &Event) -> io::Result<()> {
            Ok(())
        }
        fn load(&self) -> io::Result<Vec<Event>> {
            Ok(Vec::new())
        }
        fn load_from(&self, _after_seq: u64, _limit: usize) -> io::Result<Vec<Event>> {
            Ok(Vec::new())
        }
    }

    mod flow_launch_daemon {
        use super::*;
        use a2a_core::flow_launch::{Decomposition, LaunchManifest, ResolvedSource, ReviewMode};
        use std::path::PathBuf;

        /// An app backed by a real journal in a temp dir, so launch detection can
        /// read committed events. The flow store starts empty and in memory.
        fn flow_app() -> (AppState, PathBuf) {
            let dir = std::env::temp_dir().join(format!("a2a-flow-state-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let opened = FileEventLog::open(&dir).unwrap();
            let engine = Engine::replay(&opened.events).unwrap();
            let app = AppState::with_execution(
                engine,
                Arc::new(opened.log),
                HostsStore::in_memory(),
                SessionsStore::in_memory(),
                Arc::new(OfflineHerdr),
            );
            (app, dir)
        }

        /// Append a transition to the journal and commit it, mirroring the launch
        /// commit path. The launch id tags only the `Started`.
        fn commit(app: &AppState, command: Command, launch_id: Option<String>) -> Event {
            let mut engine = app.inner.engine.lock().unwrap();
            let event = engine.prepare_labeled(command, 1_000, launch_id).unwrap();
            app.inner.store.append(&event).unwrap();
            engine.commit(&event).unwrap();
            event
        }

        fn manifest() -> LaunchManifest {
            LaunchManifest {
                project_id: "p".to_string(),
                source: ResolvedSource {
                    project_id: "p".to_string(),
                    repository: "/repos/demo".to_string(),
                    provider_id: Some("specs".to_string()),
                    locator: "US.md".to_string(),
                    spec_sha256: "abc".to_string(),
                    base_branch: "main".to_string(),
                    base_sha: Some("deadbeef".to_string()),
                },
                review_mode: ReviewMode::Single,
                decomposition: Decomposition::Us,
                host_id: "h".to_string(),
                template_id: "t".to_string(),
                template_revision: 1,
                manifest_sha256: "sha".to_string(),
                roles: std::collections::BTreeMap::new(),
                requested_roles: std::collections::BTreeMap::new(),
                tracker: None,
                writeback: true,
            }
        }

        fn seed(app: &AppState, run_id: &str, launch_seq: u64) {
            app.inner
                .flows
                .put_pending(FlowRecord {
                    run_id: run_id.to_string(),
                    key: format!("key-{run_id}"),
                    launch_seq,
                    manifest: manifest(),
                    status: FlowStatus::Launched,
                    created_at_ms: 1,
                })
                .unwrap();
        }

        #[test]
        fn ca03_a_launched_flow_is_listed_with_its_state() {
            let (app, dir) = flow_app();
            commit(&app, Command::Start, Some("R".to_string()));
            seed(&app, "R", 1);
            let runs = app.list_flows();
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].run_id, "R");
            assert_eq!(runs[0].state, FlowState::Running);
            std::fs::remove_dir_all(&dir).ok();
        }

        #[test]
        fn a_launched_run_stays_detectable_after_pause_and_stop() {
            let (app, dir) = flow_app();
            commit(&app, Command::Start, Some("R".to_string()));
            seed(&app, "R", 1);
            commit(&app, Command::Pause, None);
            commit(&app, Command::Stop, None);
            let runs = app.list_flows();
            assert_eq!(runs.len(), 1, "the launched run is still listed");
            assert_eq!(runs[0].state, FlowState::Stopped);
            std::fs::remove_dir_all(&dir).ok();
        }

        #[test]
        fn p012_01_a_reused_sequence_does_not_promote_the_manifest() {
            let (app, dir) = flow_app();
            // A historical Start (no launch id) takes sequence 1.
            commit(&app, Command::Start, None);
            // The wizard manifest expects its own Started at sequence 1.
            seed(&app, "R", 1);
            // The event at seq 1 does not carry R, so the run never launched.
            assert!(app.list_flows().is_empty());
            app.reconcile_launches();
            assert_eq!(
                app.inner.flows.get("R").unwrap().status,
                FlowStatus::Aborted
            );
            std::fs::remove_dir_all(&dir).ok();
        }

        #[test]
        fn reconcile_aborts_an_intention_with_no_committing_event() {
            let (app, dir) = flow_app();
            // No event was appended; the engine stays idle.
            seed(&app, "R", 1);
            assert!(app.list_flows().is_empty());
            app.reconcile_launches();
            assert_eq!(
                app.inner.flows.get("R").unwrap().status,
                FlowStatus::Aborted
            );
            std::fs::remove_dir_all(&dir).ok();
        }
    }

    /// Launches driven through the real service entry points on a fully seeded
    /// daemon: a validatable project with a git repository, a registered
    /// workflow, engine profiles with assignments, and a host with fresh
    /// capacity. These exercise preflight, dry run and launch end to end, the
    /// paths a hand-journaled fixture cannot cover.
    /// Launches driven through the real service entry points on a fully seeded
    /// daemon, with the seeding shared from `crate::state::test_support`. These
    /// exercise preflight, dry run and launch end to end, and a real append
    /// failure, paths a hand-journaled fixture cannot cover.
    mod flow_launch_service {
        use super::*;
        use crate::state::test_support::{build_over, build_over_with_store, init_repo, seeded};
        use a2a_core::flow_launch::FailureCode;
        use std::sync::atomic::{AtomicBool, Ordering};

        /// An event store that fails `append` while armed, then delegates once
        /// disarmed, to drive the exact path a real append failure takes.
        struct FailAppendStore {
            inner: FileEventLog,
            fail: Arc<AtomicBool>,
        }

        impl EventStore for FailAppendStore {
            fn append(&self, event: &Event) -> io::Result<()> {
                if self.fail.load(Ordering::SeqCst) {
                    return Err(io::Error::other("injected append failure"));
                }
                self.inner.append(event)
            }
            fn load(&self) -> io::Result<Vec<Event>> {
                self.inner.load()
            }
            fn load_from(&self, after_seq: u64, limit: usize) -> io::Result<Vec<Event>> {
                self.inner.load_from(after_seq, limit)
            }
        }

        #[tokio::test]
        async fn a_valid_launch_goes_through_the_real_path_and_lists_the_run() {
            let s = seeded();
            let dry = s
                .app
                .preflight_flow(s.request(BTreeMap::new(), None))
                .await
                .unwrap();
            assert!(dry.ok, "dry run should pass: {:?}", dry.failures);

            let outcome = s
                .app
                .launch_flow(s.request(BTreeMap::new(), Some(dry.resolved_source.clone())))
                .await
                .unwrap();
            assert!(outcome.launched, "{:?}", outcome.preflight);
            let run = outcome.run.unwrap();
            assert_eq!(run.state, FlowState::Running);

            let flows = s.app.list_flows();
            assert_eq!(flows.len(), 1);
            assert_eq!(flows[0].run_id, run.run_id);
            s.cleanup();
        }

        #[tokio::test]
        async fn a_dry_run_through_the_service_has_no_effect() {
            let s = seeded();
            let before = s.app.events_since(0, 100).unwrap();
            let _ = s
                .app
                .preflight_flow(s.request(BTreeMap::new(), None))
                .await
                .unwrap();
            assert_eq!(s.app.events_since(0, 100).unwrap(), before);
            assert!(s.app.list_flows().is_empty());
            s.cleanup();
        }

        #[tokio::test]
        async fn the_chosen_role_profiles_are_validated_not_only_the_global_defaults() {
            let s = seeded();
            // The global auditor is valid, but the request overrides it with an
            // unknown profile; the preflight must validate the chosen value.
            let roles = BTreeMap::from([("auditor".to_string(), "ghost".to_string())]);
            let view = s.app.preflight_flow(s.request(roles, None)).await.unwrap();
            assert!(!view.ok);
            assert!(view
                .failures
                .iter()
                .any(|f| f.code == FailureCode::ProfileMissing));
            s.cleanup();
        }

        #[tokio::test]
        async fn a_launch_without_a_preparation_is_refused() {
            let s = seeded();
            let outcome = s
                .app
                .launch_flow(s.request(BTreeMap::new(), None))
                .await
                .unwrap();
            assert!(!outcome.launched);
            assert!(outcome
                .preflight
                .unwrap()
                .failures
                .iter()
                .any(|f| f.code == FailureCode::SourceChanged));
            assert!(s.app.list_flows().is_empty());
            s.cleanup();
        }

        #[tokio::test]
        async fn a_source_change_between_preparation_and_launch_is_refused() {
            let s = seeded();
            let dry = s
                .app
                .preflight_flow(s.request(BTreeMap::new(), None))
                .await
                .unwrap();
            // The spec content drifts after the confirmation was captured.
            std::fs::write(s.repo.join("US.md"), "# Spec\n\nChanged.\n").unwrap();
            let outcome = s
                .app
                .launch_flow(s.request(BTreeMap::new(), Some(dry.resolved_source.clone())))
                .await
                .unwrap();
            assert!(!outcome.launched);
            assert!(outcome
                .preflight
                .unwrap()
                .failures
                .iter()
                .any(|f| f.code == FailureCode::SourceChanged));
            assert!(s.app.list_flows().is_empty());
            s.cleanup();
        }

        #[tokio::test]
        async fn a_replay_returns_the_same_run_after_restart_and_a_source_change() {
            let s = seeded();
            let dry = s
                .app
                .preflight_flow(s.request(BTreeMap::new(), None))
                .await
                .unwrap();
            let prepared = dry.resolved_source.clone();
            let first = s
                .app
                .launch_flow(s.request(BTreeMap::new(), Some(prepared.clone())))
                .await
                .unwrap();
            assert!(first.launched);
            let run_id = first.run.unwrap().run_id;

            // Restart: drop the whole daemon to release the journal lock, then a
            // fresh daemon over the same journal and flow store, a source change,
            // and the same confirmed request replayed.
            let dir = s.dir.clone();
            let repo = s.repo.clone();
            drop(s);
            let s2 = build_over(&dir, &repo);
            std::fs::write(repo.join("US.md"), "# Spec\n\nDrifted.\n").unwrap();
            let replay = s2
                .app
                .launch_flow(s2.request(BTreeMap::new(), Some(prepared.clone())))
                .await
                .unwrap();
            assert!(replay.launched);
            assert_eq!(
                replay.run.unwrap().run_id,
                run_id,
                "replay returns the same run"
            );
            // No second Started was appended.
            let starts = s2
                .app
                .events_since(0, 100)
                .unwrap()
                .into_iter()
                .filter(|e| e.kind == EventKind::Started)
                .count();
            assert_eq!(starts, 1);
            s2.cleanup();
        }

        #[tokio::test]
        async fn a_different_request_while_a_flow_is_active_is_refused() {
            let s = seeded();
            let dry = s
                .app
                .preflight_flow(s.request(BTreeMap::new(), None))
                .await
                .unwrap();
            let first = s
                .app
                .launch_flow(s.request(BTreeMap::new(), Some(dry.resolved_source.clone())))
                .await
                .unwrap();
            assert!(first.launched);

            // A request with a different key (writeback flips) while the flow is
            // active is refused as already active, not launched again.
            let mut other = s.request(BTreeMap::new(), Some(dry.resolved_source.clone()));
            other.writeback = true;
            let outcome = s.app.launch_flow(other).await.unwrap();
            assert!(!outcome.launched);
            assert!(outcome
                .preflight
                .unwrap()
                .failures
                .iter()
                .any(|f| f.code == FailureCode::FlowAlreadyActive));
            s.cleanup();
        }

        #[tokio::test]
        async fn the_persisted_manifest_keeps_the_globally_resolved_roles() {
            let s = seeded();
            // The request states no role overrides and relies on the global
            // preferences for every role.
            let dry = s
                .app
                .preflight_flow(s.request(BTreeMap::new(), None))
                .await
                .unwrap();
            let launched = s
                .app
                .launch_flow(s.request(BTreeMap::new(), Some(dry.resolved_source.clone())))
                .await
                .unwrap();
            assert!(launched.launched);
            let run_id = launched.run.unwrap().run_id;

            // The persisted manifest still records the profiles resolved from the
            // globals for every topology role, while the replay identity keeps
            // only the explicit overrides, here none.
            let records = s.app.inner.flows.runs();
            let record = records.iter().find(|r| r.run_id == run_id).unwrap();
            assert!(record.manifest.roles.contains_key("implementer"));
            assert!(record.manifest.roles.contains_key("auditor"));
            assert!(record.manifest.requested_roles.is_empty());
            s.cleanup();
        }

        #[tokio::test]
        async fn a_replay_survives_a_global_role_preference_change() {
            let s = seeded();
            // The request omits role assignments and relies on the global
            // preferences, so its identity must not move when a preference does.
            let dry = s
                .app
                .preflight_flow(s.request(BTreeMap::new(), None))
                .await
                .unwrap();
            let prepared = dry.resolved_source.clone();
            let first = s
                .app
                .launch_flow(s.request(BTreeMap::new(), Some(prepared.clone())))
                .await
                .unwrap();
            assert!(first.launched);
            let run_id = first.run.unwrap().run_id;

            // Point the global auditor at the other valid profile.
            let profiles = s.app.inner.agents.profiles();
            let other = profiles
                .iter()
                .find(|p| p.engine == EngineKind::Claude)
                .map(|p| p.id.clone())
                .unwrap();
            let implementer = other.clone();
            s.app
                .inner
                .agents
                .set_assignments(RoleAssignments {
                    by_role: BTreeMap::from([
                        (Role::Implementer, implementer),
                        (Role::Auditor, other),
                    ]),
                })
                .unwrap();

            // The same omitted-roles request replays to the same run, not a 409.
            let replay = s
                .app
                .launch_flow(s.request(BTreeMap::new(), Some(prepared.clone())))
                .await
                .unwrap();
            assert!(replay.launched, "{:?}", replay.preflight);
            assert_eq!(replay.run.unwrap().run_id, run_id);
            s.cleanup();
        }

        #[tokio::test]
        async fn a_relative_locator_resolves_within_the_project_repository() {
            let s = seeded();
            // A locator relative to the project repository resolves and launches.
            let dry = s
                .app
                .preflight_flow(s.request_with_source("US.md", BTreeMap::new(), None))
                .await
                .unwrap();
            assert!(
                dry.ok,
                "relative locator should resolve: {:?}",
                dry.failures
            );
            let outcome = s
                .app
                .launch_flow(s.request_with_source(
                    "US.md",
                    BTreeMap::new(),
                    Some(dry.resolved_source.clone()),
                ))
                .await
                .unwrap();
            assert!(outcome.launched);

            // An absolute path outside the repository is never read or resolved.
            let s2 = seeded();
            let outside = s2
                .app
                .preflight_flow(s2.request_with_source("/etc/hostname", BTreeMap::new(), None))
                .await
                .unwrap();
            assert!(!outside.ok);
            assert!(outside
                .failures
                .iter()
                .any(|f| f.code == FailureCode::SourceMissing));
            s.cleanup();
            s2.cleanup();
        }

        #[tokio::test]
        async fn a_directory_locator_with_an_in_repo_markdown_resolves() {
            let s = seeded();
            let specdir = s.repo.join("spec");
            std::fs::create_dir_all(&specdir).unwrap();
            std::fs::write(specdir.join("README.md"), "# Dir spec\n\nbody\n").unwrap();
            let dry = s
                .app
                .preflight_flow(s.request_with_source(
                    &specdir.to_string_lossy(),
                    BTreeMap::new(),
                    None,
                ))
                .await
                .unwrap();
            assert!(
                dry.ok,
                "directory should resolve to its file: {:?}",
                dry.failures
            );
            s.cleanup();
        }

        #[cfg(unix)]
        #[tokio::test]
        async fn a_directory_locator_whose_markdown_escapes_the_repo_is_refused() {
            let s = seeded();
            // A real Markdown file outside the repository (in the temp base).
            let outside = s.repo.parent().unwrap().join("outside.md");
            std::fs::write(&outside, "# Outside\n\nleaked\n").unwrap();
            // An in-repo directory whose only Markdown is a symlink to it.
            let specdir = s.repo.join("specs");
            std::fs::create_dir_all(&specdir).unwrap();
            std::os::unix::fs::symlink(&outside, specdir.join("US.md")).unwrap();

            // The directory is inside the repo, but its resolved file escapes it,
            // so the scope applied to the final destination refuses the launch
            // and nothing outside the repository is read.
            let dry = s
                .app
                .preflight_flow(s.request_with_source(
                    &specdir.to_string_lossy(),
                    BTreeMap::new(),
                    None,
                ))
                .await
                .unwrap();
            assert!(!dry.ok);
            assert!(dry
                .failures
                .iter()
                .any(|f| f.code == FailureCode::SourceMissing));
            s.cleanup();
        }

        #[tokio::test]
        async fn a_real_append_failure_then_a_historical_start_is_never_a_replay() {
            let base = std::env::temp_dir().join(format!("a2a-flow-fail-{}", Uuid::new_v4()));
            let dir = base.join("state");
            let repo = base.join("repo");
            std::fs::create_dir_all(&dir).unwrap();
            init_repo(&repo);
            std::fs::write(repo.join("US.md"), "# Spec\n\nInitial.\n").unwrap();

            // A store that fails the launch's single commit append.
            let armed = Arc::new(AtomicBool::new(true));
            let armed_for_store = armed.clone();
            let s = build_over_with_store(&dir, &repo, move |log| {
                Arc::new(FailAppendStore {
                    inner: log,
                    fail: armed_for_store,
                })
            });

            let dry = s
                .app
                .preflight_flow(s.request(BTreeMap::new(), None))
                .await
                .unwrap();
            assert!(dry.ok, "{:?}", dry.failures);
            let prepared = dry.resolved_source.clone();
            let failed = s
                .app
                .launch_flow(s.request(BTreeMap::new(), Some(prepared.clone())))
                .await;
            assert!(
                matches!(failed, Err(FlowError::Persist(_))),
                "the commit append must fail"
            );
            // No Started committed: the intention never became a run.
            assert!(s.app.list_flows().is_empty());

            // Disarm, then a historical plain Start lands at the same sequence
            // the aborted intention expected.
            armed.store(false, Ordering::SeqCst);
            let session = uuid::Uuid::parse_str(&s.app.open_session().session_id).unwrap();
            s.app.submit(session, Command::Start).unwrap();

            // Restart over the same journal and flow store, then reconcile.
            let dir2 = s.dir.clone();
            let repo2 = s.repo.clone();
            drop(s);
            let s2 = build_over(&dir2, &repo2);

            // The dead intention is not listed, and replaying the wizard request
            // never returns it as a committed success.
            assert!(s2
                .app
                .list_flows()
                .iter()
                .all(|f| f.state != FlowState::Idle));
            let replay = s2
                .app
                .launch_flow(s2.request(BTreeMap::new(), Some(prepared.clone())))
                .await
                .unwrap();
            assert!(
                !replay.launched,
                "a dead intention must never replay as success"
            );
            assert!(replay
                .preflight
                .unwrap()
                .failures
                .iter()
                .any(|f| f.code == FailureCode::FlowAlreadyActive));
            s2.cleanup();
        }
    }
}
