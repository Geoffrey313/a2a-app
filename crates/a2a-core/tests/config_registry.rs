//! End-to-end tests of the configuration registry public interface.
//!
//! The RB-01 fixtures under `tests/fixtures/` are copied verbatim from the
//! A2A-US-003 legacy-compatibility suite (commit
//! `4836283b375c408a49d281ce0ff344d5f21197a5`,
//! `tests/legacy/fixtures/config.reference.yaml` and
//! `tests/legacy/golden/rb01_config_load.json`). They pin the historical
//! `config.yaml` shape and its expected parsed values.

use std::fs;
use std::path::{Path, PathBuf};

use a2a_core::config::{self, ConfigError};

/// Absolute path to a checked-in test fixture.
fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// A fresh, isolated work directory for a single test.
fn workdir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Expected RB-01 values, from the golden `parsed` object.
fn rb01_parsed() -> serde_json::Value {
    let golden: serde_json::Value =
        serde_json::from_slice(&fs::read(fixture("rb01_config_load.json")).unwrap()).unwrap();
    golden["parsed"].clone()
}

#[test]
fn rb01_yaml_load_matches_golden_values() {
    let cfg = config::load(&fixture("rb01_config_reference.yaml")).unwrap();
    let loaded: serde_json::Value = serde_json::to_value(cfg.document()).unwrap();
    assert_eq!(loaded, rb01_parsed());
}

#[test]
fn rb01_json_equivalent_input_matches_golden_values() {
    // The golden `parsed` serialized as JSON is also valid YAML; the same
    // loader must produce the same values from it (YAML/JSON equivalence).
    let parsed = rb01_parsed();
    let dir = workdir("rb01_json_equiv");
    let input = dir.join("config.json");
    fs::write(&input, serde_json::to_vec(&parsed).unwrap()).unwrap();

    let cfg = config::load(&input).unwrap();
    let loaded: serde_json::Value = serde_json::to_value(cfg.document()).unwrap();
    assert_eq!(loaded, parsed);
}

#[test]
fn ca01_missing_workspace_root_locates_the_field() {
    let dir = workdir("ca01_missing_root");
    let path = dir.join("config.yaml");
    fs::write(&path, b"version: 1\nworkspace:\n  worktrees: /wt\n").unwrap();

    let cfg = config::load(&path).unwrap();
    let err = config::validate(&cfg).unwrap_err();
    match err {
        ConfigError::Validation { ref path, .. } => assert_eq!(path, "workspace.root"),
        other => panic!("expected validation error, got {other:?}"),
    }
    assert!(err.to_string().contains("workspace.root"));
}

#[test]
fn ca01_future_version_is_rejected() {
    let dir = workdir("ca01_future_version");
    let path = dir.join("config.yaml");
    fs::write(&path, b"version: 99\nworkspace:\n  root: /r\n").unwrap();

    let cfg = config::load(&path).unwrap();
    assert!(matches!(
        config::validate(&cfg),
        Err(ConfigError::UnsupportedVersion { found: 99, max: 1 })
    ));
    assert!(matches!(
        config::load_or_migrate(&path),
        Err(ConfigError::UnsupportedVersion { found: 99, max: 1 })
    ));
}

#[test]
fn ca01_malformed_yaml_is_a_parse_error() {
    let dir = workdir("ca01_malformed");
    let path = dir.join("config.yaml");
    fs::write(&path, b"version: 1\nworkspace: : :\n").unwrap();
    assert!(matches!(
        config::load(&path),
        Err(ConfigError::Parse { .. })
    ));
}

#[test]
fn ca01_non_mapping_document_is_rejected() {
    let dir = workdir("ca01_non_mapping");
    let path = dir.join("config.yaml");
    fs::write(&path, b"- just\n- a\n- list\n").unwrap();
    assert!(matches!(
        config::load(&path),
        Err(ConfigError::Parse { .. })
    ));
}

#[test]
fn ca02_legacy_is_migrated_with_backup_and_no_loss() {
    let dir = workdir("ca02_migrate");
    let path = dir.join("config.yaml");
    let original =
        b"workspace:\n  root: /ws\n  worktrees: /wt\n  a2a: /a2a\n  workflows: /wf\nprojects: {}\n";
    fs::write(&path, original).unwrap();

    let loaded = config::load_or_migrate(&path).unwrap();
    let report = loaded.migration.expect("a migration should have run");
    assert_eq!(report.from_version, 0);
    assert_eq!(report.to_version, 1);
    assert_eq!(report.steps, vec!["0->1".to_string()]);
    assert!(report.preserved_keys.contains(&"workspace".to_string()));
    assert!(report.preserved_keys.contains(&"projects".to_string()));

    // The backup holds the exact original bytes.
    assert_eq!(fs::read(&report.backup_path).unwrap(), original);

    // The migrated result and the file on disk carry version 1 with no loss.
    assert_eq!(loaded.config.version().unwrap(), 1);
    let on_disk = config::load(&path).unwrap();
    assert_eq!(on_disk.version().unwrap(), 1);
    assert_eq!(on_disk.workspace().unwrap().root, "/ws");
    assert_eq!(on_disk.workspace().unwrap().workflows, "/wf");
}

#[test]
fn ca02_current_version_is_not_migrated() {
    let dir = workdir("ca02_noop");
    let path = dir.join("config.yaml");
    let bytes =
        b"version: 1\nworkspace:\n  root: /ws\n  worktrees: /wt\n  a2a: /a2a\n  workflows: /wf\n";
    fs::write(&path, bytes).unwrap();

    let loaded = config::load_or_migrate(&path).unwrap();
    assert!(loaded.migration.is_none());
    assert_eq!(
        fs::read(&path).unwrap(),
        bytes,
        "file was rewritten needlessly"
    );
}

#[test]
fn save_atomic_round_trip_preserves_all_sections() {
    let dir = workdir("round_trip");
    let path = dir.join("config.yaml");

    let cfg = config::load(&fixture("rb01_config_reference.yaml")).unwrap();
    config::save_atomic(&path, &cfg).unwrap();
    let reloaded = config::load(&path).unwrap();
    assert_eq!(reloaded.document(), cfg.document());
}

#[test]
fn ca01_malformed_known_section_is_rejected() {
    let dir = workdir("ca01_bad_section");
    let path = dir.join("config.yaml");
    // `projects` is a known section that the historical reader treats as a
    // mapping; a sequence must be rejected, locating the field.
    fs::write(
        &path,
        b"version: 1\nworkspace:\n  root: /r\n  worktrees: /w\n  a2a: /a\n  workflows: /f\nprojects: []\n",
    )
    .unwrap();

    let cfg = config::load(&path).unwrap();
    match config::validate(&cfg) {
        Err(ConfigError::Validation { ref path, .. }) => assert_eq!(path, "projects"),
        other => panic!("expected a validation error on projects, got {other:?}"),
    }
    assert!(matches!(
        config::load_or_migrate(&path),
        Err(ConfigError::Validation { .. })
    ));
}

#[test]
fn ca02_migration_preserves_historical_bytes_end_to_end() {
    let dir = workdir("ca02_byte_preserve");
    let path = dir.join("config.yaml");
    // A legacy file (no version) with scalars whose reading differs between
    // YAML versions. After migration the file must equal the original with
    // only the version line prepended, so every reader keeps its values.
    let original = b"workspace:\n  root: /ws\n  worktrees: /wt\n  a2a: /a2a\n  workflows: /wf\nextra:\n  octal: 012\n  exp: 1e3\n";
    fs::write(&path, original).unwrap();

    let loaded = config::load_or_migrate(&path).unwrap();
    assert!(loaded.migration.is_some());

    let mut expected = b"version: 1\n".to_vec();
    expected.extend_from_slice(original);
    assert_eq!(
        fs::read(&path).unwrap(),
        expected,
        "migration changed historical bytes"
    );
}

/// A complete legacy workspace body, so migrated output passes validation.
const LEGACY_WORKSPACE: &str =
    "workspace:\n  root: /ws\n  worktrees: /wt\n  a2a: /a2a\n  workflows: /wf\n";

/// Migrate a legacy file and assert the on-disk result is version 1 and valid.
fn migrate_and_assert_v1(path: &Path) {
    let loaded = config::load_or_migrate(path).unwrap();
    assert!(loaded.migration.is_some(), "expected a migration to run");
    assert_eq!(loaded.config.version().unwrap(), 1);
    let on_disk = config::load(path).unwrap();
    assert_eq!(on_disk.version().unwrap(), 1);
    config::validate(&on_disk).unwrap();
}

#[test]
fn ca02_explicit_version_zero_is_migrated_without_duplicate() {
    let dir = workdir("ca02_explicit_zero");
    let path = dir.join("config.yaml");
    fs::write(&path, format!("version: 0\n{LEGACY_WORKSPACE}")).unwrap();

    migrate_and_assert_v1(&path);
    let text = fs::read_to_string(&path).unwrap();
    assert_eq!(text.matches("version:").count(), 1, "duplicate version key");
    assert!(!text.contains("version: 0"));
}

#[test]
fn ca02_json_flow_root_is_migrated() {
    let dir = workdir("ca02_json_root");
    let path = dir.join("config.yaml");
    // A JSON document is a valid YAML flow mapping the historical reader accepts.
    fs::write(
        &path,
        br#"{"workspace": {"root": "/ws", "worktrees": "/wt", "a2a": "/a2a", "workflows": "/wf"}}
"#,
    )
    .unwrap();

    migrate_and_assert_v1(&path);
}

#[test]
fn ca02_document_marker_with_comment_is_migrated() {
    let dir = workdir("ca02_marker_comment");
    let path = dir.join("config.yaml");
    fs::write(&path, format!("--- # legacy config\n{LEGACY_WORKSPACE}")).unwrap();

    migrate_and_assert_v1(&path);
    let text = fs::read_to_string(&path).unwrap();
    assert!(
        text.starts_with("--- # legacy config\n"),
        "marker not preserved"
    );
}

#[test]
fn ca02_indented_root_is_migrated() {
    let dir = workdir("ca02_indented_root");
    let path = dir.join("config.yaml");
    fs::write(
        &path,
        b"  workspace:\n    root: /ws\n    worktrees: /wt\n    a2a: /a2a\n    workflows: /wf\n",
    )
    .unwrap();

    migrate_and_assert_v1(&path);
}

#[test]
fn ca02_flow_with_plugin_version_updates_only_version() {
    let dir = workdir("ca02_plugin_version");
    let path = dir.join("config.yaml");
    // `plugin_version` precedes `version`; only the exact `version` key may
    // change, and the schema must actually reach 1.
    fs::write(
        &path,
        br#"{"plugin_version": 0, "version": 0, "workspace": {"root": "/ws", "worktrees": "/wt", "a2a": "/a2a", "workflows": "/wf"}}
"#,
    )
    .unwrap();

    migrate_and_assert_v1(&path);
    let on_disk = config::load(&path).unwrap();
    assert_eq!(
        on_disk
            .document()
            .get("plugin_version")
            .and_then(|v| v.as_u64()),
        Some(0),
        "plugin_version must be left unchanged"
    );
}

#[test]
fn ca02_quoted_version_key_is_migrated() {
    let dir = workdir("ca02_quoted_version");
    let path = dir.join("config.yaml");
    fs::write(&path, format!("\"version\": 0\n{LEGACY_WORKSPACE}")).unwrap();

    migrate_and_assert_v1(&path);
}

#[test]
fn ca02_escaped_quote_value_before_version_is_migrated() {
    let dir = workdir("ca02_escaped_quote");
    let path = dir.join("config.yaml");
    // A string value containing an escaped quote and a brace, before `version`.
    fs::write(
        &path,
        br#"{"note": "a \" }", "version": 0, "workspace": {"root": "/ws", "worktrees": "/wt", "a2a": "/a2a", "workflows": "/wf"}}
"#,
    )
    .unwrap();

    migrate_and_assert_v1(&path);
    let on_disk = config::load(&path).unwrap();
    assert_eq!(
        on_disk.document().get("note").and_then(|v| v.as_str()),
        Some("a \" }"),
        "the escaped-quote value must be preserved"
    );
}

#[test]
fn ca02_unicode_escaped_version_key_is_migrated() {
    let dir = workdir("ca02_unicode_key");
    let path = dir.join("config.yaml");
    // `\u0076` decodes to `v`, so the key reads as `version`.
    fs::write(
        &path,
        br#"{"\u0076ersion": 0, "workspace": {"root": "/ws", "worktrees": "/wt", "a2a": "/a2a", "workflows": "/wf"}}
"#,
    )
    .unwrap();

    migrate_and_assert_v1(&path);
}

#[test]
fn ca02_flow_mapping_on_marker_line_is_migrated() {
    let dir = workdir("ca02_marker_flow");
    let path = dir.join("config.yaml");
    fs::write(
        &path,
        b"--- {version: 0, workspace: {root: /ws, worktrees: /wt, a2a: /a2a, workflows: /wf}}\n",
    )
    .unwrap();

    migrate_and_assert_v1(&path);
}

#[test]
fn ca02_version_value_via_alias_is_migrated() {
    let dir = workdir("ca02_value_alias");
    let path = dir.join("config.yaml");
    // The version value is an alias to an anchor defined on another field.
    fs::write(
        &path,
        format!("default_version: &legacy 0\nversion: *legacy\n{LEGACY_WORKSPACE}"),
    )
    .unwrap();

    migrate_and_assert_v1(&path);
    let on_disk = config::load(&path).unwrap();
    assert_eq!(
        on_disk
            .document()
            .get("default_version")
            .and_then(|v| v.as_u64()),
        Some(0),
        "the anchored field must keep its value"
    );
}

#[test]
fn ca02_version_key_via_alias_is_migrated() {
    let dir = workdir("ca02_key_alias");
    let path = dir.join("config.yaml");
    // The version key is given through an aliased, explicitly keyed entry.
    fs::write(
        &path,
        format!("version_key: &schema_key version\n? *schema_key\n: 0\n{LEGACY_WORKSPACE}"),
    )
    .unwrap();

    migrate_and_assert_v1(&path);
}

#[test]
fn ca02_anchor_on_version_reused_keeps_other_field() {
    let dir = workdir("ca02_anchor_reused");
    let path = dir.join("config.yaml");
    // other_setting aliases the version node; migrating version must not change it.
    fs::write(
        &path,
        format!("version: &legacy 0\nother_setting: *legacy\n{LEGACY_WORKSPACE}"),
    )
    .unwrap();

    migrate_and_assert_v1(&path);
    let on_disk = config::load(&path).unwrap();
    assert_eq!(
        on_disk
            .document()
            .get("other_setting")
            .and_then(|v| v.as_u64()),
        Some(0),
        "the reused field must keep value 0"
    );
}

#[test]
fn ca02_multiline_anchor_reused_in_nested_field_is_migrated() {
    let dir = workdir("ca02_multiline_anchor");
    let path = dir.join("config.yaml");
    // The anchored version value is on its own indented line and reused in a
    // nested field; migration must stay valid and keep the nested value at 0.
    fs::write(
        &path,
        format!(
            "version: &legacy\n  0\nother_setting:\n  nested_value: *legacy\n{LEGACY_WORKSPACE}"
        ),
    )
    .unwrap();

    migrate_and_assert_v1(&path);
    let on_disk = config::load(&path).unwrap();
    let nested = on_disk
        .document()
        .get("other_setting")
        .and_then(|v| v.as_mapping())
        .and_then(|m| m.get("nested_value"))
        .and_then(|v| v.as_u64());
    assert_eq!(nested, Some(0), "the nested reuse must keep value 0");
}

#[test]
fn ca02_explicit_multiline_first_key_is_migrated() {
    let dir = workdir("ca02_explicit_multiline");
    let path = dir.join("config.yaml");
    // The sole top-level entry is written with an explicit, multi-line key.
    fs::write(
        &path,
        b"?\n  workspace\n:\n  root: /ws\n  worktrees: /wt\n  a2a: /a2a\n  workflows: /wf\n",
    )
    .unwrap();

    migrate_and_assert_v1(&path);
}
