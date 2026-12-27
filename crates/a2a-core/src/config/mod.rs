//! Workspace configuration registry: load, validate, migrate, save.
//!
//! The registry reads `.a2a/config.yaml`, validates it with messages that
//! locate the offending field, versions the schema, migrates older documents
//! with a backup of the original, and writes atomically. Unknown sections are
//! preserved across a load then save. Writes are serialized with the existing
//! writer through a shared `flock(2)` sidecar so a concurrent update is never
//! overwritten.
//!
//! Restoring a pre-migration file: a migration records the backup location in
//! [`MigrationReport::backup_path`] (a sibling named `<config>.before-migration-<id>`,
//! holding the original bytes). To roll back, copy that backup over the
//! configuration path. The backup is kept on success and removed only if the
//! migration itself fails to publish.

mod error;
mod io;
mod migrate;
mod model;

use std::path::{Path, PathBuf};

use serde_yaml::Value;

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
/// Checks the version type and range, that every known section present is a
/// mapping, and the structure of the `workspace` block. A legacy document
/// without a `version` key (version 0) is valid; a version newer than the
/// current schema is rejected. Unknown sections are not constrained.
pub fn validate(cfg: &WorkspaceConfig) -> Result<(), ConfigError> {
    let version = cfg.version()?;
    if version > CURRENT_SCHEMA_VERSION {
        return Err(ConfigError::UnsupportedVersion {
            found: version,
            max: CURRENT_SCHEMA_VERSION,
        });
    }
    for name in model::KNOWN_MAPPING_SECTIONS {
        if let Some(value) = cfg.document().get(*name) {
            if !matches!(value, Value::Mapping(_)) {
                return Err(ConfigError::Validation {
                    path: (*name).to_string(),
                    reason: "must be a mapping".into(),
                });
            }
        }
    }
    cfg.workspace()?;
    Ok(())
}

/// Load a configuration, migrating it to the current version if older.
///
/// A current document is validated and returned unchanged, with no write. An
/// older document is backed up, migrated and written back atomically under the
/// writer lock. Migration is a targeted text edit, so historical scalar values
/// keep their exact meaning. A newer document is rejected without any write.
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
    let preserved_keys: Vec<String> = cfg
        .document()
        .keys()
        .filter_map(|k| k.as_str().map(str::to_string))
        .collect();
    let (migrated_bytes, steps) = migrate::migrate_text(&original, version)?;
    let migrated = parse(&migrated_bytes)?;
    validate(&migrated)?;
    verify_migration(&cfg, &migrated)?;
    let backup_path = persist_migration(path, &original, &migrated_bytes)?;
    Ok(Loaded {
        config: migrated,
        migration: Some(MigrationReport {
            from_version: version,
            to_version: CURRENT_SCHEMA_VERSION,
            steps,
            backup_path,
            preserved_keys,
        }),
    })
}

/// Check a migration result before it is published.
///
/// The migrated document must reach the expected version and leave every other
/// top-level field untouched. This guards against an edit that targets the
/// wrong key (for example `plugin_version`) or leaves the schema unchanged.
fn verify_migration(
    original: &WorkspaceConfig,
    migrated: &WorkspaceConfig,
) -> Result<(), ConfigError> {
    if migrated.version()? != CURRENT_SCHEMA_VERSION {
        return Err(ConfigError::Migration {
            reason: "migration did not set the expected schema version".into(),
        });
    }
    let mut before = original.document().clone();
    let mut after = migrated.document().clone();
    before.remove("version");
    after.remove("version");
    if before != after {
        return Err(ConfigError::Migration {
            reason: "migration changed a field other than version".into(),
        });
    }
    Ok(())
}

/// Atomically write a configuration, preserving the target file mode.
pub fn save_atomic(path: &Path, cfg: &WorkspaceConfig) -> Result<(), ConfigError> {
    let bytes = serialize(cfg)?;
    let _lock = io::FileLock::acquire(path)?;
    let mode = io::target_mode(path);
    let tmp = io::write_temp(path, &bytes, mode)?;
    io::commit(tmp, path)
}

/// Create a new configuration file, refusing to overwrite an existing target.
///
/// Unlike [`save_atomic`], which publishes by replacement and is the update
/// path, this is the exclusive create path: it publishes only if the target
/// does not exist, so two concurrent creations yield exactly one success and
/// the winner's bytes are preserved. An existing target is reported as
/// [`ConfigError::Conflict`]. The parent directory must already exist.
pub fn create_new(path: &Path, cfg: &WorkspaceConfig) -> Result<(), ConfigError> {
    let bytes = serialize(cfg)?;
    io::create_exclusive(path, &bytes)
}

/// Back up the original and replace the target, all under one writer lock.
///
/// Rejects with [`ConfigError::Conflict`] if the target no longer holds the
/// bytes the migration was computed from, so a concurrent writer's update is
/// preserved. The comparison and the rename stay inside the same held lock. On
/// any failure after the backup is taken, the backup is removed so no stale
/// file is left behind.
fn persist_migration(path: &Path, original: &[u8], bytes: &[u8]) -> Result<PathBuf, ConfigError> {
    let _lock = io::FileLock::acquire(path)?;
    if std::fs::read(path)? != original {
        return Err(ConfigError::Conflict {
            reason: "configuration changed before migration could publish".into(),
        });
    }
    let backup = io::write_backup(path, original)?;
    match write_under_lock(path, original, bytes) {
        Ok(()) => Ok(backup),
        Err(err) => {
            let _ = std::fs::remove_file(&backup);
            Err(err)
        }
    }
}

/// Write the migrated bytes, re-checking the target immediately before rename.
///
/// The temporary is removed on every error path, including a failed re-read,
/// so a failure never leaves a stray `.tmp`.
fn write_under_lock(path: &Path, original: &[u8], bytes: &[u8]) -> Result<(), ConfigError> {
    let mode = io::target_mode(path);
    let tmp = io::write_temp(path, bytes, mode)?;
    match std::fs::read(path) {
        Ok(current) if current == original => io::commit(tmp, path),
        Ok(_) => {
            let _ = std::fs::remove_file(&tmp);
            Err(ConfigError::Conflict {
                reason: "configuration changed before migration could publish".into(),
            })
        }
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            Err(ConfigError::Io(err))
        }
    }
}

/// Parse YAML bytes into a top-level mapping.
fn parse(bytes: &[u8]) -> Result<WorkspaceConfig, ConfigError> {
    let value: Value = serde_yaml::from_slice(bytes).map_err(|err| ConfigError::Parse {
        location: err
            .location()
            .map(|l| format!("line {}, column {}", l.line(), l.column()))
            .unwrap_or_else(|| err.to_string()),
    })?;
    match value {
        Value::Mapping(document) => Ok(WorkspaceConfig::from_mapping(document)),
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
    fn malformed_known_section_is_rejected_by_type() {
        let cfg = parse(b"version: 1\nworkspace:\n  root: /r\n  worktrees: /w\n  a2a: /a\n  workflows: /f\nprojects: []\n").unwrap();
        assert!(matches!(
            validate(&cfg),
            Err(ConfigError::Validation { path, .. }) if path == "projects"
        ));
    }

    #[test]
    fn migration_preserves_historical_scalar_text() {
        // Scalars whose meaning differs between YAML readers must survive the
        // migration unchanged at the byte level, which guarantees any reader
        // sees the same values before and after.
        let original =
            b"workspace:\n  root: /ws\nextra:\n  octal: 012\n  exp: 1e3\n  yaml11_octal: 0o12\n";
        let (migrated, steps) = migrate::migrate_text(original, 0).unwrap();
        assert_eq!(steps, vec!["0->1".to_string()]);

        let mut expected = b"version: 1\n".to_vec();
        expected.extend_from_slice(original);
        assert_eq!(migrated, expected, "migration altered original bytes");

        let text = String::from_utf8(migrated).unwrap();
        assert!(text.contains("octal: 012"));
        assert!(text.contains("exp: 1e3"));
        assert!(text.contains("yaml11_octal: 0o12"));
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

    fn sample_config() -> WorkspaceConfig {
        parse(b"version: 1\nworkspace:\n  root: /r\n  worktrees: /w\n  a2a: /a\n  workflows: /f\n")
            .unwrap()
    }

    #[test]
    fn create_new_refuses_an_existing_target() {
        let dir = scratch();
        let target = dir.join("config.yaml");
        create_new(&target, &sample_config()).unwrap();
        // A second create on the same path is a conflict, and the bytes stay.
        let before = std::fs::read(&target).unwrap();
        assert!(matches!(
            create_new(&target, &sample_config()),
            Err(ConfigError::Conflict { .. })
        ));
        assert_eq!(std::fs::read(&target).unwrap(), before);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn concurrent_create_new_yields_exactly_one_success() {
        use std::sync::{Arc, Barrier};
        let dir = scratch();
        let target = Arc::new(dir.join("config.yaml"));
        let barrier = Arc::new(Barrier::new(8));
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let target = Arc::clone(&target);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    // Each racer writes a distinguishable root so the surviving
                    // file identifies the single winner.
                    let cfg = parse(format!("version: 1\nworkspace:\n  root: /r{i}\n  worktrees: /w\n  a2a: /a\n  workflows: /f\n").as_bytes()).unwrap();
                    barrier.wait();
                    create_new(&target, &cfg).is_ok()
                })
            })
            .collect();
        let successes = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .filter(|ok| *ok)
            .count();
        assert_eq!(successes, 1, "exactly one creation must win the race");
        // The surviving file parses and names one of the racers' roots.
        let winner = load(&target).unwrap();
        validate(&winner).unwrap();
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn write_error_on_final_recheck_cleans_temporary() {
        let dir = scratch();
        // The target does not exist, so the re-read before the rename fails.
        let target = dir.join("config.yaml");
        let result = write_under_lock(&target, b"original\n", b"version: 1\n");
        assert!(matches!(result, Err(ConfigError::Io(_))));
        let strays: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(
            strays.is_empty(),
            "temporary left after re-read error: {strays:?}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
