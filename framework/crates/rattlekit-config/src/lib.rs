//! Configuration loading and schema for RattleKit apps.

pub mod capability;
pub mod config;
pub mod error;

pub use capability::{Capability, CapabilityEntry, Permission};
pub use config::{
    AppConfig, BuildConfig, BundleConfig, Config, SecurityConfig, WindowConfig, DEFAULT_IDENTIFIER,
};
pub use error::ConfigError;
