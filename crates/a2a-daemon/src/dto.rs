//! Typed wire contracts shared by the HTTP server and the loopback client.

use a2a_core::agents::{EngineKind, EngineProfile, Role};
use a2a_core::projects::WorktreeOwner;
use a2a_core::skills::{Skill, SkillProvenance, ValidationStatus};
use a2a_core::spec::SpecPreview;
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

/// A request to resolve a local specification by its source locator.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpecResolveRequest {
    pub source: String,
}

/// A resolved specification: its identity and a bounded preview. The full body
/// stays on the service side and is not sent to the client.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedSpec {
    pub id: String,
    pub title: String,
    pub source: String,
    pub preview: SpecPreview,
}

/// The specification currently attached to the flow, by identity only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachedSpec {
    pub id: String,
    pub title: String,
    pub source: String,
}

/// A read of the attached specification, absent until one is attached.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachedSpecView {
    pub attached: Option<AttachedSpec>,
}

/// Body of a worktree removal: the owner that must match the attachment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeRemoveRequest {
    pub owner: WorktreeOwner,
}

/// A skill as listed in the catalog: metadata only, never the body.
///
/// The body is omitted so a catalog read stays bounded; the full SKILL.md text
/// is returned only by the bounded detail read.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillSummary {
    pub id: String,
    pub name: String,
    pub version: String,
    pub provenance: SkillProvenance,
    pub description: String,
    pub content_hash: String,
    pub engines: Vec<EngineKind>,
    pub roles: Vec<Role>,
    pub status: ValidationStatus,
}

impl From<&Skill> for SkillSummary {
    fn from(skill: &Skill) -> Self {
        SkillSummary {
            id: skill.id.clone(),
            name: skill.name.clone(),
            version: skill.version.clone(),
            provenance: skill.provenance.clone(),
            description: skill.description.clone(),
            content_hash: skill.content_hash.clone(),
            engines: skill.engines.clone(),
            roles: skill.roles.iter().copied().collect(),
            status: skill.status,
        }
    }
}

/// A skill's bounded detail read: its metadata plus the SKILL.md body.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkillDetail {
    #[serde(flatten)]
    pub summary: SkillSummary,
    pub content: String,
}

impl From<&Skill> for SkillDetail {
    fn from(skill: &Skill) -> Self {
        SkillDetail {
            summary: SkillSummary::from(skill),
            content: skill.content.clone(),
        }
    }
}
