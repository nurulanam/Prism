//! Host binary: opens the window and serves the UI over the RattleKit protocol.
// No console window behind the app in release builds on Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use rattlekit::{generate_context, Builder};

// The payload is an object keyed by argument name, so the UI sends
// `{ name }`. Injected state is not part of the payload.
#[rattlekit::command]
fn greet(name: String) -> Result<rattlekit::serde_json::Value, String> {
    Ok(rattlekit::serde_json::json!({ "message": format!("Hello, {name}!") }))
}

fn main() {
    let result = Builder::new()
        .invoke_handler(rattlekit::generate_handler![greet])
        .run(generate_context!());
    if let Err(error) = result {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}
