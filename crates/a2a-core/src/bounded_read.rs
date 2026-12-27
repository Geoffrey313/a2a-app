//! Read a file under a size bound without blocking on a special file.
//!
//! A reader that opens paths named by an untrusted artifact (a harness run's
//! journal, its reports) must not block on a FIFO or device, and must not read
//! an unbounded amount when a file grows between a stale stat and the read. This
//! helper opens the path non-blocking, inspects the opened descriptor itself
//! (not a prior `stat` of the path), and bounds the read on that same
//! descriptor, so the type check and the size bound both apply to the bytes
//! actually read. The spec provider uses the same pattern for US documents.

use std::fs;
use std::io::{self, Read};
use std::path::Path;

/// Read the regular file at `path`, failing if it holds more than `limit`
/// bytes. Returns `Ok(None)` when the path does not exist. A FIFO, device or
/// directory is rejected with `InvalidInput` rather than read or blocked on.
///
/// The descriptor is opened with `O_NONBLOCK` on Unix so opening a FIFO with no
/// writer returns at once; the opened object is then rejected after inspecting
/// the descriptor. `O_NONBLOCK` has no effect on regular-file reads.
pub fn read_file_bounded(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let file = match open_regular_nonblocking(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    // Inspect the opened descriptor, so the type check covers the object read,
    // not a path that may have changed since.
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    // Read one byte past the limit so a file that grew past a stale size is
    // still rejected rather than truncated.
    let mut buffer = Vec::new();
    file.take(limit + 1).read_to_end(&mut buffer)?;
    if buffer.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "file exceeds the size bound",
        ));
    }
    Ok(Some(buffer))
}

#[cfg(unix)]
fn open_regular_nonblocking(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

#[cfg(not(unix))]
fn open_regular_nonblocking(path: &Path) -> io::Result<fs::File> {
    fs::File::open(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tempdir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-bounded-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_file_is_none() {
        let dir = tempdir();
        assert!(read_file_bounded(&dir.join("nope"), 1024)
            .unwrap()
            .is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_regular_file_within_the_bound_is_read() {
        let dir = tempdir();
        let path = dir.join("f");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(b"hello").unwrap();
        assert_eq!(read_file_bounded(&path, 1024).unwrap().unwrap(), b"hello");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_file_over_the_bound_is_rejected() {
        let dir = tempdir();
        let path = dir.join("big");
        std::fs::write(&path, vec![b'x'; 2048]).unwrap();
        let err = read_file_bounded(&path, 1024).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_directory_is_rejected_not_read() {
        let dir = tempdir();
        let err = read_file_bounded(&dir, 1024).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_is_rejected_without_blocking() {
        let dir = tempdir();
        let path = dir.join("pipe");
        // Create a FIFO. If mkfifo is unavailable, skip rather than fail.
        let made = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if made {
            // A blocking open would never return; reaching the assert proves the
            // non-blocking open returned and the FIFO was rejected by type.
            let err = read_file_bounded(&path, 1024).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
