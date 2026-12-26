//! Persistent store for the local ticket tracker.
//!
//! The store owns the tickets, persisted as one JSON document under the daemon
//! data directory and written atomically. A mutation is applied to a candidate
//! copy, validated as a whole dependency graph, persisted, and only then
//! committed in memory under a single lock, so a failed validation or write
//! leaves the previous state intact and concurrent mutations are serialized.
//! Deleting a ticket that another ticket still depends on is refused, so the
//! dependency graph stays consistent.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use a2a_core::tickets::{validate_graph, Ticket, TicketError, TicketState};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const STORE_FILE: &str = "tickets.json";

/// The persisted tickets document.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TicketsData {
    #[serde(default)]
    pub tickets: Vec<Ticket>,
}

/// The fields a caller supplies to create a ticket.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TicketInput {
    pub title: String,
    #[serde(default)]
    pub state: TicketState,
    #[serde(default)]
    pub deps: Vec<String>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub acceptance: String,
}

/// The fields a caller may change on an existing ticket. An absent field is
/// left unchanged. A `run_id` of an empty or blank string detaches the ticket
/// from its flow; any other value attaches it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TicketPatch {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub state: Option<TicketState>,
    #[serde(default)]
    pub deps: Option<Vec<String>>,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub acceptance: Option<String>,
}

/// Why a store operation failed.
#[derive(Debug)]
pub enum StoreError {
    /// No ticket has the requested id.
    UnknownTicket,
    /// The supplied fields or the resulting dependency graph are invalid.
    Invalid(TicketError),
    /// The ticket is still a dependency of another ticket and was not deleted.
    Referenced { by: String },
    /// The `run_id` names a flow the daemon does not serve; the mutation is
    /// refused so a ticket is never attached to a non-existent flow.
    UnknownFlow { flow: String },
    /// The candidate state could not be persisted; memory is unchanged.
    Io(io::Error),
}

/// The ticket tracker with durable persistence.
pub struct TicketsStore {
    // None keeps the store in memory only (used where no data dir is attached).
    path: Option<PathBuf>,
    data: Mutex<TicketsData>,
}

impl TicketsStore {
    /// Open the store under `dir`, loading an existing document if present.
    pub fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join(STORE_FILE);
        let data = if path.exists() {
            load(&path)?
        } else {
            TicketsData::default()
        };
        Ok(Self {
            path: Some(path),
            data: Mutex::new(data),
        })
    }

    /// Build an in-memory store that persists nothing.
    pub fn in_memory() -> Self {
        Self {
            path: None,
            data: Mutex::new(TicketsData::default()),
        }
    }

    /// Every ticket, or only those attached to `run_id` when one is given.
    pub fn list(&self, run_id: Option<&str>) -> Vec<Ticket> {
        let guard = self.lock();
        match run_id {
            Some(flow) => guard
                .tickets
                .iter()
                .filter(|t| t.run_id.as_deref() == Some(flow))
                .cloned()
                .collect(),
            None => guard.tickets.clone(),
        }
    }

    /// The ticket with `id`, or `None`.
    pub fn get(&self, id: &str) -> Option<Ticket> {
        self.lock().tickets.iter().find(|t| t.id == id).cloned()
    }

    /// Create a ticket with a server-assigned id and timestamps.
    pub fn create(&self, input: TicketInput, now: u64) -> Result<Ticket, StoreError> {
        let ticket = Ticket {
            id: Uuid::new_v4().to_string(),
            title: input.title,
            state: input.state,
            deps: input.deps,
            run_id: normalize_run_id(input.run_id),
            acceptance: input.acceptance,
            created_at_ms: now,
            updated_at_ms: now,
        };
        let mut guard = self.lock();
        let mut candidate = guard.clone();
        candidate.tickets.push(ticket.clone());
        validate_graph(&candidate.tickets).map_err(StoreError::Invalid)?;
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(ticket)
    }

    /// Apply a patch to an existing ticket, re-validating the whole graph.
    pub fn update(&self, id: &str, patch: TicketPatch, now: u64) -> Result<Ticket, StoreError> {
        let mut guard = self.lock();
        let mut candidate = guard.clone();
        let slot = candidate
            .tickets
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or(StoreError::UnknownTicket)?;
        if let Some(title) = patch.title {
            slot.title = title;
        }
        if let Some(state) = patch.state {
            slot.state = state;
        }
        if let Some(deps) = patch.deps {
            slot.deps = deps;
        }
        if let Some(acceptance) = patch.acceptance {
            slot.acceptance = acceptance;
        }
        if let Some(run_id) = patch.run_id {
            slot.run_id = normalize_run_id(Some(run_id));
        }
        slot.updated_at_ms = now;
        let updated = slot.clone();
        validate_graph(&candidate.tickets).map_err(StoreError::Invalid)?;
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(updated)
    }

    /// Delete a ticket, refusing while another ticket still depends on it so the
    /// dependency graph is never left with a dangling reference.
    pub fn delete(&self, id: &str) -> Result<(), StoreError> {
        let mut guard = self.lock();
        if !guard.tickets.iter().any(|t| t.id == id) {
            return Err(StoreError::UnknownTicket);
        }
        if let Some(dependent) = guard
            .tickets
            .iter()
            .find(|t| t.id != id && t.deps.iter().any(|d| d == id))
        {
            return Err(StoreError::Referenced {
                by: dependent.id.clone(),
            });
        }
        let mut candidate = guard.clone();
        candidate.tickets.retain(|t| t.id != id);
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TicketsData> {
        self.data.lock().expect("tickets store mutex poisoned")
    }

    /// Write the candidate document atomically, or do nothing for an in-memory
    /// store. A temporary file is renamed over the target so a partial write is
    /// never observed.
    fn persist(&self, data: &TicketsData) -> io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let bytes = serde_json::to_vec_pretty(data)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, path)
    }
}

/// Canonicalise a supplied flow id: trim surrounding whitespace and treat an
/// empty or blank value as "detached". Storing the trimmed form keeps the id
/// identical to the one the daemon validates and lists by, so a padded value
/// can never be persisted in a shape the exact-match filter cannot find.
fn normalize_run_id(run_id: Option<String>) -> Option<String> {
    run_id
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty())
}

/// Load and validate a stored document, rejecting an inconsistent graph on
/// reload so tampered or truncated data fails startup rather than being served.
fn load(path: &Path) -> io::Result<TicketsData> {
    let bytes = std::fs::read(path)?;
    let data: TicketsData = serde_json::from_slice(&bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    validate_graph(&data.tickets).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(title: &str, deps: &[&str]) -> TicketInput {
        TicketInput {
            title: title.to_string(),
            state: TicketState::Todo,
            deps: deps.iter().map(|d| d.to_string()).collect(),
            run_id: None,
            acceptance: String::new(),
        }
    }

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-tickets-store-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn create_then_list_assigns_an_id_and_timestamps() {
        let store = TicketsStore::in_memory();
        let t = store.create(input("first", &[]), 100).unwrap();
        assert!(!t.id.is_empty());
        assert_eq!(t.created_at_ms, 100);
        assert_eq!(t.updated_at_ms, 100);
        assert_eq!(store.list(None).len(), 1);
    }

    #[test]
    fn a_state_change_is_applied_and_touches_updated_at() {
        let store = TicketsStore::in_memory();
        let t = store.create(input("t", &[]), 1).unwrap();
        let patch = TicketPatch {
            state: Some(TicketState::InProgress),
            ..Default::default()
        };
        let updated = store.update(&t.id, patch, 2).unwrap();
        assert_eq!(updated.state, TicketState::InProgress);
        assert_eq!(updated.updated_at_ms, 2);
        assert_eq!(updated.created_at_ms, 1);
    }

    #[test]
    fn a_dependency_is_stored_and_exposed() {
        let store = TicketsStore::in_memory();
        let a = store.create(input("a", &[]), 1).unwrap();
        let b = store
            .create(
                TicketInput {
                    deps: vec![a.id.clone()],
                    ..input("b", &[])
                },
                1,
            )
            .unwrap();
        assert_eq!(store.get(&b.id).unwrap().deps, vec![a.id]);
    }

    #[test]
    fn an_unknown_dependency_is_refused_and_nothing_is_stored() {
        let store = TicketsStore::in_memory();
        assert!(matches!(
            store.create(input("a", &["ghost"]), 1),
            Err(StoreError::Invalid(TicketError::UnknownDependency { .. }))
        ));
        assert!(store.list(None).is_empty());
    }

    #[test]
    fn a_cyclic_update_is_refused_and_dependencies_are_preserved() {
        let store = TicketsStore::in_memory();
        let a = store.create(input("a", &[]), 1).unwrap();
        let b = store
            .create(
                TicketInput {
                    deps: vec![a.id.clone()],
                    ..input("b", &[])
                },
                1,
            )
            .unwrap();
        // Making a depend on b closes the cycle a -> b -> a: refused.
        let patch = TicketPatch {
            deps: Some(vec![b.id.clone()]),
            ..Default::default()
        };
        assert!(matches!(
            store.update(&a.id, patch, 2),
            Err(StoreError::Invalid(TicketError::DependencyCycle { .. }))
        ));
        // The rejected mutation left the graph untouched.
        assert!(store.get(&a.id).unwrap().deps.is_empty());
        assert_eq!(store.get(&b.id).unwrap().deps, vec![a.id]);
    }

    #[test]
    fn deleting_a_referenced_ticket_is_refused() {
        let store = TicketsStore::in_memory();
        let a = store.create(input("a", &[]), 1).unwrap();
        store
            .create(
                TicketInput {
                    deps: vec![a.id.clone()],
                    ..input("b", &[])
                },
                1,
            )
            .unwrap();
        assert!(matches!(
            store.delete(&a.id),
            Err(StoreError::Referenced { .. })
        ));
        assert!(store.get(&a.id).is_some());
    }

    #[test]
    fn deleting_an_unreferenced_ticket_succeeds() {
        let store = TicketsStore::in_memory();
        let a = store.create(input("a", &[]), 1).unwrap();
        store.delete(&a.id).unwrap();
        assert!(store.get(&a.id).is_none());
    }

    #[test]
    fn unknown_id_operations_are_reported() {
        let store = TicketsStore::in_memory();
        assert!(matches!(
            store.update("ghost", TicketPatch::default(), 1),
            Err(StoreError::UnknownTicket)
        ));
        assert!(matches!(
            store.delete("ghost"),
            Err(StoreError::UnknownTicket)
        ));
    }

    #[test]
    fn list_filters_by_flow_and_a_blank_run_id_detaches() {
        let store = TicketsStore::in_memory();
        store
            .create(
                TicketInput {
                    run_id: Some("local".to_string()),
                    ..input("attached", &[])
                },
                1,
            )
            .unwrap();
        let other = store.create(input("loose", &[]), 1).unwrap();
        assert_eq!(store.list(Some("local")).len(), 1);
        assert_eq!(store.list(Some("other")).len(), 0);
        assert_eq!(store.list(None).len(), 2);
        // Attaching then detaching through an empty run_id.
        let attached = store
            .update(
                &other.id,
                TicketPatch {
                    run_id: Some("local".to_string()),
                    ..Default::default()
                },
                2,
            )
            .unwrap();
        assert_eq!(attached.run_id.as_deref(), Some("local"));
        let detached = store
            .update(
                &other.id,
                TicketPatch {
                    run_id: Some("  ".to_string()),
                    ..Default::default()
                },
                3,
            )
            .unwrap();
        assert_eq!(detached.run_id, None);
    }

    #[test]
    fn tickets_persist_and_reload_and_keep_the_graph() {
        let dir = tempdir();
        let (a_id, b_id) = {
            let store = TicketsStore::open(&dir).unwrap();
            let a = store
                .create(
                    TicketInput {
                        run_id: Some("local".to_string()),
                        ..input("a", &[])
                    },
                    1,
                )
                .unwrap();
            let b = store
                .create(
                    TicketInput {
                        deps: vec![a.id.clone()],
                        run_id: Some("local".to_string()),
                        ..input("b", &[])
                    },
                    1,
                )
                .unwrap();
            (a.id, b.id)
        };
        let reopened = TicketsStore::open(&dir).unwrap();
        // The ticket is retrieved from its flow after a reload.
        let by_flow = reopened.list(Some("local"));
        assert_eq!(by_flow.len(), 2);
        assert_eq!(reopened.get(&b_id).unwrap().deps, vec![a_id]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_failed_write_leaves_the_previous_state_intact() {
        let dir = tempdir();
        let store = TicketsStore::open(&dir).unwrap();
        store.create(input("kept", &[]), 1).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(
            store.create(input("lost", &[]), 1),
            Err(StoreError::Io(_))
        ));
        let tickets = store.list(None);
        assert_eq!(tickets.len(), 1);
        assert_eq!(tickets[0].title, "kept");
    }

    #[test]
    fn a_cyclic_stored_document_is_refused_on_load() {
        let dir = tempdir();
        let path = dir.join(STORE_FILE);
        std::fs::write(
            &path,
            br##"{"tickets":[{"id":"a","title":"a","state":"todo","deps":["b"],"acceptance":"","created_at_ms":0,"updated_at_ms":0},{"id":"b","title":"b","state":"todo","deps":["a"],"acceptance":"","created_at_ms":0,"updated_at_ms":0}]}"##,
        )
        .unwrap();
        assert!(TicketsStore::open(&dir).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
