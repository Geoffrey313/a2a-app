//! Durable project registry: a JSON document plus the in-memory registry that
//! owns CRUD, import, validation, provider-scope and host-permission rules, and
//! the two-phase worktree lifecycle with crash reconciliation.
//!
//! The store is written atomically (temp file then rename) and kept separate
//! from the workspace `config.yaml`, which the configuration registry owns and
//! whose hand-maintained comments a full rewrite would lose. This document is
//! the single source of truth for application-managed projects.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::git;
use super::model::{
    LaunchIntent, Project, ProjectError, ProjectScope, ProviderBinding, Worktree, WorktreeOwner,
    WorktreeStatus, PROJECT_SCHEMA_VERSION,
};

const STORE_FILE: &str = "projects.json";

/// The persisted registry document.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct RegistryDoc {
    schema_version: u32,
    projects: Vec<Project>,
}

/// Atomic JSON store for the project registry.
#[derive(Debug, Clone)]
pub struct ProjectStore {
    path: PathBuf,
}

impl ProjectStore {
    /// A store backed by `projects.json` under `dir`.
    pub fn new(dir: &Path) -> Self {
        Self {
            path: dir.join(STORE_FILE),
        }
    }

    /// Load the projects. An absent document is an empty registry; an access or
    /// parse error is reported, never read as empty.
    pub fn load(&self) -> Result<Vec<Project>, ProjectError> {
        match std::fs::read(&self.path) {
            Ok(bytes) => {
                let doc: RegistryDoc = serde_json::from_slice(&bytes)
                    .map_err(|e| ProjectError::Store(format!("corrupt registry document: {e}")))?;
                Ok(doc.projects)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(ProjectError::Store(e.to_string())),
        }
    }

    /// Write the projects atomically: a temporary sibling then a rename, so a
    /// reader never observes a partial document.
    pub fn save(&self, projects: &[Project]) -> Result<(), ProjectError> {
        let doc = RegistryDoc {
            schema_version: PROJECT_SCHEMA_VERSION,
            projects: projects.to_vec(),
        };
        let bytes =
            serde_json::to_vec_pretty(&doc).map_err(|e| ProjectError::Store(e.to_string()))?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| ProjectError::Store(e.to_string()))?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, &bytes).map_err(|e| ProjectError::Store(e.to_string()))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            ProjectError::Store(e.to_string())
        })
    }
}

/// Where project repositories and worktrees may live on this host. A path that
/// does not resolve under `allowed_root` is refused.
#[derive(Debug, Clone, Default)]
pub struct HostPolicy {
    pub allowed_root: Option<PathBuf>,
    pub worktrees_root: Option<PathBuf>,
}

/// Fields to create or import a project. Also the create/import request body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectInput {
    pub name: String,
    pub repository: PathBuf,
    /// Empty on import means "use the repository's current branch".
    #[serde(default)]
    pub base_branch: String,
    #[serde(default)]
    pub scope: ProjectScope,
    #[serde(default)]
    pub bindings: Vec<ProviderBinding>,
}

/// A partial update. `None` leaves a field unchanged. Also the update body.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectPatch {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub repository: Option<PathBuf>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub scope: Option<ProjectScope>,
    #[serde(default)]
    pub bindings: Option<Vec<ProviderBinding>>,
}

/// Fields to attach a worktree to a flow or ticket. Also the worktree body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeInput {
    pub name: String,
    pub owner: WorktreeOwner,
    /// Defaults to the project base branch when empty.
    #[serde(default)]
    pub base: Option<String>,
    /// Defaults to `<worktrees_root>/<project id>/<name>` when absent.
    #[serde(default)]
    pub path: Option<PathBuf>,
}

/// In-memory project registry over a durable store, enforcing validation,
/// provider scope, host permission and the worktree lifecycle.
pub struct ProjectRegistry {
    projects: Vec<Project>,
    store: ProjectStore,
    host: HostPolicy,
    git_timeout: Duration,
}

impl ProjectRegistry {
    /// Load the registry and reconcile any worktree left mid-operation.
    pub fn load(store: ProjectStore, host: HostPolicy) -> Result<Self, ProjectError> {
        let projects = store.load()?;
        let mut registry = Self {
            projects,
            store,
            host,
            git_timeout: git::DEFAULT_GIT_TIMEOUT,
        };
        registry.reconcile()?;
        Ok(registry)
    }

    /// An empty registry with no projects and a default host policy, for
    /// daemon state that does not exercise project features (the store is a
    /// placeholder and is never written while the registry stays empty).
    pub fn in_memory() -> Self {
        Self {
            projects: Vec::new(),
            store: ProjectStore::new(Path::new("")),
            host: HostPolicy::default(),
            git_timeout: git::DEFAULT_GIT_TIMEOUT,
        }
    }

    /// All projects.
    pub fn list(&self) -> &[Project] {
        &self.projects
    }

    /// A project by id.
    pub fn get(&self, id: &str) -> Result<&Project, ProjectError> {
        self.projects
            .iter()
            .find(|p| p.id == id)
            .ok_or_else(|| ProjectError::NotFound(id.to_string()))
    }

    /// Create a project binding an existing Git repository.
    pub fn create(&mut self, input: ProjectInput, now_ms: u64) -> Result<Project, ProjectError> {
        self.insert(input, false, now_ms)
    }

    /// Import an existing local Git repository as a project. Reuses creation
    /// validation; an empty base branch adopts the repository's current branch.
    pub fn import(&mut self, input: ProjectInput, now_ms: u64) -> Result<Project, ProjectError> {
        self.insert(input, true, now_ms)
    }

    fn insert(
        &mut self,
        mut input: ProjectInput,
        import: bool,
        now_ms: u64,
    ) -> Result<Project, ProjectError> {
        if input.name.trim().is_empty() {
            return Err(ProjectError::NameEmpty);
        }
        // The host permission is enforced before any Git call, so a path outside
        // the authorized root is refused before the repository is ever read.
        if !input.repository.exists() {
            return Err(ProjectError::RepositoryNotFound(input.repository.clone()));
        }
        self.ensure_repo_within_host(&input.repository)?;
        if import && input.base_branch.trim().is_empty() {
            input.base_branch = git::current_branch(&input.repository, self.git_timeout)
                .ok_or_else(|| ProjectError::NotAGitRepository(input.repository.clone()))?;
        }
        self.validate_binding_repo(&input.repository, &input.base_branch)?;
        validate_scope(&input.scope, &input.bindings)?;
        let project = Project {
            id: Uuid::new_v4().to_string(),
            name: input.name,
            repository: input.repository,
            base_branch: input.base_branch,
            scope: input.scope,
            bindings: input.bindings,
            worktrees: Vec::new(),
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
        };
        // Persist then commit: the in-memory list changes only after the write
        // succeeds, so a failed write never leaves memory ahead of disk.
        let mut next = self.projects.clone();
        next.push(project.clone());
        self.commit(next)?;
        Ok(project)
    }

    /// Apply a partial update. Repository or base-branch changes are refused
    /// while worktrees are attached, since they reference both.
    pub fn update(
        &mut self,
        id: &str,
        patch: ProjectPatch,
        now_ms: u64,
    ) -> Result<Project, ProjectError> {
        let index = self.index_of(id)?;
        let has_worktrees = self.projects[index].has_worktrees();
        if has_worktrees && (patch.repository.is_some() || patch.base_branch.is_some()) {
            return Err(ProjectError::RepositoryLockedByWorktrees);
        }
        let mut updated = self.projects[index].clone();
        if let Some(name) = patch.name {
            if name.trim().is_empty() {
                return Err(ProjectError::NameEmpty);
            }
            updated.name = name;
        }
        if let Some(repository) = patch.repository {
            updated.repository = repository;
        }
        if let Some(base_branch) = patch.base_branch {
            updated.base_branch = base_branch;
        }
        if let Some(scope) = patch.scope {
            updated.scope = scope;
        }
        if let Some(bindings) = patch.bindings {
            updated.bindings = bindings;
        }
        self.validate_binding_repo(&updated.repository, &updated.base_branch)?;
        validate_scope(&updated.scope, &updated.bindings)?;
        updated.updated_at_ms = now_ms;
        let mut next = self.projects.clone();
        next[index] = updated.clone();
        self.commit(next)?;
        Ok(updated)
    }

    /// Delete a project. Refused while any worktree record is still tracked.
    pub fn delete(&mut self, id: &str) -> Result<(), ProjectError> {
        let index = self.index_of(id)?;
        if self.projects[index].has_worktrees() {
            return Err(ProjectError::ProjectHasActiveWorktrees(id.to_string()));
        }
        let mut next = self.projects.clone();
        next.remove(index);
        self.commit(next)
    }

    /// Validate a project against the current repository state without mutating.
    pub fn validate(&self, id: &str) -> Result<(), ProjectError> {
        let project = self.get(id)?;
        self.validate_binding_repo(&project.repository, &project.base_branch)?;
        validate_scope(&project.scope, &project.bindings)
    }

    /// Validate, then produce the launch handoff for the New Flow entry.
    pub fn launch_intent(&self, id: &str) -> Result<LaunchIntent, ProjectError> {
        self.validate(id)?;
        let project = self.get(id)?;
        Ok(LaunchIntent {
            project_id: project.id.clone(),
            repository: project.repository.clone(),
            base_branch: project.base_branch.clone(),
        })
    }

    /// Resolve the project's base branch to a commit, read-only. Returns `None`
    /// when the branch does not resolve. Validates the project first, so a
    /// missing repository or branch is reported rather than silently ignored.
    pub fn resolve_base_commit(&self, id: &str) -> Result<Option<String>, ProjectError> {
        self.validate(id)?;
        let project = self.get(id)?;
        git::resolve_commit(&project.repository, &project.base_branch, self.git_timeout)
    }

    /// Attach a worktree to a flow or ticket. A durable intent is persisted
    /// before the Git effect, and the in-memory list changes only after each
    /// write, so an interrupted operation leaves a recoverable, reconcilable
    /// trace rather than memory ahead of disk.
    pub fn add_worktree(
        &mut self,
        id: &str,
        input: WorktreeInput,
    ) -> Result<Worktree, ProjectError> {
        let index = self.index_of(id)?;
        if self.projects[index].worktree(&input.name).is_some() {
            return Err(ProjectError::WorktreeExists(input.name));
        }
        let repo = self.projects[index].repository.clone();
        // The repository must still sit under the authorized root under the
        // current policy before any Git effect, not only at creation time.
        self.ensure_repo_within_host(&repo)?;
        let base = match input.base {
            Some(b) if !b.trim().is_empty() => b,
            _ => self.projects[index].base_branch.clone(),
        };
        let path = self.resolve_worktree_path(&self.projects[index], &input.name, input.path)?;
        // A Git worktree already at the target, with no record, is foreign. An
        // uncertain Git state propagates rather than being read as absent.
        if git::worktree_registered(&repo, &path, self.git_timeout)? {
            return Err(ProjectError::WorktreeForeign(path));
        }
        // Resolve the base to a fixed commit now, and create the worktree at
        // that exact commit (not the branch name), so the checkout matches the
        // recorded starting point even if the branch advances between here and
        // the Git effect. The branch name is kept only as metadata.
        let base_commit =
            git::resolve_commit(&repo, &base, self.git_timeout)?.ok_or_else(|| {
                ProjectError::BaseBranchMissing {
                    repository: repo.clone(),
                    branch: base.clone(),
                }
            })?;
        let record = Worktree {
            name: input.name.clone(),
            path: path.clone(),
            base: base.clone(),
            base_commit: base_commit.clone(),
            owner: input.owner,
            status: WorktreeStatus::Creating,
        };
        // Phase 1: persist the Creating intent before touching Git.
        let mut next = self.projects.clone();
        next[index].worktrees.push(record.clone());
        self.commit(next)?;
        // Phase 2: the Git effect, pinned to the recorded commit. On failure the
        // add may still have created the checkout before returning (for example
        // a timeout after registration), so the intent is dropped only when the
        // add is confirmed not to have taken effect; otherwise it is kept for
        // reconciliation.
        if let Err(e) = git::add_worktree(&repo, &path, &base_commit, self.git_timeout) {
            if matches!(
                git::worktree_registered(&repo, &path, self.git_timeout),
                Ok(false)
            ) {
                let mut next = self.projects.clone();
                next[index].worktrees.retain(|w| w.name != record.name);
                self.commit(next)?;
            }
            return Err(e);
        }
        // Phase 3: confirm the checkout is present.
        let mut next = self.projects.clone();
        let mut confirmed = record;
        confirmed.status = WorktreeStatus::Active;
        if let Some(slot) = next[index]
            .worktrees
            .iter_mut()
            .find(|w| w.name == confirmed.name)
        {
            slot.status = WorktreeStatus::Active;
        }
        self.commit(next)?;
        Ok(confirmed)
    }

    /// Remove a worktree attached to the expected owner. A modified worktree is
    /// preserved; an uncertain Git state is signalled for reconciliation rather
    /// than silently dropping the attachment.
    pub fn remove_worktree(
        &mut self,
        id: &str,
        name: &str,
        owner: &WorktreeOwner,
    ) -> Result<(), ProjectError> {
        let index = self.index_of(id)?;
        let repo = self.projects[index].repository.clone();
        let wt = self.projects[index]
            .worktree(name)
            .ok_or_else(|| ProjectError::WorktreeNotFound(name.to_string()))?
            .clone();
        if &wt.owner != owner {
            return Err(ProjectError::WorktreeOwnerMismatch {
                name: name.to_string(),
            });
        }
        // The current host policy governs the persisted targets, not only the
        // repository: a checkout that now sits outside the worktrees root is not
        // inspected or modified, and its attachment is preserved.
        self.ensure_repo_within_host(&repo)?;
        self.ensure_worktree_within_root(&wt.path)?;

        // Resolve the Git state before changing anything. A failed query is an
        // uncertain state, never a confirmed absence.
        let registered =
            git::worktree_registered(&repo, &wt.path, self.git_timeout).map_err(|e| {
                ProjectError::WorktreeUncertain {
                    name: name.to_string(),
                    detail: e.to_string(),
                }
            })?;
        if wt.path.exists() {
            let dirty = git::worktree_is_dirty(&wt.path, self.git_timeout).map_err(|e| {
                ProjectError::WorktreeUncertain {
                    name: name.to_string(),
                    detail: e.to_string(),
                }
            })?;
            if dirty {
                return Err(ProjectError::WorktreeModified {
                    name: name.to_string(),
                });
            }
        }

        // Phase 1: persist the Removing intent before the Git effect.
        let mut next = self.projects.clone();
        set_status(&mut next[index], name, WorktreeStatus::Removing);
        self.commit(next)?;
        // Phase 2: the Git effect. A present checkout is removed (never forced);
        // a registration whose directory is gone is pruned. A failure keeps the
        // Removing intent for reconciliation.
        self.clear_git_worktree(&repo, &wt.path, registered)?;
        // Phase 3: drop the record.
        let mut next = self.projects.clone();
        next[index].worktrees.retain(|w| w.name != name);
        self.commit(next)
    }

    /// Reconcile worktrees left in an intermediate state. A checkout with no
    /// record is foreign and left intact; an uncertain state keeps the record.
    fn reconcile(&mut self) -> Result<(), ProjectError> {
        let timeout = self.git_timeout;
        let mut next = self.projects.clone();
        let mut changed = false;
        for project in &mut next {
            let repo = project.repository.clone();
            // Without a valid host root for this repository, no Git effect is
            // safe: keep every record untouched for a later, in-policy run.
            if self.ensure_repo_within_host(&repo).is_err() {
                continue;
            }
            let mut kept: Vec<Worktree> = Vec::new();
            for wt in std::mem::take(&mut project.worktrees) {
                // A target outside the current worktrees root is not inspected or
                // modified under this policy: keep it untouched.
                if self.ensure_worktree_within_root(&wt.path).is_err() {
                    kept.push(wt);
                    continue;
                }
                let registered = match git::worktree_registered(&repo, &wt.path, timeout) {
                    Ok(value) => value,
                    // Uncertain: keep the record for a later reconciliation.
                    Err(_) => {
                        kept.push(wt);
                        continue;
                    }
                };
                match wt.status {
                    WorktreeStatus::Active => kept.push(wt),
                    WorktreeStatus::Creating => {
                        if registered && wt.path.exists() && self.creating_is_consistent(&wt) {
                            // Registered, present and descended from the recorded
                            // base: confirm it is our checkout.
                            changed = true;
                            kept.push(Worktree {
                                status: WorktreeStatus::Active,
                                ..wt
                            });
                        } else if !registered {
                            // The Git add never took effect: drop the intent.
                            changed = true;
                        } else {
                            // Registered but missing, or provenance/base cannot be
                            // confirmed: keep for a later, in-policy reconciliation.
                            kept.push(wt);
                        }
                    }
                    WorktreeStatus::Removing => {
                        if !registered {
                            // Removal already took effect: finish dropping it.
                            changed = true;
                        } else if self.clear_git_worktree(&repo, &wt.path, registered).is_ok() {
                            changed = true;
                        } else {
                            // Dirty, uncertain or failed: preserve for a retry.
                            kept.push(wt);
                        }
                    }
                }
            }
            project.worktrees = kept;
        }
        if changed {
            self.commit(next)?;
        }
        Ok(())
    }

    /// Clear a tracked worktree from Git with a targeted, non-forced removal,
    /// then confirm this exact entry is gone. A dirty checkout is preserved
    /// (reported modified). A locked or otherwise unremovable worktree that Git
    /// still lists afterward is preserved and reported uncertain, never silently
    /// forgotten. The removal is targeted to this path, so a foreign worktree's
    /// registration is never touched (no repo-wide prune).
    fn clear_git_worktree(
        &self,
        repo: &Path,
        path: &Path,
        registered: bool,
    ) -> Result<(), ProjectError> {
        if !registered {
            return Ok(());
        }
        if path.exists() && git::worktree_is_dirty(path, self.git_timeout)? {
            return Err(ProjectError::WorktreeModified {
                name: path.to_string_lossy().into_owned(),
            });
        }
        // `git worktree remove` targets this path only: it clears a present
        // clean checkout or a moved one whose directory is gone, and refuses a
        // locked one. Its failure is not fatal here; the authority is the
        // re-check below, so a foreign entry is never pruned as a side effect.
        let _ = git::remove_worktree(repo, path, self.git_timeout);
        if git::worktree_registered(repo, path, self.git_timeout)? {
            return Err(ProjectError::WorktreeUncertain {
                name: path.to_string_lossy().into_owned(),
                detail: "Git still lists the worktree after a targeted removal".into(),
            });
        }
        Ok(())
    }

    /// Whether a `Creating` worktree is genuinely ours: its checkout descends
    /// from (or equals) the commit the base resolved to at creation, recorded on
    /// the worktree. An empty recorded commit (unknown provenance) or a checkout
    /// that does not descend from it is not confirmed.
    fn creating_is_consistent(&self, wt: &Worktree) -> bool {
        if wt.base_commit.is_empty() {
            return false;
        }
        git::is_ancestor(&wt.path, &wt.base_commit, "HEAD", self.git_timeout).unwrap_or(false)
    }

    /// Enforce the host permission for a worktree path: it must resolve under the
    /// worktrees root and under the broader authorized host root. Requiring both
    /// refuses a configuration whose worktrees root sits outside the host root,
    /// so a worktree is never created or touched outside the authorized area. No
    /// configured root means no worktree operation is permitted.
    fn ensure_worktree_within_root(&self, candidate: &Path) -> Result<(), ProjectError> {
        let worktrees_root = self.host.worktrees_root.as_ref();
        let allowed_root = self.host.allowed_root.as_ref();
        match (worktrees_root, allowed_root) {
            (Some(worktrees_root), Some(allowed_root))
                if path_within(candidate, worktrees_root)
                    && path_within(candidate, allowed_root) =>
            {
                Ok(())
            }
            _ => Err(ProjectError::PathOutsideHostScope(candidate.to_path_buf())),
        }
    }

    /// Whether `path` resolves under the authorized host root. No configured
    /// root means nothing is in scope. Symlinks are resolved before the check,
    /// so this confines read access to a canonical run directory attached to a
    /// flow the same way worktree paths are confined.
    pub fn path_in_scope(&self, path: &Path) -> bool {
        match self.host.allowed_root.as_ref() {
            Some(root) => path_within(path, root),
            None => false,
        }
    }

    /// Persist the candidate list, then adopt it in memory. The in-memory state
    /// never advances past what is durably written.
    fn commit(&mut self, next: Vec<Project>) -> Result<(), ProjectError> {
        self.store.save(&next)?;
        self.projects = next;
        Ok(())
    }

    fn index_of(&self, id: &str) -> Result<usize, ProjectError> {
        self.projects
            .iter()
            .position(|p| p.id == id)
            .ok_or_else(|| ProjectError::NotFound(id.to_string()))
    }

    /// Shorten the Git budget, so a test can force a bounded Git call to time out.
    #[cfg(test)]
    pub(crate) fn set_git_timeout(&mut self, timeout: Duration) {
        self.git_timeout = timeout;
    }

    /// Validate that a repository is a Git repository on an allowed host path
    /// and that it contains the base branch.
    fn validate_binding_repo(
        &self,
        repository: &Path,
        base_branch: &str,
    ) -> Result<(), ProjectError> {
        if !repository.exists() {
            return Err(ProjectError::RepositoryNotFound(repository.to_path_buf()));
        }
        self.ensure_repo_within_host(repository)?;
        if !git::is_git_repository(repository, self.git_timeout) {
            return Err(ProjectError::NotAGitRepository(repository.to_path_buf()));
        }
        if !git::branch_exists(repository, base_branch, self.git_timeout) {
            return Err(ProjectError::BaseBranchMissing {
                repository: repository.to_path_buf(),
                branch: base_branch.to_string(),
            });
        }
        Ok(())
    }

    /// Resolve the on-disk path for a worktree: the caller's path, else
    /// `<worktrees_root>/<project id>/<name>`. Either way the path must sit under
    /// both the worktrees root and the broader authorized host root.
    fn resolve_worktree_path(
        &self,
        project: &Project,
        name: &str,
        explicit: Option<PathBuf>,
    ) -> Result<PathBuf, ProjectError> {
        let root = self.host.worktrees_root.as_ref().ok_or_else(|| {
            ProjectError::Store("no worktrees root configured for this host".into())
        })?;
        let path = explicit.unwrap_or_else(|| root.join(&project.id).join(name));
        self.ensure_worktree_within_root(&path)?;
        Ok(path)
    }

    /// Enforce the host permission for a repository: it must resolve under
    /// `allowed_root`. No configured root means no path operation is permitted.
    fn ensure_repo_within_host(&self, candidate: &Path) -> Result<(), ProjectError> {
        let root = match &self.host.allowed_root {
            Some(root) => root,
            None => return Err(ProjectError::PathOutsideHostScope(candidate.to_path_buf())),
        };
        if path_within(candidate, root) {
            Ok(())
        } else {
            Err(ProjectError::PathOutsideHostScope(candidate.to_path_buf()))
        }
    }
}

/// Set the status of a named worktree within a project, if present.
fn set_status(project: &mut Project, name: &str, status: WorktreeStatus) {
    if let Some(w) = project.worktrees.iter_mut().find(|w| w.name == name) {
        w.status = status;
    }
}

/// Every binding must reference a provider the project scope permits.
fn validate_scope(scope: &ProjectScope, bindings: &[ProviderBinding]) -> Result<(), ProjectError> {
    for binding in bindings {
        if !scope.permits(&binding.provider_id) {
            return Err(ProjectError::ProviderOutOfScope {
                provider_id: binding.provider_id.clone(),
            });
        }
    }
    Ok(())
}

/// Whether `candidate` resolves under `root`. Both are resolved through their
/// nearest existing ancestor, so a worktree path or a worktrees root that does
/// not exist yet is still checked meaningfully.
fn path_within(candidate: &Path, root: &Path) -> bool {
    let canon_root = resolve_through_ancestor(root);
    let resolved = resolve_through_ancestor(candidate);
    resolved.starts_with(&canon_root)
}

/// Canonicalize an existing path, or the nearest existing ancestor with the
/// remaining components appended, so a path that does not exist yet still maps
/// to an absolute location for the containment check.
fn resolve_through_ancestor(candidate: &Path) -> PathBuf {
    if let Ok(canon) = candidate.canonicalize() {
        return canon;
    }
    let mut remainder = Vec::new();
    let mut current = candidate;
    loop {
        match current.parent() {
            Some(parent) => {
                if let Some(name) = current.file_name() {
                    remainder.push(name.to_os_string());
                }
                if let Ok(canon) = parent.canonicalize() {
                    let mut resolved = canon;
                    for part in remainder.iter().rev() {
                        resolved.push(part);
                    }
                    return resolved;
                }
                current = parent;
            }
            None => return candidate.to_path_buf(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::git::test_support::init_repo;
    use super::super::model::{OwnerKind, ProviderKind};
    use super::*;

    struct Fixture {
        base: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let base = std::env::temp_dir().join(format!("a2a-projreg-{}", Uuid::new_v4()));
            std::fs::create_dir_all(&base).unwrap();
            Self { base }
        }
        fn registry(&self) -> ProjectRegistry {
            let store = ProjectStore::new(&self.base.join("state"));
            let host = HostPolicy {
                allowed_root: Some(self.base.canonicalize().unwrap()),
                worktrees_root: Some(self.base.join("wt")),
            };
            ProjectRegistry::load(store, host).unwrap()
        }
        fn repo(&self, name: &str) -> PathBuf {
            let repo = self.base.join(name);
            init_repo(&repo);
            repo
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.base).ok();
        }
    }

    fn input(name: &str, repo: PathBuf) -> ProjectInput {
        ProjectInput {
            name: name.to_string(),
            repository: repo,
            base_branch: "main".to_string(),
            scope: ProjectScope::default(),
            bindings: Vec::new(),
        }
    }

    #[test]
    fn create_persists_and_reloads() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let id = {
            let mut reg = fx.registry();
            let p = reg.create(input("Demo", repo.clone()), 1).unwrap();
            assert_eq!(p.name, "Demo");
            p.id
        };
        let reg2 = fx.registry();
        assert_eq!(reg2.list().len(), 1);
        assert_eq!(reg2.get(&id).unwrap().repository, repo);
    }

    #[test]
    fn ca01_invalid_repository_is_rejected_with_message() {
        let fx = Fixture::new();
        let mut reg = fx.registry();
        let missing = fx.base.join("nope");
        let err = reg.create(input("X", missing.clone()), 1).unwrap_err();
        assert!(matches!(err, ProjectError::RepositoryNotFound(_)));
        assert!(err.to_string().contains("does not exist"));

        // A directory that exists but is not a Git repository.
        let plain = fx.base.join("plain");
        std::fs::create_dir_all(&plain).unwrap();
        let err = reg.create(input("X", plain), 1).unwrap_err();
        assert!(matches!(err, ProjectError::NotAGitRepository(_)));
    }

    #[test]
    fn ca01_missing_base_branch_is_rejected() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let mut reg = fx.registry();
        let mut inp = input("X", repo);
        inp.base_branch = "release".to_string();
        let err = reg.create(inp, 1).unwrap_err();
        assert!(matches!(err, ProjectError::BaseBranchMissing { .. }));
    }

    #[test]
    fn import_defaults_base_to_current_branch() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let mut reg = fx.registry();
        let mut inp = input("Imported", repo);
        inp.base_branch = String::new();
        let p = reg.import(inp, 1).unwrap();
        assert_eq!(p.base_branch, "main");
    }

    #[test]
    fn ca03_binding_outside_scope_is_rejected() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let mut reg = fx.registry();
        let mut inp = input("X", repo);
        inp.scope = ProjectScope {
            allowed_providers: vec!["git-local".into()],
        };
        inp.bindings = vec![ProviderBinding {
            provider_id: "tracker-remote".into(),
            kind: ProviderKind::Tracker,
        }];
        let err = reg.create(inp, 1).unwrap_err();
        assert!(matches!(err, ProjectError::ProviderOutOfScope { .. }));
    }

    #[test]
    fn ca03_binding_within_scope_is_accepted() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let mut reg = fx.registry();
        let mut inp = input("X", repo);
        inp.scope = ProjectScope {
            allowed_providers: vec!["git-local".into()],
        };
        inp.bindings = vec![ProviderBinding {
            provider_id: "git-local".into(),
            kind: ProviderKind::Git,
        }];
        assert!(reg.create(inp, 1).is_ok());
    }

    #[test]
    fn host_scope_rejects_repository_outside_root() {
        let fx = Fixture::new();
        // A repository created outside the allowed root.
        let outside_base = std::env::temp_dir().join(format!("a2a-outside-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&outside_base).unwrap();
        let repo = outside_base.join("repo");
        init_repo(&repo);
        let mut reg = fx.registry();
        let err = reg.create(input("X", repo), 1).unwrap_err();
        assert!(matches!(err, ProjectError::PathOutsideHostScope(_)));
        std::fs::remove_dir_all(&outside_base).ok();
    }

    fn owner() -> WorktreeOwner {
        WorktreeOwner {
            kind: OwnerKind::Flow,
            id: "flow-1".into(),
        }
    }

    #[test]
    fn ca02_worktree_create_then_remove_cleans_up() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let mut reg = fx.registry();
        let p = reg.create(input("Demo", repo), 1).unwrap();
        let wt = reg
            .add_worktree(
                &p.id,
                WorktreeInput {
                    name: "w1".into(),
                    owner: owner(),
                    base: None,
                    path: None,
                },
            )
            .unwrap();
        assert_eq!(wt.status, WorktreeStatus::Active);
        assert!(wt.path.exists());
        reg.remove_worktree(&p.id, "w1", &owner()).unwrap();
        assert!(!wt.path.exists());
        assert!(reg.get(&p.id).unwrap().worktrees.is_empty());
    }

    #[test]
    fn worktree_removal_requires_the_owner() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let mut reg = fx.registry();
        let p = reg.create(input("Demo", repo), 1).unwrap();
        reg.add_worktree(
            &p.id,
            WorktreeInput {
                name: "w1".into(),
                owner: owner(),
                base: None,
                path: None,
            },
        )
        .unwrap();
        let other = WorktreeOwner {
            kind: OwnerKind::Ticket,
            id: "t-9".into(),
        };
        let err = reg.remove_worktree(&p.id, "w1", &other).unwrap_err();
        assert!(matches!(err, ProjectError::WorktreeOwnerMismatch { .. }));
    }

    #[test]
    fn delete_is_refused_while_worktrees_are_attached() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let mut reg = fx.registry();
        let p = reg.create(input("Demo", repo), 1).unwrap();
        reg.add_worktree(
            &p.id,
            WorktreeInput {
                name: "w1".into(),
                owner: owner(),
                base: None,
                path: None,
            },
        )
        .unwrap();
        let err = reg.delete(&p.id).unwrap_err();
        assert!(matches!(err, ProjectError::ProjectHasActiveWorktrees(_)));
    }

    #[test]
    fn reconcile_finalizes_a_creating_record_and_preserves_foreign_worktrees() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        // Build a project with a worktree, then simulate a crash after the Git
        // add but before the Active confirmation by rewriting the store to
        // Creating while the checkout exists on disk.
        let (id, wt_path) = {
            let mut reg = fx.registry();
            let p = reg.create(input("Demo", repo.clone()), 1).unwrap();
            let wt = reg
                .add_worktree(
                    &p.id,
                    WorktreeInput {
                        name: "w1".into(),
                        owner: owner(),
                        base: None,
                        path: None,
                    },
                )
                .unwrap();
            (p.id, wt.path)
        };
        let store = ProjectStore::new(&fx.base.join("state"));
        let mut projects = store.load().unwrap();
        projects[0].worktrees[0].status = WorktreeStatus::Creating;
        store.save(&projects).unwrap();

        // Reload: the registered checkout promotes the record to Active.
        let reg = fx.registry();
        let w = &reg.get(&id).unwrap().worktrees[0];
        assert_eq!(w.status, WorktreeStatus::Active);
        assert!(wt_path.exists());
    }

    #[test]
    fn reconcile_drops_a_creating_record_without_a_checkout() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let store = ProjectStore::new(&fx.base.join("state"));
        // A dangling Creating intent whose Git add never happened.
        let project = Project {
            id: "p1".into(),
            name: "Demo".into(),
            repository: repo,
            base_branch: "main".into(),
            scope: ProjectScope::default(),
            bindings: Vec::new(),
            worktrees: vec![Worktree {
                name: "w1".into(),
                path: fx.base.join("wt/p1/w1"),
                base: "main".into(),
                base_commit: String::new(),
                owner: owner(),
                status: WorktreeStatus::Creating,
            }],
            created_at_ms: 1,
            updated_at_ms: 1,
        };
        store.save(&[project]).unwrap();
        let reg = fx.registry();
        assert!(reg.get("p1").unwrap().worktrees.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_write_leaves_memory_and_disk_consistent() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let statedir = fx.base.join("state");
        std::fs::create_dir_all(&statedir).unwrap();
        let mut reg = fx.registry();

        // Make the store directory read-only so the atomic write fails.
        std::fs::set_permissions(&statedir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let err = reg.create(input("Demo", repo.clone()), 1).unwrap_err();
        assert!(matches!(err, ProjectError::Store(_)));
        assert_eq!(
            reg.list().len(),
            0,
            "memory must not advance past a failed write"
        );

        // Restore access and retry: exactly one project persists, not two.
        std::fs::set_permissions(&statedir, std::fs::Permissions::from_mode(0o755)).unwrap();
        reg.create(input("Demo", repo), 1).unwrap();
        assert_eq!(reg.list().len(), 1);
        assert_eq!(fx.registry().list().len(), 1);
    }

    #[test]
    fn reconcile_prunes_a_removing_record_whose_checkout_moved() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let wt_path = {
            let mut reg = fx.registry();
            let p = reg.create(input("Demo", repo.clone()), 1).unwrap();
            let wt = reg
                .add_worktree(
                    &p.id,
                    WorktreeInput {
                        name: "w1".into(),
                        owner: owner(),
                        base: None,
                        path: None,
                    },
                )
                .unwrap();
            wt.path
        };
        // Move the checkout away: Git still lists it (prunable) but the folder
        // is gone, and mark the record Removing as a crash mid-removal would.
        std::fs::rename(&wt_path, fx.base.join("moved")).unwrap();
        let store = ProjectStore::new(&fx.base.join("state"));
        let mut projects = store.load().unwrap();
        projects[0].worktrees[0].status = WorktreeStatus::Removing;
        store.save(&projects).unwrap();

        // Reload reconciles: the stale Git entry is pruned and the record dropped.
        let reg = fx.registry();
        assert!(reg.list()[0].worktrees.is_empty());
        assert!(
            !super::super::git::worktree_registered(&repo, &wt_path, git::DEFAULT_GIT_TIMEOUT)
                .unwrap()
        );
    }

    #[test]
    fn reconcile_drops_a_removing_record_whose_checkout_is_gone() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let wt_path = {
            let mut reg = fx.registry();
            let p = reg.create(input("Demo", repo.clone()), 1).unwrap();
            let wt = reg
                .add_worktree(
                    &p.id,
                    WorktreeInput {
                        name: "w1".into(),
                        owner: owner(),
                        base: None,
                        path: None,
                    },
                )
                .unwrap();
            wt.path
        };
        // Git removal already took effect, but the final store write did not:
        // the record is still Removing while Git no longer lists the checkout.
        super::super::git::remove_worktree(&repo, &wt_path, git::DEFAULT_GIT_TIMEOUT).unwrap();
        let store = ProjectStore::new(&fx.base.join("state"));
        let mut projects = store.load().unwrap();
        projects[0].worktrees[0].status = WorktreeStatus::Removing;
        store.save(&projects).unwrap();

        let reg = fx.registry();
        assert!(reg.list()[0].worktrees.is_empty());
    }

    #[test]
    fn remove_worktree_prunes_a_moved_checkout_without_dropping_blindly() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let mut reg = fx.registry();
        let p = reg.create(input("Demo", repo.clone()), 1).unwrap();
        let wt = reg
            .add_worktree(
                &p.id,
                WorktreeInput {
                    name: "w1".into(),
                    owner: owner(),
                    base: None,
                    path: None,
                },
            )
            .unwrap();
        // Move the checkout: removal must still clear the Git registration, not
        // simply forget the attachment and leave a dangling worktree behind.
        std::fs::rename(&wt.path, fx.base.join("moved")).unwrap();
        reg.remove_worktree(&p.id, "w1", &owner()).unwrap();
        assert!(reg.get(&p.id).unwrap().worktrees.is_empty());
        assert!(
            !super::super::git::worktree_registered(&repo, &wt.path, git::DEFAULT_GIT_TIMEOUT)
                .unwrap()
        );
    }

    #[test]
    fn explicit_worktree_path_outside_worktrees_root_is_refused() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let mut reg = fx.registry();
        let p = reg.create(input("Demo", repo), 1).unwrap();
        // A path under the broader host root but outside the worktrees root.
        let outside = fx.base.canonicalize().unwrap().join("elsewhere/w1");
        let err = reg
            .add_worktree(
                &p.id,
                WorktreeInput {
                    name: "w1".into(),
                    owner: owner(),
                    base: None,
                    path: Some(outside),
                },
            )
            .unwrap_err();
        assert!(matches!(err, ProjectError::PathOutsideHostScope(_)));
    }

    #[test]
    fn tightening_the_host_root_refuses_later_git_effects() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let id = {
            let mut reg = fx.registry();
            reg.create(input("Demo", repo.clone()), 1).unwrap().id
        };
        // Reload under a tighter root that no longer contains the repository.
        let tight = fx.base.join("sub");
        std::fs::create_dir_all(&tight).unwrap();
        let store = ProjectStore::new(&fx.base.join("state"));
        let host = HostPolicy {
            allowed_root: Some(tight.canonicalize().unwrap()),
            worktrees_root: Some(fx.base.join("wt")),
        };
        let mut reg = ProjectRegistry::load(store, host).unwrap();
        let err = reg
            .add_worktree(
                &id,
                WorktreeInput {
                    name: "w1".into(),
                    owner: owner(),
                    base: None,
                    path: None,
                },
            )
            .unwrap_err();
        assert!(matches!(err, ProjectError::PathOutsideHostScope(_)));
        assert!(matches!(
            reg.validate(&id).unwrap_err(),
            ProjectError::PathOutsideHostScope(_)
        ));
    }

    #[test]
    fn removal_preserves_a_locked_worktree_git_still_lists() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let mut reg = fx.registry();
        let p = reg.create(input("Demo", repo.clone()), 1).unwrap();
        let wt = reg
            .add_worktree(
                &p.id,
                WorktreeInput {
                    name: "w1".into(),
                    owner: owner(),
                    base: None,
                    path: None,
                },
            )
            .unwrap();
        // Lock the worktree, then move its directory away. A prune cannot drop a
        // locked entry, so Git still lists it after any removal attempt.
        let lock = std::process::Command::new("git")
            .args(["-C"])
            .arg(&repo)
            .args(["worktree", "lock"])
            .arg(&wt.path)
            .status()
            .unwrap();
        assert!(lock.success());
        std::fs::rename(&wt.path, fx.base.join("moved")).unwrap();

        let err = reg.remove_worktree(&p.id, "w1", &owner()).unwrap_err();
        assert!(
            matches!(err, ProjectError::WorktreeUncertain { .. }),
            "a worktree Git still lists must not be silently forgotten, got {err:?}"
        );
        // The attachment is preserved, and Git still lists the worktree.
        assert_eq!(reg.get(&p.id).unwrap().worktrees.len(), 1);
        assert!(
            super::super::git::worktree_registered(&repo, &wt.path, git::DEFAULT_GIT_TIMEOUT)
                .unwrap()
        );
    }

    #[test]
    fn removal_refuses_a_checkout_outside_a_tightened_worktrees_root() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let (id, wt_path) = {
            let mut reg = fx.registry();
            let p = reg.create(input("Demo", repo.clone()), 1).unwrap();
            let wt = reg
                .add_worktree(
                    &p.id,
                    WorktreeInput {
                        name: "w1".into(),
                        owner: owner(),
                        base: None,
                        path: None,
                    },
                )
                .unwrap();
            (p.id, wt.path)
        };
        // Reload with a tighter worktrees root that no longer contains the
        // existing checkout, while the repository stays under the host root.
        let tight_wt = fx.base.join("wt2");
        std::fs::create_dir_all(&tight_wt).unwrap();
        let store = ProjectStore::new(&fx.base.join("state"));
        let host = HostPolicy {
            allowed_root: Some(fx.base.canonicalize().unwrap()),
            worktrees_root: Some(tight_wt),
        };
        let mut reg = ProjectRegistry::load(store, host).unwrap();
        let err = reg.remove_worktree(&id, "w1", &owner()).unwrap_err();
        assert!(matches!(err, ProjectError::PathOutsideHostScope(_)));
        // The out-of-policy checkout is left untouched on disk and tracked.
        assert!(wt_path.exists());
        assert_eq!(reg.get(&id).unwrap().worktrees.len(), 1);
    }

    /// Add a foreign worktree with raw Git, not tracked by the registry.
    fn raw_git(repo: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?} failed");
    }

    #[test]
    fn removing_a_locked_worktree_preserves_a_foreign_registration() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let mut reg = fx.registry();
        let p = reg.create(input("Demo", repo.clone()), 1).unwrap();
        let wt = reg
            .add_worktree(
                &p.id,
                WorktreeInput {
                    name: "w1".into(),
                    owner: owner(),
                    base: None,
                    path: None,
                },
            )
            .unwrap();
        // A separate worktree the registry does not manage, then moved so a
        // repo-wide prune would drop it.
        let foreign = fx.base.join("wt").join("foreign");
        raw_git(
            &repo,
            &[
                "worktree",
                "add",
                "--detach",
                foreign.to_str().unwrap(),
                "main",
            ],
        );
        std::fs::rename(&foreign, fx.base.join("foreign-gone")).unwrap();
        // Lock and move the managed worktree so its removal is refused.
        raw_git(&repo, &["worktree", "lock", wt.path.to_str().unwrap()]);
        std::fs::rename(&wt.path, fx.base.join("moved")).unwrap();

        let err = reg.remove_worktree(&p.id, "w1", &owner()).unwrap_err();
        assert!(matches!(err, ProjectError::WorktreeUncertain { .. }));
        // The managed attachment is preserved, and the foreign registration is
        // untouched: the removal was targeted, never a repo-wide prune.
        assert_eq!(reg.get(&p.id).unwrap().worktrees.len(), 1);
        assert!(
            super::super::git::worktree_registered(&repo, &foreign, git::DEFAULT_GIT_TIMEOUT)
                .unwrap()
        );
    }

    #[test]
    fn worktree_creation_refused_when_worktrees_root_escapes_host_root() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        // A worktrees root that is a sibling of the authorized host root, so a
        // path under it is outside the host root.
        let sibling = fx.base.join("outside-wt");
        std::fs::create_dir_all(&sibling).unwrap();
        let store = ProjectStore::new(&fx.base.join("state"));
        let host = HostPolicy {
            allowed_root: Some(
                fx.base
                    .join("ws")
                    .canonicalize()
                    .unwrap_or(fx.base.join("ws")),
            ),
            worktrees_root: Some(sibling),
        };
        // The repository lives under the host root so the project is valid.
        std::fs::create_dir_all(fx.base.join("ws")).unwrap();
        let repo_in = fx.base.join("ws/repo");
        init_repo(&repo_in);
        let mut reg = ProjectRegistry::load(store, host).unwrap();
        let p = reg.create(input("Demo", repo_in), 1).unwrap();
        let _ = repo;
        let err = reg
            .add_worktree(
                &p.id,
                WorktreeInput {
                    name: "w1".into(),
                    owner: owner(),
                    base: None,
                    path: None,
                },
            )
            .unwrap_err();
        assert!(
            matches!(err, ProjectError::PathOutsideHostScope(_)),
            "a worktree outside the host root must be refused, got {err:?}"
        );
        assert!(reg.get(&p.id).unwrap().worktrees.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn add_worktree_keeps_the_intent_when_the_add_times_out_after_creating() {
        use std::os::unix::fs::PermissionsExt;
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        // A post-checkout hook runs after Git has created and registered the
        // checkout; it holds a pipe open past the budget, so the bounded add
        // times out although the worktree already exists.
        let hooks = repo.join(".git/hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let hook = hooks.join("post-checkout");
        std::fs::write(&hook, "#!/bin/sh\nsleep 30 &\necho done\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut reg = fx.registry();
        let p = reg.create(input("Demo", repo.clone()), 1).unwrap();
        reg.set_git_timeout(std::time::Duration::from_millis(600));
        let err = reg
            .add_worktree(
                &p.id,
                WorktreeInput {
                    name: "w1".into(),
                    owner: owner(),
                    base: None,
                    path: None,
                },
            )
            .unwrap_err();
        assert!(
            matches!(err, ProjectError::Git(_)),
            "the add timed out, got {err:?}"
        );
        // The intent is kept, since the checkout may exist: it is not dropped.
        let kept = &reg.get(&p.id).unwrap().worktrees;
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].status, WorktreeStatus::Creating);
        assert!(!kept[0].base_commit.is_empty());

        // On reload the real checkout is confirmed by provenance and promoted.
        let reg2 = fx.registry();
        assert_eq!(
            reg2.get(&p.id).unwrap().worktrees[0].status,
            WorktreeStatus::Active
        );
    }

    #[test]
    fn worktree_is_created_at_the_recorded_commit_not_a_moved_branch() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let mut reg = fx.registry();
        let p = reg.create(input("Demo", repo.clone()), 1).unwrap();
        let wt = reg
            .add_worktree(
                &p.id,
                WorktreeInput {
                    name: "w1".into(),
                    owner: owner(),
                    base: None,
                    path: None,
                },
            )
            .unwrap();
        // The branch advances after the worktree was created.
        raw_git(&repo, &["commit", "-q", "--allow-empty", "-m", "advance"]);
        let moved_tip = super::super::git::resolve_commit(&repo, "main", git::DEFAULT_GIT_TIMEOUT)
            .unwrap()
            .unwrap();

        let head = super::super::git::resolve_commit(&wt.path, "HEAD", git::DEFAULT_GIT_TIMEOUT)
            .unwrap()
            .unwrap();
        assert!(!wt.base_commit.is_empty());
        assert_eq!(
            head, wt.base_commit,
            "the checkout must sit at the commit recorded on the worktree"
        );
        assert_ne!(
            head, moved_tip,
            "the checkout must not follow the branch that moved after creation"
        );
    }

    #[test]
    fn reconcile_does_not_confirm_a_creating_record_of_unknown_provenance() {
        let fx = Fixture::new();
        let repo = fx.repo("repo");
        let id = {
            let mut reg = fx.registry();
            let p = reg.create(input("Demo", repo.clone()), 1).unwrap();
            reg.add_worktree(
                &p.id,
                WorktreeInput {
                    name: "w1".into(),
                    owner: owner(),
                    base: None,
                    path: None,
                },
            )
            .unwrap();
            p.id
        };
        // Rewrite the record to Creating with no recorded starting commit, as a
        // record from before provenance was tracked would be. Provenance cannot
        // be confirmed against the base name (which may have moved), so reconcile
        // must keep the record pending rather than promote it.
        let store = ProjectStore::new(&fx.base.join("state"));
        let mut projects = store.load().unwrap();
        projects[0].worktrees[0].status = WorktreeStatus::Creating;
        projects[0].worktrees[0].base_commit = String::new();
        store.save(&projects).unwrap();

        let reg = fx.registry();
        assert_eq!(
            reg.get(&id).unwrap().worktrees[0].status,
            WorktreeStatus::Creating,
            "an unconfirmed provenance must keep the record pending, not promote it"
        );
    }
}
