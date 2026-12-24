//! Workflow protocol templates: a faithful model of the on-disk workflow
//! manifest, its structural validation, and immutable versioning.
//!
//! This module is pure domain logic with no I/O. A template is a manifest (the
//! `workflow.yaml` shape) plus the protocol files it references. The manifest
//! keeps the fields this module validates and displays as typed fields and
//! preserves every other field verbatim, so versioning never drops manifest
//! content. Validation refuses an inconsistent protocol with a typed reason. A
//! new version is appended and never mutates an earlier one.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

/// A workflow parameter: a typed default and an optional closed set of values.
///
/// `allowed` is optional; when absent, any default is accepted. `default` is
/// typed freely (integer, boolean or string) to match the historical manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Parameter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_key: Option<String>,
    pub default: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowed: Option<Vec<Value>>,
}

/// One lifecycle state with its outgoing transitions.
///
/// `transitions` maps an event name to the destination state. A terminal state
/// such as COMPLETED or a paused state such as BLOCKED may declare none.
/// `agent_by_mode` maps a review mode to the role that owns the state in that
/// mode, as the historical manifest does for its review states. Any other
/// manifest field on the state is preserved in `extra`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateDef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agent_by_mode: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub transitions: BTreeMap<String, String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// The workflow manifest.
///
/// The validated and displayed fields are typed; every other field is kept in
/// `extra` so an import preserves the whole document and a new version never
/// loses manifest content such as the role permission tables or the review
/// topologies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowManifest {
    pub name: String,
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub initial_state: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub terminal_states: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paused_states: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_owner: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub role_files: BTreeMap<String, String>,
    pub protocol_file: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, Parameter>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub states: BTreeMap<String, StateDef>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl WorkflowManifest {
    /// The string default of a parameter, when it has one.
    pub fn param_default_str(&self, key: &str) -> Option<&str> {
        self.parameters.get(key).and_then(|p| p.default.as_str())
    }

    /// The default review mode, `single` when the manifest does not set one.
    pub fn review_mode(&self) -> &str {
        self.param_default_str("review_mode").unwrap_or("single")
    }

    /// The default decomposition, `us` when the manifest does not set one.
    pub fn decomposition(&self) -> &str {
        self.param_default_str("decomposition").unwrap_or("us")
    }

    /// The declared roles, in stable order.
    pub fn roles(&self) -> Vec<String> {
        self.role_files.keys().cloned().collect()
    }
}

/// Why parsing an imported manifest failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TemplateError {
    #[error("manifest is not valid YAML: {0}")]
    Yaml(String),
    #[error("manifest shape is invalid: {0}")]
    Shape(String),
}

/// Parse the real `workflow.yaml` text into a manifest without losing fields.
///
/// The YAML is read into an intermediate JSON value, then into the typed
/// manifest whose `extra` maps keep any field this module does not name.
pub fn parse_manifest_yaml(text: &str) -> Result<WorkflowManifest, TemplateError> {
    let value: Value =
        serde_yaml::from_str(text).map_err(|e| TemplateError::Yaml(e.to_string()))?;
    serde_json::from_value(value).map_err(|e| TemplateError::Shape(e.to_string()))
}

/// Render a manifest back to YAML text for a read-only display.
pub fn to_yaml(manifest: &WorkflowManifest) -> Result<String, TemplateError> {
    serde_yaml::to_string(manifest).map_err(|e| TemplateError::Yaml(e.to_string()))
}

/// Why a template body is not valid.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ValidationError {
    #[error("manifest field '{field}' must not be empty")]
    Empty { field: &'static str },
    #[error("protocol file '{file}' is referenced but not provided")]
    MissingProtocolFile { file: String },
    #[error("role '{role}' references file '{file}' which is not provided")]
    MissingRoleFile { role: String, file: String },
    #[error("state_owner '{owner}' is not a declared role")]
    UnknownStateOwner { owner: String },
    #[error("initial_state '{state}' is not declared in states")]
    UnknownInitialState { state: String },
    #[error("{kind} state '{state}' is not declared in states")]
    UnknownListedState { kind: &'static str, state: String },
    #[error("state '{state}' transition '{event}' targets unknown state '{target}'")]
    UnknownTransitionTarget {
        state: String,
        event: String,
        target: String,
    },
    #[error("state '{state}' references unknown role '{role}'")]
    UnknownStateRole { state: String, role: String },
    #[error("state '{state}' mode '{mode}' references unknown role '{role}'")]
    UnknownStateModeRole {
        state: String,
        mode: String,
        role: String,
    },
    #[error("parameter '{param}' default is not in its allowed set")]
    DefaultNotAllowed { param: String },
}

/// A template: a manifest plus the protocol files it references by name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplateBody {
    pub manifest: WorkflowManifest,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
}

impl TemplateBody {
    /// SHA-256 of the canonical JSON encoding of the manifest.
    pub fn manifest_sha256(&self) -> String {
        let bytes = serde_json::to_vec(&self.manifest).expect("a manifest serializes to JSON");
        sha256_hex(&bytes)
    }

    /// SHA-256 of each protocol file's content, by file name.
    pub fn file_hashes(&self) -> BTreeMap<String, String> {
        self.files
            .iter()
            .map(|(name, content)| (name.clone(), sha256_hex(content.as_bytes())))
            .collect()
    }
}

/// Validate a template body against the manifest's own references.
///
/// Checks that referenced files are present, that `state_owner` is set and is a
/// declared role, that state and role references resolve, that every transition
/// targets a declared state, and that a parameter with an `allowed` set has its
/// default inside it. A state without transitions, such as a terminal or paused
/// state, is accepted.
pub fn validate(body: &TemplateBody) -> Result<(), ValidationError> {
    let m = &body.manifest;
    if m.name.trim().is_empty() {
        return Err(ValidationError::Empty { field: "name" });
    }
    if m.initial_state.trim().is_empty() {
        return Err(ValidationError::Empty {
            field: "initial_state",
        });
    }
    if m.protocol_file.trim().is_empty() {
        return Err(ValidationError::Empty {
            field: "protocol_file",
        });
    }
    if !body.files.contains_key(&m.protocol_file) {
        return Err(ValidationError::MissingProtocolFile {
            file: m.protocol_file.clone(),
        });
    }
    for (role, file) in &m.role_files {
        if !body.files.contains_key(file) {
            return Err(ValidationError::MissingRoleFile {
                role: role.clone(),
                file: file.clone(),
            });
        }
    }
    match &m.state_owner {
        None => {
            return Err(ValidationError::Empty {
                field: "state_owner",
            });
        }
        // Trim only to detect an empty value; the role lookup uses the stored
        // string, so a padded owner is not silently accepted.
        Some(owner) if owner.trim().is_empty() => {
            return Err(ValidationError::Empty {
                field: "state_owner",
            });
        }
        Some(owner) => {
            if !m.role_files.contains_key(owner) {
                return Err(ValidationError::UnknownStateOwner {
                    owner: owner.clone(),
                });
            }
        }
    }
    if !m.states.contains_key(&m.initial_state) {
        return Err(ValidationError::UnknownInitialState {
            state: m.initial_state.clone(),
        });
    }
    for state in &m.terminal_states {
        if !m.states.contains_key(state) {
            return Err(ValidationError::UnknownListedState {
                kind: "terminal",
                state: state.clone(),
            });
        }
    }
    for state in &m.paused_states {
        if !m.states.contains_key(state) {
            return Err(ValidationError::UnknownListedState {
                kind: "paused",
                state: state.clone(),
            });
        }
    }
    for (state, def) in &m.states {
        for (event, target) in &def.transitions {
            if !m.states.contains_key(target) {
                return Err(ValidationError::UnknownTransitionTarget {
                    state: state.clone(),
                    event: event.clone(),
                    target: target.clone(),
                });
            }
        }
        if let Some(agent) = &def.agent {
            if !m.role_files.contains_key(agent) {
                return Err(ValidationError::UnknownStateRole {
                    state: state.clone(),
                    role: agent.clone(),
                });
            }
        }
        for (mode, role) in &def.agent_by_mode {
            if !m.role_files.contains_key(role) {
                return Err(ValidationError::UnknownStateModeRole {
                    state: state.clone(),
                    mode: mode.clone(),
                    role: role.clone(),
                });
            }
        }
    }
    for (name, param) in &m.parameters {
        if let Some(allowed) = &param.allowed {
            if !allowed.contains(&param.default) {
                return Err(ValidationError::DefaultNotAllowed {
                    param: name.clone(),
                });
            }
        }
    }
    Ok(())
}

/// One immutable version of a template.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TemplateVersion {
    pub revision: u32,
    pub body: TemplateBody,
    pub manifest_sha256: String,
    pub file_hashes: BTreeMap<String, String>,
    pub created_at_ms: u64,
}

impl TemplateVersion {
    fn new(revision: u32, body: TemplateBody, created_at_ms: u64) -> Self {
        let manifest_sha256 = body.manifest_sha256();
        let file_hashes = body.file_hashes();
        Self {
            revision,
            body,
            manifest_sha256,
            file_hashes,
            created_at_ms,
        }
    }
}

/// A template with an append-only history of immutable versions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VersionedTemplate {
    pub id: String,
    pub versions: Vec<TemplateVersion>,
}

impl VersionedTemplate {
    /// Create a template at revision 1 from a validated body.
    pub fn create(
        id: String,
        body: TemplateBody,
        created_at_ms: u64,
    ) -> Result<Self, ValidationError> {
        validate(&body)?;
        Ok(Self {
            id,
            versions: vec![TemplateVersion::new(1, body, created_at_ms)],
        })
    }

    /// The latest version. A versioned template always has at least one.
    pub fn current(&self) -> &TemplateVersion {
        self.versions
            .last()
            .expect("a versioned template always has at least one version")
    }

    /// The display name, taken from the current version's manifest.
    pub fn name(&self) -> &str {
        &self.current().body.manifest.name
    }

    /// Validate `body` and append it as the next revision, leaving every
    /// earlier version untouched.
    pub fn add_version(
        &mut self,
        body: TemplateBody,
        created_at_ms: u64,
    ) -> Result<&TemplateVersion, ValidationError> {
        validate(&body)?;
        let revision = self.current().revision + 1;
        self.versions
            .push(TemplateVersion::new(revision, body, created_at_ms));
        Ok(self.current())
    }
}

/// One stage of the display pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineStage {
    pub label: String,
    pub review: bool,
}

/// The readable pipeline for a review mode and decomposition.
///
/// Tickets decomposition shows the scheduling pipeline; otherwise a multi
/// review adds arbitration and a single review is the plain sequence.
pub fn pipeline(review_mode: &str, decomposition: &str) -> Vec<PipelineStage> {
    let stage = |label: &str, review: bool| PipelineStage {
        label: label.to_string(),
        review,
    };
    if decomposition == "tickets" {
        vec![
            stage("Plan", false),
            stage("DAG review", true),
            stage("Fan-out", false),
            stage("Integrate", false),
            stage("Final review", true),
            stage("Writeback", false),
        ]
    } else if review_mode == "multi" {
        vec![
            stage("Plan", false),
            stage("Multi review", true),
            stage("Implement", false),
            stage("Arbitrate", true),
            stage("Writeback", false),
        ]
    } else {
        vec![
            stage("Plan", false),
            stage("Review", true),
            stage("Implement", false),
            stage("Audit", true),
            stage("Writeback", false),
        ]
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn minimal_body() -> TemplateBody {
        let manifest = WorkflowManifest {
            name: "demo".to_string(),
            version: 1,
            description: Some("A demo workflow".to_string()),
            initial_state: "START".to_string(),
            terminal_states: vec!["DONE".to_string()],
            paused_states: vec!["BLOCKED".to_string()],
            state_owner: Some("implementer".to_string()),
            role_files: BTreeMap::from([("implementer".to_string(), "implementer.md".to_string())]),
            protocol_file: "protocol.md".to_string(),
            parameters: BTreeMap::new(),
            states: BTreeMap::from([
                (
                    "START".to_string(),
                    StateDef {
                        agent: Some("implementer".to_string()),
                        agent_by_mode: BTreeMap::new(),
                        transitions: BTreeMap::from([("GO".to_string(), "DONE".to_string())]),
                        extra: BTreeMap::new(),
                    },
                ),
                // A terminal state with no transitions is accepted.
                (
                    "DONE".to_string(),
                    StateDef {
                        agent: None,
                        agent_by_mode: BTreeMap::new(),
                        transitions: BTreeMap::new(),
                        extra: BTreeMap::new(),
                    },
                ),
                (
                    "BLOCKED".to_string(),
                    StateDef {
                        agent: None,
                        agent_by_mode: BTreeMap::new(),
                        transitions: BTreeMap::new(),
                        extra: BTreeMap::new(),
                    },
                ),
            ]),
            extra: BTreeMap::new(),
        };
        TemplateBody {
            manifest,
            files: BTreeMap::from([
                ("protocol.md".to_string(), "protocol".to_string()),
                ("implementer.md".to_string(), "impl".to_string()),
            ]),
        }
    }

    #[test]
    fn a_consistent_body_including_a_state_without_transitions_is_valid() {
        assert_eq!(validate(&minimal_body()), Ok(()));
    }

    #[test]
    fn an_empty_name_is_rejected() {
        let mut b = minimal_body();
        b.manifest.name = "  ".to_string();
        assert_eq!(validate(&b), Err(ValidationError::Empty { field: "name" }));
    }

    #[test]
    fn a_missing_protocol_file_is_rejected() {
        let mut b = minimal_body();
        b.files.remove("protocol.md");
        assert_eq!(
            validate(&b),
            Err(ValidationError::MissingProtocolFile {
                file: "protocol.md".to_string()
            })
        );
    }

    #[test]
    fn a_missing_role_file_is_rejected() {
        let mut b = minimal_body();
        b.files.remove("implementer.md");
        assert!(matches!(
            validate(&b),
            Err(ValidationError::MissingRoleFile { role, .. }) if role == "implementer"
        ));
    }

    #[test]
    fn a_state_owner_outside_the_roles_is_rejected() {
        let mut b = minimal_body();
        b.manifest.state_owner = Some("ghost".to_string());
        assert_eq!(
            validate(&b),
            Err(ValidationError::UnknownStateOwner {
                owner: "ghost".to_string()
            })
        );
    }

    #[test]
    fn an_unknown_transition_target_is_rejected() {
        let mut b = minimal_body();
        b.manifest
            .states
            .get_mut("START")
            .unwrap()
            .transitions
            .insert("GO".to_string(), "NOWHERE".to_string());
        assert_eq!(
            validate(&b),
            Err(ValidationError::UnknownTransitionTarget {
                state: "START".to_string(),
                event: "GO".to_string(),
                target: "NOWHERE".to_string(),
            })
        );
    }

    #[test]
    fn an_unknown_initial_state_is_rejected() {
        let mut b = minimal_body();
        b.manifest.initial_state = "MISSING".to_string();
        assert_eq!(
            validate(&b),
            Err(ValidationError::UnknownInitialState {
                state: "MISSING".to_string()
            })
        );
    }

    #[test]
    fn a_parameter_default_outside_allowed_is_rejected() {
        let mut b = minimal_body();
        b.manifest.parameters.insert(
            "review_mode".to_string(),
            Parameter {
                config_key: None,
                default: json!("triple"),
                allowed: Some(vec![json!("single"), json!("multi")]),
            },
        );
        assert_eq!(
            validate(&b),
            Err(ValidationError::DefaultNotAllowed {
                param: "review_mode".to_string()
            })
        );
    }

    #[test]
    fn a_parameter_without_allowed_accepts_any_typed_default() {
        let mut b = minimal_body();
        b.manifest.parameters.insert(
            "max_parallel_tickets".to_string(),
            Parameter {
                config_key: Some("orchestration.max_parallel_tickets".to_string()),
                default: json!(4),
                allowed: None,
            },
        );
        b.manifest.parameters.insert(
            "outline_auto_writeback".to_string(),
            Parameter {
                config_key: None,
                default: json!(true),
                allowed: None,
            },
        );
        assert_eq!(validate(&b), Ok(()));
    }

    #[test]
    fn a_new_version_is_appended_and_leaves_the_previous_one_byte_identical() {
        let mut t = VersionedTemplate::create("id-1".to_string(), minimal_body(), 10).unwrap();
        let v1_bytes = serde_json::to_vec(&t.versions[0]).unwrap();
        let v1_manifest_sha = t.versions[0].manifest_sha256.clone();

        let mut edited = minimal_body();
        edited.manifest.description = Some("edited".to_string());
        t.add_version(edited, 20).unwrap();

        assert_eq!(t.versions.len(), 2);
        assert_eq!(t.versions[0].revision, 1);
        assert_eq!(t.versions[1].revision, 2);
        assert_eq!(t.current().revision, 2);
        // The first version is unchanged, bytes and content hash alike.
        assert_eq!(serde_json::to_vec(&t.versions[0]).unwrap(), v1_bytes);
        assert_eq!(t.versions[0].manifest_sha256, v1_manifest_sha);
        assert_ne!(t.versions[1].manifest_sha256, v1_manifest_sha);
    }

    #[test]
    fn creating_an_invalid_template_fails_without_producing_a_version() {
        let mut b = minimal_body();
        b.files.remove("protocol.md");
        assert!(VersionedTemplate::create("id".to_string(), b, 0).is_err());
    }

    #[test]
    fn pipeline_varies_by_mode_and_decomposition() {
        let single: Vec<_> = pipeline("single", "us")
            .into_iter()
            .map(|s| s.label)
            .collect();
        assert_eq!(
            single,
            vec!["Plan", "Review", "Implement", "Audit", "Writeback"]
        );
        let multi: Vec<_> = pipeline("multi", "us")
            .into_iter()
            .map(|s| s.label)
            .collect();
        assert!(multi.contains(&"Arbitrate".to_string()));
        let tickets: Vec<_> = pipeline("multi", "tickets")
            .into_iter()
            .map(|s| s.label)
            .collect();
        assert!(tickets.contains(&"Fan-out".to_string()));
    }
}
