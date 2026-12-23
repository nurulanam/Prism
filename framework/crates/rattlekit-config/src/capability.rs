//! Capability declarations an app requests.

use std::fmt;
use std::path::{Component, Path};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::ConfigError;

/// A capability in `app.security.capabilities`: either a file reference or an inline declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CapabilityEntry {
    /// Path to a capability file, e.g. `"capabilities/default.json"`.
    Reference(String),
    /// Inline capability object.
    Inline(Capability),
}

/// One capability: which windows it covers and what it may call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Capability {
    pub identifier: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub windows: Vec<String>,
    #[serde(default)]
    pub permissions: Vec<Permission>,
}

/// A reference's normalized name: `.json` appended if missing, and a bare name
/// (`default`) placed under `capabilities/`. `default`, `default.json` and
/// `capabilities/default.json` all give `capabilities/default.json`, while
/// `a/default.json` and `b/default.json` stay distinct.
///
/// The whole reference is kept, not just its file name: two capabilities in
/// different directories must never be mistaken for each other.
///
/// # Errors
///
/// A reference that would resolve outside `capabilities/` (an absolute path, a
/// drive prefix or a `..` component) is rejected here, so every caller is
/// contained. Nested names like `sub/thing.json` still pass.
pub fn capability_file(reference: &str) -> Result<String, ConfigError> {
    let name = if reference.ends_with(".json") {
        reference.to_string()
    } else {
        format!("{reference}.json")
    };
    let file = if name.contains('/') {
        name
    } else {
        format!("capabilities/{name}")
    };
    let escapes = Path::new(&file).components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    });
    if escapes {
        return Err(ConfigError::InvalidCapability(format!(
            "capability {reference:?} must resolve under capabilities/"
        )));
    }
    Ok(file)
}

/// The key a reference is embedded under: [`capability_file`] without `.json`.
/// The macro and the runtime both use this, so they agree by construction.
///
/// # Errors
///
/// Propagates the containment check in [`capability_file`].
pub fn capability_key(reference: &str) -> Result<String, ConfigError> {
    let file = capability_file(reference)?;
    Ok(match file.strip_suffix(".json") {
        Some(key) => key.to_string(),
        None => file,
    })
}

/// A permission id. Grammar for 0.0.1: `allow-<command>`, `deny-<command>`, `core:default`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Permission {
    Allow(String),
    Deny(String),
    /// The framework's own commands.
    CoreDefault,
}

impl fmt::Display for Permission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Allow(c) => write!(f, "allow-{c}"),
            Self::Deny(c) => write!(f, "deny-{c}"),
            Self::CoreDefault => f.write_str("core:default"),
        }
    }
}

impl FromStr for Permission {
    type Err = ConfigError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "core:default" {
            return Ok(Self::CoreDefault);
        }
        let parsed = s
            .strip_prefix("allow-")
            .map(|c| Self::Allow(c.to_string()))
            .or_else(|| s.strip_prefix("deny-").map(|c| Self::Deny(c.to_string())))
            .filter(|p| match p {
                Self::Allow(c) | Self::Deny(c) => !c.is_empty(),
                Self::CoreDefault => true,
            });
        parsed.ok_or_else(|| ConfigError::InvalidPermission(s.to_string()))
    }
}

impl TryFrom<String> for Permission {
    type Error = ConfigError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<Permission> for String {
    fn from(p: Permission) -> Self {
        p.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_permission_grammar() {
        assert_eq!(
            "allow-greet".parse::<Permission>().unwrap(),
            Permission::Allow("greet".into())
        );
        assert_eq!(
            "deny-note-save".parse::<Permission>().unwrap(),
            Permission::Deny("note-save".into())
        );
        assert_eq!(
            "core:default".parse::<Permission>().unwrap(),
            Permission::CoreDefault
        );
        assert!("allow-".parse::<Permission>().is_err());
        assert!("deny-".parse::<Permission>().is_err());
        assert!("greet".parse::<Permission>().is_err());
        assert_eq!(
            "allow-greet".parse::<Permission>().unwrap().to_string(),
            "allow-greet"
        );
    }

    #[test]
    fn rejects_core_subpath_ids() {
        let err = serde_json::from_str::<Capability>(
            r#"{"identifier": "default", "permissions": ["core:event:default"]}"#,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("invalid permission")
                && err.to_string().contains("core:event:default"),
            "{err}"
        );
    }

    #[test]
    fn capability_file_contains_references_under_capabilities() {
        assert_eq!(
            capability_file("default").unwrap(),
            "capabilities/default.json"
        );
        assert_eq!(capability_file("sub/thing.json").unwrap(), "sub/thing.json");
        for reference in ["../secrets.json", "/etc/secrets.json", "sub/../../x.json"] {
            let err = capability_file(reference).unwrap_err();
            assert!(
                err.to_string().contains("must resolve under capabilities/"),
                "{reference}: {err}"
            );
            assert!(capability_key(reference).is_err(), "{reference}");
        }
    }

    #[test]
    fn entry_is_string_or_inline() {
        let file: CapabilityEntry = serde_json::from_str(r#""capabilities/default.json""#).unwrap();
        assert_eq!(
            file,
            CapabilityEntry::Reference("capabilities/default.json".into())
        );

        let inline: CapabilityEntry = serde_json::from_str(
            r#"{"identifier": "default", "description": "", "windows": ["main"], "permissions": ["allow-greet"]}"#,
        )
        .unwrap();
        assert!(matches!(inline, CapabilityEntry::Inline(_)));
        assert_eq!(
            serde_json::to_string(&inline).unwrap(),
            r#"{"identifier":"default","description":"","windows":["main"],"permissions":["allow-greet"]}"#
        );
    }

    #[test]
    fn capability_rejects_unknown_fields() {
        let err =
            serde_json::from_str::<Capability>(r#"{"identifier": "default", "permisions": []}"#)
                .unwrap_err();
        assert!(err.to_string().contains("unknown field"), "{err}");
    }
}
