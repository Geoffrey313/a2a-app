//! Import and validation against a manifest shaped like the real on-disk
//! `workflow.yaml`: integer schema version, parameters with and without an
//! `allowed` set, lifecycle states where terminal and paused states omit
//! transitions, and additional sections kept verbatim.

use std::collections::BTreeMap;

use a2a_core::templates::{parse_manifest_yaml, validate, TemplateBody, ValidationError};

const MANIFEST: &str = r#"
version: 1
name: implementation-review
description: Peer implementation and independent review of one User Story.
initial_state: INITIALIZING
terminal_states:
- COMPLETED
paused_states:
- BLOCKED
state_owner: implementer
role_files:
  implementer: implementer.md
  auditor: auditor.md
  arbitrator: arbitrator.md
protocol_file: protocol.md
parameters:
  review_mode:
    config_key: orchestration.review_mode
    default: single
    allowed: [single, multi]
  decomposition:
    config_key: orchestration.decomposition
    default: us
    allowed: [us, tickets]
  max_parallel_tickets:
    config_key: orchestration.max_parallel_tickets
    default: 4
  outline_auto_writeback:
    config_key: outline.auto_writeback
    default: true
states:
  INITIALIZING:
    agent: implementer
    transitions:
      ENVIRONMENT_READY: PLANNING
      BLOCKED: BLOCKED
  PLANNING:
    agent: implementer
    transitions:
      PLAN_REVIEW_REQUEST: PLAN_REVIEW
      BLOCKED: BLOCKED
  PLAN_REVIEW:
    agent: auditor
    agent_by_mode:
      single: auditor
      multi: arbitrator
    transitions:
      PLAN_APPROVED: PLANNING
      BLOCKED: BLOCKED
  COMPLETED:
    agent: implementer
  BLOCKED:
    agent: implementer
review_topologies:
  single:
    coordinator: auditor
    independent_auditors: 1
"#;

fn files() -> BTreeMap<String, String> {
    [
        ("protocol.md", "protocol"),
        ("implementer.md", "implementer"),
        ("auditor.md", "auditor"),
        ("arbitrator.md", "arbitrator"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect()
}

#[test]
fn the_real_manifest_shape_parses_validates_and_keeps_extra_sections() {
    let manifest = parse_manifest_yaml(MANIFEST).expect("manifest parses");
    assert_eq!(manifest.name, "implementation-review");
    assert_eq!(manifest.version, 1);
    assert_eq!(manifest.review_mode(), "single");
    assert_eq!(manifest.decomposition(), "us");

    // A terminal and a paused state carry no transitions and are accepted.
    assert!(manifest.states["COMPLETED"].transitions.is_empty());
    assert!(manifest.states["BLOCKED"].transitions.is_empty());

    // A parameter without `allowed` keeps its typed default.
    assert_eq!(manifest.parameters["max_parallel_tickets"].default, 4);
    assert_eq!(manifest.parameters["outline_auto_writeback"].default, true);

    // A section this module does not name is preserved verbatim.
    assert!(manifest.extra.contains_key("review_topologies"));

    // The per-mode role selection is typed and kept, not swept into `extra`.
    assert_eq!(
        manifest.states["PLAN_REVIEW"].agent_by_mode["multi"],
        "arbitrator"
    );
    assert!(!manifest.states["PLAN_REVIEW"]
        .extra
        .contains_key("agent_by_mode"));

    let body = TemplateBody {
        manifest,
        files: files(),
    };
    assert_eq!(validate(&body), Ok(()));
}

#[test]
fn a_manifest_without_a_state_owner_is_refused() {
    let mut manifest = parse_manifest_yaml(MANIFEST).expect("manifest parses");
    manifest.state_owner = None;
    let body = TemplateBody {
        manifest,
        files: files(),
    };
    let err = validate(&body).unwrap_err();
    assert_eq!(
        err,
        ValidationError::Empty {
            field: "state_owner"
        }
    );
    assert!(err.to_string().contains("state_owner"));
}

#[test]
fn a_state_owner_padded_with_spaces_is_not_a_declared_role() {
    // A declared name surrounded by spaces is not a key of role_files, so the
    // owner stored in the manifest does not resolve and the body is refused.
    let mut manifest = parse_manifest_yaml(MANIFEST).expect("manifest parses");
    manifest.state_owner = Some(" implementer ".to_string());
    let body = TemplateBody {
        manifest,
        files: files(),
    };
    assert_eq!(
        validate(&body),
        Err(ValidationError::UnknownStateOwner {
            owner: " implementer ".to_string(),
        })
    );
}

#[test]
fn the_exact_state_owner_role_is_accepted() {
    let manifest = parse_manifest_yaml(MANIFEST).expect("manifest parses");
    assert_eq!(manifest.state_owner.as_deref(), Some("implementer"));
    let body = TemplateBody {
        manifest,
        files: files(),
    };
    assert_eq!(validate(&body), Ok(()));
}

#[test]
fn a_per_mode_role_outside_role_files_is_refused_with_a_message() {
    let mut manifest = parse_manifest_yaml(MANIFEST).expect("manifest parses");
    manifest
        .states
        .get_mut("PLAN_REVIEW")
        .unwrap()
        .agent_by_mode
        .insert("multi".to_string(), "ghost_role".to_string());
    let body = TemplateBody {
        manifest,
        files: files(),
    };
    let err = validate(&body).unwrap_err();
    assert_eq!(
        err,
        ValidationError::UnknownStateModeRole {
            state: "PLAN_REVIEW".to_string(),
            mode: "multi".to_string(),
            role: "ghost_role".to_string(),
        }
    );
    assert!(err.to_string().contains("ghost_role"));
}

#[test]
fn a_transition_to_an_undeclared_state_is_refused_with_a_message() {
    let mut manifest = parse_manifest_yaml(MANIFEST).expect("manifest parses");
    manifest
        .states
        .get_mut("PLANNING")
        .unwrap()
        .transitions
        .insert("PLAN_REVIEW_REQUEST".to_string(), "GHOST".to_string());
    let body = TemplateBody {
        manifest,
        files: files(),
    };
    let err = validate(&body).unwrap_err();
    assert_eq!(
        err,
        ValidationError::UnknownTransitionTarget {
            state: "PLANNING".to_string(),
            event: "PLAN_REVIEW_REQUEST".to_string(),
            target: "GHOST".to_string(),
        }
    );
    assert!(err.to_string().contains("GHOST"));
}
