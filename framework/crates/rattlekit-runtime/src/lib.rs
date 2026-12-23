//! Backend-agnostic runtime traits for RattleKit.
//!
//! This crate defines the boundary between the app-facing framework and the
//! platform runtime (the event loop, windows and webviews). It contains no
//! platform code: a runtime crate such as `rattlekit-runtime-wry` implements
//! [`Runtime`] and supplies a [`RuntimeHandle`] backed by its own event loop.

use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

/// Error returned by runtime operations.
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    /// The platform event loop failed to start or run.
    #[error("event loop error: {0}")]
    EventLoop(String),
    /// Creating or operating a window failed.
    #[error("window error: {0}")]
    Window(String),
    /// Creating or operating a webview failed.
    #[error("webview error: {0}")]
    Webview(String),
    /// The runtime has no webview with this id (its window closed).
    #[error("unknown webview {0:?}")]
    UnknownWebview(WebviewId),
    /// The work could not be handed to the main thread.
    #[error("main thread dispatch failed: {0}")]
    MainThread(String),
    /// The runtime has already shut down.
    #[error("runtime has shut down")]
    Closed,
}

/// An opaque runtime-assigned window identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowId(pub u32);

/// An opaque runtime-assigned webview identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WebviewId(pub u32);

/// One change to a window's OS state, applied by [`RuntimeBackend::window_action`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowAction {
    /// Sets the inner (content) size in logical pixels.
    SetSize { width: u32, height: u32 },
    /// Sets the minimum inner size; `None` for either dimension clears it
    /// (the platform sets both together).
    SetMinSize {
        width: Option<u32>,
        height: Option<u32>,
    },
    /// Sets the maximum inner size; `None` for either dimension clears it.
    SetMaxSize {
        width: Option<u32>,
        height: Option<u32>,
    },
    /// Moves the window's outer top-left corner to `(x, y)` in logical pixels.
    SetPosition { x: i32, y: i32 },
    /// Centers the window on its current monitor.
    Center,
    /// Shows a hidden window.
    Show,
    /// Hides the window.
    Hide,
    /// Minimizes the window.
    Minimize,
    /// Restores a minimized window.
    Unminimize,
    /// Maximizes the window.
    Maximize,
    /// Restores a maximized window.
    Unmaximize,
    /// Enters borderless fullscreen, or leaves fullscreen.
    SetFullscreen(bool),
}

/// Decides whether the window `label` may close: `true` lets it.
///
/// Set with [`RuntimeBackend::set_close_hook`]; it runs on the runtime's loop
/// thread, so it must return promptly (a dialog blocks the UI until answered).
pub type CloseHook = Box<dyn Fn(&str) -> bool + Send>;

/// Attributes used to create a window.
#[derive(Clone, Debug)]
pub struct WindowAttributes {
    /// Stable label used to address the window (for example in capabilities).
    pub label: String,
    /// Text shown in the window's title bar.
    pub title: String,
    /// Initial inner width in logical pixels.
    pub width: u32,
    /// Initial inner height in logical pixels.
    pub height: u32,
    /// Whether the user may resize the window.
    pub resizable: bool,
    /// Minimum inner width in logical pixels, with `min_height`.
    pub min_width: Option<u32>,
    /// Minimum inner height in logical pixels, with `min_width`.
    pub min_height: Option<u32>,
}

impl Default for WindowAttributes {
    fn default() -> Self {
        Self {
            label: "main".into(),
            title: String::new(),
            width: 800,
            height: 600,
            resizable: true,
            min_width: None,
            min_height: None,
        }
    }
}

impl WindowAttributes {
    /// Sets the window label.
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    /// Sets the window title.
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Sets the initial inner size in logical pixels.
    pub fn with_size(mut self, width: u32, height: u32) -> Self {
        self.width = width;
        self.height = height;
        self
    }

    /// Sets whether the window is resizable.
    pub fn with_resizable(mut self, resizable: bool) -> Self {
        self.resizable = resizable;
        self
    }

    /// Sets the minimum inner size in logical pixels.
    pub fn with_min_size(mut self, min_width: Option<u32>, min_height: Option<u32>) -> Self {
        self.min_width = min_width;
        self.min_height = min_height;
        self
    }
}

/// A request for an asset, from a custom protocol or the asset server.
#[derive(Clone, Debug)]
pub struct AssetRequest {
    /// The full request URI, for example `rattlekit://localhost/index.html`.
    pub uri: String,
    /// The HTTP method, for example `GET`.
    pub method: String,
}

/// A response served for an [`AssetRequest`].
#[derive(Clone, Debug)]
pub struct AssetResponse {
    /// HTTP status code.
    pub status: u16,
    /// Response headers as `(name, value)` pairs.
    pub headers: Vec<(String, String)>,
    /// Response body bytes; borrowed when they are embedded in the binary.
    pub body: Cow<'static, [u8]>,
}

impl AssetResponse {
    /// Builds a `200 OK` response with the given body and `Content-Type`.
    pub fn ok(body: impl Into<Cow<'static, [u8]>>, mime: impl Into<String>) -> Self {
        Self {
            status: 200,
            headers: vec![("content-type".into(), mime.into())],
            body: body.into(),
        }
    }
}

/// A custom protocol the webview can serve, such as `rattlekit://`.
#[derive(Clone)]
pub struct CustomProtocol {
    /// Scheme name without the `://` suffix.
    pub name: String,
    /// Handler that turns a request into a response.
    pub handler: Arc<dyn Fn(AssetRequest) -> AssetResponse + Send + Sync>,
}

impl fmt::Debug for CustomProtocol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomProtocol")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// A message posted from webview JavaScript through the IPC bridge.
#[derive(Clone, Debug)]
pub struct IpcMessage {
    /// Label of the window whose webview posted the message, for
    /// window-scoped capability checks.
    pub window: String,
    /// URI of the page that posted the message.
    pub uri: String,
    /// Raw message body, normally a JSON envelope.
    pub body: String,
}

/// Decides whether a URL may load in the webview: `true` allows it. Set with
/// [`WebviewAttributes::with_navigation_handler`]; it replaces the default
/// app-shell navigation policy for that webview, so a browser app can load
/// `http(s)` pages in its content webviews.
pub type NavigationHandler = Box<dyn Fn(&str) -> bool + Send + Sync>;

/// Reports that a page load started or finished in a webview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageLoadEvent {
    /// `true` when the load started, `false` when it finished.
    pub started: bool,
    /// URL being (or just finished) loading.
    pub url: String,
}

/// Receives [`PageLoadEvent`]s for a webview.
pub type PageLoadHandler = Box<dyn Fn(PageLoadEvent) + Send + Sync>;

/// Receives the URL of a new-window request (`target="_blank"`,
/// `window.open`). When set, the runtime treats the request as handled: the
/// app decides what to do (a browser opens a tab), the webview opens nothing.
pub type NewWindowHandler = Box<dyn Fn(&str) + Send + Sync>;

/// Attributes used to create a webview.
#[derive(Default)]
pub struct WebviewAttributes {
    /// Initial URL to load.
    pub url: String,
    /// Scripts injected before any page content loads.
    pub initialization_script: Vec<String>,
    /// Handler for messages posted from JavaScript.
    pub ipc_handler: Option<Box<dyn Fn(IpcMessage) + Send + Sync>>,
    /// Custom protocols served to the webview.
    pub custom_protocols: Vec<CustomProtocol>,
    /// Extra origins (`scheme://host:port`) the webview may navigate to,
    /// beyond the custom protocols. The dev server sets it in
    /// development; production leaves it empty. IPC trust is the app's
    /// (`rattlekit::app`), which checks its own origins and the dev origin.
    pub allowed_origins: Vec<String>,
    /// `http(s)` origins (`app.security.openExternal`) that a navigation is
    /// allowed to hand to the OS browser, or `*` for any. External
    /// navigation is blocked when it is empty.
    pub external_origins: Vec<String>,
    /// Overrides the default navigation policy for this webview.
    pub navigation_handler: Option<NavigationHandler>,
    /// Reports page-load progress for this webview.
    pub page_load_handler: Option<PageLoadHandler>,
    /// Receives new-window request URLs for this webview.
    pub new_window_handler: Option<NewWindowHandler>,
    /// GtkBox packing: whether the webview expands to fill leftover space.
    /// A fixed-height chrome strip uses `false` with `height_request`.
    pub expand: bool,
    /// Fixed height request in pixels (GTK); `None` leaves it unset.
    pub height_request: Option<i32>,
    /// Whether the webview is visible after creation.
    pub visible: bool,
}

impl WebviewAttributes {
    /// Sets extra origins the webview may navigate to and send IPC from.
    pub fn with_allowed_origins(mut self, origins: Vec<String>) -> Self {
        self.allowed_origins = origins;
        self
    }

    /// Overrides the default navigation policy for this webview.
    pub fn with_navigation_handler<F>(mut self, handler: F) -> Self
    where
        F: Fn(&str) -> bool + Send + Sync + 'static,
    {
        self.navigation_handler = Some(Box::new(handler));
        self
    }

    /// Reports page-load progress for this webview.
    pub fn with_page_load_handler<F>(mut self, handler: F) -> Self
    where
        F: Fn(PageLoadEvent) + Send + Sync + 'static,
    {
        self.page_load_handler = Some(Box::new(handler));
        self
    }

    /// Receives new-window request URLs for this webview.
    pub fn with_new_window_handler<F>(mut self, handler: F) -> Self
    where
        F: Fn(&str) + Send + Sync + 'static,
    {
        self.new_window_handler = Some(Box::new(handler));
        self
    }

    /// Sets GtkBox packing: whether the webview expands to fill leftover
    /// space (default `true`).
    pub fn with_expand(mut self, expand: bool) -> Self {
        self.expand = expand;
        self
    }

    /// Sets a fixed height request in pixels (GTK), for a chrome strip.
    pub fn with_height_request(mut self, request: Option<i32>) -> Self {
        self.height_request = request;
        self
    }

    /// Sets whether the webview is visible after creation (default `true`).
    pub fn with_visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }
}

impl fmt::Debug for WebviewAttributes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebviewAttributes")
            .field("url", &self.url)
            .field("initialization_script", &self.initialization_script)
            .field(
                "ipc_handler",
                &self.ipc_handler.as_ref().map(|_| "<handler>"),
            )
            .field("custom_protocols", &self.custom_protocols)
            .field("allowed_origins", &self.allowed_origins)
            .field("external_origins", &self.external_origins)
            .field(
                "navigation_handler",
                &self.navigation_handler.as_ref().map(|_| "<handler>"),
            )
            .field(
                "page_load_handler",
                &self.page_load_handler.as_ref().map(|_| "<handler>"),
            )
            .field(
                "new_window_handler",
                &self.new_window_handler.as_ref().map(|_| "<handler>"),
            )
            .field("expand", &self.expand)
            .field("height_request", &self.height_request)
            .field("visible", &self.visible)
            .finish()
    }
}

/// Events the runtime reports back to the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeEvent {
    /// The runtime is exiting.
    Exit,
}

/// A `Send + Sync` channel for sending [`RuntimeEvent`]s to the runtime.
#[derive(Clone)]
pub struct EventProxy {
    handler: Arc<dyn Fn(RuntimeEvent) -> Result<(), RuntimeError> + Send + Sync>,
}

impl EventProxy {
    /// Creates a proxy that forwards events to `handler`.
    pub fn new(
        handler: impl Fn(RuntimeEvent) -> Result<(), RuntimeError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            handler: Arc::new(handler),
        }
    }

    /// Sends an event to the runtime. Returns [`RuntimeError::Closed`] once
    /// the runtime has shut down.
    pub fn send(&self, event: RuntimeEvent) -> Result<(), RuntimeError> {
        (self.handler)(event)
    }
}

impl fmt::Debug for EventProxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EventProxy")
    }
}

/// Operations a runtime exposes to app code running on its event loop.
pub trait RuntimeBackend: Send + Sync {
    /// Creates a window and returns its identifier.
    fn create_window(&self, attrs: WindowAttributes) -> Result<WindowId, RuntimeError>;
    /// Creates a webview inside `window` and returns its identifier.
    fn create_webview(
        &self,
        window: WindowId,
        attrs: WebviewAttributes,
    ) -> Result<WebviewId, RuntimeError>;
    /// Changes the title of `window`.
    ///
    /// Callable from any thread: the change is applied on the runtime's loop
    /// thread.
    fn set_window_title(&self, window: WindowId, title: &str) -> Result<(), RuntimeError>;
    /// Applies one [`WindowAction`] to `window`.
    ///
    /// Callable from any thread: the change is applied on the runtime's loop
    /// thread.
    fn window_action(&self, window: WindowId, action: WindowAction) -> Result<(), RuntimeError>;
    /// Opens or closes the web inspector of `webview`. Debug builds only: a
    /// release runtime reports [`RuntimeError::Webview`] instead.
    ///
    /// Callable from any thread: the change is applied on the runtime's loop
    /// thread.
    fn set_devtools(&self, webview: WebviewId, open: bool) -> Result<(), RuntimeError>;
    /// Installs the hook that decides whether a window may close. Without one
    /// every close proceeds.
    ///
    /// Callable from any thread: the hook is installed on the runtime's loop
    /// thread.
    fn set_close_hook(&self, hook: CloseHook) -> Result<(), RuntimeError>;
    /// Gives `window` focus.
    ///
    /// Callable from any thread: the change is applied on the runtime's loop
    /// thread. Best effort, because tao reports no result for it.
    fn focus_window(&self, window: WindowId);
    /// Closes `window`, ending the runtime if it was the last one.
    ///
    /// Callable from any thread: the close is applied on the runtime's loop
    /// thread.
    fn close_window(&self, window: WindowId) -> Result<(), RuntimeError>;
    /// Runs `f` on the runtime's main thread.
    fn run_on_main_thread(&self, f: Box<dyn FnOnce() + Send>) -> Result<(), RuntimeError>;
    /// Evaluates `js` in the webview on the runtime's main thread.
    fn evaluate_script(&self, webview: WebviewId, js: &str) -> Result<(), RuntimeError>;
    /// Shows or hides `webview` without closing it: a hidden webview keeps
    /// its session, history and scroll position. This is how a browser
    /// switches tabs and how a lock screen hides page content.
    fn set_webview_visible(&self, webview: WebviewId, visible: bool) -> Result<(), RuntimeError>;
    /// Loads `url` in `webview`, keeping its history.
    fn navigate_webview(&self, webview: WebviewId, url: &str) -> Result<(), RuntimeError>;
    /// Closes `webview` and drops its session. The webview is removed from
    /// its window; closing an unknown id reports
    /// [`RuntimeError::UnknownWebview`].
    fn close_webview(&self, webview: WebviewId) -> Result<(), RuntimeError>;
    /// Goes back one entry in `webview`'s session history (Linux only).
    fn webview_back(&self, webview: WebviewId) -> Result<(), RuntimeError>;
    /// Goes forward one entry in `webview`'s session history (Linux only).
    fn webview_forward(&self, webview: WebviewId) -> Result<(), RuntimeError>;
    /// Sets `webview`'s zoom level (`1.0` = default, Linux only).
    fn set_webview_zoom(&self, webview: WebviewId, zoom: f64) -> Result<(), RuntimeError>;
    /// Returns the URL `webview` currently shows.
    fn webview_url(&self, webview: WebviewId) -> Result<String, RuntimeError>;
    /// Repacks `webview` inside its GtkBox: `expand` fills leftover space,
    /// `height_request` pins a fixed height. This is how the chrome strip
    /// stays on top while content webviews fill the rest.
    fn set_webview_packing(
        &self,
        webview: WebviewId,
        expand: bool,
        height_request: Option<i32>,
    ) -> Result<(), RuntimeError>;
    /// Returns a proxy for sending events to the runtime.
    fn event_proxy(&self) -> EventProxy;
}

/// Work the runtime's exit path must let finish before the app's exit hooks
/// run. A command queue (the app's worker pool) implements it.
pub trait DrainWork: Send {
    /// Waits until the queued work has finished, at most `timeout`.
    ///
    /// Returns the number of items still running after the wait: `0` when
    /// everything finished, more when the timeout expired first (the call
    /// must then return promptly, not wait for the stuck work).
    fn drain(&mut self, timeout: Duration) -> usize;
}

/// Cheaply cloneable handle to a running runtime.
#[derive(Clone)]
pub struct RuntimeHandle {
    backend: Arc<dyn RuntimeBackend>,
}

impl RuntimeHandle {
    /// Creates a handle around a runtime backend.
    pub fn new(backend: Arc<dyn RuntimeBackend>) -> Self {
        Self { backend }
    }

    /// Creates a window and returns its identifier.
    pub fn create_window(&self, attrs: WindowAttributes) -> Result<WindowId, RuntimeError> {
        self.backend.create_window(attrs)
    }

    /// Creates a webview inside `window` and returns its identifier.
    pub fn create_webview(
        &self,
        window: WindowId,
        attrs: WebviewAttributes,
    ) -> Result<WebviewId, RuntimeError> {
        self.backend.create_webview(window, attrs)
    }

    /// Changes the title of `window`, from any thread.
    pub fn set_window_title(&self, window: WindowId, title: &str) -> Result<(), RuntimeError> {
        self.backend.set_window_title(window, title)
    }

    /// Applies one [`WindowAction`] to `window`, from any thread.
    pub fn window_action(
        &self,
        window: WindowId,
        action: WindowAction,
    ) -> Result<(), RuntimeError> {
        self.backend.window_action(window, action)
    }

    /// Opens or closes the web inspector of `webview` (debug builds).
    pub fn set_devtools(&self, webview: WebviewId, open: bool) -> Result<(), RuntimeError> {
        self.backend.set_devtools(webview, open)
    }

    /// Installs the hook that decides whether a window may close.
    pub fn set_close_hook(&self, hook: CloseHook) -> Result<(), RuntimeError> {
        self.backend.set_close_hook(hook)
    }

    /// Gives `window` focus, from any thread.
    pub fn focus_window(&self, window: WindowId) {
        self.backend.focus_window(window)
    }

    /// Closes `window`, from any thread.
    pub fn close_window(&self, window: WindowId) -> Result<(), RuntimeError> {
        self.backend.close_window(window)
    }

    /// Runs `f` on the runtime's main thread.
    pub fn run_on_main_thread(&self, f: Box<dyn FnOnce() + Send>) -> Result<(), RuntimeError> {
        self.backend.run_on_main_thread(f)
    }

    /// Evaluates `js` in the webview on the runtime's main thread.
    pub fn evaluate_script(&self, webview: WebviewId, js: &str) -> Result<(), RuntimeError> {
        self.backend.evaluate_script(webview, js)
    }

    /// Shows or hides `webview` without closing it, from any thread.
    pub fn set_webview_visible(
        &self,
        webview: WebviewId,
        visible: bool,
    ) -> Result<(), RuntimeError> {
        self.backend.set_webview_visible(webview, visible)
    }

    /// Loads `url` in `webview`, from any thread.
    pub fn navigate_webview(&self, webview: WebviewId, url: &str) -> Result<(), RuntimeError> {
        self.backend.navigate_webview(webview, url)
    }

    /// Closes `webview`, from any thread.
    pub fn close_webview(&self, webview: WebviewId) -> Result<(), RuntimeError> {
        self.backend.close_webview(webview)
    }

    /// Goes back one entry in `webview`'s session history, from any thread.
    pub fn webview_back(&self, webview: WebviewId) -> Result<(), RuntimeError> {
        self.backend.webview_back(webview)
    }

    /// Goes forward one entry in `webview`'s session history, from any thread.
    pub fn webview_forward(&self, webview: WebviewId) -> Result<(), RuntimeError> {
        self.backend.webview_forward(webview)
    }

    /// Sets `webview`'s zoom level, from any thread.
    pub fn set_webview_zoom(&self, webview: WebviewId, zoom: f64) -> Result<(), RuntimeError> {
        self.backend.set_webview_zoom(webview, zoom)
    }

    /// Returns the URL `webview` currently shows.
    pub fn webview_url(&self, webview: WebviewId) -> Result<String, RuntimeError> {
        self.backend.webview_url(webview)
    }

    /// Repacks `webview` inside its GtkBox, from any thread.
    pub fn set_webview_packing(
        &self,
        webview: WebviewId,
        expand: bool,
        height_request: Option<i32>,
    ) -> Result<(), RuntimeError> {
        self.backend
            .set_webview_packing(webview, expand, height_request)
    }

    /// Returns a proxy for sending events to the runtime.
    pub fn event_proxy(&self) -> EventProxy {
        self.backend.event_proxy()
    }
}

impl fmt::Debug for RuntimeHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RuntimeHandle")
    }
}

/// The entry point of a runtime: owns the event loop and runs the app.
pub trait Runtime: Sized {
    /// Creates the runtime, normally without starting its event loop.
    ///
    /// Returns [`RuntimeError::EventLoop`] when the platform event loop
    /// cannot be created on this thread.
    fn new() -> Result<Self, RuntimeError>;
    /// Returns a handle to the runtime.
    fn handle(&self) -> RuntimeHandle;
    /// Runs the event loop, calling `callback` once the runtime is ready.
    /// A callback error aborts before the loop starts, so the runtime is
    /// never entered with nothing to show.
    fn run(
        self,
        callback: impl FnOnce(&RuntimeHandle) -> Result<(), RuntimeError> + 'static,
    ) -> Result<(), RuntimeError>;
}

/// The origin of an absolute `url`: its scheme (lowercased) and authority,
/// with userinfo stripped and default ports dropped.
///
/// The authority is cut at the first `/`, `?` or `#` (and at `\` too for
/// special schemes: `http`, `https`, `ws`, `wss`, `ftp`, `file`, since
/// browsers treat a backslash as a slash there); everything up to the last
/// `@` in it is userinfo; `:80` is dropped for http and `:443` for https.
/// Returns `None` when `url` has no `scheme://authority` part, or the
/// authority has no host.
pub fn origin_of(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    // WHATWG parsers treat `\` as `/` for special schemes, so
    // `http://evil.com\@localhost/` has host `evil.com`, not `localhost`.
    let special = matches!(
        scheme.as_str(),
        "http" | "https" | "ws" | "wss" | "ftp" | "file"
    );
    let authority = if special {
        rest.split(['/', '?', '#', '\\']).next().unwrap_or(rest)
    } else {
        rest.split(['/', '?', '#']).next().unwrap_or(rest)
    };
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let authority = match scheme.as_str() {
        "http" => authority.strip_suffix(":80").unwrap_or(authority),
        "https" => authority.strip_suffix(":443").unwrap_or(authority),
        _ => authority,
    };
    // Checked after the port strip: `http://:80/` has an empty host, and
    // `http://` is not an origin.
    if authority.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{authority}"))
}

/// Whether `uri`'s origin equals one of `allowed`, ignoring case.
pub fn origin_matches(uri: &str, allowed: &[String]) -> bool {
    origin_of(uri).is_some_and(|origin| {
        allowed
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(&origin))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn origin_is_the_scheme_and_authority() {
        assert_eq!(
            origin_of("http://localhost:5173/app?x=1").as_deref(),
            Some("http://localhost:5173")
        );
        // The path, query and fragment are not part of the origin.
        assert_eq!(
            origin_of("http://localhost:5173?a#b").as_deref(),
            Some("http://localhost:5173")
        );
        assert_eq!(
            origin_of("rattlekit://localhost/index.html").as_deref(),
            Some("rattlekit://localhost")
        );
        assert_eq!(origin_of("nonsense"), None);
        assert_eq!(origin_of("file:///etc/passwd"), None);
    }

    #[test]
    fn origin_without_a_host_is_none_even_with_a_default_port() {
        assert_eq!(origin_of("http://:80/"), None);
        assert_eq!(origin_of("https://:443/"), None);
        assert_eq!(origin_of("http://"), None);
    }

    #[test]
    fn origin_ends_the_authority_at_a_backslash_for_special_schemes() {
        // Browsers resolve these to host evil.com.
        assert_eq!(
            origin_of("http://evil.com\\@localhost:5173/").as_deref(),
            Some("http://evil.com")
        );
        // Not special: the backslash is an ordinary host character.
        assert_eq!(
            origin_of("rattlekit://evil.com\\@localhost/").as_deref(),
            Some("rattlekit://localhost")
        );
    }

    #[test]
    fn origin_normalizes_case_userinfo_and_default_ports() {
        assert_eq!(
            origin_of("HTTP://LocalHost:5173/").as_deref(),
            Some("http://LocalHost:5173")
        );
        assert_eq!(
            origin_of("http://user:pw@example.com:80/x").as_deref(),
            Some("http://example.com")
        );
        assert_eq!(
            origin_of("https://user@example.com:443").as_deref(),
            Some("https://example.com")
        );
        // A non-default port stays.
        assert_eq!(
            origin_of("http://example.com:8080/").as_deref(),
            Some("http://example.com:8080")
        );
    }

    #[test]
    fn origin_matches_is_exact_and_case_insensitive() {
        let allowed = vec!["http://localhost:5173".to_string()];
        assert!(origin_matches("http://localhost:5173/", &allowed));
        assert!(origin_matches("HTTP://LocalHost:5173/app", &allowed));
        assert!(!origin_matches("http://localhost:51730/", &allowed));
        assert!(!origin_matches("http://localhost:5173.evil.com/", &allowed));
        assert!(!origin_matches("https://localhost:5173/", &allowed));
        assert!(!origin_matches("nonsense", &allowed));
    }

    #[test]
    fn event_proxy_is_send_sync() {
        assert_send_sync::<EventProxy>();
    }

    #[test]
    fn event_proxy_propagates_the_handler_result() {
        let open = EventProxy::new(|_| Ok(()));
        assert!(open.send(RuntimeEvent::Exit).is_ok());

        let closed = EventProxy::new(|_| Err(RuntimeError::Closed));
        assert!(matches!(
            closed.send(RuntimeEvent::Exit),
            Err(RuntimeError::Closed)
        ));
    }
}
