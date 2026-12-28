//! Read-only storage accounting for the workspace.
//!
//! Reports how much space the daemon's durable state occupies and how much can
//! be reclaimed by pruning old migration backups. Reclaim itself is a separate,
//! lock-coordinated operation in [`crate::config::prune_migration_backups`]; this
//! module only measures, so the Settings surface can show an inventory without
//! changing anything.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// A measurement of workspace storage.
///
/// `active_bytes` is the total size of the daemon's durable state directory, the
/// journal and the store documents that must not be touched. `reclaimable_bytes`
/// and `reclaimable_count` describe the migration backups that a prune could
/// remove beyond the retained rollback point.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageUsage {
    pub active_bytes: u64,
    pub reclaimable_bytes: u64,
    pub reclaimable_count: u64,
}

/// Measure the active state under `data_dir` and the reclaimable migration
/// backups of `config_path`.
///
/// Both measurements ignore symbolic links rather than following them, so a link
/// planted in the tree never inflates the total or points the scan outside the
/// workspace. A directory that cannot be read contributes nothing rather than
/// failing the whole measurement, because this is an advisory inventory.
pub fn usage(config_path: &Path, data_dir: &Path) -> StorageUsage {
    let active_bytes = dir_size(data_dir);
    let backups = crate::config::migration_backups(config_path).unwrap_or_default();
    let mut reclaimable_bytes = 0;
    for backup in &backups {
        if let Ok(meta) = std::fs::symlink_metadata(backup) {
            reclaimable_bytes += meta.len();
        }
    }
    StorageUsage {
        active_bytes,
        reclaimable_bytes,
        reclaimable_count: backups.len() as u64,
    }
}

/// The total size of the regular files under `dir`, recursively, not following
/// symbolic links. Unreadable entries are skipped.
fn dir_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let file_type = meta.file_type();
        if file_type.is_file() {
            total += meta.len();
        } else if file_type.is_dir() {
            total += dir_size(&path);
        }
        // Symbolic links contribute nothing and are not followed.
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-storage-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn active_size_sums_regular_files_recursively() {
        let root = scratch();
        let data = root.join("daemon-state");
        std::fs::create_dir_all(data.join("sub")).unwrap();
        std::fs::write(data.join("events.jsonl"), b"12345").unwrap();
        std::fs::write(data.join("sub").join("hosts.json"), b"abc").unwrap();
        let config = root.join("config.yaml");
        std::fs::write(&config, b"version: 1\n").unwrap();

        let usage = usage(&config, &data);
        assert_eq!(usage.active_bytes, 8);
        assert_eq!(usage.reclaimable_bytes, 0);
        assert_eq!(usage.reclaimable_count, 0);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn reclaimable_counts_migration_backups_only() {
        let root = scratch();
        let data = root.join("daemon-state");
        std::fs::create_dir_all(&data).unwrap();
        let config = root.join("config.yaml");
        std::fs::write(&config, b"version: 1\n").unwrap();
        // Two migration backups and one unrelated sibling.
        crate::config::migration_backups(&config).unwrap();
        let b1 = root.join("config.yaml.before-migration-aaa");
        let b2 = root.join("config.yaml.before-migration-bbb");
        std::fs::write(&b1, b"1234").unwrap();
        std::fs::write(&b2, b"12").unwrap();
        std::fs::write(root.join("unrelated.txt"), b"xxxxxx").unwrap();

        let usage = usage(&config, &data);
        assert_eq!(usage.reclaimable_count, 2);
        assert_eq!(usage.reclaimable_bytes, 6);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_symlink_in_the_tree_is_not_followed() {
        use std::os::unix::fs::symlink;
        let root = scratch();
        let data = root.join("daemon-state");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("real.json"), b"1234").unwrap();
        let outside = root.join("outside.bin");
        std::fs::write(&outside, b"0123456789").unwrap();
        symlink(&outside, data.join("link.json")).unwrap();
        let config = root.join("config.yaml");
        std::fs::write(&config, b"version: 1\n").unwrap();

        // Only the real file counts; the link's 10-byte target is not followed.
        let usage = usage(&config, &data);
        assert_eq!(usage.active_bytes, 4);
        std::fs::remove_dir_all(&root).ok();
    }
}
