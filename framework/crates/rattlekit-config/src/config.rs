//! App configuration model.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::capability::CapabilityEntry;
use crate::error::ConfigError;

/// Placeholder identifier that apps must replace.
pub const DEFAULT_IDENTIFIER: &str = "com.rattlekit.dev";

/// Parsed `rattlekit.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Config {
    /// Allowed so editors can validate the file; ignored when loading.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    // Reserved: parsed and validated, but nothing reads them yet (no
    // packaging step exists). Wire them when `bundle` is implemented.
    #[serde(default = "default_product_name")]
    pub product_name: String,
    #[serde(default = "default_version")]
    pub version: String,
    pub identifier: String,
    #[serde(default)]
    pub build: BuildConfig,
    #[serde(default)]
    pub app: AppConfig,
    #[serde(default)]
    pub bundle: BundleConfig,
}

/// `build` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BuildConfig {
    #[serde(default)]
    pub before_dev_command: String,
    #[serde(default)]
    pub dev_url: Option<String>,
    #[serde(default)]
    pub before_build_command: String,
    #[serde(default)]
    pub frontend_dist: String,
}

/// `app` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AppConfig {
    #[serde(default)]
    pub windows: Vec<WindowConfig>,
    #[serde(default)]
    pub security: SecurityConfig,
}

/// `app.security` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SecurityConfig {
    /// `None` means the builtin strict policy.
    #[serde(default)]
    pub csp: Option<String>,
    #[serde(default)]
    pub capabilities: Vec<CapabilityEntry>,
    /// `http(s)` origins a navigation may hand to the OS browser, or `*` for
    /// any. Empty (the default) blocks external navigation.
    #[serde(default)]
    pub open_external: Vec<String>,
}

/// `bundle` section. Reserved for a future packaging step: the runtime and
/// CLI parse it but nothing reads it yet, so `active: true` does not bundle
/// anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BundleConfig {
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub targets: String,
    #[serde(default)]
    pub icon: Vec<String>,
}

fn default_product_name() -> String {
    "RattleKit App".into()
}

fn default_version() -> String {
    "0.0.0".into()
}

/// An `app.security.openExternal` entry is `*`, or an `http(s)` origin: a
/// host with an optional port and nothing else (a trailing `/` is accepted).
/// Userinfo, a path, a query or a fragment are rejected.
fn valid_open_external(entry: &str) -> bool {
    if entry == "*" {
        return true;
    }
    let Ok(url) = url::Url::parse(entry) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
}

impl Default for BundleConfig {
    fn default() -> Self {
        Self {
            active: false,
            targets: "all".into(),
            icon: Vec::new(),
        }
    }
}

/// One window declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WindowConfig {
    #[serde(default = "default_label")]
    pub label: String,
    #[serde(default = "default_title")]
    pub title: String,
    #[serde(default = "default_width")]
    pub width: u32,
    #[serde(default = "default_height")]
    pub height: u32,
    #[serde(default = "default_resizable")]
    pub resizable: bool,
    #[serde(default)]
    pub min_width: Option<u32>,
    #[serde(default)]
    pub min_height: Option<u32>,
    /// Page this window loads: a path relative to `frontendDist`, or an
    /// absolute URL on an allowed origin (the dev server). `None` loads the
    /// app's own URL.
    #[serde(default)]
    pub url: Option<String>,
}

fn default_label() -> String {
    "main".into()
}

fn default_title() -> String {
    "RattleKit App".into()
}

fn default_width() -> u32 {
    800
}

fn default_height() -> u32 {
    600
}

fn default_resizable() -> bool {
    true
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            label: default_label(),
            title: default_title(),
            width: default_width(),
            height: default_height(),
            resizable: default_resizable(),
            min_width: None,
            min_height: None,
            url: None,
        }
    }
}

impl Config {
    /// Load and validate `rattlekit.json` from `path`.
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        let config: Config = serde_json::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })?;
        config.validate()?;
        Ok(config)
    }

    /// Reject empty or placeholder identifiers, and windows the runtime
    /// cannot honor: a zero size (the schema says `exclusiveMinimum: 0`),
    /// or only one of `minWidth`/`minHeight` (the runtime applies the
    /// minimum only when both are set).
    pub fn validate(&self) -> Result<(), ConfigError> {
        let id = self.identifier.trim();
        if id.is_empty() || id == DEFAULT_IDENTIFIER {
            return Err(ConfigError::InvalidIdentifier(self.identifier.clone()));
        }
        let mut labels = std::collections::HashSet::new();
        for window in &self.app.windows {
            let label = &window.label;
            // The maps that route IPC and events are keyed by label.
            if label.is_empty() {
                return Err(ConfigError::InvalidWindow(
                    "window label must not be empty".into(),
                ));
            }
            if !labels.insert(label.as_str()) {
                return Err(ConfigError::InvalidWindow(format!(
                    "duplicate window label {label:?}"
                )));
            }
            if window.width == 0 || window.height == 0 {
                return Err(ConfigError::InvalidWindow(format!(
                    "{label:?}: width and height must be greater than 0"
                )));
            }
            if window.min_width == Some(0) || window.min_height == Some(0) {
                return Err(ConfigError::InvalidWindow(format!(
                    "{label:?}: minWidth and minHeight must be greater than 0"
                )));
            }
            if window.min_width.is_some() != window.min_height.is_some() {
                return Err(ConfigError::InvalidWindow(format!(
                    "{label:?}: minWidth and minHeight must be set together"
                )));
            }
        }
        // An inline capability with no windows would match nothing: the ACL
        // rejects it too, but here the error names the config file.
        for entry in &self.app.security.capabilities {
            if let CapabilityEntry::Inline(cap) = entry {
                if cap.windows.is_empty() {
                    return Err(ConfigError::InvalidCapability(format!(
                        "capability {:?} has no windows: add at least one window glob or \"*\"",
                        cap.identifier
                    )));
                }
            }
        }
        for entry in &self.app.security.open_external {
            if !valid_open_external(entry) {
                return Err(ConfigError::InvalidOpenExternal(entry.to_string()));
            }
        }
        Ok(())
    }

    /// The primary window: the first declared one, else the defaults.
    pub fn default_window(&self) -> WindowConfig {
        self.app.windows.first().cloned().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_window_uses_defaults() {
        let w: WindowConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(w, WindowConfig::default());
        assert_eq!(w.label, "main");
        assert_eq!(w.title, "RattleKit App");
        assert_eq!((w.width, w.height), (800, 600));
        assert!(w.resizable);
        assert_eq!((w.min_width, w.min_height), (None, None));
        assert_eq!(w.url, None);
    }

    #[test]
    fn window_min_size_parses() {
        let w: WindowConfig =
            serde_json::from_str(r#"{"minWidth": 640, "minHeight": 420}"#).unwrap();
        assert_eq!((w.min_width, w.min_height), (Some(640), Some(420)));
    }

    #[test]
    fn window_url_parses() {
        let w: WindowConfig = serde_json::from_str(r#"{"url": "settings.html"}"#).unwrap();
        assert_eq!(w.url.as_deref(), Some("settings.html"));
    }

    #[test]
    fn minimal_config_uses_schema_defaults() {
        let c: Config = serde_json::from_str(r#"{"identifier": "com.a.b"}"#).unwrap();
        assert_eq!(c.product_name, "RattleKit App");
        assert_eq!(c.version, "0.0.0");
        assert_eq!(c.build, BuildConfig::default());
        assert_eq!(c.app, AppConfig::default());
        assert_eq!(c.bundle, BundleConfig::default());
    }

    #[test]
    fn rejects_unknown_fields() {
        let err = serde_json::from_str::<Config>(
            r#"{"productName": "a", "version": "0", "identifier": "com.a.b", "bogus": 1}"#,
        )
        .unwrap_err();
        assert!(err.to_string().contains("unknown field"), "{err}");

        let err = serde_json::from_str::<WindowConfig>(r#"{"lable": "main"}"#).unwrap_err();
        assert!(err.to_string().contains("unknown field"), "{err}");
    }

    #[test]
    fn identifier_validation() {
        let mut c: Config = serde_json::from_str(
            r#"{"productName": "a", "version": "0", "identifier": "com.a.b"}"#,
        )
        .unwrap();
        assert!(c.validate().is_ok());
        for bad in ["", "  ", DEFAULT_IDENTIFIER] {
            c.identifier = bad.into();
            assert!(matches!(
                c.validate(),
                Err(ConfigError::InvalidIdentifier(_))
            ));
        }
    }

    #[test]
    fn window_validation() {
        fn with(window: &str) -> Config {
            serde_json::from_str(&format!(
                r#"{{"productName": "a", "version": "0", "identifier": "com.a.b",
                    "app": {{"windows": [{window}]}}}}"#
            ))
            .unwrap()
        }
        assert!(with(r#"{"label": "main"}"#).validate().is_ok());
        // Labels key the maps that route IPC and events: one, non-empty.
        for bad in [
            r#"{"label": ""}"#,
            r#"{"label": "main", "width": 0}"#,
            r#"{"label": "main", "height": 0}"#,
            r#"{"label": "main", "minWidth": 0, "minHeight": 10}"#,
            r#"{"label": "main", "minWidth": 10}"#,
            r#"{"label": "main", "minHeight": 10}"#,
        ] {
            assert!(
                matches!(with(bad).validate(), Err(ConfigError::InvalidWindow(_))),
                "{bad}"
            );
        }
        // Two windows cannot share a label.
        let duplicate: Config = serde_json::from_str(
            r#"{"productName": "a", "version": "0", "identifier": "com.a.b",
                "app": {"windows": [{"label": "main"}, {"label": "main"}]}}"#,
        )
        .unwrap();
        assert!(matches!(
            duplicate.validate(),
            Err(ConfigError::InvalidWindow(_))
        ));
    }

    #[test]
    fn open_external_entries_are_validated() {
        fn with(entries: &str) -> Config {
            let open_external: serde_json::Value = serde_json::from_str(entries).unwrap();
            serde_json::from_value(serde_json::json!({
                "productName": "a",
                "version": "0",
                "identifier": "com.a.b",
                "app": {"security": {"openExternal": open_external}},
            }))
            .unwrap()
        }
        assert!(with(r#"["*"]"#).validate().is_ok());
        assert!(with(r#"["https://docs.example.com"]"#).validate().is_ok());
        assert!(with(r#"["https://docs.example.com/"]"#).validate().is_ok());
        assert!(with(r#"["http://localhost:3000"]"#).validate().is_ok());
        assert!(with(r#"["http://[::1]:3000"]"#).validate().is_ok());
        assert!(with("[]").validate().is_ok());
        for bad in [
            r#"[""]"#,
            r#"["example.com"]"#,
            r#"["https://example.com/docs"]"#,
            r#"["https://example.com?q=1"]"#,
            r#"["https://example.com#top"]"#,
            r#"["https://user@example.com"]"#,
            r#"["https://user:pw@example.com"]"#,
            r#"["https://:8080"]"#,
            r#"["ftp://example.com"]"#,
            r#"["*example.com"]"#,
            r#"["HTTPS://example.com:44x"]"#,
            r#"["https://exam ple.com"]"#,
            r#"["https://example.com\\@evil.com"]"#,
        ] {
            let config = with(bad);
            assert!(
                matches!(config.validate(), Err(ConfigError::InvalidOpenExternal(_))),
                "{bad}"
            );
        }
    }

    #[test]
    fn inline_capability_needs_windows() {
        fn with(capability: &str) -> Config {
            serde_json::from_str(&format!(
                r#"{{"productName": "a", "version": "0", "identifier": "com.a.b",
                    "app": {{"security": {{"capabilities": [{capability}]}}}}}}"#
            ))
            .unwrap()
        }
        assert!(with(r#"{"identifier": "main", "windows": ["main"]}"#)
            .validate()
            .is_ok());
        assert!(matches!(
            with(r#"{"identifier": "main"}"#).validate(),
            Err(ConfigError::InvalidCapability(_))
        ));
    }

    #[test]
    fn default_window_prefers_first_declared() {
        let c: Config = serde_json::from_str(
            r#"{"productName": "a", "version": "0", "identifier": "com.a.b",
                "app": {"windows": [{"label": "hud", "width": 320}]}}"#,
        )
        .unwrap();
        let w = c.default_window();
        assert_eq!((w.label.as_str(), w.width, w.height), ("hud", 320, 600));

        let empty: Config = serde_json::from_str(
            r#"{"productName": "a", "version": "0", "identifier": "com.a.b"}"#,
        )
        .unwrap();
        assert_eq!(empty.default_window(), WindowConfig::default());
    }

    #[test]
    fn design_example_round_trips() {
        const EXAMPLE: &str = r#"{
  "$schema": "https://raw.githubusercontent.com/RONNCC/rattlekit/master/schema/rattlekit.schema.json",
  "productName": "my-app",
  "version": "0.0.1",
  "identifier": "com.example.myapp",
  "build": {
    "beforeDevCommand": "",
    "devUrl": null,
    "beforeBuildCommand": "",
    "frontendDist": "../ui"
  },
  "app": {
    "windows": [{ "label": "main", "title": "my-app", "width": 800, "height": 600, "resizable": true }],
    "security": { "csp": null, "capabilities": [] }
  },
  "bundle": { "active": true, "targets": "all", "icon": [] }
}"#;
        let parsed: Config = serde_json::from_str(EXAMPLE).unwrap();
        assert_eq!(parsed.product_name, "my-app");
        assert_eq!(parsed.build.frontend_dist, "../ui");
        assert_eq!(parsed.build.dev_url, None);
        assert!(parsed.bundle.active);
        assert_eq!(parsed.app.windows.len(), 1);

        let again: Config = serde_json::from_str(&serde_json::to_string(&parsed).unwrap()).unwrap();
        assert_eq!(parsed, again);
    }

    #[test]
    fn from_path_reports_path_context() {
        let err = Config::from_path("/nonexistent/rattlekit.json").unwrap_err();
        assert!(
            err.to_string().contains("/nonexistent/rattlekit.json"),
            "{err}"
        );

        let dir = std::env::temp_dir().join("rattlekit-config-test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rattlekit.json");
        std::fs::write(&path, "{ not json").unwrap();
        let err = Config::from_path(&path).unwrap_err();
        assert!(err.to_string().contains("rattlekit.json"), "{err}");
        assert!(matches!(err, ConfigError::Parse { .. }));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
