//! Build tooling for RattleKit apps.

pub mod build;

use std::path::{Path, PathBuf};

/// Build-script entry point: locate and validate `rattlekit.json` and emit
/// `cargo:rerun-if-changed` for the config, `capabilities/` and `ui/` dirs.
pub fn build() {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    let explicit = std::env::var_os("RATTLEKIT_CONFIG").map(PathBuf::from);
    let found = explicit.is_none();
    let config_path = explicit.unwrap_or_else(|| {
        default_config(&manifest_dir.expect(
            "CARGO_MANIFEST_DIR is not set: run this from an app build.rs (or set RATTLEKIT_CONFIG)",
        ))
    });

    assert!(
        config_path.exists(),
        "{}: rattlekit.json not found: run `rattlekit init` in your app directory (or set RATTLEKIT_CONFIG)",
        config_path.display()
    );
    println!("cargo:rerun-if-changed={}", config_path.display());
    if found {
        // `generate_context!` reads this while rustc compiles the app.
        println!("cargo:rustc-env=RATTLEKIT_CONFIG={}", config_path.display());
    }

    println!("cargo:rerun-if-env-changed=RATTLEKIT_CONFIG");

    let config_dir = config_path.parent().unwrap_or_else(|| Path::new("."));
    let capabilities = config_dir.join("capabilities");
    if capabilities.exists() {
        println!("cargo:rerun-if-changed={}", capabilities.display());
    }

    let config = rattlekit_config::Config::from_path(&config_path).unwrap_or_else(|err| {
        panic!(
            "{}: invalid rattlekit.json ({err}): fix the config, see schema/rattlekit.schema.json",
            config_path.display()
        )
    });

    if !config.build.frontend_dist.is_empty() {
        let ui = build::resolve(config_dir, Path::new(&config.build.frontend_dist));
        if ui.exists() {
            println!("cargo:rerun-if-changed={}", ui.display());
        }
    }
}

/// `rattlekit.json` in the crate, else in its parent: the generated layout
/// keeps it one level above `host/`, where plain `cargo build` and
/// rust-analyzer run without `RATTLEKIT_CONFIG`.
fn default_config(manifest_dir: &Path) -> PathBuf {
    let local = manifest_dir.join("rattlekit.json");
    match manifest_dir.parent().map(|dir| dir.join("rattlekit.json")) {
        Some(parent) if !local.exists() && parent.exists() => parent,
        _ => local,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_prefers_the_crate_then_its_parent() {
        let root = std::env::temp_dir().join(format!("rattlekit-build-{}", std::process::id()));
        let host = root.join("host");
        std::fs::create_dir_all(&host).unwrap();

        // Neither exists: name the crate's own, for the error message.
        assert_eq!(default_config(&host), host.join("rattlekit.json"));
        std::fs::write(root.join("rattlekit.json"), "{}").unwrap();
        assert_eq!(default_config(&host), root.join("rattlekit.json"));
        std::fs::write(host.join("rattlekit.json"), "{}").unwrap();
        assert_eq!(default_config(&host), host.join("rattlekit.json"));

        std::fs::remove_dir_all(&root).unwrap();
    }
}
