//! Skills catalog: provenance, version, content integrity and role binding.
//!
//! This module is pure domain logic with no I/O. A skill carries its SKILL.md
//! body, a content fingerprint (SHA-256) and the workflow roles it is bound to.
//! Import validates the supported SKILL.md formats and a maximum body size; a
//! separate validation step verifies presence and fingerprint for a local skill
//! before it becomes available for its bound roles. A remote reference cannot be
//! verified offline in this delivery, so it stays pending and never becomes
//! available. Roles and engine kinds are reused from the agents module so the
//! workflow roles have a single source of truth.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::agents::{EngineKind, Role};

/// Maximum size, in bytes, of a SKILL.md body accepted at import and therefore
/// of any body stored and served in detail. It sits well below the daemon's
/// transport body limit so an oversize import is rejected with a domain reason
/// rather than a transport error.
pub const MAX_CONTENT_BYTES: usize = 256 * 1024;

/// Where a skill comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillOrigin {
    Local,
    Remote,
}

/// Provenance of a skill: its origin and a textual reference (a manifest path
/// for a local skill, a locator for a remote one). The reference is never
/// resolved over the network in this delivery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillProvenance {
    pub origin: SkillOrigin,
    pub reference: String,
}

/// Whether a skill has been validated for availability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValidationStatus {
    Pending,
    Validated,
}

/// A catalog skill with its content and role bindings.
///
/// `content_hash` is the SHA-256 of `content`, computed at import. `engines`
/// records optional engine compatibility (empty means every engine); it carries
/// no gating logic at this stage. `roles` are the workflow roles the skill is
/// bound to; a skill is available for a role only once it is both validated and
/// bound to that role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skill {
    pub id: String,
    pub name: String,
    pub version: String,
    pub provenance: SkillProvenance,
    pub description: String,
    pub content: String,
    pub content_hash: String,
    #[serde(default)]
    pub engines: Vec<EngineKind>,
    #[serde(default)]
    pub roles: BTreeSet<Role>,
    pub status: ValidationStatus,
}

/// Why a skill is not valid for import.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SkillError {
    #[error("skill field '{field}' must not be empty")]
    Empty { field: &'static str },
    #[error("skill content is malformed: {reason}")]
    MalformedContent { reason: &'static str },
    #[error("skill content exceeds the maximum of {limit} bytes")]
    ContentTooLarge { limit: usize },
}

/// The outcome of validating a stored skill: a status and a neutral message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillValidation {
    pub status: ValidationStatus,
    pub message: String,
}

/// The SHA-256 of `content`, as a lower-case hex string.
pub fn content_hash(content: &str) -> String {
    let digest = Sha256::digest(content.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

impl Skill {
    /// Validate the skill's own fields and content.
    ///
    /// The id and content hash are assigned by the store and not checked here.
    /// A valid skill has non-empty name, version and provenance reference, a
    /// content body within [`MAX_CONTENT_BYTES`], and a body in one of the
    /// supported SKILL.md formats.
    pub fn validate(&self) -> Result<(), SkillError> {
        if self.name.trim().is_empty() {
            return Err(SkillError::Empty { field: "name" });
        }
        if self.version.trim().is_empty() {
            return Err(SkillError::Empty { field: "version" });
        }
        if self.provenance.reference.trim().is_empty() {
            return Err(SkillError::Empty { field: "reference" });
        }
        if self.content.len() > MAX_CONTENT_BYTES {
            return Err(SkillError::ContentTooLarge {
                limit: MAX_CONTENT_BYTES,
            });
        }
        parse_skill_content(&self.content)
    }

    /// Whether the skill is available for `role`: validated and bound to it.
    pub fn available_for(&self, role: Role) -> bool {
        self.status == ValidationStatus::Validated && self.roles.contains(&role)
    }
}

/// Validate a SKILL.md body against the supported formats.
///
/// Two shapes are accepted, matching the configured skills: an optional YAML
/// frontmatter block delimited by `---` lines (well-formed YAML that declares a
/// non-empty `name`), followed by a Markdown body whose first non-empty line is
/// a level-1 heading `# `; or that heading directly, with no frontmatter.
fn parse_skill_content(content: &str) -> Result<(), SkillError> {
    let lines: Vec<&str> = content.lines().collect();
    let Some(first) = lines.iter().position(|l| !l.trim().is_empty()) else {
        return Err(SkillError::MalformedContent {
            reason: "content is empty",
        });
    };

    // A frontmatter delimiter is a line that is exactly `---` at the start of the
    // line (column 0). A `---` indented inside a YAML block scalar, e.g. a
    // `description: |` value, is content, not a terminator, so match on the
    // end-trimmed line only and never after stripping leading whitespace.
    let is_delimiter = |line: &str| line.trim_end() == "---";
    let body_start = if is_delimiter(lines[first]) {
        let Some(offset) = lines[first + 1..].iter().position(|l| is_delimiter(l)) else {
            return Err(SkillError::MalformedContent {
                reason: "unterminated YAML frontmatter",
            });
        };
        let close = first + 1 + offset;
        let frontmatter = lines[first + 1..close].join("\n");
        let value: serde_yaml::Value =
            serde_yaml::from_str(&frontmatter).map_err(|_| SkillError::MalformedContent {
                reason: "invalid YAML frontmatter",
            })?;
        let has_name = value
            .get("name")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        if !has_name {
            return Err(SkillError::MalformedContent {
                reason: "YAML frontmatter must declare a non-empty name",
            });
        }
        close + 1
    } else {
        first
    };

    match lines[body_start..].iter().find(|l| !l.trim().is_empty()) {
        Some(line) if line.trim_start().starts_with("# ") => Ok(()),
        _ => Err(SkillError::MalformedContent {
            reason: "body must start with a level-1 Markdown heading",
        }),
    }
}

/// Verify a stored skill's presence and content fingerprint for the supported
/// (local) context.
///
/// A local skill whose stored content is still well-formed and whose recomputed
/// hash matches is validated. A remote reference cannot be verified offline in
/// this delivery, so it stays pending with an explicit reason and never becomes
/// available for a role.
pub fn verify_skill(skill: &Skill) -> SkillValidation {
    match skill.provenance.origin {
        SkillOrigin::Remote => SkillValidation {
            status: ValidationStatus::Pending,
            message: "remote reference not verifiable in this delivery".to_string(),
        },
        SkillOrigin::Local => {
            if skill.validate().is_err() {
                return SkillValidation {
                    status: ValidationStatus::Pending,
                    message: "stored content is no longer valid".to_string(),
                };
            }
            if content_hash(&skill.content) != skill.content_hash {
                return SkillValidation {
                    status: ValidationStatus::Pending,
                    message: "content fingerprint does not match".to_string(),
                };
            }
            SkillValidation {
                status: ValidationStatus::Validated,
                message: "presence and fingerprint verified".to_string(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADING_BODY: &str = "# Title\n\nSome instructions.\n";
    const FRONTMATTER_BODY: &str =
        "---\nname: example-skill\ndescription: does a thing\n---\n\n# Title\n\nBody.\n";

    fn skill(origin: SkillOrigin, content: &str) -> Skill {
        Skill {
            id: "id".to_string(),
            name: "example-skill".to_string(),
            version: "1.0".to_string(),
            provenance: SkillProvenance {
                origin,
                reference: "SKILL.md".to_string(),
            },
            description: "desc".to_string(),
            content: content.to_string(),
            content_hash: content_hash(content),
            engines: Vec::new(),
            roles: BTreeSet::new(),
            status: ValidationStatus::Pending,
        }
    }

    #[test]
    fn both_supported_formats_validate() {
        assert!(skill(SkillOrigin::Local, HEADING_BODY).validate().is_ok());
        assert!(skill(SkillOrigin::Local, FRONTMATTER_BODY)
            .validate()
            .is_ok());
    }

    #[test]
    fn frontmatter_with_an_indented_separator_in_a_block_scalar_validates() {
        // An indented `---` inside a YAML block scalar is content, not the end of
        // the frontmatter. The block closes at the `---` on the document margin,
        // and the level-1 heading that follows makes the skill valid.
        let content = "---\nname: example-skill\ndescription: |\n  Intro line.\n  ---\n  After an indented separator.\n---\n\n# Title\n\nBody.\n";
        assert!(skill(SkillOrigin::Local, content).validate().is_ok());
    }

    #[test]
    fn a_body_without_a_heading_is_rejected_with_a_reason() {
        let s = skill(SkillOrigin::Local, "no heading here\n");
        assert_eq!(
            s.validate(),
            Err(SkillError::MalformedContent {
                reason: "body must start with a level-1 Markdown heading"
            })
        );
    }

    #[test]
    fn unterminated_frontmatter_is_rejected() {
        let s = skill(SkillOrigin::Local, "---\nname: x\n# Title\n");
        assert_eq!(
            s.validate(),
            Err(SkillError::MalformedContent {
                reason: "unterminated YAML frontmatter"
            })
        );
    }

    #[test]
    fn frontmatter_without_a_name_is_rejected() {
        let s = skill(SkillOrigin::Local, "---\ndescription: x\n---\n# Title\n");
        assert_eq!(
            s.validate(),
            Err(SkillError::MalformedContent {
                reason: "YAML frontmatter must declare a non-empty name"
            })
        );
    }

    #[test]
    fn empty_fields_are_rejected() {
        let mut s = skill(SkillOrigin::Local, HEADING_BODY);
        s.version = "  ".to_string();
        assert_eq!(s.validate(), Err(SkillError::Empty { field: "version" }));
        let mut r = skill(SkillOrigin::Local, HEADING_BODY);
        r.provenance.reference = String::new();
        assert_eq!(r.validate(), Err(SkillError::Empty { field: "reference" }));
    }

    #[test]
    fn an_oversize_body_is_rejected_with_the_limit() {
        // A heading then padding past the limit: the size check precedes format.
        let big = format!("# Title\n{}", "x".repeat(MAX_CONTENT_BYTES));
        let s = skill(SkillOrigin::Local, &big);
        assert_eq!(
            s.validate(),
            Err(SkillError::ContentTooLarge {
                limit: MAX_CONTENT_BYTES
            })
        );
    }

    #[test]
    fn available_only_for_a_bound_role_once_validated() {
        let mut s = skill(SkillOrigin::Local, HEADING_BODY);
        s.roles.insert(Role::Implementer);
        // Bound but not yet validated: not available.
        assert!(!s.available_for(Role::Implementer));
        s.status = ValidationStatus::Validated;
        // Validated and bound to implementer only.
        assert!(s.available_for(Role::Implementer));
        assert!(!s.available_for(Role::Auditor));
    }

    #[test]
    fn local_skill_verifies_remote_stays_pending() {
        let local = skill(SkillOrigin::Local, HEADING_BODY);
        assert_eq!(verify_skill(&local).status, ValidationStatus::Validated);

        let remote = skill(SkillOrigin::Remote, HEADING_BODY);
        let v = verify_skill(&remote);
        assert_eq!(v.status, ValidationStatus::Pending);
        assert!(v.message.contains("remote"));
    }

    #[test]
    fn a_tampered_fingerprint_fails_verification() {
        let mut s = skill(SkillOrigin::Local, HEADING_BODY);
        s.content_hash = "deadbeef".to_string();
        assert_eq!(verify_skill(&s).status, ValidationStatus::Pending);
    }

    #[test]
    fn status_and_origin_serialize_in_snake_case() {
        assert_eq!(
            serde_json::to_string(&ValidationStatus::Validated).unwrap(),
            "\"validated\""
        );
        assert_eq!(
            serde_json::to_string(&SkillOrigin::Remote).unwrap(),
            "\"remote\""
        );
    }
}
