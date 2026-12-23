//! Framework error types.

use rattlekit_config::error::ConfigError;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),
    #[error("invalid configuration: {0}")]
    InvalidConfig(String),
    #[error("runtime error: {0}")]
    Runtime(String),
    #[error("platform error: {0}")]
    Platform(#[from] rattlekit_runtime::RuntimeError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("ipc error: {0}")]
    Ipc(String),
    #[error("no runtime available: build with the `wry` feature")]
    NoRuntime,
}

impl Error {
    /// Wrap an error from the platform runtime.
    pub fn from_runtime(error: impl std::fmt::Display) -> Self {
        Error::Runtime(error.to_string())
    }

    /// A capability declaration is malformed or its file cannot be loaded.
    pub fn capability(message: impl std::fmt::Display) -> Self {
        Error::InvalidConfig(message.to_string())
    }
}
