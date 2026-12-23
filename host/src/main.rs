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
    // WebKitGTK renders a *blank window* on some GPU stacks (DMABUF renderer
    // and accelerated-compositing bugs; common in VMs and on NVIDIA, and the
    // Ubuntu 22.04 2.40 series predates the DMABUF escape hatch). Ship the
    // standard workarounds; a value the user set wins, so
    // WEBKIT_DISABLE_COMPOSITING_MODE=0 opts back into GPU rendering.
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
    if std::env::var_os("WEBKIT_DISABLE_COMPOSITING_MODE").is_none() {
        std::env::set_var("WEBKIT_DISABLE_COMPOSITING_MODE", "1");
    }

    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!("prism {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    // Diagnostics land on stderr ([prism] prefix): visible in a terminal and
    // under the desktop session journal when launched from the menu.
    eprintln!(
        "[prism] {} starting (DISPLAY={:?} WAYLAND_DISPLAY={:?})",
        env!("CARGO_PKG_VERSION"),
        std::env::var("DISPLAY").unwrap_or_default(),
        std::env::var("WAYLAND_DISPLAY").unwrap_or_default(),
    );

    let state = PrismState::init();
    eprintln!("[prism] state ready");

    Builder::new()
        .manage(state)
        .invoke_handler(generate_handler![prism_invoke])
        .on_setup(|_handle, manager| {
            state::install_app_handle(manager);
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
    // Surface every dispatch failure on stderr: a silent Err here is a dead
    // UI with no clue (the page's console is not visible in the field).
    commands::dispatch(&cmd, payload.unwrap_or(serde_json::Value::Null), &state, &handle).map_err(
        |error| {
            eprintln!("[prism] command {cmd} failed: {error}");
            error
        },
    )
}
