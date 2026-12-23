//! End-to-end test of `#[rattlekit::command]` with `generate_handler!`:
//! typed functions, a JSON payload, and the error mapping.

use rattlekit::acl::Acl;
use rattlekit::command;
use rattlekit::ipc::{dispatch, handle_raw, Invoke};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[command]
fn add(a: u32, b: u32) -> Result<u32, String> {
    Ok(a + b)
}

#[command]
fn ping() -> Result<&'static str, String> {
    Ok("pong")
}

#[command]
fn inc(n: u32) -> Result<u32, String> {
    Ok(n + 1)
}

#[command]
fn maybe(flag: Option<bool>) -> Result<String, String> {
    Ok(format!("{flag:?}"))
}

#[command]
fn total(values: Vec<u32>) -> Result<u32, String> {
    Ok(values.iter().sum())
}

#[derive(Deserialize)]
struct Note {
    title: String,
}

// A single struct argument that should BE the payload: the bare note object.
#[command(payload = "arg")]
fn save(note: Note) -> Result<String, String> {
    if note.title.is_empty() {
        return Err("title is empty".to_string());
    }
    Ok(note.title)
}

// One argument, object shape by default: the note is a `note` field.
#[command]
fn wrap(note: Note) -> Result<String, String> {
    Ok(note.title)
}

#[derive(Debug, Error, Serialize)]
#[error("note not found")]
struct NotFound;

#[command(code = "note_not_found")]
fn load(_id: String) -> Result<String, NotFound> {
    Err(NotFound)
}

// Same short name as `NotFound`, different module: only the override tells them apart.
#[command]
fn load_plain(_id: String) -> Result<String, NotFound> {
    Err(NotFound)
}

/// The error type of a one-argument alias is invisible to the macro; the
/// `code` attribute is how such a command names its error.
#[command(code = "alias_error")]
fn from_alias() -> rattlekit::Result<&'static str> {
    Ok("via alias")
}

#[command(window)]
fn whoami(window: &str) -> Result<String, String> {
    Ok(window.to_string())
}

#[command(window)]
fn whoami_owned(window: String) -> Result<String, String> {
    Ok(format!("owned:{window}"))
}

#[command(raw, window)]
fn whoami_raw(window: &str, invoke: Invoke) -> rattlekit::ipc::InvokeResponse {
    Ok(serde_json::json!(format!("{window}:{}", invoke.command())))
}

fn handler() -> impl Fn(Invoke) -> rattlekit::InvokeResponse + Send + Sync + 'static {
    rattlekit::generate_handler![
        add,
        ping,
        inc,
        maybe,
        total,
        save,
        wrap,
        load,
        load_plain,
        from_alias,
        whoami,
        whoami_owned,
        whoami_raw
    ]
}

fn call(raw: &str) -> String {
    handle_raw(&handler(), raw).unwrap()
}

/// An allowlist granting `commands` in every window.
fn acl_for(commands: &[&str]) -> Acl {
    let permissions: Vec<String> = commands.iter().map(|c| format!("\"allow-{c}\"")).collect();
    let config: rattlekit_config::config::Config = serde_json::from_str(&format!(
        r#"{{"productName":"t","version":"0.0.1","identifier":"com.example.t",
            "app":{{"security":{{"capabilities":[
                {{"identifier":"test","windows":["*"],"permissions":[{}]}}
            ]}}}}}}"#,
        permissions.join(",")
    ))
    .unwrap();
    Acl::from_config(&config, std::path::Path::new(".")).unwrap()
}

#[test]
fn the_function_keeps_its_name_and_is_callable_as_rust() {
    // `add` is the user's function, not the IPC wrapper.
    assert_eq!(add(2, 3), Ok(5));
    assert_eq!(ping(), Ok("pong"));
    assert_eq!(inc(41), Ok(42));
}

#[test]
fn multi_arg_command_gets_an_object_payload() {
    assert_eq!(
        call(r#"{"id":1,"command":"add","payload":{"a":2,"b":3}}"#),
        r#"window.__RATTLEKIT__.resolve(1, true, JSON.parse("5"))"#
    );
}

#[test]
fn no_arg_command_ignores_the_payload() {
    assert_eq!(
        call(r#"{"id":2,"command":"ping","payload":null}"#),
        r#"window.__RATTLEKIT__.resolve(2, true, JSON.parse("\"pong\""))"#
    );
}

#[test]
fn no_arg_command_ignores_a_non_null_payload() {
    assert_eq!(
        call(r#"{"id":7,"command":"ping","payload":{"ignored":true}}"#),
        r#"window.__RATTLEKIT__.resolve(7, true, JSON.parse("\"pong\""))"#
    );
}

#[test]
fn single_struct_arg_with_payload_arg_is_the_payload() {
    assert_eq!(
        call(r#"{"id":3,"command":"save","payload":{"title":"hello"}}"#),
        r#"window.__RATTLEKIT__.resolve(3, true, JSON.parse("\"hello\""))"#
    );
}

#[test]
fn single_struct_arg_is_an_object_field_by_default() {
    assert_eq!(
        call(r#"{"id":18,"command":"wrap","payload":{"note":{"title":"wrapped"}}}"#),
        r#"window.__RATTLEKIT__.resolve(18, true, JSON.parse("\"wrapped\""))"#
    );
    // The bare struct is not the `note` field.
    let response = call(r#"{"id":19,"command":"wrap","payload":{"title":"wrapped"}}"#);
    assert!(response.contains("invalid payload"), "{response}");
    assert!(response.contains("unknown field `title`"), "{response}");
    assert!(response.contains("expected `note`"), "{response}");
}

#[test]
fn single_primitive_arg_is_an_object_field() {
    assert_eq!(
        call(r#"{"id":8,"command":"inc","payload":{"n":41}}"#),
        r#"window.__RATTLEKIT__.resolve(8, true, JSON.parse("42"))"#
    );
}

#[test]
fn single_primitive_arg_rejects_a_bare_value_naming_the_fields() {
    let response = call(r#"{"id":9,"command":"inc","payload":41}"#);
    assert!(
        response.contains(r#"\"code\":\"invalid_payload\""#),
        "{response}"
    );
    assert!(
        response.contains("invalid payload: expected an object with fields `n`"),
        "{response}"
    );
}

#[test]
fn option_arg_accepts_null_and_a_value() {
    // A null payload is `{}`: an all-`Option` command accepts `invoke("x")`.
    assert_eq!(
        call(r#"{"id":10,"command":"maybe","payload":null}"#),
        r#"window.__RATTLEKIT__.resolve(10, true, JSON.parse("\"None\""))"#
    );
    assert_eq!(
        call(r#"{"id":20,"command":"maybe","payload":{}}"#),
        r#"window.__RATTLEKIT__.resolve(20, true, JSON.parse("\"None\""))"#
    );
    assert_eq!(
        call(r#"{"id":11,"command":"maybe","payload":{"flag":true}}"#),
        r#"window.__RATTLEKIT__.resolve(11, true, JSON.parse("\"Some(true)\""))"#
    );
}

#[test]
fn vec_arg_is_an_object_field() {
    assert_eq!(
        call(r#"{"id":12,"command":"total","payload":{"values":[1,2,3]}}"#),
        r#"window.__RATTLEKIT__.resolve(12, true, JSON.parse("6"))"#
    );
}

#[test]
fn wrong_shape_payload_is_an_invalid_payload() {
    let response = call(r#"{"id":13,"command":"total","payload":{"values":"nope"}}"#);
    assert!(response.contains("invalid payload"), "{response}");
    assert!(response.contains("invalid type"), "{response}");

    let response = call(r#"{"id":14,"command":"add","payload":"nope"}"#);
    assert!(response.contains("invalid payload"), "{response}");
    assert!(
        response.contains("expected an object with fields `a`, `b`"),
        "{response}"
    );
}

#[test]
fn missing_field_is_an_invalid_payload() {
    let response = call(r#"{"id":4,"command":"add","payload":{"a":1}}"#);
    assert!(response.starts_with(
        r##"window.__RATTLEKIT__.resolve(4, false, JSON.parse("{\"code\":\"invalid_payload\",\"error\":\"invalid payload: "##
    ));
    assert!(response.contains("missing field `b`"), "{response}");
}

#[test]
fn unknown_field_is_an_invalid_payload() {
    let response = call(r#"{"id":21,"command":"add","payload":{"a":1,"b":2,"c":3}}"#);
    assert!(response.contains("invalid payload"), "{response}");
    assert!(response.contains("unknown field `c`"), "{response}");
}

#[test]
fn wrong_type_is_an_invalid_payload() {
    let response = call(r#"{"id":5,"command":"add","payload":{"a":1,"b":"two"}}"#);
    assert!(response.contains("invalid payload"), "{response}");
    assert!(response.contains("invalid type"), "{response}");
}

/// The JSON as the escaped JS string literal the host splices in
/// (see `js_str` in the crate): quotes and backslashes escaped.
fn js_literal(value: &serde_json::Value) -> String {
    value.to_string().replace('\\', "\\\\").replace('"', "\\\"")
}

#[test]
fn err_maps_to_an_app_error() {
    let response = call(r#"{"id":6,"command":"save","payload":{"title":""}}"#);
    let payload = serde_json::json!({
        "error": "title is empty",
        "code": "String",
        "data": "title is empty",
    });
    assert_eq!(
        response,
        format!(
            r##"window.__RATTLEKIT__.resolve(6, false, JSON.parse("{}"))"##,
            js_literal(&payload)
        )
    );
}

#[test]
fn code_attribute_overrides_the_error_code() {
    let response = call(r#"{"id":15,"command":"load","payload":{"_id":"x"}}"#);
    let payload = serde_json::json!({
        "error": "note not found",
        "code": "note_not_found",
        "data": null,
    });
    assert_eq!(
        response,
        format!(
            r##"window.__RATTLEKIT__.resolve(15, false, JSON.parse("{}"))"##,
            js_literal(&payload)
        )
    );
}

#[test]
fn a_result_alias_is_accepted() {
    assert_eq!(
        call(r#"{"id":17,"command":"from_alias","payload":null}"#),
        r#"window.__RATTLEKIT__.resolve(17, true, JSON.parse("\"via alias\""))"#
    );
}

#[test]
fn without_the_attribute_the_code_is_the_short_type_name() {
    let response = call(r#"{"id":16,"command":"load_plain","payload":{"_id":"x"}}"#);
    // The payload is an escaped JSON string literal; decode it before matching.
    let literal = response
        .split_once(", false, JSON.parse(")
        .and_then(|(_, rest)| rest.strip_suffix("))"))
        .unwrap();
    let payload: String = serde_json::from_str(literal).unwrap();
    assert!(payload.contains(r#""code":"NotFound""#), "{response}");
}

#[test]
fn window_argument_gets_the_calling_window_label_from_dispatch() {
    let handler = handler();
    let acl = acl_for(&["whoami", "whoami_owned", "whoami_raw"]);
    let raw = r#"{"id":1,"command":"whoami","payload":null}"#;
    assert_eq!(
        dispatch(&handler, &acl, "settings", raw).unwrap(),
        r#"window.__RATTLEKIT__.resolve(1, true, JSON.parse("\"settings\""))"#
    );
    // `window` is not an envelope field: a page claiming another label is a
    // malformed message, and a payload key is just ignored (no payload args).
    let spoofed = r#"{"id":2,"command":"whoami","payload":null,"window":"main"}"#;
    let response = dispatch(&handler, &acl, "settings", spoofed).unwrap();
    assert!(
        response.contains(r#"\"code\":\"invalid_request\""#),
        "{response}"
    );
    let payload_window = r#"{"id":5,"command":"whoami","payload":{"window":"main"}}"#;
    assert_eq!(
        dispatch(&handler, &acl, "settings", payload_window).unwrap(),
        r#"window.__RATTLEKIT__.resolve(5, true, JSON.parse("\"settings\""))"#
    );

    let owned = r#"{"id":3,"command":"whoami_owned","payload":null}"#;
    assert!(dispatch(&handler, &acl, "hud", owned)
        .unwrap()
        .contains("owned:hud"));

    // Injected arguments keep their position with `raw` too.
    let raw_cmd = r#"{"id":4,"command":"whoami_raw","payload":null}"#;
    assert!(dispatch(&handler, &acl, "hud", raw_cmd)
        .unwrap()
        .contains("hud:whoami_raw"));
}
