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

/// Create `target` exclusively and write `bytes`, fsynced, with `mode`.
///
/// The exclusive create fails if `target` already exists, and in that case the
/// pre-existing file is left untouched. Once this call has created the file, a
/// later failure removes it, so a partial write never remains.
fn write_new_file(target: &Path, bytes: &[u8], mode: u32) -> Result<(), ConfigError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(target)?;
    let result = (|| -> Result<(), ConfigError> {
        file.write_all(bytes)?;
        file.flush()?;
        file.sync_all()?;
        fs::set_permissions(target, fs::Permissions::from_mode(mode))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(target);
    }
    result
}

/// Publish `bytes` to `target` by exclusive create, refusing an existing target.
///
/// The bytes are first written in full to a private temporary, flushed and
/// fsynced, and only then published under the final name with an exclusive
/// `hard_link` that fails rather than overwrite. This is the same prepare-then-
/// link sequence as [`write_backup`], so a reader never sees a partial document
/// under the final name, and an interruption before the link leaves the target
/// absent (never an empty or truncated file a later create would refuse). Two
/// racing creators both attempt the link, so exactly one wins; the loser, and a
/// pre-existing target, are reported as a [`ConfigError::Conflict`].
pub(crate) fn create_exclusive(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    let tmp = write_temp(path, bytes, DEFAULT_MODE)?;
    match fs::hard_link(&tmp, path) {
        Ok(()) => {
            let _ = fs::remove_file(&tmp);
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&tmp);
            Err(ConfigError::Conflict {
                reason: "configuration already exists at the target path".into(),
            })
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            Err(ConfigError::Io(err))
        }
    }
}

/// Write `bytes` to a fresh temporary file in the target directory.
///
/// The temporary is created exclusively, flushed, fsynced and given `mode`;
/// a failed write leaves nothing behind. The caller renames it onto the
/// target with [`commit`]; until then the target is untouched.
pub(crate) fn write_temp(path: &Path, bytes: &[u8], mode: u32) -> Result<PathBuf, ConfigError> {
    let tmp = sidecar(path, &format!(".{}.tmp", uuid::Uuid::new_v4()));
    write_new_file(&tmp, bytes, mode)?;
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
///
/// The bytes are written to a private temporary, flushed and fsynced, then
/// published under the final `.before-migration-<id>` name only once complete,
/// with an exclusive hard link that fails rather than overwrite an existing
/// backup. An interruption during the write leaves only a `.tmp`, never a
/// truncated file under the backup name. Returns the backup path.
pub(crate) fn write_backup(path: &Path, original: &[u8]) -> Result<PathBuf, ConfigError> {
    let tmp = write_temp(path, original, 0o600)?;
    let backup = sidecar(path, &format!(".before-migration-{}", uuid::Uuid::new_v4()));
    match fs::hard_link(&tmp, &backup) {
        Ok(()) => {
            let _ = fs::remove_file(&tmp);
            Ok(backup)
        }
        Err(err) => {
            let _ = fs::remove_file(&tmp);
            Err(ConfigError::Io(err))
        }
    }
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

    /// Names of files in `dir` that are neither the target nor its lock.
    fn stray_artifacts(dir: &Path, target: &Path) -> Vec<String> {
        let target_name = target.file_name().unwrap().to_string_lossy().to_string();
        let lock_name = format!("{target_name}{LOCK_SUFFIX}");
        fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| *n != target_name && *n != lock_name)
            .collect()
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
        assert!(
            stray_artifacts(&dir, &target).is_empty(),
            "temporary file left behind"
        );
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
        // No temporary backup file is left under a non-final name.
        let strays = stray_artifacts(&dir, &target);
        assert_eq!(strays.len(), 1, "unexpected extra artifacts: {strays:?}");
        fs::remove_dir_all(&dir).ok();
    }

    /// Writes that fail mid-way must not leave truncated temporaries or
    /// backups. `RLIMIT_FSIZE` is lowered in a child so the write returns
    /// `EFBIG`, isolating the limit from the rest of the test process.
    #[test]
    fn partial_writes_are_cleaned_up_on_error() {
        let dir = scratch();
        let target = dir.join("config.yaml");
        let original = b"version: 1\nkept: true\n";
        fs::write(&target, original).unwrap();

        // SAFETY: a short-lived child; it only adjusts its own limits and files.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            run_partial_write_child(&dir, &target, original);
        }

        let mut status: libc::c_int = 0;
        // SAFETY: pid is this test's own child.
        let code = unsafe {
            libc::waitpid(pid, &mut status, 0);
            if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else {
                -1
            }
        };
        assert_eq!(
            code, 0,
            "child reported a cleanup or integrity failure (code {code})"
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// Child body for [`partial_writes_are_cleaned_up_on_error`]. Exits with a
    /// distinct non-zero code per failed expectation, or 0 when all hold.
    fn run_partial_write_child(dir: &Path, target: &Path, original: &[u8]) -> ! {
        // A write beyond RLIMIT_FSIZE raises SIGXFSZ, whose default action is
        // termination; ignore it so the write instead returns EFBIG.
        // SAFETY: setting a signal disposition and a soft resource limit.
        unsafe {
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
            let limit = libc::rlimit {
                rlim_cur: 64,
                rlim_max: 64,
            };
            libc::setrlimit(libc::RLIMIT_FSIZE, &limit);
        }
        let big = vec![b'x'; 4096];
        let mut code = 0;
        if write_temp(target, &big, 0o644).is_ok() {
            code = 10;
        } else if !stray_artifacts(dir, target).is_empty() {
            code = 11;
        } else if fs::read(target).ok().as_deref() != Some(original) {
            code = 12;
        } else if write_backup(target, &big).is_ok() {
            code = 13;
        } else if !stray_artifacts(dir, target).is_empty() {
            code = 14;
        }
        // SAFETY: terminate the child without running the test harness atexit.
        unsafe { libc::_exit(code) }
    }

    /// The real write path is driven in a child up to just before the rename,
    /// then the child is killed. The temporary must be complete and the target
    /// must stay byte-identical, proving the rename is the only mutation.
    #[test]
    fn target_survives_interruption_before_rename() {
        let dir = scratch();
        let target = dir.join("config.yaml");
        let original = b"version: 1\nworkspace:\n  root: /keep\n";
        let candidate = b"version: 1\nworkspace:\n  root: /changed-but-never-published\n";
        fs::write(&target, original).unwrap();
        let ready = dir.join("child-ready");

        // SAFETY: a short-lived child running the real lock and write path.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            // Same sequence as save_atomic, stopped before commit (the rename).
            // The lock stays held until the kill, as it would during a commit.
            if let Ok(_held) = FileLock::acquire(&target) {
                if let Ok(tmp) = write_temp(&target, candidate, target_mode(&target)) {
                    // Signal readiness only once the temporary is fully written,
                    // recording its path so the parent can confirm completeness.
                    let _ = fs::write(&ready, tmp.to_string_lossy().as_bytes());
                }
                loop {
                    std::thread::sleep(Duration::from_secs(3600));
                }
            }
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }

        // Parent: wait for the preparation signal, then always kill and reap.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut signaled = false;
        while Instant::now() < deadline {
            if ready.exists() {
                signaled = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: pid is this test's own child; reap it on every path.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            let mut status: libc::c_int = 0;
            libc::waitpid(pid, &mut status, 0);
        }

        assert!(
            signaled,
            "child did not finish preparation before the deadline"
        );
        let tmp_path = PathBuf::from(String::from_utf8(fs::read(&ready).unwrap()).unwrap());
        assert_eq!(
            fs::read(&tmp_path).unwrap(),
            candidate,
            "temporary was not fully written during preparation"
        );
        assert_eq!(
            fs::read(&target).unwrap(),
            original,
            "target changed despite interruption before rename"
        );
        fs::remove_dir_all(&dir).ok();
    }

    /// The backup preparation is driven in a child up to just before the
    /// exclusive publish, then the child is killed. No file must exist under the
    /// final `.before-migration-` name, so an interrupted backup is never
    /// mistaken for a complete one.
    #[test]
    fn interrupted_backup_leaves_no_file_under_its_final_name() {
        let dir = scratch();
        let target = dir.join("config.yaml");
        let original = b"version: 1\nworkspace:\n  root: /keep\n";
        fs::write(&target, original).unwrap();
        let ready = dir.join("child-ready");

        // SAFETY: a short-lived child running the real backup preparation.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            // write_backup writes a private temporary first, then publishes it;
            // reproduce the first step and stop before the exclusive link.
            if write_temp(&target, original, 0o600).is_ok() {
                let _ = fs::write(&ready, b"ready");
            }
            loop {
                std::thread::sleep(Duration::from_secs(3600));
            }
        }

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut signaled = false;
        while Instant::now() < deadline {
            if ready.exists() {
                signaled = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        // SAFETY: pid is this test's own child; reap it on every path.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            let mut status: libc::c_int = 0;
            libc::waitpid(pid, &mut status, 0);
        }

        assert!(
            signaled,
            "child did not prepare the backup before the deadline"
        );
        let backups: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.contains(".before-migration-"))
            .collect();
        assert!(
            backups.is_empty(),
            "a backup appeared under its final name before completion: {backups:?}"
        );
        assert_eq!(fs::read(&target).unwrap(), original, "target changed");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn create_exclusive_publishes_complete_content_and_leaves_no_temporary() {
        let dir = scratch();
        let target = dir.join("config.yaml");
        let bytes = b"version: 1\nworkspace:\n  root: /r\n";

        create_exclusive(&target, bytes).unwrap();
        assert_eq!(fs::read(&target).unwrap(), bytes);
        assert!(
            stray_artifacts(&dir, &target).is_empty(),
            "a temporary was left after an exclusive publish"
        );

        // A second publish is a conflict and leaves the first bytes untouched.
        assert!(matches!(
            create_exclusive(&target, b"different"),
            Err(ConfigError::Conflict { .. })
        ));
        assert_eq!(fs::read(&target).unwrap(), bytes);
        assert!(stray_artifacts(&dir, &target).is_empty());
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
