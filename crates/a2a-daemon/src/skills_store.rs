//! Persistent store for the skills catalog and their role bindings.
//!
//! The store owns the skills, persisted as one JSON document under the daemon
//! data directory and written atomically. A mutation is applied to a candidate
//! copy, persisted, and only then committed in memory under a single lock, so a
//! failed write leaves the previous state intact and concurrent mutations are
//! serialized. Import validates the SKILL.md format and size and stores the
//! skill as pending with its content fingerprint; a separate validation step
//! verifies presence and fingerprint before a skill is available for a role.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use a2a_core::agents::{EngineKind, Role};
use a2a_core::skills::{
    content_hash, verify_skill, Skill, SkillError, SkillProvenance, SkillValidation,
    ValidationStatus,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const STORE_FILE: &str = "skills.json";

/// The persisted skills document.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SkillsData {
    #[serde(default)]
    pub skills: Vec<Skill>,
}

/// The mutable fields a caller supplies to import a skill.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillInput {
    pub name: String,
    pub version: String,
    pub provenance: SkillProvenance,
    pub description: String,
    pub content: String,
    #[serde(default)]
    pub engines: Vec<EngineKind>,
    #[serde(default)]
    pub roles: BTreeSet<Role>,
}

/// The role binding a caller supplies to rebind a skill.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RolesInput {
    #[serde(default)]
    pub roles: BTreeSet<Role>,
}

/// Why a store operation failed.
#[derive(Debug)]
pub enum StoreError {
    /// No skill has the requested id.
    UnknownSkill,
    /// The supplied skill fields or content are invalid.
    Invalid(SkillError),
    /// The candidate state could not be persisted; memory is unchanged.
    Io(io::Error),
}

/// The skills catalog with durable persistence.
pub struct SkillsStore {
    // None keeps the store in memory only (used where no data dir is attached).
    path: Option<PathBuf>,
    data: Mutex<SkillsData>,
}

impl SkillsStore {
    /// Open the store under `dir`, loading an existing document if present.
    pub fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join(STORE_FILE);
        let data = if path.exists() {
            load(&path)?
        } else {
            SkillsData::default()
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
            data: Mutex::new(SkillsData::default()),
        }
    }

    /// A snapshot of every stored skill, bodies included.
    pub fn skills(&self) -> Vec<Skill> {
        self.lock().skills.clone()
    }

    /// The skill with `id`, body included, or `None`.
    pub fn get(&self, id: &str) -> Option<Skill> {
        self.lock().skills.iter().find(|s| s.id == id).cloned()
    }

    /// The validated skills bound to `role`.
    pub fn available_for(&self, role: Role) -> Vec<Skill> {
        self.lock()
            .skills
            .iter()
            .filter(|s| s.available_for(role))
            .cloned()
            .collect()
    }

    /// Import a skill with a server-assigned id and fingerprint, stored pending.
    pub fn import_skill(&self, input: SkillInput) -> Result<Skill, StoreError> {
        let hash = content_hash(&input.content);
        let skill = Skill {
            id: Uuid::new_v4().to_string(),
            name: input.name,
            version: input.version,
            provenance: input.provenance,
            description: input.description,
            content: input.content,
            content_hash: hash,
            engines: input.engines,
            roles: input.roles,
            status: ValidationStatus::Pending,
        };
        skill.validate().map_err(StoreError::Invalid)?;
        let mut guard = self.lock();
        let mut candidate = guard.clone();
        candidate.skills.push(skill.clone());
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(skill)
    }

    /// Replace a skill's role bindings, keeping its other fields and status.
    pub fn set_roles(&self, id: &str, roles: BTreeSet<Role>) -> Result<Skill, StoreError> {
        let mut guard = self.lock();
        let mut candidate = guard.clone();
        let slot = candidate
            .skills
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or(StoreError::UnknownSkill)?;
        slot.roles = roles;
        let updated = slot.clone();
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(updated)
    }

    /// Verify a skill's presence and fingerprint, updating its stored status.
    ///
    /// A local skill that passes becomes `Validated`; a remote reference stays
    /// `Pending` with an explicit reason. The verdict is returned so the caller
    /// can surface the reason.
    pub fn validate_skill(&self, id: &str) -> Result<SkillValidation, StoreError> {
        let mut guard = self.lock();
        let mut candidate = guard.clone();
        let slot = candidate
            .skills
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or(StoreError::UnknownSkill)?;
        let result = verify_skill(slot);
        slot.status = result.status;
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(result)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SkillsData> {
        self.data.lock().expect("skills store mutex poisoned")
    }

    /// Write the candidate document atomically, or do nothing for an in-memory
    /// store. A temporary file is renamed over the target so a partial write is
    /// never observed.
    fn persist(&self, data: &SkillsData) -> io::Result<()> {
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
///
/// Each skill must still pass format and size validation, and its stored
/// fingerprint must match the content, so tampered or truncated data fails
/// startup rather than being served.
fn load(path: &Path) -> io::Result<SkillsData> {
    let bytes = std::fs::read(path)?;
    let data: SkillsData = serde_json::from_slice(&bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    for skill in &data.skills {
        skill
            .validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if content_hash(&skill.content) != skill.content_hash {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "a stored skill's content fingerprint does not match",
            ));
        }
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = "# Title\n\nInstructions.\n";

    fn input(name: &str, origin_local: bool) -> SkillInput {
        SkillInput {
            name: name.to_string(),
            version: "1.0".to_string(),
            provenance: SkillProvenance {
                origin: if origin_local {
                    a2a_core::skills::SkillOrigin::Local
                } else {
                    a2a_core::skills::SkillOrigin::Remote
                },
                reference: "SKILL.md".to_string(),
            },
            description: "desc".to_string(),
            content: BODY.to_string(),
            engines: Vec::new(),
            roles: BTreeSet::new(),
        }
    }

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-skills-store-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn import_then_list_assigns_an_id_and_is_pending() {
        let store = SkillsStore::in_memory();
        let created = store.import_skill(input("s", true)).unwrap();
        assert!(!created.id.is_empty());
        assert_eq!(created.status, ValidationStatus::Pending);
        assert_eq!(created.content_hash, content_hash(BODY));
        assert_eq!(store.skills().len(), 1);
    }

    #[test]
    fn an_invalid_import_is_rejected_with_a_reason_and_not_stored() {
        let store = SkillsStore::in_memory();
        let mut bad = input("s", true);
        bad.content = "no heading\n".to_string();
        assert!(matches!(
            store.import_skill(bad),
            Err(StoreError::Invalid(SkillError::MalformedContent { .. }))
        ));
        assert!(store.skills().is_empty());
    }

    #[test]
    fn an_oversize_import_is_rejected() {
        let store = SkillsStore::in_memory();
        let mut big = input("s", true);
        big.content = format!("# T\n{}", "x".repeat(a2a_core::skills::MAX_CONTENT_BYTES));
        assert!(matches!(
            store.import_skill(big),
            Err(StoreError::Invalid(SkillError::ContentTooLarge { .. }))
        ));
        assert!(store.skills().is_empty());
    }

    #[test]
    fn a_bound_skill_is_available_only_for_that_role_after_validation() {
        let store = SkillsStore::in_memory();
        let s = store.import_skill(input("s", true)).unwrap();
        let mut roles = BTreeSet::new();
        roles.insert(Role::Implementer);
        store.set_roles(&s.id, roles).unwrap();
        // Bound but not validated: not yet available.
        assert!(store.available_for(Role::Implementer).is_empty());
        // Validation of a local skill makes it available, for implementer only.
        assert_eq!(
            store.validate_skill(&s.id).unwrap().status,
            ValidationStatus::Validated
        );
        let available = store.available_for(Role::Implementer);
        assert_eq!(available.len(), 1);
        assert_eq!(available[0].id, s.id);
        assert!(store.available_for(Role::Auditor).is_empty());
    }

    #[test]
    fn removing_a_binding_removes_availability() {
        let store = SkillsStore::in_memory();
        let s = store.import_skill(input("s", true)).unwrap();
        let mut roles = BTreeSet::new();
        roles.insert(Role::Implementer);
        store.set_roles(&s.id, roles).unwrap();
        store.validate_skill(&s.id).unwrap();
        assert_eq!(store.available_for(Role::Implementer).len(), 1);
        // Clearing the binding removes availability.
        store.set_roles(&s.id, BTreeSet::new()).unwrap();
        assert!(store.available_for(Role::Implementer).is_empty());
    }

    #[test]
    fn a_remote_skill_stays_pending_and_unavailable() {
        let store = SkillsStore::in_memory();
        let s = store.import_skill(input("s", false)).unwrap();
        let mut roles = BTreeSet::new();
        roles.insert(Role::Implementer);
        store.set_roles(&s.id, roles).unwrap();
        let v = store.validate_skill(&s.id).unwrap();
        assert_eq!(v.status, ValidationStatus::Pending);
        assert!(store.available_for(Role::Implementer).is_empty());
    }

    #[test]
    fn unknown_id_operations_are_reported() {
        let store = SkillsStore::in_memory();
        assert!(matches!(
            store.set_roles("ghost", BTreeSet::new()),
            Err(StoreError::UnknownSkill)
        ));
        assert!(matches!(
            store.validate_skill("ghost"),
            Err(StoreError::UnknownSkill)
        ));
    }

    #[test]
    fn skills_persist_and_reload() {
        let dir = tempdir();
        let id = {
            let store = SkillsStore::open(&dir).unwrap();
            let s = store.import_skill(input("s", true)).unwrap();
            let mut roles = BTreeSet::new();
            roles.insert(Role::Auditor);
            store.set_roles(&s.id, roles).unwrap();
            store.validate_skill(&s.id).unwrap();
            s.id
        };
        let reopened = SkillsStore::open(&dir).unwrap();
        let got = reopened.get(&id).unwrap();
        assert_eq!(got.status, ValidationStatus::Validated);
        assert_eq!(reopened.available_for(Role::Auditor).len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_tampered_fingerprint_is_refused_on_load() {
        let dir = tempdir();
        let path = dir.join(STORE_FILE);
        std::fs::write(
            &path,
            br##"{"skills":[{"id":"1","name":"s","version":"1","provenance":{"origin":"local","reference":"SKILL.md"},"description":"d","content":"# T\n","content_hash":"deadbeef","status":"validated"}]}"##,
        )
        .unwrap();
        assert!(SkillsStore::open(&dir).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_failed_write_leaves_the_previous_state_intact() {
        let dir = tempdir();
        let store = SkillsStore::open(&dir).unwrap();
        store.import_skill(input("kept", true)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(
            store.import_skill(input("lost", true)),
            Err(StoreError::Io(_))
        ));
        let skills = store.skills();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].name, "kept");
    }
}
