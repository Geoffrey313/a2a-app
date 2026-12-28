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
/// and `reclaimable_count` describe only the migration backups that a prune with
/// the same retention would actually remove, so the inventory the operator sees
/// matches what reclaiming frees: with a single backup kept as the rollback
/// point, nothing is reclaimable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageUsage {
    pub active_bytes: u64,
    pub reclaimable_bytes: u64,
    pub reclaimable_count: u64,
}

/// Measure the active state under `data_dir` and the migration backups of
/// `config_path` that a prune keeping `retention` rollback points would remove.
///
/// The reclaimable set is exactly [`crate::config::reclaimable_backups`], the
/// same family and retention the prune uses, so the announced count and size
/// never promise a reclaim the prune would not perform. Both measurements ignore
/// symbolic links rather than following them, so a link planted in the tree
/// never inflates the total or points the scan outside the workspace. A
/// directory that cannot be read contributes nothing rather than failing the
/// whole measurement, because this is an advisory inventory.
pub fn usage(config_path: &Path, data_dir: &Path, retention: usize) -> StorageUsage {
    let active_bytes = dir_size(data_dir);
    let reclaimable = crate::config::reclaimable_backups(config_path, retention);
    let mut reclaimable_bytes = 0;
    for backup in &reclaimable {
        if let Ok(meta) = std::fs::symlink_metadata(backup) {
            reclaimable_bytes += meta.len();
        }
    }
    StorageUsage {
        active_bytes,
        reclaimable_bytes,
        reclaimable_count: reclaimable.len() as u64,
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

    /// A migration-backup sibling of `config` named with a real identifier and
    /// holding `bytes`, with a short pause so modification times order siblings.
    fn backup(config: &Path, bytes: &[u8]) -> PathBuf {
        std::thread::sleep(std::time::Duration::from_millis(10));
        let name = format!(
            "{}.before-migration-{}",
            config.file_name().unwrap().to_str().unwrap(),
            uuid::Uuid::new_v4()
        );
        let path = config.with_file_name(name);
        std::fs::write(&path, bytes).unwrap();
        path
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

        let usage = usage(&config, &data, 1);
        assert_eq!(usage.active_bytes, 8);
        assert_eq!(usage.reclaimable_bytes, 0);
        assert_eq!(usage.reclaimable_count, 0);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn reclaimable_is_the_family_beyond_retention_only() {
        let root = scratch();
        let data = root.join("daemon-state");
        std::fs::create_dir_all(&data).unwrap();
        let config = root.join("config.yaml");
        std::fs::write(&config, b"version: 1\n").unwrap();
        // One unrelated sibling and a neighbour sharing only the prefix are never
        // counted; only genuine family backups are.
        std::fs::write(root.join("unrelated.txt"), b"xxxxxx").unwrap();
        std::fs::write(root.join("config.yaml.before-migration-copy"), b"zzzz").unwrap();

        // A single backup is the retained rollback point, so nothing is
        // reclaimable even though a backup exists.
        let _oldest = backup(&config, b"1234");
        let one = usage(&config, &data, 1);
        assert_eq!(one.reclaimable_count, 0);
        assert_eq!(one.reclaimable_bytes, 0);

        // A second, newer backup makes the older one reclaimable: its bytes, not
        // the retained newest's, are announced.
        let _newest = backup(&config, b"12");
        let two = usage(&config, &data, 1);
        assert_eq!(two.reclaimable_count, 1);
        assert_eq!(two.reclaimable_bytes, 4);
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
        let usage = usage(&config, &data, 1);
        assert_eq!(usage.active_bytes, 4);
        std::fs::remove_dir_all(&root).ok();
    }
}
