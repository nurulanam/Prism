//! End-to-end checks of the `rattlekit://` asset handler against a real directory.

use std::path::{Path, PathBuf};

use rattlekit::assets::{handle, AssetRequest, AssetResolver, DEFAULT_CSP};
use rattlekit_config::config::Config;

fn config() -> Config {
    serde_json::from_str(r#"{"productName":"t","version":"0.0.1","identifier":"com.example.t"}"#)
        .unwrap()
}

fn fixture(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("rattlekit-it-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("nested")).unwrap();
    std::fs::write(root.join("index.html"), "<html>index</html>").unwrap();
    std::fs::write(root.join("nested/app.css"), "body{}").unwrap();
    std::fs::write(root.join("data.json"), r#"{"a":1}"#).unwrap();
    root
}

fn get(root: &Path, path: &str) -> rattlekit::assets::AssetResponse {
    handle(
        &AssetRequest::new("GET", "localhost", path),
        &AssetResolver::DevDir(root.to_path_buf()),
        &config(),
    )
}

fn header<'a>(response: &'a rattlekit::assets::AssetResponse, name: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

#[test]
fn dev_dir_serves_and_contains() {
    let root = fixture("serve");
    let outside = root
        .parent()
        .unwrap()
        .join(format!("rattlekit-it-secret-{}.txt", std::process::id()));
    std::fs::write(&outside, "secret").unwrap();

    let index = get(&root, "/");
    assert_eq!(index.status, 200);
    assert_eq!(index.text(), "<html>index</html>");
    assert_eq!(
        header(&index, "Content-Type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(header(&index, "Content-Security-Policy"), Some(DEFAULT_CSP));

    let css = get(&root, "/nested/app.css");
    assert_eq!(css.status, 200);
    assert_eq!(css.text(), "body{}");
    assert_eq!(header(&css, "Cache-Control"), Some("no-store"));
    assert_eq!(header(&css, "Content-Security-Policy"), None);

    // SPA fallback for extensionless misses, 404 for real misses.
    assert_eq!(
        get(&root, "/dashboard/settings").text(),
        "<html>index</html>"
    );
    assert_eq!(get(&root, "/missing.js").status, 404);

    // Traversal never reaches a file outside the root.
    let name = outside.file_name().unwrap().to_string_lossy();
    for path in [
        format!("/../{name}"),
        format!("/%2e%2e/{name}"),
        format!("/nested/../../{name}"),
    ] {
        assert_eq!(get(&root, &path).status, 404, "{path}");
    }
    for path in [
        "/../etc/passwd",
        "/%2e%2e/%2e%2e/etc/passwd",
        "/C:/x",
        "/a\\b",
        "/a%00b",
    ] {
        assert_eq!(get(&root, path).status, 404, "{path}");
    }

    std::fs::remove_dir_all(&root).unwrap();
    std::fs::remove_file(&outside).unwrap();
}

#[test]
fn wrong_host_and_method_rejected() {
    let root = fixture("reject");
    let resolver = AssetResolver::DevDir(root.clone());
    let foreign = handle(
        &AssetRequest::new("GET", "evil.example", "/index.html"),
        &resolver,
        &config(),
    );
    assert_eq!(foreign.status, 404);
    let post = handle(
        &AssetRequest::new("POST", "localhost", "/index.html"),
        &resolver,
        &config(),
    );
    assert_eq!(post.status, 405);
    std::fs::remove_dir_all(&root).unwrap();
}
