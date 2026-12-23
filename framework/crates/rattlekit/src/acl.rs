//! Access control for commands and capabilities.
//!
//! Default deny: a command runs only when an allow rule matches its window and
//! no deny rule does. Rules collect from every capability that applies.

use std::collections::HashSet;
use std::path::Path;

use glob::Pattern;
use rattlekit_config::capability::{Capability, CapabilityEntry, Permission};
use rattlekit_config::config::Config;

use crate::error::Error;

/// What `core:default` grants: the framework's own host commands.
/// `event:listen`/`event:emit` are bridge-local, so they grant nothing here.
pub const CORE_DEFAULT_COMMANDS: &[&str] = &[];

/// One capability's rules, with its window globs compiled.
#[derive(Debug, Clone)]
struct Rule {
    windows: Vec<Pattern>,
    allow: HashSet<String>,
    deny: HashSet<String>,
}

impl Rule {
    fn new(cap: &Capability) -> Result<Self, Error> {
        // An empty window list matches no window, so every command of the
        // capability would be silently denied: reject it at load time.
        if cap.windows.is_empty() {
            return Err(Error::capability(format!(
                "capability `{}` has no windows: add at least one window glob or \"*\"",
                cap.identifier
            )));
        }
        let windows = cap
            .windows
            .iter()
            .map(|w| {
                Pattern::new(w)
                    .map_err(|e| Error::capability(format!("bad window glob {w:?}: {e}")))
            })
            .collect::<Result<_, _>>()?;
        let mut allow = HashSet::new();
        let mut deny = HashSet::new();
        for permission in &cap.permissions {
            match permission {
                Permission::Allow(cmd) => {
                    allow.insert(cmd.clone());
                }
                Permission::Deny(cmd) => {
                    deny.insert(cmd.clone());
                }
                Permission::CoreDefault => {
                    allow.extend(CORE_DEFAULT_COMMANDS.iter().map(|c| c.to_string()));
                }
            }
        }
        Ok(Self {
            windows,
            allow,
            deny,
        })
    }

    fn matches_window(&self, window: &str) -> bool {
        self.windows.iter().any(|p| p.matches(window))
    }
}

pub use rattlekit_config::capability::{capability_file, capability_key};

/// A reference's path relative to the capabilities dir. [`capability_file`]
/// rejects any reference that would resolve outside it.
fn capability_path(reference: &str) -> Result<String, Error> {
    let file = capability_file(reference)?;
    Ok(file
        .strip_prefix("capabilities/")
        .unwrap_or(&file)
        .to_string())
}

/// Resolved allowlist.
#[derive(Debug, Default, Clone)]
pub struct Acl {
    rules: Vec<Rule>,
}

impl Acl {
    /// Build the allowlist from config entries. A file reference names a
    /// capability by file name (see [`capability_file`]) and loads from
    /// `capabilities_dir`; a missing or unparseable file is an error, never a skip.
    pub fn from_config(config: &Config, capabilities_dir: &Path) -> Result<Self, Error> {
        let mut rules = Vec::new();
        for entry in &config.app.security.capabilities {
            let rule = match entry {
                CapabilityEntry::Inline(cap) => Rule::new(cap)?,
                CapabilityEntry::Reference(name) => {
                    let path = capabilities_dir.join(capability_path(name)?);
                    let text = std::fs::read_to_string(&path).map_err(|e| {
                        Error::capability(format!("capability {}: {e}", path.display()))
                    })?;
                    let cap: Capability = serde_json::from_str(&text).map_err(|e| {
                        Error::capability(format!("capability {}: {e}", path.display()))
                    })?;
                    Rule::new(&cap)?
                }
            };
            rules.push(rule);
        }
        Ok(Self { rules })
    }

    /// Build the allowlist from embedded capability contents, as
    /// `generate_context!` pairs them `(name, contents)`. A reference names a
    /// capability by file name (see [`capability_key`]); one missing from the
    /// table is an error naming it.
    pub fn from_embedded(embedded: &[(&str, &str)], config: &Config) -> Result<Self, Error> {
        let mut rules = Vec::new();
        for entry in &config.app.security.capabilities {
            let rule = match entry {
                CapabilityEntry::Inline(cap) => Rule::new(cap)?,
                CapabilityEntry::Reference(name) => {
                    let stem = capability_key(name)?;
                    let text = embedded
                        .iter()
                        .find(|(key, _)| *key == stem)
                        .map(|(_, text)| *text)
                        .ok_or_else(|| {
                            Error::capability(format!(
                                "capability {stem} is not embedded at build time"
                            ))
                        })?;
                    let cap: Capability = serde_json::from_str(text)
                        .map_err(|e| Error::capability(format!("capability {stem}: {e}")))?;
                    Rule::new(&cap)?
                }
            };
            rules.push(rule);
        }
        Ok(Self { rules })
    }

    /// May `window` run `command`? Deny wins over allow, and no match denies.
    pub fn resolve(&self, window: &str, command: &str) -> bool {
        let mut allowed = false;
        for rule in self.rules.iter().filter(|r| r.matches_window(window)) {
            if rule.deny.contains(command) {
                return false;
            }
            allowed |= rule.allow.contains(command);
        }
        allowed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acl(caps: &[Capability]) -> Acl {
        Acl {
            rules: caps.iter().map(|c| Rule::new(c).unwrap()).collect(),
        }
    }

    fn cap(windows: &[&str], permissions: &[Permission]) -> Capability {
        Capability {
            identifier: "test".into(),
            description: String::new(),
            windows: windows.iter().map(|w| w.to_string()).collect(),
            permissions: permissions.to_vec(),
        }
    }

    fn allow(cmd: &str) -> Permission {
        Permission::Allow(cmd.into())
    }

    fn deny(cmd: &str) -> Permission {
        Permission::Deny(cmd.into())
    }

    #[test]
    fn default_deny_for_unknown_command() {
        let a = acl(&[]);
        assert!(!a.resolve("main", "greet"));
    }

    #[test]
    fn allows_only_listed_command() {
        let a = acl(&[cap(&["main"], &[allow("greet")])]);
        assert!(a.resolve("main", "greet"));
        assert!(!a.resolve("main", "other"));
    }

    #[test]
    fn deny_overrides_allow() {
        let a = acl(&[
            cap(&["main"], &[allow("greet")]),
            cap(&["main"], &[deny("greet")]),
        ]);
        assert!(!a.resolve("main", "greet"));
    }

    #[test]
    fn deny_wins_over_glob_allow() {
        let a = acl(&[
            cap(&["*"], &[allow("greet")]),
            cap(&["set*"], &[deny("greet")]),
        ]);
        assert!(!a.resolve("settings", "greet"));
        assert!(a.resolve("main", "greet"));
    }

    #[test]
    fn empty_windows_is_an_error_at_load_time() {
        // Matching no window would silently deny every command.
        let err = Rule::new(&cap(&[], &[allow("greet")])).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("has no windows"), "{msg}");
        assert!(msg.contains("test"), "{msg}");
        // `"*"` still matches every window.
        assert!(Rule::new(&cap(&["*"], &[allow("greet")])).is_ok());
    }

    #[test]
    fn glob_window_match() {
        let a = acl(&[cap(&["*"], &[allow("greet")])]);
        assert!(a.resolve("settings", "greet"));
        let exact = acl(&[cap(&["main"], &[allow("greet")])]);
        assert!(exact.resolve("main", "greet"));
        assert!(!exact.resolve("settings", "greet"));
    }

    #[test]
    fn reference_forms_resolve_to_the_same_capability() {
        // A reference names a capability by file name: every form gives the
        // same file name and embedded key.
        for reference in ["default", "default.json", "capabilities/default.json"] {
            assert_eq!(
                capability_file(reference).unwrap(),
                "capabilities/default.json",
                "{reference}"
            );
            assert_eq!(
                capability_key(reference).unwrap(),
                "capabilities/default",
                "{reference}"
            );
        }
        assert_eq!(
            capability_file("nested/dir/other.json").unwrap(),
            "nested/dir/other.json"
        );
        assert_eq!(
            capability_key("nested/dir/other").unwrap(),
            "nested/dir/other"
        );
    }

    #[test]
    fn same_file_name_in_different_dirs_does_not_collide() {
        let a_text = r#"{"identifier":"a","windows":["main"],"permissions":["allow-greet"]}"#;
        let b_text = r#"{"identifier":"b","windows":["main"],"permissions":["allow-ping"]}"#;
        let embedded: &[(&str, &str)] = &[("a/default", a_text), ("b/default", b_text)];
        let config: Config = serde_json::from_value(serde_json::json!({
            "productName": "t", "version": "0.0.1", "identifier": "com.example.t",
            "app": {"security": {"capabilities": ["a/default.json", "b/default.json"]}},
        }))
        .unwrap();
        let acl = Acl::from_embedded(embedded, &config).unwrap();
        assert!(acl.resolve("main", "greet"));
        assert!(acl.resolve("main", "ping"));
    }

    fn reference_config(reference: &str) -> Config {
        serde_json::from_value(serde_json::json!({
            "productName": "t", "version": "0.0.1", "identifier": "com.example.t",
            "app": {"security": {"capabilities": [reference]}},
        }))
        .unwrap()
    }

    #[test]
    fn reference_forms_load_the_same_disk_and_embedded_capability() {
        let dir =
            std::env::temp_dir().join(format!("rattlekit-acl-reference-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let text = r#"{"identifier":"default","windows":["main"],"permissions":["allow-greet"]}"#;
        std::fs::write(dir.join("default.json"), text).unwrap();
        let embedded: &[(&str, &str)] = &[("capabilities/default", text)];

        for reference in ["default", "default.json", "capabilities/default.json"] {
            let config = reference_config(reference);
            let disk = Acl::from_config(&config, &dir).unwrap();
            assert!(disk.resolve("main", "greet"), "{reference}");
            let embed = Acl::from_embedded(embedded, &config).unwrap();
            assert!(embed.resolve("main", "greet"), "{reference}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn reference_escaping_the_capabilities_dir_is_rejected() {
        // A secret beside the capabilities dir must never be readable.
        let root =
            std::env::temp_dir().join(format!("rattlekit-acl-escape-{}", std::process::id()));
        let dir = root.join("capabilities");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&dir).unwrap();
        let text = r#"{"identifier":"secret","windows":["main"],"permissions":["allow-greet"]}"#;
        std::fs::write(root.join("secrets.json"), text).unwrap();

        for reference in ["../secrets.json", "/etc/secrets.json"] {
            let err = Acl::from_config(&reference_config(reference), &dir).unwrap_err();
            assert!(
                err.to_string().contains("must resolve under capabilities/"),
                "{reference}: {err}"
            );
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn nested_reference_still_resolves() {
        let dir = std::env::temp_dir().join(format!("rattlekit-acl-nested-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let text = r#"{"identifier":"nested","windows":["main"],"permissions":["allow-greet"]}"#;
        std::fs::write(dir.join("sub/thing.json"), text).unwrap();

        let acl = Acl::from_config(&reference_config("sub/thing.json"), &dir).unwrap();
        assert!(acl.resolve("main", "greet"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn core_default_grants_nothing() {
        // listen/emit are bridge-local: there are no host commands to grant.
        let a = acl(&[cap(&["main"], &[Permission::CoreDefault])]);
        assert!(!a.resolve("main", "event:listen"));
        assert!(!a.resolve("main", "event:emit"));
        assert!(!a.resolve("main", "greet"));
    }
}
