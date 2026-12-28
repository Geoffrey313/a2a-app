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

/// The infix an `io::write_backup` file carries between the configuration file
/// name and its unique suffix. A sibling of the configuration whose name starts
/// with `<config file name>` followed by this infix is a migration backup.
const MIGRATION_BACKUP_INFIX: &str = ".before-migration-";

/// The outcome of a migration-backup prune.
///
/// `removed` and `kept` name the backups by path; `freed_bytes` is the size of
/// the removed files; `skipped` names candidates that could not be confirmed as
/// a regular backup file or could not be removed, and were therefore left in
/// place.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneReport {
    pub removed: Vec<PathBuf>,
    pub kept: Vec<PathBuf>,
    pub skipped: Vec<PathBuf>,
    pub freed_bytes: u64,
}

/// The prefix a migration backup of `config_path` carries: the configuration
/// file name followed by [`MIGRATION_BACKUP_INFIX`].
fn backup_prefix(config_path: &Path) -> Option<String> {
    config_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|name| format!("{name}{MIGRATION_BACKUP_INFIX}"))
}

/// Whether `name` is the name of a migration backup of a configuration with the
/// given prefix: the prefix followed by the unique identifier
/// [`io::write_backup`] appends. Only the identifier family the migration
/// produces is recognized, so a sibling that merely starts with the prefix, such
/// as a manual copy, is not treated as a backup and never becomes a prune
/// candidate or a kept rollback point.
fn is_backup_family(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .map(|id| uuid::Uuid::parse_str(id).is_ok())
        .unwrap_or(false)
}

/// Whether `entry` is a regular file (not a symbolic link) whose name marks it
/// as a migration backup of a configuration with the given name prefix.
///
/// The check is on the unfollowed entry (`symlink_metadata`), so a symbolic link
/// placed under a backup name is rejected rather than followed, including a link
/// that points back inside the workspace. The name must be the exact family the
/// migration produces (prefix plus a parseable identifier), not merely the
/// prefix.
fn is_migration_backup(path: &Path, prefix: &str) -> bool {
    let is_family = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|name| is_backup_family(name, prefix))
        .unwrap_or(false);
    if !is_family {
        return false;
    }
    std::fs::symlink_metadata(path)
        .map(|meta| meta.file_type().is_file())
        .unwrap_or(false)
}

/// List the migration-backup siblings of `config_path` that are regular files.
///
/// A backup is a sibling named `<config file name><infix><id>`, the name
/// [`io::write_backup`] publishes. An entry that is a symbolic link or not a
/// regular file is skipped: a backup is only ever created as a private regular
/// file, so anything else under the name is not one. This is a read-only listing
/// and takes no lock.
pub fn migration_backups(config_path: &Path) -> Result<Vec<PathBuf>, ConfigError> {
    let Some(prefix) = backup_prefix(config_path) else {
        return Ok(Vec::new());
    };
    let Some(dir) = config_path.parent() else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if is_migration_backup(&path, &prefix) {
            found.push(path);
        }
    }
    Ok(found)
}

/// The migration backups of `config_path`, newest first by modification time.
///
/// An entry whose time cannot be read sorts oldest, so it is treated as a prune
/// candidate rather than a retained rollback point.
fn sorted_backups(config_path: &Path) -> Vec<PathBuf> {
    let mut backups = migration_backups(config_path).unwrap_or_default();
    backups.sort_by_key(|p| std::cmp::Reverse(mtime(p)));
    backups
}

/// The migration backups a prune would reclaim, keeping the `retention` most
/// recent as rollback points.
///
/// Read-only and lock-free, for an inventory that must match the authoritative
/// prune: the same family, the same newest-first retention. The prune repeats
/// the selection under the writer lock before removing anything, so the measured
/// set and the removed set agree for a single backup, for several, and after a
/// prune has already run.
pub fn reclaimable_backups(config_path: &Path, retention: usize) -> Vec<PathBuf> {
    sorted_backups(config_path)
        .into_iter()
        .skip(retention)
        .collect()
}

/// Reclaim migration backups of `config_path`, keeping the `retention` most
/// recent as rollback points.
///
/// The prune runs under the same writer lock as a migration, so no migration can
/// be mid-way publishing or removing a transient backup while the set is read: a
/// failed migration has already removed its own backup under this lock, and the
/// most recent surviving backup is a genuine rollback point. The backups are
/// ordered newest first by modification time; the first `retention` are kept and
/// each remaining one is removed only after a fresh symlink-rejecting check
/// confirms it is still the regular backup file it was, and its size is counted
/// toward the reclaimed bytes. A candidate that cannot be confirmed or removed is
/// left in place and reported as skipped.
pub fn prune_migration_backups(
    config_path: &Path,
    retention: usize,
) -> Result<PruneReport, ConfigError> {
    let Some(prefix) = backup_prefix(config_path) else {
        return Ok(PruneReport::default());
    };
    let Some(dir) = config_path.parent() else {
        return Ok(PruneReport::default());
    };
    let _lock = io::FileLock::acquire(config_path)?;

    let mut report = PruneReport::default();
    // Partition the prefix-matching siblings under the held lock. A confirmed
    // family member (a regular file whose suffix is the migration identifier) is
    // a candidate; anything else that merely shares the prefix (a symbolic link,
    // a directory, a neighbour whose suffix is not the identifier) is uncertain
    // and left in place, reported as skipped. This keeps a manual copy or a
    // planted link out of both the removed and the kept rollback set.
    let mut family = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.starts_with(&prefix) {
            continue;
        }
        if is_migration_backup(&path, &prefix) {
            family.push(path);
        } else {
            report.skipped.push(path);
        }
    }
    // Newest first by modification time, so the retained rollback points are the
    // most recent. An entry whose time cannot be read sorts oldest, so it is a
    // prune candidate rather than a kept one.
    family.sort_by_key(|p| std::cmp::Reverse(mtime(p)));

    for (index, path) in family.into_iter().enumerate() {
        if index < retention {
            report.kept.push(path);
            continue;
        }
        // Re-check immediately before removal, under the held lock, so a link
        // swapped in after the listing is still refused.
        let size = match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_file() && is_migration_backup(&path, &prefix) => {
                meta.len()
            }
            _ => {
                report.skipped.push(path);
                continue;
            }
        };
        match std::fs::remove_file(&path) {
            Ok(()) => {
                report.freed_bytes += size;
                report.removed.push(path);
            }
            Err(_) => report.skipped.push(path),
        }
    }
    Ok(report)
}

/// The modification time of `path`, or the epoch when it cannot be read.
fn mtime(path: &Path) -> std::time::SystemTime {
    std::fs::symlink_metadata(path)
        .and_then(|m| m.modified())
        .unwrap_or(std::time::UNIX_EPOCH)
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

    /// Create a migration backup next to `target` holding `bytes`, with a short
    /// pause so its modification time is strictly later than any earlier one.
    fn make_backup(target: &Path, bytes: &[u8]) -> PathBuf {
        std::thread::sleep(std::time::Duration::from_millis(10));
        io::write_backup(target, bytes).unwrap()
    }

    #[test]
    fn prune_keeps_the_newest_rollback_point_and_removes_older_backups() {
        let dir = scratch();
        let target = dir.join("config.yaml");
        std::fs::write(&target, b"version: 1\n").unwrap();
        let oldest = make_backup(&target, b"v: a\n");
        let middle = make_backup(&target, b"v: bb\n");
        let newest = make_backup(&target, b"v: ccc\n");

        let report = prune_migration_backups(&target, 1).unwrap();
        assert_eq!(report.kept, vec![newest.clone()]);
        assert!(report.removed.contains(&oldest));
        assert!(report.removed.contains(&middle));
        assert!(newest.exists(), "the rollback point must be kept");
        assert!(!oldest.exists());
        assert!(!middle.exists());
        // The bytes of the two removed backups are reported as reclaimed.
        assert_eq!(
            report.freed_bytes,
            (b"v: a\n".len() + b"v: bb\n".len()) as u64
        );
        // The configuration itself is never touched by a prune.
        assert_eq!(std::fs::read(&target).unwrap(), b"version: 1\n");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn prune_keeps_every_backup_when_fewer_than_retention() {
        let dir = scratch();
        let target = dir.join("config.yaml");
        std::fs::write(&target, b"version: 1\n").unwrap();
        let only = make_backup(&target, b"v: a\n");
        // A single backup is the sole rollback point; retention keeps it.
        let report = prune_migration_backups(&target, 1).unwrap();
        assert_eq!(report.kept, vec![only.clone()]);
        assert!(report.removed.is_empty());
        assert_eq!(report.freed_bytes, 0);
        assert!(only.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn prune_refuses_a_symlink_planted_under_a_backup_name() {
        use std::os::unix::fs::symlink;
        let dir = scratch();
        let target = dir.join("config.yaml");
        std::fs::write(&target, b"version: 1\n").unwrap();
        // The newest real backup is the rollback point to keep.
        let kept = make_backup(&target, b"v: real\n");
        // An attacker-planted older link, named exactly like a family backup (a
        // real identifier), points at a sensitive internal file. It must be
        // refused, never followed and removed as if it were the backup it names.
        let sensitive = dir.join("sensitive.txt");
        std::fs::write(&sensitive, b"keep me\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        let link = dir.join(format!(
            "config.yaml.before-migration-{}",
            uuid::Uuid::new_v4()
        ));
        symlink(&sensitive, &link).unwrap();

        // The link is not a regular file, so it is never a reclaim candidate: it
        // is left exactly as placed and reported as skipped, not removed.
        let report = prune_migration_backups(&target, 1).unwrap();
        assert!(report.kept.contains(&kept));
        assert!(!report.removed.contains(&link));
        assert!(report.skipped.contains(&link));
        assert!(link.symlink_metadata().is_ok(), "the link was removed");
        assert_eq!(
            std::fs::read(&sensitive).unwrap(),
            b"keep me\n",
            "the link target was touched"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn prune_leaves_a_neighbour_named_file_in_place() {
        let dir = scratch();
        let target = dir.join("config.yaml");
        std::fs::write(&target, b"version: 1\n").unwrap();
        // One genuine family backup, the sole rollback point.
        let real = make_backup(&target, b"v: real\n");
        // A regular file that only shares the backup prefix: a manual copy whose
        // suffix is not the migration identifier. It is uncertain, so it is left
        // in place and reported, never a prune candidate and never a rollback
        // point that could displace the genuine backup.
        let neighbour = dir.join("config.yaml.before-migration-manual-copy");
        std::fs::write(&neighbour, b"not a real backup").unwrap();

        let report = prune_migration_backups(&target, 1).unwrap();
        assert_eq!(report.kept, vec![real.clone()]);
        assert!(report.removed.is_empty());
        assert!(report.skipped.contains(&neighbour));
        assert!(neighbour.exists(), "the neighbour file was removed");
        assert!(real.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn prune_waits_for_the_configuration_writer_lock() {
        use std::sync::mpsc;
        let dir = scratch();
        let target = dir.join("config.yaml");
        std::fs::write(&target, b"version: 1\n").unwrap();
        let older = make_backup(&target, b"v: a\n");
        let newest = make_backup(&target, b"v: bb\n");
        // Hold the same writer lock a migration takes. A prune must not proceed
        // while the lock is held, so it cannot race a migration mid-publish.
        let lock = io::FileLock::acquire(&target).unwrap();

        let (tx, rx) = mpsc::channel();
        let target_thread = target.clone();
        let handle = std::thread::spawn(move || {
            let report = prune_migration_backups(&target_thread, 1).unwrap();
            tx.send(()).unwrap();
            report
        });
        // While the lock is held the prune is blocked: no completion arrives.
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "the prune ran while the writer lock was held"
        );
        // Releasing the lock lets the prune complete; it keeps the newest
        // rollback and removes the older backup.
        drop(lock);
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        let report = handle.join().unwrap();
        assert_eq!(report.kept, vec![newest.clone()]);
        assert!(report.removed.contains(&older));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_failed_migration_removes_its_own_backup_and_prune_keeps_the_prior_rollback() {
        let dir = scratch();
        let target = dir.join("config.yaml");
        std::fs::write(&target, b"version: 1\n").unwrap();
        // A prior successful migration left a rollback backup.
        let rollback = make_backup(&target, b"legacy: true\n");
        // A later migration fails to publish: persist_migration rejects it as a
        // conflict (the on-disk bytes differ from what it read) and removes the
        // transient backup it took, under the writer lock.
        let before = migration_backups(&target).unwrap().len();
        let failed = persist_migration(&target, b"stale-read\n", b"version: 1\nx: 1\n");
        assert!(matches!(failed, Err(ConfigError::Conflict { .. })));
        assert_eq!(
            migration_backups(&target).unwrap().len(),
            before,
            "a failed migration must leave no extra backup"
        );
        // The prune, running under the same lock, keeps the surviving rollback.
        let report = prune_migration_backups(&target, 1).unwrap();
        assert_eq!(report.kept, vec![rollback.clone()]);
        assert!(report.removed.is_empty());
        assert!(rollback.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn migration_backups_lists_only_regular_backup_siblings() {
        let dir = scratch();
        let target = dir.join("config.yaml");
        std::fs::write(&target, b"version: 1\n").unwrap();
        let backup = io::write_backup(&target, b"v: a\n").unwrap();
        // An unrelated sibling and the lock file are not backups.
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        let found = migration_backups(&target).unwrap();
        assert_eq!(found, vec![backup]);
        std::fs::remove_dir_all(&dir).ok();
    }
}
