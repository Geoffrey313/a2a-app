//! Application-managed projects: a Git repository with a validated base branch,
//! provider bindings limited to a scope, and worktrees attached to a flow or a
//! ticket. The registry validates preconditions, enforces provider and host
//! permissions and owns a crash-safe worktree lifecycle, persisting to a
//! dedicated JSON store separate from the workspace configuration.

mod git;
mod model;
mod store;

pub use model::{
    LaunchIntent, OwnerKind, Project, ProjectError, ProjectScope, ProviderBinding, ProviderKind,
    Worktree, WorktreeOwner, WorktreeStatus, PROJECT_SCHEMA_VERSION,
};
pub use store::{
    HostPolicy, ProjectInput, ProjectPatch, ProjectRegistry, ProjectStore, WorktreeInput,
};

use std::path::Path;
use std::time::Duration;

/// Resolve a revision to its canonical commit id in `repo`, or `None` when it
/// does not resolve. Exposes the internal Git helper so the review subsystem
/// can confirm a submitted or audited commit is a real object in the run's
/// repository, returning the full canonical SHA rather than the reference text.
pub fn resolve_commit(
    repo: &Path,
    rev: &str,
    timeout: Duration,
) -> Result<Option<String>, ProjectError> {
    git::resolve_commit(repo, rev, timeout)
}

/// Whether `path` is the working tree of a Git repository. Exposes the internal
/// helper so the review subsystem can reconcile a run's worktree evidence.
pub fn is_git_repository(path: &Path, timeout: Duration) -> bool {
    git::is_git_repository(path, timeout)
}

/// Whether a local branch exists in `repo`. Exposes the internal helper so the
/// review subsystem can reconcile a run's base-branch evidence.
pub fn branch_exists(repo: &Path, branch: &str, timeout: Duration) -> bool {
    git::branch_exists(repo, branch, timeout)
}

/// Whether `ancestor` is an ancestor of (or equal to) `descendant`, evaluated in
/// `cwd`. Exposes the internal helper so the review subsystem can confirm a
/// run's base still descends into its branch.
pub fn is_ancestor(
    cwd: &Path,
    ancestor: &str,
    descendant: &str,
    timeout: Duration,
) -> Result<bool, ProjectError> {
    git::is_ancestor(cwd, ancestor, descendant, timeout)
}

/// The checked-out branch of the work tree at `repo`, or `None` when the head is
/// detached. Exposes the internal helper so the review subsystem can confirm a
/// run's worktree is on the branch it recorded.
pub fn current_branch(repo: &Path, timeout: Duration) -> Option<String> {
    git::current_branch(repo, timeout)
}

/// Whether `path` is a worktree registered in `repo`. Exposes the internal
/// helper so the review subsystem can confirm a run's recorded worktree belongs
/// to the expected repository.
pub fn worktree_registered(
    repo: &Path,
    path: &Path,
    timeout: Duration,
) -> Result<bool, ProjectError> {
    git::worktree_registered(repo, path, timeout)
}
