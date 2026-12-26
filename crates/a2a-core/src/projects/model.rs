//! Project domain types: a project binding a Git repository and base branch,
//! its provider bindings constrained to a declared scope, and the worktrees
//! attached to a flow or a ticket.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Schema version of a persisted project registry document.
pub const PROJECT_SCHEMA_VERSION: u32 = 1;

/// Category of an external provider a project may bind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    Specs,
    Git,
    Tracker,
    Model,
}

/// A binding to one external provider, by its identifier and category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderBinding {
    pub provider_id: String,
    pub kind: ProviderKind,
}

/// The providers a project is permitted to bind. A binding whose provider is
/// not listed here is out of scope and refused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectScope {
    pub allowed_providers: Vec<String>,
}

impl ProjectScope {
    /// Whether a provider identifier is within this scope.
    pub fn permits(&self, provider_id: &str) -> bool {
        self.allowed_providers.iter().any(|p| p == provider_id)
    }
}

/// What a worktree is attached to: a worktree belongs to a flow or a ticket,
/// never to a project alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerKind {
    Flow,
    Ticket,
}

/// The owner a worktree is attached to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeOwner {
    pub kind: OwnerKind,
    pub id: String,
}

/// Lifecycle status of a tracked worktree. The intermediate states record a
/// durable intent written before the matching Git effect, so a crash between
/// the store write and the Git command leaves a recoverable trace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeStatus {
    /// Intent persisted, `git worktree add` not yet confirmed.
    Creating,
    /// Checkout present and confirmed.
    Active,
    /// Removal intent persisted, `git worktree remove` not yet confirmed.
    Removing,
}

/// A worktree tracked by the registry: where it lives, what ref it checks out,
/// who owns it and its lifecycle status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Worktree {
    pub name: String,
    pub path: PathBuf,
    pub base: String,
    /// The commit the base resolved to when the worktree was created. Recovery
    /// confirms provenance against this fixed commit, not the base name, which
    /// may have moved since. Empty when unknown (a record from before this
    /// field), in which case provenance cannot be confirmed.
    #[serde(default)]
    pub base_commit: String,
    pub owner: WorktreeOwner,
    pub status: WorktreeStatus,
}

/// A project: a Git repository, a validated base branch, provider bindings
/// limited to a scope, and the worktrees attached to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub repository: PathBuf,
    pub base_branch: String,
    #[serde(default)]
    pub scope: ProjectScope,
    #[serde(default)]
    pub bindings: Vec<ProviderBinding>,
    #[serde(default)]
    pub worktrees: Vec<Worktree>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

impl Project {
    /// Find a tracked worktree by name.
    pub fn worktree(&self, name: &str) -> Option<&Worktree> {
        self.worktrees.iter().find(|w| w.name == name)
    }

    /// Whether any worktree record is still tracked (any status).
    pub fn has_worktrees(&self) -> bool {
        !self.worktrees.is_empty()
    }
}

/// A validated handoff from the Projects screen to the New Flow entry: the
/// identifiers a flow start needs, after the project passed service validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchIntent {
    pub project_id: String,
    pub repository: PathBuf,
    pub base_branch: String,
}

/// A project operation rejected by the service. Each variant carries enough to
/// render a message locating the cause.
#[derive(Debug, Error)]
pub enum ProjectError {
    #[error("project {0} not found")]
    NotFound(String),
    #[error("project name must not be empty")]
    NameEmpty,
    #[error("repository path does not exist: {0}")]
    RepositoryNotFound(PathBuf),
    #[error("path is not a Git repository: {0}")]
    NotAGitRepository(PathBuf),
    #[error("base branch '{branch}' does not exist in {repository}")]
    BaseBranchMissing { repository: PathBuf, branch: String },
    #[error("provider '{provider_id}' is outside the project scope")]
    ProviderOutOfScope { provider_id: String },
    #[error("path is outside the authorized host root: {0}")]
    PathOutsideHostScope(PathBuf),
    #[error("a worktree named '{0}' already exists for this project")]
    WorktreeExists(String),
    #[error("worktree '{0}' not found for this project")]
    WorktreeNotFound(String),
    #[error("a Git worktree already exists at {0} and is not tracked by this project")]
    WorktreeForeign(PathBuf),
    #[error("worktree '{name}' is attached to a different owner")]
    WorktreeOwnerMismatch { name: String },
    #[error("worktree '{name}' has uncommitted or ignored changes and was preserved")]
    WorktreeModified { name: String },
    #[error("worktree '{name}' is in an uncertain Git state and needs reconciliation: {detail}")]
    WorktreeUncertain { name: String, detail: String },
    #[error("project {0} still has attached worktrees; remove them first")]
    ProjectHasActiveWorktrees(String),
    #[error("cannot change the repository or base branch while worktrees are attached")]
    RepositoryLockedByWorktrees,
    #[error("git error: {0}")]
    Git(String),
    #[error("registry persistence error: {0}")]
    Store(String),
}
