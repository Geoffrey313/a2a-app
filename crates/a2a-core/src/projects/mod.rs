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
