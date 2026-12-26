//! Execution hosts: identity, executor, capacity and observed availability.
//!
//! Pure domain types with no I/O. A host records how an execution backend is
//! reached (a local Herdr core or a configured remote address), the worktrees
//! root it offers and the A2A scope it is trusted to expose. Availability is
//! observed by the daemon and mapped here from a transport-level outcome to a
//! health state. Health never carries a licensing verdict: licensing is an
//! engine concern and is kept separate by design.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Where a host runs relative to this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostKind {
    Local,
    Remote,
}

/// The execution backend a host exposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Executor {
    Herdr,
    LocalRunner,
    RemoteDaemon,
}

/// Observed availability of a host's execution service.
///
/// Connected: the service answered. Unreachable: the executor is installed but
/// the service did not answer, or a configured connection was refused. Offline:
/// the executor is not installed. Stale: the last observation is older than the
/// freshness window and is shown as last known. Untested: no verification path
/// is available for this host. Unknown: never observed. No variant encodes a
/// licensing outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostHealth {
    Unknown,
    Connected,
    Unreachable,
    Offline,
    Stale,
    Untested,
}

/// A registered execution host with its observed availability.
///
/// `executor_version`, `health` and `observed_at_ms` hold the last observation
/// and are updated by a host test; they persist so a reload shows the last
/// known state rather than a blank one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Host {
    pub id: String,
    pub name: String,
    pub kind: HostKind,
    pub executor: Executor,
    pub address: String,
    #[serde(default)]
    pub os: Option<String>,
    pub worktrees_root: String,
    pub concurrency_limit: u32,
    #[serde(default)]
    pub a2a_scope: Option<String>,
    #[serde(default)]
    pub executor_version: Option<String>,
    #[serde(default = "unknown_health")]
    pub health: HostHealth,
    #[serde(default)]
    pub observed_at_ms: Option<u64>,
}

fn unknown_health() -> HostHealth {
    HostHealth::Unknown
}

/// The mutable configuration fields supplied to create or replace a host.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostInput {
    pub name: String,
    pub kind: HostKind,
    pub executor: Executor,
    pub address: String,
    #[serde(default)]
    pub os: Option<String>,
    pub worktrees_root: String,
    pub concurrency_limit: u32,
    #[serde(default)]
    pub a2a_scope: Option<String>,
}

/// Why a host's fields are not valid.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HostError {
    #[error("host field '{field}' must not be empty")]
    Empty { field: &'static str },
    #[error("host concurrency limit must be at least 1")]
    InvalidCapacity,
}

/// The outcome of probing a host's execution service, produced by the daemon's
/// transport and mapped to a [`HostHealth`] here so the mapping is testable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The service answered; the executor version if it reported one.
    Reachable { version: Option<String> },
    /// The executor is installed but its service did not answer.
    ExecutorStopped,
    /// The executor is not installed or not present.
    NotInstalled,
    /// No verification path is available for this host.
    NoVerificationPath,
}

/// Map a transport probe outcome to a health state. The licensing of an engine
/// is deliberately not an input and not an output here.
pub fn health_from_probe(outcome: &ProbeOutcome) -> HostHealth {
    match outcome {
        ProbeOutcome::Reachable { .. } => HostHealth::Connected,
        ProbeOutcome::ExecutorStopped => HostHealth::Unreachable,
        ProbeOutcome::NotInstalled => HostHealth::Offline,
        ProbeOutcome::NoVerificationPath => HostHealth::Untested,
    }
}

/// Whether an observation taken at `observed_at_ms` is older than `ttl_ms` at
/// `now_ms`. A host never observed (None) is treated as stale.
pub fn is_stale(observed_at_ms: Option<u64>, now_ms: u64, ttl_ms: u64) -> bool {
    match observed_at_ms {
        Some(ts) => now_ms.saturating_sub(ts) > ttl_ms,
        None => true,
    }
}

impl Host {
    /// Build a host from input with a server-assigned id, health unknown.
    pub fn from_input(id: String, input: HostInput) -> Self {
        Host {
            id,
            name: input.name,
            kind: input.kind,
            executor: input.executor,
            address: input.address,
            os: input.os,
            worktrees_root: input.worktrees_root,
            concurrency_limit: input.concurrency_limit,
            a2a_scope: input.a2a_scope,
            executor_version: None,
            health: HostHealth::Unknown,
            observed_at_ms: None,
        }
    }

    /// Replace the mutable configuration fields, keeping id and observation.
    pub fn apply_input(&mut self, input: HostInput) {
        self.name = input.name;
        self.kind = input.kind;
        self.executor = input.executor;
        self.address = input.address;
        self.os = input.os;
        self.worktrees_root = input.worktrees_root;
        self.concurrency_limit = input.concurrency_limit;
        self.a2a_scope = input.a2a_scope;
    }

    /// Validate the host's own configuration fields.
    pub fn validate(&self) -> Result<(), HostError> {
        if self.name.trim().is_empty() {
            return Err(HostError::Empty { field: "name" });
        }
        if self.address.trim().is_empty() {
            return Err(HostError::Empty { field: "address" });
        }
        if self.worktrees_root.trim().is_empty() {
            return Err(HostError::Empty {
                field: "worktrees_root",
            });
        }
        if self.concurrency_limit < 1 {
            return Err(HostError::InvalidCapacity);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> Host {
        Host::from_input(
            "h1".to_string(),
            HostInput {
                name: "Local".to_string(),
                kind: HostKind::Local,
                executor: Executor::Herdr,
                address: "This device".to_string(),
                os: Some("Linux".to_string()),
                worktrees_root: "/ws/wt".to_string(),
                concurrency_limit: 4,
                a2a_scope: Some("A2A-US-011".to_string()),
            },
        )
    }

    #[test]
    fn a_valid_host_passes_and_starts_unknown() {
        let h = host();
        assert!(h.validate().is_ok());
        assert_eq!(h.health, HostHealth::Unknown);
        assert_eq!(h.observed_at_ms, None);
    }

    #[test]
    fn empty_fields_and_zero_capacity_are_rejected() {
        let mut h = host();
        h.name = "  ".to_string();
        assert_eq!(h.validate(), Err(HostError::Empty { field: "name" }));
        let mut c = host();
        c.concurrency_limit = 0;
        assert_eq!(c.validate(), Err(HostError::InvalidCapacity));
    }

    #[test]
    fn health_from_probe_is_distinct_and_never_a_license_verdict() {
        assert_eq!(
            health_from_probe(&ProbeOutcome::Reachable { version: None }),
            HostHealth::Connected
        );
        assert_eq!(
            health_from_probe(&ProbeOutcome::ExecutorStopped),
            HostHealth::Unreachable
        );
        assert_eq!(
            health_from_probe(&ProbeOutcome::NotInstalled),
            HostHealth::Offline
        );
        assert_eq!(
            health_from_probe(&ProbeOutcome::NoVerificationPath),
            HostHealth::Untested
        );
    }

    #[test]
    fn staleness_uses_the_window_and_treats_never_observed_as_stale() {
        assert!(is_stale(None, 1_000, 500));
        assert!(!is_stale(Some(900), 1_000, 500));
        assert!(is_stale(Some(100), 1_000, 500));
    }

    #[test]
    fn apply_input_keeps_id_and_observation() {
        let mut h = host();
        h.health = HostHealth::Connected;
        h.observed_at_ms = Some(42);
        h.apply_input(HostInput {
            name: "Renamed".to_string(),
            kind: HostKind::Remote,
            executor: Executor::RemoteDaemon,
            address: "studio-linux".to_string(),
            os: None,
            worktrees_root: "/srv/wt".to_string(),
            concurrency_limit: 8,
            a2a_scope: None,
        });
        assert_eq!(h.id, "h1");
        assert_eq!(h.name, "Renamed");
        assert_eq!(h.kind, HostKind::Remote);
        // The last observation is preserved across a configuration edit.
        assert_eq!(h.health, HostHealth::Connected);
        assert_eq!(h.observed_at_ms, Some(42));
    }

    #[test]
    fn health_serializes_in_snake_case() {
        assert_eq!(
            serde_json::to_string(&HostHealth::Unreachable).unwrap(),
            "\"unreachable\""
        );
        assert_eq!(
            serde_json::to_string(&Executor::Herdr).unwrap(),
            "\"herdr\""
        );
    }
}
