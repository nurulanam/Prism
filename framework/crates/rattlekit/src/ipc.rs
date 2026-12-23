//! Command dispatch between frontend and backend.

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

use serde::ser::{Serialize, Serializer};
use serde::Deserialize;
use serde_json::Value;

use crate::acl::Acl;
use crate::manager::Manager;

/// Number of worker threads that run commands off the UI thread.
pub const WORKERS: usize = 2;

/// Most commands the worker queue holds before `submit` starts refusing
/// them. Bounded so a runaway frontend cannot grow the queue without limit;
/// a refused message is dropped and logged, never blocked on.
pub const QUEUE_CAPACITY: usize = 1024;

/// Most raw IPC bytes the worker queue holds. The slot count alone would let
/// a hostile page keep `QUEUE_CAPACITY * MAX_MESSAGE_BYTES` (8 GiB) alive, so
/// the queue is bounded by bytes as well: a message that would pass the
/// budget is refused like a full queue.
pub const QUEUE_BYTE_CAPACITY: usize = 64 * 1024 * 1024;

/// One message from the frontend: `{id, command, payload, token}`.
///
/// `token` is the per-page secret from the injected initialization script
/// (see [`token_matches`]). It is optional here so tests and benches can send
/// bare envelopes; the app's IPC handler requires it for real pages.
///
/// `window` and `manager` are host-side context, never part of the envelope:
/// a page that sends either field is rejected as an unknown field, and
/// [`dispatch`] fills in the calling window from the label the host knows.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invoke {
    id: u32,
    command: String,
    payload: Value,
    #[serde(default)]
    token: Option<String>,
    /// Label of the window whose webview sent the message, from the host.
    #[serde(skip)]
    window: Option<String>,
    /// The manager of the app that dispatched the message.
    #[serde(skip)]
    manager: Option<Arc<Manager>>,
}

impl fmt::Debug for Invoke {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Invoke")
            .field("id", &self.id)
            .field("command", &self.command)
            .field("payload", &self.payload)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("window", &self.window)
            .field("manager", &self.manager.is_some())
            .finish()
    }
}

/// Only what came over the wire and the window label: two invokes that differ
/// only in their app's manager are the same request.
impl PartialEq for Invoke {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.command == other.command
            && self.payload == other.payload
            && self.token == other.token
            && self.window == other.window
    }
}

impl Invoke {
    pub fn new(id: u32, command: impl Into<String>, payload: Value) -> Self {
        Self {
            id,
            command: command.into(),
            payload,
            token: None,
            window: None,
            manager: None,
        }
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn payload(&self) -> &Value {
        &self.payload
    }

    /// The page token the bridge sent, if any.
    pub fn token(&self) -> Option<&str> {
        self.token.as_deref()
    }

    /// The label of the window that sent the invoke, as the host knows it.
    ///
    /// Empty for an invoke that did not come through [`dispatch`] (a bare
    /// [`Invoke::new`] in a test or bench).
    pub fn window(&self) -> &str {
        self.window.as_deref().unwrap_or_default()
    }

    /// The manager of the app that dispatched the invoke.
    ///
    /// # Panics
    ///
    /// Panics when the invoke did not come from an app's handler (a bare
    /// [`Invoke::new`]): injected command state needs an app to have built it.
    pub fn manager(&self) -> &Arc<Manager> {
        self.manager
            .as_ref()
            .expect("rattlekit: Invoke::manager() called outside an app's dispatch")
    }

    /// Attaches the app's manager to the invoke the handler receives.
    pub(crate) fn with_manager(mut self, manager: Arc<Manager>) -> Self {
        self.manager = Some(manager);
        self
    }
}

/// What a command returns to the frontend.
pub type InvokeResponse = Result<Value, InvokeError>;

/// Carrier for the error `data` of an `InvokeError::App`: `value` as JSON,
/// or null when it is not `Serialize`.
///
/// The `#[command]` wrapper builds `ErrorData(&err)` and calls
/// `error_data()`, so a command's error type only needs `Display`. Every type
/// gets the [trait](NullData) method; a `&T` where `T: Serialize` also has the
/// inherent one below, and an inherent method wins over a trait method.
pub struct ErrorData<T>(pub T);

/// Every error type: null data, no `Serialize` needed.
pub trait NullData {
    fn error_data(&self) -> Value {
        Value::Null
    }
}
impl<T> NullData for T {}

/// The `Serialize` half, picked over [`NullData`] for a `&T` that implements it.
impl<T: Serialize> ErrorData<&T> {
    pub fn error_data(&self) -> Value {
        serde_json::to_value(self.0).unwrap_or(Value::Null)
    }
}

/// Why a command failed. Serialized to the frontend as
/// `{"error": "<message>", "code": "<stable code>"}`, plus `data` for
/// [`InvokeError::App`].
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum InvokeError {
    #[error("command not found")]
    CommandNotFound,
    #[error("backend error")]
    Backend,
    #[error("invalid payload: {0}")]
    InvalidPayload(String),
    /// An app-defined failure: a stable `code`, a human `message`, and any
    /// extra `data`. The frontend rejects the invoke promise with it.
    #[error("{code}: {message}")]
    App {
        code: String,
        message: String,
        data: Value,
    },
}

impl InvokeError {
    pub fn to_json(&self) -> Value {
        match self {
            Self::App {
                code,
                message,
                data,
            } => serde_json::json!({ "error": message, "code": code, "data": data }),
            other => serde_json::json!({ "error": other.to_string(), "code": other.code() }),
        }
    }

    /// The stable `code` the frontend sees, the same for every failure.
    pub fn code(&self) -> &str {
        match self {
            Self::CommandNotFound => "command_not_found",
            Self::Backend => "backend_error",
            Self::InvalidPayload(_) => "invalid_payload",
            Self::App { code, .. } => code,
        }
    }
}

impl Serialize for InvokeError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json().serialize(serializer)
    }
}

/// A command the frontend can call.
pub trait CommandHandler {
    fn handle(&self, invoke: Invoke) -> InvokeResponse;
}

impl<F> CommandHandler for F
where
    F: Fn(Invoke) -> InvokeResponse,
{
    fn handle(&self, invoke: Invoke) -> InvokeResponse {
        self(invoke)
    }
}

/// Largest IPC message the host accepts, in bytes (8 MiB).
///
/// `dispatch` rejects anything longer with an `{"error":"message too large"}`
/// reply, and the worker pool rejects it before queueing, so a hostile or
/// runaway page cannot queue unbounded messages or make the host parse a
/// giant payload.
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

/// Parse an IPC envelope. `None` for malformed input (bad JSON, missing or unknown fields).
pub fn parse_invoke(raw: &str) -> Option<Invoke> {
    serde_json::from_str(raw).ok()
}

/// The host -> JS response: `window.__RATTLEKIT__.resolve(id, ok, JSON.parse("...")`.
///
/// The payload is spliced in as a JSON string literal, parsed on the page. A
/// bare object literal would let a key like `__proto__` set the object's
/// prototype instead of being an own key.
pub fn format_response(id: u32, response: &InvokeResponse) -> String {
    let (ok, payload) = match response {
        Ok(payload) => (true, payload),
        Err(error) => (false, &error.to_json()),
    };
    format!(
        "window.__RATTLEKIT__.resolve({id}, {ok}, JSON.parse({}))",
        js_str(&payload.to_string())
    )
}

/// `text` as a quoted JS string literal, safe to splice into a script.
///
/// One pass: quotes, backslashes and control characters are escaped as JSON
/// requires, and U+2028/U+2029 too (valid in JSON strings, but they end a
/// line in older JS).
pub(crate) fn js_str(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The `id` of a raw message that is not a valid [`Invoke`], so its promise can
/// still be settled. Reads only the top-level id field, without building the
/// payload; `None` if the id is missing or not a `u32`.
///
/// A small scanner rather than a full parse: a nested `"id"` (inside the
/// payload, or inside a string) is not a member of the envelope and must not
/// settle a promise.
fn raw_id(raw: &str) -> Option<u32> {
    let (start, end) = top_level_value(raw, "id")?;
    // The scanner keeps the surrounding whitespace (`{"id": 7}`), which
    // `parse` rejects while serde accepts it: trim so both agree.
    raw[start..end].trim().parse().ok()
}

/// The `token` of a raw message, decoded, without building the payload.
/// `None` if it is missing or not a string.
#[cfg_attr(not(feature = "wry"), allow(dead_code))]
pub(crate) fn raw_token(raw: &str) -> Option<String> {
    // Oversized messages are rejected later anyway: do not scan a huge body
    // on the UI thread just to find the token.
    if raw.len() > MAX_MESSAGE_BYTES {
        return None;
    }
    let (start, end) = top_level_value(raw, "token")?;
    let value = &raw[start..end];
    if !value.starts_with('"') {
        return None;
    }
    serde_json::from_str(value).ok()
}

/// The byte range of the first top-level `field` value in `raw`, or `None` if
/// the message is not an object or the field is absent.
///
/// A small scanner rather than a full parse: a nested key (inside the
/// payload, or inside a string) is not a member of the envelope.
fn top_level_value(raw: &str, field: &str) -> Option<(usize, usize)> {
    let bytes = raw.as_bytes();
    let mut i = skip_ws(bytes, 0);
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;
    loop {
        i = skip_ws(bytes, i);
        match bytes.get(i)? {
            b'}' => return None,
            b',' => {
                i += 1;
                continue;
            }
            b'"' => {}
            _ => return None,
        }
        let key_end = skip_string(bytes, i)?;
        // serde decodes escapes, so `"\u0069d"` is the `id` field too.
        let is_field = decode_key(&raw[i + 1..key_end - 1]).is_some_and(|key| key == field);
        i = skip_ws(bytes, key_end);
        if bytes.get(i) != Some(&b':') {
            return None;
        }
        i = skip_ws(bytes, i + 1);
        let start = i;
        let end = skip_value(bytes, i)?;
        if is_field {
            // First top-level occurrence wins, even when its value is unusable.
            return Some((start, end));
        }
        i = end;
    }
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while matches!(bytes.get(i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        i += 1;
    }
    i
}

/// Index just past the `"`-quoted string starting at `i`, escapes included.
fn skip_string(bytes: &[u8], mut i: usize) -> Option<usize> {
    if bytes.get(i) != Some(&b'"') {
        return None;
    }
    i += 1;
    loop {
        match bytes.get(i)? {
            b'"' => return Some(i + 1),
            b'\\' => i += 2,
            _ => i += 1,
        }
    }
}

/// The string body `raw` (between its quotes) with JSON escapes decoded, as
/// serde would see it. `None` for an invalid escape or a lone surrogate.
fn decode_key(raw: &str) -> Option<String> {
    if !raw.contains('\\') {
        return Some(raw.to_string());
    }
    serde_json::from_str::<String>(&format!("\"{raw}\"")).ok()
}

/// Index of the delimiter ending the JSON value at `i` (a `,` or the closing
/// `}`/`]` of its container), tracking nested objects and arrays and skipping
/// strings.
fn skip_value(bytes: &[u8], mut i: usize) -> Option<usize> {
    let mut depth = 0usize;
    loop {
        match bytes.get(i)? {
            b'"' => {
                i = skip_string(bytes, i)?;
                if depth == 0 {
                    return Some(i);
                }
            }
            b'{' | b'[' => {
                depth += 1;
                i += 1;
            }
            b'}' | b']' => {
                if depth == 0 {
                    return Some(i);
                }
                depth -= 1;
                i += 1;
            }
            b',' if depth == 0 => return Some(i),
            _ => i += 1,
        }
    }
}

/// The error reply for a message the host cannot dispatch: `None` when the
/// message names no id, since there is no promise to settle.
///
/// Carries a stable `code` next to the message, like every other failure
/// (docs/IPCC.md "Error shape"): `message_too_large` for a body over
/// [`MAX_MESSAGE_BYTES`], `invalid_request` otherwise.
fn error_reply(raw: &str, error: &str) -> Option<String> {
    let id = raw_id(raw)?;
    let code = if raw.len() > MAX_MESSAGE_BYTES {
        "message_too_large"
    } else {
        "invalid_request"
    };
    Some(format!(
        r#"window.__RATTLEKIT__.resolve({id}, false, JSON.parse({}))"#,
        js_str(&serde_json::json!({ "error": error, "code": code }).to_string())
    ))
}

/// Logs and replies to an oversized raw message, if it names an id.
/// Returns whether it was oversized.
fn reject_oversized(raw: &str, window: &str, deliver: &Arc<Deliver>) -> bool {
    if raw.len() <= MAX_MESSAGE_BYTES {
        return false;
    }
    eprintln!(
        "rattlekit: dropping oversized IPC message ({} bytes, max {MAX_MESSAGE_BYTES})",
        raw.len()
    );
    if let Some(reply) = error_reply(raw, "message too large") {
        deliver(window.to_string(), reply);
    }
    true
}

/// Dispatch one invoke and format its response.
///
/// No ACL check: this runs any command. Use [`dispatch`] on any path that a
/// frontend message reaches; this is for benches and tests only.
#[doc(hidden)]
pub fn wrap_command<H: CommandHandler + ?Sized>(handler: &H, invoke: Invoke) -> String {
    let id = invoke.id();
    format_response(id, &handler.handle(invoke))
}

/// Parse a raw IPC string, dispatch it, and return the response script.
/// Malformed input is logged to stderr and answered with an
/// `{"error":"invalid message"}` reply when it names an id.
///
/// No ACL check: this runs any command. Use [`dispatch`] on any path that a
/// frontend message reaches; this is for benches and tests only.
#[doc(hidden)]
pub fn handle_raw<H: CommandHandler + ?Sized>(handler: &H, raw: &str) -> Option<String> {
    let invoke = match parse_or_reply(raw) {
        Ok(invoke) => invoke,
        Err(reply) => return reply,
    };
    Some(wrap_command(handler, invoke))
}

/// [`parse_checked`], or the error reply for a rejected message (see
/// [`error_reply`]).
fn parse_or_reply(raw: &str) -> Result<Invoke, Option<String>> {
    parse_checked(raw).ok_or_else(|| {
        let error = if raw.len() > MAX_MESSAGE_BYTES {
            "message too large"
        } else {
            "invalid message"
        };
        error_reply(raw, error)
    })
}

/// Parses `raw`, logging a message over [`MAX_MESSAGE_BYTES`] or one that is
/// not a valid envelope. `None` for both.
fn parse_checked(raw: &str) -> Option<Invoke> {
    if raw.len() > MAX_MESSAGE_BYTES {
        eprintln!(
            "rattlekit: dropping oversized IPC message ({} bytes, max {MAX_MESSAGE_BYTES})",
            raw.len()
        );
        return None;
    }
    let invoke = parse_invoke(raw);
    if invoke.is_none() {
        eprintln!("rattlekit: dropping malformed IPC message");
    }
    invoke
}

/// The request path shared by the IPC callback and tests: parse the
/// envelope, check the window's allowlist, then dispatch.
///
/// A command the window may not run never reaches `handler`; it is answered
/// with [`InvokeError::CommandNotFound`], the same answer as an unknown
/// command, so the frontend cannot tell the allowlist from the handler's
/// command set. Malformed input and messages over [`MAX_MESSAGE_BYTES`] get
/// no response unless they name an id, in which case the promise is settled
/// with an error reply.
pub fn dispatch<H: CommandHandler + ?Sized>(
    handler: &H,
    acl: &Acl,
    window: &str,
    raw: &str,
) -> Option<String> {
    let invoke = match parse_or_reply(raw) {
        Ok(invoke) => invoke,
        Err(reply) => return reply,
    };
    let id = invoke.id();
    let response = if acl.resolve(window, invoke.command()) {
        // The label is the host's, never the page's: the envelope has no
        // field for it, so a page cannot claim to be another window.
        let mut invoke = invoke;
        invoke.window = Some(window.to_string());
        handler.handle(invoke)
    } else {
        Err(InvokeError::CommandNotFound)
    };
    Some(format_response(id, &response))
}

/// Runs commands on background threads so the UI thread never executes one.
///
/// A command still reaches the app's shared state through [`crate::Manager`], which
/// is `Send + Sync` and captured by the handler. The response goes back
/// through `deliver` as `(window label, response script)`, so the app can
/// evaluate it in the webview of the window that sent the message.
pub struct WorkerPool {
    sender: Option<mpsc::SyncSender<Command>>,
    workers: Vec<thread::JoinHandle<()>>,
    deliver: Arc<Deliver>,
    /// Commands submitted but not finished yet, read by the exit path.
    running: Arc<AtomicUsize>,
    /// Shared with every `SubmitHandle`: `stop` takes the lock before
    /// queueing the `Stop`s, so a clone that is mid-`try_send` either
    /// enqueues before them (and is drained) or is refused. A job queued
    /// behind a `Stop` would be dropped without a reply when workers exit.
    gate: Gate,
    /// Raw IPC bytes queued or running, shared with every `SubmitHandle` and
    /// given back by the worker that finishes a command (see
    /// [`QUEUE_BYTE_CAPACITY`]).
    queued_bytes: Arc<AtomicUsize>,
}

type Job = Box<dyn FnOnce() + Send>;

/// One message on a worker queue: run a job, or exit. `Stop` is queued behind
/// the jobs already sent, so each worker drains them before it exits.
enum Command {
    /// A job and the queue bytes it reserved, given back when it finishes.
    Run {
        job: Job,
        bytes: usize,
    },
    Stop,
}
type Deliver = dyn Fn(String, String) + Send + Sync;

impl WorkerPool {
    /// Starts `size` (at least one) worker threads. `deliver` receives the
    /// window label and the response script from whichever worker finished
    /// the command.
    pub fn new(size: usize, deliver: impl Fn(String, String) + Send + Sync + 'static) -> Self {
        let (sender, receiver) = mpsc::sync_channel::<Command>(QUEUE_CAPACITY);
        let receiver = Arc::new(Mutex::new(receiver));
        let running = Arc::new(AtomicUsize::new(0));
        let queued_bytes = Arc::new(AtomicUsize::new(0));
        let gate = Gate(Arc::new(Mutex::new(Stopping { stopping: false })));
        let workers = (0..size.max(1))
            .map(|_| {
                let receiver = Arc::clone(&receiver);
                let finished = Arc::clone(&running);
                let freed = Arc::clone(&queued_bytes);
                thread::spawn(move || loop {
                    // The lock guard is a temporary of this statement, so it is
                    // dropped before the job runs: a job never holds the queue
                    // lock, and a panicking one cannot poison it.
                    let command = receiver.lock().expect("worker queue lock").recv();
                    let command = match command {
                        Ok(command) => command,
                        Err(_) => return,
                    };
                    match command {
                        // A panicking command must not kill its worker and
                        // permanently shrink the pool.
                        Command::Run { job, bytes } => {
                            if let Err(payload) =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                            {
                                let message = payload
                                    .downcast_ref::<&str>()
                                    .map(|s| s.to_string())
                                    .or_else(|| payload.downcast_ref::<String>().cloned())
                                    .unwrap_or_else(|| "non-string panic payload".into());
                                eprintln!("rattlekit: command panicked: {message}");
                            }
                            finished.fetch_sub(1, AtomicOrdering::SeqCst);
                            freed.fetch_sub(bytes, AtomicOrdering::SeqCst);
                        }
                        Command::Stop => return,
                    }
                })
            })
            .collect();
        Self {
            sender: Some(sender),
            workers,
            deliver: Arc::new(deliver),
            running,
            gate,
            queued_bytes,
        }
    }

    /// Counts every command in flight, shared with the exit path so it can
    /// report what is still running when the drain times out.
    pub fn running(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.running)
    }

    /// Queues `job`. Returns `false` once the pool is shut down or its queue
    /// is full (see [`QUEUE_CAPACITY`]); a full-queue drop is logged.
    pub fn submit(&self, job: impl FnOnce() + Send + 'static) -> bool {
        match &self.sender {
            Some(sender) => enqueue(
                sender,
                Box::new(job),
                None,
                &self.running,
                &self.gate,
                &self.queued_bytes,
                0,
            ),
            None => false,
        }
    }

    /// Queues one raw IPC message: ACL-check, run, deliver the response.
    /// An oversized message (`raw.len() > MAX_MESSAGE_BYTES`) is answered
    /// here instead of being queued.
    pub fn dispatch<H>(&self, handler: Arc<H>, acl: Arc<Acl>, window: String, raw: String) -> bool
    where
        H: CommandHandler + Send + Sync + 'static,
    {
        if reject_oversized(&raw, &window, &self.deliver) {
            return true;
        }
        let deliver = Arc::clone(&self.deliver);
        let id = raw_id(&raw);
        let Some(sender) = &self.sender else {
            return false;
        };
        let reply = Arc::clone(&self.deliver);
        let reply_window = window.clone();
        let bytes = raw.len();
        enqueue(
            sender,
            Box::new(move || {
                dispatch_and_deliver(&*handler, &acl, &window, &raw, &deliver);
            }),
            Some((id, &reply_window, &reply)),
            &self.running,
            &self.gate,
            &self.queued_bytes,
            bytes,
        )
    }

    /// A `'static` copy of [`dispatch`](Self::dispatch) for callbacks that
    /// outlive this pool value (the pool itself stays alive until the app
    /// exits, so its sender does too). `None` once the pool is shut down.
    pub fn submit_handle(&self) -> Option<SubmitHandle> {
        Some(SubmitHandle {
            sender: self.sender.clone()?,
            deliver: Arc::clone(&self.deliver),
            running: Arc::clone(&self.running),
            gate: self.gate.clone(),
            queued_bytes: Arc::clone(&self.queued_bytes),
        })
    }

    /// Waits until every queued and running command has finished, at most
    /// `timeout`. Returns `false` when the timeout expired first; the
    /// commands still in flight are left running (the pool is not killed).
    pub fn wait_until_quiet(&self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let mut backoff = std::time::Duration::from_millis(1);
        while self.running.load(AtomicOrdering::SeqCst) > 0 {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(backoff);
            backoff = (backoff * 2).min(std::time::Duration::from_millis(50));
        }
        true
    }

    /// Stops accepting jobs and joins the workers.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        // Refuse new enqueues before the Stops, so nothing lands behind one.
        self.gate
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stopping = true;
        if let Some(sender) = self.sender.take() {
            // One Stop per worker. Workers no longer wait for every sender to
            // drop: SubmitHandle clones live on in webview callbacks, so
            // waiting on the channel would hang the join.
            for _ in 0..self.workers.len() {
                let _ = sender.send(Command::Stop);
            }
        }
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Dispatch one raw message on a worker and deliver its reply. A command
/// panic would otherwise leave the frontend promise pending forever: the
/// guard answers it with a backend error, then the pool logs the panic.
fn dispatch_and_deliver<H: CommandHandler + ?Sized>(
    handler: &H,
    acl: &Acl,
    window: &str,
    raw: &str,
    deliver: &Arc<Deliver>,
) {
    let guard = PanicReply {
        deliver: Arc::clone(deliver),
        window,
        raw,
        armed: std::sync::atomic::AtomicBool::new(true),
    };
    if let Some(response) = dispatch(handler, acl, window, raw) {
        deliver(window.to_string(), response);
    }
    guard.disarm();
}

/// On drop without [`disarm`](Self::disarm), delivers a backend-error reply
/// for the in-flight message so a panicking command never leaves the
/// frontend promise pending.
struct PanicReply<'a> {
    deliver: Arc<Deliver>,
    window: &'a str,
    raw: &'a str,
    armed: std::sync::atomic::AtomicBool,
}

impl PanicReply<'_> {
    fn disarm(&self) {
        self.armed
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

impl Drop for PanicReply<'_> {
    fn drop(&mut self) {
        if !self.armed.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        // Only a panic drops this while armed, so the stack is unwinding.
        // A panic in here would abort the process (panic while unwinding):
        // the reply is best effort, so a failure is swallowed.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(invoke) = parse_invoke(self.raw) else {
                return;
            };
            let response = Err(InvokeError::Backend);
            self.deliver.as_ref()(
                self.window.to_string(),
                format_response(invoke.id(), &response),
            );
        }));
    }
}

/// Serializes enqueues against [`WorkerPool::stop`]: `stopping` is set under
/// the lock, so no command can be sent after it.
#[derive(Clone)]
struct Gate(Arc<Mutex<Stopping>>);

struct Stopping {
    stopping: bool,
}

/// A `'static` handle that queues raw IPC messages on a pool's workers.
#[derive(Clone)]
pub struct SubmitHandle {
    sender: mpsc::SyncSender<Command>,
    deliver: Arc<Deliver>,
    /// Shared in-flight count, so the handle's jobs are drained too.
    running: Arc<AtomicUsize>,
    /// Shared with the pool: `dispatch` returns `false` once it stops.
    gate: Gate,
    /// Shared with the pool: the byte budget of the queue.
    queued_bytes: Arc<AtomicUsize>,
}

impl SubmitHandle {
    /// Queues one raw IPC message: ACL-check, run, deliver the response.
    /// Returns `false` once the pool is shut down.
    /// An oversized message (`raw.len() > MAX_MESSAGE_BYTES`) is answered
    /// here instead of being queued.
    pub fn dispatch<H>(&self, handler: Arc<H>, acl: Arc<Acl>, window: String, raw: String) -> bool
    where
        H: CommandHandler + Send + Sync + ?Sized + 'static,
    {
        if reject_oversized(&raw, &window, &self.deliver) {
            return true;
        }
        let deliver = Arc::clone(&self.deliver);
        let id = raw_id(&raw);
        let reply = Arc::clone(&self.deliver);
        let reply_window = window.clone();
        let bytes = raw.len();
        enqueue(
            &self.sender,
            Box::new(move || {
                dispatch_and_deliver(&*handler, &acl, &window, &raw, &deliver);
            }),
            Some((id, &reply_window, &reply)),
            &self.running,
            &self.gate,
            &self.queued_bytes,
            bytes,
        )
    }
}

/// Queues `command` without blocking, for the UI thread. Returns `false` when
/// the pool is gone or the queue is full; a full-queue drop of an IPC message
/// is logged and answered with a `busy` error, so its promise settles.
///
/// A queued command counts as running from here until its worker finishes it,
/// which is what the exit path waits on.
fn enqueue(
    sender: &mpsc::SyncSender<Command>,
    job: Job,
    reply: Option<(Option<u32>, &str, &Arc<Deliver>)>,
    running: &AtomicUsize,
    gate: &Gate,
    queued_bytes: &AtomicUsize,
    bytes: usize,
) -> bool {
    // Held across the check and the send: `stop` takes it before queueing the
    // Stops, so a command is either sent before them (and drained) or
    // refused, never left behind a Stop.
    let locked = gate
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if locked.stopping {
        return false;
    }
    // Reserve the bytes before sending: a worker gives them back when it
    // finishes the command, so the queue never holds more than the budget.
    let reserved = queued_bytes
        .try_update(AtomicOrdering::SeqCst, AtomicOrdering::SeqCst, |held| {
            held.checked_add(bytes)
                .filter(|total| *total <= QUEUE_BYTE_CAPACITY)
        })
        .is_ok();
    running.fetch_add(1, AtomicOrdering::SeqCst);
    // `Some` when the queue refused the message (full, or over the byte
    // budget): the sender settles its promise with `busy`. A stopped or
    // disconnected pool answers nothing, as before.
    let refused = if reserved {
        match sender.try_send(Command::Run { job, bytes }) {
            Ok(()) => None,
            Err(mpsc::TrySendError::Full(_)) => {
                queued_bytes.fetch_sub(bytes, AtomicOrdering::SeqCst);
                Some(())
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                queued_bytes.fetch_sub(bytes, AtomicOrdering::SeqCst);
                // The job is dropped with the channel: nothing will finish it,
                // so its running count comes back here or `wait_until_quiet`
                // waits out its whole timeout.
                running.fetch_sub(1, AtomicOrdering::SeqCst);
                None
            }
        }
    } else {
        Some(())
    };
    if refused.is_some() || !reserved {
        running.fetch_sub(1, AtomicOrdering::SeqCst);
    }
    drop(locked);
    if refused.is_some() {
        // Outside the gate: delivering a reply takes the webview lock and may
        // run JS, and a re-entrant IPC callback must not deadlock on the gate.
        if let Some((id, window, deliver)) = reply {
            eprintln!("rattlekit: worker queue full, answering busy for command {id:?}");
            if let Some(id) = id {
                let response = Err(InvokeError::App {
                    code: "busy".into(),
                    message: "worker queue is full, try again".into(),
                    data: Value::Null,
                });
                deliver(window.to_string(), format_response(id, &response));
            }
        } else {
            eprintln!("rattlekit: worker queue full, dropping command");
        }
    }
    reserved && refused.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    // Derived from what parse_invoke may return, not from the inputs I chose:
    // anything it accepts must survive a format/parse round trip unchanged.
    #[test]
    fn parse_invoke_only_returns_round_trippable_invokes() {
        let fragments = [
            "{",
            "}",
            "\"cmd\"",
            "\"args\"",
            ":0",
            ":4294967295",
            ":4294967296",
            "null",
            "[]",
            ",",
            "\\\"",
            "\\\\",
            "é",
            "\\u0000",
        ];
        let mut inputs: Vec<String> = fragments.iter().map(|f| f.to_string()).collect();
        for a in fragments {
            for b in fragments {
                inputs.push(format!("{a}{b}"));
            }
        }
        for input in inputs {
            if let Some(invoke) = parse_invoke(&input) {
                let round = json!({
                    "id": invoke.id(),
                    "command": invoke.command(),
                    "payload": invoke.payload(),
                })
                .to_string();
                let again = parse_invoke(&round).expect("a parsed invoke must re-parse");
                assert_eq!(again.id(), invoke.id(), "{input:?}");
                assert_eq!(again.command(), invoke.command(), "{input:?}");
                assert_eq!(again.payload(), invoke.payload(), "{input:?}");
            }
        }
    }
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    fn handler(invoke: Invoke) -> InvokeResponse {
        match invoke.command() {
            "echo" => Ok(invoke.payload().clone()),
            _ => Err(InvokeError::CommandNotFound),
        }
    }

    /// Allows `echo` for the `main` window only.
    fn acl_main_only() -> Acl {
        let config: rattlekit_config::config::Config = serde_json::from_str(
            r#"{"productName":"t","version":"0.0.1","identifier":"com.example.t",
                "app":{"security":{"capabilities":[{"identifier":"main","windows":["main"],"permissions":["allow-echo"]}]}}}"#,
        )
        .unwrap();
        Acl::from_config(&config, std::path::Path::new(".")).unwrap()
    }

    #[test]
    fn parses_valid_envelope() {
        let invoke = parse_invoke(r#"{"id":3,"command":"echo","payload":{"a":1}}"#).unwrap();
        assert_eq!(invoke.id(), 3);
        assert_eq!(invoke.command(), "echo");
        assert_eq!(invoke.payload(), &json!({"a": 1}));
    }

    #[test]
    fn rejects_missing_field() {
        assert_eq!(parse_invoke(r#"{"id":3,"command":"echo"}"#), None);
    }

    #[test]
    fn rejects_unknown_field() {
        assert_eq!(
            parse_invoke(r#"{"id":3,"command":"echo","payload":null,"extra":true}"#),
            None
        );
    }

    #[test]
    fn rejects_a_page_supplied_window_field() {
        // The label is host-side: an envelope naming one is malformed, never
        // trusted.
        assert_eq!(
            parse_invoke(r#"{"id":3,"command":"echo","payload":null,"window":"main"}"#),
            None
        );
    }

    #[test]
    fn dispatch_sets_the_window_label_from_the_host() {
        let seen = Arc::new(Mutex::new(String::new()));
        let sink = Arc::clone(&seen);
        let handler = move |invoke: Invoke| {
            *sink.lock().unwrap() = invoke.window().to_string();
            Ok(Value::Null)
        };
        let acl = acl_main_only();
        assert!(dispatch(
            &handler,
            &acl,
            "main",
            r#"{"id":1,"command":"echo","payload":null}"#
        )
        .is_some());
        assert_eq!(*seen.lock().unwrap(), "main");
        // A bare invoke carries no label.
        assert_eq!(Invoke::new(1, "echo", Value::Null).window(), "");
    }

    #[test]
    fn token_is_optional_in_the_envelope() {
        let bare = parse_invoke(r#"{"id":3,"command":"echo","payload":null}"#).unwrap();
        assert_eq!(bare.token(), None);
        let with =
            parse_invoke(r#"{"id":3,"command":"echo","payload":null,"token":"ab"}"#).unwrap();
        assert_eq!(with.token(), Some("ab"));
        // A non-string token is a malformed envelope, not a missing one.
        assert_eq!(
            parse_invoke(r#"{"id":3,"command":"echo","payload":null,"token":7}"#),
            None
        );
    }

    #[test]
    fn raw_token_reads_only_the_envelope() {
        assert_eq!(
            raw_token(r#"{"id":1,"command":"c","payload":null,"token":"ab"}"#).as_deref(),
            Some("ab")
        );
        // Escapes are decoded as serde would.
        assert_eq!(raw_token(r#"{"token":"a\u0062"}"#).as_deref(), Some("ab"));
        // A nested token (inside the payload, or a string) is not the envelope's.
        assert_eq!(raw_token(r#"{"payload":{"token":"ab"}}"#), None);
        assert_eq!(raw_token(r#"{"payload":"{\"token\":\"ab\"}"}"#), None);
        // Missing, non-string, or not an object at all.
        assert_eq!(raw_token(r#"{"id":1}"#), None);
        assert_eq!(raw_token(r#"{"token":7}"#), None);
        assert_eq!(raw_token("[]"), None);
        // Oversized: rejected without scanning the body.
        let raw = format!(
            r#"{{"token":"ab","payload":"{}"}}"#,
            "x".repeat(MAX_MESSAGE_BYTES)
        );
        assert!(raw.len() > MAX_MESSAGE_BYTES);
        assert_eq!(raw_token(&raw), None);
    }

    #[test]
    fn rejects_bad_json() {
        assert_eq!(parse_invoke("{not json"), None);
    }

    #[test]
    fn formats_response_with_id_7() {
        assert_eq!(
            format_response(7, &Ok(json!({"ok": true}))),
            r#"window.__RATTLEKIT__.resolve(7, true, JSON.parse("{\"ok\":true}"))"#
        );
        assert_eq!(
            format_response(7, &Err(InvokeError::CommandNotFound)),
            r#"window.__RATTLEKIT__.resolve(7, false, JSON.parse("{\"code\":\"command_not_found\",\"error\":\"command not found\"}"))"#
        );
    }

    #[test]
    fn proto_payload_is_parsed_not_spliced() {
        // As an object literal, `__proto__` would set the object's prototype.
        let payload = json!({"__proto__": {"polluted": true}});
        let script = format_response(3, &Ok(payload));
        assert!(script.contains("JSON.parse("), "{script}");
        assert_eq!(
            script,
            r#"window.__RATTLEKIT__.resolve(3, true, JSON.parse("{\"__proto__\":{\"polluted\":true}}"))"#
        );
    }

    #[test]
    fn payload_is_escaped_as_a_js_string_literal() {
        // Quotes, a newline and U+2028 must not break out of the literal.
        let payload = json!({"s": "a\"b\n\u{2028}c"});
        assert_eq!(
            format_response(4, &Ok(payload)),
            r#"window.__RATTLEKIT__.resolve(4, true, JSON.parse("{\"s\":\"a\\\"b\\n\u2028c\"}"))"#
        );
    }

    #[test]
    fn app_error_round_trips_through_format_response() {
        let error = InvokeError::App {
            code: "NOTE_MISSING".into(),
            message: "no note 42".into(),
            data: json!({ "id": 42 }),
        };
        let script = format_response(9, &Err(error));
        // serde_json without `preserve_order` sorts object keys.
        assert_eq!(
            script,
            r#"window.__RATTLEKIT__.resolve(9, false, JSON.parse("{\"code\":\"NOTE_MISSING\",\"data\":{\"id\":42},\"error\":\"no note 42\"}"))"#
        );
        // The literal after `false` decodes to valid JSON with every part kept.
        let literal = script
            .split_once(", false, JSON.parse(")
            .and_then(|(_, rest)| rest.strip_suffix("))"))
            .unwrap();
        let payload: String = serde_json::from_str(literal).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&payload).unwrap(),
            json!({"error": "no note 42", "code": "NOTE_MISSING", "data": {"id": 42}})
        );
    }

    #[test]
    fn wrap_command_dispatches() {
        let ok = wrap_command(&handler, Invoke::new(1, "echo", json!("hi")));
        assert_eq!(
            ok,
            r#"window.__RATTLEKIT__.resolve(1, true, JSON.parse("\"hi\""))"#
        );

        let err = wrap_command(&handler, Invoke::new(1, "missing", Value::Null));
        assert_eq!(
            err,
            r#"window.__RATTLEKIT__.resolve(1, false, JSON.parse("{\"code\":\"command_not_found\",\"error\":\"command not found\"}"))"#
        );
    }

    #[test]
    fn handle_raw_drops_malformed() {
        assert_eq!(handle_raw(&handler, "nope"), None);
        assert_eq!(
            handle_raw(&handler, r#"{"id":2,"command":"echo","payload":null}"#).as_deref(),
            Some(r#"window.__RATTLEKIT__.resolve(2, true, JSON.parse("null"))"#)
        );
    }

    #[test]
    fn malformed_with_an_id_gets_a_reply() {
        // Bad JSON, and a valid envelope missing a field: both settle the
        // promise instead of leaving it pending.
        assert_eq!(
            handle_raw(&handler, r##"{"id":4,"command":"echo","payload":#}"##).as_deref(),
            Some(
                r#"window.__RATTLEKIT__.resolve(4, false, JSON.parse("{\"code\":\"invalid_request\",\"error\":\"invalid message\"}"))"#
            )
        );
        assert_eq!(
            dispatch(
                &handler,
                &Acl::default(),
                "main",
                r#"{"id":5,"command":"echo"}"#
            )
            .as_deref(),
            Some(
                r#"window.__RATTLEKIT__.resolve(5, false, JSON.parse("{\"code\":\"invalid_request\",\"error\":\"invalid message\"}"))"#
            )
        );
    }

    #[test]
    fn malformed_without_an_id_stays_silent() {
        assert_eq!(
            dispatch(&handler, &Acl::default(), "main", "{not json"),
            None
        );
        assert_eq!(
            dispatch(&handler, &Acl::default(), "main", r#"{"command":"echo"}"#),
            None
        );
        // An id the envelope cannot carry is not one either.
        assert_eq!(
            dispatch(
                &handler,
                &Acl::default(),
                "main",
                r#"{"id":-1,"command":"echo","payload":null}"#
            ),
            None
        );
    }

    #[test]
    fn oversized_message_is_rejected_with_a_reply() {
        assert_eq!(MAX_MESSAGE_BYTES, 8 * 1024 * 1024);
        let pad = "x".repeat(MAX_MESSAGE_BYTES);
        let raw = format!(r#"{{"id":6,"command":"echo","payload":"{pad}"}}"#);
        assert!(raw.len() > MAX_MESSAGE_BYTES);
        assert_eq!(
            dispatch(&handler, &Acl::default(), "main", &raw).as_deref(),
            Some(
                r#"window.__RATTLEKIT__.resolve(6, false, JSON.parse("{\"code\":\"message_too_large\",\"error\":\"message too large\"}"))"#
            )
        );

        // The bound is on bytes, so exactly the limit still goes through.
        let head = r#"{"id":8,"command":"echo","payload":""#;
        let tail = r#""}"#;
        let exact = format!(
            "{head}{}{tail}",
            "x".repeat(MAX_MESSAGE_BYTES - head.len() - tail.len())
        );
        assert_eq!(exact.len(), MAX_MESSAGE_BYTES);
        assert!(dispatch(&handler, &Acl::default(), "main", &exact).is_some());

        // No id: nothing to settle, still silent.
        assert_eq!(
            dispatch(
                &handler,
                &Acl::default(),
                "main",
                &"x".repeat(MAX_MESSAGE_BYTES + 1)
            ),
            None
        );
    }

    #[test]
    fn worker_pool_rejects_an_oversized_message_without_queueing() {
        let (tx, rx) = mpsc::channel::<String>();
        let pool = WorkerPool::new(1, move |_window: String, script: String| {
            tx.send(script).unwrap();
        });
        let raw = format!(
            r#"{{"id":9,"command":"echo","payload":"{}"}}"#,
            "x".repeat(MAX_MESSAGE_BYTES)
        );
        assert!(pool.dispatch(
            Arc::new(handler as fn(Invoke) -> InvokeResponse),
            Arc::new(Acl::default()),
            "main".into(),
            raw
        ));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5))
                .expect("no reply for an oversized message"),
            r#"window.__RATTLEKIT__.resolve(9, false, JSON.parse("{\"code\":\"message_too_large\",\"error\":\"message too large\"}"))"#
        );
        pool.shutdown();
    }

    #[test]
    fn dispatch_checks_acl_before_handler() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let counting = move |invoke: Invoke| {
            counted.fetch_add(1, Ordering::SeqCst);
            handler(invoke)
        };
        let acl = acl_main_only();
        let raw = r#"{"id":1,"command":"echo","payload":"hi"}"#;

        assert_eq!(
            dispatch(&counting, &acl, "main", raw).unwrap(),
            r#"window.__RATTLEKIT__.resolve(1, true, JSON.parse("\"hi\""))"#
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Another window is not covered by the capability: denied, not run,
        // and answered exactly like an unknown command.
        assert_eq!(
            dispatch(&counting, &acl, "settings", raw).unwrap(),
            r#"window.__RATTLEKIT__.resolve(1, false, JSON.parse("{\"code\":\"command_not_found\",\"error\":\"command not found\"}"))"#
        );
        // The command itself is not allowed even in "main".
        assert_eq!(
            dispatch(
                &counting,
                &acl,
                "main",
                r#"{"id":2,"command":"other","payload":null}"#
            )
            .unwrap(),
            r#"window.__RATTLEKIT__.resolve(2, false, JSON.parse("{\"code\":\"command_not_found\",\"error\":\"command not found\"}"))"#
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dispatch_with_empty_acl_denies_everything() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let counting = move |invoke: Invoke| {
            counted.fetch_add(1, Ordering::SeqCst);
            handler(invoke)
        };
        assert_eq!(
            dispatch(
                &counting,
                &Acl::default(),
                "main",
                r#"{"id":1,"command":"echo","payload":null}"#
            )
            .unwrap(),
            r#"window.__RATTLEKIT__.resolve(1, false, JSON.parse("{\"code\":\"command_not_found\",\"error\":\"command not found\"}"))"#
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn worker_pool_returns_before_a_slow_command_finishes() {
        let started = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let done = Arc::new(AtomicBool::new(false));
        let pool = WorkerPool::new(1, |_window, _script| {});

        let (job_started, job_release, job_done) = (started.clone(), release.clone(), done.clone());
        let start = Instant::now();
        assert!(pool.submit(move || {
            job_started.wait();
            job_release.wait();
            job_done.store(true, Ordering::SeqCst);
        }));
        // submit returned while the job is still blocked on the worker.
        assert!(start.elapsed() < Duration::from_secs(5));
        started.wait();
        assert!(!done.load(Ordering::SeqCst));
        release.wait();
        pool.shutdown();
        assert!(done.load(Ordering::SeqCst));
    }

    #[test]
    fn worker_pool_delivers_the_response() {
        let delivered = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&delivered);
        let pool = WorkerPool::new(2, move |window, script| {
            assert_eq!(window, "main");
            sink.lock().unwrap().push(script);
        });
        assert!(pool.dispatch(
            Arc::new(handler as fn(Invoke) -> InvokeResponse),
            Arc::new(acl_main_only()),
            "main".into(),
            r#"{"id":5,"command":"echo","payload":1}"#.into(),
        ));
        let wait = Instant::now();
        while delivered.lock().unwrap().is_empty() && wait.elapsed() < Duration::from_secs(5) {
            thread::yield_now();
        }
        assert_eq!(
            delivered.lock().unwrap().as_slice(),
            [r#"window.__RATTLEKIT__.resolve(5, true, JSON.parse("1"))"#]
        );
        pool.shutdown();
    }

    #[test]
    fn denied_and_unknown_commands_look_the_same() {
        let acl = acl_main_only();
        let denied = dispatch(
            &handler,
            &acl,
            "settings",
            r#"{"id":1,"command":"echo","payload":null}"#,
        );
        let unknown = dispatch(
            &handler,
            &acl,
            "main",
            r#"{"id":1,"command":"missing","payload":null}"#,
        );
        assert_eq!(denied, unknown);
    }

    #[test]
    fn worker_pool_drops_with_a_live_submit_handle() {
        let pool = WorkerPool::new(1, |_, _| {});
        let handle = pool.submit_handle().unwrap();
        let (done, finished) = mpsc::channel();
        let joiner = thread::spawn(move || {
            drop(pool);
            // The handle's sender clone outlives the pool: the workers must
            // still exit, or this thread never reaches the send.
            let _ = handle;
            done.send(()).unwrap();
        });
        finished
            .recv_timeout(Duration::from_secs(5))
            .expect("dropping the pool with a live SubmitHandle deadlocked");
        joiner.join().unwrap();
    }

    #[test]
    fn panicking_job_does_not_stop_later_jobs() {
        let pool = WorkerPool::new(1, |_, _| {});
        let (done, finished) = mpsc::channel();
        assert!(pool.submit(|| panic!("boom")));
        assert!(pool.submit(move || done.send(()).unwrap()));
        finished
            .recv_timeout(Duration::from_secs(5))
            .expect("a panicking job killed its worker");
        pool.shutdown();
    }

    #[test]
    fn panicking_command_still_answers_the_frontend() {
        let (tx, rx) = mpsc::channel::<String>();
        let pool = WorkerPool::new(1, move |_window: String, script: String| {
            tx.send(script).unwrap();
        });
        let acl = Arc::new(acl_main_only());
        let handler: Arc<fn(Invoke) -> InvokeResponse> = Arc::new(|_| panic!("boom"));
        assert!(pool.dispatch(
            handler,
            acl,
            "main".into(),
            r#"{"id":5,"command":"echo","payload":null}"#.into()
        ));
        let reply = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("no reply after a panic");
        assert_eq!(
            reply,
            r#"window.__RATTLEKIT__.resolve(5, false, JSON.parse("{\"code\":\"backend_error\",\"error\":\"backend error\"}"))"#
        );
        pool.shutdown();
    }

    #[test]
    fn worker_pool_refuses_jobs_once_stopped() {
        let mut pool = WorkerPool::new(1, |_, _| {});
        assert!(pool.submit(|| {}));
        pool.stop();
        assert!(!pool.submit(|| {}));
    }

    #[test]
    fn raw_id_reads_only_the_top_level_id() {
        // A nested id is not the envelope's: the second one settles it.
        assert_eq!(raw_id(r#"{"payload":{"id":1},"id":2}"#), Some(2));
        assert_eq!(raw_id(r#"{"id":7}"#), Some(7));
        assert_eq!(raw_id(r#"{"id": 7"#), None);
        // Whitespace around the value is what serde accepts too.
        assert_eq!(raw_id(r#"{"id": 7, "command":"x"}"#), Some(7));
        // An id inside a string is not a member.
        assert_eq!(raw_id(r#"{"a":"\"id\":9","id":3}"#), Some(3));
        // Arrays and escaped strings before it are skipped correctly.
        assert_eq!(raw_id(r#"{"a":["x",{"id":1}] ,"b":"}","id":4}"#), Some(4));
        assert_eq!(raw_id(r#"{"payload":{"id":1},"id":"2"}"#), None);
        assert_eq!(raw_id(r#"{"id":5,"payload":null}"#), Some(5));
        assert_eq!(raw_id(r#"{"id":4294967296}"#), None);
        // serde decodes key escapes, so this is the id field too.
        assert_eq!(raw_id(r#"{"\u0069d":5,"payload":null}"#), Some(5));
        assert_eq!(raw_id("not json"), None);
    }

    #[test]
    fn worker_pool_refuses_jobs_when_the_queue_is_full() {
        let pool = WorkerPool::new(1, |_, _| {});
        // Hold the only worker so the queue cannot drain while we fill it.
        let release = Arc::new(Barrier::new(2));
        let blocked = Arc::clone(&release);
        let (started_tx, started) = mpsc::channel();
        assert!(pool.submit(move || {
            started_tx.send(()).unwrap();
            blocked.wait();
        }));
        // Only with the worker busy is the queue's capacity the full bound.
        started.recv().unwrap();

        // Exactly QUEUE_CAPACITY jobs fit; the next one is refused, not
        // blocked on. Release first so a wrong count cannot deadlock.
        let mut accepted = 0usize;
        for _ in 0..QUEUE_CAPACITY {
            accepted += usize::from(pool.submit(|| {}));
        }
        let refused = pool.submit(|| {});
        release.wait();
        pool.shutdown();
        assert_eq!(accepted, QUEUE_CAPACITY);
        assert!(!refused);
    }

    #[test]
    fn enqueue_refuses_over_the_byte_budget() {
        // A worker that never runs the job, so the reservation stays held.
        let (sender, _receiver) = mpsc::sync_channel::<Command>(4);
        let running = AtomicUsize::new(0);
        let gate = Gate(Arc::new(Mutex::new(Stopping { stopping: false })));
        let queued_bytes = AtomicUsize::new(0);
        let replies = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&replies);
        let deliver: Arc<Deliver> = Arc::new(move |_: String, response: String| {
            collected.lock().unwrap().push(response);
        });
        let reply_window = "main".to_string();

        // Just under the budget fits; one more byte does not.
        assert!(enqueue(
            &sender,
            Box::new(|| {}),
            Some((Some(1), &reply_window, &deliver)),
            &running,
            &gate,
            &queued_bytes,
            QUEUE_BYTE_CAPACITY,
        ));
        assert!(!enqueue(
            &sender,
            Box::new(|| {}),
            Some((Some(2), &reply_window, &deliver)),
            &running,
            &gate,
            &queued_bytes,
            1,
        ));
        // The refused message's promise was settled with `busy`, and only it.
        let replies = replies.lock().unwrap();
        assert_eq!(replies.len(), 1);
        assert!(replies[0].contains("busy"), "{}", replies[0]);
        assert_eq!(
            queued_bytes.load(AtomicOrdering::SeqCst),
            QUEUE_BYTE_CAPACITY
        );
    }

    #[test]
    fn enqueue_on_a_disconnected_channel_gives_the_running_count_back() {
        // The receiver is gone: the job is dropped, so it must not stay
        // counted as running.
        let (sender, receiver) = mpsc::sync_channel::<Command>(4);
        drop(receiver);
        let running = AtomicUsize::new(0);
        let gate = Gate(Arc::new(Mutex::new(Stopping { stopping: false })));
        let queued_bytes = AtomicUsize::new(0);
        let deliver: Arc<Deliver> = Arc::new(|_: String, _: String| {});
        enqueue(
            &sender,
            Box::new(|| {}),
            Some((Some(1), "main", &deliver)),
            &running,
            &gate,
            &queued_bytes,
            0,
        );
        assert_eq!(running.load(AtomicOrdering::SeqCst), 0);
        assert_eq!(queued_bytes.load(AtomicOrdering::SeqCst), 0);
    }

    #[test]
    fn worker_pool_runs_as_many_commands_at_once_as_its_size() {
        // Four jobs each hold until all five parties (four workers + test)
        // arrive: only a pool of at least four workers gets there.
        let all = Arc::new(Barrier::new(5));
        let pool = WorkerPool::new(4, |_, _| {});
        for _ in 0..4 {
            let all = Arc::clone(&all);
            assert!(pool.submit(move || {
                all.wait();
            }));
        }
        all.wait();
        pool.shutdown();
    }

    #[test]
    fn wait_until_quiet_waits_for_a_slow_command() {
        let pool = WorkerPool::new(1, |_, _| {});
        let (started, start) = mpsc::channel();
        let (release, go) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        assert!(pool.submit(move || {
            started.send(()).unwrap();
            go.recv().unwrap();
            done.send(()).unwrap();
        }));
        start
            .recv_timeout(Duration::from_secs(5))
            .expect("job never started");
        // Still running: the drain must not report quiet.
        let running = pool.running();
        assert_eq!(running.load(AtomicOrdering::SeqCst), 1);
        assert!(!pool.wait_until_quiet(Duration::from_millis(20)));
        release.send(()).unwrap();
        finished
            .recv_timeout(Duration::from_secs(5))
            .expect("job never finished");
        assert!(pool.wait_until_quiet(Duration::from_secs(5)));
        assert_eq!(running.load(AtomicOrdering::SeqCst), 0);
        pool.shutdown();
    }

    #[test]
    fn wait_until_quiet_times_out_on_a_stuck_command() {
        let pool = WorkerPool::new(1, |_, _| {});
        // The job parks on a channel nobody ever sends to: it never returns.
        let (_release, stuck) = mpsc::channel::<()>();
        let running = pool.running();
        assert!(pool.submit(move || {
            let _ = stuck.recv();
        }));
        let start = Instant::now();
        assert!(!pool.wait_until_quiet(Duration::from_millis(50)));
        assert!(start.elapsed() >= Duration::from_millis(50));
        // Still counted as running, which is what the exit path reports.
        assert_eq!(running.load(AtomicOrdering::SeqCst), 1);
        // Dropping the pool would join the stuck worker forever; the exit
        // path leaks it for the same reason.
        std::mem::forget(pool);
    }
}
