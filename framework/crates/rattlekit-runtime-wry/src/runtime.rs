//! wry/tao runtime implementation.
//!
//! The tao event loop owns the main thread. Work that must touch a window or
//! webview is applied inline when the caller already runs on the main
//! thread's loop, and posted through the event loop proxy otherwise.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Deref;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::Duration;

use rattlekit_runtime::{
    origin_matches, origin_of, AssetRequest, CloseHook, DrainWork, EventProxy, IpcMessage,
    NavigationHandler, NewWindowHandler, PageLoadHandler, Runtime, RuntimeBackend, RuntimeError,
    RuntimeHandle, WebviewAttributes, WebviewId, WindowAction, WindowAttributes, WindowId,
};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{
    ControlFlow, EventLoop, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget,
};
use tao::platform::run_return::EventLoopExtRunReturn;
use tao::window::{Window, WindowBuilder};
use wry::{WebView, WebViewBuilder};

/// Work posted from any thread to the runtime's main thread.
pub enum RuntimeCommand {
    /// Create a window; the reply fires once it exists or fails.
    CreateWindow {
        /// Runtime-assigned identifier, allocated by the caller.
        id: u32,
        /// Attributes of the window.
        attrs: WindowAttributes,
        /// Result channel back to the caller.
        reply: mpsc::Sender<Result<(), RuntimeError>>,
    },
    /// Create a webview inside `window`.
    CreateWebview {
        /// Runtime-assigned webview identifier.
        id: u32,
        /// Owning window identifier.
        window: u32,
        /// Attributes of the webview.
        attrs: WebviewAttributes,
        /// Result channel back to the caller.
        reply: mpsc::Sender<Result<(), RuntimeError>>,
    },
    /// Evaluate JavaScript in a webview.
    EvaluateScript {
        /// Target webview identifier.
        webview: u32,
        /// Source to evaluate.
        js: String,
    },
    /// Change a window's title; the reply fires once it is applied.
    SetWindowTitle {
        /// Target window identifier.
        window: u32,
        /// New title.
        title: String,
        /// Result channel back to the caller.
        reply: mpsc::Sender<Result<(), RuntimeError>>,
    },
    /// Apply one window action; the reply fires once it is applied.
    WindowAction {
        /// Target window identifier.
        window: u32,
        /// The change to apply.
        action: WindowAction,
        /// Result channel back to the caller.
        reply: mpsc::Sender<Result<(), RuntimeError>>,
    },
    /// Open or close a webview's devtools.
    SetDevtools {
        /// Target webview identifier.
        webview: u32,
        /// Whether to open (or close) the inspector.
        open: bool,
        /// Result channel back to the caller.
        reply: mpsc::Sender<Result<(), RuntimeError>>,
    },
    /// Install the close hook; the reply fires once it is installed.
    SetCloseHook {
        /// The hook deciding whether a window may close.
        hook: CloseHook,
        /// Result channel back to the caller.
        reply: mpsc::Sender<Result<(), RuntimeError>>,
    },
    /// Give a window focus. tao reports no result, so nothing comes back.
    FocusWindow {
        /// Target window identifier.
        window: u32,
    },
    /// Close a window; the reply fires once it is removed.
    CloseWindow {
        /// Target window identifier.
        window: u32,
        /// Result channel back to the caller.
        reply: mpsc::Sender<Result<(), RuntimeError>>,
    },
    /// Prism 0001: show or hide a webview without closing it (its session,
    /// history and scroll position survive). Tab switching, lock screens.
    SetWebviewVisible {
        webview: u32,
        visible: bool,
        reply: mpsc::Sender<Result<(), RuntimeError>>,
    },
    /// Prism 0001: load a URL in a webview, keeping its history.
    NavigateWebview {
        webview: u32,
        url: String,
        reply: mpsc::Sender<Result<(), RuntimeError>>,
    },
    /// Prism 0001: close a webview and drop its session.
    CloseWebview {
        webview: u32,
        reply: mpsc::Sender<Result<(), RuntimeError>>,
    },
    /// Prism 0001: go back one entry in the webview's session history.
    WebviewBack {
        webview: u32,
        reply: mpsc::Sender<Result<(), RuntimeError>>,
    },
    /// Prism 0001: go forward one entry in the webview's session history.
    WebviewForward {
        webview: u32,
        reply: mpsc::Sender<Result<(), RuntimeError>>,
    },
    /// Prism 0001: set the webview's zoom level (1.0 = default).
    SetWebviewZoom {
        webview: u32,
        zoom: f64,
        reply: mpsc::Sender<Result<(), RuntimeError>>,
    },
    /// Prism 0001: query the URL a webview currently shows.
    WebviewUrl {
        webview: u32,
        reply: mpsc::Sender<Result<String, RuntimeError>>,
    },
    /// Prism 0001: repack a webview in its GtkBox (expand, fixed height).
    SetWebviewPacking {
        webview: u32,
        expand: bool,
        height_request: Option<i32>,
        reply: mpsc::Sender<Result<(), RuntimeError>>,
    },
    /// Run a boxed closure on the main thread.
    Task(Box<dyn FnOnce() + Send>),
}

/// Event type of the runtime's tao event loop.
pub enum RuntimeEvent {
    /// Work to apply on the main thread.
    Command(RuntimeCommand),
    /// Wake the loop so it drains the pending queue. The loop idles in
    /// `ControlFlow::Wait`, so queued work from the main thread would
    /// otherwise sit until the next OS event.
    Wake,
    /// The app asked the runtime to exit.
    Exit,
}

/// A command queued while the caller is already on the main thread.
enum Pending {
    CreateWindow {
        id: u32,
        attrs: WindowAttributes,
    },
    CreateWebview {
        id: u32,
        window: u32,
        attrs: WebviewAttributes,
    },
    EvaluateScript {
        webview: u32,
        js: String,
    },
    SetWindowTitle {
        window: u32,
        title: String,
    },
    WindowAction {
        window: u32,
        action: WindowAction,
    },
    SetDevtools {
        webview: u32,
        open: bool,
    },
    SetCloseHook {
        hook: CloseHook,
    },
    FocusWindow {
        window: u32,
    },
    CloseWindow {
        window: u32,
    },
    // Prism 0001: queued webview operations (applied on the loop thread).
    SetWebviewVisible { webview: u32, visible: bool },
    NavigateWebview { webview: u32, url: String },
    CloseWebview { webview: u32 },
    WebviewBack { webview: u32 },
    WebviewForward { webview: u32 },
    SetWebviewZoom { webview: u32, zoom: f64 },
    SetWebviewPacking {
        webview: u32,
        expand: bool,
        height_request: Option<i32>,
    },
    Task(Box<dyn FnOnce() + Send>),
}

/// State shared between `RuntimeHandle`s and the main thread.
struct Shared {
    proxy: EventLoopProxy<RuntimeEvent>,
    next_window: AtomicU32,
    next_webview: AtomicU32,
    pending: Mutex<Vec<Pending>>,
    /// Set once the event loop reached `LoopDestroyed`. Calls that block on a
    /// reply poll it, so a worker never outlives a loop that will never run
    /// its command (the macOS `terminate:` path exits the process without
    /// dropping the loop's queued events).
    closed: AtomicBool,
}

/// Main-thread-owned window and webview state. Neither tao's `Window` nor
/// wry's `WebView` is `Send`, so this can never live in a cross-thread map.
#[derive(Default)]
struct MainState {
    windows: HashMap<u32, WindowState>,
    /// The app's window-label -> webview map, pruned as windows close. Workers
    /// only post their sends, so a closed window is never noticed there.
    webviews: Option<Arc<Mutex<HashMap<String, WebviewId>>>>,
    /// The app's window-label -> window map, pruned in the same places.
    window_labels: Option<Arc<Mutex<HashMap<String, WindowId>>>>,
    /// Work the app asked to run once the loop exits (after the drain).
    on_exit: Option<Box<dyn FnOnce()>>,
    /// Decides whether a window may close; installed by the app.
    close_hook: Option<CloseHook>,
    /// The exit path's one-shot state, set by [`WryRuntime::run_exit`].
    exit_work: Option<ExitWork>,
}

struct WindowState {
    /// Config label of the window, used for window-scoped capability checks.
    label: String,
    // Declared before the window so webviews drop first when the window closes.
    webviews: Vec<(u32, WebView)>,
    window: Window,
    /// Prism 0004: the packing (`expand`, `height_request`) recorded per
    /// webview. Linux repacks a GtkBox child; Windows has no GtkBox and
    /// lays every webview out by hand from this table (see
    /// [`relayout_windows`]).
    packings: HashMap<u32, (bool, Option<i32>)>,
}

thread_local! {
    /// The loop's [`MainState`], so a call made from the loop thread can apply
    /// its work inline instead of queueing it.
    static MAIN: RefCell<MainState> = RefCell::new(MainState::default());
}

static MAIN_THREAD: OnceLock<ThreadId> = OnceLock::new();

/// Whether the caller is the thread that runs the event loop. Before a
/// runtime exists there is no loop to post to, so assume yes and queue.
fn on_main_thread() -> bool {
    MAIN_THREAD
        .get()
        .is_none_or(|id| *id == std::thread::current().id())
}

/// How a call from this thread is delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delivery {
    /// Apply now, before returning.
    Inline,
    /// Queue for the event loop.
    Queued,
}

/// On the loop's thread work applies inline; elsewhere it is posted, which
/// keeps the UI thread free of waiting on a webview.
fn delivery(on_main_thread: bool) -> Delivery {
    if on_main_thread {
        Delivery::Inline
    } else {
        Delivery::Queued
    }
}

fn lock_error() -> RuntimeError {
    RuntimeError::MainThread("pending queue poisoned".into())
}

fn enqueue(queue: &Mutex<Vec<Pending>>, item: Pending) -> Result<(), RuntimeError> {
    queue.lock().map_err(|_| lock_error())?.push(item);
    Ok(())
}

fn drain_queue(queue: &Mutex<Vec<Pending>>) -> Result<Vec<Pending>, RuntimeError> {
    Ok(std::mem::take(
        &mut *queue.lock().map_err(|_| lock_error())?,
    ))
}

/// Run `f` against the loop's state. `None` when that state is borrowed
/// already (a call re-entered from inside a drain): the caller then posts
/// instead of panicking.
fn with_main_state<R>(f: impl FnOnce(&mut MainState) -> R) -> Option<R> {
    MAIN.try_with(|main| {
        let mut state = main.try_borrow_mut().ok()?;
        Some(f(&mut state))
    })
    .ok()
    .flatten()
}

/// Backend shared by every handle of one runtime.
struct WryBackend {
    shared: Arc<Shared>,
}

impl WryBackend {
    fn send(&self, command: RuntimeCommand) -> Result<(), RuntimeError> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(RuntimeError::Closed);
        }
        self.shared
            .proxy
            .send_event(RuntimeEvent::Command(command))
            .map_err(|_| RuntimeError::Closed)
    }

    /// Waits for a reply posted by the loop. Instead of blocking forever on
    /// a command the loop can no longer run, gives up with
    /// [`RuntimeError::Closed`] once the loop reached `LoopDestroyed`.
    fn wait<T>(&self, answer: mpsc::Receiver<T>) -> Result<T, RuntimeError> {
        loop {
            match answer.recv_timeout(Duration::from_millis(50)) {
                Ok(value) => return Ok(value),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(RuntimeError::Closed),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.shared.closed.load(Ordering::Acquire) {
                        return Err(RuntimeError::Closed);
                    }
                }
            }
        }
    }

    /// Queues work from the loop's thread and wakes the loop to drain it.
    fn queue(&self, item: Pending) -> Result<(), RuntimeError> {
        enqueue(&self.shared.pending, item)?;
        self.shared
            .proxy
            .send_event(RuntimeEvent::Wake)
            .map_err(|_| RuntimeError::Closed)
    }

    fn evaluate(&self, webview: WebviewId, js: &str) -> Result<(), RuntimeError> {
        if delivery(on_main_thread()) == Delivery::Inline {
            // Already on the loop's thread: run the script now instead of
            // queueing it behind the next event.
            if let Some(result) = with_main_state(|state| evaluate_script(webview.0, js, state)) {
                return result;
            }
            // State busy (re-entered from a drain): wake the loop to apply it.
            enqueue(
                &self.shared.pending,
                Pending::EvaluateScript {
                    webview: webview.0,
                    js: js.to_string(),
                },
            )?;
            return self
                .shared
                .proxy
                .send_event(RuntimeEvent::Wake)
                .map_err(|_| RuntimeError::Closed);
        }
        self.send(RuntimeCommand::EvaluateScript {
            webview: webview.0,
            js: js.to_string(),
        })
    }
}

impl RuntimeBackend for WryBackend {
    fn create_window(&self, attrs: WindowAttributes) -> Result<WindowId, RuntimeError> {
        let id = self.shared.next_window.fetch_add(1, Ordering::Relaxed);
        if on_main_thread() {
            self.queue(Pending::CreateWindow { id, attrs })?;
            return Ok(WindowId(id));
        }
        let (reply, answer) = mpsc::channel();
        self.send(RuntimeCommand::CreateWindow { id, attrs, reply })?;
        self.wait(answer)??;
        Ok(WindowId(id))
    }

    fn create_webview(
        &self,
        window: WindowId,
        attrs: WebviewAttributes,
    ) -> Result<WebviewId, RuntimeError> {
        let id = self.shared.next_webview.fetch_add(1, Ordering::Relaxed);
        if on_main_thread() {
            self.queue(Pending::CreateWebview {
                id,
                window: window.0,
                attrs,
            })?;
            return Ok(WebviewId(id));
        }
        let (reply, answer) = mpsc::channel();
        self.send(RuntimeCommand::CreateWebview {
            id,
            window: window.0,
            attrs,
            reply,
        })?;
        self.wait(answer)??;
        Ok(WebviewId(id))
    }

    fn run_on_main_thread(&self, f: Box<dyn FnOnce() + Send>) -> Result<(), RuntimeError> {
        if on_main_thread() {
            self.queue(Pending::Task(f))
        } else {
            self.send(RuntimeCommand::Task(f))
        }
    }

    fn evaluate_script(&self, webview: WebviewId, js: &str) -> Result<(), RuntimeError> {
        self.evaluate(webview, js)
    }

    fn set_window_title(&self, window: WindowId, title: &str) -> Result<(), RuntimeError> {
        if on_main_thread() {
            return self.queue(Pending::SetWindowTitle {
                window: window.0,
                title: title.to_string(),
            });
        }
        let (reply, answer) = mpsc::channel();
        self.send(RuntimeCommand::SetWindowTitle {
            window: window.0,
            title: title.to_string(),
            reply,
        })?;
        self.wait(answer)?
    }

    fn window_action(&self, window: WindowId, action: WindowAction) -> Result<(), RuntimeError> {
        if on_main_thread() {
            return self.queue(Pending::WindowAction {
                window: window.0,
                action,
            });
        }
        let (reply, answer) = mpsc::channel();
        self.send(RuntimeCommand::WindowAction {
            window: window.0,
            action,
            reply,
        })?;
        self.wait(answer)?
    }

    fn set_devtools(&self, webview: WebviewId, open: bool) -> Result<(), RuntimeError> {
        if on_main_thread() {
            return self.queue(Pending::SetDevtools {
                webview: webview.0,
                open,
            });
        }
        let (reply, answer) = mpsc::channel();
        self.send(RuntimeCommand::SetDevtools {
            webview: webview.0,
            open,
            reply,
        })?;
        self.wait(answer)?
    }

    fn set_close_hook(&self, hook: CloseHook) -> Result<(), RuntimeError> {
        if on_main_thread() {
            return self.queue(Pending::SetCloseHook { hook });
        }
        let (reply, answer) = mpsc::channel();
        self.send(RuntimeCommand::SetCloseHook { hook, reply })?;
        self.wait(answer)?
    }

    fn focus_window(&self, window: WindowId) {
        // tao reports no result for focus, so there is nothing to wait for.
        let _ = if on_main_thread() {
            self.queue(Pending::FocusWindow { window: window.0 })
        } else {
            self.send(RuntimeCommand::FocusWindow { window: window.0 })
        };
    }

    fn close_window(&self, window: WindowId) -> Result<(), RuntimeError> {
        if on_main_thread() {
            return self.queue(Pending::CloseWindow { window: window.0 });
        }
        let (reply, answer) = mpsc::channel();
        self.send(RuntimeCommand::CloseWindow {
            window: window.0,
            reply,
        })?;
        self.wait(answer)?
    }

    // ---- Prism 0001: browser webview operations ----------------------------

    fn set_webview_visible(&self, webview: WebviewId, visible: bool) -> Result<(), RuntimeError> {
        if on_main_thread() {
            return self.queue(Pending::SetWebviewVisible {
                webview: webview.0,
                visible,
            });
        }
        let (reply, answer) = mpsc::channel();
        self.send(RuntimeCommand::SetWebviewVisible {
            webview: webview.0,
            visible,
            reply,
        })?;
        self.wait(answer)?
    }

    fn navigate_webview(&self, webview: WebviewId, url: &str) -> Result<(), RuntimeError> {
        if on_main_thread() {
            return self.queue(Pending::NavigateWebview {
                webview: webview.0,
                url: url.to_string(),
            });
        }
        let (reply, answer) = mpsc::channel();
        self.send(RuntimeCommand::NavigateWebview {
            webview: webview.0,
            url: url.to_string(),
            reply,
        })?;
        self.wait(answer)?
    }

    fn close_webview(&self, webview: WebviewId) -> Result<(), RuntimeError> {
        if on_main_thread() {
            return self.queue(Pending::CloseWebview { webview: webview.0 });
        }
        let (reply, answer) = mpsc::channel();
        self.send(RuntimeCommand::CloseWebview {
            webview: webview.0,
            reply,
        })?;
        self.wait(answer)?
    }

    fn webview_back(&self, webview: WebviewId) -> Result<(), RuntimeError> {
        if on_main_thread() {
            return self.queue(Pending::WebviewBack { webview: webview.0 });
        }
        let (reply, answer) = mpsc::channel();
        self.send(RuntimeCommand::WebviewBack {
            webview: webview.0,
            reply,
        })?;
        self.wait(answer)?
    }

    fn webview_forward(&self, webview: WebviewId) -> Result<(), RuntimeError> {
        if on_main_thread() {
            return self
                .queue(Pending::WebviewForward { webview: webview.0 });
        }
        let (reply, answer) = mpsc::channel();
        self.send(RuntimeCommand::WebviewForward {
            webview: webview.0,
            reply,
        })?;
        self.wait(answer)?
    }

    fn set_webview_zoom(&self, webview: WebviewId, zoom: f64) -> Result<(), RuntimeError> {
        if on_main_thread() {
            return self.queue(Pending::SetWebviewZoom {
                webview: webview.0,
                zoom,
            });
        }
        let (reply, answer) = mpsc::channel();
        self.send(RuntimeCommand::SetWebviewZoom {
            webview: webview.0,
            zoom,
            reply,
        })?;
        self.wait(answer)?
    }

    fn webview_url(&self, webview: WebviewId) -> Result<String, RuntimeError> {
        if delivery(on_main_thread()) == Delivery::Inline {
            if let Some(result) = with_main_state(|state| webview_url(webview.0, state)) {
                return result;
            }
            return Err(RuntimeError::MainThread(
                "main state busy: query webview_url from a worker thread".into(),
            ));
        }
        let (reply, answer) = mpsc::channel();
        self.send(RuntimeCommand::WebviewUrl {
            webview: webview.0,
            reply,
        })?;
        let url = self.wait(answer)??;
        Ok(url)
    }

    fn set_webview_packing(
        &self,
        webview: WebviewId,
        expand: bool,
        height_request: Option<i32>,
    ) -> Result<(), RuntimeError> {
        if on_main_thread() {
            return self.queue(Pending::SetWebviewPacking {
                webview: webview.0,
                expand,
                height_request,
            });
        }
        let (reply, answer) = mpsc::channel();
        self.send(RuntimeCommand::SetWebviewPacking {
            webview: webview.0,
            expand,
            height_request,
            reply,
        })?;
        self.wait(answer)?
    }

    fn event_proxy(&self) -> EventProxy {
        let proxy = self.shared.proxy.clone();
        EventProxy::new(move |event: rattlekit_runtime::RuntimeEvent| {
            if matches!(event, rattlekit_runtime::RuntimeEvent::Exit) {
                proxy
                    .send_event(RuntimeEvent::Exit)
                    .map_err(|_| RuntimeError::Closed)?;
            }
            Ok(())
        })
    }
}

/// Handle to a running wry runtime, with the runtime-specific extensions.
#[derive(Clone)]
pub struct WryRuntimeHandle {
    runtime: RuntimeHandle,
    backend: Arc<WryBackend>,
}

impl WryRuntimeHandle {
    /// Evaluates `js` in the webview identified by `webview`.
    pub fn evaluate_script(&self, webview: WebviewId, js: &str) -> Result<(), RuntimeError> {
        self.backend.evaluate(webview, js)
    }
}

impl Deref for WryRuntimeHandle {
    type Target = RuntimeHandle;

    fn deref(&self) -> &RuntimeHandle {
        &self.runtime
    }
}

/// tao/wry implementation of the RattleKit runtime.
pub struct WryRuntime {
    event_loop: EventLoop<RuntimeEvent>,
    shared: Arc<Shared>,
    backend: Arc<WryBackend>,
    handle: RuntimeHandle,
    webviews: Option<Arc<Mutex<HashMap<String, WebviewId>>>>,
    windows: Option<Arc<Mutex<HashMap<String, WindowId>>>>,
    /// Worker pool to drain and exit hook to run when the loop exits.
    exit: Option<(ExitWork, Box<dyn FnOnce()>)>,
    /// Name shown in the macOS app menu ("Hide <name>", "Quit <name>").
    app_name: String,
}

impl WryRuntime {
    /// Handle that also exposes wry-specific operations such as
    /// [`WryRuntimeHandle::evaluate_script`].
    pub fn wry_handle(&self) -> WryRuntimeHandle {
        WryRuntimeHandle {
            runtime: self.handle.clone(),
            backend: self.backend.clone(),
        }
    }

    /// Tracks the app's window-label -> webview map, so a closed window's
    /// label is dropped from it when the window goes away.
    pub fn track_webviews(mut self, webviews: Arc<Mutex<HashMap<String, WebviewId>>>) -> Self {
        self.webviews = Some(webviews);
        self
    }

    /// Tracks the app's window-label -> window map, so a closed window's
    /// label is dropped from it too.
    pub fn track_windows(mut self, windows: Arc<Mutex<HashMap<String, WindowId>>>) -> Self {
        self.windows = Some(windows);
        self
    }

    /// Sets the app name used by the macOS app menu. Defaults to `RattleKit`.
    pub fn with_app_name(mut self, name: impl Into<String>) -> Self {
        self.app_name = name.into();
        self
    }

    /// Makes the loop's exit path drain `work` and then run `on_exit`.
    ///
    /// The exit path waits for `work` to finish, at most
    /// [`EXIT_DRAIN_TIMEOUT`], and logs how many commands are still running
    /// after that. `on_exit` runs after the drain, in the order it was
    /// registered when it was built from several hooks.
    pub fn run_exit(mut self, work: Box<dyn DrainWork>, on_exit: Box<dyn FnOnce()>) -> Self {
        self.exit = Some((ExitWork { work }, on_exit));
        self
    }
}

impl Runtime for WryRuntime {
    fn new() -> Result<Self, RuntimeError> {
        // tao's `build` returns the loop or panics (e.g. off the main thread
        // on macOS), so the panic is caught here and reported as an error.
        let event_loop = std::panic::catch_unwind(|| {
            EventLoopBuilder::<RuntimeEvent>::with_user_event().build()
        })
        .map_err(|panic| {
            let message = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "event loop creation panicked".into());
            RuntimeError::EventLoop(message)
        })?;
        // Only once the loop exists: a failed first call must not pin the
        // wrong thread, or later main-thread work would be queued forever.
        let _ = MAIN_THREAD.set(std::thread::current().id());
        let shared = Arc::new(Shared {
            proxy: event_loop.create_proxy(),
            next_window: AtomicU32::new(0),
            next_webview: AtomicU32::new(0),
            pending: Mutex::new(Vec::new()),
            closed: AtomicBool::new(false),
        });
        let backend = Arc::new(WryBackend {
            shared: shared.clone(),
        });
        let handle = RuntimeHandle::new(backend.clone());
        Ok(Self {
            event_loop,
            shared,
            backend,
            handle,
            webviews: None,
            windows: None,
            exit: None,
            app_name: "RattleKit".into(),
        })
    }

    fn handle(&self) -> RuntimeHandle {
        self.handle.clone()
    }

    fn run(
        self,
        callback: impl FnOnce(&RuntimeHandle) -> Result<(), RuntimeError> + 'static,
    ) -> Result<(), RuntimeError> {
        let _ = MAIN_THREAD.set(std::thread::current().id());
        let WryRuntime {
            event_loop,
            shared,
            handle,
            webviews,
            windows,
            exit,
            app_name,
            ..
        } = self;
        MAIN.with(|main| {
            let mut state = main.borrow_mut();
            state.webviews = webviews;
            state.window_labels = windows;
            if let Some((work, on_exit)) = exit {
                state.exit_work = Some(work);
                state.on_exit = Some(on_exit);
            }
        });
        let proxy = shared.proxy.clone();

        // Every return path below leaves the thread-local empty: a later
        // `run` in this process must not see this run's windows.
        let result = run_loop(event_loop, &shared, &proxy, &handle, &app_name, callback);
        MAIN.with(|main| *main.borrow_mut() = MainState::default());
        result
    }
}

/// The body of [`WryRuntime::run`] after the state is installed.
fn run_loop(
    mut event_loop: EventLoop<RuntimeEvent>,
    shared: &Arc<Shared>,
    proxy: &EventLoopProxy<RuntimeEvent>,
    handle: &RuntimeHandle,
    app_name: &str,
    callback: impl FnOnce(&RuntimeHandle) -> Result<(), RuntimeError>,
) -> Result<(), RuntimeError> {
    let exit_slots = MAIN.with(|main| {
        let mut state = main.borrow_mut();
        Rc::new(RefCell::new((state.exit_work.take(), state.on_exit.take())))
    });
    // Every return from here on runs the exit path, so a pool and exit hook
    // handed to `run_exit` are never dropped unrun.
    let early = install_default_menu(app_name)
        .and_then(|()| callback(handle))
        .and_then(|()| {
            MAIN.with(|main| drain_pending(shared, proxy, &event_loop, &mut main.borrow_mut()))
        })
        .and_then(|_| {
            if MAIN.with(|main| main.borrow().windows.is_empty()) {
                // Nothing to show: running the loop would idle forever.
                Err(RuntimeError::Window("no window was created".into()))
            } else {
                Ok(())
            }
        });
    if let Err(error) = early {
        run_exit_once(&exit_slots);
        return Err(error);
    }

    // `run_return`, not `run`: tao's `run` exits the process from the loop
    // and never returns, so the drain and the app's exit hook below could
    // never run. The callback still gets every event; the loop ends on
    // `ControlFlow::Exit`. Window and webview failures after the callback
    // post `Exit` through the proxy.
    //
    // macOS Cmd+Q sends `terminate:`, which ends the process from inside
    // `NSApp run` without returning from `run_return`; tao reports it only as
    // `LoopDestroyed`. So an exit the runtime did not ask for runs the exit
    // path right there. One it did ask for runs it after the loop is dropped
    // (below), where queued replies already observe `Closed`.
    let loop_slots = Rc::clone(&exit_slots);
    let mut exiting = false;
    event_loop.run_return(move |event, target, control_flow| {
        // Every source of an exit request funnels into `exit`, applied
        // once at the end of the event: closing the last window must end
        // the loop.
        let mut exit = MAIN
            .with(|main| drain_pending(shared, proxy, target, &mut main.borrow_mut()))
            .inspect_err(|error| eprintln!("rattlekit: {error}"))
            .is_err();
        match event {
            Event::NewEvents(_) => *control_flow = ControlFlow::Wait,
            Event::UserEvent(RuntimeEvent::Wake) => {}
            Event::UserEvent(RuntimeEvent::Exit) => {
                *control_flow = ControlFlow::Exit;
                exiting = true;
            }
            Event::LoopDestroyed => {
                // Blocked workers stop waiting on commands this loop will
                // never run, so the drain below is not held up by them.
                shared.closed.store(true, Ordering::Release);
                if !exiting {
                    run_exit_once(&loop_slots);
                }
            }
            Event::UserEvent(RuntimeEvent::Command(command)) => {
                exit |= apply_command(command, target)
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(_),
                window_id: _,
                ..
            } => {
                // Prism 0004: Windows lays webviews out by hand, so a resize
                // must re-apply every packing (Linux: the GtkBox does it).
                MAIN.with(|main| relayout_windows(&main.borrow()));
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                window_id,
                ..
            } => {
                let remaining = MAIN.with(|main| {
                    let mut state = main.borrow_mut();
                    let closed = state
                        .windows
                        .iter()
                        .find(|(_, entry)| entry.window.id() == window_id)
                        .map(|(id, entry)| {
                            let views = entry
                                .webviews
                                .iter()
                                .map(|(id, _)| *id)
                                .collect::<Vec<u32>>();
                            (*id, entry.label.clone(), views)
                        });
                    // The app may veto the close (unsaved changes). The hook
                    // runs on this thread, synchronously: the loop must not
                    // proceed while the window is still showing.
                    let vetoed = closed
                        .as_ref()
                        .is_some_and(|(_, label, _)| !may_close(state.close_hook.as_ref(), label));
                    if vetoed {
                        return None;
                    }
                    state
                        .windows
                        .retain(|_, entry| entry.window.id() != window_id);
                    if let Some((id, label, views)) = closed {
                        forget_window(&state, id, &label, &views);
                    }
                    Some(state.windows.len())
                });
                if let Some(remaining) = remaining {
                    exit |= exits_after_close(remaining);
                }
            }
            _ => {}
        }
        if exit {
            *control_flow = ControlFlow::Exit;
            exiting = true;
        }
    });
    // The loop has returned, so drop it first: its event channel holds
    // commands (and their reply senders) that will never run, and a
    // worker blocked waiting on one must get `Closed` at the drain.
    drop(event_loop);
    run_exit_once(&exit_slots);
    Ok(())
}

/// The exit work and hook, taken by whichever exit path gets there first.
type ExitSlots = RefCell<(Option<ExitWork>, Option<Box<dyn FnOnce()>>)>;

/// Runs [`finish_exit`] on the shared slots; later calls find them empty.
fn run_exit_once(slots: &ExitSlots) {
    let (work, on_exit) = &mut *slots.borrow_mut();
    let _ = finish_exit(work, EXIT_DRAIN_TIMEOUT, on_exit);
}

/// Whether closing a window should end the event loop.
fn exits_after_close(remaining: usize) -> bool {
    remaining == 0
}

/// Installs the default app menu on macOS: an app menu (Hide, Quit) and an
/// Edit menu (Undo/Redo, Cut/Copy/Paste, Select All), so the standard Cmd
/// shortcuts reach text inputs. Every item sends a standard selector (`copy:`,
/// `terminate:`...) to the first responder, which the webview's text fields
/// implement. Elsewhere this does nothing: Linux and Windows keep their
/// current behavior (no menu), and the webview handles those shortcuts there.
#[cfg(target_os = "macos")]
fn install_default_menu(app_name: &str) -> Result<(), RuntimeError> {
    use objc2::sel;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSMenu, NSMenuItem};
    use objc2_foundation::NSString;

    // The loop thread is the main thread here, so the marker exists.
    let mtm = MainThreadMarker::new().ok_or_else(|| {
        RuntimeError::EventLoop("the macOS menu must be built on the main thread".into())
    })?;

    // One item per entry: the title, the standard selector it sends to the
    // first responder, and its key equivalent (Option for Shift, since
    // `setKeyEquivalentModifierMask` is not needed for these).
    fn item(
        mtm: MainThreadMarker,
        title: &str,
        action: objc2::runtime::Sel,
        key: &str,
    ) -> objc2::rc::Retained<NSMenuItem> {
        unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(key),
            )
        }
    }

    let app_menu = NSMenu::new(mtm);
    let app_item = item(mtm, &format!("Hide {app_name}"), sel!(hide:), "h");
    app_menu.addItem(&app_item);
    app_menu.addItem(&item(
        mtm,
        &format!("Quit {app_name}"),
        sel!(terminate:),
        "q",
    ));
    let app_root = NSMenuItem::new(mtm);
    app_root.setSubmenu(Some(&app_menu));

    let edit_menu = NSMenu::new(mtm);
    edit_menu.addItem(&item(mtm, "Undo", sel!(undo:), "z"));
    edit_menu.addItem(&item(mtm, "Redo", sel!(redo:), "Z"));
    edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
    edit_menu.addItem(&item(mtm, "Cut", sel!(cut:), "x"));
    edit_menu.addItem(&item(mtm, "Copy", sel!(copy:), "c"));
    edit_menu.addItem(&item(mtm, "Paste", sel!(paste:), "v"));
    edit_menu.addItem(&item(mtm, "Select All", sel!(selectAll:), "a"));
    let edit_root = item(mtm, "Edit", sel!(noop:), "");
    edit_root.setSubmenu(Some(&edit_menu));

    let menu = NSMenu::new(mtm);
    menu.addItem(&app_root);
    menu.addItem(&edit_root);
    NSApplication::sharedApplication(mtm).setMainMenu(Some(&menu));
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn install_default_menu(_app_name: &str) -> Result<(), RuntimeError> {
    Ok(())
}

/// Whether the window `label` may close: a missing hook lets every close
/// proceed, and an installed one decides (an unsaved-changes prompt says no).
fn may_close(hook: Option<&CloseHook>, label: &str) -> bool {
    hook.is_none_or(|hook| hook(label))
}

/// How long the exit path waits for queued commands before running the
/// app's exit hooks anyway. A command stuck past this is reported and the
/// process still exits: a hung command must not trap the user in a window
/// that is already gone.
pub const EXIT_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs the exit path once: drain the worker pool for at most `timeout`,
/// then run the app's exit hook. The still-running commands are logged when
/// the timeout expires; the real loop uses [`EXIT_DRAIN_TIMEOUT`].
fn finish_exit(
    exit: &mut Option<ExitWork>,
    timeout: Duration,
    on_exit: &mut Option<Box<dyn FnOnce()>>,
) -> usize {
    let Some(ExitWork { mut work }) = exit.take() else {
        return 0;
    };
    let still_running = work.drain(timeout);
    if still_running > 0 {
        eprintln!(
            "rattlekit: exit after {}s with {still_running} command(s) still running",
            timeout.as_secs()
        );
    }
    if let Some(hook) = on_exit.take() {
        hook();
    }
    still_running
}

/// One-shot state of the exit path, taken by [`finish_exit`].
struct ExitWork {
    work: Box<dyn DrainWork>,
}

/// Applies every queued item; returns whether the event loop should exit
/// (the last window was closed). A failed window or webview creation is fatal
/// for the app (nothing can be shown), so it is reported and the loop is asked
/// to exit instead of idling forever; a failed script evaluation is only
/// logged.
fn drain_pending(
    shared: &Shared,
    proxy: &EventLoopProxy<RuntimeEvent>,
    target: &EventLoopWindowTarget<RuntimeEvent>,
    state: &mut MainState,
) -> Result<bool, RuntimeError> {
    let mut failure = None;
    let mut exit = false;
    loop {
        let Ok(items) = drain_queue(&shared.pending) else {
            return Err(lock_error());
        };
        if items.is_empty() {
            break;
        }
        for item in items {
            // Only a failed window or webview creation leaves the app with
            // nothing to show; a failed script evaluation is not fatal.
            let fatal = matches!(
                item,
                Pending::CreateWindow { .. } | Pending::CreateWebview { .. }
            );
            match apply_pending(item, target, state) {
                Ok(closed) => exit |= closed,
                Err(error) => {
                    if fatal {
                        failure.get_or_insert(error);
                    } else {
                        eprintln!("rattlekit: {error}");
                    }
                }
            }
        }
    }
    if let Some(error) = failure {
        let _ = proxy.send_event(RuntimeEvent::Exit);
        return Err(error);
    }
    Ok(exit)
}

/// Applies one queued item; returns whether the event loop should exit.
fn apply_pending(
    item: Pending,
    target: &EventLoopWindowTarget<RuntimeEvent>,
    state: &mut MainState,
) -> Result<bool, RuntimeError> {
    match item {
        Pending::CreateWindow { id, attrs } => {
            create_window(id, attrs, target, state).map(|_| false)
        }
        Pending::CreateWebview { id, window, attrs } => {
            create_webview(id, window, attrs, state).map(|_| false)
        }
        Pending::EvaluateScript { webview, js } => {
            evaluate_script(webview, &js, state).map(|_| false)
        }
        Pending::SetWindowTitle { window, title } => {
            set_window_title(window, &title, state).map(|_| false)
        }
        Pending::WindowAction { window, action } => {
            window_action(window, action, state).map(|_| false)
        }
        Pending::SetDevtools { webview, open } => set_devtools(webview, open, state).map(|_| false),
        Pending::SetCloseHook { hook } => {
            state.close_hook = Some(hook);
            Ok(false)
        }
        Pending::FocusWindow { window } => focus_window(window, state).map(|_| false),
        // Closing the last window must end the loop, not just remove it.
        Pending::CloseWindow { window } => close_window(window, state),
        Pending::SetWebviewVisible { webview, visible } => {
            set_webview_visible(webview, visible, state).map(|_| false)
        }
        Pending::NavigateWebview { webview, url } => {
            navigate_webview(webview, &url, state).map(|_| false)
        }
        Pending::CloseWebview { webview } => close_webview(webview, state).map(|_| false),
        Pending::WebviewBack { webview } => webview_back(webview, state).map(|_| false),
        Pending::WebviewForward { webview } => webview_forward(webview, state).map(|_| false),
        Pending::SetWebviewZoom { webview, zoom } => {
            set_webview_zoom(webview, zoom, state).map(|_| false)
        }
        Pending::SetWebviewPacking {
            webview,
            expand,
            height_request,
        } => set_webview_packing(webview, expand, height_request, state).map(|_| false),
        Pending::Task(task) => {
            task();
            Ok(false)
        }
    }
}

/// Applies one posted command; returns whether the event loop should exit.
fn apply_command(command: RuntimeCommand, target: &EventLoopWindowTarget<RuntimeEvent>) -> bool {
    match command {
        RuntimeCommand::CreateWindow { id, attrs, reply } => {
            let result = MAIN.with(|main| create_window(id, attrs, target, &mut main.borrow_mut()));
            let _ = reply.send(result);
        }
        RuntimeCommand::CreateWebview {
            id,
            window,
            attrs,
            reply,
        } => {
            let result =
                MAIN.with(|main| create_webview(id, window, attrs, &mut main.borrow_mut()));
            let _ = reply.send(result);
        }
        RuntimeCommand::EvaluateScript { webview, js } => {
            let result = MAIN.with(|main| evaluate_script(webview, &js, &main.borrow()));
            if let Err(error) = result {
                eprintln!("rattlekit: {error}");
            }
        }
        RuntimeCommand::SetWindowTitle {
            window,
            title,
            reply,
        } => {
            let result = MAIN.with(|main| set_window_title(window, &title, &mut main.borrow_mut()));
            let _ = reply.send(result);
        }
        RuntimeCommand::WindowAction {
            window,
            action,
            reply,
        } => {
            let result = MAIN.with(|main| window_action(window, action, &mut main.borrow_mut()));
            let _ = reply.send(result);
        }
        RuntimeCommand::SetDevtools {
            webview,
            open,
            reply,
        } => {
            let result = MAIN.with(|main| set_devtools(webview, open, &main.borrow()));
            let _ = reply.send(result);
        }
        RuntimeCommand::SetCloseHook { hook, reply } => {
            let result = MAIN.with(|main| {
                main.borrow_mut().close_hook = Some(hook);
                Ok(())
            });
            let _ = reply.send(result);
        }
        RuntimeCommand::FocusWindow { window } => {
            let result = MAIN.with(|main| focus_window(window, &mut main.borrow_mut()));
            if let Err(error) = result {
                eprintln!("rattlekit: {error}");
            }
        }
        RuntimeCommand::CloseWindow { window, reply } => {
            let result = MAIN.with(|main| close_window(window, &mut main.borrow_mut()));
            match result {
                Ok(exit) => {
                    let _ = reply.send(Ok(()));
                    return exit;
                }
                Err(error) => {
                    let _ = reply.send(Err(error));
                }
            }
        }
        RuntimeCommand::SetWebviewVisible {
            webview,
            visible,
            reply,
        } => {
            let result = MAIN.with(|main| set_webview_visible(webview, visible, &main.borrow()));
            let _ = reply.send(result);
        }
        RuntimeCommand::NavigateWebview { webview, url, reply } => {
            let result = MAIN.with(|main| navigate_webview(webview, &url, &main.borrow()));
            let _ = reply.send(result);
        }
        RuntimeCommand::CloseWebview { webview, reply } => {
            let result = MAIN.with(|main| close_webview(webview, &mut main.borrow_mut()));
            let _ = reply.send(result);
        }
        RuntimeCommand::WebviewBack { webview, reply } => {
            let result = MAIN.with(|main| webview_back(webview, &main.borrow()));
            let _ = reply.send(result);
        }
        RuntimeCommand::WebviewForward { webview, reply } => {
            let result = MAIN.with(|main| webview_forward(webview, &main.borrow()));
            let _ = reply.send(result);
        }
        RuntimeCommand::SetWebviewZoom { webview, zoom, reply } => {
            let result = MAIN.with(|main| set_webview_zoom(webview, zoom, &main.borrow()));
            let _ = reply.send(result);
        }
        RuntimeCommand::WebviewUrl { webview, reply } => {
            let result = MAIN.with(|main| webview_url(webview, &main.borrow()));
            let _ = reply.send(result);
        }
        RuntimeCommand::SetWebviewPacking {
            webview,
            expand,
            height_request,
            reply,
        } => {
            let result = MAIN.with(|main| {
                set_webview_packing(webview, expand, height_request, &mut main.borrow_mut())
            });
            let _ = reply.send(result);
        }
        RuntimeCommand::Task(task) => task(),
    }
    false
}

fn create_window(
    id: u32,
    attrs: WindowAttributes,
    target: &EventLoopWindowTarget<RuntimeEvent>,
    state: &mut MainState,
) -> Result<(), RuntimeError> {
    let mut builder = WindowBuilder::new()
        .with_title(attrs.title.clone())
        .with_inner_size(LogicalSize::new(attrs.width, attrs.height))
        .with_resizable(attrs.resizable);
    if let (Some(min_width), Some(min_height)) = (attrs.min_width, attrs.min_height) {
        builder = builder.with_min_inner_size(LogicalSize::new(min_width, min_height));
    }
    let window = builder
        .build(target)
        .map_err(|error| RuntimeError::Window(error.to_string()))?;
    state.windows.insert(
        id,
        WindowState {
            label: attrs.label,
            webviews: Vec::new(),
            window,
            packings: HashMap::new(),
        },
    );
    Ok(())
}

// ---- Prism patch 0001: browser webview operations --------------------------
//
// wry packs every webview it builds directly into the window's vertical
// GtkBox in creation order, so the Nth entry of `WindowState::webviews`
// maps to the Nth child of the box. These helpers resolve that mapping and
// steer the platform widget: repack it (chrome strip vs filling content),
// show or hide it (tab switch, lock screen), close it, and on Linux drive
// session history and zoom through the WebKitWebView itself.

/// Resolves `webview` to its wry handle, from the loop state.
fn wry_webview<'a>(webview: u32, state: &'a MainState) -> Result<&'a WebView, RuntimeError> {
    state
        .windows
        .values()
        .find_map(|window| {
            window
                .webviews
                .iter()
                .find(|(id, _)| *id == webview)
                .map(|(_, webview)| webview)
        })
        .ok_or(RuntimeError::UnknownWebview(WebviewId(webview)))
}

/// Resolves `webview` to the GTK box it is packed in and its widget.
#[cfg(target_os = "linux")]
fn webview_widget(
    webview: u32,
    state: &MainState,
) -> Result<(gtk::Box, gtk::Widget), RuntimeError> {
    use gtk::prelude::ContainerExt;
    use tao::platform::unix::WindowExtUnix;

    let (index, window_state) = state
        .windows
        .values()
        .find_map(|window| {
            window
                .webviews
                .iter()
                .position(|(id, _)| *id == webview)
                .map(|index| (index, window))
        })
        .ok_or(RuntimeError::UnknownWebview(WebviewId(webview)))?;
    let vbox = window_state
        .window
        .default_vbox()
        .ok_or_else(|| RuntimeError::Webview("window has no gtk container".into()))?;
    let mut children: Vec<gtk::Widget> = Vec::new();
    vbox.foreach(|child| children.push(child.clone()));
    let widget = children
        .get(index)
        .cloned()
        .ok_or_else(|| RuntimeError::Webview(format!("webview {webview} has no gtk widget")))?;
    Ok((vbox.clone(), widget))
}

/// Shows or hides a webview, cross-platform via wry: the session is kept.
fn set_webview_visible(webview: u32, visible: bool, state: &MainState) -> Result<(), RuntimeError> {
    wry_webview(webview, state)?
        .set_visible(visible)
        .map_err(|error| RuntimeError::Webview(error.to_string()))
}

/// Prism 0004: lay out every webview of every window from its recorded
/// packing: fixed-height webviews stack from the top (the chrome strip),
/// expanding webviews share what remains below them. Logical pixels, so
/// wry scales by the window DPI. Linux needs nothing: the GtkBox does it.
#[cfg(not(target_os = "linux"))]
fn relayout_windows(state: &MainState) {
    use wry::dpi::{LogicalPosition, LogicalSize};
    for ws in state.windows.values() {
        let size = ws.window.inner_size().to_logical(ws.window.scale_factor());
        let mut used: f64 = 0.0;
        let mut expands: Vec<&WebView> = Vec::new();
        for (id, webview) in &ws.webviews {
            match ws.packings.get(id) {
                Some((false, Some(height))) => {
                    let _ = webview.set_bounds(wry::Rect {
                        position: LogicalPosition::new(0.0, used).into(),
                        size: LogicalSize::new(size.width, *height as f64).into(),
                    });
                    used += *height as f64;
                }
                _ => expands.push(webview),
            }
        }
        let rest = (size.height - used).max(0.0);
        for webview in expands {
            let _ = webview.set_bounds(wry::Rect {
                position: LogicalPosition::new(0.0, used).into(),
                size: LogicalSize::new(size.width, rest).into(),
            });
        }
    }
}

/// Linux: the GtkBox packs every webview, so there is nothing to relayout.
#[cfg(target_os = "linux")]
fn relayout_windows(_state: &MainState) {}

/// Loads `url` in a webview, keeping its session history.
fn navigate_webview(webview: u32, url: &str, state: &MainState) -> Result<(), RuntimeError> {
    // Prism 0004: WebView2 has no custom schemes; wry registers each custom
    // protocol as `http(s)://{scheme}.localhost` and rewrites the INITIAL
    // url at build time, but not runtime loads. Translate the canonical
    // form before loading so `prism://` navigations work on Windows.
    #[cfg(not(target_os = "linux"))]
    let url = canonical_to_workaround(url);
    wry_webview(webview, state)?
        .load_url(&url)
        .map_err(|error| RuntimeError::Webview(error.to_string()))
}

/// Returns the URL a webview currently shows.
fn webview_url(webview: u32, state: &MainState) -> Result<String, RuntimeError> {
    wry_webview(webview, state)?
        .url()
        .map(|url| {
            // Prism 0004: report the canonical form the app knows (see
            // `navigate_webview`), so its origin checks stay scheme-true.
            #[cfg(not(target_os = "linux"))]
            let url = workaround_to_canonical(&url);
            url
        })
        .map_err(|error| RuntimeError::Webview(error.to_string()))
}

/// Prism 0004: `{scheme}://localhost/path` for a custom scheme becomes
/// `http://{scheme}.localhost/path` on WebView2 (no custom schemes there;
/// wry uses `http` unless the app opted into the https scheme). Real
/// remote URLs (`https://example.com`) and the dev server
/// (`http://localhost:5173`) never match and pass through untouched.
#[cfg(not(target_os = "linux"))]
fn canonical_to_workaround(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let custom = !matches!(scheme, "http" | "https" | "file" | "ftp" | "ws" | "wss");
    let rest = match rest.strip_prefix("localhost") {
        Some(tail) if tail.is_empty() || tail.starts_with('/') => tail,
        _ => return url.to_string(),
    };
    if !custom {
        return url.to_string();
    }
    format!("http://{scheme}.localhost{rest}")
}

/// Prism 0004: the inverse of [`canonical_to_workaround`] — WebView2
/// reports pages as `http(s)://{scheme}.localhost/...`; translate back to
/// `{scheme}://localhost/...` so the app's origin checks stay scheme-true.
/// A plain `localhost` host (the dev server) has no dot before the path
/// and is left alone.
#[cfg(not(target_os = "linux"))]
fn workaround_to_canonical(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    if !matches!(scheme, "http" | "https") {
        return url.to_string();
    }
    let (host, tail) = match rest.split_once('/') {
        Some((host, path)) => (host, Some(path)),
        None => (rest, None),
    };
    let Some(sub) = host.strip_suffix(".localhost") else {
        return url.to_string();
    };
    if sub.is_empty()
        || !sub
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '+' || c == '.' || c == '-')
    {
        return url.to_string();
    }
    match tail {
        Some(path) => format!("{sub}://localhost/{path}"),
        None => format!("{sub}://localhost"),
    }
}

/// Closes a webview: drops the wry handle (which detaches the widget) and
/// removes it from its container.
#[cfg(target_os = "linux")]
fn close_webview(webview: u32, state: &mut MainState) -> Result<(), RuntimeError> {
    use gtk::prelude::{ContainerExt, WidgetExt};

    let (vbox, widget) = webview_widget(webview, state)?;
    let window_id = state
        .windows
        .iter()
        .find(|(_, window)| window.webviews.iter().any(|(id, _)| *id == webview))
        .map(|(id, _)| *id)
        .ok_or(RuntimeError::UnknownWebview(WebviewId(webview)))?;
    let window_state = state.windows.get_mut(&window_id).unwrap();
    let index = window_state
        .webviews
        .iter()
        .position(|(id, _)| *id == webview)
        .unwrap();
    let (_, webview_handle) = window_state.webviews.remove(index);
    drop(webview_handle);
    // The wry drop normally detaches the widget; remove it if it did not.
    if widget.parent().is_some() {
        vbox.remove(&widget);
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn close_webview(_webview: u32, _state: &mut MainState) -> Result<(), RuntimeError> {
    Err(RuntimeError::Webview(
        "close_webview is Linux-only in this Prism patch".into(),
    ))
}

/// Goes back one entry in the webview's session history (Linux: WebKit).
#[cfg(target_os = "linux")]
fn webview_back(webview: u32, state: &MainState) -> Result<(), RuntimeError> {
    use gtk::glib::Cast;
    use webkit2gtk::WebViewExt;

    let (_, widget) = webview_widget(webview, state)?;
    let webkit = widget
        .dynamic_cast_ref::<webkit2gtk::WebView>()
        .ok_or_else(|| RuntimeError::Webview("webview widget is not a WebKitWebView".into()))?;
    webkit.go_back();
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn webview_back(_webview: u32, _state: &MainState) -> Result<(), RuntimeError> {
    Err(RuntimeError::Webview("webview_back is Linux-only".into()))
}

/// Goes forward one entry in the webview's session history (Linux: WebKit).
#[cfg(target_os = "linux")]
fn webview_forward(webview: u32, state: &MainState) -> Result<(), RuntimeError> {
    use gtk::glib::Cast;
    use webkit2gtk::WebViewExt;

    let (_, widget) = webview_widget(webview, state)?;
    let webkit = widget
        .dynamic_cast_ref::<webkit2gtk::WebView>()
        .ok_or_else(|| RuntimeError::Webview("webview widget is not a WebKitWebView".into()))?;
    webkit.go_forward();
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn webview_forward(_webview: u32, _state: &MainState) -> Result<(), RuntimeError> {
    Err(RuntimeError::Webview("webview_forward is Linux-only".into()))
}

/// Sets the zoom level (1.0 = default) (Linux: WebKit).
#[cfg(target_os = "linux")]
fn set_webview_zoom(webview: u32, zoom: f64, state: &MainState) -> Result<(), RuntimeError> {
    use gtk::glib::Cast;
    use webkit2gtk::WebViewExt;

    let (_, widget) = webview_widget(webview, state)?;
    let webkit = widget
        .dynamic_cast_ref::<webkit2gtk::WebView>()
        .ok_or_else(|| RuntimeError::Webview("webview widget is not a WebKitWebView".into()))?;
    webkit.set_zoom_level(zoom);
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn set_webview_zoom(_webview: u32, _zoom: f64, _state: &MainState) -> Result<(), RuntimeError> {
    Err(RuntimeError::Webview("set_webview_zoom is Linux-only".into()))
}

/// Repacks a webview: `expand` fills the GtkBox's leftover space,
/// `height_request` pins a fixed height (the chrome strip).
#[cfg(target_os = "linux")]
fn set_webview_packing(
    webview: u32,
    expand: bool,
    height_request: Option<i32>,
    state: &MainState,
) -> Result<(), RuntimeError> {
    use gtk::prelude::{BoxExt, WidgetExt};

    let (vbox, widget) = webview_widget(webview, state)?;
    if let Some(height) = height_request {
        widget.set_height_request(height);
    }
    vbox.set_child_packing(&widget, expand, true, 0, gtk::PackType::Start);
    Ok(())
}

/// Prism 0004: Windows has no GtkBox — record the packing and lay the
/// window's webviews out by hand: fixed heights stack from the top (the
/// chrome strip), expanding webviews share the rest below (see
/// [`relayout_windows`]).
#[cfg(not(target_os = "linux"))]
fn set_webview_packing(
    webview: u32,
    expand: bool,
    height_request: Option<i32>,
    state: &mut MainState,
) -> Result<(), RuntimeError> {
    for ws in state.windows.values_mut() {
        if ws.webviews.iter().any(|(id, _)| *id == webview) {
            ws.packings.insert(webview, (expand, height_request));
            break;
        }
    }
    relayout_windows(state);
    Ok(())
}

fn create_webview(
    id: u32,
    window: u32,
    attrs: WebviewAttributes,
    state: &mut MainState,
) -> Result<(), RuntimeError> {
    let WindowState {
        label,
        window: tao_window,
        webviews,
        ..
    } = state
        .windows
        .get_mut(&window)
        .ok_or_else(|| RuntimeError::Window(format!("unknown window {window}")))?;

    let WebviewAttributes {
        url,
        initialization_script,
        ipc_handler,
        custom_protocols,
        allowed_origins,
        external_origins,
        navigation_handler,
        page_load_handler,
        new_window_handler,
        expand,
        height_request,
        visible,
    } = attrs;
    let mut builder = WebViewBuilder::new().with_url(url);
    for script in initialization_script {
        builder = builder.with_initialization_script(script);
    }
    if let Some(handler) = ipc_handler {
        let label = label.clone();
        builder = builder.with_ipc_handler(move |request: wry::http::Request<String>| {
            handler(ipc_message(&label, &request));
        });
    }
    let mut schemes = Vec::new();
    for protocol in custom_protocols {
        schemes.push(protocol.name.clone());
        let handler = protocol.handler;
        builder = builder.with_custom_protocol(protocol.name, move |_id, request| {
            let asset = AssetRequest {
                uri: request.uri().to_string(),
                method: request.method().to_string(),
            };
            let response = handler(asset);
            let status = wry::http::StatusCode::from_u16(response.status)
                .unwrap_or(wry::http::StatusCode::INTERNAL_SERVER_ERROR);
            let mut builder = wry::http::Response::builder().status(status);
            for (name, value) in &response.headers {
                builder = builder.header(name, value);
            }
            builder
                .body(response.body)
                .unwrap_or_else(|_| wry::http::Response::new(Cow::Owned(Vec::new())))
        });
    }

    let policy = NavPolicy {
        schemes,
        allowed_origins,
        external_origins,
    };
    let webview = build_webview(
        builder,
        tao_window,
        policy,
        navigation_handler,
        page_load_handler,
        new_window_handler,
        expand,
        height_request,
        visible,
    )?;
    webviews.push((id, webview));
    // Prism 0004: remember the packing, then apply what Linux did inside
    // `build_webview` on platforms without a GtkBox: `visible` (the Linux
    // path sets it on the GtkBox widget) and the layout itself.
    if let Some(ws) = state.windows.get_mut(&window) {
        ws.packings.insert(id, (expand, height_request));
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = wry_webview(id, state).and_then(|webview| {
            webview
                .set_visible(visible)
                .map_err(|error| RuntimeError::Webview(error.to_string()))
        });
        relayout_windows(state);
    }
    Ok(())
}

/// Whether `url` may be navigated to: the app's own origin, a blank page,
/// or one of the extra allowed origins (the dev server). Anything else
/// (http, https, file, data) is rejected.
fn navigation_allowed(url: &str, schemes: &[String], allowed_origins: &[String]) -> bool {
    if url == "about:blank" {
        return true;
    }
    if origin_matches(url, allowed_origins) {
        return true;
    }
    // A custom protocol is served at `scheme://localhost` only (app.rs
    // builds every page URL from that origin). Matching the bare scheme
    // would let `rattlekit://evil.example/` inherit the IPC bridge.
    let origin = origin_of(url);
    let Some((scheme, host)) = origin.as_deref().and_then(|o| o.split_once("://")) else {
        return false;
    };
    schemes.iter().any(|allowed| {
        allowed.eq_ignore_ascii_case(scheme) && host.eq_ignore_ascii_case("localhost")
    })
}

/// What to do with a navigation the webview requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Navigation {
    /// Load it in the webview.
    Allow,
    /// Drop it.
    Block,
    /// Hand it to the OS browser and keep the webview where it is.
    OpenExternal,
}

/// What a webview may navigate to and open: the app's own pages, and the
/// `app.security.openExternal` origins that go to the OS browser.
struct NavPolicy {
    schemes: Vec<String>,
    allowed_origins: Vec<String>,
    /// Origins (or `*`) from `app.security.openExternal`.
    external_origins: Vec<String>,
}

impl NavPolicy {
    /// Decides a navigation: the app's own pages load in the webview, an
    /// `http(s)` page whose origin is listed in `openExternal` (or any, with
    /// `*`) opens in the OS browser, and everything else (file, data, an
    /// unlisted host, a foreign host on the app's scheme) is blocked.
    fn decide(&self, url: &str) -> Navigation {
        if navigation_allowed(url, &self.schemes, &self.allowed_origins) {
            return Navigation::Allow;
        }
        let Some(origin) = origin_of(url) else {
            return Navigation::Block;
        };
        let web = origin
            .split_once("://")
            .is_some_and(|(scheme, _)| scheme == "http" || scheme == "https");
        let listed = self.external_origins.iter().any(|entry| {
            entry == "*" || origin_of(entry).is_some_and(|o| o.eq_ignore_ascii_case(&origin))
        });
        if web && listed {
            Navigation::OpenExternal
        } else {
            Navigation::Block
        }
    }

    /// Applies [`NavPolicy::decide`]; returns whether the webview itself may
    /// load `url`. An external page is handed to the browser instead, and a
    /// block is logged once.
    fn navigate(&self, url: &str) -> bool {
        match self.decide(url) {
            Navigation::Allow => true,
            Navigation::OpenExternal => {
                open_external(url);
                false
            }
            Navigation::Block => {
                log_blocked(url);
                false
            }
        }
    }

    /// A `target=_blank` link or `window.open`: never a webview window, but
    /// the same decision as a navigation.
    fn new_window(&self, url: &str) -> wry::NewWindowResponse {
        self.navigate(url);
        wry::NewWindowResponse::Deny
    }
}

/// One stderr line for a blocked navigation. The URL's path and query stay
/// out of it (they can be large or private); only the origin is named.
fn log_blocked(url: &str) {
    match origin_of(url) {
        Some(origin) if origin.starts_with("http://") || origin.starts_with("https://") => {
            eprintln!(
                "rattlekit: blocked navigation to {origin}; to open it in the browser, \
                 list it in app.security.openExternal"
            )
        }
        Some(origin) => eprintln!("rattlekit: blocked navigation to {origin}"),
        None => eprintln!(
            "rattlekit: blocked navigation to a {:?} URL",
            url.split(':').next().unwrap_or_default()
        ),
    }
}

/// Opens `url` in the OS browser. Best effort: a failure is logged, never
/// propagated into the webview callback. Only called for `http(s)` URLs, and
/// `open` hands the URL to the OS launcher as data, never through a shell
/// (on Windows that is `ShellExecuteExW`, not `cmd`).
///
/// The launch runs on its own thread so the UI thread never blocks:
/// `open::that_detached` waits for `/usr/bin/open` on macOS, observes each
/// Linux launcher for up to 250 ms, and on Windows `ShellExecuteExW` can
/// stall behind a busy shell. It does not wait for the browser itself, and
/// the launcher is waited on or reaped by a background thread, so no child
/// is left as a zombie.
fn open_external(url: &str) {
    let url = url.to_string();
    std::thread::spawn(move || {
        if let Err(error) = open::that_detached(&url) {
            eprintln!("rattlekit: cannot open {url:?} in the browser: {error}");
        }
    });
}

/// The IPC message for a request posted by the webview of `window`.
fn ipc_message(window: &str, request: &wry::http::Request<String>) -> IpcMessage {
    IpcMessage {
        window: window.to_string(),
        uri: request.uri().to_string(),
        body: request.body().clone(),
    }
}

fn build_webview<'a>(
    builder: WebViewBuilder<'a>,
    window: &'a Window,
    policy: NavPolicy,
    navigation_handler: Option<NavigationHandler>,
    page_load_handler: Option<PageLoadHandler>,
    new_window_handler: Option<NewWindowHandler>,
    expand: bool,
    height_request: Option<i32>,
    visible: bool,
) -> Result<WebView, RuntimeError> {
    // Prism 0001: a per-webview navigation handler replaces the default
    // app-shell policy — a browser's content webview loads http(s) pages,
    // which the default policy never allows. New-window requests are handed
    // to the app (a browser opens a tab) when it set a handler; with a
    // custom navigation policy but no handler they are swallowed, never
    // spawned as rogue windows.
    let builder = match navigation_handler {
        Some(handler) => {
            let builder = builder.with_navigation_handler(move |url| handler(&url));
            match new_window_handler {
                Some(handler) => builder.with_new_window_req_handler(move |url, _features| {
                    handler(&url);
                    wry::NewWindowResponse::Deny
                }),
                None => builder
                    .with_new_window_req_handler(|_url, _features| wry::NewWindowResponse::Deny),
            }
        }
        None => {
            // Only the app's own protocol (and the configured dev origin) may
            // be navigated to: a page loaded from elsewhere must never
            // inherit the IPC bridge.
            let policy = Arc::new(policy);
            let for_new_window = Arc::clone(&policy);
            builder
                .with_navigation_handler(move |url| policy.navigate(&url))
                .with_new_window_req_handler(move |url, _features| {
                    for_new_window.new_window(&url)
                })
        }
    };
    // Prism 0001: page-load reports, mapped to the runtime-neutral event.
    let builder = match page_load_handler {
        Some(handler) => builder.with_on_page_load_handler(move |event, url| {
            handler(rattlekit_runtime::PageLoadEvent {
                started: matches!(event, wry::PageLoadEvent::Started),
                url,
            });
        }),
        None => builder,
    };
    #[cfg(target_os = "linux")]
    {
        use tao::platform::unix::WindowExtUnix;
        use wry::WebViewBuilderExtUnix;
        let vbox = window
            .default_vbox()
            .ok_or_else(|| RuntimeError::Webview("window has no gtk container".into()))?;
        let webview = builder
            .build_gtk(vbox)
            .map_err(|error| RuntimeError::Webview(error.to_string()))?;
        // Prism 0001: wry packs every webview expand+fill into the GtkBox;
        // repack the just-created webview (the last child) per attributes so
        // a chrome strip keeps its fixed height while content fills the rest.
        {
            use gtk::prelude::{BoxExt, ContainerExt, WidgetExt};
            let mut children: Vec<gtk::Widget> = Vec::new();
            vbox.foreach(|child| children.push(child.clone()));
            if let Some(widget) = children.last() {
                if let Some(height) = height_request {
                    widget.set_height_request(height);
                }
                widget.set_visible(visible);
                vbox.set_child_packing(widget, expand, true, 0, gtk::PackType::Start);
            }
        }
        Ok(webview)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (expand, height_request, visible);
        builder
            .build(window)
            .map_err(|error| RuntimeError::Webview(error.to_string()))
    }
}

/// Mutable entry of window `id`, or an error naming the unknown id.
fn window_entry<V>(windows: &mut HashMap<u32, V>, id: u32) -> Result<&mut V, RuntimeError> {
    windows
        .get_mut(&id)
        .ok_or_else(|| RuntimeError::Window(format!("unknown window {id}")))
}

/// Removes window `id`; returns whether the event loop should exit.
fn take_window<V>(windows: &mut HashMap<u32, V>, id: u32) -> Result<bool, RuntimeError> {
    windows
        .remove(&id)
        .ok_or_else(|| RuntimeError::Window(format!("unknown window {id}")))?;
    Ok(exits_after_close(windows.len()))
}

fn set_window_title(id: u32, title: &str, state: &mut MainState) -> Result<(), RuntimeError> {
    window_entry(&mut state.windows, id)?
        .window
        .set_title(title);
    Ok(())
}

/// Applies one window action through tao's own window methods.
fn window_action(id: u32, action: WindowAction, state: &mut MainState) -> Result<(), RuntimeError> {
    let window = &window_entry(&mut state.windows, id)?.window;
    match action {
        WindowAction::SetSize { width, height } => {
            window.set_inner_size(LogicalSize::new(width, height))
        }
        WindowAction::SetMinSize { width, height } => {
            window.set_min_inner_size(min_size(width, height))
        }
        WindowAction::SetMaxSize { width, height } => {
            window.set_max_inner_size(min_size(width, height))
        }
        WindowAction::SetPosition { x, y } => {
            window.set_outer_position(tao::dpi::LogicalPosition::new(x, y))
        }
        WindowAction::Center => {
            // tao has no `center`, so the position is computed from the
            // monitor's work area and the window's outer size.
            if let Some(monitor) = window.current_monitor() {
                let area = monitor.size();
                let origin = monitor.position();
                let size = window.outer_size();
                let x = origin.x + ((area.width as i32 - size.width as i32) / 2).max(0);
                let y = origin.y + ((area.height as i32 - size.height as i32) / 2).max(0);
                window.set_outer_position(tao::dpi::PhysicalPosition::new(x, y));
            }
        }
        WindowAction::Show => window.set_visible(true),
        WindowAction::Hide => window.set_visible(false),
        WindowAction::Minimize => window.set_minimized(true),
        WindowAction::Unminimize => window.set_minimized(false),
        WindowAction::Maximize => window.set_maximized(true),
        WindowAction::Unmaximize => window.set_maximized(false),
        WindowAction::SetFullscreen(fullscreen) => {
            window.set_fullscreen(fullscreen.then_some(tao::window::Fullscreen::Borderless(None)))
        }
    }
    Ok(())
}

/// The logical size tao takes for a min/max constraint: set only when both
/// dimensions are given, cleared otherwise.
fn min_size(width: Option<u32>, height: Option<u32>) -> Option<LogicalSize<u32>> {
    Some(LogicalSize::new(width?, height?))
}

/// Opens or closes the web inspector of `webview`. wry only exposes the
/// devtools methods in debug builds (or with its `devtools` feature), so a
/// release build reports that instead.
fn set_devtools(webview: u32, open: bool, state: &MainState) -> Result<(), RuntimeError> {
    let view = state
        .windows
        .values()
        .flat_map(|entry| entry.webviews.iter())
        .find(|(id, _)| *id == webview)
        .map(|(_, view)| view)
        .ok_or(RuntimeError::UnknownWebview(WebviewId(webview)))?;
    #[cfg(debug_assertions)]
    {
        if open {
            view.open_devtools();
        } else {
            view.close_devtools();
        }
        Ok(())
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = (view, open);
        Err(RuntimeError::Webview(
            "devtools are only available in debug builds".into(),
        ))
    }
}

fn focus_window(id: u32, state: &mut MainState) -> Result<(), RuntimeError> {
    window_entry(&mut state.windows, id)?.window.set_focus();
    Ok(())
}

/// Closes window `id`; returns whether the event loop should exit. The
/// webviews drop before the window because of `WindowState`'s field order.
fn close_window(id: u32, state: &mut MainState) -> Result<bool, RuntimeError> {
    let closed = state.windows.get(&id).map(|entry| {
        let views = entry
            .webviews
            .iter()
            .map(|(id, _)| *id)
            .collect::<Vec<u32>>();
        (entry.label.clone(), views)
    });
    let exit = take_window(&mut state.windows, id)?;
    if let Some((label, views)) = closed {
        forget_window(state, id, &label, &views);
    }
    Ok(exit)
}

/// Drops `label` from the app's window and webview maps, but only entries
/// that still describe the closed window `id` and its `webviews`: a window
/// recreated under the same label in between keeps its fresh entries.
fn forget_window(state: &MainState, id: u32, label: &str, webviews_closed: &[u32]) {
    if let Some(windows) = &state.window_labels {
        let mut windows = lock_or_recover(windows);
        if windows.get(label) == Some(&WindowId(id)) {
            windows.remove(label);
        }
    }
    if let Some(webviews) = &state.webviews {
        let mut webviews = lock_or_recover(webviews);
        if webviews
            .get(label)
            .is_some_and(|view| webviews_closed.contains(&view.0))
        {
            webviews.remove(label);
        }
    }
}

// A poisoned lock only means some other thread panicked while holding it;
// the guarded data is still consistent, so recover instead of panicking too.
fn lock_or_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn evaluate_script(webview: u32, js: &str, state: &MainState) -> Result<(), RuntimeError> {
    for entry in state.windows.values() {
        if let Some((_, view)) = entry.webviews.iter().find(|(id, _)| *id == webview) {
            return view
                .evaluate_script(js)
                .map_err(|error| RuntimeError::Webview(error.to_string()));
        }
    }
    Err(RuntimeError::UnknownWebview(WebviewId(webview)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn pending_queue_keeps_fifo_order() {
        let queue = Mutex::new(Vec::new());
        enqueue(
            &queue,
            Pending::CreateWindow {
                id: 0,
                attrs: WindowAttributes::default(),
            },
        )
        .expect("enqueue");
        enqueue(
            &queue,
            Pending::CreateWindow {
                id: 1,
                attrs: WindowAttributes::default(),
            },
        )
        .expect("enqueue");

        let mut drained = drain_queue(&queue).expect("drain").into_iter();
        assert!(matches!(
            drained.next(),
            Some(Pending::CreateWindow { id: 0, .. })
        ));
        assert!(matches!(
            drained.next(),
            Some(Pending::CreateWindow { id: 1, .. })
        ));
        assert!(drained.next().is_none());
        assert!(drain_queue(&queue).expect("drain").is_empty());
    }

    #[test]
    fn main_thread_evaluates_inline_other_threads_post() {
        assert_eq!(delivery(true), Delivery::Inline);
        assert_eq!(delivery(false), Delivery::Queued);
    }

    #[test]
    fn ipc_message_carries_the_window_label() {
        let request = wry::http::Request::builder()
            .uri("ipc://localhost")
            .body("<json>".to_string())
            .unwrap();
        let message = ipc_message("settings", &request);
        assert_eq!(message.window, "settings");
        assert_eq!(message.body, "<json>");
        assert_eq!(message.uri, "ipc://localhost/");
    }

    #[test]
    fn navigation_is_limited_to_the_app_protocol() {
        let schemes = vec!["rattlekit".to_string()];
        assert!(navigation_allowed(
            "rattlekit://localhost/index.html",
            &schemes,
            &[]
        ));
        assert!(navigation_allowed("about:blank", &schemes, &[]));
        for url in [
            "http://example.com/",
            "https://example.com/",
            "file:///etc/passwd",
            "data:text/html,hi",
        ] {
            assert!(
                !navigation_allowed(url, &schemes, &[]),
                "{url} must not navigate"
            );
        }
    }

    #[test]
    fn navigation_accepts_the_app_origin_it_is_passed() {
        // app.rs derives the platform's app origin and passes it in; here
        // it must be accepted, whatever the platform.
        let schemes = vec!["rattlekit".to_string()];
        let origins = vec![
            "rattlekit://localhost".to_string(),
            "http://rattlekit.localhost".to_string(),
        ];
        assert!(navigation_allowed(
            "rattlekit://localhost/index.html",
            &schemes,
            &origins
        ));
        assert!(navigation_allowed(
            "http://rattlekit.localhost/index.html",
            &schemes,
            &origins
        ));
        assert!(!navigation_allowed(
            "http://rattlekit.evil/index.html",
            &schemes,
            &origins
        ));
        assert!(!navigation_allowed(
            "http://evil.localhost/index.html",
            &schemes,
            &origins
        ));
    }

    #[test]
    fn navigation_rejects_a_foreign_host_on_the_app_scheme() {
        let schemes = vec!["rattlekit".to_string()];
        for url in [
            "rattlekit://evil.example/",
            "rattlekit://evil.example/index.html",
            "rattlekit:foo",
            "rattlekit://localhost.evil.example/",
        ] {
            assert!(
                !navigation_allowed(url, &schemes, &[]),
                "{url} must not navigate"
            );
        }
        // The dev origin is still allowed, but only its own origin.
        let origins = vec!["http://localhost:5173".to_string()];
        assert!(navigation_allowed(
            "http://localhost:5173/",
            &schemes,
            &origins
        ));
        assert!(!navigation_allowed(
            "rattlekit://localhost:5173/",
            &schemes,
            &origins
        ));
        assert!(navigation_allowed("about:blank", &schemes, &origins));
    }

    #[test]
    fn navigation_accepts_configured_origins_only() {
        let schemes = vec!["rattlekit".to_string()];
        let origins = vec!["http://localhost:5173".to_string()];
        assert!(navigation_allowed(
            "http://localhost:5173/",
            &schemes,
            &origins
        ));
        assert!(navigation_allowed(
            "http://localhost:5173/app?x=1",
            &schemes,
            &origins
        ));
        assert!(navigation_allowed(
            "HTTP://LocalHost:5173/",
            &schemes,
            &origins
        ));
        for url in [
            "http://localhost:51730/",
            "http://localhost:5173.evil.com/",
            "https://localhost:5173/",
            "http://example.com/",
        ] {
            assert!(
                !navigation_allowed(url, &schemes, &origins),
                "{url} must not navigate"
            );
        }
    }

    #[test]
    fn closing_last_window_exits() {
        assert!(exits_after_close(0));
        assert!(!exits_after_close(1));
    }

    fn policy(external: &[&str]) -> NavPolicy {
        NavPolicy {
            schemes: vec!["rattlekit".to_string()],
            allowed_origins: vec!["rattlekit://localhost".to_string()],
            external_origins: external.iter().map(|o| o.to_string()).collect(),
        }
    }

    #[test]
    fn external_navigation_is_blocked_by_default() {
        let policy = policy(&[]);
        assert_eq!(
            policy.decide("rattlekit://localhost/index.html"),
            Navigation::Allow
        );
        assert_eq!(policy.decide("about:blank"), Navigation::Allow);
        for url in [
            "https://example.com/docs",
            "http://example.com/",
            "rattlekit://evil.example/",
            "file:///etc/passwd",
            "data:text/html,hi",
            "nonsense",
        ] {
            assert_eq!(policy.decide(url), Navigation::Block, "{url}");
        }
    }

    #[test]
    fn only_listed_origins_open_in_the_browser() {
        let policy = policy(&["https://docs.example.com", "http://localhost:3000"]);
        for url in [
            "https://docs.example.com/a/b?x=1&y=2",
            "HTTPS://Docs.Example.com:443/",
            "http://localhost:3000/",
        ] {
            assert_eq!(policy.decide(url), Navigation::OpenExternal, "{url}");
        }
        for url in [
            "http://docs.example.com/",
            "https://docs.example.com:8443/",
            "https://example.com/",
            "https://docs.example.com.evil.com/",
            // The host is evil.com: `&` and `\` do not extend the origin.
            "https://docs.example.com&calc.exe@evil.com/",
            "https://evil.com\\@docs.example.com/",
        ] {
            assert_eq!(policy.decide(url), Navigation::Block, "{url}");
        }
    }

    #[test]
    fn star_opens_any_http_origin_but_no_other_scheme() {
        let policy = policy(&["*"]);
        assert_eq!(
            policy.decide("https://example.com/?a=1&b=2"),
            Navigation::OpenExternal
        );
        assert_eq!(
            policy.decide("http://example.com&calc.exe/"),
            Navigation::OpenExternal
        );
        for url in [
            "file:///etc/passwd",
            "ms-msdt:/id",
            "javascript:alert(1)",
            "rattlekit://evil.example/",
            "ftp://example.com/",
        ] {
            assert_eq!(policy.decide(url), Navigation::Block, "{url}");
        }
    }

    #[test]
    fn close_hook_decides_whether_a_window_closes() {
        // Default: no hook, every close proceeds.
        assert!(may_close(None, "main"));
        // A hook that says no (unsaved changes) vetoes; one that says yes
        // lets the close through, and it sees the window's label.
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let veto: CloseHook = Box::new(move |label| {
            seen.lock().unwrap().push(label.to_string());
            false
        });
        assert!(!may_close(Some(&veto), "main"));
        assert_eq!(*asked.lock().unwrap(), ["main"]);
        let allow: CloseHook = Box::new(|_| true);
        assert!(may_close(Some(&allow), "main"));
    }

    #[test]
    fn closing_the_last_window_reports_exit() {
        // A close that leaves no window behind must ask the loop to exit.
        let mut windows = HashMap::from([(0u32, "a"), (1, "b")]);
        assert!(!take_window(&mut windows, 0).expect("window 0 exists"));
        assert!(take_window(&mut windows, 1).expect("window 1 exists"));
    }

    #[test]
    fn take_window_removes_only_the_named_window() {
        let mut windows = HashMap::from([(0u32, "a"), (1, "b")]);
        assert!(!take_window(&mut windows, 0).expect("window 0 exists"));
        assert_eq!(windows.keys().copied().collect::<Vec<_>>(), vec![1]);
        assert!(take_window(&mut windows, 1).expect("window 1 exists"));
        assert!(windows.is_empty());
    }

    #[test]
    fn unknown_window_is_an_error() {
        let mut windows = HashMap::from([(0u32, "a")]);
        for error in [
            take_window(&mut windows, 7).unwrap_err(),
            window_entry(&mut windows, 7).err().unwrap(),
        ] {
            assert!(
                matches!(error, RuntimeError::Window(ref message) if message == "unknown window 7")
            );
        }
        assert!(window_entry(&mut windows, 0).is_ok());
    }

    /// A `DrainWork` fake: sleeps like a slow command, recording when it
    /// finished, then reports `left` items as still running.
    struct SlowDrain {
        delay: Duration,
        left: usize,
        order: Arc<std::sync::Mutex<Vec<&'static str>>>,
    }

    impl DrainWork for SlowDrain {
        fn drain(&mut self, timeout: Duration) -> usize {
            let waited = self.delay.min(timeout);
            std::thread::sleep(waited);
            if self.delay <= timeout {
                self.order.lock().unwrap().push("command");
            }
            self.left
        }
    }

    fn exit_state(work: Box<dyn DrainWork>) -> Option<ExitWork> {
        Some(ExitWork { work })
    }

    #[test]
    fn exit_waits_for_a_slow_command_before_the_callback() {
        // A 100ms command and a callback that records order in a shared Vec:
        // the callback must observe the command already finished.
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut exit = exit_state(Box::new(SlowDrain {
            delay: Duration::from_millis(100),
            left: 0,
            order: Arc::clone(&order),
        }));
        let callback_order = Arc::clone(&order);
        let mut on_exit: Option<Box<dyn FnOnce()>> = Some(Box::new(move || {
            callback_order.lock().unwrap().push("callback");
        }));
        let start = std::time::Instant::now();
        let left = finish_exit(&mut exit, EXIT_DRAIN_TIMEOUT, &mut on_exit);
        assert!(start.elapsed() < EXIT_DRAIN_TIMEOUT);
        assert_eq!(left, 0);
        assert_eq!(*order.lock().unwrap(), ["command", "callback"]);
        assert!(on_exit.is_none());
    }

    #[test]
    fn exit_returns_after_the_timeout_with_a_stuck_command() {
        // The fake takes far longer than the timeout: the exit must return
        // at the timeout anyway and report the command as still running.
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut exit = exit_state(Box::new(SlowDrain {
            delay: Duration::from_secs(30),
            left: 1,
            order: Arc::clone(&order),
        }));
        let ran = Arc::new(AtomicUsize::new(0));
        let callback_ran = Arc::clone(&ran);
        let mut on_exit: Option<Box<dyn FnOnce()>> = Some(Box::new(move || {
            callback_ran.fetch_add(1, Ordering::SeqCst);
        }));
        let timeout = Duration::from_millis(100);
        let start = std::time::Instant::now();
        let left = finish_exit(&mut exit, timeout, &mut on_exit);
        // Bounded by the timeout, not by the stuck command.
        assert!(start.elapsed() >= timeout);
        assert!(start.elapsed() < Duration::from_secs(5));
        // Reported as still running, and the callback ran anyway.
        assert_eq!(left, 1);
        assert_eq!(ran.load(Ordering::SeqCst), 1);
        // The command never finished, so it never recorded itself.
        assert!(order.lock().unwrap().is_empty());
    }

    #[test]
    fn exit_callbacks_run_in_registration_order() {
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut exit = exit_state(Box::new(SlowDrain {
            delay: Duration::from_millis(10),
            left: 0,
            order: Arc::clone(&order),
        }));
        // Built the way the app builds it: registration order, first to last.
        let hooks: Vec<Box<dyn FnOnce() + Send>> = ["first", "second"]
            .into_iter()
            .map(|name| {
                let order = Arc::clone(&order);
                Box::new(move || order.lock().unwrap().push(name)) as Box<dyn FnOnce() + Send>
            })
            .collect();
        let mut on_exit: Option<Box<dyn FnOnce()>> = Some(Box::new(move || {
            for hook in hooks {
                hook();
            }
        }));
        let left = finish_exit(&mut exit, EXIT_DRAIN_TIMEOUT, &mut on_exit);
        assert_eq!(left, 0);
        // The drain finished before either callback ran.
        assert_eq!(*order.lock().unwrap(), ["command", "first", "second"]);
    }

    #[test]
    fn exit_work_runs_once_across_exit_paths() {
        // The loop's LoopDestroyed handler and the post-loop path both call
        // `run_exit_once`; whichever comes second must find nothing to run.
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));
        let hook_order = Arc::clone(&order);
        let slots: ExitSlots = RefCell::new((
            exit_state(Box::new(SlowDrain {
                delay: Duration::ZERO,
                left: 0,
                order: Arc::clone(&order),
            })),
            Some(Box::new(move || hook_order.lock().unwrap().push("hook"))),
        ));
        run_exit_once(&slots);
        run_exit_once(&slots);
        assert_eq!(*order.lock().unwrap(), ["command", "hook"]);
    }
}
