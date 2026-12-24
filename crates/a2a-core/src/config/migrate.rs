//! Upward migration of legacy configuration documents.

use std::path::PathBuf;

use serde_yaml::{Mapping, Value};

use super::error::ConfigError;
use super::model::{WorkspaceConfig, CURRENT_SCHEMA_VERSION};

/// Outcome of a migration, including where the original was backed up.
#[derive(Debug, Clone, PartialEq)]
pub struct MigrationReport {
    pub from_version: u32,
    pub to_version: u32,
    pub steps: Vec<String>,
    pub backup_path: PathBuf,
    pub preserved_keys: Vec<String>,
}

/// Migrated document, the ordered step names, and the original top-level keys.
pub(crate) struct Migrated {
    pub config: WorkspaceConfig,
    pub steps: Vec<String>,
    pub preserved_keys: Vec<String>,
}

/// Apply every migration step from `from_version` up to the current version.
pub(crate) fn migrate_to_current(
    cfg: &WorkspaceConfig,
    from_version: u32,
) -> Result<Migrated, ConfigError> {
    let preserved_keys: Vec<String> = cfg
        .document()
        .keys()
        .filter_map(|k| k.as_str().map(str::to_string))
        .collect();
    let mut document = cfg.document().clone();
    let mut steps = Vec::new();
    let mut version = from_version;
    while version < CURRENT_SCHEMA_VERSION {
        match version {
            0 => {
                document = migrate_0_to_1(document);
                steps.push("0->1".to_string());
                version = 1;
            }
            other => {
                return Err(ConfigError::Migration {
                    reason: format!("no migration step from version {other}"),
                })
            }
        }
    }
    Ok(Migrated {
        config: WorkspaceConfig::from_mapping(document),
        steps,
        preserved_keys,
    })
}

/// Add `version: 1` at the front, preserving all other keys and values.
fn migrate_0_to_1(document: Mapping) -> Mapping {
    let mut migrated = Mapping::new();
    migrated.insert(Value::String("version".into()), Value::Number(1u64.into()));
    for (key, value) in document {
        if key.as_str() == Some("version") {
            continue;
        }
        migrated.insert(key, value);
    }
    migrated
}
