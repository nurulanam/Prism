// Copyright 2026 The Prism Authors. GPL-3.0-or-later.
//
//! The `prism://` pages Prism serves to its own webviews: new tab, shield
//! dashboard, settings and the lock screen. Pages are embedded at compile
//! time from `ui/` and served with a per-webview token: a random page can
//! call the bridge only if it holds the token, which is injected only into
//! pages Prism itself serves — never into fetched web content.

use rattlekit_runtime::{AssetRequest, AssetResponse, CustomProtocol};
use std::borrow::Cow;
use std::sync::Arc;

const NEWTAB_HTML: &str = include_str!("../../ui/newtab.html");
const SHIELD_HTML: &str = include_str!("../../ui/shield.html");
const SETTINGS_HTML: &str = include_str!("../../ui/settings.html");
const LOCK_HTML: &str = include_str!("../../ui/lock.html");
const THEME_CSS: &str = include_str!("../../ui/prism.css");
const BRIDGE_JS: &str = include_str!("../../ui/prism-bridge.js");

/// 128-bit random hex token for one webview's pages.
pub fn new_token() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("system RNG is always available");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The `prism://` protocol for one webview, with that webview's token baked
/// into every page it serves. Pages never get the token any other way, and
/// fetched web content is served from http(s), not here.
pub fn protocol_for(token: &str) -> CustomProtocol {
    let token = token.to_string();
    CustomProtocol {
        name: "prism".into(),
        handler: Arc::new(move |request: AssetRequest| serve(&request.uri, &token)),
    }
}

/// Serves one `prism://localhost/<path>` request with the token injected.
fn serve(uri: &str, token: &str) -> AssetResponse {
    let path = uri
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/'))
        .map(|(_, path)| path.split(['?', '#']).next().unwrap_or(""))
        .unwrap_or("");
    let bootstrap = format!(
        "<script>window.__PRISM_TOKEN__=\"{}\";</script>",
        token.replace('\\', "\\\\").replace('"', "\\\"")
    );
    let (mime, body): (&str, Cow<'static, str>) = match path {
        "newtab" | "newtab.html" => ("text/html; charset=utf-8", Cow::Borrowed(NEWTAB_HTML)),
        "shield" | "shield.html" => ("text/html; charset=utf-8", Cow::Borrowed(SHIELD_HTML)),
        "settings" | "settings.html" => ("text/html; charset=utf-8", Cow::Borrowed(SETTINGS_HTML)),
        "lock" | "lock.html" => ("text/html; charset=utf-8", Cow::Borrowed(LOCK_HTML)),
        "prism.css" => ("text/css; charset=utf-8", Cow::Borrowed(THEME_CSS)),
        "prism-bridge.js" => ("application/javascript; charset=utf-8", Cow::Borrowed(BRIDGE_JS)),
        _ => return not_found(),
    };
    let with_token = if mime.starts_with("text/html") {
        inject_after_head(&body, &bootstrap)
    } else {
        body.into_owned()
    };
    AssetResponse {
        status: 200,
        headers: vec![("Content-Type".to_string(), mime.to_string())],
        body: Cow::Owned(with_token.into_bytes()),
    }
}

/// Injects the token bootstrap as the first thing inside `<head>` (or
/// prepends it when the page has none — the pages always do).
fn inject_after_head(html: &str, bootstrap: &str) -> String {
    match html.find("<head>") {
        Some(at) => format!(
            "{}<head>{}{}",
            &html[..at],
            bootstrap,
            &html[at + "<head>".len()..]
        ),
        None => format!("{bootstrap}{html}"),
    }
}

fn not_found() -> AssetResponse {
    AssetResponse {
        status: 404,
        headers: vec![("Content-Type".to_string(), "text/plain".to_string())],
        body: Cow::Borrowed(b"not found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_pages_with_token_injected() {
        let response = serve("prism://localhost/newtab", "tok123");
        assert_eq!(response.status, 200);
        let body = String::from_utf8(response.body.to_vec()).unwrap();
        assert!(body.contains("window.__PRISM_TOKEN__=\"tok123\""));
        assert!(body.contains("<head>"));
        // Other pages and assets resolve too.
        assert_eq!(serve("prism://localhost/lock", "t").status, 200);
        assert_eq!(serve("prism://localhost/prism.css", "t").status, 200);
        assert_eq!(serve("prism://localhost/prism-bridge.js", "t").status, 200);
        assert_eq!(serve("prism://localhost/nope", "t").status, 404);
        // Token escaping: a token cannot break out of the script string.
        let body = String::from_utf8(serve("prism://localhost/newtab", "a\"b").body.to_vec()).unwrap();
        assert!(body.contains("a\\\"b"));
    }
}
