//! Capabilities embedded by `generate_context!` are used without any
//! capability file on disk, so a bundled app works outside its project dir.

use rattlekit::app::Context;
use rattlekit::ipc::{Invoke, InvokeResponse};
use rattlekit::Builder;
use rattlekit_config::config::Config;

static ASSETS: &[(&str, &[u8])] = &[("/index.html", b"<html></html>")];
static CAPABILITIES: &[(&str, &str)] = &[(
    "capabilities/default",
    r#"{"identifier":"default","windows":["main"],"permissions":["allow-echo"]}"#,
)];

fn context(config: &str, capabilities: &'static [(&'static str, &'static str)]) -> Context {
    let config: Config = serde_json::from_str(config).unwrap();
    Context::new(config, ASSETS, capabilities)
}

fn config() -> &'static str {
    r#"{"productName":"t","version":"0.0.1","identifier":"com.example.t",
        "app":{"security":{"capabilities":["default"]}}}"#
}

fn handler(invoke: Invoke) -> InvokeResponse {
    match invoke.command() {
        "echo" => Ok(invoke.payload().clone()),
        _ => Err(rattlekit::ipc::InvokeError::CommandNotFound),
    }
}

#[test]
fn embedded_capability_allows_its_command_without_disk_files() {
    // No capabilities dir exists in cwd, and no override is set.
    let app = Builder::new()
        .invoke_handler(handler)
        .build(context(config(), CAPABILITIES))
        .unwrap();
    assert!(app.acl().resolve("main", "echo"));
    assert!(!app.acl().resolve("main", "other"));
}

#[test]
fn missing_embedded_reference_is_an_error_naming_it() {
    let err = Builder::new()
        .build(context(config(), &[]))
        .err()
        .expect("a missing embedded capability must fail");
    assert!(err.to_string().contains("default"), "{err}");
}

#[test]
fn explicit_capabilities_dir_wins_over_embedded() {
    let dir = std::env::temp_dir().join(format!("rattlekit-embedded-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("default.json"),
        r#"{"identifier":"default","windows":["main"],"permissions":["allow-disk"]}"#,
    )
    .unwrap();
    let app = Builder::new()
        .capabilities_dir(&dir)
        .build(context(config(), CAPABILITIES))
        .unwrap();
    assert!(app.acl().resolve("main", "disk"));
    assert!(!app.acl().resolve("main", "echo"));
    std::fs::remove_dir_all(&dir).unwrap();
}
