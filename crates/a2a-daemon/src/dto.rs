//! Typed wire contracts shared by the HTTP server and the loopback client.

use a2a_core::agents::EngineProfile;
use a2a_core::workflow::{Command, Event, FlowState};
use serde::{Deserialize, Serialize};

/// Version of the daemon API contract, returned at the handshake.
pub const PROTOCOL_VERSION: u32 = 1;

/// Response to opening a session: the token plus an initial state snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionHandshake {
    pub session_id: String,
    pub protocol_version: u32,
    pub state: FlowState,
    pub cursor: u64,
}

/// A read of the current flow state and cursor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateView {
    pub state: FlowState,
    pub cursor: u64,
}

/// A command submission body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandRequest {
    pub command: Command,
}

/// An ordered page of events with seq greater than a requested cursor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventsPage {
    pub events: Vec<Event>,
}

/// A typed error body with a stable code and a human-readable message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub code: String,
    pub message: String,
}

/// An engine profile as returned to the UI.
///
/// The profile carries the credential's environment-variable name, never its
/// value; `secret_present` reports only whether that variable is currently set.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineProfileDto {
    #[serde(flatten)]
    pub profile: EngineProfile,
    pub secret_present: bool,
}

/// The body of a profile test request. The license signal is simulated, so the
/// caller may ask for the invalid-license outcome explicitly.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TestProfileRequest {
    #[serde(default)]
    pub simulate_license_invalid: bool,
}
