//! Upward migration of legacy configuration documents.
//!
//! Migration is a targeted text edit, not a parse-and-reserialize, so every
//! original byte (and therefore every scalar's meaning to any reader,
//! including the historical YAML 1.1 reader) is preserved. Only the new
//! `version` line is added.

use std::path::PathBuf;

use super::error::ConfigError;
use super::model::CURRENT_SCHEMA_VERSION;

/// Outcome of a migration, including where the original was backed up.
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
/// Returns the migrated bytes and the ordered step names. The text of every
/// existing line is preserved verbatim; only the schema version is inserted.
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
                text = insert_version_line(&text, 1);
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

/// Insert `version: <v>` as the first top-level key, preserving all other text.
///
/// The line is placed before the first content line, that is the first line
/// that is not blank, a comment, a directive or a document-start marker, so
/// leading comments stay above it and every existing byte is kept. A leading
/// byte-order mark, if any, stays at the very front.
fn insert_version_line(text: &str, version: u32) -> String {
    let line = format!("version: {version}\n");
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(rest) => ("\u{feff}", rest),
        None => ("", text),
    };
    let mut offset = body.len();
    let mut cursor = 0usize;
    for raw in body.split_inclusive('\n') {
        let trimmed = raw.trim();
        let is_content = !(trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.starts_with('%')
            || trimmed == "---");
        if is_content {
            offset = cursor;
            break;
        }
        cursor += raw.len();
    }
    let mut out = String::with_capacity(text.len() + line.len());
    out.push_str(bom);
    out.push_str(&body[..offset]);
    out.push_str(&line);
    out.push_str(&body[offset..]);
    out
}
