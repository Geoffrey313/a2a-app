//! Durable store for execution sessions.
//!
//! Sessions are persisted as one JSON document under the daemon data directory
//! and written atomically, so they survive a desktop window closing and a
//! daemon restart. The store holds the durable record; reconciliation of a live
//! inventory into it is pure domain logic in `a2a_core::sessions`. Replacing a
//! host's sessions touches only that host's records, so hosts do not interfere.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use a2a_core::sessions::Session;
use serde::{Deserialize, Serialize};

const STORE_FILE: &str = "sessions.json";

/// The persisted sessions document.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionsData {
    #[serde(default)]
    pub sessions: Vec<Session>,
}

/// Why a sessions store operation failed.
#[derive(Debug)]
pub enum StoreError {
    /// The candidate state could not be persisted; memory is unchanged.
    Io(io::Error),
}

/// The sessions registry with durable persistence.
pub struct SessionsStore {
    path: Option<PathBuf>,
    data: Mutex<SessionsData>,
}

impl SessionsStore {
    /// Open the store under `dir`, loading an existing document if present.
    pub fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join(STORE_FILE);
        let data = if path.exists() {
            load(&path)?
        } else {
            SessionsData::default()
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
            data: Mutex::new(SessionsData::default()),
        }
    }

    /// Every stored session across all hosts.
    pub fn all(&self) -> Vec<Session> {
        self.lock().sessions.clone()
    }

    /// The stored sessions for one host.
    pub fn by_host(&self, host_id: &str) -> Vec<Session> {
        self.lock()
            .sessions
            .iter()
            .filter(|s| s.host_id == host_id)
            .cloned()
            .collect()
    }

    /// The session with `id`, or `None`.
    pub fn get(&self, id: &str) -> Option<Session> {
        self.lock().sessions.iter().find(|s| s.id == id).cloned()
    }

    /// Replace all sessions for one host with a reconciled set, leaving other
    /// hosts' sessions untouched. Persisted atomically before the in-memory
    /// commit, so a failed write keeps the previous records.
    pub fn replace_host(&self, host_id: &str, sessions: Vec<Session>) -> Result<(), StoreError> {
        let mut guard = self.lock();
        let mut candidate = guard.clone();
        candidate.sessions.retain(|s| s.host_id != host_id);
        candidate.sessions.extend(sessions);
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(())
    }

    /// Drop every session belonging to a host, used when the host is deleted.
    pub fn drop_host(&self, host_id: &str) -> Result<(), StoreError> {
        self.replace_host(host_id, Vec::new())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SessionsData> {
        self.data.lock().expect("sessions store mutex poisoned")
    }

    fn persist(&self, data: &SessionsData) -> io::Result<()> {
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

fn load(path: &Path) -> io::Result<SessionsData> {
    let bytes = std::fs::read(path)?;
    serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2a_core::sessions::{reconcile, SessionState, TerminalObservation};
    use std::collections::BTreeMap;
    use uuid::Uuid;

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-sessions-store-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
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

    #[test]
    fn sessions_persist_and_survive_reload() {
        let dir = tempdir();
        {
            let store = SessionsStore::open(&dir).unwrap();
            let reconciled = reconcile("h1", 100, &[], &[obs("t1"), obs("t2")]);
            store.replace_host("h1", reconciled).unwrap();
        }
        // A fresh process observes the same durable sessions.
        let reopened = SessionsStore::open(&dir).unwrap();
        let sessions = reopened.by_host("h1");
        assert_eq!(sessions.len(), 2);
        assert!(reopened.get("h1:t1").is_some());
        assert_eq!(reopened.get("h1:t1").unwrap().state, SessionState::Working);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn replacing_one_host_does_not_touch_another() {
        let store = SessionsStore::in_memory();
        store
            .replace_host("h1", reconcile("h1", 1, &[], &[obs("t1")]))
            .unwrap();
        store
            .replace_host("h2", reconcile("h2", 1, &[], &[obs("t9")]))
            .unwrap();
        // Re-reconcile h1 with an empty inventory: h1's session becomes
        // unavailable, h2 is left alone.
        let prior = store.by_host("h1");
        store
            .replace_host("h1", reconcile("h1", 2, &prior, &[]))
            .unwrap();
        assert_eq!(store.by_host("h1")[0].state, SessionState::Unavailable);
        assert_eq!(store.by_host("h2").len(), 1);
        assert_eq!(store.by_host("h2")[0].state, SessionState::Working);
        assert_eq!(store.all().len(), 2);
    }

    #[test]
    fn dropping_a_host_removes_only_its_sessions() {
        let store = SessionsStore::in_memory();
        store
            .replace_host("h1", reconcile("h1", 1, &[], &[obs("t1")]))
            .unwrap();
        store
            .replace_host("h2", reconcile("h2", 1, &[], &[obs("t9")]))
            .unwrap();
        store.drop_host("h1").unwrap();
        assert!(store.by_host("h1").is_empty());
        assert_eq!(store.by_host("h2").len(), 1);
    }

    #[test]
    fn a_failed_write_leaves_the_previous_records_intact() {
        let dir = tempdir();
        let store = SessionsStore::open(&dir).unwrap();
        store
            .replace_host("h1", reconcile("h1", 1, &[], &[obs("t1")]))
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(
            store.replace_host("h1", reconcile("h1", 2, &[], &[obs("t2")])),
            Err(StoreError::Io(_))
        ));
        // The prior records are still served from memory.
        assert_eq!(store.by_host("h1").len(), 1);
        assert_eq!(store.by_host("h1")[0].terminal_address, "t1");
        std::fs::remove_dir_all(&dir).ok();
    }
}
