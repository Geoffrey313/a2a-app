//! Append-only event journal with a safe append boundary and startup recovery.
//!
//! Each event is one JSON line. One daemon owns the journal through an
//! exclusive lock held for its lifetime, taken before any read or repair. A
//! failed append is rolled back to the last confirmed length; if that rollback
//! itself fails the journal is poisoned and refuses further writes. On open, a
//! partial trailing line left by a crash is truncated; corruption before the
//! last complete line, or a non-contiguous history, is refused.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom, Write};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crate::workflow::{Engine, Event};

pub(crate) const JOURNAL_FILE: &str = "events.jsonl";
const LOCK_FILE: &str = "events.lock";

/// Read and append access to the durable event history.
pub trait EventStore: Send + Sync {
    /// Append one event durably. On failure the journal is left at the last
    /// confirmed boundary, or poisoned if that boundary cannot be restored.
    fn append(&self, event: &Event) -> io::Result<()>;
    /// Load the full ordered history.
    fn load(&self) -> io::Result<Vec<Event>>;
    /// Load at most `limit` events with seq greater than `after_seq`, in order,
    /// reading no more of the journal into memory than that window.
    fn load_from(&self, after_seq: u64, limit: usize) -> io::Result<Vec<Event>>;
}

/// Result of opening a journal: the restored history and any repair performed.
#[derive(Debug)]
pub struct OpenOutcome {
    pub log: FileEventLog,
    pub events: Vec<Event>,
    pub repaired_bytes: u64,
}

/// A file-backed JSONL event journal, owned exclusively while open.
#[derive(Debug, Clone)]
pub struct FileEventLog {
    path: PathBuf,
    // Held for the journal's lifetime; dropping it releases the exclusive lock.
    _lock: Arc<File>,
    poisoned: Arc<AtomicBool>,
}

impl FileEventLog {
    /// Open the journal under `dir`, taking an exclusive lock first.
    ///
    /// Fails if another live daemon already holds the directory, leaving its
    /// journal untouched. Repairs a partial trailing line from a crash; fails
    /// if a complete line is unparseable or the history is not contiguous, so
    /// mutations never resume on a corrupt journal.
    pub fn open(dir: &Path) -> io::Result<OpenOutcome> {
        fs::create_dir_all(dir)?;
        let lock = acquire_lock(dir)?;
        let path = dir.join(JOURNAL_FILE);
        let (events, repaired_bytes) = if path.exists() {
            recover(&path)?
        } else {
            (Vec::new(), 0)
        };
        Ok(OpenOutcome {
            log: FileEventLog {
                path,
                _lock: Arc::new(lock),
                poisoned: Arc::new(AtomicBool::new(false)),
            },
            events,
            repaired_bytes,
        })
    }

    /// Write bytes at the end of the file, rolling back to the pre-write length
    /// on any error. If the rollback fails, poison the journal so no later
    /// append can confirm a transition concatenated to torn bytes.
    ///
    /// `fail_after` and `fail_truncate`, used only in tests, inject a partial
    /// write and a rollback failure to exercise both paths on a real file.
    fn write_at_end(
        &self,
        bytes: &[u8],
        fail_after: Option<usize>,
        fail_truncate: bool,
    ) -> io::Result<()> {
        if self.poisoned.load(Ordering::Acquire) {
            return Err(io::Error::other(
                "journal is poisoned after a failed rollback",
            ));
        }
        let mut file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&self.path)?;
        let confirmed = file.seek(SeekFrom::End(0))?;
        let outcome = match fail_after {
            Some(k) => {
                let n = k.min(bytes.len());
                file.write_all(&bytes[..n])
                    .and_then(|_| file.flush())
                    .and_then(|_| Err(io::Error::other("injected append failure")))
            }
            None => file.write_all(bytes).and_then(|_| file.flush()),
        };
        if outcome.is_err() {
            let rolled_back = if fail_truncate {
                Err(io::Error::other("injected truncate failure"))
            } else {
                file.set_len(confirmed).and_then(|_| file.flush())
            };
            if let Err(rollback_err) = rolled_back {
                self.poisoned.store(true, Ordering::Release);
                return Err(rollback_err);
            }
        }
        outcome
    }
}

impl EventStore for FileEventLog {
    fn append(&self, event: &Event) -> io::Result<()> {
        let mut line = serde_json::to_vec(event).map_err(io::Error::other)?;
        line.push(b'\n');
        self.write_at_end(&line, None, false)
    }

    fn load(&self) -> io::Result<Vec<Event>> {
        // Only a genuinely absent journal is empty; an access error is reported,
        // never silently treated as an empty history.
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let (events, _tail) = parse_complete_lines(&bytes)?;
        Ok(events)
    }

    fn load_from(&self, after_seq: u64, limit: usize) -> io::Result<Vec<Event>> {
        let mut out = Vec::new();
        if limit == 0 {
            return Ok(out);
        }
        // An absent journal is empty; an access error (for example a directory
        // that lost traversal permission) is reported, not read as empty.
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e),
        };
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line)? == 0 {
                break;
            }
            // A line without a trailing newline is an incomplete tail: ignore it.
            if !line.ends_with('\n') {
                break;
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                continue;
            }
            let event: Event = serde_json::from_str(trimmed)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            if event.seq > after_seq {
                out.push(event);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }
}

/// Take an exclusive, non-blocking lock on the journal directory. A second
/// live daemon on the same directory fails instead of sharing the journal.
fn acquire_lock(dir: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join(LOCK_FILE))?;
    #[cfg(unix)]
    lock_exclusive(&file)?;
    Ok(file)
}

/// Take the exclusive lock, retried briefly. A lock just released by a previous
/// owner (a daemon restart, or a test that reopens the same directory) can
/// linger for a few milliseconds at the OS level, and a single non-blocking
/// attempt would fail spuriously. A lock still held by a live owner stays
/// refused after the retries, so a second concurrent daemon is still rejected.
#[cfg(unix)]
fn lock_exclusive(file: &File) -> io::Result<()> {
    const ATTEMPTS: u32 = 10;
    const BACKOFF: std::time::Duration = std::time::Duration::from_millis(25);
    let mut last_os = None;
    for attempt in 0..ATTEMPTS {
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(());
        }
        last_os = Some(io::Error::last_os_error());
        if attempt + 1 < ATTEMPTS {
            std::thread::sleep(BACKOFF);
        }
    }
    let os = last_os.expect("a failed lock attempt records its error");
    Err(io::Error::new(
        io::ErrorKind::WouldBlock,
        format!("journal is locked by another daemon: {os}"),
    ))
}

/// Parse the complete (newline-terminated) lines of the buffer into events.
///
/// Returns the events and the length of any trailing partial bytes after the
/// last newline. A complete line that does not parse is an error.
fn parse_complete_lines(bytes: &[u8]) -> io::Result<(Vec<Event>, u64)> {
    let complete_end = match bytes.iter().rposition(|b| *b == b'\n') {
        Some(i) => i + 1,
        None => 0,
    };
    let tail_len = (bytes.len() - complete_end) as u64;
    let mut events = Vec::new();
    for line in bytes[..complete_end].split(|b| *b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let event: Event = serde_json::from_slice(line)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        events.push(event);
    }
    Ok((events, tail_len))
}

/// Recover a journal file: validate complete lines, refuse corruption, and
/// truncate a trailing partial line. Returns the events and bytes truncated.
fn recover(path: &Path) -> io::Result<(Vec<Event>, u64)> {
    let bytes = fs::read(path)?;
    let (events, tail_len) = parse_complete_lines(&bytes)?;
    Engine::replay(&events).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if tail_len > 0 {
        let keep = bytes.len() as u64 - tail_len;
        let file = OpenOptions::new().write(true).open(path)?;
        file.set_len(keep)?;
        file.sync_all()?;
    }
    Ok((events, tail_len))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::{Command, Engine};

    fn tempdir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-eventlog-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_events(n: usize) -> Vec<Event> {
        let mut engine = Engine::new();
        let commands = [
            Command::Start,
            Command::Pause,
            Command::Resume,
            Command::Stop,
        ];
        let mut out = Vec::new();
        for i in 0..n {
            let e = engine
                .prepare(commands[i % commands.len()], i as u64)
                .unwrap();
            engine.commit(&e).unwrap();
            out.push(e);
        }
        out
    }

    #[test]
    fn append_then_load_round_trips() {
        let dir = tempdir();
        let opened = FileEventLog::open(&dir).unwrap();
        assert!(opened.events.is_empty());
        let events = make_events(3);
        for e in &events {
            opened.log.append(e).unwrap();
        }
        assert_eq!(opened.log.load().unwrap(), events);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn failed_partial_append_rolls_back_to_confirmed_boundary() {
        let dir = tempdir();
        let log = FileEventLog::open(&dir).unwrap().log;
        let events = make_events(2);
        log.append(&events[0]).unwrap();
        let confirmed = fs::read(dir.join(JOURNAL_FILE)).unwrap();

        // A real partial write of the second line, then an injected failure.
        let mut line = serde_json::to_vec(&events[1]).unwrap();
        line.push(b'\n');
        let err = log
            .write_at_end(&line, Some(line.len() / 2), false)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert_eq!(
            fs::read(dir.join(JOURNAL_FILE)).unwrap(),
            confirmed,
            "journal not rolled back to the confirmed boundary"
        );

        // The next real append starts from a clean boundary.
        log.append(&events[1]).unwrap();
        assert_eq!(log.load().unwrap(), events);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn append_is_poisoned_when_rollback_fails() {
        let dir = tempdir();
        let log = FileEventLog::open(&dir).unwrap().log;
        let events = make_events(2);
        log.append(&events[0]).unwrap();

        // Partial write whose rollback also fails: the journal is poisoned.
        let mut line = serde_json::to_vec(&events[1]).unwrap();
        line.push(b'\n');
        let err = log
            .write_at_end(&line, Some(line.len() / 2), true)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other);

        // No further write is accepted, so no transition can concatenate onto
        // the torn bytes.
        let blocked = log.append(&events[1]).unwrap_err();
        assert!(blocked.to_string().contains("poisoned"));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_second_open_on_the_same_directory_is_refused() {
        let dir = tempdir();
        let first = FileEventLog::open(&dir).unwrap();
        first.log.append(&make_events(1)[0]).unwrap();
        let before = fs::read(dir.join(JOURNAL_FILE)).unwrap();

        let second = FileEventLog::open(&dir);
        assert!(second.is_err(), "second open should be refused");
        assert_eq!(second.err().unwrap().kind(), io::ErrorKind::WouldBlock);
        // The first journal is left intact.
        assert_eq!(fs::read(dir.join(JOURNAL_FILE)).unwrap(), before);

        // After the first owner drops, the directory can be opened again.
        drop(first);
        assert!(FileEventLog::open(&dir).is_ok());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_from_is_bounded_and_resumes_by_cursor() {
        let dir = tempdir();
        let opened = FileEventLog::open(&dir).unwrap();
        let events = make_events(4);
        for e in &events {
            opened.log.append(e).unwrap();
        }
        // Bounded page from the start.
        let page = opened.log.load_from(0, 2).unwrap();
        assert_eq!(page.len(), 2);
        assert_eq!(page[0].seq, 1);
        assert_eq!(page[1].seq, 2);
        // Next page resumes contiguously from the last delivered seq.
        let next = opened.log.load_from(page[1].seq, 2).unwrap();
        assert_eq!(next.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![3, 4]);
        // A cursor at the end yields nothing.
        assert!(opened.log.load_from(4, 2).unwrap().is_empty());
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn load_from_reports_a_directory_access_error_as_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempdir();
        let opened = FileEventLog::open(&dir).unwrap();
        opened.log.append(&make_events(1)[0]).unwrap();

        // Remove traversal permission on the journal directory.
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();
        let result = opened.log.load_from(0, 10);
        // Restore permissions so the directory can be cleaned up.
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();

        match result {
            // An access error is reported, never read as a silently empty history.
            Err(e) => assert_ne!(e.kind(), io::ErrorKind::NotFound),
            // A privileged runner bypasses the mode; it must still return the
            // real history, so an empty page is wrong either way.
            Ok(events) => assert!(
                !events.is_empty(),
                "a directory access error must not read as an empty journal"
            ),
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn open_truncates_a_partial_trailing_line() {
        let dir = tempdir();
        let path = dir.join(JOURNAL_FILE);
        let events = make_events(1);
        let mut content = serde_json::to_vec(&events[0]).unwrap();
        content.push(b'\n');
        content.extend_from_slice(b"{\"schema_version\":1,\"seq\":2,\"kind\":\"pa");
        fs::write(&path, &content).unwrap();

        let opened = FileEventLog::open(&dir).unwrap();
        assert_eq!(opened.events, events);
        assert!(opened.repaired_bytes > 0);
        // The torn tail is gone and a fresh append is contiguous.
        let next = {
            let mut engine = Engine::replay(&opened.events).unwrap();
            let e = engine.prepare(Command::Pause, 10).unwrap();
            engine.commit(&e).unwrap();
            e
        };
        opened.log.append(&next).unwrap();
        assert_eq!(opened.log.load().unwrap(), vec![events[0].clone(), next]);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn open_refuses_a_corrupt_complete_line() {
        let dir = tempdir();
        let path = dir.join(JOURNAL_FILE);
        fs::write(&path, b"{not json}\n").unwrap();
        let err = FileEventLog::open(&dir).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn open_refuses_a_non_contiguous_history() {
        let dir = tempdir();
        let path = dir.join(JOURNAL_FILE);
        let events = make_events(2);
        // Keep only the second event: seq jumps from 0 to 2.
        let mut content = serde_json::to_vec(&events[1]).unwrap();
        content.push(b'\n');
        fs::write(&path, &content).unwrap();
        let err = FileEventLog::open(&dir).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        fs::remove_dir_all(&dir).ok();
    }
}
