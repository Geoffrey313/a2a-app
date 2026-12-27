//! Execution sessions: durable identity, reconciliation and log redaction.
//!
//! Pure domain logic with no I/O. A session is the daemon's durable record of
//! one terminal observed on a host. Its identity is stable: the host id and the
//! terminal address. The daemon observes terminals through its Herdr transport
//! and hands the authorized observations here; [`reconcile`] folds them into the
//! prior session set so a reload or a core restart keeps the same identities and
//! the last known detail. Authorization is a boundary: only terminals whose
//! labels match the host's A2A scope are sessions at all. Log text is redacted
//! here before it ever leaves the process.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The lifecycle state of a session.
///
/// Live, Idle and Working are occupied states derived from a live terminal and
/// its agent word. Exited is a terminal state backed by positive proof of
/// finish. Unavailable means a previously known session was missing from an
/// otherwise successful inventory, so its last detail is kept but it no longer
/// holds a slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Live,
    Idle,
    Working,
    Exited,
    Unavailable,
}

impl SessionState {
    /// Whether the state occupies a capacity slot.
    pub fn occupies_slot(self) -> bool {
        matches!(self, Self::Live | Self::Idle | Self::Working)
    }

    /// Whether the state is terminal (finished and not reusable in place).
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Exited)
    }
}

/// A durable session record.
///
/// `id` is the stable composite `host_id:terminal_address`. The run, user story,
/// role, engine and model come from the terminal's A2A labels. `synthetic_command`
/// is a neutral description built from whitelisted labels only, never from the
/// terminal's raw argv.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub host_id: String,
    pub terminal_address: String,
    #[serde(default)]
    pub run_id: Option<String>,
    #[serde(default)]
    pub us: Option<String>,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    pub state: SessionState,
    pub last_seen_at_ms: u64,
    #[serde(default)]
    pub exit_reason: Option<String>,
    pub generation: u32,
    #[serde(default)]
    pub worktree: Option<String>,
    #[serde(default)]
    pub synthetic_command: Option<String>,
}

/// A2A label keys read from a terminal. Only these labels are ever consulted.
pub const LABEL_RUN_ID: &str = "a2a.run_id";
pub const LABEL_US: &str = "a2a.us";
pub const LABEL_ROLE: &str = "a2a.role";
pub const LABEL_ENGINE: &str = "a2a.engine";
pub const LABEL_MODEL: &str = "a2a.model";

/// One terminal as observed by the daemon's Herdr transport, already reduced to
/// the facts this module needs. The daemon builds it from a `terminal.list` or
/// `terminal.get` result; this module never sees raw transport frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalObservation {
    pub terminal_address: String,
    pub labels: BTreeMap<String, String>,
    /// True when the terminal has finished (positive proof of finish).
    pub finished: bool,
    /// The finish reason or exit summary, when finished.
    pub exit_reason: Option<String>,
    /// The agent's own status word on a live terminal (OSC 7501 root), if any.
    pub agent_word: Option<String>,
    /// The terminal working directory, used as the session worktree.
    pub worktree: Option<String>,
}

/// The stable session id for a host and terminal address.
pub fn session_id(host_id: &str, terminal_address: &str) -> String {
    format!("{host_id}:{terminal_address}")
}

/// Whether a terminal's labels fall within a host's A2A scope.
///
/// Authorization requires a configured scope. A terminal is in scope when its
/// user-story label equals the scope, or its run-id or user-story label begins
/// with the scope, so a scope may name a single run or a whole user story. With
/// no configured scope, nothing is authorized.
pub fn in_scope(a2a_scope: Option<&str>, labels: &BTreeMap<String, String>) -> bool {
    let Some(scope) = a2a_scope else {
        return false;
    };
    let scope = scope.trim();
    if scope.is_empty() {
        return false;
    }
    let us = labels.get(LABEL_US).map(String::as_str);
    let run = labels.get(LABEL_RUN_ID).map(String::as_str);
    if us == Some(scope) {
        return true;
    }
    if us.is_some_and(|v| v.starts_with(scope)) {
        return true;
    }
    run.is_some_and(|v| v.starts_with(scope))
}

/// Whether a stored session still falls within a host's current A2A scope.
///
/// This mirrors [`in_scope`] but reads a session's own run and user-story
/// fields, so the current scope governs sessions already in the registry, not
/// only freshly observed terminals. With no configured scope, nothing is
/// authorized.
pub fn session_in_scope(a2a_scope: Option<&str>, session: &Session) -> bool {
    let mut labels = BTreeMap::new();
    if let Some(us) = &session.us {
        labels.insert(LABEL_US.to_string(), us.clone());
    }
    if let Some(run) = &session.run_id {
        labels.insert(LABEL_RUN_ID.to_string(), run.clone());
    }
    in_scope(a2a_scope, &labels)
}

/// Map a terminal observation to a live or finished session state. Absence from
/// an inventory is handled by [`reconcile`], not here.
pub fn state_from_observation(obs: &TerminalObservation) -> SessionState {
    if obs.finished {
        return SessionState::Exited;
    }
    match obs.agent_word.as_deref().map(str::trim) {
        Some("working") => SessionState::Working,
        Some("idle") | Some("done") | Some("blocked") | Some("waiting") => SessionState::Idle,
        _ => SessionState::Live,
    }
}

/// Build the neutral synthetic command shown for a session, from whitelisted
/// labels only. The terminal's raw argv is never read into this string.
pub fn synthetic_command(labels: &BTreeMap<String, String>) -> Option<String> {
    let parts: Vec<&str> = [LABEL_ENGINE, LABEL_ROLE, LABEL_US]
        .iter()
        .filter_map(|k| labels.get(*k).map(String::as_str))
        .filter(|v| !v.is_empty())
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

/// The number of sessions that currently occupy a capacity slot.
pub fn used_slots(sessions: &[Session]) -> u32 {
    sessions.iter().filter(|s| s.state.occupies_slot()).count() as u32
}

fn label(labels: &BTreeMap<String, String>, key: &str) -> Option<String> {
    labels
        .get(key)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Fold a successful, authorized inventory into the prior session set.
///
/// `observations` must already be restricted to terminals in the host's scope;
/// this function assumes authorization was enforced at the transport boundary.
/// Rules: an observed terminal upserts its session by stable identity, keeping
/// the generation unless a terminal reuses an address that had exited, which
/// bumps it. A prior occupied session absent from this inventory becomes
/// Unavailable with its last detail kept. A prior Exited session stays in the
/// set as history. Callers that could not complete an inventory must not call
/// this function: they keep the prior set and its freshness unchanged.
pub fn reconcile(
    host_id: &str,
    now_ms: u64,
    prior: &[Session],
    observations: &[TerminalObservation],
) -> Vec<Session> {
    let mut prior_by_addr: BTreeMap<&str, &Session> = BTreeMap::new();
    for s in prior {
        prior_by_addr.insert(s.terminal_address.as_str(), s);
    }
    let observed_addrs: std::collections::BTreeSet<&str> = observations
        .iter()
        .map(|o| o.terminal_address.as_str())
        .collect();

    let mut out: Vec<Session> = Vec::new();

    // Upsert every observed terminal.
    for obs in observations {
        let state = state_from_observation(obs);
        let previous = prior_by_addr.get(obs.terminal_address.as_str()).copied();
        let generation = match previous {
            // A terminal address reused after a terminal state is a new run in
            // place: bump the generation so the reuse is not mistaken for the
            // prior exited session.
            Some(p) if p.state.is_terminal() && !state.is_terminal() => p.generation + 1,
            Some(p) => p.generation,
            None => 1,
        };
        out.push(Session {
            id: session_id(host_id, &obs.terminal_address),
            host_id: host_id.to_string(),
            terminal_address: obs.terminal_address.clone(),
            run_id: label(&obs.labels, LABEL_RUN_ID),
            us: label(&obs.labels, LABEL_US),
            role: label(&obs.labels, LABEL_ROLE),
            engine: label(&obs.labels, LABEL_ENGINE),
            model: label(&obs.labels, LABEL_MODEL),
            state,
            last_seen_at_ms: now_ms,
            exit_reason: obs.exit_reason.clone(),
            generation,
            worktree: obs.worktree.clone(),
            synthetic_command: synthetic_command(&obs.labels),
        });
    }

    // Carry prior sessions that this inventory did not observe.
    for s in prior {
        if observed_addrs.contains(s.terminal_address.as_str()) {
            continue;
        }
        if s.state.is_terminal() {
            // Exited sessions stay as history, unchanged.
            out.push(s.clone());
        } else {
            // A previously occupied session missing from a successful inventory
            // is no longer running; keep its last detail and free its slot.
            let mut gone = s.clone();
            gone.state = SessionState::Unavailable;
            out.push(gone);
        }
    }

    out.sort_by(|a, b| a.terminal_address.cmp(&b.terminal_address));
    out
}

/// Redact likely secrets from a block of terminal text before it leaves the
/// process. The pass is conservative and token based: it masks the value side
/// of secret-bearing assignments, bearer credentials, and long opaque tokens.
/// It never adds content and preserves the surrounding layout.
pub fn redact_secrets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut carry = Carry::None;
    while !rest.is_empty() {
        // Whitespace between tokens, newlines included, is emitted to preserve
        // layout, except inside a quoted value under redaction, where it is part
        // of the secret and dropped. Scanning the whole text (rather than line by
        // line) is what lets a multi-line JSON object be parsed as one value.
        let ws_end = rest
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(rest.len());
        if ws_end > 0 {
            let ws = &rest[..ws_end];
            carry = match std::mem::replace(&mut carry, Carry::None) {
                // Inside a quoted secret under a sensitive key: whitespace between
                // tokens is part of the value and is dropped.
                Carry::RedactUntilQuote(q) => Carry::RedactUntilQuote(q),
                // Masking the rest of a line: same-line spaces are dropped, but the
                // first newline ends the masked region and the rest of the log is
                // emitted and stays selectable.
                Carry::RedactUntilLineEnd => match ws.find('\n') {
                    Some(nl) => {
                        out.push_str(&ws[nl..]);
                        Carry::None
                    }
                    None => Carry::RedactUntilLineEnd,
                },
                // Buffering a quoted value that spans fragments: whitespace between
                // tokens, newlines included, is part of the value and is kept in the
                // buffer until the closing quote. Buffering across newlines keeps the
                // context, so a credential on a later line of the same quoted value is
                // redacted with the rest at the close instead of leaking as plain
                // text. An unbounded value that never closes is masked at end of text.
                Carry::BufferQuoted { quote, mut inner } => {
                    inner.push_str(ws);
                    Carry::BufferQuoted { quote, inner }
                }
                other => {
                    out.push_str(ws);
                    other
                }
            };
            rest = &rest[ws_end..];
            if rest.is_empty() {
                break;
            }
        }
        // A JSON object or array, possibly spanning lines, at a value boundary is
        // redacted by parsing it over the whole remaining text, so nested fields,
        // quoted keys with any spacing, scheme colons in values and a separator
        // fused with its value are all handled structurally. The boundary is a
        // clean `None`, or a hint word that set `SepThenRedact` whose separator
        // did not follow: that word was not a key, so its pending state is void
        // and must not divert a following object to the token heuristic.
        let at_value_boundary = match carry {
            Carry::None => true,
            Carry::SepThenRedact => !rest.starts_with([':', '=']),
            _ => false,
        };
        if at_value_boundary && rest.starts_with(['{', '[']) {
            if let Some(consumed) = redact_json_prefix(rest, &mut out) {
                rest = &rest[consumed..];
                carry = Carry::None;
                continue;
            }
        }
        let tok_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let token = &rest[..tok_end];
        rest = &rest[tok_end..];
        carry = process_token(token, carry, &mut out);
    }
    // An unterminated quoted value at the end of the text cannot be verified, so
    // its buffered content is masked rather than dropped or exposed.
    if let Carry::BufferQuoted { .. } = carry {
        out.push_str(REDACTED);
    }
    out
}

const REDACTED: &str = "«redacted»";
const SECRET_HINTS: [&str; 8] = [
    "key",
    "token",
    "secret",
    "password",
    "passwd",
    "auth",
    "credential",
    "bearer",
];
const AUTH_SCHEMES: [&str; 5] = ["bearer", "basic", "digest", "token", "apikey"];

/// What the previous token asks of the next one. The pass is token based but a
/// secret is often split across tokens (`Authorization: Bearer <cred>`,
/// `password = <cred>`, or a quoted value with spaces), so one token can arm the
/// redaction of what follows.
#[derive(PartialEq)]
enum Carry {
    None,
    /// Redact the next value token (an auth scheme word is passed through).
    RedactNext,
    /// Expect a separator token, then redact the value (`key = value`).
    SepThenRedact,
    /// Inside a quoted value being redacted; consume tokens until the matching
    /// closing quote, which ends the value.
    RedactUntilQuote(char),
    /// A credential fragment could not be delimited with confidence within its
    /// token; suppress the rest of the current line, keeping the other lines of
    /// the log intact and selectable.
    RedactUntilLineEnd,
    /// A quoted value under an ordinary key (or a standalone quoted string) that
    /// did not close in its opening fragment: accumulate the inner text across
    /// fragments and same-line whitespace until the closing quote, then redact
    /// the whole inner at once. Nothing is emitted raw before the close, so a
    /// secret at the start of a value with spaces is still masked, while benign
    /// multi-word content stays readable.
    BufferQuoted {
        quote: char,
        inner: String,
    },
}

fn process_token(token: &str, carry: Carry, out: &mut String) -> Carry {
    match carry {
        Carry::RedactUntilQuote(q) => match find_closing_quote(token, q) {
            // The closing quote ends the value. Characters before it are the tail
            // of the secret and are suppressed; the remainder is re-processed so a
            // further field in the same fragment is not copied out raw.
            Some(idx) => {
                out.push(q);
                redact_tail(&token[idx + q.len_utf8()..], out)
            }
            // Still inside the value: the whole token is suppressed.
            None => Carry::RedactUntilQuote(q),
        },
        Carry::BufferQuoted { quote, mut inner } => match find_closing_quote(token, quote) {
            // The closing quote ends the value. The buffered inner, plus the part
            // of this token before the close, is redacted as one whole; the
            // remainder of the token is re-processed so a further field is not
            // copied out raw.
            Some(idx) => {
                inner.push_str(&token[..idx]);
                emit_quoted_content(&inner, out);
                out.push(quote);
                redact_tail(&token[idx + quote.len_utf8()..], out)
            }
            // Still inside the value: keep buffering the whole token.
            None => {
                inner.push_str(token);
                Carry::BufferQuoted { quote, inner }
            }
        },
        Carry::RedactNext => {
            // Keep an auth scheme word visible and redact what follows it.
            if is_auth_scheme(token) {
                out.push_str(token);
                Carry::RedactNext
            } else if let Some(q) = opening_quote(token) {
                begin_quoted_redaction(token, q, "", out)
            } else {
                out.push_str(REDACTED);
                Carry::None
            }
        }
        Carry::SepThenRedact => {
            // The separator may be its own token (`key : value`) or share a token
            // with the value (`key :value`). In both cases the pending key is
            // sensitive, so emit the separator and mask the value that follows it.
            match token.chars().next() {
                Some(sep @ (':' | '=')) => {
                    out.push(sep);
                    handle_keyed_value(true, &token[sep.len_utf8()..], out)
                }
                // Not the expected separator: the hint word was not a key after
                // all, so process this token from scratch.
                _ => redact_token(token, out),
            }
        }
        // A token on a line being masked is suppressed; the line ends at the next
        // newline, handled in the whitespace scan.
        Carry::RedactUntilLineEnd => Carry::RedactUntilLineEnd,
        Carry::None => redact_token(token, out),
    }
}

fn redact_token(token: &str, out: &mut String) -> Carry {
    // `Bearer <token>`: mask the following token too.
    if token.eq_ignore_ascii_case("bearer") {
        out.push_str(token);
        return Carry::RedactNext;
    }
    // Classify the leading element before treating any `:` or `=` as a key/value
    // separator, so a scheme colon or a quoted array element is never misread as
    // a key and copied out.

    // A structural delimiter: emit it and re-process the remainder.
    if let Some(c) = token.chars().next().filter(|c| is_structural(*c)) {
        out.push(c);
        return redact_tail(&token[c.len_utf8()..], out);
    }
    // A quoted string. It is a key when a `:`/`=` immediately follows its close;
    // otherwise it is a standalone string, checked by content format.
    if let Some(q) = opening_quote(token) {
        let after = &token[q.len_utf8()..];
        return match find_closing_quote(after, q) {
            Some(idx) => {
                let inner = &after[..idx];
                let rest = &after[idx + q.len_utf8()..];
                match leading_kv_separator(rest) {
                    Some((sep, value)) => {
                        out.push(q);
                        out.push_str(inner);
                        out.push(q);
                        out.push(sep);
                        handle_keyed_value(hints_secret(inner), value, out)
                    }
                    None => {
                        out.push(q);
                        emit_quoted_content(inner, out);
                        out.push(q);
                        // A quoted secret-hint key may be separated from its `:`/`=`
                        // by whitespace, leaving the separator (and value) in later
                        // tokens. When nothing follows the closing quote in this
                        // token, carry the same "redact the next value" state the
                        // bare hint-word path uses, so the value is still masked.
                        if rest.is_empty() && hints_secret_word(inner) {
                            return Carry::SepThenRedact;
                        }
                        redact_tail(rest, out)
                    }
                }
            }
            // Unterminated in this fragment: emit the opening quote and buffer the
            // inner across fragments until the close, so a spaced quoted string is
            // not copied out raw before its content can be checked.
            None => {
                out.push(q);
                Carry::BufferQuoted {
                    quote: q,
                    inner: after.to_string(),
                }
            }
        };
    }
    // A credential-bearing URL scalar, recognized before the `:` of `://` could
    // be read as a separator.
    match scan_url(token) {
        UrlScan::Masked(redacted, consumed) => {
            out.push_str(&redacted);
            return redact_tail(&token[consumed..], out);
        }
        UrlScan::LineUnsafe => {
            out.push_str(REDACTED);
            return Carry::RedactUntilLineEnd;
        }
        UrlScan::NotCredential => {}
    }
    // A whole opaque credential (a known prefix, or a long base64/hex run whose
    // only `=` is trailing padding).
    if is_padded_opaque(token) {
        out.push_str(REDACTED);
        return Carry::None;
    }
    // A bare key: a `:`/`=` separator that occurs before any structural
    // delimiter. The value's sensitivity follows the key name.
    if let Some((idx, sep)) = bare_key_separator(token) {
        let k = &token[..idx];
        let value = &token[idx + sep.len_utf8()..];
        out.push_str(k);
        out.push(sep);
        return handle_keyed_value(hints_secret(k), value, out);
    }
    // A bare secret-hint key word expects a separator then its value.
    if hints_secret_word(token) {
        out.push_str(token);
        return Carry::SepThenRedact;
    }
    // A bare scalar up to the next structural delimiter: content-checked, and the
    // remainder re-processed.
    redact_value_then_tail(token, out)
}

/// Handle the value of a `key<sep>value` pair whose key and separator have just
/// been emitted. A sensitive key masks its value (a quoted value whole, a bare
/// value up to its delimiter) and re-processes the remainder; a non-sensitive
/// key runs the value through the content checks.
fn handle_keyed_value(key_is_sensitive: bool, value: &str, out: &mut String) -> Carry {
    if !key_is_sensitive {
        return redact_value_then_tail(value, out);
    }
    // An empty value means the value is the next token.
    if value.is_empty() {
        return Carry::RedactNext;
    }
    // A quoted value may hold spaces and span tokens or lines.
    if let Some(q) = opening_quote(value) {
        return begin_quoted_redaction(value, q, "", out);
    }
    // An auth scheme is the value's scheme word, not the secret: the credential
    // follows it (`Authorization:Bearer <cred>`). Keep the scheme and redact the
    // next token, like the standalone `Bearer <cred>` path.
    if is_auth_scheme(value) {
        out.push_str(value);
        return Carry::RedactNext;
    }
    // A bare value is masked up to the next structural delimiter; the remainder
    // (further fields of the same record) is re-processed.
    let end = bare_value_end(value);
    out.push_str(REDACTED);
    redact_tail(&value[end..], out)
}

/// If `rest` begins with a `:` or `=` key/value separator, return it and the
/// value that follows.
fn leading_kv_separator(rest: &str) -> Option<(char, &str)> {
    match rest.chars().next() {
        Some(c @ (':' | '=')) => Some((c, &rest[c.len_utf8()..])),
        _ => None,
    }
}

/// The byte index and kind of a bare key's `:`/`=` separator: the earliest such
/// separator, but only when no structural delimiter precedes it. A structural
/// delimiter first means the leading element is a scalar or nested structure,
/// not a `key:value` pair.
fn bare_key_separator(token: &str) -> Option<(usize, char)> {
    let (sep_idx, sep) = first_separator(token)?;
    if let Some(s) = token.find(|c: char| is_structural(c)) {
        if s < sep_idx {
            return None;
        }
    }
    Some((sep_idx, sep))
}

/// Whether `c` opens, closes or separates a structured value (JSON object,
/// array or grouped list). Such a character is emitted verbatim and never hides
/// a scalar: the content around it is examined separately.
fn is_structural(c: char) -> bool {
    matches!(c, '{' | '}' | '[' | ']' | '(' | ')' | ',' | ';')
}

/// Emit one value of a non-sensitive field, bounded to the next field, then
/// re-process the remainder of the fragment. A quoted value is kept verbatim up
/// to its close; a bare value is kept unless it is itself a credential-bearing
/// URL or an opaque run, which are masked. Only the delimited value is emitted,
/// never the rest of the record, so a later sensitive field is still parsed.
fn redact_value_then_tail(value: &str, out: &mut String) -> Carry {
    if let Some(q) = opening_quote(value) {
        let after = &value[q.len_utf8()..];
        return match find_closing_quote(after, q) {
            Some(idx) => {
                out.push(q);
                // The content checks apply inside the quotes too: a quoted URL or
                // opaque credential under an ordinary key is still a credential.
                emit_quoted_content(&after[..idx], out);
                out.push(q);
                redact_tail(&after[idx + q.len_utf8()..], out)
            }
            // The value is not closed in this fragment: emit the opening quote and
            // buffer the inner across fragments until the close, so a spaced value
            // is not copied out raw before its content can be checked.
            None => {
                out.push(q);
                Carry::BufferQuoted {
                    quote: q,
                    inner: after.to_string(),
                }
            }
        };
    }
    // A structural delimiter at the start (an object or array open or close, or
    // a separator): emit it and re-process the remainder, so a field nested under
    // an ordinary key is examined at each level, and a value that begins at a
    // delimiter never re-feeds the same slice to itself.
    if let Some(c) = value.chars().next().filter(|c| is_structural(*c)) {
        out.push(c);
        return redact_tail(&value[c.len_utf8()..], out);
    }
    match scan_url(value) {
        UrlScan::Masked(redacted, consumed) => {
            out.push_str(&redacted);
            return redact_tail(&value[consumed..], out);
        }
        UrlScan::LineUnsafe => {
            out.push_str(REDACTED);
            return Carry::RedactUntilLineEnd;
        }
        UrlScan::NotCredential => {}
    }
    let end = bare_value_end(value);
    let field = &value[..end];
    if is_opaque_secret(field) {
        out.push_str(REDACTED);
    } else {
        out.push_str(field);
    }
    redact_tail(&value[end..], out)
}

/// Emit the content of a quoted value. The content is run through the same
/// redaction as any other text, so a credential URL keeps its scheme, host and
/// path but loses its userinfo, an opaque credential is masked whole, a
/// `key=value` secret or a credential URL embedded in the content is masked, and
/// nothing after a recognized URL is copied out raw. Everything else is kept.
fn emit_quoted_content(inner: &str, out: &mut String) {
    out.push_str(&redact_secrets(inner));
}

/// Re-process the remainder of a fragment left after a field has been handled,
/// so later fields pass through the same redaction rather than being copied raw.
/// The tail is strictly shorter than the input, so the recursion terminates.
fn redact_tail(tail: &str, out: &mut String) -> Carry {
    if tail.is_empty() {
        Carry::None
    } else {
        redact_token(tail, out)
    }
}

/// The byte index and kind of the earliest `=` or `:` separator in `token`.
fn first_separator(token: &str) -> Option<(usize, char)> {
    let eq = token.find('=');
    let colon = token.find(':');
    match (eq, colon) {
        (Some(a), Some(b)) => Some(if a < b { (a, '=') } else { (b, ':') }),
        (Some(a), None) => Some((a, '=')),
        (None, Some(b)) => Some((b, ':')),
        (None, None) => None,
    }
}

/// The byte index where a bare (unquoted) value ends: the first structural
/// delimiter that separates it from the next field, or the end of the fragment.
fn bare_value_end(value: &str) -> usize {
    value.find([',', '}', ']', ')', ';']).unwrap_or(value.len())
}

/// The opening quote of `value` if it starts with one, else `None`.
fn opening_quote(value: &str) -> Option<char> {
    match value.chars().next() {
        Some(c @ ('"' | '\'')) => Some(c),
        _ => None,
    }
}

/// Begin redacting a quoted value that starts at `value` (already known to open
/// with `q`), after emitting `prefix` (such as `key=`). The opening quote and
/// the marker are emitted now; if the closing quote is in the same token the
/// value is closed here, otherwise the caller stays in `RedactUntilQuote`.
fn begin_quoted_redaction(value: &str, q: char, prefix: &str, out: &mut String) -> Carry {
    out.push_str(prefix);
    out.push(q);
    out.push_str(REDACTED);
    let after = &value[q.len_utf8()..];
    match find_closing_quote(after, q) {
        Some(idx) => {
            out.push(q);
            // Re-process the remainder: a compact record may pack more fields.
            redact_tail(&after[idx + q.len_utf8()..], out)
        }
        None => Carry::RedactUntilQuote(q),
    }
}

/// The byte index of the first `q` in `s` that closes a quoted value, skipping a
/// backslash-escaped quote (`\"`). A backslash escapes the next character, so an
/// escaped quote is part of the value, not its terminator. Returns `None` when
/// the value is not closed within `s`, which means it continues (another token
/// or the next line).
fn find_closing_quote(s: &str, q: char) -> Option<usize> {
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' {
            escaped = true;
            continue;
        }
        if c == q {
            return Some(i);
        }
    }
    None
}

fn hints_secret(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    SECRET_HINTS.iter().any(|h| key.contains(h))
}

fn hints_secret_word(token: &str) -> bool {
    token.len() <= 24 && !token.contains('=') && !token.contains(':') && hints_secret(token)
}

fn is_auth_scheme(token: &str) -> bool {
    let token = token.to_ascii_lowercase();
    AUTH_SCHEMES.contains(&token.as_str())
}

/// How a value that begins with `scheme://` is treated by the free-text scanner.
enum UrlScan {
    /// Not a credential URL at this position: either no `scheme://`, or a plain
    /// host URL with no userinfo anywhere. The caller handles the value by its
    /// ordinary rules.
    NotCredential,
    /// A credential URL with a provably clean userinfo: the userinfo is masked
    /// and the scheme, host and path are kept. The rendered text and the number
    /// of input bytes it consumed.
    Masked(String, usize),
    /// A credential '@' sits past the authority's earliest terminator, so the URL
    /// boundary is ambiguous in free text and cannot be resolved safely. The
    /// caller masks it and suppresses the rest of the current line, keeping the
    /// other lines of the log intact and selectable.
    LineUnsafe,
}

/// Classify a token that may begin with a credential-bearing URL.
///
/// RFC 3986 allows a userinfo to hold sub-delims such as ',', ';', ')', '=' and
/// a host (reg-name) to hold them too, so a `scheme://...@...` string packed with
/// other fields is genuinely ambiguous in free text: the same bytes can be one
/// URL (userinfo then host) or a URL followed by compact fields. Only one case is
/// unambiguous: a userinfo '@' reachable from the scheme without crossing a field
/// delimiter, a path/query/fragment delimiter or whitespace. There the userinfo
/// is masked and the host and path are kept. In every other case that still holds
/// a '@', the boundary cannot be resolved, so the rest of the line is masked
/// rather than guessed. A token with no '@' past the scheme carries no userinfo.
fn scan_url(value: &str) -> UrlScan {
    let Some(scheme_end) = value.find("://") else {
        return UrlScan::NotCredential;
    };
    // The scheme must sit at the very start of the value; otherwise the `://`
    // belongs to something that is not a URL anchored here (such as `key=url`).
    if scheme_end == 0
        || !value[..scheme_end]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
    {
        return UrlScan::NotCredential;
    }
    let scheme = &value[..scheme_end];
    let after_scheme = scheme_end + 3;
    let rest = &value[after_scheme..];
    // The authority ends at the earliest of a path/query/fragment delimiter, a
    // field delimiter, or whitespace. Taking the field delimiter too keeps the
    // authority from reaching into a following compact field; and a '/', '?' or
    // '#' in a later field always sits after a field delimiter, so it is never
    // mistaken for this authority's end. A quote or an apostrophe does not end
    // the authority: the apostrophe is a legal userinfo sub-delim.
    let path_delim = rest
        .find(|c: char| matches!(c, '/' | '?' | '#') || c.is_whitespace())
        .unwrap_or(rest.len());
    let field_delim = bare_value_end(rest);
    let auth_end = path_delim.min(field_delim);

    // A userinfo '@' before the earliest terminator has no field delimiter in
    // front of it, so the credential URL is unambiguous: mask the userinfo and
    // keep the scheme, host and path (the host and path run to the next field
    // delimiter, so a following packed field is not consumed).
    if let Some(at) = rest[..auth_end].find('@') {
        let end = at + bare_value_end(&rest[at..]);
        return UrlScan::Masked(
            format!("{scheme}://{REDACTED}{}", &rest[at..end]),
            after_scheme + end,
        );
    }
    // No '@' before the terminator, and none later either: a plain host URL with
    // no credentials to mask.
    if !rest[auth_end..].contains('@') {
        return UrlScan::NotCredential;
    }
    // A '@' lies past the earliest terminator. A field delimiter before it may be
    // part of the userinfo, or the '@' may belong to a later field, and the two
    // cannot be told apart in free text. Mask the rest of the line conservatively.
    UrlScan::LineUnsafe
}

/// Whether `token` is a whole opaque credential whose only `=` characters are
/// trailing base64 padding. A `=` before the padding run is a `key=value`
/// separator and is handled by the assignment path, not here.
fn is_padded_opaque(token: &str) -> bool {
    if !is_opaque_secret(token) {
        return false;
    }
    !token.trim_end_matches('=').contains('=')
}

fn is_opaque_secret(token: &str) -> bool {
    // Common credential prefixes with a payload are always masked.
    let known_prefix = ["sk-", "ghp_", "gho_", "xoxb-", "xoxp-", "AKIA"]
        .iter()
        .any(|p| token.starts_with(p) && token.len() > p.len() + 8);
    if known_prefix {
        return true;
    }
    // Otherwise, a long run of base64/hex-like characters with no spacing.
    if token.len() < 32 {
        return false;
    }
    token
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '_' | '-' | '='))
}

/// Redact a JSON object or array that begins at `src`. On a successful parse,
/// emit the re-serialized, redacted value and return the number of input bytes
/// it consumed, so the caller resumes right after it. On any parse error return
/// `None`, so a `{`/`[` that does not open well-formed JSON falls back to the
/// token heuristic. Parsing the structure, rather than scanning tokens, is what
/// makes nested objects, arrays, quoted keys with arbitrary spacing and scheme
/// colons in values safe in one place.
fn redact_json_prefix(src: &str, out: &mut String) -> Option<usize> {
    let mut stream = serde_json::Deserializer::from_str(src).into_iter::<serde_json::Value>();
    let mut value = match stream.next()? {
        Ok(value) => value,
        Err(_) => return None,
    };
    let consumed = stream.byte_offset();
    redact_json_value(&mut value);
    let rendered = serde_json::to_string(&value).ok()?;
    out.push_str(&rendered);
    Some(consumed)
}

/// Mask secrets inside a parsed JSON value in place. A value under a sensitive
/// key is masked whole, whatever its shape, so no secret under such a key can
/// survive in a child. Any other value is walked: objects and arrays recurse,
/// and a string scalar is checked by format (credential URL or opaque token).
fn redact_json_value(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if hints_secret(key) {
                    *child = Value::String(REDACTED.to_string());
                } else {
                    redact_json_value(child);
                }
            }
        }
        Value::Array(items) => {
            for item in items.iter_mut() {
                redact_json_value(item);
            }
        }
        Value::String(text) => {
            if let Some(masked) = redact_scalar_string(text) {
                *text = masked;
            }
        }
        _ => {}
    }
}

/// Mask secrets inside a JSON string scalar, independent of any field name. The
/// content is run back through the redaction, so a credential is caught whether
/// it is the whole value (a URL or opaque token) or embedded in free text (a
/// `key=value`, a `Bearer <cred>`, or an opaque run among ordinary words).
/// Returns `None` when nothing changed, so plain text is kept verbatim. This
/// terminates: a field value is a strictly shorter slice than the fragment that
/// contained it, so any nested structure bottoms out.
fn redact_scalar_string(text: &str) -> Option<String> {
    let redacted = redact_secrets(text);
    if redacted != text {
        Some(redacted)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn obs(addr: &str, pairs: &[(&str, &str)]) -> TerminalObservation {
        TerminalObservation {
            terminal_address: addr.to_string(),
            labels: labels(pairs),
            finished: false,
            exit_reason: None,
            agent_word: None,
            worktree: Some("/ws/wt/a2a-us-011".to_string()),
        }
    }

    #[test]
    fn scope_authorizes_only_matching_labels() {
        let scope = Some("A2A-US-011");
        assert!(in_scope(scope, &labels(&[(LABEL_US, "A2A-US-011")])));
        assert!(in_scope(
            scope,
            &labels(&[(LABEL_RUN_ID, "A2A-US-011-6071bcb1bd48")])
        ));
        // A different user story is refused.
        assert!(!in_scope(scope, &labels(&[(LABEL_US, "A2A-US-010")])));
        // No configured scope authorizes nothing.
        assert!(!in_scope(None, &labels(&[(LABEL_US, "A2A-US-011")])));
        assert!(!in_scope(Some("  "), &labels(&[(LABEL_US, "A2A-US-011")])));
    }

    #[test]
    fn state_maps_from_finish_and_agent_word() {
        let mut o = obs("t1", &[]);
        o.finished = true;
        assert_eq!(state_from_observation(&o), SessionState::Exited);
        let mut w = obs("t1", &[]);
        w.agent_word = Some("working".to_string());
        assert_eq!(state_from_observation(&w), SessionState::Working);
        let mut i = obs("t1", &[]);
        i.agent_word = Some("idle".to_string());
        assert_eq!(state_from_observation(&i), SessionState::Idle);
        // A live terminal with no agent word is Live, not Unavailable.
        assert_eq!(state_from_observation(&obs("t1", &[])), SessionState::Live);
    }

    #[test]
    fn synthetic_command_uses_whitelisted_labels_only() {
        let cmd = synthetic_command(&labels(&[
            (LABEL_ENGINE, "claude"),
            (LABEL_ROLE, "implementer"),
            (LABEL_US, "A2A-US-011"),
            ("argv", "secret --token xyz"),
        ]));
        assert_eq!(cmd.as_deref(), Some("claude · implementer · A2A-US-011"));
        assert!(synthetic_command(&labels(&[])).is_none());
    }

    #[test]
    fn reconcile_keeps_identity_and_frees_absent_slots() {
        let prior = reconcile(
            "h1",
            100,
            &[],
            &[
                obs("t1", &[(LABEL_US, "A2A-US-011")]),
                obs("t2", &[(LABEL_US, "A2A-US-011")]),
            ],
        );
        assert_eq!(prior.len(), 2);
        assert_eq!(used_slots(&prior), 2);
        assert_eq!(prior[0].id, "h1:t1");

        // A later inventory sees only t1: t2 becomes Unavailable but is kept.
        let next = reconcile("h1", 200, &prior, &[obs("t1", &[(LABEL_US, "A2A-US-011")])]);
        assert_eq!(next.len(), 2);
        let t2 = next.iter().find(|s| s.terminal_address == "t2").unwrap();
        assert_eq!(t2.state, SessionState::Unavailable);
        // t1 keeps its identity and refreshed last-seen.
        let t1 = next.iter().find(|s| s.terminal_address == "t1").unwrap();
        assert_eq!(t1.id, "h1:t1");
        assert_eq!(t1.last_seen_at_ms, 200);
        assert_eq!(used_slots(&next), 1);
    }

    #[test]
    fn a_finished_terminal_stays_as_history_and_reuse_bumps_generation() {
        let mut finished = obs("t1", &[(LABEL_US, "A2A-US-011")]);
        finished.finished = true;
        finished.exit_reason = Some("exited 0".to_string());
        let first = reconcile("h1", 100, &[], &[finished]);
        assert_eq!(first[0].state, SessionState::Exited);
        assert_eq!(first[0].generation, 1);

        // Inventory no longer lists it: the exited session stays as history.
        let kept = reconcile("h1", 150, &first, &[]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].state, SessionState::Exited);

        // The same address comes back live: a new generation in place.
        let reused = reconcile("h1", 200, &kept, &[obs("t1", &[(LABEL_US, "A2A-US-011")])]);
        assert_eq!(reused[0].state, SessionState::Live);
        assert_eq!(reused[0].generation, 2);
    }

    #[test]
    fn redaction_masks_secrets_and_keeps_plain_text() {
        let text = "OPENAI_API_KEY=sk-abcdef0123456789ABCDEF\nAuthorization: Bearer ghp_0123456789abcdefABCDEFxyz\nrunning tests now\nhash 0123456789abcdef0123456789abcdef0123";
        let out = redact_secrets(text);
        assert!(!out.contains("sk-abcdef0123456789ABCDEF"));
        assert!(!out.contains("ghp_0123456789abcdefABCDEFxyz"));
        assert!(out.contains("OPENAI_API_KEY=«redacted»"));
        assert!(out.contains("Bearer «redacted»"));
        // Ordinary output is preserved verbatim.
        assert!(out.contains("running tests now"));
        // A long opaque hash is masked.
        assert!(!out.contains("0123456789abcdef0123456789abcdef0123"));
    }

    #[test]
    fn redaction_covers_split_separators_and_url_credentials() {
        // A value after `:` and a space, as a separate token.
        let colon = redact_secrets("password: hunter2SuperSecret");
        assert!(colon.contains("password: «redacted»"));
        assert!(!colon.contains("hunter2SuperSecret"));

        // A value after ` = ` across three tokens.
        let spaced = redact_secrets("api_key = hunter2SuperSecret");
        assert!(spaced.contains("api_key = «redacted»"));
        assert!(!spaced.contains("hunter2SuperSecret"));

        // An auth scheme stays visible, the credential after it does not.
        let auth = redact_secrets("Authorization: Bearer abcdefGHIJKL0123456789");
        assert!(auth.contains("Bearer «redacted»"));
        assert!(!auth.contains("abcdefGHIJKL0123456789"));

        // Credentials embedded in a URL userinfo are removed, host kept.
        let url = redact_secrets("clone https://alice:s3cr3tTokenValue@git.example.com/repo.git");
        assert!(url.contains("https://«redacted»@git.example.com/repo.git"));
        assert!(!url.contains("s3cr3tTokenValue"));

        // Ordinary prose that merely mentions a hint word is left alone.
        let prose = redact_secrets("the password is too weak to keep");
        assert_eq!(prose, "the password is too weak to keep");
    }

    #[test]
    fn redaction_covers_quoted_values_with_spaces() {
        // A quoted assignment value with spaces is redacted whole, keeping the
        // key, the quotes and any text after the closing quote.
        let assigned = redact_secrets("api_key=\"abc def ghi\" done");
        assert!(assigned.contains("api_key=\"«redacted»\""));
        assert!(assigned.contains(" done"));
        assert!(!assigned.contains("abc def ghi"));

        // A quoted authorization header value holds the scheme and the token in
        // one quoted field; the whole field is removed.
        let header = redact_secrets("Authorization: \"Bearer abc def\"");
        assert!(header.contains("Authorization: \"«redacted»\""));
        assert!(!header.contains("Bearer abc def"));
        assert!(!header.contains("abc def"));

        // Single quotes are handled the same way.
        let single = redact_secrets("password='one two three'");
        assert!(single.contains("password='«redacted»'"));
        assert!(!single.contains("one two three"));
    }

    #[test]
    fn a_quoted_value_ends_only_at_an_unescaped_closing_quote() {
        // An escaped quote inside the value is not its terminator: the value runs
        // to the real closing quote, so nothing after the escaped quote leaks.
        let escaped = redact_secrets(r#"token="a\"b c" tail"#);
        assert!(escaped.contains("token=\"«redacted»\""));
        assert!(escaped.contains(" tail"));
        assert!(!escaped.contains("a\\\"b"));
        assert!(!escaped.contains(" c\""));
        // A following assignment is processed normally, proving the mask state
        // was released at the closing quote and not before.
        let after = redact_secrets(r#"token="a\"b" name=plain"#);
        assert!(after.contains("token=\"«redacted»\""));
        assert!(after.contains("name=plain"));
    }

    #[test]
    fn redaction_masks_every_sensitive_field_in_a_compact_record() {
        // A compact JSON log packs several fields with no whitespace. Every
        // sensitive field must be masked, not only the first, and the structure
        // and non-sensitive values must be kept.
        let compact = redact_secrets(r#"{"api_key":"abc","token":"def"}"#);
        assert!(compact.contains("\"api_key\":\"«redacted»\""));
        assert!(compact.contains("\"token\":\"«redacted»\""));
        assert!(!compact.contains("abc"));
        assert!(!compact.contains("def"));

        // A non-sensitive field before a sensitive one keeps its value, and the
        // sensitive field that follows in the same fragment is still masked.
        let mixed = redact_secrets(r#"{"a":"x","password":"hunter2"}"#);
        assert!(mixed.contains("\"a\":\"x\""));
        assert!(mixed.contains("\"password\":\"«redacted»\""));
        assert!(!mixed.contains("hunter2"));

        // A bare sensitive value stops at the field delimiter; the following
        // field is preserved and re-processed.
        let bare = redact_secrets("api_key=abc,color=blue");
        assert!(bare.contains("api_key=«redacted»"));
        assert!(bare.contains("color=blue"));
        assert!(!bare.contains("abc"));

        // A non-sensitive URL field keeps its host and path but not its userinfo,
        // and a sensitive field packed after it in the same record is still
        // masked rather than copied out as the URL's trailing suffix.
        let url_record =
            redact_secrets("url=https://alice:s3cr3tTokenValue@git.example.com/repo,token=def456");
        assert!(url_record.contains("url=https://«redacted»@git.example.com/repo"));
        assert!(url_record.contains("token=«redacted»"));
        assert!(!url_record.contains("s3cr3tTokenValue"));
        assert!(!url_record.contains("def456"));

        // A padded base64/hex blob whose only separator is its `=` padding is a
        // whole opaque credential, masked before any assignment split, so it is
        // not mistaken for a `key=value` pair and copied out.
        let padded = redact_secrets("YWxpY2U6c3VwZXJzZWNyZXRfcGFkZGVkX3Rva2Vu==");
        assert_eq!(padded, "«redacted»");

        // A quoted URL under an ordinary (non-sensitive) key keeps its host and
        // path but loses its userinfo, even though the key is not a secret hint.
        let quoted_url = redact_secrets(
            r#"{"endpoint":"https://alice:s3cr3tTokenValue@git.example.com/repo","token":"def456"}"#,
        );
        assert!(quoted_url.contains("\"https://«redacted»@git.example.com/repo\""));
        assert!(quoted_url.contains("\"token\":\"«redacted»\""));
        assert!(!quoted_url.contains("s3cr3tTokenValue"));
        assert!(!quoted_url.contains("def456"));

        // A quoted opaque credential under an ordinary key is masked by its
        // format, not its field name.
        let quoted_opaque = redact_secrets(r#"{"blob":"sk-abcdef0123456789ABCDEF0123"}"#);
        assert!(quoted_opaque.contains("\"blob\":\"«redacted»\""));
        assert!(!quoted_opaque.contains("sk-abcdef0123456789ABCDEF0123"));

        // A sensitive field inside a nested object under an ordinary key is still
        // masked, and a non-sensitive sibling is kept.
        let nested = redact_secrets(r#"{"meta":{"api_key":"abc123"},"ok":"keep"}"#);
        assert!(nested.contains("\"api_key\":\"«redacted»\""));
        assert!(nested.contains("\"ok\":\"keep\""));
        assert!(!nested.contains("abc123"));

        // Fields inside an array of objects are examined at each level.
        let array = redact_secrets(r#"{"items":[{"token":"t0p"},{"name":"keep"}]}"#);
        assert!(array.contains("\"token\":\"«redacted»\""));
        assert!(array.contains("\"name\":\"keep\""));
        assert!(!array.contains("t0p"));

        // Deep nesting is handled at every level.
        let deep = redact_secrets(r#"{"a":{"b":{"password":"hunter2"}}}"#);
        assert!(deep.contains("\"password\":\"«redacted»\""));
        assert!(!deep.contains("hunter2"));

        // Scalar array elements are examined by format, not treated as keys: a
        // quoted URL element keeps host and path but loses its userinfo, even
        // though its scheme colon is not a field separator.
        let url_array =
            redact_secrets(r#"{"urls":["https://alice:s3cr3tTokenValue@git.example.com/r"]}"#);
        assert!(url_array.contains("\"https://«redacted»@git.example.com/r\""));
        assert!(!url_array.contains("s3cr3tTokenValue"));

        // An opaque credential as a bare array element is masked, and a following
        // object's field separator does not pull the element into a key.
        let mixed = redact_secrets(r#"["sk-abcdef0123456789ABCDEF0123",{"name":"keep"}]"#);
        assert!(mixed.contains("\"«redacted»\""));
        assert!(mixed.contains("\"name\":\"keep\""));
        assert!(!mixed.contains("sk-abcdef0123456789ABCDEF0123"));

        // A quoted sensitive key separated from its colon by whitespace: the key,
        // the separator and the value land in separate tokens, yet the value is
        // still masked, like the bare `key : value` form.
        let spaced_quoted = redact_secrets(r#"{"api_key" : "s3cr3tValue"}"#);
        assert!(spaced_quoted.contains("\"«redacted»\""));
        assert!(!spaced_quoted.contains("s3cr3tValue"));
        // The bare spaced form was already covered and stays masked.
        let spaced_bare = redact_secrets("api_key : s3cr3tValue");
        assert!(spaced_bare.contains("api_key : «redacted»"));
        assert!(!spaced_bare.contains("s3cr3tValue"));
    }

    #[test]
    fn structured_json_is_redacted_by_parsing() {
        // A separator fused with its value inside an object: the structural parse
        // masks the value whatever the spacing around the colon.
        let fused = redact_secrets(r#"{"api_key" :"s3cr3tValue"}"#);
        assert!(fused.contains("\"api_key\":\"«redacted»\""));
        assert!(!fused.contains("s3cr3tValue"));

        // The same fused separator unwrapped (no surrounding object) is handled by
        // the heuristic carry, not the parser, and the value is still masked.
        let fused_bare = redact_secrets(r#"api_key :"s3cr3tValue""#);
        assert!(fused_bare.contains("api_key :\"«redacted»\""));
        assert!(!fused_bare.contains("s3cr3tValue"));
        let fused_bare_plain = redact_secrets("token :hunter2");
        assert!(fused_bare_plain.contains("token :«redacted»"));
        assert!(!fused_bare_plain.contains("hunter2"));

        // A JSON object embedded in a free-text line: the surrounding words are
        // kept and the object is redacted structurally, including a nested field.
        let embedded = redact_secrets(r#"request {"user":"bob","creds":{"password":"p"}} handled"#);
        assert!(embedded.contains("request "));
        assert!(embedded.contains(" handled"));
        assert!(embedded.contains("\"user\":\"bob\""));
        assert!(embedded.contains("\"password\":\"«redacted»\""));
        assert!(!embedded.contains("\"p\""));

        // A value under a sensitive key is masked whole even when it is an object,
        // so no child field survives.
        let whole = redact_secrets(r#"{"auth":{"user":"bob","pass":"p"}}"#);
        assert!(whole.contains("\"auth\":\"«redacted»\""));
        assert!(!whole.contains("bob"));
        assert!(!whole.contains("\"pass\""));

        // A malformed object (unterminated) does not panic and falls back to the
        // token heuristic, which still masks the sensitive field.
        let malformed = redact_secrets(r#"{"token":"abc""#);
        assert!(malformed.contains("\"token\":\"«redacted»\""));
        assert!(!malformed.contains("abc"));

        // A secret embedded in the free text of a non-sensitive field is masked:
        // the field's content is itself run through the redaction.
        let embedded_opaque =
            redact_secrets(r#"{"log":"starting sk-abcdef0123456789ABCDEF0123 run"}"#);
        assert!(embedded_opaque.contains("«redacted»"));
        assert!(!embedded_opaque.contains("sk-abcdef0123456789ABCDEF0123"));
        let embedded_url = redact_secrets(
            r#"{"note":"clone https://alice:s3cr3tTokenValue@git.example.com/repo now"}"#,
        );
        assert!(embedded_url.contains("https://«redacted»@git.example.com/repo"));
        assert!(!embedded_url.contains("s3cr3tTokenValue"));
        // An assignment embedded in a field's text is masked too.
        let embedded_kv = redact_secrets(r#"{"detail":"env password=hunter2 set"}"#);
        assert!(embedded_kv.contains("password=«redacted»"));
        assert!(!embedded_kv.contains("hunter2"));
    }

    #[test]
    fn multiline_json_objects_are_parsed_and_redacted() {
        // A pretty-printed object spanning several lines is parsed as one value,
        // not left to a line-by-line heuristic that never sees it close.
        let pretty = redact_secrets("{\n  \"api_key\": \"s3cr3tValue\",\n  \"name\": \"keep\"\n}");
        assert!(pretty.contains("\"api_key\":\"«redacted»\""));
        assert!(pretty.contains("\"name\":\"keep\""));
        assert!(!pretty.contains("s3cr3tValue"));

        // A multi-line object after a free-text line: the text line is kept and
        // the object is still parsed across the break.
        let after_text = redact_secrets("event\n{\n  \"token\": \"abc\"\n}");
        assert!(after_text.contains("event"));
        assert!(after_text.contains("\"token\":\"«redacted»\""));
        assert!(!after_text.contains("abc"));

        // A deep multi-line object masks a nested sensitive field at every level.
        let deep = redact_secrets("{\n  \"meta\": {\n    \"password\": \"hunter2\"\n  }\n}");
        assert!(deep.contains("\"password\":\"«redacted»\""));
        assert!(!deep.contains("hunter2"));
    }

    #[test]
    fn authorization_header_masks_the_credential_whatever_the_spacing() {
        // The credential is masked and the scheme word kept, across the spacing
        // variants: a space after the colon, the scheme fused to the colon, and a
        // space before the colon.
        for header in [
            "Authorization: Bearer sk-abcdef0123456789ABCDEF",
            "Authorization:Bearer sk-abcdef0123456789ABCDEF",
            "Authorization :Bearer sk-abcdef0123456789ABCDEF",
        ] {
            let masked = redact_secrets(header);
            assert!(masked.contains("Bearer"), "{header}");
            assert!(masked.contains("«redacted»"), "{header}");
            assert!(!masked.contains("sk-abcdef0123456789ABCDEF"), "{header}");
        }
        // A non-bearer scheme fused to the key is handled the same way.
        let basic = redact_secrets("Authorization:Basic dXNlcjpwYXNzd29yZA==");
        assert!(basic.contains("Basic"));
        assert!(!basic.contains("dXNlcjpwYXNzd29yZA"));
    }

    #[test]
    fn url_userinfo_with_internal_delimiters_is_masked_conservatively() {
        // A userinfo holding a field delimiter (',' ';' ')') cannot be told apart
        // from a URL followed by compact fields, since those characters are legal
        // in both userinfo and host. The ambiguous fragment is masked whole rather
        // than guessed, so no part of the credential survives.
        let bare = redact_secrets("https://alice:s3cr3t,Tok;en)v@git.example.com/repo");
        assert!(bare.contains("«redacted»"));
        assert!(!bare.contains("s3cr3t"));
        assert!(!bare.contains("Tok;en"));
        assert!(!bare.contains("git.example.com"));

        // The same inside a JSON string value: the whole scalar is masked.
        let in_json = redact_secrets(r#"{"endpoint":"https://u:p,a;b)c@host.example.com/x"}"#);
        assert!(in_json.contains("\"endpoint\":\"«redacted»\""));
        assert!(!in_json.contains("p,a;b)c"));
        assert!(!in_json.contains("host.example.com"));
    }

    #[test]
    fn url_userinfo_with_an_apostrophe_and_a_path_less_url_are_masked() {
        // An apostrophe is a legal userinfo sub-delim; it must not end the
        // authority early and leave the credential in clear.
        let apos = redact_secrets("https://alice:s3cr3t'quote@git.example.com/repo");
        assert!(apos.contains("https://«redacted»@git.example.com/repo"));
        assert!(!apos.contains("s3cr3t'quote"));

        // The same inside a JSON string value under an ordinary key.
        let in_json = redact_secrets(r#"{"endpoint":"https://u:p'q@host.example.com/x"}"#);
        assert!(in_json.contains("\"https://«redacted»@host.example.com/x\""));
        assert!(!in_json.contains("p'q"));

        // A URL with no path, followed by a packed sensitive field: the field is
        // not absorbed into the URL. It is re-processed and masked, and the
        // apostrophe in the userinfo is still masked.
        let path_less = redact_secrets("url=https://u:secret'pw@host.example.com,token=def456");
        assert!(path_less.contains("url=https://«redacted»@host.example.com"));
        assert!(path_less.contains("token=«redacted»"));
        assert!(!path_less.contains("secret'pw"));
        assert!(!path_less.contains("def456"));
    }

    #[test]
    fn url_redaction_masks_ambiguous_field_boundaries() {
        // A path-less URL with no userinfo, followed by a sensitive field whose
        // value contains an '@': the '@' could be a userinfo separator reachable
        // from the scheme without crossing a path delimiter, so the boundary is
        // ambiguous and the fragment (here the rest of the line) is masked. No
        // part of the value leaks (the case the i16 and i17 audits raised).
        let line = redact_secrets("url=https://host.example.com,token=user@secret.example");
        assert!(line.contains("url=«redacted»"));
        assert!(!line.contains("secret.example"));
        assert!(!line.contains("user@"));

        // Ambiguous fragment on a line with other content: the line is masked from
        // the fragment on, while the other lines stay intact and selectable.
        let multi = redact_secrets("before\nfoo https://u:pa,ss@host.example.com bar\nafter");
        assert!(multi.contains("before"));
        assert!(multi.contains("after"));
        assert!(multi.contains("foo «redacted»"));
        assert!(!multi.contains("pa,ss"));
        assert!(!multi.contains("bar"));
        assert_eq!(multi.lines().count(), 3);

        // A '/', '?' or '#' in a following field is not taken for this authority's
        // end: the field delimiter before it bounds the authority first, so the
        // ambiguous credential is still masked, not emitted raw.
        let next_field_slash = redact_secrets("https://host.example.com,p=/x@secret.example");
        assert!(next_field_slash.contains("«redacted»"));
        assert!(!next_field_slash.contains("secret.example"));

        // A clean credential URL (userinfo with no field delimiter) still keeps its
        // host and path; only the userinfo is masked.
        let clean = redact_secrets("clone https://alice:s3cr3tToken@git.example.com/repo.git now");
        assert!(clean.contains("https://«redacted»@git.example.com/repo.git"));
        assert!(clean.contains("clone "));
        assert!(clean.contains(" now"));
        assert!(!clean.contains("s3cr3tToken"));

        // A plain URL with no userinfo and no trailing '@' is untouched.
        let plain = redact_secrets("open https://docs.example.com/guide now");
        assert_eq!(plain, "open https://docs.example.com/guide now");
    }

    #[test]
    fn a_quoted_value_redacts_its_whole_content() {
        // After a credential URL inside a quoted value (under an ordinary key), the
        // packed text that follows is re-processed, not copied raw, so a trailing
        // secret is masked.
        let after_url = redact_secrets(
            r#"endpoint="https://u:pw@host.example.com,token=sk-abcdef0123456789ABCDEF""#,
        );
        assert!(after_url.contains("https://«redacted»@host.example.com"));
        assert!(after_url.contains("token=«redacted»"));
        assert!(!after_url.contains("sk-abcdef0123456789ABCDEF"));

        // A key=value secret embedded in the text of a quoted value is masked too.
        let embedded = redact_secrets(r#"note="env password=hunter2SuperSecret set""#);
        assert!(embedded.contains("password=«redacted»"));
        assert!(embedded.contains("env "));
        assert!(embedded.contains(" set"));
        assert!(!embedded.contains("hunter2SuperSecret"));

        // Ordinary quoted prose is kept verbatim.
        let prose = redact_secrets(r#"msg="the build is green now""#);
        assert_eq!(prose, r#"msg="the build is green now""#);
    }

    #[test]
    fn a_quoted_value_that_spans_fragments_is_redacted_before_its_close() {
        // A credential URL at the start of a spaced quoted value under an ordinary
        // key: the value spans whitespace-separated fragments, but its start is not
        // emitted raw before the closing quote is seen.
        let url = redact_secrets(r#"data="https://u:pw@host.example.com and more""#);
        assert!(url.contains("https://«redacted»@host.example.com"));
        assert!(url.contains("and more"));
        assert!(!url.contains("u:pw"));

        // An opaque secret at the very start of a spaced quoted value is masked.
        let opaque = redact_secrets(r#"note="sk-abcdef0123456789ABCDEF tail text""#);
        assert!(!opaque.contains("sk-abcdef0123456789ABCDEF"));
        assert!(opaque.contains("tail text"));

        // Benign multi-word quoted prose under an ordinary key stays readable.
        let prose = redact_secrets(r#"msg="the build is green now and then""#);
        assert_eq!(prose, r#"msg="the build is green now and then""#);

        // A quoted value that spans a line break keeps its context: a credential on
        // a later line of the same value is redacted at the close, not leaked.
        let multiline =
            redact_secrets("entry=\"starts here\ntoken=sk-abcdef0123456789ABCDEF ends\" done");
        assert!(!multiline.contains("sk-abcdef0123456789ABCDEF"));
        assert!(multiline.contains("done"));

        // A quoted value that never closes is masked at end of text.
        let unterminated = redact_secrets("msg=\"oops never closes sk-abcdef0123456789ABCDEF");
        assert!(unterminated.contains("«redacted»"));
        assert!(!unterminated.contains("sk-abcdef0123456789ABCDEF"));
    }

    #[test]
    fn a_hint_word_before_an_object_does_not_bypass_structural_redaction() {
        // A secret-hint word that is not a key leaves a pending carry; a following
        // object must still be parsed structurally, so an embedded credential in
        // one of its fields (which only the structural path re-checks) is masked.
        let masked = redact_secrets(
            r#"credentials {"msg":"clone https://alice:s3cr3tTokenValue@git.example.com/r now"}"#,
        );
        assert!(masked.contains("credentials "));
        assert!(masked.contains("https://«redacted»@git.example.com/r"));
        assert!(!masked.contains("s3cr3tTokenValue"));
    }

    #[test]
    fn a_quoted_value_that_spans_lines_is_fully_redacted() {
        // A value opened on one line and closed on the next stays masked across
        // the break; no line in between is emitted verbatim.
        let multiline = redact_secrets("api_key=\"line one\nline two\" after");
        assert!(multiline.contains("api_key=\"«redacted»\""));
        assert!(multiline.contains(" after"));
        assert!(!multiline.contains("line one"));
        assert!(!multiline.contains("line two"));
        // A plain line following the closed value is preserved on its own line.
        assert!(multiline.contains("\" after"));
    }

    #[test]
    fn session_scope_governs_stored_sessions() {
        let mut s = Session {
            id: "h1:t1".to_string(),
            host_id: "h1".to_string(),
            terminal_address: "t1".to_string(),
            run_id: Some("A2A-US-011-6071".to_string()),
            us: Some("A2A-US-011".to_string()),
            role: None,
            engine: None,
            model: None,
            state: SessionState::Exited,
            last_seen_at_ms: 1,
            exit_reason: None,
            generation: 1,
            worktree: None,
            synthetic_command: None,
        };
        assert!(session_in_scope(Some("A2A-US-011"), &s));
        // Scope narrowed to another user story drops the stored session.
        assert!(!session_in_scope(Some("A2A-US-010"), &s));
        // Scope removed authorizes nothing, even for a known session.
        assert!(!session_in_scope(None, &s));
        s.us = None;
        s.run_id = None;
        assert!(!session_in_scope(Some("A2A-US-011"), &s));
    }

    #[test]
    fn redaction_preserves_line_count() {
        let text = "line one\nSECRET=sk-abcdefghijklmnop0123\nline three";
        assert_eq!(redact_secrets(text).lines().count(), 3);
    }
}
