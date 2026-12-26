//! Shared daemon state: the service-owned engine, the durable store, the event
//! broadcast channel and the session registry.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use a2a_core::agents::EngineKind;
use a2a_core::event_log::{EventStore, FileEventLog};
use a2a_core::spec::{LocalSpecProvider, SpecDocument, SpecError, SpecProvider};
use a2a_core::workflow::{Command, CommandError, Engine, Event};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::agents_store::AgentsStore;
use crate::config::DaemonConfig;
use crate::dto::{AttachedSpec, SessionHandshake, StateView, PROTOCOL_VERSION};

const EVENT_CHANNEL_CAPACITY: usize = 256;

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
}

impl AppState {
    /// Build state around a restored engine and its durable store.
    ///
    /// The agents configuration is kept in memory only; use
    /// [`AppState::new_with_agents`] to attach a persistent agents store.
    pub fn new(engine: Engine, store: Arc<dyn EventStore>) -> Self {
        let available = [EngineKind::Claude, EngineKind::Codex, EngineKind::Qwen]
            .into_iter()
            .collect();
        Self::new_with_agents(engine, store, AgentsStore::in_memory(available))
    }

    /// Build state with an explicit agents store.
    pub fn new_with_agents(
        engine: Engine,
        store: Arc<dyn EventStore>,
        agents: AgentsStore,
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
    Ok(AppState::new_with_agents(
        engine,
        Arc::new(opened.log),
        agents,
    ))
}
