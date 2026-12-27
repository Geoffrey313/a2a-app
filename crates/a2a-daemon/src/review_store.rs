//! Durable store for the review subsystem, held in the application's own data
//! directory. It never writes into a harness run: it records which canonical
//! run each application flow is attached to, and a trace of each concluded run.
//!
//! The conclusion trace records the canonical writeback result the harness
//! produced (verified with its Outline revision, or explicitly skipped). It
//! does not stand in for the writeback and never claims a publication the run
//! did not make. Records are written atomically through a candidate copy and
//! re-read on reload, like the other stores.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

const ATTACHMENTS_FILE: &str = "attachments.json";
const CONCLUSIONS_FILE: &str = "conclusions.json";

/// A verified binding of an application flow to a canonical harness run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub app_run_id: String,
    pub run_directory: String,
    pub outline_document_id: String,
    pub attached_at_ms: u64,
}

/// The writeback outcome recorded in a conclusion trace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum TraceOutcome {
    /// The harness verified the writeback to the authorized target.
    Verified { outline_revision: Option<u32> },
    /// The pinned policy disabled writeback and the run recorded the skip.
    Skipped,
}

/// A trace of a concluded run. It mirrors the canonical result; it is not the
/// writeback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConclusionRecord {
    pub app_run_id: String,
    pub run_directory: String,
    pub approved_commit: String,
    pub approval_report_ref: String,
    pub approval_report_sha256: String,
    pub requirements_sha256: String,
    pub plan_revision: u32,
    pub plan_sha256: String,
    pub outline_target: String,
    pub outcome: TraceOutcome,
    pub concluded_at_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct AttachmentsData {
    #[serde(default)]
    attachments: Vec<Attachment>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ConclusionsData {
    #[serde(default)]
    conclusions: Vec<ConclusionRecord>,
}

/// Why a review store operation failed.
#[derive(Debug)]
pub enum StoreError {
    /// A candidate state could not be persisted; memory is unchanged.
    Io(io::Error),
}

/// The review subsystem's durable store.
pub struct ReviewStore {
    attachments_path: Option<PathBuf>,
    conclusions_path: Option<PathBuf>,
    attachments: Mutex<AttachmentsData>,
    conclusions: Mutex<ConclusionsData>,
}

impl ReviewStore {
    /// Open the store under `dir`, loading existing documents if present.
    pub fn open(dir: &Path) -> io::Result<Self> {
        let attachments_path = dir.join(ATTACHMENTS_FILE);
        let conclusions_path = dir.join(CONCLUSIONS_FILE);
        let attachments = if attachments_path.exists() {
            load(&attachments_path)?
        } else {
            AttachmentsData::default()
        };
        let conclusions = if conclusions_path.exists() {
            load(&conclusions_path)?
        } else {
            ConclusionsData::default()
        };
        Ok(Self {
            attachments_path: Some(attachments_path),
            conclusions_path: Some(conclusions_path),
            attachments: Mutex::new(attachments),
            conclusions: Mutex::new(conclusions),
        })
    }

    /// Build an in-memory store that persists nothing.
    pub fn in_memory() -> Self {
        Self {
            attachments_path: None,
            conclusions_path: None,
            attachments: Mutex::new(AttachmentsData::default()),
            conclusions: Mutex::new(ConclusionsData::default()),
        }
    }

    /// The attachment for an application flow, if any.
    pub fn attachment(&self, app_run_id: &str) -> Option<Attachment> {
        self.attachments
            .lock()
            .expect("attachments mutex poisoned")
            .attachments
            .iter()
            .find(|a| a.app_run_id == app_run_id)
            .cloned()
    }

    /// Record or replace an attachment.
    pub fn put_attachment(&self, attachment: Attachment) -> Result<(), StoreError> {
        let mut data = self.attachments.lock().expect("attachments mutex poisoned");
        let mut candidate = data.clone();
        candidate
            .attachments
            .retain(|a| a.app_run_id != attachment.app_run_id);
        candidate.attachments.push(attachment);
        persist(&self.attachments_path, &candidate).map_err(StoreError::Io)?;
        *data = candidate;
        Ok(())
    }

    /// The conclusion trace for an application flow, if any.
    pub fn conclusion(&self, app_run_id: &str) -> Option<ConclusionRecord> {
        self.conclusions
            .lock()
            .expect("conclusions mutex poisoned")
            .conclusions
            .iter()
            .find(|c| c.app_run_id == app_run_id)
            .cloned()
    }

    /// Record a conclusion trace. Idempotent for the same flow and approved
    /// commit: a repeat returns the stored record and writes nothing, so a
    /// retry never produces a second effect. A different commit replaces it.
    pub fn put_conclusion(&self, record: ConclusionRecord) -> Result<ConclusionRecord, StoreError> {
        let mut data = self.conclusions.lock().expect("conclusions mutex poisoned");
        if let Some(existing) = data.conclusions.iter().find(|c| {
            c.app_run_id == record.app_run_id && c.approved_commit == record.approved_commit
        }) {
            return Ok(existing.clone());
        }
        let mut candidate = data.clone();
        candidate
            .conclusions
            .retain(|c| c.app_run_id != record.app_run_id);
        candidate.conclusions.push(record.clone());
        persist(&self.conclusions_path, &candidate).map_err(StoreError::Io)?;
        *data = candidate;
        Ok(record)
    }
}

fn load<T: for<'de> Deserialize<'de>>(path: &Path) -> io::Result<T> {
    let bytes = std::fs::read(path)?;
    serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn persist<T: Serialize>(path: &Option<PathBuf>, data: &T) -> io::Result<()> {
    let Some(path) = path else {
        return Ok(());
    };
    let bytes = serde_json::to_vec_pretty(data)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &bytes)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-review-store-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn attachment(id: &str) -> Attachment {
        Attachment {
            app_run_id: id.to_string(),
            run_directory: "/runs/x".to_string(),
            outline_document_id: "doc-1".to_string(),
            attached_at_ms: 1,
        }
    }

    fn record(id: &str, commit: &str) -> ConclusionRecord {
        ConclusionRecord {
            app_run_id: id.to_string(),
            run_directory: "/runs/x".to_string(),
            approved_commit: commit.to_string(),
            approval_report_ref: "audits/code-i1.md".to_string(),
            approval_report_sha256: "deadbeef".to_string(),
            requirements_sha256: "req".to_string(),
            plan_revision: 5,
            plan_sha256: "plan".to_string(),
            outline_target: "doc-1".to_string(),
            outcome: TraceOutcome::Verified {
                outline_revision: Some(8),
            },
            concluded_at_ms: 2,
        }
    }

    #[test]
    fn attachment_round_trips_on_reload() {
        let dir = tempdir();
        let store = ReviewStore::open(&dir).unwrap();
        store.put_attachment(attachment("app-1")).unwrap();
        let reopened = ReviewStore::open(&dir).unwrap();
        assert_eq!(
            reopened.attachment("app-1").unwrap().outline_document_id,
            "doc-1"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn conclusion_trace_round_trips_and_re_reads() {
        let dir = tempdir();
        let store = ReviewStore::open(&dir).unwrap();
        store.put_conclusion(record("app-1", "c0ffee")).unwrap();
        let reopened = ReviewStore::open(&dir).unwrap();
        let got = reopened.conclusion("app-1").unwrap();
        assert_eq!(got.approved_commit, "c0ffee");
        assert_eq!(
            got.outcome,
            TraceOutcome::Verified {
                outline_revision: Some(8)
            }
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn repeating_a_conclusion_for_the_same_commit_is_idempotent() {
        let dir = tempdir();
        let store = ReviewStore::open(&dir).unwrap();
        let first = store.put_conclusion(record("app-1", "c0ffee")).unwrap();
        // A second call with a different report ref but the same commit returns
        // the stored record unchanged: no second effect.
        let mut again = record("app-1", "c0ffee");
        again.approval_report_ref = "audits/other.md".into();
        let second = store.put_conclusion(again).unwrap();
        assert_eq!(first.approval_report_ref, second.approval_report_ref);
        assert_eq!(second.approval_report_ref, "audits/code-i1.md");
        std::fs::remove_dir_all(&dir).ok();
    }
}
