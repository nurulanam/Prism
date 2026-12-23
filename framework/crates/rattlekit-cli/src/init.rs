//! Project scaffolding command.

use std::fs;
use std::path::{Path, PathBuf};

use crate::templates::TEMPLATES;

/// Placeholder for the app name in every template file.
const NAME: &str = "{{name}}";
/// Placeholder for the git reference the generated host pins.
const PIN: &str = "{{pin}}";

/// Write the app template tree into `path`.
pub fn run(
    path: Option<PathBuf>,
    name: Option<String>,
    force: bool,
    ci: bool,
) -> Result<(), String> {
    let dir = path.unwrap_or_else(|| PathBuf::from("."));
    let name = match name {
        Some(name) => name,
        None if ci => default_name(&dir)?,
        None => prompt_name(&default_name(&dir)?)?,
    };
    // The name is substituted into JSON, TOML and HTML templates unescaped,
    // so a quote, slash or space would write a project that cannot build.
    validate_name(&name)?;
    check_target(&dir, force)?;

    let rev = option_env!("RATTLEKIT_REV");
    let pin = pin(env!("CARGO_PKG_VERSION"), rev);
    for (rel, contents) in TEMPLATES {
        let file = dir.join(rel);
        // `--force` into an existing repository must not drop its ignore
        // rules: that is how secrets get committed.
        if *rel == ".gitignore" && file.exists() {
            continue;
        }
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("could not create `{}`: {e}", parent.display()))?;
        }
        fs::write(&file, contents.replace(NAME, &name).replace(PIN, &pin))
            .map_err(|e| format!("could not write `{}`: {e}", file.display()))?;
    }

    println!("created `{name}` in {}", dir.display());
    if let Some(rev) = rev {
        println!(
            "note: unreleased CLI: host/Cargo.toml pins commit {rev}, which must be pushed to GitHub"
        );
    }
    Ok(())
}

/// The release tag, or the CLI's own commit when it was built from anything
/// else, so the generated app matches the CLI's code.
fn pin(version: &str, rev: Option<&str>) -> String {
    match rev {
        Some(rev) => format!("rev = \"{rev}\""),
        None => format!("tag = \"v{version}\""),
    }
}

/// Ask for the app name, Enter keeps the default.
fn prompt_name(default: &str) -> Result<String, String> {
    use std::io::{BufRead, Write};

    print!("app name [{default}]: ");
    std::io::stdout().flush().map_err(|e| e.to_string())?;
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    let line = line.trim();
    Ok(if line.is_empty() {
        default.to_string()
    } else {
        line.to_string()
    })
}

fn default_name(dir: &Path) -> Result<String, String> {
    let abs = fs::canonicalize(dir)
        .or_else(|_| std::env::current_dir().map(|cwd| cwd.join(dir)))
        .map_err(|e| format!("could not resolve `{}`: {e}", dir.display()))?;
    abs.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| {
            format!(
                "could not derive an app name from `{}`; pass --name",
                dir.display()
            )
        })
}

/// Reject a name that is unsafe in any template: it becomes a JSON string
/// value, a Cargo package name (`{{name}}-host`) and an HTML title.
fn validate_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let valid = match chars.next() {
        Some(first) => {
            (first.is_ascii_alphabetic() || first == '_')
                && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        }
        None => false,
    };
    if valid {
        Ok(())
    } else if name.is_empty() {
        Err("app name must not be empty".into())
    } else {
        Err(format!(
            "invalid app name {name:?}: must start with a letter or '_' and use only letters, digits, '-' or '_'\n  it becomes the Cargo package name `{name}-host`"
        ))
    }
}

/// Refuse a directory that already has entries unless `force` is set.
fn check_target(dir: &Path, force: bool) -> Result<(), String> {
    if force || !dir.exists() {
        return Ok(());
    }
    let mut entries = fs::read_dir(dir)
        .map_err(|e| format!("could not read `{}`: {e}", dir.display()))?
        .peekable();
    if entries.peek().is_none() {
        return Ok(());
    }
    Err(format!(
        "`{}` is not empty\n  run `rattlekit init --force` to overwrite, or pick an empty directory",
        dir.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rattlekit-init-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn refuses_non_empty_dir_without_force() {
        let dir = temp_dir("nonempty");
        fs::write(dir.join("keep.txt"), "mine").unwrap();
        let err = run(Some(dir.clone()), Some("app".into()), false, true).unwrap_err();
        assert!(err.contains("is not empty"), "{err}");
        assert!(err.contains("--force"), "{err}");
        // Nothing was written or overwritten.
        assert_eq!(fs::read_to_string(dir.join("keep.txt")).unwrap(), "mine");
        assert!(!dir.join("rattlekit.json").exists());

        run(Some(dir.clone()), Some("app".into()), true, true).unwrap();
        assert!(dir.join("rattlekit.json").exists());
        assert_eq!(fs::read_to_string(dir.join("keep.txt")).unwrap(), "mine");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejects_a_name_that_breaks_a_template() {
        let dir = temp_dir("bad-name");
        for name in ["my\"app", "foo/bar", "a b", ""] {
            let err = run(Some(dir.clone()), Some(name.into()), false, true).unwrap_err();
            assert!(
                err.contains("invalid app name") || err.contains("must not be empty"),
                "{err}"
            );
        }
        // Nothing was written for a rejected name.
        assert!(fs::read_dir(&dir).unwrap().next().is_none());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writes_template_tree_with_name() {
        let dir = temp_dir("tree");
        run(Some(dir.clone()), Some("demo".into()), false, true).unwrap();
        for (rel, _) in TEMPLATES {
            assert!(dir.join(rel).is_file(), "missing {rel}");
        }
        let config = fs::read_to_string(dir.join("rattlekit.json")).unwrap();
        assert!(config.contains("\"productName\": \"demo\""), "{config}");
        assert!(config.contains("com.example.demo"), "{config}");
        // The host is pinned to this CLI's code, not to moving HEAD.
        let host = fs::read_to_string(dir.join("host/Cargo.toml")).unwrap();
        let pin = pin(env!("CARGO_PKG_VERSION"), option_env!("RATTLEKIT_REV"));
        assert_eq!(host.matches(&pin).count(), 2, "{host}");
        assert!(!host.contains("{{"), "{host}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pins_the_tag_for_a_release_and_the_commit_otherwise() {
        assert_eq!(pin("1.2.3", None), "tag = \"v1.2.3\"");
        assert_eq!(pin("1.2.3", Some("abc123")), "rev = \"abc123\"");
    }

    #[test]
    fn force_keeps_an_existing_gitignore() {
        let dir = temp_dir("gitignore");
        fs::write(dir.join(".gitignore"), ".env\n").unwrap();
        run(Some(dir.clone()), Some("app".into()), true, true).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join(".gitignore")).unwrap(),
            ".env\n"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn generated_config_validates_for_any_name() {
        // `dev` used to collide with the placeholder identifier.
        for name in ["dev", "demo"] {
            let dir = temp_dir(&format!("valid-{name}"));
            run(Some(dir.clone()), Some(name.into()), false, true).unwrap();
            let config = rattlekit_config::Config::from_path(dir.join("rattlekit.json"))
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(config.product_name, name);
            fs::remove_dir_all(&dir).unwrap();
        }
    }
}
