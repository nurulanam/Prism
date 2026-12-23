//! Configuration error types.

use std::path::PathBuf;

/// Errors raised while loading or validating a `rattlekit.json`.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The config file could not be read.
    #[error("failed to read config file {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// The config file is not valid JSON for the schema.
    #[error("failed to parse config file {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    /// The app identifier is empty or the placeholder.
    #[error(
        "invalid identifier {0:?}: must be non-empty and not the placeholder \"com.rattlekit.dev\""
    )]
    InvalidIdentifier(String),
    /// A window declaration is invalid, for example an empty or duplicate label.
    #[error("invalid window: {0}")]
    InvalidWindow(String),
    /// A capability declaration is invalid, for example no windows.
    #[error("invalid capability: {0}")]
    InvalidCapability(String),
    /// A permission id does not follow the 0.0.1 grammar.
    #[error(
        "invalid permission id {0:?}: expected allow-<command>, deny-<command> or core:default"
    )]
    InvalidPermission(String),
    /// An `app.security.openExternal` entry is not `*` or a bare http/https origin.
    #[error(
        "invalid app.security.openExternal entry {0}: expected \"*\" or a bare http/https \
         origin such as \"https://docs.example.com\""
    )]
    InvalidOpenExternal(String),
}
