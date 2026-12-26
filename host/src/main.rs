// Copyright 2026 The Prism Authors.
// GPL-3.0-or-later (see /usr/share/doc/prism-browser/copyright).
//
//! Prism — one browser, infinite shapes, maximum security.
//!
//! A RattleKit host: the OS webview renders the chrome (`ui/index.html`,
//! embedded) and one content webview per tab. The Browser Lock and Prism
//! Shield are part of this host, not extensions.
//!
//! Windows release builds are GUI-subsystem binaries (no console), so every
//! diagnostic also lands in `prism.log` inside the profile dir — the one
//! place a report can come from when nothing is on screen.

// The console window is only wanted while debugging: a release build must
// not open a terminal next to the browser (Windows-only attribute).
#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]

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

    // Every panic is recorded before the process dies (the workspace builds
    // with panic=abort): the "opens and vanishes" class of bug must leave a
    // trace, because the console is gone exactly when it is needed. The
    // banner makes the trace findable in a long log.
    std::panic::set_hook(Box::new(|info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("<unnamed>").to_string();
        let what = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "non-string panic payload".into());
        let at = info
            .location()
            .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
            .unwrap_or_else(|| "<unknown>".into());
        state::diag("==================== PANIC ====================");
        state::diag(&format!("thread {name} at {at}: {what}"));
        state::diag(&format!(
            "backtrace:\n{}",
            std::backtrace::Backtrace::force_capture()
        ));
        state::diag("===============================================");
    }));

    state::diag(&format!(
        "{} starting (DISPLAY={:?} WAYLAND_DISPLAY={:?})",
        env!("CARGO_PKG_VERSION"),
        std::env::var("DISPLAY").unwrap_or_default(),
        std::env::var("WAYLAND_DISPLAY").unwrap_or_default(),
    ));

    let state = PrismState::init();
    state::diag("state ready");

    let result = Builder::new()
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
        .run(generate_context!());
    // A GUI-subsystem process has no stderr: a startup failure (a missing
    // WebView2 runtime, for example) must be in the log, not nowhere. A
    // clean-exit line distinguishes a normal loop end from a panic (which
    // leaves the PANIC banner and no clean-exit line).
    match &result {
        Ok(()) => state::diag("runtime exited cleanly"),
        Err(error) => state::diag(&format!("runtime exited with an error: {error}")),
    }
    result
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
    // Surface every dispatch failure on stderr AND in the log: a silent Err
    // here is a dead UI with no clue.
    commands::dispatch(&cmd, payload.unwrap_or(serde_json::Value::Null), &state, &handle).map_err(
        |error| {
            state::diag(&format!("command {cmd} failed: {error}"));
            error
        },
    )
}
