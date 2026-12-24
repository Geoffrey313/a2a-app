//! Filesystem primitives: advisory locking, atomic replace, backups.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::error::ConfigError;

/// Suffix of the sidecar lock file, shared with the existing writer path.
const LOCK_SUFFIX: &str = ".project.lock";
/// Bounded wait for the advisory lock before reporting a conflict.
const LOCK_TIMEOUT: Duration = Duration::from_secs(5);
/// Default mode for a target file that does not exist yet.
const DEFAULT_MODE: u32 = 0o644;

/// An exclusive advisory lock held for the duration of a protected write.
///
/// Uses `flock(2)` so it interoperates with the existing Python writer, which
/// locks the same sidecar through `fcntl.flock`. A POSIX `fcntl` lock would
/// not interoperate with `flock(2)`, so it is deliberately not used. Dropping
/// the value closes the descriptor, which releases the lock.
pub(crate) struct FileLock {
    _file: File,
}

impl FileLock {
    /// Acquire `LOCK_EX` on `<path><LOCK_SUFFIX>`, retrying until the timeout.
    pub(crate) fn acquire(path: &Path) -> Result<Self, ConfigError> {
        let lock_path = sidecar(path, LOCK_SUFFIX);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&lock_path)?;
        let fd = file.as_raw_fd();
        let deadline = Instant::now() + LOCK_TIMEOUT;
        loop {
            // SAFETY: fd is owned by `file` and stays valid for this call.
            let rc = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Ok(Self { _file: file });
            }
            let err = std::io::Error::last_os_error();
            let blocked = matches!(
                err.raw_os_error(),
                Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN
            );
            if !blocked {
                return Err(ConfigError::Io(err));
            }
            if Instant::now() >= deadline {
                return Err(ConfigError::Conflict {
                    reason: "configuration is locked by another writer".into(),
                });
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Build a sibling path `<path><suffix>` in the same directory.
fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// Permission bits of an existing target, or a default for a new file.
pub(crate) fn target_mode(path: &Path) -> u32 {
    fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o777)
        .unwrap_or(DEFAULT_MODE)
}

/// Write `bytes` to a fresh temporary file in the target directory.
///
/// The temporary is created exclusively, flushed, fsynced and given `mode`.
/// The caller renames it onto the target with [`commit`]; until then the
/// target is untouched. Returns the temporary path.
pub(crate) fn write_temp(path: &Path, bytes: &[u8], mode: u32) -> Result<PathBuf, ConfigError> {
    let tmp = sidecar(path, &format!(".{}.tmp", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)?;
    file.write_all(bytes)?;
    file.flush()?;
    file.sync_all()?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
    Ok(tmp)
}

/// Rename the temporary onto the target, removing it if the rename fails.
pub(crate) fn commit(tmp: PathBuf, path: &Path) -> Result<(), ConfigError> {
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            Err(ConfigError::Io(err))
        }
    }
}

/// Create an exclusive, private backup of `original` next to the target.
pub(crate) fn write_backup(path: &Path, original: &[u8]) -> Result<PathBuf, ConfigError> {
    let backup = sidecar(path, &format!(".before-migration-{}", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&backup)?;
    file.write_all(original)?;
    file.flush()?;
    file.sync_all()?;
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unique scratch directory under the system temporary directory.
    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-config-io-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn atomic_write_leaves_no_temporary_and_keeps_mode() {
        let dir = scratch();
        let target = dir.join("config.yaml");
        fs::write(&target, b"version: 1\n").unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();

        let mode = target_mode(&target);
        let tmp = write_temp(&target, b"version: 1\nkept: true\n", mode).unwrap();
        commit(tmp, &target).unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"version: 1\nkept: true\n");
        let residue: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(residue.is_empty(), "temporary file left behind");
        let final_mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(final_mode, 0o640, "target mode was not preserved");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn backup_is_exclusive_and_private() {
        let dir = scratch();
        let target = dir.join("config.yaml");
        fs::write(&target, b"original\n").unwrap();

        let backup = write_backup(&target, b"original\n").unwrap();
        assert_eq!(fs::read(&backup).unwrap(), b"original\n");
        let mode = fs::metadata(&backup).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        fs::remove_dir_all(&dir).ok();
    }

    /// A child process writes the temporary then is killed before the rename.
    /// The target must remain byte-identical and readable.
    #[test]
    fn target_survives_interruption_before_rename() {
        let dir = scratch();
        let target = dir.join("config.yaml");
        let original = b"version: 1\nworkspace:\n  root: /keep\n";
        fs::write(&target, original).unwrap();
        let ready = dir.join("child-ready");

        // SAFETY: a short-lived child that only touches files then blocks.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            // Child: write the temporary (pre-rename state), signal, then wait.
            let _ = write_temp(
                &target,
                b"version: 1\nworkspace:\n  root: /changed\n",
                0o644,
            );
            let _ = fs::write(&ready, b"1");
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }

        // Parent: wait for the signal, kill before any rename, then reap.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready.exists() {
            assert!(Instant::now() < deadline, "child did not signal in time");
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: pid is this test's own child.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            let mut status: libc::c_int = 0;
            libc::waitpid(pid, &mut status, 0);
        }

        assert_eq!(
            fs::read(&target).unwrap(),
            original,
            "target changed despite interruption before rename"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn lock_serializes_and_rejects_when_held_too_long() {
        let dir = scratch();
        let target = dir.join("config.yaml");
        fs::write(&target, b"version: 1\n").unwrap();

        let held = FileLock::acquire(&target).unwrap();
        // A second acquisition cannot succeed while the first is held; it waits
        // the bounded timeout and then reports a conflict.
        let start = Instant::now();
        let second = FileLock::acquire(&target);
        assert!(matches!(second, Err(ConfigError::Conflict { .. })));
        assert!(start.elapsed() >= LOCK_TIMEOUT);
        drop(held);

        // Once released, acquisition succeeds again.
        FileLock::acquire(&target).unwrap();
        fs::remove_dir_all(&dir).ok();
    }
}
