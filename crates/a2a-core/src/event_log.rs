//! Append-only event journal with a safe append boundary and startup recovery.
//!
//! Each event is one JSON line. A failed append is rolled back to the last
//! confirmed length so the next append never starts after torn bytes. On open,
//! a partial trailing line left by a crash is truncated; corruption before the
//! last complete line, or a non-contiguous history, is refused.

use std::fs::{self, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::workflow::{Engine, Event};

const JOURNAL_FILE: &str = "events.jsonl";

/// Read and append access to the durable event history.
pub trait EventStore: Send + Sync {
    /// Append one event durably. On failure the journal is left at the last
    /// confirmed boundary.
    fn append(&self, event: &Event) -> io::Result<()>;
    /// Load the full ordered history.
    fn load(&self) -> io::Result<Vec<Event>>;
}

/// Result of opening a journal: the restored history and any repair performed.
#[derive(Debug)]
pub struct OpenOutcome {
    pub log: FileEventLog,
    pub events: Vec<Event>,
    pub repaired_bytes: u64,
}

/// A file-backed JSONL event journal.
#[derive(Debug, Clone)]
pub struct FileEventLog {
    path: PathBuf,
}

impl FileEventLog {
    /// Open the journal under `dir`, creating the directory if needed.
    ///
    /// Repairs a partial trailing line from a crash by truncating to the last
    /// complete line. Fails if a complete line is unparseable or the history is
    /// not contiguous and consistent, so mutations never resume on a corrupt
    /// journal.
    pub fn open(dir: &Path) -> io::Result<OpenOutcome> {
        fs::create_dir_all(dir)?;
        let path = dir.join(JOURNAL_FILE);
        let (events, repaired_bytes) = if path.exists() {
            recover(&path)?
        } else {
            (Vec::new(), 0)
        };
        Ok(OpenOutcome {
            log: FileEventLog { path },
            events,
            repaired_bytes,
        })
    }

    /// Write bytes at the end of the file, rolling back to the pre-write length
    /// on any error. `fail_after`, used only in tests, writes that many bytes
    /// then forces a failure to exercise the rollback on a real partial write.
    fn write_at_end(&self, bytes: &[u8], fail_after: Option<usize>) -> io::Result<()> {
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
            file.set_len(confirmed)?;
            file.flush()?;
        }
        outcome
    }
}

impl EventStore for FileEventLog {
    fn append(&self, event: &Event) -> io::Result<()> {
        let mut line = serde_json::to_vec(event).map_err(io::Error::other)?;
        line.push(b'\n');
        self.write_at_end(&line, None)
    }

    fn load(&self) -> io::Result<Vec<Event>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let bytes = fs::read(&self.path)?;
        let (events, _tail) = parse_complete_lines(&bytes)?;
        Ok(events)
    }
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
        let err = log.write_at_end(&line, Some(line.len() / 2)).unwrap_err();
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
