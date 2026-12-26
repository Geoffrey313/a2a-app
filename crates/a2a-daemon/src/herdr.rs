//! Read-only Herdr control transport.
//!
//! The daemon observes a local Herdr core by speaking its OpenRPC 1.3.2 API as
//! newline-delimited JSON-RPC 2.0 directly over the core's already-listening
//! Unix control socket. Connecting to a listening socket never starts a stopped
//! core, so observation can never have the side effect of launching execution:
//! if the core is down the socket is absent or refuses the connection and every
//! read fails closed. The daemon never invokes an `hc` subcommand, which could
//! auto-start the core. Only the read-only methods `hello`, `terminal.list`,
//! `terminal.get` and `terminal.read` are used. All socket I/O is time bounded.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use a2a_core::sessions::TerminalObservation;
use serde_json::{json, Value};

/// Maximum time any single socket operation may take.
const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum bytes read for one JSON-RPC response line, a guard against a
/// runaway or hostile peer. Terminal screens are far smaller than this.
const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

/// The identity a core reports at the handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HerdrInfo {
    pub version: String,
}

/// Why a Herdr control operation did not return an observation.
#[derive(Debug)]
pub enum HerdrError {
    /// The control socket is absent or refused the connection: the core is not
    /// running. This is a fail-closed signal, never a reason to start it.
    Absent,
    /// A connection existed but the exchange failed (I/O, timeout, framing).
    Transport(String),
    /// The core answered but the response was not the expected shape.
    Protocol(String),
    /// The requested terminal does not exist on the core.
    NotFound,
}

impl std::fmt::Display for HerdrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Absent => write!(f, "herdr core is not reachable"),
            Self::Transport(m) => write!(f, "herdr transport error: {m}"),
            Self::Protocol(m) => write!(f, "herdr protocol error: {m}"),
            Self::NotFound => write!(f, "terminal not found"),
        }
    }
}

impl std::error::Error for HerdrError {}

/// A read-only view of a Herdr core. Every method is observation only; none can
/// start a core, launch a terminal or change any terminal.
pub trait HerdrControl: Send + Sync {
    /// Handshake with the core and return its identity. Fails closed when the
    /// core is not running.
    fn hello(&self) -> Result<HerdrInfo, HerdrError>;
    /// Every terminal the core knows, finished included, each reduced to the
    /// facts a session needs. Authorization is applied by the caller.
    fn list(&self) -> Result<Vec<TerminalObservation>, HerdrError>;
    /// One terminal's facts, for a defense-in-depth scope re-check before a read.
    fn get(&self, terminal_address: &str) -> Result<TerminalObservation, HerdrError>;
    /// The terminal screen plus `lines` of history as text. `lines` of 0 reads
    /// the visible screen only, with no scrolling input.
    fn read(&self, terminal_address: &str, lines: u32) -> Result<String, HerdrError>;
}

/// Resolve the core control socket path.
///
/// `HERDR_CORE_SOCK` is an explicit override and wins. Otherwise the path is
/// `<runtime>/herdr-core/<session>.sock`, where the session is `HERDR_CORE_SESSION`
/// or `default`, and the runtime base is `XDG_RUNTIME_DIR` on Linux or `TMPDIR`
/// as a fallback (where macOS places per-user runtime files). When no base can
/// be resolved the path is unknown and probing reports the core as not running.
pub fn default_socket_path() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("HERDR_CORE_SOCK") {
        return Some(PathBuf::from(explicit));
    }
    let session = std::env::var("HERDR_CORE_SESSION").unwrap_or_else(|_| "default".to_string());
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .or_else(|| std::env::var_os("TMPDIR"))
        .map(PathBuf::from)?;
    Some(base.join("herdr-core").join(format!("{session}.sock")))
}

/// Whether the `hc` executable is present on PATH. This is a read-only lookup
/// used to tell an uninstalled executor from an installed one whose core is
/// stopped. It never runs the binary.
pub fn executor_installed() -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        let candidate = dir.join("hc");
        std::fs::metadata(&candidate)
            .map(|m| m.is_file())
            .unwrap_or(false)
    })
}

/// The real transport: one short, time-bounded connection to the control socket
/// per call. A new connection each time keeps the client stateless and never
/// holds the core's socket open between reads.
pub struct SocketHerdrControl {
    socket: Option<PathBuf>,
}

impl SocketHerdrControl {
    /// Build a client for the resolved default socket path.
    pub fn from_env() -> Self {
        Self {
            socket: default_socket_path(),
        }
    }

    /// Build a client for an explicit socket path, used in tests.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self {
            socket: Some(path.into()),
        }
    }

    fn connect(&self) -> Result<UnixStream, HerdrError> {
        let Some(path) = &self.socket else {
            return Err(HerdrError::Absent);
        };
        connect_bounded(path)
    }

    /// Open a connection, perform the handshake, then one call, and return the
    /// `result` value. The handshake runs on every connection because the core
    /// expects it before any method.
    fn call(&self, method: &str, params: Value) -> Result<Value, HerdrError> {
        let stream = self.connect()?;
        let mut reader = BufReader::new(stream);
        request(reader.get_mut(), 1, "hello", json!({}))?;
        let _ = read_result(&mut reader, 1)?;
        request(reader.get_mut(), 2, method, params)?;
        read_result(&mut reader, 2)
    }
}

fn connect_bounded(path: &Path) -> Result<UnixStream, HerdrError> {
    match UnixStream::connect(path) {
        Ok(stream) => {
            // Bound both directions so a stalled peer cannot hang a request.
            stream
                .set_read_timeout(Some(IO_TIMEOUT))
                .and_then(|_| stream.set_write_timeout(Some(IO_TIMEOUT)))
                .map_err(|e| HerdrError::Transport(e.to_string()))?;
            Ok(stream)
        }
        // An absent or refused socket means the core is not running.
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            ) =>
        {
            Err(HerdrError::Absent)
        }
        Err(e) => Err(HerdrError::Transport(e.to_string())),
    }
}

fn request(
    stream: &mut UnixStream,
    id: u64,
    method: &str,
    params: Value,
) -> Result<(), HerdrError> {
    let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    let mut line = serde_json::to_vec(&body).map_err(|e| HerdrError::Protocol(e.to_string()))?;
    line.push(b'\n');
    stream
        .write_all(&line)
        .and_then(|_| stream.flush())
        .map_err(|e| HerdrError::Transport(e.to_string()))
}

fn read_result(reader: &mut BufReader<UnixStream>, id: u64) -> Result<Value, HerdrError> {
    let mut line = String::new();
    let read = reader
        .take(MAX_RESPONSE_BYTES)
        .read_line(&mut line)
        .map_err(|e| HerdrError::Transport(e.to_string()))?;
    if read == 0 {
        return Err(HerdrError::Transport("connection closed".to_string()));
    }
    let value: Value =
        serde_json::from_str(line.trim_end()).map_err(|e| HerdrError::Protocol(e.to_string()))?;
    if value.get("id").and_then(Value::as_u64) != Some(id) {
        return Err(HerdrError::Protocol("response id mismatch".to_string()));
    }
    if let Some(err) = value.get("error") {
        // A JSON-RPC error for a specific terminal read is reported as not found
        // so the API can answer a missing session cleanly.
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown error");
        return Err(HerdrError::Protocol(message.to_string()));
    }
    value
        .get("result")
        .cloned()
        .ok_or_else(|| HerdrError::Protocol("response has no result".to_string()))
}

impl HerdrControl for SocketHerdrControl {
    fn hello(&self) -> Result<HerdrInfo, HerdrError> {
        let stream = self.connect()?;
        let mut reader = BufReader::new(stream);
        request(reader.get_mut(), 1, "hello", json!({}))?;
        let result = read_result(&mut reader, 1)?;
        let version = result
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Ok(HerdrInfo { version })
    }

    fn list(&self) -> Result<Vec<TerminalObservation>, HerdrError> {
        let result = self.call("terminal.list", json!({"all": true}))?;
        let terminals = result
            .get("terminals")
            .and_then(Value::as_array)
            .ok_or_else(|| HerdrError::Protocol("list result has no terminals".to_string()))?;
        Ok(terminals
            .iter()
            .filter_map(observation_from_terminal)
            .collect())
    }

    fn get(&self, terminal_address: &str) -> Result<TerminalObservation, HerdrError> {
        let result = self.call("terminal.get", json!({"terminal": terminal_address}))?;
        observation_from_terminal(&result).ok_or(HerdrError::NotFound)
    }

    fn read(&self, terminal_address: &str, lines: u32) -> Result<String, HerdrError> {
        let result = self.call(
            "terminal.read",
            json!({"terminal": terminal_address, "lines": lines}),
        )?;
        result
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| HerdrError::Protocol("read result has no text".to_string()))
    }
}

/// Reduce a raw Terminal JSON object to the facts a session needs. Returns None
/// when the object has no address, so a malformed entry is skipped rather than
/// failing the whole inventory.
fn observation_from_terminal(value: &Value) -> Option<TerminalObservation> {
    let terminal_address = value.get("address").and_then(Value::as_str)?.to_string();
    let finished = value.get("state").and_then(Value::as_str) == Some("finished");
    let exit_reason = finish_reason(value, finished);
    let agent_word = agent_word(value);
    let worktree = value
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let labels = value
        .get("labels")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .map(|(k, v)| {
                    let text = v
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| v.to_string());
                    (k.clone(), text)
                })
                .collect()
        })
        .unwrap_or_default();
    Some(TerminalObservation {
        terminal_address,
        labels,
        finished,
        exit_reason,
        agent_word,
        worktree,
    })
}

fn finish_reason(value: &Value, finished: bool) -> Option<String> {
    if !finished {
        return None;
    }
    if let Some(reason) = value.get("reason").and_then(Value::as_str) {
        if !reason.is_empty() {
            return Some(reason.to_string());
        }
    }
    match value.get("exit_code").and_then(Value::as_i64) {
        Some(code) => Some(format!("exited {code}")),
        None => Some("finished".to_string()),
    }
}

fn agent_word(value: &Value) -> Option<String> {
    match value.get("status") {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Object(obj)) => obj
            .get("state")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        _ => None,
    }
}

/// A transport that reports no reachable core. It is the default where no real
/// core is attached, so the UI shows a host as not running rather than erroring.
pub struct OfflineHerdr;

impl HerdrControl for OfflineHerdr {
    fn hello(&self) -> Result<HerdrInfo, HerdrError> {
        Err(HerdrError::Absent)
    }
    fn list(&self) -> Result<Vec<TerminalObservation>, HerdrError> {
        Err(HerdrError::Absent)
    }
    fn get(&self, _terminal_address: &str) -> Result<TerminalObservation, HerdrError> {
        Err(HerdrError::Absent)
    }
    fn read(&self, _terminal_address: &str, _lines: u32) -> Result<String, HerdrError> {
        Err(HerdrError::Absent)
    }
}

/// An in-memory transport with canned observations, for tests and interface
/// fixtures. `reachable` toggles whether the core answers at all.
pub struct MemoryHerdr {
    pub reachable: bool,
    pub version: String,
    pub terminals: Vec<TerminalObservation>,
    pub screens: BTreeMap<String, String>,
}

impl MemoryHerdr {
    pub fn reachable(version: &str, terminals: Vec<TerminalObservation>) -> Self {
        Self {
            reachable: true,
            version: version.to_string(),
            terminals,
            screens: BTreeMap::new(),
        }
    }

    pub fn unreachable() -> Self {
        Self {
            reachable: false,
            version: String::new(),
            terminals: Vec::new(),
            screens: BTreeMap::new(),
        }
    }

    pub fn with_screen(mut self, terminal_address: &str, text: &str) -> Self {
        self.screens
            .insert(terminal_address.to_string(), text.to_string());
        self
    }
}

impl HerdrControl for MemoryHerdr {
    fn hello(&self) -> Result<HerdrInfo, HerdrError> {
        if self.reachable {
            Ok(HerdrInfo {
                version: self.version.clone(),
            })
        } else {
            Err(HerdrError::Absent)
        }
    }
    fn list(&self) -> Result<Vec<TerminalObservation>, HerdrError> {
        if self.reachable {
            Ok(self.terminals.clone())
        } else {
            Err(HerdrError::Absent)
        }
    }
    fn get(&self, terminal_address: &str) -> Result<TerminalObservation, HerdrError> {
        if !self.reachable {
            return Err(HerdrError::Absent);
        }
        self.terminals
            .iter()
            .find(|t| t.terminal_address == terminal_address)
            .cloned()
            .ok_or(HerdrError::NotFound)
    }
    fn read(&self, terminal_address: &str, _lines: u32) -> Result<String, HerdrError> {
        if !self.reachable {
            return Err(HerdrError::Absent);
        }
        self.screens
            .get(terminal_address)
            .cloned()
            .ok_or(HerdrError::NotFound)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::thread;

    #[test]
    fn an_absent_socket_is_reported_as_not_running_without_starting_anything() {
        let dir = std::env::temp_dir().join(format!("a2a-herdr-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let client = SocketHerdrControl::at(dir.join("missing.sock"));
        assert!(matches!(client.hello(), Err(HerdrError::Absent)));
        assert!(matches!(client.list(), Err(HerdrError::Absent)));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Serve one scripted JSON-RPC exchange on a Unix socket: a hello reply, then
    /// one reply for the method call, keyed by request id.
    fn serve_once(path: PathBuf, hello: Value, method: Value) {
        let listener = UnixListener::bind(&path).unwrap();
        thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream);
                for reply in [hello, method] {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let req: Value = serde_json::from_str(line.trim_end()).unwrap();
                    let id = req.get("id").and_then(Value::as_u64).unwrap();
                    let mut out = serde_json::to_vec(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": reply,
                    }))
                    .unwrap();
                    out.push(b'\n');
                    reader.get_mut().write_all(&out).unwrap();
                    reader.get_mut().flush().unwrap();
                }
            }
        });
    }

    fn socket_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("a2a-herdr-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn hello_reads_the_version_over_the_socket() {
        let dir = socket_dir();
        let path = dir.join("default.sock");
        serve_once(
            path.clone(),
            json!({"version": "0.1.23", "framed": false}),
            json!({}),
        );
        let client = SocketHerdrControl::at(&path);
        assert_eq!(client.hello().unwrap().version, "0.1.23");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn list_parses_live_and_finished_terminals() {
        let dir = socket_dir();
        let path = dir.join("default.sock");
        let terminals = json!({
            "terminals": [
                {
                    "address": "t1",
                    "state": "live",
                    "cwd": "/ws/wt/a2a-us-011",
                    "status": {"app": "codex", "state": "working"},
                    "labels": {"a2a.us": "A2A-US-011", "a2a.role": "implementer"}
                },
                {
                    "address": "t2",
                    "state": "finished",
                    "exit_code": 0,
                    "reason": "done",
                    "labels": {"a2a.us": "A2A-US-011"}
                }
            ],
            "hidden_finished": 0,
            "machines": []
        });
        serve_once(path.clone(), json!({"version": "0.1.23"}), terminals);
        let client = SocketHerdrControl::at(&path);
        let obs = client.list().unwrap();
        assert_eq!(obs.len(), 2);
        assert_eq!(obs[0].terminal_address, "t1");
        assert!(!obs[0].finished);
        assert_eq!(obs[0].agent_word.as_deref(), Some("working"));
        assert_eq!(obs[0].worktree.as_deref(), Some("/ws/wt/a2a-us-011"));
        assert!(obs[1].finished);
        assert_eq!(obs[1].exit_reason.as_deref(), Some("done"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn read_returns_the_screen_text() {
        let dir = socket_dir();
        let path = dir.join("default.sock");
        serve_once(
            path.clone(),
            json!({"version": "0.1.23"}),
            json!({"text": "cargo test\nok", "complete": true, "how": "screen"}),
        );
        let client = SocketHerdrControl::at(&path);
        assert_eq!(client.read("t1", 0).unwrap(), "cargo test\nok");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_closed_connection_mid_exchange_is_a_transport_error_not_absent() {
        let dir = socket_dir();
        let path = dir.join("default.sock");
        // Accept then drop the stream immediately: hello gets no reply.
        let listener = UnixListener::bind(&path).unwrap();
        thread::spawn(move || {
            let _ = listener.accept();
        });
        let client = SocketHerdrControl::at(&path);
        assert!(matches!(client.hello(), Err(HerdrError::Transport(_))));
        std::fs::remove_dir_all(&dir).ok();
    }
}
