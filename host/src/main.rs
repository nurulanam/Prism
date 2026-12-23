// Copyright 2026 The Prism Authors.
// GPL-3.0-or-later (see /usr/share/doc/prism-browser/copyright).
//
//! Prism — one browser, infinite shapes, maximum security.
//!
//! A RattleKit host: the OS webview renders the chrome (`ui/index.html`,
//! embedded) and one content webview per tab (WebKitGTK). The Browser Lock
//! and Prism Shield are part of this host, not extensions.

mod bridge;
mod commands;
mod lockui;
mod pages;
mod state;

use rattlekit::{generate_context, generate_handler, Builder, Manager};

use crate::state::PrismState;

fn main() -> rattlekit::Result<()> {
    let state = PrismState::init();

    Builder::new()
        .manage(state)
        .invoke_handler(generate_handler![commands::prism_invoke])
        .on_setup(|handle, _manager| {
            state::install_app_handle(handle);
        })
        .on_close_requested(|_label| {
            // Closing the window ends the session lock with it; the session
            // file is already saved on every change. A Browser Lock never
            // destroys work.
            true
        })
        .on_exit(|_manager| {
            state::save_session_on_exit();
        })
        .run(generate_context!())
}

/// One typed command is the whole chrome surface: `prism_invoke` fans out to
/// the shared dispatcher (`commands::dispatch`) that the prism:// page bridge
/// also uses. One ACL permission to grant, one audit point.
#[rattlekit::command]
fn prism_invoke(
    _handle: &rattlekit::AppHandle,
    state: &Manager,
    cmd: Option<String>,
    payload: Option<serde_json::Value>,
) -> Result<serde_json::Value, String> {
    let Some(cmd) = cmd else {
        return Err("missing cmd".into());
    };
    let Some(handle) = state::app_handle() else {
        return Err("app not ready".into());
    };
    let state = state.state::<PrismState>();
    commands::dispatch(&cmd, payload.unwrap_or(serde_json::Value::Null), &state, &handle)
}
