// Copyright 2026 The Prism Authors. GPL-3.0-or-later.
//
//! The prism:// page bridge: the same envelope as RattleKit's own bridge
//! (`{id, command, payload}` in, `resolve(id, ok, payload)` out), but with
//! token-gated dispatch to the host's shared command dispatcher.
//!
//! Every content webview gets its own `ipc_handler` built here, carrying
//! that webview's token and a slot for its runtime id (the id only exists
//! once creation returns). Requests are queued and answered from worker
//! threads — the ipc handler itself runs on the UI thread and must never
//! block on argon2 or the keyring.

use rattlekit::event::emit_to_frontend;
use rattlekit_runtime::{IpcMessage, WebviewId};
use serde_json::Value;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};

/// One queued page request. `webview` is a slot filled right after the
/// webview is created; jobs may queue before that and read it at dispatch.
pub struct Job {
    pub webview: Arc<Mutex<Option<WebviewId>>>,
    pub invoke_id: u64,
    pub cmd: String,
    pub payload: Value,
    /// Whether the token was valid; jobs with a bad token are answered with
    /// a denial so a page cannot even probe which commands exist.
    pub authorized: bool,
}

static QUEUE: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();

/// Starts the page-bridge workers. `dispatch` is the host command dispatcher
/// shared with the chrome's `prism_invoke` command. `handle` is the app's
/// `AppHandle` (`Manager::state::<AppHandle>()`): an `Arc`, since
/// `AppHandle` itself is not `Clone`.
pub fn start_workers(
    handle: Arc<rattlekit::AppHandle>,
    dispatch: Arc<
        dyn Fn(&str, Value) -> Result<Value, String> + Send + Sync,
    >,
) {
    let (tx, rx) = mpsc::channel::<Job>();
    let _ = QUEUE.set(Mutex::new(tx));
    // `Receiver` is not `Clone`; the workers share it behind a mutex. The
    // worker holding the lock blocks in `recv` until a job arrives, then
    // releases, so jobs interleave between the two workers.
    let rx = Arc::new(Mutex::new(rx));
    for _ in 0..2 {
        let rx = Arc::clone(&rx);
        let handle = Arc::clone(&handle);
        let dispatch = Arc::clone(&dispatch);
        std::thread::Builder::new()
            .name("prism-page-bridge".into())
            .spawn(move || loop {
                let job = match rx.lock().unwrap().recv() {
                    Ok(job) => job,
                    Err(_) => break, // all senders dropped: app shutting down
                };
                    let Some(webview) = *job.webview.lock().unwrap() else {
                        continue;
                    };
                    let (ok, result) = if job.authorized {
                        match dispatch(&job.cmd, job.payload) {
                            Ok(value) => (true, value),
                            Err(error) => (false, serde_json::json!({ "error": error })),
                        }
                    } else {
                        (
                            false,
                            serde_json::json!({ "error": "unauthorized: token mismatch" }),
                        )
                    };
                    // Only answer pages still on prism:// — a page that
                    // navigated away between request and response must not
                    // receive a command result into hostile JS.
                    let still_prism = handle
                        .webview_url(webview)
                        .map(|url| url.starts_with("prism://"))
                        .unwrap_or(false);
                    if !still_prism {
                        continue;
                    }
                    let payload = result.to_string().replace('\\', "\\\\").replace('\'', "\\'");
                    let js = format!(
                        "window.__PRISM__ && window.__PRISM__.resolve({}, {}, '{}')",
                        job.invoke_id, ok, payload
                    );
                    let _ = handle.evaluate_script(webview, &js);
                }
            })
            .expect("spawn page-bridge worker");
    }
}

/// Builds the token-checked ipc handler for one content webview. The slot is
/// filled by the caller once `create_content_webview` returns the id.
pub fn ipc_handler_for(
    token: &str,
    webview_slot: Arc<Mutex<Option<WebviewId>>>,
) -> Box<dyn Fn(IpcMessage) + Send + Sync> {
    let token = token.to_string();
    Box::new(move |message: IpcMessage| {
        let Ok(envelope) = serde_json::from_str::<Value>(&message.body) else {
            return;
        };
        let authorized = envelope.get("t").and_then(Value::as_str) == Some(&token);
        let Some(id) = envelope.get("id").and_then(Value::as_u64) else {
            return;
        };
        let cmd = envelope
            .get("cmd")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let payload = envelope.get("payload").cloned().unwrap_or(Value::Null);
        let job = Job {
            webview: Arc::clone(&webview_slot),
            invoke_id: id,
            cmd,
            payload,
            authorized,
        };
        if let Some(tx) = QUEUE.get() {
            // A poisoned lock means a worker panicked mid-send; dropping the
            // request beats poisoning the page's promise forever.
            if let Ok(tx) = tx.lock() {
                let _ = tx.send(job);
            }
        } else {
            // Workers not started yet: never leave a page hanging silently.
            let _ = emit_to_frontend(
                "prism:page-error",
                serde_json::json!({ "why": "bridge not ready" }),
            );
        }
    })
}
