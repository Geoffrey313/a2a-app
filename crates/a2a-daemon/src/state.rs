//! Shared daemon state: the service-owned engine, the durable store, the event
//! broadcast channel and the session registry.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use a2a_core::agents::EngineKind;
use a2a_core::event_log::{EventStore, FileEventLog};
use a2a_core::projects::{
    HostPolicy, LaunchIntent, Project, ProjectError, ProjectInput, ProjectPatch, ProjectRegistry,
    ProjectStore, Worktree, WorktreeInput, WorktreeOwner,
};
use a2a_core::spec::{LocalSpecProvider, SpecDocument, SpecError, SpecProvider};
use a2a_core::tickets::Ticket;
use a2a_core::workflow::{Command, CommandError, Engine, Event};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::agents_store::AgentsStore;
use crate::config::DaemonConfig;
use crate::dto::{AttachedSpec, SessionHandshake, StateView, PROTOCOL_VERSION};
use crate::skills_store::SkillsStore;
use crate::templates_store::TemplatesStore;
use crate::tickets_store::{
    StoreError as TicketStoreError, TicketInput, TicketPatch, TicketsStore,
};

const EVENT_CHANNEL_CAPACITY: usize = 256;

/// Stable identity of the single flow the daemon currently manages, surfaced in
/// the state view so a ticket can be attached to the flow and listed back by it.
pub const LOCAL_FLOW_ID: &str = "local";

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

    /// Assemble the shared state from its fully resolved parts.
    fn build(
        engine: Engine,
        store: Arc<dyn EventStore>,
        agents: AgentsStore,
        projects: ProjectRegistry,
        skills: SkillsStore,
        templates: TemplatesStore,
        tickets: TicketsStore,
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
            }),
        }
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
    Ok(AppState::build(
        engine,
        Arc::new(opened.log),
        agents,
        projects,
        skills,
        templates,
        tickets,
    ))
}
