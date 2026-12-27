//! Durable store for the execution host registry.
//!
//! The store owns the hosts, persisted as one JSON document under the daemon
//! data directory and written atomically. A mutation is applied to a candidate
//! copy, persisted, and only then committed in memory under a single lock, so a
//! failed write leaves the previous state intact and concurrent mutations are
//! serialized. The last observed availability is persisted with each host so a
//! reload shows the last known state rather than a blank one.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use a2a_core::hosts::{Host, HostError, HostHealth, HostInput, HostPatch};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const STORE_FILE: &str = "hosts.json";

/// The persisted hosts document.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HostsData {
    #[serde(default)]
    pub hosts: Vec<Host>,
}

/// Why a host store operation failed.
#[derive(Debug)]
pub enum StoreError {
    /// No host has the requested id.
    UnknownHost,
    /// The supplied host fields are invalid.
    Invalid(HostError),
    /// The candidate state could not be persisted; memory is unchanged.
    Io(io::Error),
}

/// The host registry with durable persistence.
pub struct HostsStore {
    path: Option<PathBuf>,
    data: Mutex<HostsData>,
}

impl HostsStore {
    /// Open the store under `dir`, loading an existing document if present.
    pub fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join(STORE_FILE);
        let data = if path.exists() {
            load(&path)?
        } else {
            HostsData::default()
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
            data: Mutex::new(HostsData::default()),
        }
    }

    /// A snapshot of every stored host.
    pub fn hosts(&self) -> Vec<Host> {
        self.lock().hosts.clone()
    }

    /// The host with `id`, or `None`.
    pub fn get(&self, id: &str) -> Option<Host> {
        self.lock().hosts.iter().find(|h| h.id == id).cloned()
    }

    /// Create a host with a server-assigned id, health unknown.
    pub fn create(&self, input: HostInput) -> Result<Host, StoreError> {
        let host = Host::from_input(Uuid::new_v4().to_string(), input);
        host.validate().map_err(StoreError::Invalid)?;
        let mut guard = self.lock();
        let mut candidate = guard.clone();
        candidate.hosts.push(host.clone());
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(host)
    }

    /// Apply a partial update to a host's configuration, keeping its id and last
    /// observation. Omitted fields are unchanged.
    pub fn update(&self, id: &str, patch: HostPatch) -> Result<Host, StoreError> {
        let mut guard = self.lock();
        let mut candidate = guard.clone();
        let slot = candidate
            .hosts
            .iter_mut()
            .find(|h| h.id == id)
            .ok_or(StoreError::UnknownHost)?;
        slot.apply_patch(patch);
        slot.validate().map_err(StoreError::Invalid)?;
        let updated = slot.clone();
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(updated)
    }

    /// Delete a host by id.
    pub fn delete(&self, id: &str) -> Result<(), StoreError> {
        let mut guard = self.lock();
        let mut candidate = guard.clone();
        let before = candidate.hosts.len();
        candidate.hosts.retain(|h| h.id != id);
        if candidate.hosts.len() == before {
            return Err(StoreError::UnknownHost);
        }
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(())
    }

    /// Record a successful session inventory on a host: its health, reported
    /// version, and the time, which advances both the health-check time and the
    /// capacity-freshness time because an inventory observes both. Other fields
    /// are untouched.
    pub fn record_observation(
        &self,
        id: &str,
        health: HostHealth,
        version: Option<String>,
        observed_at_ms: u64,
    ) -> Result<Host, StoreError> {
        let mut guard = self.lock();
        let mut candidate = guard.clone();
        let slot = candidate
            .hosts
            .iter_mut()
            .find(|h| h.id == id)
            .ok_or(StoreError::UnknownHost)?;
        slot.health = health;
        slot.health_checked_at_ms = Some(observed_at_ms);
        slot.observed_at_ms = Some(observed_at_ms);
        if version.is_some() {
            slot.executor_version = version;
        }
        let updated = slot.clone();
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(updated)
    }

    /// Record an independent health probe (a manual test) on a host: its health,
    /// reported version and the probe time. The capacity-freshness time
    /// (`observed_at_ms`) is deliberately left untouched, even when the probe
    /// succeeds, so a manual test never makes retained sessions and capacity read
    /// as freshly inventoried.
    pub fn record_probe(
        &self,
        id: &str,
        health: HostHealth,
        version: Option<String>,
        checked_at_ms: u64,
    ) -> Result<Host, StoreError> {
        let mut guard = self.lock();
        let mut candidate = guard.clone();
        let slot = candidate
            .hosts
            .iter_mut()
            .find(|h| h.id == id)
            .ok_or(StoreError::UnknownHost)?;
        slot.health = health;
        slot.health_checked_at_ms = Some(checked_at_ms);
        if version.is_some() {
            slot.executor_version = version;
        }
        let updated = slot.clone();
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(updated)
    }

    /// Update a host's health without touching its observation timestamp. Used
    /// when a refresh fails: the host is shown unreachable, but the last
    /// successful observation time, which drives freshness and the displayed
    /// time, is preserved so retained capacity reads as last known.
    pub fn mark_health(&self, id: &str, health: HostHealth) -> Result<Host, StoreError> {
        let mut guard = self.lock();
        let mut candidate = guard.clone();
        let slot = candidate
            .hosts
            .iter_mut()
            .find(|h| h.id == id)
            .ok_or(StoreError::UnknownHost)?;
        slot.health = health;
        let updated = slot.clone();
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(updated)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HostsData> {
        self.data.lock().expect("hosts store mutex poisoned")
    }

    fn persist(&self, data: &HostsData) -> io::Result<()> {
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

/// Load and validate a stored document, rejecting inconsistent data on reload.
fn load(path: &Path) -> io::Result<HostsData> {
    let bytes = std::fs::read(path)?;
    let data: HostsData = serde_json::from_slice(&bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    for host in &data.hosts {
        host.validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2a_core::hosts::{Executor, HostKind};

    fn input(name: &str) -> HostInput {
        HostInput {
            name: name.to_string(),
            kind: HostKind::Local,
            executor: Executor::Herdr,
            address: "This device".to_string(),
            os: Some("Linux".to_string()),
            worktrees_root: "/ws/wt".to_string(),
            concurrency_limit: 4,
            a2a_scope: Some("A2A-US-011".to_string()),
        }
    }

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-hosts-store-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn create_assigns_an_id_and_starts_unknown() {
        let store = HostsStore::in_memory();
        let created = store.create(input("Local")).unwrap();
        assert!(!created.id.is_empty());
        assert_eq!(created.health, HostHealth::Unknown);
        assert_eq!(store.hosts().len(), 1);
    }

    #[test]
    fn an_invalid_host_is_rejected_and_not_stored() {
        let store = HostsStore::in_memory();
        let mut bad = input("Local");
        bad.concurrency_limit = 0;
        assert!(matches!(
            store.create(bad),
            Err(StoreError::Invalid(HostError::InvalidCapacity))
        ));
        assert!(store.hosts().is_empty());
    }

    #[test]
    fn observation_persists_and_survives_reload() {
        let dir = tempdir();
        let id = {
            let store = HostsStore::open(&dir).unwrap();
            let h = store.create(input("Local")).unwrap();
            store
                .record_observation(
                    &h.id,
                    HostHealth::Connected,
                    Some("0.1.23".to_string()),
                    123,
                )
                .unwrap();
            h.id
        };
        let reopened = HostsStore::open(&dir).unwrap();
        let got = reopened.get(&id).unwrap();
        assert_eq!(got.health, HostHealth::Connected);
        assert_eq!(got.executor_version.as_deref(), Some("0.1.23"));
        assert_eq!(got.observed_at_ms, Some(123));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_partial_update_changes_only_named_fields_and_keeps_the_observation() {
        let store = HostsStore::in_memory();
        let h = store.create(input("Local")).unwrap();
        store
            .record_observation(&h.id, HostHealth::Connected, Some("0.1.23".to_string()), 9)
            .unwrap();
        // A name-and-capacity patch leaves the other fields and the observation.
        let updated = store
            .update(
                &h.id,
                HostPatch {
                    name: Some("Renamed".to_string()),
                    concurrency_limit: Some(8),
                    ..HostPatch::default()
                },
            )
            .unwrap();
        assert_eq!(updated.name, "Renamed");
        assert_eq!(updated.concurrency_limit, 8);
        assert_eq!(updated.executor, Executor::Herdr);
        assert_eq!(updated.a2a_scope.as_deref(), Some("A2A-US-011"));
        assert_eq!(updated.health, HostHealth::Connected);
        assert_eq!(updated.observed_at_ms, Some(9));
    }

    #[test]
    fn mark_health_preserves_the_last_observation_time() {
        let store = HostsStore::in_memory();
        let h = store.create(input("Local")).unwrap();
        store
            .record_observation(&h.id, HostHealth::Connected, Some("0.1.23".to_string()), 9)
            .unwrap();
        // A failed refresh marks the host unreachable but keeps the last
        // successful observation time, so retained capacity reads as last known.
        let marked = store.mark_health(&h.id, HostHealth::Unreachable).unwrap();
        assert_eq!(marked.health, HostHealth::Unreachable);
        assert_eq!(marked.observed_at_ms, Some(9));
        assert_eq!(marked.executor_version.as_deref(), Some("0.1.23"));
    }

    #[test]
    fn record_probe_updates_health_but_keeps_the_capacity_time() {
        let store = HostsStore::in_memory();
        let h = store.create(input("Local")).unwrap();
        // A successful inventory sets both the health-check and capacity times.
        store
            .record_observation(&h.id, HostHealth::Connected, Some("0.1.23".to_string()), 10)
            .unwrap();
        // A later manual probe records health and its own time at 20, but must
        // leave the capacity-freshness time at 10, even though it succeeded.
        let probed = store
            .record_probe(&h.id, HostHealth::Connected, Some("0.1.24".to_string()), 20)
            .unwrap();
        assert_eq!(probed.health, HostHealth::Connected);
        assert_eq!(probed.health_checked_at_ms, Some(20));
        assert_eq!(probed.observed_at_ms, Some(10));
        assert_eq!(probed.executor_version.as_deref(), Some("0.1.24"));
    }

    #[test]
    fn delete_removes_and_unknown_ids_are_reported() {
        let store = HostsStore::in_memory();
        let h = store.create(input("Local")).unwrap();
        store.delete(&h.id).unwrap();
        assert!(store.hosts().is_empty());
        assert!(matches!(
            store.delete("ghost"),
            Err(StoreError::UnknownHost)
        ));
        assert!(matches!(
            store.record_observation("ghost", HostHealth::Connected, None, 1),
            Err(StoreError::UnknownHost)
        ));
    }

    #[test]
    fn a_failed_write_leaves_the_previous_state_intact() {
        let dir = tempdir();
        let store = HostsStore::open(&dir).unwrap();
        store.create(input("kept")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(
            store.create(input("lost")),
            Err(StoreError::Io(_))
        ));
        let hosts = store.hosts();
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].name, "kept");
    }
}
