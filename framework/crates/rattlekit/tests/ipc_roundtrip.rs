//! Drives the IPC parse -> ACL -> dispatch -> format path through a built
//! `App`, without a webview.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use rattlekit::app::Context;
use rattlekit::ipc::{dispatch, handle_raw, Invoke, InvokeError, InvokeResponse};
use rattlekit::Builder;
use rattlekit_config::config::Config;
use serde_json::{json, Value};

static ASSETS: &[(&str, &[u8])] = &[("/index.html", b"<html></html>")];

fn context(config: &str) -> Context {
    let config: Config = serde_json::from_str(config).unwrap();
    Context::new(config, ASSETS, &[])
}

/// A capabilities directory holding `default.json` (referenced as
/// `"default"`), which allows `echo` and `fail` in the `main` window.
fn capabilities_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rattlekit-caps-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("default.json"),
        r#"{"identifier":"default","windows":["main"],"permissions":["allow-echo","allow-fail","core:default"]}"#,
    )
    .unwrap();
    dir
}

fn app_config(security: &str) -> String {
    format!(
        r#"{{"productName":"t","version":"0.0.1","identifier":"com.example.t","app":{{"security":{security}}}}}"#
    )
}

fn handler(invoke: Invoke) -> InvokeResponse {
    match invoke.command() {
        "echo" => Ok(invoke.payload().clone()),
        "fail" => Err(InvokeError::Backend),
        _ => Err(InvokeError::CommandNotFound),
    }
}

#[test]
fn ipc_roundtrip_through_app() {
    let caps = capabilities_dir("roundtrip");
    let app = Builder::new()
        .invoke_handler(handler)
        .capabilities_dir(&caps)
        .build(context(&app_config(r#"{"capabilities":["default"]}"#)))
        .unwrap();

    let raw = r#"{"id":7,"command":"echo","payload":{"nested":[1,"two"]}}"#;
    let response = handle_raw(app.invoke_handler(), raw).unwrap();
    assert_eq!(
        response,
        r#"window.__RATTLEKIT__.resolve(7, true, JSON.parse("{\"nested\":[1,\"two\"]}"))"#
    );

    // The response script is JS with a JSON payload: the payload parses back.
    let payload = response
        .split_once(", true, JSON.parse(")
        .and_then(|(_, rest)| rest.strip_suffix("))"))
        .unwrap();
    let payload: String = serde_json::from_str(payload).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&payload).unwrap(),
        json!({"nested": [1, "two"]})
    );

    let err = handle_raw(
        app.invoke_handler(),
        r#"{"id":8,"command":"fail","payload":null}"#,
    )
    .unwrap();
    assert_eq!(
        err,
        r#"window.__RATTLEKIT__.resolve(8, false, JSON.parse("{\"code\":\"backend_error\",\"error\":\"backend error\"}"))"#
    );

    let missing = handle_raw(
        app.invoke_handler(),
        r#"{"id":9,"command":"nope","payload":null}"#,
    )
    .unwrap();
    assert_eq!(
        missing,
        r#"window.__RATTLEKIT__.resolve(9, false, JSON.parse("{\"code\":\"command_not_found\",\"error\":\"command not found\"}"))"#
    );

    // Malformed envelopes get no response, unless they name an id: then the
    // frontend promise is settled with an error instead of hanging.
    assert_eq!(handle_raw(app.invoke_handler(), "{not json"), None);
    assert_eq!(
        handle_raw(app.invoke_handler(), r#"{"id":1,"command":"echo"}"#).unwrap(),
        r#"window.__RATTLEKIT__.resolve(1, false, JSON.parse("{\"code\":\"invalid_request\",\"error\":\"invalid message\"}"))"#
    );

    // Oversized messages are rejected the same way.
    let oversized = format!(
        r#"{{"id":10,"command":"echo","payload":"{}"}}"#,
        "x".repeat(rattlekit::ipc::MAX_MESSAGE_BYTES)
    );
    assert_eq!(
        handle_raw(app.invoke_handler(), &oversized).unwrap(),
        r#"window.__RATTLEKIT__.resolve(10, false, JSON.parse("{\"code\":\"message_too_large\",\"error\":\"message too large\"}"))"#
    );
    std::fs::remove_dir_all(&caps).unwrap();
}

#[test]
fn default_handler_denies_everything() {
    let app = Builder::new().build(context(&app_config("{}"))).unwrap();
    let raw = r#"{"id":1,"command":"anything","payload":null}"#;
    assert_eq!(
        handle_raw(app.invoke_handler(), raw).unwrap(),
        r#"window.__RATTLEKIT__.resolve(1, false, JSON.parse("{\"code\":\"command_not_found\",\"error\":\"command not found\"}"))"#
    );
}

#[test]
fn acl_denies_a_command_before_it_reaches_the_handler() {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let app = Builder::new()
        .invoke_handler(move |invoke: Invoke| {
            counted.fetch_add(1, Ordering::SeqCst);
            handler(invoke)
        })
        .build(context(&app_config(
            r#"{"capabilities":[{"identifier":"main","windows":["main"],"permissions":["allow-echo"]}]}"#,
        )))
        .unwrap();

    // Allowed in the window the capability names.
    assert_eq!(
        dispatch(
            app.invoke_handler(),
            app.acl(),
            "main",
            r#"{"id":1,"command":"echo","payload":1}"#
        )
        .unwrap(),
        r#"window.__RATTLEKIT__.resolve(1, true, JSON.parse("1"))"#
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    // Not listed: denied without running the handler.
    assert_eq!(
        dispatch(
            app.invoke_handler(),
            app.acl(),
            "main",
            r#"{"id":2,"command":"fail","payload":null}"#
        )
        .unwrap(),
        r#"window.__RATTLEKIT__.resolve(2, false, JSON.parse("{\"code\":\"command_not_found\",\"error\":\"command not found\"}"))"#
    );
    // Listed, but for another window: denied without running the handler.
    assert_eq!(
        dispatch(
            app.invoke_handler(),
            app.acl(),
            "hud",
            r#"{"id":3,"command":"echo","payload":1}"#
        )
        .unwrap(),
        r#"window.__RATTLEKIT__.resolve(3, false, JSON.parse("{\"code\":\"command_not_found\",\"error\":\"command not found\"}"))"#
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn builder_without_capabilities_allows_nothing() {
    let app = Builder::new()
        .invoke_handler(handler)
        .build(context(&app_config("{}")))
        .unwrap();
    assert!(!app.acl().resolve("main", "echo"));
    assert_eq!(
        dispatch(
            app.invoke_handler(),
            app.acl(),
            "main",
            r#"{"id":1,"command":"echo","payload":null}"#
        )
        .unwrap(),
        r#"window.__RATTLEKIT__.resolve(1, false, JSON.parse("{\"code\":\"command_not_found\",\"error\":\"command not found\"}"))"#
    );
}

#[test]
fn two_apps_in_one_process_each_see_their_own_state() {
    struct Name(&'static str);
    fn whoami(invoke: Invoke) -> InvokeResponse {
        Ok(json!({ "name": invoke.manager().state::<Name>().0 }))
    }
    let app = |name: &'static str| {
        Builder::new()
            .manage(Name(name))
            .invoke_handler(whoami)
            .build(context(&app_config("{}")))
            .unwrap()
    };
    let first = app("first");
    let second = app("second");
    let raw = r#"{"id":1,"command":"whoami","payload":null}"#;
    assert_eq!(
        handle_raw(first.invoke_handler(), raw).unwrap(),
        r#"window.__RATTLEKIT__.resolve(1, true, JSON.parse("{\"name\":\"first\"}"))"#
    );
    // The second app must not see the first one's manager.
    assert_eq!(
        handle_raw(second.invoke_handler(), raw).unwrap(),
        r#"window.__RATTLEKIT__.resolve(1, true, JSON.parse("{\"name\":\"second\"}"))"#
    );
}

#[test]
fn managed_state_is_reachable_from_a_command() {
    struct Greeting(&'static str);

    // The handler captures a clone of the store the app holds: one shared
    // handle, so a read in the command sees what was inserted before build.
    let state = rattlekit::Manager::new();
    state.add_state(Greeting("hello from state"));
    let app = Builder::new()
        .manager(state.clone())
        .invoke_handler(move |_invoke: Invoke| {
            let greeting = state.state::<Greeting>();
            Ok(json!({ "message": greeting.0 }))
        })
        .build(context(&app_config(
            r#"{"capabilities":[{"identifier":"main","windows":["main"],"permissions":["allow-read"]}]}"#,
        )))
        .unwrap();

    assert_eq!(
        dispatch(
            app.invoke_handler(),
            app.acl(),
            "main",
            r#"{"id":1,"command":"read","payload":null}"#
        )
        .unwrap(),
        r#"window.__RATTLEKIT__.resolve(1, true, JSON.parse("{\"message\":\"hello from state\"}"))"#
    );
}
