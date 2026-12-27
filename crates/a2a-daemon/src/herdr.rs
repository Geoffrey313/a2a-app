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
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::time::{Duration, Instant};

use a2a_core::sessions::TerminalObservation;
use serde_json::{json, Value};

/// The whole control exchange, connection included, is bounded by this budget.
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
    /// The visible terminal screen as text. The read is fixed to the visible
    /// screen so it never scrolls history, which the tool warns can inject
    /// scrolling input into a full-screen program. No caller can widen it.
    fn read(&self, terminal_address: &str) -> Result<String, HerdrError>;
}

/// Resolve the core control socket path.
///
/// The installed tool's own settings win: `HC_SOCKET` is an explicit path, and
/// `HC_SESSION` names the session. We also honour the longer `HERDR_CORE_SOCK`
/// and `HERDR_CORE_SESSION` names as a fallback. Otherwise the path is
/// `<runtime>/herdr-core/<session>.sock`, where the session defaults to
/// `default` and the runtime base is `XDG_RUNTIME_DIR` on Linux or `TMPDIR`
/// (where macOS places per-user runtime files). When no base can be resolved
/// the path is unknown and probing reports the core as not running.
pub fn default_socket_path() -> Option<PathBuf> {
    socket_path(
        std::env::var_os("HC_SOCKET").or_else(|| std::env::var_os("HERDR_CORE_SOCK")),
        std::env::var("HC_SESSION")
            .ok()
            .or_else(|| std::env::var("HERDR_CORE_SESSION").ok()),
        std::env::var_os("XDG_RUNTIME_DIR").or_else(|| std::env::var_os("TMPDIR")),
    )
}

/// The pure resolution rule behind [`default_socket_path`], split out so the
/// precedence can be tested without touching process environment.
fn socket_path(
    explicit: Option<OsString>,
    session: Option<String>,
    base: Option<OsString>,
) -> Option<PathBuf> {
    if let Some(explicit) = explicit {
        return Some(PathBuf::from(explicit));
    }
    let session = session
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default".to_string());
    let base = base.map(PathBuf::from)?;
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
    timeout: Duration,
}

impl SocketHerdrControl {
    /// Build a client for the resolved default socket path.
    pub fn from_env() -> Self {
        Self {
            socket: default_socket_path(),
            timeout: IO_TIMEOUT,
        }
    }

    /// Build a client for an explicit socket path, used in tests.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self {
            socket: Some(path.into()),
            timeout: IO_TIMEOUT,
        }
    }

    /// Build a client with a specific end-to-end budget, used to exercise the
    /// timeout path without waiting the production budget.
    #[cfg(test)]
    fn at_with_timeout(path: impl Into<PathBuf>, timeout: Duration) -> Self {
        Self {
            socket: Some(path.into()),
            timeout,
        }
    }

    /// Run the handshake and, when `method` is set, one call after it, returning
    /// the relevant `result` value. The connection, handshake and call share one
    /// deadline, and the whole thing runs under an overall bound so a hung
    /// connect or a silent peer cannot block the caller.
    fn exchange(&self, method: Option<&str>, params: Value) -> Result<Value, HerdrError> {
        let Some(path) = self.socket.clone() else {
            return Err(HerdrError::Absent);
        };
        let timeout = self.timeout;
        let method = method.map(str::to_string);
        run_bounded(timeout, move || {
            do_exchange(&path, timeout, method.as_deref(), params)
        })
    }
}

/// Run a blocking operation under an overall deadline. Every phase the worker
/// runs is itself bounded by the same deadline: the connect uses a bounded
/// connect, and the reads and writes set their timeouts to the time left. So the
/// worker finishes within the budget and its socket is dropped then, bounding
/// resource retention rather than leaving an unbounded blocking call behind. The
/// channel lets the caller return as soon as the result is ready or the budget
/// elapses.
pub(crate) fn run_bounded<T, F>(timeout: Duration, f: F) -> Result<T, HerdrError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, HerdrError> + Send + 'static,
{
    let (tx, rx) = sync_channel::<Result<T, HerdrError>>(1);
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    match rx.recv_timeout(timeout) {
        Ok(result) => result,
        Err(RecvTimeoutError::Timeout) => Err(HerdrError::Transport("timed out".to_string())),
        Err(RecvTimeoutError::Disconnected) => {
            Err(HerdrError::Transport("worker terminated".to_string()))
        }
    }
}

fn do_exchange(
    path: &Path,
    timeout: Duration,
    method: Option<&str>,
    params: Value,
) -> Result<Value, HerdrError> {
    let deadline = Instant::now() + timeout;
    let stream = connect(path, deadline)?;
    let mut reader = BufReader::new(stream);
    request(reader.get_mut(), deadline, 1, "hello", json!({}))?;
    let hello = read_result(&mut reader, deadline, 1)?;
    match method {
        None => Ok(hello),
        Some(method) => {
            request(reader.get_mut(), deadline, 2, method, params)?;
            read_result(&mut reader, deadline, 2)
        }
    }
}

/// Connect to the control socket within the shared deadline. The connect is
/// bounded with the time left, so a socket that accepts but stalls the connect
/// cannot block past the budget; after it succeeds the socket is returned in
/// blocking mode and the read/write timeouts take over. An absent or refused
/// socket means the core is not running, a state distinct from a timeout.
fn connect(path: &Path, deadline: Instant) -> Result<UnixStream, HerdrError> {
    use socket2::{Domain, SockAddr, Socket, Type};
    let addr = SockAddr::unix(path).map_err(|e| HerdrError::Transport(e.to_string()))?;
    let socket = Socket::new(Domain::UNIX, Type::STREAM, None)
        .map_err(|e| HerdrError::Transport(e.to_string()))?;
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(1));
    match socket.connect_timeout(&addr, remaining) {
        Ok(()) => {
            // connect_timeout toggles non-blocking; return to blocking so the
            // read/write deadlines set by `arm` govern the exchange.
            socket
                .set_nonblocking(false)
                .map_err(|e| HerdrError::Transport(e.to_string()))?;
            Ok(UnixStream::from(socket))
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

/// Arm both socket directions with the time left before the shared deadline, so
/// the handshake and the call together stay within one budget rather than each
/// read resetting a fresh timeout.
fn arm(stream: &UnixStream, deadline: Instant) -> Result<(), HerdrError> {
    let remaining = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(1));
    stream
        .set_read_timeout(Some(remaining))
        .and_then(|_| stream.set_write_timeout(Some(remaining)))
        .map_err(|e| HerdrError::Transport(e.to_string()))
}

fn request(
    stream: &mut UnixStream,
    deadline: Instant,
    id: u64,
    method: &str,
    params: Value,
) -> Result<(), HerdrError> {
    arm(stream, deadline)?;
    let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    let mut line = serde_json::to_vec(&body).map_err(|e| HerdrError::Protocol(e.to_string()))?;
    line.push(b'\n');
    stream
        .write_all(&line)
        .and_then(|_| stream.flush())
        .map_err(|e| HerdrError::Transport(e.to_string()))
}

/// Read one newline-terminated response under the overall deadline. The read is
/// re-armed with the time left before each syscall and the deadline is checked
/// between reads, so a peer that trickles bytes just under a per-read timeout
/// cannot keep the exchange alive past the budget: the whole response, not just
/// each read, is bounded. The byte cap guards against a runaway peer.
fn read_line_bounded(
    reader: &mut BufReader<UnixStream>,
    deadline: Instant,
) -> Result<String, HerdrError> {
    let mut buf: Vec<u8> = Vec::new();
    loop {
        if Instant::now() >= deadline {
            return Err(HerdrError::Transport("timed out".to_string()));
        }
        // Re-arm once per system read, at the buffer-refill boundary, then handle
        // whatever bytes are already buffered as a block rather than per byte.
        arm(reader.get_ref(), deadline)?;
        let available = match reader.fill_buf() {
            Ok(bytes) => bytes,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err(HerdrError::Transport("timed out".to_string()));
            }
            Err(e) => return Err(HerdrError::Transport(e.to_string())),
        };
        if available.is_empty() {
            return Err(HerdrError::Transport("connection closed".to_string()));
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            // The terminal block is subject to the same cap as any other, before
            // it is accepted and consumed.
            if buf.len() as u64 + pos as u64 > MAX_RESPONSE_BYTES {
                return Err(HerdrError::Protocol("response too large".to_string()));
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            break;
        }
        if buf.len() as u64 + available.len() as u64 > MAX_RESPONSE_BYTES {
            return Err(HerdrError::Protocol("response too large".to_string()));
        }
        let taken = available.len();
        buf.extend_from_slice(available);
        reader.consume(taken);
    }
    String::from_utf8(buf).map_err(|e| HerdrError::Protocol(e.to_string()))
}

fn read_result(
    reader: &mut BufReader<UnixStream>,
    deadline: Instant,
    id: u64,
) -> Result<Value, HerdrError> {
    let line = read_line_bounded(reader, deadline)?;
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
        let result = self.exchange(None, json!({}))?;
        let version = result
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Ok(HerdrInfo { version })
    }

    fn list(&self) -> Result<Vec<TerminalObservation>, HerdrError> {
        let result = self.exchange(Some("terminal.list"), json!({"all": true}))?;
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
        let result = self.exchange(Some("terminal.get"), json!({"terminal": terminal_address}))?;
        observation_from_terminal(&result).ok_or(HerdrError::NotFound)
    }

    fn read(&self, terminal_address: &str) -> Result<String, HerdrError> {
        // `lines: 0` is the visible screen with no scrolling. It is fixed here,
        // never taken from a caller, so no path can request history.
        let result = self.exchange(
            Some("terminal.read"),
            json!({"terminal": terminal_address, "lines": 0}),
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
    fn read(&self, _terminal_address: &str) -> Result<String, HerdrError> {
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
    fn read(&self, terminal_address: &str) -> Result<String, HerdrError> {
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
    use std::io::{BufRead, Read};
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
        assert_eq!(client.read("t1").unwrap(), "cargo test\nok");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn read_asks_for_the_visible_screen_only() {
        let dir = socket_dir();
        let path = dir.join("default.sock");
        // Capture the method request the real adapter sends and assert it pins
        // lines to zero, so no path can request scrolling history.
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<Value>();
        thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream);
                for id in 1..=2u64 {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let req: Value = serde_json::from_str(line.trim_end()).unwrap();
                    if id == 2 {
                        tx.send(req.get("params").cloned().unwrap_or(Value::Null))
                            .unwrap();
                    }
                    let mut out = serde_json::to_vec(&json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {"version": "0.1.23", "text": "screen"},
                    }))
                    .unwrap();
                    out.push(b'\n');
                    reader.get_mut().write_all(&out).unwrap();
                    reader.get_mut().flush().unwrap();
                }
            }
        });
        let client = SocketHerdrControl::at(&path);
        assert_eq!(client.read("t1").unwrap(), "screen");
        let params = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(params.get("lines").and_then(Value::as_u64), Some(0));
        assert_eq!(params.get("terminal").and_then(Value::as_str), Some("t1"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn socket_path_precedence_follows_the_tool_settings() {
        // An explicit socket path wins over everything.
        assert_eq!(
            socket_path(
                Some(OsString::from("/custom/herdr.sock")),
                Some("ignored".to_string()),
                Some(OsString::from("/run/user/1001")),
            ),
            Some(PathBuf::from("/custom/herdr.sock"))
        );
        // A named session composes under the runtime base.
        assert_eq!(
            socket_path(
                None,
                Some("review".to_string()),
                Some(OsString::from("/run/user/1001")),
            ),
            Some(PathBuf::from("/run/user/1001/herdr-core/review.sock"))
        );
        // No session falls back to `default`.
        assert_eq!(
            socket_path(None, None, Some(OsString::from("/tmp/x"))),
            Some(PathBuf::from("/tmp/x/herdr-core/default.sock"))
        );
        // No runtime base leaves the path unknown.
        assert_eq!(socket_path(None, Some("s".to_string()), None), None);
    }

    #[test]
    fn a_silent_server_times_out_within_the_bound_and_releases_the_socket() {
        let dir = socket_dir();
        let path = dir.join("default.sock");
        // Accept the connection, consume the request, but never reply. The
        // end-to-end bound must fire, the call must return inside a generous
        // ceiling, and the worker must then close its end: the server observes
        // the client's EOF, which proves the socket was released, not leaked.
        let listener = UnixListener::bind(&path).unwrap();
        let (closed_tx, closed_rx) = std::sync::mpsc::channel::<()>();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 256];
                loop {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => {
                            let _ = closed_tx.send(());
                            break;
                        }
                        Ok(_) => continue,
                    }
                }
            }
        });
        let client = SocketHerdrControl::at_with_timeout(&path, Duration::from_millis(200));
        let started = Instant::now();
        assert!(matches!(client.hello(), Err(HerdrError::Transport(_))));
        assert!(started.elapsed() < Duration::from_secs(2));
        // The worker finished and dropped its stream: the server saw the close.
        closed_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the client worker did not release the socket");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_partial_response_that_never_completes_times_out_and_releases_the_socket() {
        let dir = socket_dir();
        let path = dir.join("default.sock");
        // Reply to the handshake, then for the call send a partial line with no
        // terminating newline and never finish it. A per-read idle timeout alone
        // would be reset by the trickle; the whole-exchange bound must still fire,
        // the call must return inside a generous ceiling, and the worker must then
        // close its end, which the server observes as EOF.
        let listener = UnixListener::bind(&path).unwrap();
        let (closed_tx, closed_rx) = std::sync::mpsc::channel::<()>();
        thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream);
                // Read and answer the hello (id 1).
                let mut line = String::new();
                let _ = reader.read_line(&mut line);
                let mut out = serde_json::to_vec(&json!({
                    "jsonrpc": "2.0", "id": 1, "result": {"version": "0.1.23"},
                }))
                .unwrap();
                out.push(b'\n');
                reader.get_mut().write_all(&out).unwrap();
                reader.get_mut().flush().unwrap();
                // Read the call request (id 2), then trickle a partial, unfinished
                // response line and stall, keeping the connection open.
                let mut call = String::new();
                let _ = reader.read_line(&mut call);
                let _ = reader
                    .get_mut()
                    .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"result\"");
                let _ = reader.get_mut().flush();
                // Hold the connection until the client releases it.
                let mut buf = [0u8; 64];
                loop {
                    match reader.get_mut().read(&mut buf) {
                        Ok(0) | Err(_) => {
                            let _ = closed_tx.send(());
                            break;
                        }
                        Ok(_) => continue,
                    }
                }
            }
        });
        let client = SocketHerdrControl::at_with_timeout(&path, Duration::from_millis(300));
        let started = Instant::now();
        assert!(matches!(client.read("t1"), Err(HerdrError::Transport(_))));
        assert!(started.elapsed() < Duration::from_secs(3));
        closed_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("the client worker did not release the socket on a partial response");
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
