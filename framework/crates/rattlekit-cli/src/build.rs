//! Production build command.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::dev::{ensure_backend, exit_like, Error};
use crate::info::{load_config, require_frontend, require_tool, run_hook};

const RUST_INSTALL: &str = "https://rustup.rs";

/// Build the app for release.
pub fn run() -> Result<(), Error> {
    let (config_path, config) = load_config()?;
    let project = config_path.parent().unwrap_or(Path::new("."));
    let host = project.join("host");

    require_tool(
        "Rust toolchain",
        "cargo",
        "to build the host runtime and the app",
        RUST_INSTALL,
    )?;
    ensure_backend(project)?;

    // Only `dev` reads `devUrl`: say so instead of silently ignoring it.
    if config
        .build
        .dev_url
        .as_deref()
        .is_some_and(|url| !url.is_empty())
    {
        eprintln!(
            "rattlekit: warning: `build.devUrl` is ignored by `rattlekit build`: it is only used by `rattlekit dev` (the release app embeds `build.frontendDist`)"
        );
    }

    run_hook(
        &config.build.before_build_command,
        "beforeBuildCommand",
        project,
    )?;
    // A release build embeds `frontendDist`: without it the app serves 404s.
    // Checked after the hook, which is what builds it in bundler projects.
    require_frontend(&config_path, &config)?;

    let failed = |e| format!("failed to run `cargo build` in `{}`: {e}", host.display());
    // Cargo's messages name the binary it wrote, whatever the package name,
    // target directory or platform; diagnostics still render on stderr.
    let mut child = Command::new("cargo")
        .args([
            "build",
            "--release",
            "--message-format=json-render-diagnostics",
        ])
        .current_dir(&host)
        .env("RATTLEKIT_CONFIG", &config_path)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(failed)?;
    let mut binaries = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines() {
            binaries.extend(executable(&line.map_err(failed)?));
        }
    }
    exit_like(child.wait().map_err(failed)?, "cargo build --release")?;

    for binary in binaries {
        println!("built {binary}");
    }
    Ok(())
}

/// The path of the executable one line of cargo's JSON output reports, if any.
/// Libraries and build scripts report none, or are not of kind `bin`.
fn executable(line: &str) -> Option<String> {
    let message: serde_json::Value = serde_json::from_str(line).ok()?;
    let is_bin = message["target"]["kind"]
        .as_array()?
        .iter()
        .any(|kind| kind == "bin");
    let path = message["executable"].as_str()?;
    is_bin.then(|| path.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn executable_reports_binaries_only() {
        let bin = r#"{"reason":"compiler-artifact","target":{"kind":["bin"]},"executable":"/t/release/demo-host"}"#;
        assert_eq!(executable(bin), Some("/t/release/demo-host".into()));
        let lib = r#"{"reason":"compiler-artifact","target":{"kind":["lib"]},"executable":null}"#;
        assert_eq!(executable(lib), None);
        assert_eq!(executable(r#"{"reason":"build-finished"}"#), None);
        assert_eq!(executable("not json"), None);
    }
}
