//! Specification provider contract and the local file-system provider.
//!
//! A provider resolves a specification by a provider-specific locator into a
//! [`SpecDocument`]. The contract is shared by local and future remote sources.
//! The local provider reads a Markdown file with a bounded, safe read: regular
//! files only, a byte cap, strict UTF-8, and a typed error for every rejection.
//! Callers display a bounded [`SpecPreview`] rather than the whole body.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum size in bytes of a local specification.
pub const MAX_SPEC_BYTES: u64 = 1024 * 1024;

/// Default number of body lines kept in a preview.
pub const DEFAULT_PREVIEW_LINES: usize = 200;

/// Default number of body bytes kept in a preview.
pub const DEFAULT_PREVIEW_BYTES: usize = 8 * 1024;

/// Maximum number of bytes of the title carried in a preview or attachment, so a
/// pathological heading cannot inflate the displayed payload.
pub const MAX_PREVIEW_TITLE_BYTES: usize = 256;

/// A resolved specification document. `body` stays on the service side; callers
/// receive a bounded [`SpecPreview`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecDocument {
    pub id: String,
    pub title: String,
    pub source: String,
    pub body: String,
}

/// A bounded view of a document for display: a leading excerpt plus the full
/// line and byte counts, and whether the excerpt omits part of the body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecPreview {
    pub title: String,
    pub excerpt: String,
    pub line_count: usize,
    pub byte_len: usize,
    pub truncated: bool,
}

/// A specification resolution failure, with an explicit cause.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SpecError {
    #[error("no specification found at the requested source")]
    NotFound,
    #[error("the source is not a Markdown file")]
    NotMarkdown,
    #[error("the specification is empty")]
    Empty,
    #[error("the directory does not resolve to a single Markdown specification")]
    Ambiguous,
    #[error("the specification exceeds the maximum size of {limit} bytes")]
    TooLarge { limit: u64 },
    #[error("the source is not a regular file")]
    NotRegularFile,
    #[error("the specification could not be read: {reason}")]
    Unreadable { reason: String },
}

impl SpecDocument {
    /// The title bounded for display, cut on a UTF-8 boundary.
    pub fn display_title(&self) -> String {
        utf8_prefix(&self.title, MAX_PREVIEW_TITLE_BYTES).to_string()
    }

    /// A display preview bounded by both a line and a byte budget. The excerpt
    /// stops at whichever budget is reached first; `truncated` is set when any
    /// body content is left out. A line that overflows the byte budget still
    /// contributes a UTF-8-safe prefix, so a valid document always previews,
    /// even one whose very first line is longer than the budget.
    pub fn preview(&self, max_lines: usize, max_bytes: usize) -> SpecPreview {
        let line_count = self.body.lines().count();
        let byte_len = self.body.len();
        let mut excerpt = String::new();
        let mut kept = 0usize;
        let mut truncated = false;
        for line in self.body.lines() {
            if kept >= max_lines {
                truncated = true;
                break;
            }
            // The separator counts toward the budget, so an empty line cannot
            // push the excerpt past it.
            let separator = usize::from(kept > 0);
            if excerpt.len() + separator + line.len() <= max_bytes {
                if kept > 0 {
                    excerpt.push('\n');
                }
                excerpt.push_str(line);
                kept += 1;
            } else {
                let after_separator = max_bytes.saturating_sub(excerpt.len() + separator);
                let prefix = utf8_prefix(line, after_separator);
                if !prefix.is_empty() {
                    if kept > 0 {
                        excerpt.push('\n');
                    }
                    excerpt.push_str(prefix);
                }
                truncated = true;
                break;
            }
        }
        if kept < line_count {
            truncated = true;
        }
        SpecPreview {
            title: self.display_title(),
            excerpt,
            line_count,
            byte_len,
            truncated,
        }
    }
}

/// The largest prefix of `s` that fits in `max_bytes`, cut on a char boundary.
fn utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Resolve a specification by a provider-specific locator.
///
/// The contract is intentionally small so local and remote providers present
/// the same surface to callers.
pub trait SpecProvider {
    fn resolve(&self, locator: &str) -> Result<SpecDocument, SpecError>;

    /// Resolve the locator to the final file path that holds the specification,
    /// without reading its content. A directory resolves to its representative
    /// Markdown file by the same rule as `resolve`. The caller can apply its own
    /// scope to this destination before any content read.
    fn locate(&self, locator: &str) -> Result<String, SpecError>;
}

/// A provider that resolves a specification from the local file system.
///
/// A locator is a path, joined to `root` when `root` is set and the path is
/// relative. A directory locator resolves to its `README.md`, otherwise to its
/// sole Markdown file; an ambiguous directory is rejected.
#[derive(Debug, Clone, Default)]
pub struct LocalSpecProvider {
    root: Option<PathBuf>,
}

impl LocalSpecProvider {
    /// A provider that resolves locators as given, without a base directory.
    pub fn new() -> Self {
        Self { root: None }
    }

    /// A provider that joins relative locators to `root`.
    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self {
            root: Some(root.into()),
        }
    }

    fn full_path(&self, locator: &str) -> PathBuf {
        let path = Path::new(locator);
        match &self.root {
            Some(root) if path.is_relative() => root.join(path),
            _ => path.to_path_buf(),
        }
    }
}

impl LocalSpecProvider {
    /// The final file path a locator resolves to, following a directory to its
    /// representative Markdown file, without reading any content.
    fn resolve_file_path(&self, locator: &str) -> Result<PathBuf, SpecError> {
        if locator.trim().is_empty() {
            return Err(SpecError::NotFound);
        }
        let path = self.full_path(locator);
        let meta = match fs::metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err(SpecError::NotFound),
            Err(e) => {
                return Err(SpecError::Unreadable {
                    reason: e.to_string(),
                })
            }
        };
        if meta.is_dir() {
            resolve_directory(&path)
        } else {
            Ok(path)
        }
    }
}

impl SpecProvider for LocalSpecProvider {
    fn resolve(&self, locator: &str) -> Result<SpecDocument, SpecError> {
        let file_path = self.resolve_file_path(locator)?;
        read_markdown_file(&file_path)
    }

    fn locate(&self, locator: &str) -> Result<String, SpecError> {
        Ok(self
            .resolve_file_path(locator)?
            .to_string_lossy()
            .into_owned())
    }
}

/// Resolve a directory to the Markdown file that represents its specification.
fn resolve_directory(dir: &Path) -> Result<PathBuf, SpecError> {
    let entries = fs::read_dir(dir).map_err(|e| SpecError::Unreadable {
        reason: e.to_string(),
    })?;
    let mut readme: Option<PathBuf> = None;
    let mut markdown: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| SpecError::Unreadable {
            reason: e.to_string(),
        })?;
        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        // read_dir does not follow symlinks, so resolve a link to its target.
        let is_file = if file_type.is_symlink() {
            fs::metadata(&path).map(|m| m.is_file()).unwrap_or(false)
        } else {
            file_type.is_file()
        };
        if is_file && has_markdown_extension(&path) {
            if is_readme(&path) {
                readme = Some(path.clone());
            }
            markdown.push(path);
        }
    }
    if let Some(readme) = readme {
        return Ok(readme);
    }
    match markdown.len() {
        0 => Err(SpecError::NotFound),
        1 => Ok(markdown.into_iter().next().expect("one markdown file")),
        _ => Err(SpecError::Ambiguous),
    }
}

/// Read and validate a Markdown file into a [`SpecDocument`].
///
/// The type and size are checked on the opened file itself, not on the path, so
/// a symlink swapped between a stat and the open cannot divert the read to a
/// different object.
fn read_markdown_file(path: &Path) -> Result<SpecDocument, SpecError> {
    if !has_markdown_extension(path) {
        return Err(SpecError::NotMarkdown);
    }
    let file = open_regular(path)?;
    let meta = file.metadata().map_err(|e| SpecError::Unreadable {
        reason: e.to_string(),
    })?;
    // Reject a FIFO, socket or device now that it is open and inspected.
    if !meta.is_file() {
        return Err(SpecError::NotRegularFile);
    }
    if meta.len() > MAX_SPEC_BYTES {
        return Err(SpecError::TooLarge {
            limit: MAX_SPEC_BYTES,
        });
    }
    let bytes = read_bounded(file, MAX_SPEC_BYTES)?;
    let body = String::from_utf8(bytes).map_err(|_| SpecError::Unreadable {
        reason: "not valid UTF-8".to_string(),
    })?;
    if body.trim().is_empty() {
        return Err(SpecError::Empty);
    }
    let source = path.to_string_lossy().into_owned();
    Ok(SpecDocument {
        id: source.clone(),
        title: extract_title(&body, path),
        source,
        body,
    })
}

/// Open a file for reading without blocking on a special file. On Unix the
/// non-blocking open returns at once for a FIFO or device; the caller then
/// rejects it after inspecting the opened object. A regular file is unaffected,
/// since `O_NONBLOCK` has no effect on regular-file reads.
fn open_regular(path: &Path) -> Result<fs::File, SpecError> {
    let map = |e: io::Error| match e.kind() {
        io::ErrorKind::NotFound => SpecError::NotFound,
        _ => SpecError::Unreadable {
            reason: e.to_string(),
        },
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .map_err(map)
    }
    #[cfg(not(unix))]
    {
        fs::File::open(path).map_err(map)
    }
}

/// Read an open file, failing if it holds more than `limit` bytes. Reads one
/// byte past the limit so a file that grew past a stale size is still rejected.
fn read_bounded(file: fs::File, limit: u64) -> Result<Vec<u8>, SpecError> {
    let mut buffer = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut buffer)
        .map_err(|e| SpecError::Unreadable {
            reason: e.to_string(),
        })?;
    if buffer.len() as u64 > limit {
        return Err(SpecError::TooLarge { limit });
    }
    Ok(buffer)
}

/// The document title: the first level-one ATX heading, else the file stem.
fn extract_title(body: &str, path: &Path) -> String {
    for line in body.lines() {
        if let Some(rest) = line.trim_start().strip_prefix("# ") {
            let title = rest.trim();
            if !title.is_empty() {
                return title.to_string();
            }
        }
    }
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "spec".to_string())
}

fn has_markdown_extension(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_ascii_lowercase())
            .as_deref(),
        Some("md") | Some("markdown")
    )
}

fn is_readme(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.eq_ignore_ascii_case("README.md"))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(body: &str) -> SpecDocument {
        SpecDocument {
            id: "id".into(),
            title: "Title".into(),
            source: "src".into(),
            body: body.into(),
        }
    }

    #[test]
    fn preview_keeps_whole_short_body() {
        let preview = doc("one\ntwo\nthree").preview(DEFAULT_PREVIEW_LINES, DEFAULT_PREVIEW_BYTES);
        assert_eq!(preview.excerpt, "one\ntwo\nthree");
        assert_eq!(preview.line_count, 3);
        assert!(!preview.truncated);
    }

    #[test]
    fn preview_truncates_on_line_budget() {
        let body = (0..10)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let preview = doc(&body).preview(3, DEFAULT_PREVIEW_BYTES);
        assert_eq!(preview.excerpt, "0\n1\n2");
        assert_eq!(preview.line_count, 10);
        assert!(preview.truncated);
    }

    #[test]
    fn preview_truncates_on_byte_budget() {
        let body = "aaaa\nbbbb\ncccc";
        let preview = doc(body).preview(DEFAULT_PREVIEW_LINES, 4);
        assert_eq!(preview.excerpt, "aaaa");
        assert!(preview.truncated);
    }

    #[test]
    fn title_prefers_first_heading() {
        assert_eq!(
            extract_title("# Hello\n\nbody", Path::new("/x/file.md")),
            "Hello"
        );
    }

    #[test]
    fn title_falls_back_to_file_stem() {
        assert_eq!(
            extract_title("no heading", Path::new("/x/my-spec.md")),
            "my-spec"
        );
    }

    #[test]
    fn preview_keeps_a_utf8_prefix_of_a_long_first_line() {
        // A single first line longer than the byte budget, with multibyte chars:
        // the excerpt must be a non-empty, valid UTF-8 prefix within budget.
        let body = "é".repeat(50); // 100 bytes, one line
        let preview = doc(&body).preview(DEFAULT_PREVIEW_LINES, 5);
        assert!(!preview.excerpt.is_empty());
        assert!(preview.excerpt.len() <= 5);
        assert_eq!(preview.excerpt, "éé"); // 4 bytes; a third é (6 bytes) overflows
        assert!(preview.truncated);
        assert_eq!(preview.line_count, 1);
    }

    #[test]
    fn preview_counts_the_separator_before_keeping_a_line() {
        // A full first line followed by empty lines must not push the excerpt
        // past the byte budget via the separators.
        let body = format!("{}\n\n", "a".repeat(10));
        let preview = doc(&body).preview(DEFAULT_PREVIEW_LINES, 10);
        assert!(preview.excerpt.len() <= 10);
        assert_eq!(preview.excerpt, "a".repeat(10));
        assert!(preview.truncated);
    }

    #[test]
    fn preview_title_is_bounded() {
        let mut long = SpecDocument {
            id: "id".into(),
            title: "t".repeat(10_000),
            source: "src".into(),
            body: "# body\n".into(),
        };
        long.title.push('é'); // keep a multibyte tail to exercise the boundary cut
        let preview = long.preview(DEFAULT_PREVIEW_LINES, DEFAULT_PREVIEW_BYTES);
        assert!(preview.title.len() <= MAX_PREVIEW_TITLE_BYTES);
        assert!(std::str::from_utf8(preview.title.as_bytes()).is_ok());
    }

    #[test]
    fn markdown_extension_is_case_insensitive() {
        assert!(has_markdown_extension(Path::new("a.MD")));
        assert!(has_markdown_extension(Path::new("a.markdown")));
        assert!(!has_markdown_extension(Path::new("a.txt")));
        assert!(!has_markdown_extension(Path::new("a")));
    }
}
