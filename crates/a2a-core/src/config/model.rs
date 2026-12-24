//! Typed view over a workspace configuration document.

use serde_yaml::{Mapping, Value};

use super::error::ConfigError;

/// Current configuration schema version.
pub const CURRENT_SCHEMA_VERSION: u32 = 1;

/// Top-level sections that must be mappings when present, matching the
/// historical `config.yaml` contract. Unknown sections are preserved as-is.
pub(crate) const KNOWN_MAPPING_SECTIONS: &[&str] = &[
    "workspace",
    "outline",
    "tracker",
    "projects",
    "agents",
    "defaults",
    "herdr",
    "orchestration",
    "review_modes",
    "git",
    "logging",
];

/// A loaded `config.yaml`, preserving every section without loss.
///
/// The whole top-level mapping is kept so unknown sections survive a
/// load then save round trip unchanged. Typed access is provided by the
/// methods, which locate the offending field on failure.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkspaceConfig {
    document: Mapping,
}

/// The typed `workspace` block.
#[derive(Debug, Clone, PartialEq)]
pub struct Workspace {
    pub root: String,
    pub worktrees: String,
    pub a2a: String,
    pub workflows: String,
}

impl WorkspaceConfig {
    /// Wrap an already-parsed top-level mapping.
    pub(crate) fn from_mapping(document: Mapping) -> Self {
        Self { document }
    }

    /// Borrow the full top-level document.
    pub fn document(&self) -> &Mapping {
        &self.document
    }

    /// Resolve the schema version.
    ///
    /// A missing `version` key is the pre-versioned legacy format and resolves
    /// to `0`. A present `version` that is null or not a non-negative integer
    /// is a validation error, never treated as absent.
    pub fn version(&self) -> Result<u32, ConfigError> {
        match self.document.get("version") {
            None => Ok(0),
            Some(Value::Null) => Err(ConfigError::Validation {
                path: "version".into(),
                reason: "must be an integer, found null".into(),
            }),
            Some(Value::Number(n)) => {
                n.as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| ConfigError::Validation {
                        path: "version".into(),
                        reason: "must be a non-negative integer".into(),
                    })
            }
            Some(_) => Err(ConfigError::Validation {
                path: "version".into(),
                reason: "must be an integer".into(),
            }),
        }
    }

    /// Resolve and type-check the `workspace` block and its paths.
    pub fn workspace(&self) -> Result<Workspace, ConfigError> {
        let block = match self.document.get("workspace") {
            Some(Value::Mapping(m)) => m,
            Some(_) => {
                return Err(ConfigError::Validation {
                    path: "workspace".into(),
                    reason: "must be a mapping".into(),
                })
            }
            None => {
                return Err(ConfigError::Validation {
                    path: "workspace".into(),
                    reason: "is required".into(),
                })
            }
        };
        Ok(Workspace {
            root: path_field(block, "root")?,
            worktrees: path_field(block, "worktrees")?,
            a2a: path_field(block, "a2a")?,
            workflows: path_field(block, "workflows")?,
        })
    }
}

/// Read a required, non-empty string path from the `workspace` block.
fn path_field(block: &Mapping, name: &str) -> Result<String, ConfigError> {
    match block.get(name) {
        Some(Value::String(s)) if !s.is_empty() => Ok(s.clone()),
        Some(Value::String(_)) => Err(ConfigError::Validation {
            path: format!("workspace.{name}"),
            reason: "must not be empty".into(),
        }),
        Some(_) => Err(ConfigError::Validation {
            path: format!("workspace.{name}"),
            reason: "must be a string".into(),
        }),
        None => Err(ConfigError::Validation {
            path: format!("workspace.{name}"),
            reason: "is required".into(),
        }),
    }
}
