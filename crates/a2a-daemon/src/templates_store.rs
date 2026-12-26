//! Persistent store for workflow protocol templates and their immutable
//! versions.
//!
//! The store owns the versioned templates, persisted as one JSON document under
//! the daemon data directory and written atomically. A mutation is applied to a
//! candidate copy, persisted, and only then committed in memory under a single
//! lock, so a failed write leaves the previous state intact and concurrent
//! mutations are serialized. A new version is checked against the caller's
//! expected base revision, so a stale editor cannot overwrite a newer one.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use a2a_core::templates::{validate, TemplateBody, ValidationError, VersionedTemplate};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const STORE_FILE: &str = "templates.json";

/// The persisted templates document.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TemplatesData {
    #[serde(default)]
    pub templates: Vec<VersionedTemplate>,
}

/// Why a store operation failed.
#[derive(Debug)]
pub enum StoreError {
    /// No template has the requested id.
    UnknownTemplate,
    /// The supplied template body is not valid.
    Invalid(ValidationError),
    /// The caller's base revision is not the current one.
    RevisionConflict { expected: u32, got: u32 },
    /// The candidate state could not be persisted; memory is unchanged.
    Io(io::Error),
}

/// Workflow templates with durable, append-only version history.
pub struct TemplatesStore {
    // None keeps the store in memory only (used where no data dir is attached).
    path: Option<PathBuf>,
    data: Mutex<TemplatesData>,
}

impl TemplatesStore {
    /// Open the store under `dir`, loading an existing document if present.
    pub fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join(STORE_FILE);
        let data = if path.exists() {
            load(&path)?
        } else {
            TemplatesData::default()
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
            data: Mutex::new(TemplatesData::default()),
        }
    }

    /// A snapshot of the stored templates.
    pub fn list(&self) -> Vec<VersionedTemplate> {
        self.lock().templates.clone()
    }

    /// The template with the given id, if any.
    pub fn get(&self, id: &str) -> Option<VersionedTemplate> {
        self.lock().templates.iter().find(|t| t.id == id).cloned()
    }

    /// Import a new template at revision 1 from a validated body.
    pub fn import(&self, body: TemplateBody) -> Result<VersionedTemplate, StoreError> {
        let template = VersionedTemplate::create(Uuid::new_v4().to_string(), body, now_ms())
            .map_err(StoreError::Invalid)?;
        let mut guard = self.lock();
        let mut candidate = guard.clone();
        candidate.templates.push(template.clone());
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(template)
    }

    /// Append a new immutable version to an existing template.
    ///
    /// `base_revision` must be the template's current revision; otherwise the
    /// edit is rejected as a conflict so a stale candidate never overwrites a
    /// newer version.
    pub fn add_version(
        &self,
        id: &str,
        body: TemplateBody,
        base_revision: u32,
    ) -> Result<VersionedTemplate, StoreError> {
        let mut guard = self.lock();
        let mut candidate = guard.clone();
        let template = candidate
            .templates
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or(StoreError::UnknownTemplate)?;
        let current = template.current().revision;
        if base_revision != current {
            return Err(StoreError::RevisionConflict {
                expected: current,
                got: base_revision,
            });
        }
        template
            .add_version(body, now_ms())
            .map_err(StoreError::Invalid)?;
        let updated = template.clone();
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(updated)
    }

    /// Validate a candidate body for an existing template without storing it.
    pub fn validate_candidate(
        &self,
        id: &str,
        body: &TemplateBody,
    ) -> Result<Result<(), ValidationError>, StoreError> {
        if !self.lock().templates.iter().any(|t| t.id == id) {
            return Err(StoreError::UnknownTemplate);
        }
        Ok(validate(body))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TemplatesData> {
        self.data.lock().expect("templates store mutex poisoned")
    }

    /// Write the candidate document atomically, or do nothing for an in-memory
    /// store. A temporary file is renamed over the target so a partial write is
    /// never observed.
    fn persist(&self, data: &TemplatesData) -> io::Result<()> {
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
fn load(path: &Path) -> io::Result<TemplatesData> {
    let bytes = std::fs::read(path)?;
    let data: TemplatesData = serde_json::from_slice(&bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    for template in &data.templates {
        if template.versions.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a stored template has no version",
            ));
        }
        for version in &template.versions {
            validate(&version.body).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        }
    }
    Ok(data)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use a2a_core::templates::{StateDef, WorkflowManifest};

    fn body(name: &str) -> TemplateBody {
        let manifest = WorkflowManifest {
            name: name.to_string(),
            version: 1,
            description: Some("demo".to_string()),
            initial_state: "START".to_string(),
            terminal_states: vec!["DONE".to_string()],
            paused_states: vec![],
            state_owner: Some("implementer".to_string()),
            role_files: BTreeMap::from([("implementer".to_string(), "implementer.md".to_string())]),
            protocol_file: "protocol.md".to_string(),
            parameters: BTreeMap::new(),
            states: BTreeMap::from([
                (
                    "START".to_string(),
                    StateDef {
                        agent: Some("implementer".to_string()),
                        agent_by_mode: BTreeMap::new(),
                        transitions: BTreeMap::from([("GO".to_string(), "DONE".to_string())]),
                        extra: BTreeMap::new(),
                    },
                ),
                (
                    "DONE".to_string(),
                    StateDef {
                        agent: None,
                        agent_by_mode: BTreeMap::new(),
                        transitions: BTreeMap::new(),
                        extra: BTreeMap::new(),
                    },
                ),
            ]),
            extra: BTreeMap::new(),
        };
        TemplateBody {
            manifest,
            files: BTreeMap::from([
                ("protocol.md".to_string(), "protocol".to_string()),
                ("implementer.md".to_string(), "impl".to_string()),
            ]),
        }
    }

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-templates-store-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn import_then_list_assigns_an_id_and_revision_one() {
        let store = TemplatesStore::in_memory();
        let created = store.import(body("demo")).unwrap();
        assert!(!created.id.is_empty());
        assert_eq!(created.current().revision, 1);
        assert_eq!(store.list().len(), 1);
    }

    #[test]
    fn an_invalid_import_is_rejected_and_not_stored() {
        let store = TemplatesStore::in_memory();
        let mut bad = body("demo");
        bad.files.remove("protocol.md");
        assert!(matches!(store.import(bad), Err(StoreError::Invalid(_))));
        assert!(store.list().is_empty());
    }

    #[test]
    fn a_new_version_is_immutable_and_survives_reload() {
        let dir = tempdir();
        let id;
        let v1_hash;
        {
            let store = TemplatesStore::open(&dir).unwrap();
            let created = store.import(body("demo")).unwrap();
            id = created.id.clone();
            v1_hash = created.current().manifest_sha256.clone();
            let mut edited = body("demo");
            edited.manifest.description = Some("edited".to_string());
            let updated = store.add_version(&id, edited, 1).unwrap();
            assert_eq!(updated.versions.len(), 2);
            assert_eq!(updated.versions[0].manifest_sha256, v1_hash);
        }
        // A fresh store over the same directory restores both versions and the
        // first one is still byte-identical.
        let reopened = TemplatesStore::open(&dir).unwrap();
        let t = reopened.get(&id).unwrap();
        assert_eq!(t.versions.len(), 2);
        assert_eq!(t.versions[0].manifest_sha256, v1_hash);
        assert_ne!(t.versions[1].manifest_sha256, v1_hash);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_stale_base_revision_is_a_conflict() {
        let store = TemplatesStore::in_memory();
        let created = store.import(body("demo")).unwrap();
        // Current revision is 1; a base of 0 is stale.
        assert!(matches!(
            store.add_version(&created.id, body("demo"), 0),
            Err(StoreError::RevisionConflict {
                expected: 1,
                got: 0
            })
        ));
        // The template still has exactly one version.
        assert_eq!(store.get(&created.id).unwrap().versions.len(), 1);
    }

    #[test]
    fn add_version_to_unknown_template_is_rejected() {
        let store = TemplatesStore::in_memory();
        assert!(matches!(
            store.add_version("ghost", body("demo"), 1),
            Err(StoreError::UnknownTemplate)
        ));
    }

    #[test]
    fn a_failed_write_leaves_the_previous_state_intact() {
        let dir = tempdir();
        let store = TemplatesStore::open(&dir).unwrap();
        store.import(body("kept")).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(store.import(body("lost")), Err(StoreError::Io(_))));
        let list = store.list();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name(), "kept");
    }

    #[test]
    fn validate_candidate_requires_a_known_template() {
        let store = TemplatesStore::in_memory();
        assert!(matches!(
            store.validate_candidate("ghost", &body("demo")),
            Err(StoreError::UnknownTemplate)
        ));
        let created = store.import(body("demo")).unwrap();
        let mut bad = body("demo");
        bad.files.remove("protocol.md");
        let outcome = store.validate_candidate(&created.id, &bad).unwrap();
        assert!(outcome.is_err());
    }

    #[test]
    fn a_document_with_a_version_whose_body_is_invalid_is_refused_on_load() {
        let dir = tempdir();
        let path = dir.join(STORE_FILE);
        // A template whose single version body omits the protocol file.
        std::fs::write(
            &path,
            br#"{"templates":[{"id":"x","versions":[{"revision":1,"body":{"manifest":{"name":"d","version":1,"initial_state":"S","protocol_file":"p.md","states":{"S":{}}},"files":{}},"manifest_sha256":"","file_hashes":{},"created_at_ms":0}]}]}"#,
        )
        .unwrap();
        assert!(TemplatesStore::open(&dir).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
