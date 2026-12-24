//! Upward migration of legacy configuration documents.
//!
//! Migration is a targeted text edit, not a parse-and-reserialize, so every
//! original scalar keeps its exact text and therefore its meaning to any
//! reader, including the historical YAML 1.1 reader. Only the top-level schema
//! version is added or updated. The top-level `version` key and the byte span
//! of its value are located with the same scanner that serde_yaml uses
//! (`unsafe-libyaml`), so escapes, Unicode-escaped keys, document markers,
//! anchors, aliases and flow or block layout are resolved exactly as when the
//! document is accepted. When the version value shares an anchor with another
//! field, the new version is detached so the other field keeps its value. The
//! caller re-parses the result and checks the version and the other fields
//! before publishing, so a bad edit fails cleanly instead of being written.

use std::collections::HashMap;
use std::ffi::CStr;
use std::mem::MaybeUninit;
use std::os::raw::c_char;
use std::path::PathBuf;

use unsafe_libyaml::{
    yaml_parser_delete, yaml_parser_initialize, yaml_parser_scan, yaml_parser_set_input_string,
    yaml_parser_t, yaml_token_delete, yaml_token_t, YAML_ALIAS_TOKEN, YAML_ANCHOR_TOKEN,
    YAML_BLOCK_END_TOKEN, YAML_BLOCK_MAPPING_START_TOKEN, YAML_BLOCK_SEQUENCE_START_TOKEN,
    YAML_FLOW_MAPPING_END_TOKEN, YAML_FLOW_MAPPING_START_TOKEN, YAML_FLOW_SEQUENCE_END_TOKEN,
    YAML_FLOW_SEQUENCE_START_TOKEN, YAML_KEY_TOKEN, YAML_SCALAR_TOKEN, YAML_STREAM_END_TOKEN,
    YAML_VALUE_TOKEN,
};

use super::error::ConfigError;
use super::model::CURRENT_SCHEMA_VERSION;

/// Outcome of a migration, including where the original was backed up.
///
/// To restore the pre-migration file, copy `backup_path` back over the
/// configuration path; the backup holds the original bytes exactly.
#[derive(Debug, Clone, PartialEq)]
pub struct MigrationReport {
    pub from_version: u32,
    pub to_version: u32,
    pub steps: Vec<String>,
    pub backup_path: PathBuf,
    pub preserved_keys: Vec<String>,
}

/// Migrate the original YAML text from `from_version` up to the current one.
///
/// Returns the migrated bytes and the ordered step names, preserving every
/// byte other than the schema version.
pub(crate) fn migrate_text(
    original: &[u8],
    from_version: u32,
) -> Result<(Vec<u8>, Vec<String>), ConfigError> {
    let mut text = std::str::from_utf8(original)
        .map_err(|_| ConfigError::Migration {
            reason: "configuration is not valid UTF-8".into(),
        })?
        .to_string();
    let mut steps = Vec::new();
    let mut version = from_version;
    while version < CURRENT_SCHEMA_VERSION {
        match version {
            0 => {
                text = set_version_to_one(&text)?;
                steps.push("0->1".to_string());
                version = 1;
            }
            other => {
                return Err(ConfigError::Migration {
                    reason: format!("no migration step from version {other}"),
                })
            }
        }
    }
    Ok((text.into_bytes(), steps))
}

/// Set the top-level `version` to 1, preserving every other byte.
fn set_version_to_one(text: &str) -> Result<String, ConfigError> {
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    };
    Ok(format!("{bom}{}", plan_version_edit(body)?))
}

/// What the scanner is currently reading inside the top-level mapping.
enum Await {
    None,
    Key,
    Value,
}

/// What was found about the top-level `version` entry while scanning.
struct Scan {
    /// Byte range of the value to overwrite with `1`.
    version_span: Option<(usize, usize)>,
    /// Anchor name and its scalar value, when the version value defines one.
    version_anchor: Option<(String, String)>,
    /// All alias uses in the document: name and byte range.
    alias_uses: Vec<(String, usize, usize)>,
    /// `true` if the root is a block mapping.
    root_is_block: bool,
    /// `true` once a root collection has started.
    root_started: bool,
    /// Byte offset just after the flow root's opening brace.
    flow_open_end: usize,
    /// `true` if the flow root mapping is empty.
    flow_empty: bool,
    /// Start byte and column of the first top-level key token.
    first_entry: Option<(usize, usize)>,
}

/// Produce the migrated body text with the top-level `version` set to 1.
///
/// Replaces the existing value's byte range, or inserts the key anchored on the
/// start of the root mapping's first entry. When the version value defines an
/// anchor that another field reuses, the anchor definition is moved to that
/// field so only the version changes. Errors if the document has no mapping
/// root.
fn plan_version_edit(body: &str) -> Result<String, ConfigError> {
    let scan = scan_document(body)?;

    if let Some((vs, ve)) = scan.version_span {
        if let Some((name, value)) = scan.version_anchor {
            // The version value defines an anchor. Give version a detached 1 and
            // inline the anchor's scalar value at each reuse, so those fields
            // keep value 0. A scalar carries no indentation, so this stays valid
            // at any depth or collection style.
            let mut edits: Vec<(usize, usize, String)> = vec![(vs, ve, "1".to_string())];
            for (n, s, e) in &scan.alias_uses {
                if *n == name {
                    edits.push((*s, *e, value.clone()));
                }
            }
            edits.sort_by_key(|(s, _, _)| *s);
            let mut out = String::new();
            let mut cursor = 0usize;
            let mut overlapped = false;
            for (s, e, rep) in &edits {
                if *s < cursor {
                    overlapped = true;
                    break;
                }
                out.push_str(&body[cursor..*s]);
                out.push_str(rep);
                cursor = *e;
            }
            if !overlapped {
                out.push_str(&body[cursor..]);
                return Ok(out);
            }
        }
        return Ok(format!("{}1{}", &body[..vs], &body[ve..]));
    }

    if scan.root_is_block {
        let (index, column) = scan.first_entry.ok_or_else(|| ConfigError::Migration {
            reason: "block mapping has no entry to anchor the version".into(),
        })?;
        let line_start = index - column;
        let indent = " ".repeat(column);
        return Ok(format!(
            "{}{indent}version: 1\n{}",
            &body[..line_start],
            &body[line_start..]
        ));
    }
    if scan.root_started {
        let insertion = if scan.flow_empty {
            "version: 1"
        } else {
            "version: 1, "
        };
        return Ok(format!(
            "{}{insertion}{}",
            &body[..scan.flow_open_end],
            &body[scan.flow_open_end..]
        ));
    }
    Err(ConfigError::Migration {
        reason: "document has no mapping root to version".into(),
    })
}

/// Scan the document with the YAML scanner, collecting what is needed to set
/// the top-level `version` with exact byte positions.
fn scan_document(body: &str) -> Result<Scan, ConfigError> {
    let mut depth: i32 = 0;
    let mut awaiting = Await::None;
    let mut current_key: Option<String> = None;
    let mut anchors: HashMap<String, String> = HashMap::new();
    let mut pending_anchor: Option<(String, usize)> = None;
    let mut flow_just_opened = false;
    let mut scan = Scan {
        version_span: None,
        version_anchor: None,
        alias_uses: Vec::new(),
        root_is_block: false,
        root_started: false,
        flow_open_end: 0,
        flow_empty: false,
        first_entry: None,
    };

    // SAFETY: the parser is initialized, fed the input, scanned token by token
    // and every token and the parser are freed before returning. Union fields
    // are read only in the arm matching the token type that defines them.
    unsafe {
        let mut parser = MaybeUninit::<yaml_parser_t>::uninit();
        if !yaml_parser_initialize(parser.as_mut_ptr()).ok {
            return Err(ConfigError::Migration {
                reason: "could not initialize the YAML scanner".into(),
            });
        }
        let parser = parser.as_mut_ptr();
        yaml_parser_set_input_string(parser, body.as_ptr(), body.len() as u64);

        let mut scan_ok = true;
        loop {
            let mut token = MaybeUninit::<yaml_token_t>::uninit();
            if !yaml_parser_scan(parser, token.as_mut_ptr()).ok {
                scan_ok = false;
                break;
            }
            let tp = token.as_mut_ptr();
            let ttype = (*tp).type_;
            let start = (*tp).start_mark.index as usize;
            let end = (*tp).end_mark.index as usize;
            let column = (*tp).start_mark.column as usize;

            if ttype == YAML_STREAM_END_TOKEN {
                yaml_token_delete(tp);
                break;
            } else if ttype == YAML_BLOCK_MAPPING_START_TOKEN
                || ttype == YAML_FLOW_MAPPING_START_TOKEN
                || ttype == YAML_BLOCK_SEQUENCE_START_TOKEN
                || ttype == YAML_FLOW_SEQUENCE_START_TOKEN
            {
                if !scan.root_started && depth == 0 {
                    scan.root_started = true;
                    scan.root_is_block = ttype == YAML_BLOCK_MAPPING_START_TOKEN;
                    if ttype == YAML_FLOW_MAPPING_START_TOKEN {
                        scan.flow_open_end = end;
                        flow_just_opened = true;
                    }
                }
                pending_anchor = None;
                depth += 1;
                awaiting = Await::None;
            } else if ttype == YAML_BLOCK_END_TOKEN
                || ttype == YAML_FLOW_MAPPING_END_TOKEN
                || ttype == YAML_FLOW_SEQUENCE_END_TOKEN
            {
                if flow_just_opened && ttype == YAML_FLOW_MAPPING_END_TOKEN {
                    scan.flow_empty = true;
                }
                depth -= 1;
            } else if ttype == YAML_KEY_TOKEN && depth == 1 {
                awaiting = Await::Key;
                scan.first_entry.get_or_insert((start, column));
            } else if ttype == YAML_VALUE_TOKEN && depth == 1 {
                awaiting = Await::Value;
            } else if ttype == YAML_ANCHOR_TOKEN {
                pending_anchor = Some((cstr_to_string((*tp).data.anchor.value), start));
            } else if ttype == YAML_SCALAR_TOKEN {
                let scalar = (*tp).data.scalar;
                let bytes = std::slice::from_raw_parts(scalar.value, scalar.length as usize);
                let value = String::from_utf8_lossy(bytes).into_owned();
                let anchor = pending_anchor.take();
                if let Some((name, _)) = &anchor {
                    anchors.insert(name.clone(), value.clone());
                }
                if depth == 1 {
                    match awaiting {
                        Await::Key => current_key = Some(value),
                        Await::Value => {
                            if current_key.as_deref() == Some("version") {
                                match &anchor {
                                    Some((name, astart)) => {
                                        scan.version_span = Some((*astart, end));
                                        scan.version_anchor = Some((name.clone(), value.clone()));
                                    }
                                    None => scan.version_span = Some((start, end)),
                                }
                            }
                            current_key = None;
                        }
                        Await::None => {}
                    }
                    awaiting = Await::None;
                }
            } else if ttype == YAML_ALIAS_TOKEN {
                let name = cstr_to_string((*tp).data.alias.value);
                pending_anchor = None;
                scan.alias_uses.push((name.clone(), start, end));
                if depth == 1 {
                    match awaiting {
                        Await::Key => current_key = anchors.get(&name).cloned(),
                        Await::Value => {
                            if current_key.as_deref() == Some("version") {
                                scan.version_span = Some((start, end));
                                scan.version_anchor = None;
                            }
                            current_key = None;
                        }
                        Await::None => {}
                    }
                    awaiting = Await::None;
                }
            }

            if ttype != YAML_FLOW_MAPPING_START_TOKEN {
                flow_just_opened = false;
            }
            yaml_token_delete(tp);
        }
        yaml_parser_delete(parser);
        if !scan_ok {
            return Err(ConfigError::Migration {
                reason: "the YAML scanner failed to read the document".into(),
            });
        }
    }

    Ok(scan)
}

/// Read a NUL-terminated anchor or alias name into an owned string.
///
/// # Safety
/// `ptr` must be null or point to a valid NUL-terminated C string, as libyaml
/// guarantees for anchor and alias token values.
unsafe fn cstr_to_string(ptr: *const u8) -> String {
    if ptr.is_null() {
        return String::new();
    }
    CStr::from_ptr(ptr as *const c_char)
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn migrate(text: &str) -> String {
        set_version_to_one(text).unwrap()
    }

    #[test]
    fn block_absent_inserts_version_at_top() {
        assert_eq!(
            migrate("workspace:\n  root: /r\n"),
            "version: 1\nworkspace:\n  root: /r\n"
        );
    }

    #[test]
    fn explicit_version_zero_is_replaced_not_duplicated() {
        assert_eq!(
            migrate("version: 0\nworkspace:\n  root: /r\n"),
            "version: 1\nworkspace:\n  root: /r\n"
        );
    }

    #[test]
    fn explicit_version_keeps_inline_comment() {
        assert_eq!(
            migrate("version: 0  # schema\nworkspace:\n  root: /r\n"),
            "version: 1  # schema\nworkspace:\n  root: /r\n"
        );
    }

    #[test]
    fn quoted_block_version_key_is_replaced() {
        assert_eq!(
            migrate("\"version\": 0\nworkspace:\n  root: /r\n"),
            "\"version\": 1\nworkspace:\n  root: /r\n"
        );
    }

    #[test]
    fn plugin_version_is_not_mistaken_for_version_in_block() {
        assert_eq!(
            migrate("plugin_version: 0\nworkspace:\n  root: /r\n"),
            "version: 1\nplugin_version: 0\nworkspace:\n  root: /r\n"
        );
    }

    #[test]
    fn flow_root_inserts_version_inside_braces() {
        assert_eq!(
            migrate("{\"workspace\": {\"root\": \"/r\"}}\n"),
            "{version: 1, \"workspace\": {\"root\": \"/r\"}}\n"
        );
    }

    #[test]
    fn flow_replaces_the_exact_version_not_a_prefix_match() {
        assert_eq!(
            migrate("{\"plugin_version\": 0, \"version\": 0}\n"),
            "{\"plugin_version\": 0, \"version\": 1}\n"
        );
    }

    #[test]
    fn escaped_quote_in_a_value_does_not_confuse_the_scan() {
        assert_eq!(
            migrate("{\"note\": \"a \\\" }\", \"version\": 0}\n"),
            "{\"note\": \"a \\\" }\", \"version\": 1}\n"
        );
    }

    #[test]
    fn unicode_escaped_version_key_is_matched() {
        assert_eq!(
            migrate("{\"\\u0076ersion\": 0}\n"),
            "{\"\\u0076ersion\": 1}\n"
        );
    }

    #[test]
    fn version_value_given_by_alias_is_edited_at_the_use_site() {
        assert_eq!(
            migrate("default_version: &legacy 0\nversion: *legacy\n"),
            "default_version: &legacy 0\nversion: 1\n"
        );
    }

    #[test]
    fn version_key_given_by_alias_is_matched() {
        assert_eq!(
            migrate("version_key: &schema_key version\n? *schema_key\n: 0\n"),
            "version_key: &schema_key version\n? *schema_key\n: 1\n"
        );
    }

    #[test]
    fn anchor_defined_on_version_and_reused_detaches_the_new_version() {
        // version and other_setting share a node; version becomes 1 and the
        // reuse keeps value 0 by inlining the scalar.
        assert_eq!(
            migrate("version: &legacy 0\nother_setting: *legacy\n"),
            "version: 1\nother_setting: 0\n"
        );
    }

    #[test]
    fn multiline_anchored_version_reused_in_a_nested_field() {
        // The anchored value sits on its own indented line and is reused inside
        // a nested mapping; inlining the scalar keeps the result valid.
        assert_eq!(
            migrate("version: &legacy\n  0\nother_setting:\n  nested_value: *legacy\n"),
            "version: 1\nother_setting:\n  nested_value: 0\n"
        );
    }

    #[test]
    fn explicit_multiline_first_key_inserts_before_the_entry() {
        assert_eq!(
            migrate("?\n  workspace\n:\n  root: /r\n"),
            "version: 1\n?\n  workspace\n:\n  root: /r\n"
        );
    }

    #[test]
    fn document_marker_with_comment_is_preserved() {
        assert_eq!(
            migrate("--- # hello\nworkspace:\n  root: /r\n"),
            "--- # hello\nversion: 1\nworkspace:\n  root: /r\n"
        );
    }

    #[test]
    fn flow_mapping_on_the_marker_line_is_handled() {
        assert_eq!(
            migrate("--- {version: 0, workspace: {root: /r}}\n"),
            "--- {version: 1, workspace: {root: /r}}\n"
        );
    }

    #[test]
    fn indented_root_matches_indentation() {
        assert_eq!(
            migrate("  workspace:\n    root: /r\n"),
            "  version: 1\n  workspace:\n    root: /r\n"
        );
    }

    #[test]
    fn historical_scalars_are_preserved_verbatim() {
        let out = migrate("extra:\n  octal: 012\n  exp: 1e3\n  y11: 0o12\n");
        assert_eq!(
            out,
            "version: 1\nextra:\n  octal: 012\n  exp: 1e3\n  y11: 0o12\n"
        );
    }
}
