//! Shared daemon state: the service-owned engine, the durable store, the event
//! broadcast channel and the session registry.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use a2a_core::agents::EngineKind;
use a2a_core::event_log::{EventStore, FileEventLog};
use a2a_core::workflow::{Command, CommandError, Engine, Event};
use tokio::sync::broadcast;
use uuid::Uuid;

use crate::agents_store::AgentsStore;
use crate::config::DaemonConfig;
use crate::dto::{SessionHandshake, StateView, PROTOCOL_VERSION};
use crate::skills_store::SkillsStore;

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
    skills: SkillsStore,
}

impl AppState {
    /// Build state around a restored engine and its durable store.
    ///
    /// The agents and skills stores are kept in memory only; use
    /// [`AppState::new_with_stores`] to attach persistent stores.
    pub fn new(engine: Engine, store: Arc<dyn EventStore>) -> Self {
        let available = [EngineKind::Claude, EngineKind::Codex, EngineKind::Qwen]
            .into_iter()
            .collect();
        Self::new_with_stores(
            engine,
            store,
            AgentsStore::in_memory(available),
            SkillsStore::in_memory(),
        )
    }

    /// Build state with an explicit agents store and an in-memory skills store.
    pub fn new_with_agents(
        engine: Engine,
        store: Arc<dyn EventStore>,
        agents: AgentsStore,
    ) -> Self {
        Self::new_with_stores(engine, store, agents, SkillsStore::in_memory())
    }

    /// Build state with explicit agents and skills stores.
    pub fn new_with_stores(
        engine: Engine,
        store: Arc<dyn EventStore>,
        agents: AgentsStore,
        skills: SkillsStore,
    ) -> Self {
        let (events_tx, _) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            inner: Arc::new(Inner {
                engine: Mutex::new(engine),
                store,
                events_tx,
                sessions: Mutex::new(HashMap::new()),
                agents,
                skills,
            }),
        }
    }

    /// The editable engine profiles and role assignments.
    pub fn agents(&self) -> &AgentsStore {
        &self.inner.agents
    }

    /// The skills catalog and role bindings.
    pub fn skills(&self) -> &SkillsStore {
        &self.inner.skills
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
    let skills = SkillsStore::open(&config.data_dir)?;
    Ok(AppState::new_with_stores(
        engine,
        Arc::new(opened.log),
        agents,
        skills,
    ))
}
