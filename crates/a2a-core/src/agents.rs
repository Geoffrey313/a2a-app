//! Agent engines, editable model profiles, offline profile evaluation and
//! role assignment.
//!
//! This module is pure domain logic with no I/O: it owns the engine catalog
//! (example models, never a guaranteed production list), the editable profile
//! shape and its validation, the offline evaluation that yields a typed status,
//! and the mapping from a workflow role to a resolved engine. A profile refers
//! to a provider secret only by environment-variable name; the value is never
//! read, stored or returned here.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// A supported agent engine kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    Claude,
    Codex,
    Qwen,
}

impl EngineKind {
    /// Stable lower-case identifier, matching the serialized form.
    pub fn as_str(self) -> &'static str {
        match self {
            EngineKind::Claude => "claude",
            EngineKind::Codex => "codex",
            EngineKind::Qwen => "qwen",
        }
    }
}

/// Reasoning effort offered by an engine, when it accepts one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
}

/// A catalog entry: an engine kind with example model identifiers.
///
/// The models are examples for the UI, not a guaranteed list of
/// available models and not production constants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineType {
    pub engine: EngineKind,
    pub display_name: String,
    pub example_models: Vec<String>,
}

/// The built-in engine catalog presented to the user.
pub fn engine_catalog() -> Vec<EngineType> {
    vec![
        EngineType {
            engine: EngineKind::Claude,
            display_name: "Claude".to_string(),
            example_models: vec![
                "claude-opus-4-8".to_string(),
                "claude-sonnet-4-6".to_string(),
            ],
        },
        EngineType {
            engine: EngineKind::Codex,
            display_name: "Codex".to_string(),
            example_models: vec!["gpt-6.2-sol".to_string(), "gpt-6.1-sol".to_string()],
        },
        EngineType {
            engine: EngineKind::Qwen,
            display_name: "Qwen".to_string(),
            example_models: vec!["qwen3.8-27b".to_string()],
        },
    ]
}

/// An editable engine profile: an engine kind bound to a model and options.
///
/// `secret_env` names the environment variable holding the provider credential.
/// Only the name is kept here; the value is never read or stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineProfile {
    pub id: String,
    pub name: String,
    pub engine: EngineKind,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_env: Option<String>,
}

/// Why a profile is not valid.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProfileError {
    #[error("profile field '{field}' must not be empty")]
    Empty { field: &'static str },
}

impl EngineProfile {
    /// Validate the profile's own fields.
    ///
    /// Checks that the id, name and model are non-empty and, when present, that
    /// the secret variable name is non-empty. The engine kind is type-checked by
    /// construction.
    pub fn validate(&self) -> Result<(), ProfileError> {
        if self.id.trim().is_empty() {
            return Err(ProfileError::Empty { field: "id" });
        }
        if self.name.trim().is_empty() {
            return Err(ProfileError::Empty { field: "name" });
        }
        if self.model.trim().is_empty() {
            return Err(ProfileError::Empty { field: "model" });
        }
        if matches!(&self.secret_env, Some(s) if s.trim().is_empty()) {
            return Err(ProfileError::Empty {
                field: "secret_env",
            });
        }
        Ok(())
    }
}

/// The typed outcome of evaluating a profile.
///
/// `Unavailable` and `LicenseError` are deliberately distinct: an engine that
/// cannot be reached is not reported as a license problem, and the reverse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileTestStatus {
    Available,
    Unavailable,
    MissingCredential,
    LicenseError,
}

/// A profile evaluation: a status and a neutral human-readable message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileTest {
    pub status: ProfileTestStatus,
    pub message: String,
}

/// Inputs to the offline profile evaluation.
///
/// The probe carries only presence facts, never secret values: which engines
/// are reachable, which environment-variable names are set, and a simulated
/// license signal (no real licensing service exists at this stage).
#[derive(Debug, Clone, Default)]
pub struct ProbeInput {
    pub available_engines: BTreeSet<EngineKind>,
    pub present_env_names: BTreeSet<String>,
    pub license_valid: bool,
}

/// Evaluate a profile against a probe, offline, without touching any secret.
///
/// Precedence: an unreachable engine, then a missing credential, then an
/// invalid license, else available. Each case yields a distinct status.
pub fn evaluate_profile(profile: &EngineProfile, probe: &ProbeInput) -> ProfileTest {
    if !probe.available_engines.contains(&profile.engine) {
        return ProfileTest {
            status: ProfileTestStatus::Unavailable,
            message: format!("engine '{}' is not available", profile.engine.as_str()),
        };
    }
    if let Some(name) = &profile.secret_env {
        if !probe.present_env_names.contains(name) {
            return ProfileTest {
                status: ProfileTestStatus::MissingCredential,
                message: format!("credential environment variable '{name}' is not set"),
            };
        }
    }
    if !probe.license_valid {
        return ProfileTest {
            status: ProfileTestStatus::LicenseError,
            message: "the engine license is not valid".to_string(),
        };
    }
    ProfileTest {
        status: ProfileTestStatus::Available,
        message: "engine reachable and credential present".to_string(),
    }
}

/// A workflow role an engine profile can be assigned to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Implementer,
    Auditor,
    A1,
    A2,
    Arbitrator,
}

/// The resolved engine for a role: the facts a consumer needs to launch it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedEngine {
    pub engine: EngineKind,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
}

/// A mapping from role to the id of the engine profile assigned to it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RoleAssignments {
    pub by_role: BTreeMap<Role, String>,
}

impl RoleAssignments {
    /// Resolve the engine, model and effort assigned to a role.
    ///
    /// Returns `None` when the role has no assignment or the assigned profile id
    /// no longer matches a known profile.
    pub fn resolve(&self, role: Role, profiles: &[EngineProfile]) -> Option<ResolvedEngine> {
        let id = self.by_role.get(&role)?;
        let profile = profiles.iter().find(|p| &p.id == id)?;
        Some(ResolvedEngine {
            engine: profile.engine,
            model: profile.model.clone(),
            reasoning_effort: profile.reasoning_effort,
        })
    }

    /// Every assigned profile id references an existing profile.
    pub fn references_only_known(&self, profiles: &[EngineProfile]) -> bool {
        self.by_role
            .values()
            .all(|id| profiles.iter().any(|p| &p.id == id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(id: &str, engine: EngineKind, secret: Option<&str>) -> EngineProfile {
        EngineProfile {
            id: id.to_string(),
            name: format!("{id} profile"),
            engine,
            model: "example-model".to_string(),
            reasoning_effort: Some(ReasoningEffort::High),
            secret_env: secret.map(str::to_string),
        }
    }

    fn probe(engines: &[EngineKind], env: &[&str], license: bool) -> ProbeInput {
        ProbeInput {
            available_engines: engines.iter().copied().collect(),
            present_env_names: env.iter().map(|s| s.to_string()).collect(),
            license_valid: license,
        }
    }

    #[test]
    fn catalog_lists_the_three_engines() {
        let kinds: Vec<_> = engine_catalog().into_iter().map(|e| e.engine).collect();
        assert_eq!(
            kinds,
            vec![EngineKind::Claude, EngineKind::Codex, EngineKind::Qwen]
        );
    }

    #[test]
    fn empty_required_fields_are_rejected() {
        let mut p = profile("p1", EngineKind::Claude, None);
        p.model = "   ".to_string();
        assert_eq!(p.validate(), Err(ProfileError::Empty { field: "model" }));
        let mut q = profile("p1", EngineKind::Claude, Some(""));
        q.name = "ok".to_string();
        assert_eq!(
            q.validate(),
            Err(ProfileError::Empty {
                field: "secret_env"
            })
        );
    }

    #[test]
    fn unreachable_engine_is_unavailable_not_license_error() {
        let p = profile("p1", EngineKind::Qwen, Some("QWEN_KEY"));
        let test = evaluate_profile(&p, &probe(&[EngineKind::Claude], &["QWEN_KEY"], true));
        assert_eq!(test.status, ProfileTestStatus::Unavailable);
    }

    #[test]
    fn missing_credential_is_distinct() {
        let p = profile("p1", EngineKind::Claude, Some("ANTHROPIC_KEY"));
        let test = evaluate_profile(&p, &probe(&[EngineKind::Claude], &[], true));
        assert_eq!(test.status, ProfileTestStatus::MissingCredential);
        // The message names the variable, never a value.
        assert!(test.message.contains("ANTHROPIC_KEY"));
    }

    #[test]
    fn available_engine_with_bad_license_is_license_error_distinct_from_unavailable() {
        let p = profile("p1", EngineKind::Claude, Some("ANTHROPIC_KEY"));
        let unavailable = evaluate_profile(&p, &probe(&[], &["ANTHROPIC_KEY"], false));
        let license =
            evaluate_profile(&p, &probe(&[EngineKind::Claude], &["ANTHROPIC_KEY"], false));
        assert_eq!(unavailable.status, ProfileTestStatus::Unavailable);
        assert_eq!(license.status, ProfileTestStatus::LicenseError);
        assert_ne!(unavailable.status, license.status);
    }

    #[test]
    fn available_when_reachable_credential_present_and_license_valid() {
        let p = profile("p1", EngineKind::Codex, Some("OPENAI_KEY"));
        let test = evaluate_profile(&p, &probe(&[EngineKind::Codex], &["OPENAI_KEY"], true));
        assert_eq!(test.status, ProfileTestStatus::Available);
    }

    #[test]
    fn a_profile_without_a_secret_skips_the_credential_check() {
        let mut p = profile("p1", EngineKind::Codex, None);
        p.secret_env = None;
        let test = evaluate_profile(&p, &probe(&[EngineKind::Codex], &[], true));
        assert_eq!(test.status, ProfileTestStatus::Available);
    }

    #[test]
    fn role_resolution_returns_engine_model_and_effort() {
        let profiles = vec![profile("p1", EngineKind::Claude, Some("K"))];
        let mut a = RoleAssignments::default();
        a.by_role.insert(Role::Implementer, "p1".to_string());
        let resolved = a.resolve(Role::Implementer, &profiles).unwrap();
        assert_eq!(resolved.engine, EngineKind::Claude);
        assert_eq!(resolved.model, "example-model");
        assert_eq!(resolved.reasoning_effort, Some(ReasoningEffort::High));
        assert!(a.resolve(Role::Auditor, &profiles).is_none());
    }

    #[test]
    fn assignment_to_unknown_profile_is_detected() {
        let profiles = vec![profile("p1", EngineKind::Claude, None)];
        let mut a = RoleAssignments::default();
        a.by_role.insert(Role::Auditor, "missing".to_string());
        assert!(!a.references_only_known(&profiles));
        assert!(a.resolve(Role::Auditor, &profiles).is_none());
    }

    #[test]
    fn status_serializes_in_snake_case() {
        let json = serde_json::to_string(&ProfileTestStatus::LicenseError).unwrap();
        assert_eq!(json, "\"license_error\"");
    }
}
