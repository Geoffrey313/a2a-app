//! Shared daemon state: the service-owned engine, the durable store, the event
//! broadcast channel and the session registry.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use a2a_core::agents::EngineKind;
use a2a_core::event_log::{EventStore, FileEventLog};
use a2a_core::hosts::{
    health_from_probe, is_stale, Executor, Host, HostHealth, HostInput, HostKind, HostPatch,
    ProbeOutcome,
};
use a2a_core::projects::{
    HostPolicy, LaunchIntent, Project, ProjectError, ProjectInput, ProjectPatch, ProjectRegistry,
    ProjectStore, Worktree, WorktreeInput, WorktreeOwner,
};
use a2a_core::sessions::{
    in_scope, reconcile, redact_secrets, session_in_scope, used_slots, Session as ExecSession,
};
use a2a_core::spec::{LocalSpecProvider, SpecDocument, SpecError, SpecProvider};
use a2a_core::tickets::Ticket;
use a2a_core::workflow::{Command, CommandError, Engine, Event};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::agents_store::AgentsStore;
use crate::config::DaemonConfig;
use crate::dto::{
    AttachedSpec, HostView, SessionHandshake, SessionLogView, StateView, PROTOCOL_VERSION,
};
use crate::herdr::{
    executor_installed, HerdrControl, HerdrError, OfflineHerdr, SocketHerdrControl,
};
use crate::hosts_store::{self, HostsStore};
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
            }),
        }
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
        let host = self.inner.hosts.get(id).ok_or(ExecError::UnknownHost)?;
        // Only a local Herdr host has a session inventory transport here.
        if !(host.kind == HostKind::Local && host.executor == Executor::Herdr) {
            return Ok(self.in_scope_sessions(&host));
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
                return Ok(self.in_scope_sessions(&host));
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
        Ok(reconciled)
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

/// Open the journal under the configured data directory, replay it and build
/// the shared state. A journal that cannot be restored to a consistent history
/// fails startup rather than resuming on corrupt data.
pub fn startup(config: &DaemonConfig) -> io::Result<AppState> {
    let opened = FileEventLog::open(&config.data_dir)?;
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
    Ok(AppState::build_full(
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
    ))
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
}
