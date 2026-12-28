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
