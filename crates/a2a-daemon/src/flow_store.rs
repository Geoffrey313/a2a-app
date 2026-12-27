//! Durable store for launched-flow manifests.
//!
//! Each launch persists one record: the normalized manifest, the run id, the
//! idempotency key and the sequence of the `Started` event that commits it.
//! Whether a record actually launched is not read from its `status`; it is
//! derived by the service from the journal, by matching the `Started` at the
//! recorded sequence against the run id. The `status` only records how far the
//! write got, so a finalize that never ran does not change the outcome.
//!
//! Records are written atomically through a candidate copy, like the other
//! stores, so a failed write leaves memory and disk consistent.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use a2a_core::flow_launch::LaunchManifest;
use serde::{Deserialize, Serialize};

const STORE_FILE: &str = "flows.json";

/// How far a launch write progressed. The launched outcome is derived from the
/// journal, not from this value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowStatus {
    /// The manifest is written but its `Started` append is not confirmed.
    Pending,
    /// The append committed and the record was finalized.
    Launched,
    /// Reconciliation found no committing event; the launch never happened.
    Aborted,
}

/// One persisted launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowRecord {
    pub run_id: String,
    pub key: String,
    pub launch_seq: u64,
    pub manifest: LaunchManifest,
    pub status: FlowStatus,
    pub created_at_ms: u64,
}

/// The persisted flows document.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FlowsData {
    #[serde(default)]
    pub runs: Vec<FlowRecord>,
}

/// Why a flow store operation failed.
#[derive(Debug)]
pub enum StoreError {
    /// No run has the requested id.
    UnknownRun,
    /// The candidate state could not be persisted; memory is unchanged.
    Io(io::Error),
}

/// The launched-flow registry with durable persistence.
pub struct FlowStore {
    path: Option<PathBuf>,
    data: Mutex<FlowsData>,
}

impl FlowStore {
    /// Open the store under `dir`, loading an existing document if present.
    pub fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join(STORE_FILE);
        let data = if path.exists() {
            load(&path)?
        } else {
            FlowsData::default()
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
            data: Mutex::new(FlowsData::default()),
        }
    }

    /// A snapshot of every stored run.
    pub fn runs(&self) -> Vec<FlowRecord> {
        self.lock().runs.clone()
    }

    /// Every run with the given idempotency key, in insertion order. A key can
    /// have several records when an earlier attempt failed before a later one
    /// committed, so callers pick the committed record rather than the first.
    pub fn records_for_key(&self, key: &str) -> Vec<FlowRecord> {
        self.lock()
            .runs
            .iter()
            .filter(|r| r.key == key)
            .cloned()
            .collect()
    }

    /// The run with the given id, if any.
    pub fn get(&self, run_id: &str) -> Option<FlowRecord> {
        self.lock()
            .runs
            .iter()
            .find(|r| r.run_id == run_id)
            .cloned()
    }

    /// Insert a pending record for a launch about to commit.
    pub fn put_pending(&self, record: FlowRecord) -> Result<(), StoreError> {
        let mut data = self.lock();
        let mut candidate = data.clone();
        candidate.runs.retain(|r| r.run_id != record.run_id);
        candidate.runs.push(record);
        self.persist(&candidate).map_err(StoreError::Io)?;
        *data = candidate;
        Ok(())
    }

    /// Set a record's status, after the append committed or reconciliation ran.
    pub fn set_status(&self, run_id: &str, status: FlowStatus) -> Result<(), StoreError> {
        let mut data = self.lock();
        let mut candidate = data.clone();
        let record = candidate
            .runs
            .iter_mut()
            .find(|r| r.run_id == run_id)
            .ok_or(StoreError::UnknownRun)?;
        record.status = status;
        self.persist(&candidate).map_err(StoreError::Io)?;
        *data = candidate;
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FlowsData> {
        self.data.lock().expect("flow store mutex poisoned")
    }

    fn persist(&self, data: &FlowsData) -> io::Result<()> {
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

/// Load a stored document, rejecting malformed data on reload.
fn load(path: &Path) -> io::Result<FlowsData> {
    let bytes = std::fs::read(path)?;
    serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2a_core::flow_launch::{Decomposition, ResolvedSource, ReviewMode};
    use std::collections::BTreeMap;
    use uuid::Uuid;

    fn record(run_id: &str, key: &str, seq: u64) -> FlowRecord {
        FlowRecord {
            run_id: run_id.to_string(),
            key: key.to_string(),
            launch_seq: seq,
            manifest: LaunchManifest {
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
                roles: BTreeMap::new(),
                requested_roles: BTreeMap::new(),
                tracker: None,
                writeback: true,
            },
            status: FlowStatus::Pending,
            created_at_ms: 1,
        }
    }

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-flow-store-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn pending_then_launched_round_trips_on_reload() {
        let dir = tempdir();
        let store = FlowStore::open(&dir).unwrap();
        store.put_pending(record("r1", "k1", 1)).unwrap();
        store.set_status("r1", FlowStatus::Launched).unwrap();
        let reopened = FlowStore::open(&dir).unwrap();
        let got = reopened.get("r1").unwrap();
        assert_eq!(got.status, FlowStatus::Launched);
        assert_eq!(got.launch_seq, 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn records_for_key_returns_every_record_in_order() {
        let store = FlowStore::in_memory();
        store.put_pending(record("r1", "k1", 1)).unwrap();
        store.put_pending(record("r2", "k1", 2)).unwrap();
        store.put_pending(record("r3", "k2", 3)).unwrap();
        let k1 = store.records_for_key("k1");
        assert_eq!(
            k1.iter().map(|r| r.run_id.as_str()).collect::<Vec<_>>(),
            vec!["r1", "r2"]
        );
        assert!(store.records_for_key("nope").is_empty());
    }

    #[test]
    fn set_status_on_unknown_run_is_refused() {
        let store = FlowStore::in_memory();
        assert!(matches!(
            store.set_status("ghost", FlowStatus::Launched),
            Err(StoreError::UnknownRun)
        ));
    }
}
