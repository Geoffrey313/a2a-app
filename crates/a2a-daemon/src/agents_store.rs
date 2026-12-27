//! Persistent store for editable engine profiles and their role assignments.
//!
//! The store owns the profiles and the role-to-profile mapping, persisted as one
//! JSON document under the daemon data directory and written atomically. A
//! mutation is applied to a candidate copy, persisted, and only then committed
//! in memory under a single lock, so a failed write leaves the previous state
//! intact and concurrent mutations are serialized. A profile references a
//! provider secret only by environment-variable name; the value is never read
//! into the store, and the offline evaluation reads only the name's presence.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use a2a_core::agents::{
    engine_catalog, evaluate_profile, EngineKind, EngineProfile, EngineType, ProbeInput,
    ProfileError, ProfileTest, ReasoningEffort, RoleAssignments,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const STORE_FILE: &str = "agents.json";

/// The persisted agents document: profiles and their role assignments.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentsData {
    #[serde(default)]
    pub profiles: Vec<EngineProfile>,
    #[serde(default)]
    pub assignments: RoleAssignments,
}

/// The mutable fields a caller supplies to create or replace a profile.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileInput {
    pub name: String,
    pub engine: EngineKind,
    pub model: String,
    #[serde(default)]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default)]
    pub secret_env: Option<String>,
}

/// Why a store operation failed.
#[derive(Debug)]
pub enum StoreError {
    /// No profile has the requested id.
    UnknownProfile,
    /// The supplied profile fields are invalid.
    Invalid(ProfileError),
    /// An assignment references a profile id that does not exist.
    UnknownEngineRef(String),
    /// The candidate state could not be persisted; memory is unchanged.
    Io(io::Error),
}

/// Editable engine profiles and role assignments with durable persistence.
pub struct AgentsStore {
    // None keeps the store in memory only (used where no data dir is attached).
    path: Option<PathBuf>,
    data: Mutex<AgentsData>,
    available_engines: BTreeSet<EngineKind>,
}

impl AgentsStore {
    /// Open the store under `dir`, loading an existing document if present and
    /// detecting which engine commands are available on the host PATH.
    pub fn open(dir: &Path) -> io::Result<Self> {
        Self::open_with(dir, detect_available_engines())
    }

    /// Open the store under `dir` with an explicit set of available engines.
    pub fn open_with(dir: &Path, available_engines: BTreeSet<EngineKind>) -> io::Result<Self> {
        let path = dir.join(STORE_FILE);
        let data = if path.exists() {
            load(&path)?
        } else {
            AgentsData::default()
        };
        Ok(Self {
            path: Some(path),
            data: Mutex::new(data),
            available_engines,
        })
    }

    /// Build an in-memory store that persists nothing.
    pub fn in_memory(available_engines: BTreeSet<EngineKind>) -> Self {
        Self {
            path: None,
            data: Mutex::new(AgentsData::default()),
            available_engines,
        }
    }

    /// The built-in engine catalog with example models.
    pub fn engine_types(&self) -> Vec<EngineType> {
        engine_catalog()
    }

    /// A snapshot of the stored profiles.
    pub fn profiles(&self) -> Vec<EngineProfile> {
        self.lock().profiles.clone()
    }

    /// A snapshot of the role assignments.
    pub fn assignments(&self) -> RoleAssignments {
        self.lock().assignments.clone()
    }

    /// The engines detected as available on the host. A role whose profile names
    /// an engine outside this set cannot run.
    pub fn available_engines(&self) -> BTreeSet<EngineKind> {
        self.available_engines.clone()
    }

    /// Create a profile with a server-assigned id.
    pub fn create_profile(&self, input: ProfileInput) -> Result<EngineProfile, StoreError> {
        let profile = EngineProfile {
            id: Uuid::new_v4().to_string(),
            name: input.name,
            engine: input.engine,
            model: input.model,
            reasoning_effort: input.reasoning_effort,
            secret_env: input.secret_env,
        };
        profile.validate().map_err(StoreError::Invalid)?;
        let mut guard = self.lock();
        let mut candidate = guard.clone();
        candidate.profiles.push(profile.clone());
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(profile)
    }

    /// Replace the mutable fields of an existing profile, keeping its id.
    pub fn update_profile(
        &self,
        id: &str,
        input: ProfileInput,
    ) -> Result<EngineProfile, StoreError> {
        let mut guard = self.lock();
        let mut candidate = guard.clone();
        let slot = candidate
            .profiles
            .iter_mut()
            .find(|p| p.id == id)
            .ok_or(StoreError::UnknownProfile)?;
        let updated = EngineProfile {
            id: slot.id.clone(),
            name: input.name,
            engine: input.engine,
            model: input.model,
            reasoning_effort: input.reasoning_effort,
            secret_env: input.secret_env,
        };
        updated.validate().map_err(StoreError::Invalid)?;
        *slot = updated.clone();
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(updated)
    }

    /// Evaluate a profile offline, never reading a secret value.
    ///
    /// Engine availability is the host PATH check captured at open; credential
    /// presence is the presence of the named environment variable; the license
    /// signal is simulated (no real licensing service), driven by the caller.
    pub fn test_profile(
        &self,
        id: &str,
        simulate_license_invalid: bool,
    ) -> Result<ProfileTest, StoreError> {
        let profile = {
            let guard = self.lock();
            guard
                .profiles
                .iter()
                .find(|p| p.id == id)
                .cloned()
                .ok_or(StoreError::UnknownProfile)?
        };
        let mut present_env_names = BTreeSet::new();
        if let Some(name) = &profile.secret_env {
            if std::env::var_os(name).is_some() {
                present_env_names.insert(name.clone());
            }
        }
        let probe = ProbeInput {
            available_engines: self.available_engines.clone(),
            present_env_names,
            license_valid: !simulate_license_invalid,
        };
        Ok(evaluate_profile(&profile, &probe))
    }

    /// Replace the role assignments, rejecting any reference to an unknown
    /// profile so the stored mapping stays consistent after mutation and reload.
    pub fn set_assignments(
        &self,
        assignments: RoleAssignments,
    ) -> Result<RoleAssignments, StoreError> {
        let mut guard = self.lock();
        if let Some(missing) = assignments
            .by_role
            .values()
            .find(|id| !guard.profiles.iter().any(|p| &p.id == *id))
        {
            return Err(StoreError::UnknownEngineRef(missing.clone()));
        }
        let mut candidate = guard.clone();
        candidate.assignments = assignments.clone();
        self.persist(&candidate).map_err(StoreError::Io)?;
        *guard = candidate;
        Ok(assignments)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, AgentsData> {
        self.data.lock().expect("agents store mutex poisoned")
    }

    /// Write the candidate document atomically, or do nothing for an in-memory
    /// store. A temporary file is renamed over the target so a partial write is
    /// never observed.
    fn persist(&self, data: &AgentsData) -> io::Result<()> {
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
fn load(path: &Path) -> io::Result<AgentsData> {
    let bytes = std::fs::read(path)?;
    let data: AgentsData = serde_json::from_slice(&bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    for profile in &data.profiles {
        profile
            .validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    }
    if !data.assignments.references_only_known(&data.profiles) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "a role assignment references an unknown profile",
        ));
    }
    Ok(data)
}

/// The command name invoked for an engine kind.
fn command_name(kind: EngineKind) -> &'static str {
    kind.as_str()
}

/// Detect which engine commands are executable on the host PATH.
fn detect_available_engines() -> BTreeSet<EngineKind> {
    [EngineKind::Claude, EngineKind::Codex, EngineKind::Qwen]
        .into_iter()
        .filter(|k| command_on_path(command_name(*k)))
        .collect()
}

/// Whether an executable `cmd` is found on the PATH.
fn command_on_path(cmd: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(cmd);
        if is_executable_file(&candidate) {
            return true;
        }
    }
    false
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use a2a_core::agents::{ProfileTestStatus, Role};

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-agents-store-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn input(name: &str, engine: EngineKind, secret: Option<&str>) -> ProfileInput {
        ProfileInput {
            name: name.to_string(),
            engine,
            model: "example-model".to_string(),
            reasoning_effort: Some(ReasoningEffort::High),
            secret_env: secret.map(str::to_string),
        }
    }

    fn all_engines() -> BTreeSet<EngineKind> {
        [EngineKind::Claude, EngineKind::Codex, EngineKind::Qwen]
            .into_iter()
            .collect()
    }

    #[test]
    fn create_then_list_assigns_an_id() {
        let store = AgentsStore::in_memory(all_engines());
        let created = store
            .create_profile(input("p", EngineKind::Claude, None))
            .unwrap();
        assert!(!created.id.is_empty());
        let listed = store.profiles();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, created.id);
    }

    #[test]
    fn invalid_profile_is_rejected_and_not_stored() {
        let store = AgentsStore::in_memory(all_engines());
        let mut bad = input("p", EngineKind::Claude, None);
        bad.model = "  ".to_string();
        assert!(matches!(
            store.create_profile(bad),
            Err(StoreError::Invalid(_))
        ));
        assert!(store.profiles().is_empty());
    }

    #[test]
    fn update_keeps_the_id_and_replaces_fields() {
        let store = AgentsStore::in_memory(all_engines());
        let created = store
            .create_profile(input("p", EngineKind::Claude, None))
            .unwrap();
        let updated = store
            .update_profile(&created.id, input("renamed", EngineKind::Codex, Some("K")))
            .unwrap();
        assert_eq!(updated.id, created.id);
        assert_eq!(updated.name, "renamed");
        assert_eq!(updated.engine, EngineKind::Codex);
        assert!(matches!(
            store.update_profile("missing", input("x", EngineKind::Qwen, None)),
            Err(StoreError::UnknownProfile)
        ));
    }

    #[test]
    fn profiles_and_assignments_persist_and_reload() {
        let dir = tempdir();
        {
            let store = AgentsStore::open_with(&dir, all_engines()).unwrap();
            let created = store
                .create_profile(input("p", EngineKind::Claude, Some("K")))
                .unwrap();
            let mut assign = RoleAssignments::default();
            assign.by_role.insert(Role::Implementer, created.id.clone());
            store.set_assignments(assign).unwrap();
        }
        // A fresh store over the same directory restores the data and resolves.
        let reopened = AgentsStore::open_with(&dir, all_engines()).unwrap();
        assert_eq!(reopened.profiles().len(), 1);
        let resolved = reopened
            .assignments()
            .resolve(Role::Implementer, &reopened.profiles())
            .unwrap();
        assert_eq!(resolved.engine, EngineKind::Claude);
        assert_eq!(resolved.model, "example-model");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unavailable_and_license_error_are_distinct_through_the_store() {
        // Engine not available -> unavailable.
        let none = AgentsStore::in_memory(BTreeSet::new());
        let p = none
            .create_profile(input("p", EngineKind::Claude, None))
            .unwrap();
        assert_eq!(
            none.test_profile(&p.id, false).unwrap().status,
            ProfileTestStatus::Unavailable
        );
        // Engine available, no secret to check, simulated invalid license.
        let up = AgentsStore::in_memory(all_engines());
        let q = up
            .create_profile(input("q", EngineKind::Claude, None))
            .unwrap();
        assert_eq!(
            up.test_profile(&q.id, true).unwrap().status,
            ProfileTestStatus::LicenseError
        );
        assert_eq!(
            up.test_profile(&q.id, false).unwrap().status,
            ProfileTestStatus::Available
        );
    }

    #[test]
    fn assignment_to_unknown_profile_is_rejected_and_state_unchanged() {
        let store = AgentsStore::in_memory(all_engines());
        let mut assign = RoleAssignments::default();
        assign.by_role.insert(Role::Auditor, "ghost".to_string());
        assert!(matches!(
            store.set_assignments(assign),
            Err(StoreError::UnknownEngineRef(id)) if id == "ghost"
        ));
        assert!(store.assignments().by_role.is_empty());
    }

    #[test]
    fn a_failed_write_leaves_the_previous_state_intact() {
        let dir = tempdir();
        let store = AgentsStore::open_with(&dir, all_engines()).unwrap();
        store
            .create_profile(input("kept", EngineKind::Claude, None))
            .unwrap();
        // Remove the directory so the next atomic write fails.
        std::fs::remove_dir_all(&dir).unwrap();
        let err = store.create_profile(input("lost", EngineKind::Codex, None));
        assert!(matches!(err, Err(StoreError::Io(_))));
        // Memory still holds exactly the first profile.
        let profiles = store.profiles();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].name, "kept");
    }

    #[test]
    fn a_stored_document_with_a_dangling_assignment_is_refused_on_load() {
        let dir = tempdir();
        let path = dir.join(STORE_FILE);
        std::fs::write(
            &path,
            br#"{"profiles":[],"assignments":{"implementer":"ghost"}}"#,
        )
        .unwrap();
        assert!(AgentsStore::open_with(&dir, all_engines()).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
