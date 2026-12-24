//! Upward migration of legacy configuration documents.
//!
//! Migration is a structure-aware text edit, not a parse-and-reserialize, so
//! every original scalar keeps its exact text and therefore its meaning to any
//! reader, including the historical YAML 1.1 reader. Only the schema version
//! is added or updated. The edit adapts to the document's shape: a block
//! mapping (at any indent), a flow or JSON root, and leading comments or a
//! document-start marker are each handled; an already present `version` key is
//! updated in place instead of duplicated.

use std::path::PathBuf;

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
/// `version_present` states whether the document already has a top-level
/// `version` key (an explicit `version: 0`), so the edit replaces its value
/// rather than inserting a duplicate. Returns the migrated bytes and the
/// ordered step names, preserving every other byte.
pub(crate) fn migrate_text(
    original: &[u8],
    from_version: u32,
    version_present: bool,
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
                text = set_version_0_to_1(&text, version_present)?;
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
fn set_version_0_to_1(text: &str, version_present: bool) -> Result<String, ConfigError> {
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    };
    let root_offset = root_offset(body);
    let (prefix, root) = body.split_at(root_offset);

    let new_root = if root.trim_start().starts_with('{') {
        flow_set_version(root, version_present)?
    } else {
        block_set_version(root, version_present)?
    };
    Ok(format!("{bom}{prefix}{new_root}"))
}

/// Byte offset of the first content line: the first line that is not blank, a
/// comment, a directive, or a document-start marker (`---`, possibly with a
/// trailing comment). Leading matter is kept verbatim as a prefix.
fn root_offset(body: &str) -> usize {
    let mut cursor = 0usize;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim();
        let after_marker = trimmed.strip_prefix("---").map(str::trim_start);
        let is_marker = trimmed == "---"
            || matches!(after_marker, Some(rest) if rest.is_empty() || rest.starts_with('#'));
        let is_skippable =
            trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('%') || is_marker;
        if !is_skippable {
            return cursor;
        }
        cursor += line.len();
    }
    body.len()
}

/// Leading whitespace of a line.
fn indent_of(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

/// Set `version` in a block-style root, matching the first key's indentation.
fn block_set_version(root: &str, version_present: bool) -> Result<String, ConfigError> {
    let first = root.split_inclusive('\n').next().unwrap_or(root);
    let indent = indent_of(first).to_string();

    if version_present {
        let mut out = String::with_capacity(root.len() + 1);
        let mut replaced = false;
        for line in root.split_inclusive('\n') {
            if !replaced && is_version_key_line(line, &indent) {
                out.push_str(&rewritten_version_line(line, &indent));
                replaced = true;
            } else {
                out.push_str(line);
            }
        }
        if !replaced {
            return Err(ConfigError::Migration {
                reason: "version key present but not found as a top-level line".into(),
            });
        }
        Ok(out)
    } else {
        Ok(format!("{indent}version: 1\n{root}"))
    }
}

/// Whether `line` is a top-level `version:` key at `indent`.
fn is_version_key_line(line: &str, indent: &str) -> bool {
    match line.strip_prefix(indent) {
        Some(rest) if !rest.starts_with(char::is_whitespace) => rest
            .strip_prefix("version")
            .map(|r| r.trim_start().starts_with(':'))
            .unwrap_or(false),
        _ => false,
    }
}

/// Rebuild a `version:` line as `version: 1`, keeping any inline comment.
fn rewritten_version_line(line: &str, indent: &str) -> String {
    let newline = if line.ends_with('\n') { "\n" } else { "" };
    let content = line.trim_end_matches('\n');
    let comment = content
        .split_once(':')
        .and_then(|(_, after)| after.find('#').map(|h| &after[h..]));
    match comment {
        Some(c) => format!("{indent}version: 1 {c}{newline}"),
        None => format!("{indent}version: 1{newline}"),
    }
}

/// Set `version` in a flow or JSON root mapping.
fn flow_set_version(root: &str, version_present: bool) -> Result<String, ConfigError> {
    let open = root.find('{').ok_or_else(|| ConfigError::Migration {
        reason: "flow document has no opening brace".into(),
    })?;
    if version_present {
        let value_start =
            find_flow_version_value(&root[open..]).ok_or_else(|| ConfigError::Migration {
                reason: "version key present but not found in the flow mapping".into(),
            })?;
        let abs = open + value_start;
        let end = root[abs..]
            .find([',', '}'])
            .map(|i| abs + i)
            .unwrap_or(root.len());
        let mut out = String::with_capacity(root.len());
        out.push_str(&root[..abs]);
        out.push('1');
        out.push_str(&root[end..]);
        Ok(out)
    } else {
        let after = open + 1;
        let empty = root[after..].trim_start().starts_with('}');
        let insertion = if empty { "version: 1" } else { "version: 1, " };
        Ok(format!("{}{insertion}{}", &root[..after], &root[after..]))
    }
}

/// Byte offset, within a flow mapping slice starting at `{`, of the `version`
/// value (just after `version` and its colon and surrounding spaces).
fn find_flow_version_value(flow: &str) -> Option<usize> {
    let key = flow.find("version")?;
    let rest = &flow[key + "version".len()..];
    let colon = rest.find(':')?;
    let after_colon = key + "version".len() + colon + 1;
    let spaces = flow[after_colon..].len() - flow[after_colon..].trim_start().len();
    Some(after_colon + spaces)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn migrate(text: &str, present: bool) -> String {
        set_version_0_to_1(text, present).unwrap()
    }

    #[test]
    fn block_absent_inserts_version_at_top() {
        assert_eq!(
            migrate("workspace:\n  root: /r\n", false),
            "version: 1\nworkspace:\n  root: /r\n"
        );
    }

    #[test]
    fn explicit_version_zero_is_replaced_not_duplicated() {
        assert_eq!(
            migrate("version: 0\nworkspace:\n  root: /r\n", true),
            "version: 1\nworkspace:\n  root: /r\n"
        );
    }

    #[test]
    fn explicit_version_keeps_inline_comment() {
        assert_eq!(
            migrate("version: 0  # schema\nworkspace:\n  root: /r\n", true),
            "version: 1 # schema\nworkspace:\n  root: /r\n"
        );
    }

    #[test]
    fn flow_root_inserts_version_inside_braces() {
        assert_eq!(
            migrate("{\"workspace\": {\"root\": \"/r\"}}\n", false),
            "{version: 1, \"workspace\": {\"root\": \"/r\"}}\n"
        );
    }

    #[test]
    fn document_marker_with_comment_is_preserved() {
        assert_eq!(
            migrate("--- # hello\nworkspace:\n  root: /r\n", false),
            "--- # hello\nversion: 1\nworkspace:\n  root: /r\n"
        );
    }

    #[test]
    fn indented_root_matches_indentation() {
        assert_eq!(
            migrate("  workspace:\n    root: /r\n", false),
            "  version: 1\n  workspace:\n    root: /r\n"
        );
    }

    #[test]
    fn historical_scalars_are_preserved_verbatim() {
        let out = migrate("extra:\n  octal: 012\n  exp: 1e3\n  y11: 0o12\n", false);
        assert_eq!(
            out,
            "version: 1\nextra:\n  octal: 012\n  exp: 1e3\n  y11: 0o12\n"
        );
    }
}
