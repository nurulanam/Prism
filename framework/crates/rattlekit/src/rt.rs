//! High-level `extern "Rust"` facade for Rattle applications.
//!
//! Rattle's `extern "Rust"` FFI supports opaque `Drop + Send + Sync` handles,
//! `&str`, slices, and scalars — no closures, raw pointers, or `Result`/`Option`
//! across the boundary. This module wraps RattleKit's IPC, ACL, assets, and
//! webview runtime in a poll-based API that Rattle code calls safely without
//! writing `unsafe`, `#[repr(C)]`, or two-phase C buffer code:
//!
//! ```text
//! Rattle main()  <-- extern "Rust" + `rattle shims` -->  rattlekit::rt::{App, Command}
//! ```
//!
//! With default features (`wry`), [`App::run`] opens a real OS webview window
//! (WebKitGTK on Linux, WKWebView on macOS) and routes IPC commands into the
//! app's queue so a Rattle worker thread can handle them with
//! [`App::wait_command`] / [`App::next_command`] / [`Command::reply`].
//! Without `wry` (`--no-default-features`), the same API runs headlessly so
//! Rattle programs can be built and tested without system GUI libraries.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};

use crate::ipc::InvokeError;
use crate::serde_json::{self, Value};

#[derive(Debug)]
struct PendingCommand {
    name: String,
    payload: String,
    reply_tx: Option<std::sync::mpsc::Sender<Result<Value, InvokeError>>>,
}

#[derive(Debug, Default)]
struct AppInner {
    html: String,
    script: String,
    allowed: Vec<String>,
    queue: VecDeque<PendingCommand>,
    last_reply: String,
    last_event: String,
    closed: bool,
}

#[derive(Debug, Default)]
struct AppState {
    inner: Mutex<AppInner>,
    ready: Condvar,
}

/// Handle to a RattleKit desktop application controlled from Rattle.
#[derive(Debug)]
pub struct App {
    title: String,
    state: Arc<AppState>,
}

/// A single IPC command received from the webview (or injected headlessly).
#[derive(Debug)]
pub struct Command {
    valid: bool,
    name: String,
    payload: String,
    reply_tx: Option<std::sync::mpsc::Sender<Result<Value, InvokeError>>>,
    fallback_store: Arc<AppState>,
}

#[cfg(feature = "wry")]
struct RtHandler {
    state: Arc<AppState>,
}

#[cfg(feature = "wry")]
impl crate::ipc::CommandHandler for RtHandler {
    fn handle(&self, invoke: crate::ipc::Invoke) -> crate::ipc::InvokeResponse {
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let mut inner = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.closed {
                return Err(InvokeError::App {
                    code: "closed".into(),
                    message: "app closed".into(),
                    data: Value::Null,
                });
            }
            inner.queue.push_back(PendingCommand {
                name: invoke.command().to_owned(),
                payload: invoke.payload().to_string(),
                reply_tx: Some(tx),
            });
            self.state.ready.notify_all();
        }
        rx.recv_timeout(std::time::Duration::from_secs(30))
            .map_err(|_| InvokeError::App {
                code: "timeout".into(),
                message: "Rattle command handler did not reply".into(),
                data: Value::Null,
            })?
    }
}

impl App {
    /// Creates a new application with the given window title.
    pub fn new(title: &str) -> Self {
        Self {
            title: title.to_owned(),
            state: Arc::new(AppState::default()),
        }
    }

    /// Clones a handle sharing the same app state and command queue so a
    /// worker thread can serve commands while [`App::run`] owns the UI thread.
    pub fn clone_handle(app: &Self) -> Self {
        Self {
            title: app.title.clone(),
            state: Arc::clone(&app.state),
        }
    }

    /// Returns `true` when this binary was built with the `wry` webview runtime.
    pub fn has_gui() -> bool {
        cfg!(feature = "wry")
    }

    /// Writes a line to stdout and flushes immediately (safe across `extern "Rust"`).
    pub fn log(message: &str) {
        use std::io::Write;
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{message}");
        let _ = out.flush();
    }

    /// Sets the HTML document served at `index.html`.
    pub fn set_html(app: &mut Self, html: &str) {
        app.state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .html = html.to_owned();
    }

    /// Sets the JavaScript served at `/app.js` (keeps strict `script-src 'self'` CSP).
    pub fn set_script(app: &mut Self, script: &str) {
        app.state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .script = script.to_owned();
    }

    /// Allows the webview to invoke `command` (default-deny otherwise).
    pub fn allow(app: &mut Self, command: &str) {
        let mut inner = app.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.allowed.iter().any(|c| c == command) {
            inner.allowed.push(command.to_owned());
        }
    }

    /// Returns the app's configured title.
    pub fn title(app: &App) -> &str {
        &app.title
    }

    /// Enqueues a command directly (useful for headless tests and `sgbox`).
    ///
    /// Returns `true` if `command` is allowed by the app's ACL list.
    pub fn push_command(app: &mut Self, command: &str, payload_json: &str) -> bool {
        let mut inner = app.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.allowed.is_empty() && !inner.allowed.iter().any(|c| c == command) {
            return false;
        }
        inner.queue.push_back(PendingCommand {
            name: command.to_owned(),
            payload: payload_json.to_owned(),
            reply_tx: None,
        });
        app.state.ready.notify_all();
        true
    }

    /// Blocks until a command is queued or the app closes.
    ///
    /// Returns `true` if a command is ready for [`App::next_command`], `false`
    /// once [`App::close`] has been called and the queue is empty.
    pub fn wait_command(app: &mut Self) -> bool {
        let mut inner = app.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        while inner.queue.is_empty() && !inner.closed {
            inner = app
                .state
                .ready
                .wait(inner)
                .unwrap_or_else(|e| e.into_inner());
        }
        !inner.queue.is_empty()
    }

    /// Pops the next queued command, or returns an invalid [`Command`]
    /// (`Command::is_valid(&cmd) == false`) when the queue is empty or closed.
    pub fn next_command(app: &mut Self) -> Command {
        let mut inner = app.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        match inner.queue.pop_front() {
            Some(pending) => Command {
                valid: true,
                name: pending.name,
                payload: pending.payload,
                reply_tx: pending.reply_tx,
                fallback_store: Arc::clone(&app.state),
            },
            None => Command {
                valid: false,
                name: String::new(),
                payload: String::new(),
                reply_tx: None,
                fallback_store: Arc::clone(&app.state),
            },
        }
    }

    /// Opens the OS webview window and runs the event loop on the calling
    /// thread until the window closes (requires the `wry` feature).
    ///
    /// Returns `true` on clean exit, `false` if GUI support is disabled or the
    /// window failed to start.
    pub fn run(app: &mut Self) -> bool {
        #[cfg(feature = "wry")]
        {
            let (html, script, allowed) = {
                let inner = app.state.inner.lock().unwrap_or_else(|e| e.into_inner());
                (
                    inner.html.clone(),
                    inner.script.clone(),
                    inner.allowed.clone(),
                )
            };
            let permissions: Vec<Value> = allowed
                .iter()
                .map(|cmd| Value::String(format!("allow-{cmd}")))
                .collect();
            let config_json = serde_json::json!({
                "productName": app.title,
                "version": "0.0.1",
                "identifier": "dev.rattlekit.rattle-app",
                "app": {
                    "windows": [{
                        "label": "main",
                        "title": app.title,
                        "width": 640,
                        "height": 420
                    }],
                    "security": {
                        "capabilities": [{
                            "identifier": "rattle-default",
                            "description": "Commands allowed by rattlekit::rt::App::allow",
                            "windows": ["main"],
                            "permissions": permissions
                        }]
                    }
                }
            })
            .to_string();

            let html_bytes: &'static [u8] = Box::leak(html.into_bytes().into_boxed_slice());
            let script_bytes: &'static [u8] = Box::leak(script.into_bytes().into_boxed_slice());
            // Sorted by path: `Builder::build` requires sorted embedded assets.
            let entries: &'static [(&'static str, &'static [u8])] = Box::leak(Box::new([
                ("/app.js", script_bytes),
                ("/index.html", html_bytes),
                ("/rattlekit.css", crate::assets::UI_CSS.as_bytes()),
            ]));
            let context = crate::Context::from_json(&config_json, entries, &[]);
            let on_exit_state = Arc::clone(&app.state);
            let result = crate::Builder::new()
                .invoke_handler(RtHandler {
                    state: Arc::clone(&app.state),
                })
                .on_exit(move |_| {
                    let mut inner = on_exit_state
                        .inner
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    inner.closed = true;
                    on_exit_state.ready.notify_all();
                })
                .run(context);
            let mut inner = app.state.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.closed = true;
            app.state.ready.notify_all();
            result.is_ok()
        }
        #[cfg(not(feature = "wry"))]
        {
            let _ = app;
            false
        }
    }

    /// Emits an event with a JSON payload to the frontend.
    ///
    /// Records the event payload in headless mode so tests can inspect it.
    pub fn emit(app: &mut Self, event: &str, payload_json: &str) {
        let value: Value = serde_json::from_str(payload_json).unwrap_or(Value::Null);
        let mut inner = app.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.last_event = format!("{event}:{value}");
        let _ = crate::event::emit_to_frontend(event, value);
    }

    /// Returns whether the last `reply` recorded a JSON value containing `needle`.
    pub fn last_reply_contains(app: &App, needle: &str) -> bool {
        app.state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_reply
            .contains(needle)
    }

    /// Returns whether the last emitted event contains `needle`.
    pub fn last_event_contains(app: &App, needle: &str) -> bool {
        app.state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_event
            .contains(needle)
    }

    /// Marks the app as closed and wakes any thread blocked in
    /// [`App::wait_command`].
    pub fn close(app: &mut Self) {
        app.state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed = true;
        app.state.ready.notify_all();
    }

    /// Returns whether the app has been closed.
    pub fn is_closed(app: &App) -> bool {
        app.state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .closed
    }

    /// Returns the number of queued commands waiting for [`App::next_command`].
    pub fn pending_count(app: &App) -> usize {
        app.state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .queue
            .len()
    }
}

impl Command {
    /// Returns `true` if this handle holds a real command.
    pub fn is_valid(cmd: &Self) -> bool {
        cmd.valid
    }

    /// Returns the invoked command name.
    pub fn name(cmd: &Self) -> &str {
        &cmd.name
    }

    /// Returns the raw JSON payload sent by the frontend.
    pub fn payload(cmd: &Self) -> &str {
        &cmd.payload
    }

    /// Completes the command with a JSON string result.
    pub fn reply(cmd: &mut Self, json: &str) -> bool {
        let Ok(value) = serde_json::from_str::<Value>(json) else {
            return false;
        };
        cmd.fallback_store
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_reply = value.to_string();
        if let Some(tx) = cmd.reply_tx.take() {
            let _ = tx.send(Ok(value));
        }
        true
    }

    /// Rejects the command with an application error message.
    pub fn reply_err(cmd: &mut Self, message: &str) {
        let err = InvokeError::App {
            code: "rattle_error".into(),
            message: message.to_owned(),
            data: Value::Null,
        };
        cmd.fallback_store
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_reply = format!("error:{message}");
        if let Some(tx) = cmd.reply_tx.take() {
            let _ = tx.send(Err(err));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_command_roundtrip_and_acl() {
        let mut app = App::new("Hello from Rattle");
        App::set_html(&mut app, "<h1>hi</h1>");
        App::allow(&mut app, "greet");

        assert!(!App::push_command(&mut app, "forbidden", "{}"));
        assert!(App::push_command(&mut app, "greet", "{\"name\":\"world\"}"));
        assert_eq!(App::pending_count(&app), 1);
        assert!(App::wait_command(&mut app));

        let mut cmd = App::next_command(&mut app);
        assert!(Command::is_valid(&cmd));
        assert_eq!(Command::name(&cmd), "greet");
        assert_eq!(Command::payload(&cmd), "{\"name\":\"world\"}");
        assert!(Command::reply(
            &mut cmd,
            "{\"message\":\"hello from Rattle\"}"
        ));
        assert!(App::last_reply_contains(&app, "hello from Rattle"));

        App::emit(&mut app, "tick", "{\"n\":1}");
        assert!(App::last_event_contains(&app, "tick"));

        let empty = App::next_command(&mut app);
        assert!(!Command::is_valid(&empty));

        App::close(&mut app);
        assert!(!App::wait_command(&mut app));
    }
}
