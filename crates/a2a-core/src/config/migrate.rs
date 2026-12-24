//! Upward migration of legacy configuration documents.
//!
//! Migration is a structure-aware text edit, not a parse-and-reserialize, so
//! every original scalar keeps its exact text and therefore its meaning to any
//! reader, including the historical YAML 1.1 reader. Only the top-level schema
//! version is added or updated. The top-level `version` key is located
//! structurally (never by a raw substring search, so `plugin_version` and
//! quoted keys are handled), in both block and flow or JSON documents. The
//! caller re-parses the result and checks the version and the other fields
//! before publishing, so a bad edit fails cleanly instead of being written.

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
/// `version` key, so the edit replaces its value rather than inserting a
/// duplicate. Returns the migrated bytes and the ordered step names, preserving
/// every other byte.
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

/// Strip one layer of matching single or double quotes from a key token.
fn unquote(token: &str) -> &str {
    let t = token.trim();
    let quoted = (t.starts_with('"') && t.ends_with('"') && t.len() >= 2)
        || (t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2);
    if quoted {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

/// Set `version` in a block-style root, matching the first key's indentation.
fn block_set_version(root: &str, version_present: bool) -> Result<String, ConfigError> {
    let first = root.split_inclusive('\n').next().unwrap_or(root);
    let indent = indent_of(first).to_string();

    if version_present {
        let mut out = String::with_capacity(root.len() + 1);
        let mut replaced = false;
        for line in root.split_inclusive('\n') {
            if !replaced && block_top_level_key(line, &indent).as_deref() == Some("version") {
                out.push_str(&block_rewrite_value(line));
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

/// The unquoted key of a top-level block line at `indent`, if it is one.
fn block_top_level_key(line: &str, indent: &str) -> Option<String> {
    let rest = line.strip_prefix(indent)?;
    if rest.starts_with([' ', '\t']) {
        return None;
    }
    let content = rest.trim_end_matches('\n');
    let colon = content.find(':')?;
    Some(unquote(&content[..colon]).to_string())
}

/// Rewrite a top-level block line's value to 1, keeping its key and comment.
fn block_rewrite_value(line: &str) -> String {
    let newline = if line.ends_with('\n') { "\n" } else { "" };
    let content = line.trim_end_matches('\n');
    let colon = content.find(':').expect("caller matched a key line");
    let key = &content[..colon];
    let comment = content[colon + 1..]
        .find('#')
        .map(|h| &content[colon + 1 + h..]);
    match comment {
        Some(c) => format!("{key}: 1 {c}{newline}"),
        None => format!("{key}: 1{newline}"),
    }
}

/// Set `version` in a flow or JSON root mapping.
fn flow_set_version(root: &str, version_present: bool) -> Result<String, ConfigError> {
    let open = root.find('{').ok_or_else(|| ConfigError::Migration {
        reason: "flow document has no opening brace".into(),
    })?;
    if version_present {
        let (value_start, value_end) =
            flow_version_value_span(root, open).ok_or_else(|| ConfigError::Migration {
                reason: "version key present but not found in the flow mapping".into(),
            })?;
        let segment = &root[value_start..value_end];
        let value = segment.trim();
        let rewritten = segment.replacen(value, "1", 1);
        Ok(format!(
            "{}{}{}",
            &root[..value_start],
            rewritten,
            &root[value_end..]
        ))
    } else {
        let after = open + 1;
        let empty = root[after..].trim_start().starts_with('}');
        let insertion = if empty { "version: 1" } else { "version: 1, " };
        Ok(format!("{}{insertion}{}", &root[..after], &root[after..]))
    }
}

/// Byte range of the top-level `version` key's value inside a flow mapping.
///
/// Scans entries at the top level of the outer braces, tracking nested
/// brackets and quotes, so a key such as `plugin_version` or a value comma is
/// never mistaken for the `version` entry.
fn flow_version_value_span(root: &str, open: usize) -> Option<(usize, usize)> {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut seg_start = open + 1;
    let mut value_start: Option<usize> = None;
    let mut key: Option<String> = None;

    for (b, c) in root.char_indices() {
        if b <= open {
            continue;
        }
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '{' | '[' => depth += 1,
            '}' | ']' if depth > 0 => depth -= 1,
            '}' => {
                if key.as_deref() == Some("version") {
                    return value_start.map(|vs| (vs, b));
                }
                return None;
            }
            ':' if depth == 0 && value_start.is_none() => {
                key = Some(unquote(&root[seg_start..b]).to_string());
                value_start = Some(b + 1);
            }
            ',' if depth == 0 => {
                if key.as_deref() == Some("version") {
                    if let Some(vs) = value_start {
                        return Some((vs, b));
                    }
                }
                seg_start = b + 1;
                value_start = None;
                key = None;
            }
            _ => {}
        }
    }
    None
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
    fn quoted_block_version_key_is_replaced() {
        assert_eq!(
            migrate("\"version\": 0\nworkspace:\n  root: /r\n", true),
            "\"version\": 1\nworkspace:\n  root: /r\n"
        );
    }

    #[test]
    fn plugin_version_is_not_mistaken_for_version_in_block() {
        assert_eq!(
            migrate("plugin_version: 0\nworkspace:\n  root: /r\n", false),
            "version: 1\nplugin_version: 0\nworkspace:\n  root: /r\n"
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
    fn flow_replaces_the_exact_version_not_a_prefix_match() {
        assert_eq!(
            migrate("{\"plugin_version\": 0, \"version\": 0}\n", true),
            "{\"plugin_version\": 0, \"version\": 1}\n"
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
