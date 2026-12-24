//! Workspace configuration registry: load, validate, migrate, save.
//!
//! The registry reads `.a2a/config.yaml`, validates it with messages that
//! locate the offending field, versions the schema, migrates older documents
//! with a backup of the original, and writes atomically. Unknown sections are
//! preserved across a load then save. Writes are serialized with the existing
//! writer through a shared `flock(2)` sidecar so a concurrent update is never
//! overwritten.

mod error;
mod io;
mod migrate;
mod model;

use std::path::{Path, PathBuf};

pub use error::ConfigError;
pub use migrate::MigrationReport;
pub use model::{Workspace, WorkspaceConfig, CURRENT_SCHEMA_VERSION};

/// A load result, carrying a migration report when the document was upgraded.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub config: WorkspaceConfig,
    pub migration: Option<MigrationReport>,
}

/// Parse a configuration file into a document, without deep validation.
///
/// Fails if the file cannot be read, is not well-formed YAML, or its
/// top-level document is not a mapping.
pub fn load(path: &Path) -> Result<WorkspaceConfig, ConfigError> {
    let bytes = std::fs::read(path)?;
    parse(&bytes)
}

/// Validate a loaded configuration.
///
/// Checks the version type and range and the structure of the `workspace`
/// block. A legacy document without a `version` key (version 0) is valid; a
/// version newer than the current schema is rejected.
pub fn validate(cfg: &WorkspaceConfig) -> Result<(), ConfigError> {
    let version = cfg.version()?;
    if version > CURRENT_SCHEMA_VERSION {
        return Err(ConfigError::UnsupportedVersion {
            found: version,
            max: CURRENT_SCHEMA_VERSION,
        });
    }
    cfg.workspace()?;
    Ok(())
}

/// Load a configuration, migrating it to the current version if older.
///
/// A current document is validated and returned unchanged, with no write. An
/// older document is migrated, validated, backed up and written back
/// atomically under the writer lock. A newer document is rejected without any
/// write.
pub fn load_or_migrate(path: &Path) -> Result<Loaded, ConfigError> {
    let original = std::fs::read(path)?;
    let cfg = parse(&original)?;
    let version = cfg.version()?;
    if version > CURRENT_SCHEMA_VERSION {
        return Err(ConfigError::UnsupportedVersion {
            found: version,
            max: CURRENT_SCHEMA_VERSION,
        });
    }
    if version == CURRENT_SCHEMA_VERSION {
        validate(&cfg)?;
        return Ok(Loaded {
            config: cfg,
            migration: None,
        });
    }
    let migrated = migrate::migrate_to_current(&cfg, version)?;
    validate(&migrated.config)?;
    let bytes = serialize(&migrated.config)?;
    let backup_path = persist_migration(path, &original, &bytes)?;
    Ok(Loaded {
        config: migrated.config,
        migration: Some(MigrationReport {
            from_version: version,
            to_version: CURRENT_SCHEMA_VERSION,
            steps: migrated.steps,
            backup_path,
            preserved_keys: migrated.preserved_keys,
        }),
    })
}

/// Atomically write a configuration, preserving the target file mode.
pub fn save_atomic(path: &Path, cfg: &WorkspaceConfig) -> Result<(), ConfigError> {
    let bytes = serialize(cfg)?;
    let _lock = io::FileLock::acquire(path)?;
    let mode = io::target_mode(path);
    let tmp = io::write_temp(path, &bytes, mode)?;
    io::commit(tmp, path)
}

/// Back up the original and replace the target, all under one writer lock.
///
/// Rejects with [`ConfigError::Conflict`] if the target no longer holds the
/// bytes the migration was computed from, so a concurrent writer's update is
/// preserved. The comparison and the rename stay inside the same held lock.
fn persist_migration(path: &Path, original: &[u8], bytes: &[u8]) -> Result<PathBuf, ConfigError> {
    let _lock = io::FileLock::acquire(path)?;
    if std::fs::read(path)? != original {
        return Err(ConfigError::Conflict {
            reason: "configuration changed before migration could publish".into(),
        });
    }
    let backup = io::write_backup(path, original)?;
    let mode = io::target_mode(path);
    let tmp = io::write_temp(path, bytes, mode)?;
    if std::fs::read(path)? != original {
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(&backup);
        return Err(ConfigError::Conflict {
            reason: "configuration changed before migration could publish".into(),
        });
    }
    io::commit(tmp, path)?;
    Ok(backup)
}

/// Parse YAML bytes into a top-level mapping.
fn parse(bytes: &[u8]) -> Result<WorkspaceConfig, ConfigError> {
    let value: serde_yaml::Value =
        serde_yaml::from_slice(bytes).map_err(|err| ConfigError::Parse {
            location: err
                .location()
                .map(|l| format!("line {}, column {}", l.line(), l.column()))
                .unwrap_or_else(|| err.to_string()),
        })?;
    match value {
        serde_yaml::Value::Mapping(document) => Ok(WorkspaceConfig::from_mapping(document)),
        _ => Err(ConfigError::Parse {
            location: "top-level document must be a mapping".into(),
        }),
    }
}

/// Serialize a configuration document to YAML bytes.
fn serialize(cfg: &WorkspaceConfig) -> Result<Vec<u8>, ConfigError> {
    serde_yaml::to_string(cfg.document())
        .map(String::into_bytes)
        .map_err(|err| ConfigError::Migration {
            reason: err.to_string(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-config-reg-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_version_is_legacy_zero() {
        let cfg = parse(b"workspace:\n  root: /r\n").unwrap();
        assert_eq!(cfg.version().unwrap(), 0);
    }

    #[test]
    fn null_version_is_a_validation_error() {
        let cfg = parse(b"version: null\nworkspace:\n  root: /r\n").unwrap();
        assert!(matches!(
            cfg.version(),
            Err(ConfigError::Validation { path, .. }) if path == "version"
        ));
    }

    #[test]
    fn wrong_typed_version_is_a_validation_error() {
        let cfg = parse(b"version: notanumber\nworkspace:\n  root: /r\n").unwrap();
        assert!(matches!(
            cfg.version(),
            Err(ConfigError::Validation { path, .. }) if path == "version"
        ));
    }

    #[test]
    fn migration_conflict_preserves_concurrent_update() {
        let dir = scratch();
        let target = dir.join("config.yaml");
        // On disk the file already differs from the bytes the migration read.
        std::fs::write(&target, b"version: 1\nconcurrent: true\n").unwrap();
        let result = persist_migration(&target, b"legacy: true\n", b"version: 1\n");
        assert!(matches!(result, Err(ConfigError::Conflict { .. })));
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"version: 1\nconcurrent: true\n",
            "concurrent update was overwritten"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn migration_persist_writes_and_backs_up() {
        let dir = scratch();
        let target = dir.join("config.yaml");
        let original = b"legacy: true\n";
        std::fs::write(&target, original).unwrap();
        let backup = persist_migration(&target, original, b"version: 1\nlegacy: true\n").unwrap();
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"version: 1\nlegacy: true\n"
        );
        assert_eq!(std::fs::read(&backup).unwrap(), original);
        std::fs::remove_dir_all(&dir).ok();
    }
}
