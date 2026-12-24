//! Error type for the configuration registry.

use thiserror::Error;

/// A configuration failure that locates the offending field when possible.
///
/// The `Display` form always begins with `config error` and names the field
/// path for validation and version failures, so an invalid configuration is
/// rejected with a message that locates the error.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// Filesystem failure while reading or writing the configuration.
    #[error("config error: io: {0}")]
    Io(#[from] std::io::Error),

    /// The bytes are not well-formed YAML, or the document is not a mapping.
    #[error("config error: parse: {location}")]
    Parse { location: String },

    /// A field is missing, has the wrong type, or holds an invalid value.
    #[error("config error at '{path}': {reason}")]
    Validation { path: String, reason: String },

    /// The schema version is newer than this registry supports.
    #[error("config error at 'version': unsupported version {found}, maximum supported is {max}")]
    UnsupportedVersion { found: u32, max: u32 },

    /// A migration step could not produce a valid result.
    #[error("config error: migration: {reason}")]
    Migration { reason: String },

    /// The target file changed concurrently, so the write was abandoned.
    #[error("config error: conflict: {reason}")]
    Conflict { reason: String },
}
