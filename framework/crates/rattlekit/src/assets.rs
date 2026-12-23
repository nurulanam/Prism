//! Embedded asset resolution and serving.
//!
//! Assets are served over a custom protocol (`rattlekit://`). The handler is a
//! pure function of the request and the resolver, so it is cheap to test:
//! path traversal is rejected before any lookup, and a file lookup can never
//! leave the configured root.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use percent_encoding::percent_decode_str;

/// The JavaScript bridge injected into every webview.
pub const BRIDGE_JS: &str = include_str!("../../../assets/bridge.js");

/// The shared UI kit (tokens, baseline element styles) an app can copy or
/// serve as its stylesheet. Mirrored at the repo root as `ui/rattlekit.css`.
pub const UI_CSS: &str = include_str!("../ui/rattlekit.css");

/// Directives a custom `csp` can never drop: they close off vectors the app
/// itself never needs (`<base>` hijack, form posts, plugin content).
pub const CSP_BASELINE: &str = "base-uri 'none'; form-action 'none'; object-src 'none'";

/// Builtin strict CSP used when the app config sets no `csp`.
pub const DEFAULT_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'none'; object-src 'none'";

/// The policy to serve: the builtin one when unset, else the configured one
/// with [`CSP_BASELINE`] appended. A directive the custom policy already
/// names is left alone (browsers take the first occurrence).
fn csp(config: &rattlekit_config::config::Config) -> Cow<'_, str> {
    match config.app.security.csp.as_deref() {
        None => Cow::Borrowed(DEFAULT_CSP),
        Some(custom) => {
            let missing: Vec<&str> = CSP_BASELINE
                .split("; ")
                .filter(|directive| {
                    let name = directive.split(' ').next().unwrap_or_default();
                    !custom
                        .split(';')
                        .any(|d| d.trim().split(' ').next() == Some(name))
                })
                .collect();
            if missing.is_empty() {
                Cow::Borrowed(custom)
            } else {
                Cow::Owned(format!("{custom}; {}", missing.join("; ")))
            }
        }
    }
}

/// Canonical roots for `DevDir`, one per configured root. A single global
/// root would be wrong as soon as a second resolver points elsewhere.
static DEV_ROOTS: OnceLock<Mutex<HashMap<PathBuf, Option<PathBuf>>>> = OnceLock::new();

/// Whether an embedded table is sorted by path, the order `generate_context!`
/// emits and `embedded_lookup` relies on.
pub fn embedded_is_sorted(entries: &[(&str, &[u8])]) -> bool {
    entries.windows(2).all(|pair| pair[0].0 <= pair[1].0)
}

/// Look up `rel` in an embedded table by binary search: no index, no lock and
/// no allocation on the request path.
///
/// The table must be sorted by path (`generate_context!` guarantees it, and
/// `Builder::build` rejects a table that is not, see [`embedded_is_sorted`]).
fn embedded_lookup(
    entries: &'static [(&'static str, &'static [u8])],
    rel: &str,
) -> Option<(&'static str, &'static [u8])> {
    let index = entries
        .binary_search_by(|(path, _)| path.strip_prefix('/').unwrap_or(path).cmp(rel))
        .ok()?;
    let (path, data) = entries[index];
    Some((path, data))
}

/// Canonicalize a `DevDir` root, caching only successes. A miss is retried:
/// the root may be created after the first request.
fn dev_root(root: &Path) -> Option<PathBuf> {
    let cache = DEV_ROOTS.get_or_init(Default::default);
    // A poisoned lock still holds a valid map: keep serving from it.
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(Some(canonical)) = cache.get(root) {
        return Some(canonical.clone());
    }
    let canonical = root.canonicalize().ok();
    if canonical.is_some() {
        cache.insert(root.to_path_buf(), canonical.clone());
    }
    canonical
}

/// Where assets come from: bytes embedded in the binary, or a directory on disk.
#[derive(Debug, Clone)]
pub enum AssetResolver {
    /// `(path, contents)` pairs keyed by absolute path such as `/index.html`.
    Embedded(&'static [(&'static str, &'static [u8])]),
    DevDir(PathBuf),
}

/// A request as the webview protocol handler sees it.
#[derive(Debug, Clone)]
pub struct AssetRequest {
    pub method: String,
    pub host: String,
    pub path: String,
}

impl AssetRequest {
    pub fn new(
        method: impl Into<String>,
        host: impl Into<String>,
        path: impl Into<String>,
    ) -> Self {
        Self {
            method: method.into(),
            host: host.into(),
            path: path.into(),
        }
    }
}

/// The response handed back to the webview.
#[derive(Debug, Clone)]
pub struct AssetResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Cow<'static, [u8]>,
}

impl AssetResponse {
    fn plain(status: u16, message: &str) -> Self {
        Self {
            status,
            headers: vec![
                ("Content-Type".into(), "text/plain; charset=utf-8".into()),
                ("X-Content-Type-Options".into(), "nosniff".into()),
            ],
            body: Cow::Owned(message.as_bytes().to_vec()),
        }
    }

    /// Body text, for tests and simple HTML responses.
    pub fn text(&self) -> &str {
        std::str::from_utf8(self.body.as_ref()).unwrap_or("")
    }
}

/// Serve one request from the resolver.
pub fn handle(
    request: &AssetRequest,
    resolver: &AssetResolver,
    config: &rattlekit_config::config::Config,
) -> AssetResponse {
    let head = request.method.eq_ignore_ascii_case("HEAD");
    let mut response = serve(request, resolver, config, !head);
    if head {
        response.body = Cow::Borrowed(&[][..]);
    }
    response
}

/// `include_body` is false for HEAD: the lookup still resolves the path and
/// the headers, but never reads or copies the file contents.
fn serve(
    request: &AssetRequest,
    resolver: &AssetResolver,
    config: &rattlekit_config::config::Config,
    include_body: bool,
) -> AssetResponse {
    if !request.method.eq_ignore_ascii_case("GET") && !request.method.eq_ignore_ascii_case("HEAD") {
        return AssetResponse::plain(405, "method not allowed");
    }
    if !host_is_local(&request.host) {
        return AssetResponse::plain(404, "not found");
    }
    let Some(rel) = sanitize_path(&request.path) else {
        return AssetResponse::plain(404, "not found");
    };

    let embedded = matches!(resolver, AssetResolver::Embedded(_));
    // SPA fallback: an extensionless miss is a client route, so serve
    // index.html. `/api/...` is reserved for backend calls: a miss there is a
    // real 404, and answering with HTML would mask the error. Request headers
    // are not visible here, so the path is the only signal.
    let found = lookup(&rel, resolver, include_body).or_else(|| {
        let last = rel.rsplit('/').next().unwrap_or("");
        let api = rel == "api" || rel.starts_with("api/");
        (!last.contains('.') && !api)
            .then(|| lookup("index.html", resolver, include_body))
            .flatten()
    });
    let Some((path, body)) = found else {
        return AssetResponse::plain(404, "not found");
    };

    let mime = mime_for(&path);
    let html = is_html(&mime);
    let mut response = AssetResponse {
        status: 200,
        headers: vec![
            ("Content-Type".into(), mime.into_owned()),
            ("X-Content-Type-Options".into(), "nosniff".into()),
            (
                "Cache-Control".into(),
                if embedded {
                    // Embedded assets ship unhashed (`main.js`), so an app
                    // update could keep serving stale bytes from the webview
                    // cache. Revalidate every time. No validators are sent,
                    // so a revalidation is a full 200, but the bytes are in
                    // memory and the cost is a memory copy.
                    "no-cache"
                } else {
                    // DevDir files change on disk: never cache them.
                    "no-store"
                }
                .into(),
            ),
        ],
        body,
    };
    if html {
        response
            .headers
            .push(("Content-Security-Policy".into(), csp(config).into()));
    }
    response
}

fn host_is_local(host: &str) -> bool {
    // Tolerate an optional port: "localhost:1234" is still localhost.
    let host = host.rsplit_once(':').map_or(host, |(h, port)| {
        if port.chars().all(|c| c.is_ascii_digit()) {
            h
        } else {
            host
        }
    });
    if cfg!(windows) {
        // The app loads `rattlekit://localhost/` on every platform (app.rs),
        // so accept the plain host on Windows too, next to the conventional
        // `rattlekit.localhost`.
        host.eq_ignore_ascii_case("rattlekit.localhost") || host.eq_ignore_ascii_case("localhost")
    } else {
        host.eq_ignore_ascii_case("localhost")
    }
}

/// Decode once and reject anything that could escape the asset root.
/// Returns the path relative to the root, without a leading slash.
fn sanitize_path(path: &str) -> Option<String> {
    // Query string and fragment are not part of the asset path; strip them
    // before decoding so `app.js?v=1` and `app.js#x` resolve to `app.js`.
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let decoded = percent_decode_str(path).decode_utf8().ok()?;
    let decoded = decoded.into_owned();
    if decoded.contains('\0') || decoded.contains('\\') {
        return None;
    }
    if decoded.is_empty() {
        return Some("index.html".to_string());
    }
    let rel = decoded.strip_prefix('/')?;
    if rel.is_empty() {
        return Some("index.html".to_string());
    }
    // A trailing slash means a directory: serve index.html. `/api/...` is
    // reserved for backend calls (see `serve`), so it is never rewritten: it
    // 404s like `/api` and `/api/x` instead of serving the SPA.
    if rel.ends_with('/') && !rel.starts_with("api/") {
        return Some("index.html".to_string());
    }
    // An empty segment (`//a`, `a//b`) means the path is not a plain relative
    // path: `//a` would otherwise come back absolute. Reject it here so the
    // contract does not depend on the canonicalize check downstream.
    if rel
        .split('/')
        .any(|segment| segment.contains(':') || segment == ".." || segment.is_empty())
    {
        return None;
    }
    Some(rel.to_string())
}

fn lookup(
    rel: &str,
    resolver: &AssetResolver,
    include_body: bool,
) -> Option<(String, Cow<'static, [u8]>)> {
    match resolver {
        AssetResolver::Embedded(entries) => {
            let (path, data) = embedded_lookup(entries, rel)?;
            // Borrowed: the bytes live in the binary, so no copy per request.
            let body = if include_body {
                Cow::Borrowed(data)
            } else {
                Cow::Borrowed(&[][..])
            };
            Some((path.to_string(), body))
        }
        AssetResolver::DevDir(root) => {
            let canonical_root = dev_root(root)?;
            let file = root.join(rel).canonicalize().ok()?;
            if !file.starts_with(&canonical_root) || !file.is_file() {
                return None;
            }
            let body = if include_body {
                Cow::Owned(std::fs::read(&file).ok()?)
            } else {
                Cow::Borrowed(&[][..])
            };
            Some((file.to_string_lossy().into_owned(), body))
        }
    }
}

fn mime_for(path: &str) -> Cow<'static, str> {
    // One explicit map for the asset types an app ships (a hit allocates
    // nothing), mime_guess for the rest (media, archives, other fonts...).
    const KNOWN: &[(&str, &str)] = &[
        ("html", "text/html; charset=utf-8"),
        ("htm", "text/html; charset=utf-8"),
        ("js", "text/javascript; charset=utf-8"),
        ("mjs", "text/javascript; charset=utf-8"),
        ("css", "text/css; charset=utf-8"),
        ("json", "application/json"),
        ("png", "image/png"),
        ("jpg", "image/jpeg"),
        ("jpeg", "image/jpeg"),
        ("svg", "image/svg+xml"),
        ("ico", "image/x-icon"),
        ("wasm", "application/wasm"),
        ("txt", "text/plain; charset=utf-8"),
        ("woff2", "font/woff2"),
    ];
    // The extension comes from the last segment only: a dotted directory
    // (`/v1.2/app`) must not decide the type of an extensionless file.
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name.rsplit_once('.').map_or("", |(_, ext)| ext);
    if let Some(mime) = KNOWN
        .iter()
        .find(|(known, _)| ext.eq_ignore_ascii_case(known))
        .map(|(_, mime)| *mime)
    {
        return Cow::Borrowed(mime);
    }
    Cow::Owned(
        mime_guess::from_ext(&ext.to_ascii_lowercase())
            .first_or_octet_stream()
            .to_string(),
    )
}

fn is_html(mime: &str) -> bool {
    mime.starts_with("text/html")
}

#[cfg(test)]
mod tests {
    use super::*;

    // Sorted by path, as `generate_context!` emits it.
    static EMBEDDED: &[(&str, &[u8])] = &[
        ("/app.js", b"console.log(1)"),
        ("/index.html", b"<html>index</html>"),
        ("/main.js", b"console.log(2)"),
        ("/style.css", b"body{}"),
    ];

    #[test]
    fn ui_kit_ships_the_shared_tokens() {
        for token in [
            "--rk-space-4",
            "--rk-radius-md",
            "--rk-ease",
            "--rk-ink",
            "@media (prefers-color-scheme: dark)",
            "@media (prefers-reduced-motion: reduce)",
        ] {
            assert!(UI_CSS.contains(token), "missing {token}");
        }
        assert!(UI_CSS.trim_end().ends_with('}'), "truncated kit");
    }

    #[test]
    fn binary_search_finds_every_entry_and_nothing_else() {
        assert!(embedded_is_sorted(EMBEDDED));
        for (path, data) in EMBEDDED {
            let rel = path.trim_start_matches('/');
            assert_eq!(
                embedded_lookup(EMBEDDED, rel),
                Some((*path, *data)),
                "{rel}"
            );
        }
        for miss in ["", "app", "app.jss", "zzz.js", "index.htm", "/app.js"] {
            assert_eq!(embedded_lookup(EMBEDDED, miss), None, "{miss:?}");
        }
    }

    #[test]
    fn an_unsorted_table_is_detected() {
        let unsorted: &[(&str, &[u8])] = &[("/b.js", b""), ("/a.js", b"")];
        assert!(!embedded_is_sorted(unsorted));
    }

    fn config(csp: Option<&str>) -> rattlekit_config::config::Config {
        serde_json::from_str(&format!(
            r#"{{"productName":"app","version":"0.0.1","identifier":"com.example.app","app":{{"security":{{"csp":{}}}}}}}"#,
            serde_json::json!(csp)
        ))
        .unwrap()
    }

    fn get(path: &str) -> AssetResponse {
        handle(
            &AssetRequest::new("GET", "localhost", path),
            &AssetResolver::Embedded(EMBEDDED),
            &config(None),
        )
    }

    fn header<'a>(response: &'a AssetResponse, name: &str) -> Option<&'a str> {
        response
            .headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn rejects_traversal() {
        for path in [
            "/../etc/passwd",
            "/%2e%2e/%2e%2e/etc/passwd",
            "/C:/x",
            "/a\\b",
            "/a%00b",
            "/a%5Cb",
        ] {
            assert_eq!(get(path).status, 404, "{path}");
        }
    }

    #[test]
    fn rejects_non_get() {
        let response = handle(
            &AssetRequest::new("POST", "localhost", "/index.html"),
            &AssetResolver::Embedded(EMBEDDED),
            &config(None),
        );
        assert_eq!(response.status, 405);
    }

    #[test]
    fn rejects_foreign_host() {
        let response = handle(
            &AssetRequest::new("GET", "evil.example", "/index.html"),
            &AssetResolver::Embedded(EMBEDDED),
            &config(None),
        );
        assert_eq!(response.status, 404);
    }

    #[test]
    fn embedded_exact_lookup() {
        let response = get("/app.js");
        assert_eq!(response.status, 200);
        assert_eq!(response.text(), "console.log(1)");
        assert_eq!(
            header(&response, "Content-Type"),
            Some("text/javascript; charset=utf-8")
        );
        assert_eq!(header(&response, "Cache-Control"), Some("no-cache"));
        assert_eq!(header(&response, "X-Content-Type-Options"), Some("nosniff"));
        assert_eq!(header(&response, "Content-Security-Policy"), None);
    }

    #[test]
    fn query_string_and_fragment_are_stripped() {
        assert_eq!(get("/app.js?v=1").text(), "console.log(1)");
        assert_eq!(get("/app.js#frag").text(), "console.log(1)");
        assert_eq!(get("/app.js?v=1#frag").text(), "console.log(1)");
        assert_eq!(get("/?v=1").text(), "<html>index</html>");
        assert_eq!(get("/dashboard?v=1").text(), "<html>index</html>");
    }

    #[test]
    fn empty_path_is_index() {
        assert_eq!(get("").text(), "<html>index</html>");
        assert_eq!(get("/").text(), "<html>index</html>");
        assert_eq!(get("/index.html").text(), "<html>index</html>");
    }

    #[test]
    fn spa_fallback() {
        let response = get("/dashboard/settings");
        assert_eq!(response.status, 200);
        assert_eq!(response.text(), "<html>index</html>");
        assert_eq!(get("/missing.js").status, 404);
        // `/api/...` is reserved for backend calls: a miss is a real 404.
        assert_eq!(get("/api/notes").status, 404);
        assert_eq!(get("/api").status, 404);
        // A trailing slash used to rewrite to index.html before the check.
        assert_eq!(get("/api/").status, 404);
        assert_eq!(get("/api/notes/").status, 404);
        assert_eq!(get("/settings").text(), "<html>index</html>");
    }

    #[test]
    fn cache_policy_revalidates_everything_embedded() {
        // Unhashed embedded names: an upgraded binary must revalidate both.
        assert_eq!(
            header(&get("/index.html"), "Cache-Control"),
            Some("no-cache")
        );
        assert_eq!(header(&get("/main.js"), "Cache-Control"), Some("no-cache"));
    }

    #[test]
    fn csp_on_html_only() {
        let index = get("/index.html");
        assert_eq!(header(&index, "Content-Security-Policy"), Some(DEFAULT_CSP));
        assert_eq!(header(&get("/style.css"), "Content-Security-Policy"), None);
        let custom = handle(
            &AssetRequest::new("GET", "localhost", "/index.html"),
            &AssetResolver::Embedded(EMBEDDED),
            &config(Some("default-src 'none'")),
        );
        assert_eq!(
            header(&custom, "Content-Security-Policy"),
            Some("default-src 'none'; base-uri 'none'; form-action 'none'; object-src 'none'")
        );
    }

    #[test]
    fn custom_csp_keeps_the_baseline_without_duplicating_it() {
        // A policy that narrows everything still cannot drop the baseline.
        let handle_index = |csp: &str| {
            handle(
                &AssetRequest::new("GET", "localhost", "/index.html"),
                &AssetResolver::Embedded(EMBEDDED),
                &config(Some(csp)),
            )
        };
        assert_eq!(
            header(&handle_index("default-src *"), "Content-Security-Policy"),
            Some("default-src *; base-uri 'none'; form-action 'none'; object-src 'none'")
        );
        // Directives the policy already sets are kept as written.
        let own = "base-uri 'self'; form-action 'self'; object-src 'none'";
        assert_eq!(
            header(&handle_index(own), "Content-Security-Policy"),
            Some(own)
        );
    }

    #[test]
    fn mime_map() {
        assert_eq!(mime_for("/x.html"), "text/html; charset=utf-8");
        assert_eq!(mime_for("/x.HTM"), "text/html; charset=utf-8");
        assert_eq!(mime_for("/x.mjs"), "text/javascript; charset=utf-8");
        assert_eq!(mime_for("/x.css"), "text/css; charset=utf-8");
        assert_eq!(mime_for("/x.json"), "application/json");
        assert_eq!(mime_for("/x.png"), "image/png");
        assert_eq!(mime_for("/x.jpeg"), "image/jpeg");
        assert_eq!(mime_for("/x.svg"), "image/svg+xml");
        assert_eq!(mime_for("/x.ico"), "image/x-icon");
        assert_eq!(mime_for("/x.wasm"), "application/wasm");
        assert_eq!(mime_for("/x.txt"), "text/plain; charset=utf-8");
        assert_eq!(mime_for("/x.woff2"), "font/woff2");
        assert_eq!(mime_for("/x.bin"), "application/octet-stream");
    }

    #[test]
    fn mime_uses_last_segment_only() {
        // A dotted directory must not decide the type of its files.
        assert_eq!(mime_for("/v1.2/app"), "application/octet-stream");
        assert_eq!(mime_for("/v1.2/app.js"), "text/javascript; charset=utf-8");
    }

    #[test]
    fn embedded_body_is_borrowed() {
        let response = get("/app.js");
        assert!(matches!(response.body, Cow::Borrowed(_)));
        let dev = std::env::temp_dir().join(format!("rattlekit-assets-cow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dev);
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::write(dev.join("index.html"), "<html>dev</html>").unwrap();
        let response = handle(
            &AssetRequest::new("GET", "localhost", "/index.html"),
            &AssetResolver::DevDir(dev.clone()),
            &config(None),
        );
        assert!(matches!(response.body, Cow::Owned(_)));
        std::fs::remove_dir_all(&dev).unwrap();
    }

    #[test]
    fn embedded_tables_resolve_independently() {
        static OTHER: &[(&str, &[u8])] = &[
            ("/app.js", b"other.js"),
            ("/index.html", b"<html>other</html>"),
        ];
        let request = |table: &'static [(&'static str, &'static [u8])], path: &str| {
            handle(
                &AssetRequest::new("GET", "localhost", path),
                &AssetResolver::Embedded(table),
                &config(None),
            )
            .text()
            .to_string()
        };
        assert_eq!(request(EMBEDDED, "/app.js"), "console.log(1)");
        assert_eq!(request(OTHER, "/app.js"), "other.js");
        assert_eq!(request(EMBEDDED, "/app.js"), "console.log(1)");
        assert_eq!(request(OTHER, "/index.html"), "<html>other</html>");
        assert_eq!(request(EMBEDDED, "/index.html"), "<html>index</html>");
    }

    #[test]
    fn head_has_no_body() {
        let response = handle(
            &AssetRequest::new("HEAD", "localhost", "/app.js"),
            &AssetResolver::Embedded(EMBEDDED),
            &config(None),
        );
        assert_eq!(response.status, 200);
        assert_eq!(
            header(&response, "Content-Type"),
            Some("text/javascript; charset=utf-8")
        );
        assert_eq!(header(&response, "Cache-Control"), Some("no-cache"));
        assert!(response.body.is_empty());
    }

    #[test]
    fn dev_dir_serves_inside_root_only() {
        let root = std::env::temp_dir().join(format!("rattlekit-assets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("nested")).unwrap();
        std::fs::write(root.join("index.html"), "<html>dev</html>").unwrap();
        std::fs::write(root.join("nested/app.css"), "a{}").unwrap();
        std::fs::write(root.join("secret.txt"), "secret").unwrap();
        let resolver = AssetResolver::DevDir(root.clone());
        let request = |path: &str| {
            handle(
                &AssetRequest::new("GET", "localhost", path),
                &resolver,
                &config(None),
            )
        };

        let css = request("/nested/app.css");
        assert_eq!(css.status, 200);
        assert_eq!(header(&css, "Cache-Control"), Some("no-store"));
        assert_eq!(
            header(&css, "Content-Type"),
            Some("text/css; charset=utf-8")
        );
        assert_eq!(request("/nope/deep").text(), "<html>dev</html>");
        assert_eq!(request("/../secret.txt").status, 404);

        // A symlink inside the root that points outside it escapes the join,
        // so canonicalize + starts_with must reject it.
        let outside =
            std::env::temp_dir().join(format!("rattlekit-assets-outside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("leak.txt"), "leak").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("leak.txt"), root.join("link.txt")).unwrap();
            assert_eq!(request("/link.txt").status, 404);
        }

        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }

    #[test]
    fn dev_dir_caches_each_root_separately() {
        let base =
            std::env::temp_dir().join(format!("rattlekit-assets-roots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let first = base.join("first");
        let second = base.join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(first.join("index.html"), "<html>first</html>").unwrap();
        std::fs::write(second.join("index.html"), "<html>second</html>").unwrap();

        let request = |root: &Path| {
            handle(
                &AssetRequest::new("GET", "localhost", "/index.html"),
                &AssetResolver::DevDir(root.to_path_buf()),
                &config(None),
            )
            .text()
            .to_string()
        };
        assert_eq!(request(&first), "<html>first</html>");
        // A second root must not reuse the first root's canonical path.
        assert_eq!(request(&second), "<html>second</html>");
        assert_eq!(request(&first), "<html>first</html>");

        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn dev_root_appearing_later_is_served() {
        // A root missing on the first request must not be cached as a 404.
        let root = std::env::temp_dir().join(format!(
            "rattlekit-assets-late-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let request = || {
            handle(
                &AssetRequest::new("GET", "localhost", "/index.html"),
                &AssetResolver::DevDir(root.clone()),
                &config(None),
            )
        };
        assert_eq!(request().status, 404);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("index.html"), "<html>late</html>").unwrap();
        assert_eq!(request().text(), "<html>late</html>");
        std::fs::remove_dir_all(&root).unwrap();
    }

    fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                out.extend(walk(&path));
            } else {
                out.push(path);
            }
        }
        out
    }

    // The tests above check the code against what I expected it to do. These
    // check it against an independent oracle, std's path components, so a
    // wrong shared assumption fails here instead.

    fn sample_paths() -> Vec<String> {
        let alphabet = [
            "a", ".", "/", "/", "%2e", "..", ":", "\\\\", "\\0", "?", "#", "%2F", "%00", "v1.2",
        ];
        let mut out = vec![String::new()];
        let mut frontier = vec![String::new()];
        for _ in 0..3 {
            let mut next = Vec::new();
            for base in &frontier {
                for piece in alphabet {
                    next.push(format!("{base}{piece}"));
                }
            }
            out.extend(next.iter().cloned());
            frontier = next;
        }
        out
    }

    #[test]
    fn sanitized_paths_never_escape() {
        for input in sample_paths() {
            let Some(rel) = sanitize_path(&input) else {
                continue;
            };
            assert!(!rel.starts_with('/'), "{input:?} -> {rel:?}");
            let oracle = rel == "."
                || std::path::Path::new(&rel)
                    .components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)));
            assert!(oracle, "{input:?} -> {rel:?} is not all Normal components");
        }
    }

    #[test]
    fn dev_dir_serves_exactly_the_files_inside_root() {
        let root =
            std::env::temp_dir().join(format!("rattlekit-assets-oracle-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        for f in ["index.html", "a/x.js", "a/b/y.css"] {
            std::fs::write(root.join(f), "ok").unwrap();
        }
        let resolver = AssetResolver::DevDir(root.clone());
        let canonical_root = root.canonicalize().unwrap();
        for input in sample_paths() {
            let url = format!("/{input}");
            let response = handle(
                &AssetRequest::new("GET", "localhost", &url),
                &resolver,
                &config(None),
            );
            if response.status != 200 {
                continue;
            }
            // Oracle on the bytes: the body must be one of the files inside
            // the root (a directory resolves to its index.html). The file list
            // is resolved independently of the framework code.
            let mut allowed: Vec<Vec<u8>> = Vec::new();
            for entry in walk(&canonical_root) {
                allowed.push(std::fs::read(entry).unwrap());
            }
            assert!(
                allowed
                    .iter()
                    .any(|file| file.as_slice() == response.body.as_ref()),
                "{input:?} returned bytes that are not a file under the root"
            );
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
