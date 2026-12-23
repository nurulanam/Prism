//! Application lifecycle and handle.
//!
//! Without the `wry` feature the crate builds for headless use (the backend
//! ABI, config, ACL, IPC types): the window and webview helpers are kept
//! compiled so they stay type-checked, but nothing calls them.
#![cfg_attr(not(feature = "wry"), allow(dead_code))]

use std::collections::HashMap;
use std::sync::Arc;
#[cfg(feature = "wry")]
use std::sync::Mutex;

use rattlekit_config::config::Config;

use rattlekit_runtime::WebviewId;
#[cfg(feature = "wry")]
use rattlekit_runtime::{
    RuntimeError, RuntimeHandle, WebviewAttributes, WindowAction, WindowAttributes, WindowId,
};

use crate::acl::Acl;
#[cfg(feature = "wry")]
use crate::assets;
use crate::assets::AssetResolver;
#[cfg(feature = "wry")]
use crate::builder::{CloseRequestedHook, ExitHook, SetupHook};
use crate::error::Error;
use crate::ipc::{self, CommandHandler, Invoke};
use crate::manager::Manager;

/// Runtime data generated for an app: its configuration and embedded assets.
///
/// Built by `generate_context!` and handed to [`Builder::build`](crate::Builder::build).
pub struct Context {
    config: Config,
    assets: &'static [(&'static str, &'static [u8])],
    capabilities: &'static [(&'static str, &'static str)],
    config_path: Option<std::path::PathBuf>,
}

impl Context {
    pub fn new(
        config: Config,
        assets: &'static [(&'static str, &'static [u8])],
        capabilities: &'static [(&'static str, &'static str)],
    ) -> Self {
        Self {
            config,
            assets,
            capabilities,
            config_path: None,
        }
    }

    /// Parses a `rattlekit.json` document produced by `generate_context!`.
    ///
    /// # Panics
    ///
    /// Panics if `raw` is not a valid `rattlekit.json`, which means the
    /// config was not validated at build time.
    pub fn from_json(
        raw: &str,
        assets: &'static [(&'static str, &'static [u8])],
        capabilities: &'static [(&'static str, &'static str)],
    ) -> Self {
        let config =
            serde_json::from_str(raw).expect("generate_context!: rattlekit.json is not valid");
        let mut context = Self::new(config, assets, capabilities);
        context.config_path = std::env::var_os("RATTLEKIT_CONFIG").map(std::path::PathBuf::from);
        context
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn assets(&self) -> &'static [(&'static str, &'static [u8])] {
        self.assets
    }

    /// Capability file contents embedded at compile time, by name.
    pub fn capabilities(&self) -> &'static [(&'static str, &'static str)] {
        self.capabilities
    }

    /// Where the config was loaded from, when known (`RATTLEKIT_CONFIG`).
    /// Capability files resolve relative to its directory.
    pub fn config_path(&self) -> Option<&std::path::Path> {
        self.config_path.as_deref()
    }
}

/// A built application: configuration, assets, command handler, allowlist
/// and shared state.
pub struct App {
    config: Config,
    invoke_handler: Arc<dyn CommandHandler + Send + Sync>,
    asset_resolver: AssetResolver,
    manager: Arc<Manager>,
    acl: Acl,
    workers: usize,
    #[cfg(feature = "wry")]
    on_setup: Vec<SetupHook>,
    #[cfg(feature = "wry")]
    on_exit: Vec<ExitHook>,
    #[cfg(feature = "wry")]
    on_close_requested: Option<CloseRequestedHook>,
}

impl App {
    pub(crate) fn new(
        context: Context,
        invoke_handler: Box<dyn CommandHandler + Send + Sync>,
        asset_resolver: AssetResolver,
        acl: Acl,
        manager: Manager,
        workers: usize,
    ) -> Self {
        let Context { config, .. } = context;
        let manager = Arc::new(manager);
        // Commands reach the app's state through the `Invoke` they are handed
        // (`#[command]` injects `invoke.manager()`): the manager is attached
        // here, on the app's own handler, so two apps in one process each
        // see their own state.
        let invoke_handler: Arc<dyn CommandHandler + Send + Sync> = {
            let manager = Arc::clone(&manager);
            Arc::new(move |invoke: Invoke| {
                invoke_handler.handle(invoke.with_manager(Arc::clone(&manager)))
            })
        };
        Self {
            config,
            invoke_handler,
            asset_resolver,
            manager,
            acl,
            workers,
            #[cfg(feature = "wry")]
            on_setup: Vec::new(),
            #[cfg(feature = "wry")]
            on_exit: Vec::new(),
            #[cfg(feature = "wry")]
            on_close_requested: None,
        }
    }

    /// Installs the lifecycle hooks, run in registration order.
    #[cfg(feature = "wry")]
    pub(crate) fn with_hooks(
        mut self,
        on_setup: Vec<SetupHook>,
        on_exit: Vec<ExitHook>,
        on_close_requested: Option<CloseRequestedHook>,
    ) -> Self {
        self.on_setup = on_setup;
        self.on_exit = on_exit;
        self.on_close_requested = on_close_requested;
        self
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Shared state for commands, as registered with
    /// [`Builder::manage`](crate::Builder::manage).
    ///
    /// While the app runs, it also holds an [`AppHandle`] (keyed by type), so
    /// a command can resize, retitle, focus or close a window by label with
    /// `manager.state::<AppHandle>()`.
    pub fn manager(&self) -> &Arc<Manager> {
        &self.manager
    }

    /// The resolved allowlist: default-deny, deny wins over allow.
    pub fn acl(&self) -> &Acl {
        &self.acl
    }

    /// The command handler the IPC layer dispatches to.
    pub fn invoke_handler(&self) -> &(dyn CommandHandler + Send + Sync) {
        &*self.invoke_handler
    }

    /// Opens every configured window and runs the event loop until exit.
    pub fn run(self) -> Result<(), Error> {
        #[cfg(feature = "wry")]
        {
            self.run_wry()
        }
        #[cfg(not(feature = "wry"))]
        {
            let _ = self;
            Err(Error::NoRuntime)
        }
    }

    #[cfg(feature = "wry")]
    fn run_wry(self) -> Result<(), Error> {
        use rattlekit_runtime::{
            AssetRequest as RuntimeRequest, CustomProtocol, Runtime as _, WebviewAttributes,
        };
        use rattlekit_runtime_wry::WryRuntime;

        // The manager commands see is attached to every invoke by `App::new`.
        let App {
            config,
            invoke_handler,
            asset_resolver,
            manager,
            acl,
            workers,
            on_setup,
            on_exit,
            on_close_requested,
        } = self;
        // `rattlekit dev` exports the dev server URL; `build.devUrl` is the
        // fallback, and the embedded assets are used when neither is set.
        // A release build ignores both: loading a remote origin there would
        // also make the bridge trust it.
        let configured_dev_url = dev_url_from(
            std::env::var("RATTLEKIT_DEV_URL").ok(),
            config.build.dev_url.clone(),
        );
        let dev_url = dev_url(configured_dev_url.clone(), cfg!(debug_assertions));
        if dev_url.is_none() {
            if let Some(url) = configured_dev_url {
                eprintln!(
                    "rattlekit: ignoring dev server {url:?} in a release build; \
                     embedded assets are used"
                );
            }
        }
        let windows = if config.app.windows.is_empty() {
            vec![config.default_window()]
        } else {
            config.app.windows.clone()
        };
        let _ = APP_IDENTIFIER.set(config.identifier.clone());
        let config = Arc::new(config);
        let resolver = Arc::new(asset_resolver);
        let acl = Arc::new(acl);
        let handler = invoke_handler;

        // Window label -> its webview, filled as the runtime creates them.
        // IPC responses go to the webview of the window that sent the
        // message; events go to every window, or to one by label.
        let webviews: Arc<Mutex<HashMap<String, WebviewId>>> = Arc::new(Mutex::new(HashMap::new()));
        // Window label -> its window, so commands can address a window by
        // label. Kept next to the webview map: both are filled as windows
        // are created.
        let window_ids: Arc<Mutex<HashMap<String, WindowId>>> =
            Arc::new(Mutex::new(HashMap::new()));
        // Window label -> the token its page was initialized with. The bridge
        // must echo it on every invoke, and it is the per-message barrier:
        // the origin check below sees the posting frame's URL on macOS and
        // Windows, but on Linux wry fills the IPC request's URI from the
        // webview's current top-level page, so a subframe's message arrives
        // with the top page's URI. Initialization scripts run in every frame,
        // so the token script is guarded with `window === window.top`: a
        // subframe's bridge has no token, and a message without one is
        // dropped. A same-origin subframe is app content and already trusted.
        // Kept next to the webview map.
        let page_tokens: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));

        let runtime = WryRuntime::new()?
            .with_app_name(config.product_name.clone())
            .track_webviews(Arc::clone(&webviews))
            .track_windows(Arc::clone(&window_ids));
        let window_handle = runtime.handle();
        let wry = runtime.wry_handle();

        let assets_config = Arc::clone(&config);
        let assets_resolver = Arc::clone(&resolver);
        let protocol = CustomProtocol {
            name: "rattlekit".into(),
            handler: Arc::new(move |request: RuntimeRequest| {
                serve(request, &assets_resolver, &assets_config)
            }),
        };

        // The dev server (if any) is the only other origin the bridge
        // trusts: `rattlekit dev` loads the frontend from it.
        let dev_origin: Option<String> = dev_url.as_deref().and_then(rattlekit_runtime::origin_of);
        // The app's own origin always, plus the dev server when configured:
        // navigation is limited to these.
        let mut allowed_origins: Vec<String> = app_origins()
            .iter()
            .map(|origin| (*origin).to_string())
            .collect();
        allowed_origins.extend(dev_origin.iter().cloned());
        // `app.security.openExternal`: http(s) origins a navigation may hand
        // to the OS browser. Empty means external navigation is blocked.
        let external_origins = config.app.security.open_external.clone();

        {
            // Events evaluate in the webview of their target window, and only
            // while that webview still shows a trusted page: a window that
            // navigated elsewhere must not receive them.
            let wry = wry.clone();
            let webviews = Arc::clone(&webviews);
            let event_origins = allowed_origins.clone();
            crate::event::set_emitter(Box::new(move |event: &crate::event::Event| {
                let script = event_script(&event.to_js(), &event_origins);
                let mut map = lock_or_recover(&webviews);
                match event.target() {
                    crate::event::EventTarget::Any => {
                        if delivered(
                            &mut map,
                            |webview| wry.evaluate_script(webview, &script),
                            webview_gone,
                        ) {
                            Ok(())
                        } else {
                            Err(Error::Ipc("no frontend connected".into()))
                        }
                    }
                    crate::event::EventTarget::Window(label) => match targeted(
                        &mut map,
                        label,
                        |webview| wry.evaluate_script(webview, &script),
                        webview_gone,
                    ) {
                        Some(true) => Ok(()),
                        Some(false) => Err(Error::Ipc("frontend disconnected".into())),
                        None => Err(Error::Ipc(format!("unknown window {label:?}"))),
                    },
                }
            }));
        }

        let pool = ipc::WorkerPool::new(workers, {
            let wry = wry.clone();
            let webviews = Arc::clone(&webviews);
            move |window: String, script: String| {
                // Runs on a worker: post the script to the UI thread.
                let mut map = lock_or_recover(&webviews);
                match webview_for(&map, &window) {
                    Some(webview) => {
                        if let Err(error) = wry.evaluate_script(webview, &script) {
                            eprintln!("rattlekit: failed to deliver ipc response: {error}");
                            // Only a webview the runtime no longer knows means
                            // the window closed; a transient failure must not
                            // evict a live window from the map.
                            if webview_gone(&error) {
                                map.remove(&window);
                            }
                        }
                    }
                    None => {
                        eprintln!(
                            "rattlekit: no webview for window {window:?}, ipc response dropped"
                        )
                    }
                }
            }
        });

        // Kept for per-window URLs: the ipc handler below takes ownership.
        let dev_origin_for_url = dev_origin.clone();
        let dev_origin_for_ipc = dev_origin_for_url.clone();
        let page_tokens_for_ipc = Arc::clone(&page_tokens);
        let ipc_handler = {
            let handler: Arc<dyn CommandHandler + Send + Sync> = handler;
            let acl = Arc::clone(&acl);
            // Only `None` if the pool shut down first: log and drop messages
            // instead of panicking.
            let pool = pool.submit_handle();
            if pool.is_none() {
                eprintln!("rattlekit: worker pool already shut down, ipc disabled");
            }
            Box::new(move |message: rattlekit_runtime::IpcMessage| {
                // Only the app's own pages may talk over the bridge; a
                // navigated page keeps the injected IPC object otherwise.
                if !trusted_origin(&message.uri, dev_origin_for_ipc.as_deref()) {
                    eprintln!(
                        "rattlekit: ipc message from foreign origin {:?} dropped",
                        message.uri
                    );
                    return;
                }
                // The page must prove it ran the initialization script for
                // this window: same opaque drop as a foreign origin.
                let expected = lock_or_recover(&page_tokens_for_ipc)
                    .get(&message.window)
                    .cloned();
                let sent = ipc::raw_token(&message.body);
                if !ipc_accepted(&message.body, expected.as_deref(), sent.as_deref()) {
                    eprintln!(
                        "rattlekit: ipc message for window {:?} without its page token dropped",
                        message.window
                    );
                    return;
                }
                if let Some(pool) = &pool {
                    if !pool.dispatch(handler.clone(), acl.clone(), message.window, message.body) {
                        eprintln!("rattlekit: worker pool closed, ipc message dropped");
                    }
                }
            })
        };

        // Every window gets the same bridge, IPC handler and protocol; only
        // its URL and the label the bridge reports differ. The handle keeps
        // it too, so a window opened later gets the same webview.
        let initial_url = webview_url(dev_url.as_deref());
        let page_tokens_for_factory = Arc::clone(&page_tokens);
        let webview_attrs: WebviewFactory =
            Arc::new(move |window: &rattlekit_config::config::WindowConfig| {
                let token = page_token_for(&page_tokens_for_factory, &window.label);
                WebviewAttributes {
                    url: window_url(window.url.as_deref(), dev_origin_for_url.as_deref())
                        .unwrap_or_else(|| initial_url.clone()),
                    initialization_script: vec![
                        window_script(&window.label, &token),
                        assets::BRIDGE_JS.into(),
                    ],
                    ipc_handler: Some(ipc_handler.clone()),
                    custom_protocols: vec![protocol.clone()],
                    allowed_origins: allowed_origins.clone(),
                    external_origins: external_origins.clone(),
                    // Prism 0003: an app-shell webview IS the window's whole
                    // UI. The patch-0001 attribute defaults (hidden, packed
                    // small) exist for content webviews a browser creates and
                    // shows itself; the config window's webview must render
                    // immediately — upstream wry packs every webview
                    // expand+fill and shows it. A shell built with the
                    // defaults never calls browser.init (its page cannot be
                    // seen to do it), leaving a blank window.
                    expand: true,
                    height_request: None,
                    visible: true,
                    ..Default::default()
                }
            });

        // Registered before the loop starts, so a command dispatched from
        // the first page load already finds it.
        manager.add_state(AppHandle {
            handle: window_handle.clone(),
            windows: Arc::clone(&window_ids),
            webviews: Arc::clone(&webviews),
            page_tokens: Arc::clone(&page_tokens),
            webview_factory: Arc::clone(&webview_attrs),
        });
        // Setup hooks see the same handle and state commands get. No window
        // exists yet, so `AppHandle::create_window` from a hook is queued for
        // the loop (the runtime doc for `on_setup` says so).
        if !on_setup.is_empty() {
            let app_handle = manager.state::<AppHandle>();
            for hook in &on_setup {
                hook(&app_handle, &manager);
            }
        }
        // The close hook is installed before the loop starts, so the first
        // close it can see is already gated.
        if let Some(close) = on_close_requested {
            window_handle
                .set_close_hook(Box::new(move |label: &str| close(label)))
                .map_err(Error::from)?;
        }

        // The exit path drains the pool (bounded) and then runs the exit
        // hooks in registration order, each with the app's state.
        let exit_manager = Arc::clone(&manager);
        let on_exit = Box::new(move || {
            for hook in &on_exit {
                hook(&exit_manager);
            }
        });
        let runtime = runtime.run_exit(Box::new(PoolDrain(Some(Arc::new(pool)))), on_exit);

        let webviews_for_run = Arc::clone(&webviews);
        runtime
            .run(move |handle| {
                for window in &windows {
                    let window_id = handle.create_window(
                        WindowAttributes::default()
                            .with_label(window.label.clone())
                            .with_title(window.title.clone())
                            .with_size(window.width, window.height)
                            .with_resizable(window.resizable)
                            .with_min_size(window.min_width, window.min_height),
                    )?;
                    lock_or_recover(&window_ids).insert(window.label.clone(), window_id);
                    let webview_id = handle.create_webview(window_id, webview_attrs(window))?;
                    lock_or_recover(&webviews_for_run).insert(window.label.clone(), webview_id);
                }
                Ok(())
            })
            .map_err(Error::from)
    }
}

/// The worker pool as the runtime's exit path sees it: waits for the queued
/// commands, at most the runtime's drain timeout.
#[cfg(feature = "wry")]
struct PoolDrain(Option<Arc<ipc::WorkerPool>>);

#[cfg(feature = "wry")]
impl rattlekit_runtime::DrainWork for PoolDrain {
    fn drain(&mut self, timeout: std::time::Duration) -> usize {
        let Some(pool) = self.0.take() else {
            return 0;
        };
        if pool.wait_until_quiet(timeout) {
            // Everything finished: dropping the pool stops the idle workers.
            return 0;
        }
        let still_running = pool.running().load(std::sync::atomic::Ordering::SeqCst);
        // Joining a stuck worker would block the exit forever, and the
        // process is about to exit, so the pool is leaked instead.
        // shortcut: leaks the pool on drain timeout, reclaim it if the
        // runtime ever exits without ending the process.
        std::mem::forget(pool);
        still_running
    }
}

/// Builds a window's webview attributes: its URL, the bridge, the IPC handler
/// and the custom protocol. Shared by the configured windows and the ones
/// opened later, so a window created from a hook or command has a webview.
#[cfg(feature = "wry")]
pub type WebviewFactory =
    Arc<dyn Fn(&rattlekit_config::config::WindowConfig) -> WebviewAttributes + Send + Sync>;

/// A handle to the running app's windows, managed for commands.
///
/// Resolves window labels to runtime ids and forwards window operations to
/// the runtime.
#[cfg(feature = "wry")]
pub struct AppHandle {
    handle: RuntimeHandle,
    windows: Arc<Mutex<HashMap<String, WindowId>>>,
    webviews: Arc<Mutex<HashMap<String, WebviewId>>>,
    /// Window label -> the token its page was initialized with.
    page_tokens: Arc<Mutex<HashMap<String, String>>>,
    webview_factory: WebviewFactory,
}

#[cfg(feature = "wry")]
impl AppHandle {
    /// A handle over the runtime and its maps. The app builds one for
    /// commands; tests build one to check window creation.
    pub fn new(
        handle: RuntimeHandle,
        windows: Arc<Mutex<HashMap<String, WindowId>>>,
        webviews: Arc<Mutex<HashMap<String, WebviewId>>>,
        page_tokens: Arc<Mutex<HashMap<String, String>>>,
        webview_factory: WebviewFactory,
    ) -> Self {
        Self {
            handle,
            windows,
            webviews,
            page_tokens,
            webview_factory,
        }
    }

    /// Creates the window `config` describes, with its webview, and returns
    /// the window id.
    ///
    /// The runtime creates both on its loop thread, so this returns once
    /// they are queued or created. Call it from the runtime's thread (a
    /// command or the `run` callback): it blocks waiting for the loop
    /// otherwise.
    pub fn create_window(
        &self,
        config: &rattlekit_config::config::WindowConfig,
    ) -> Result<WindowId, Error> {
        // The one label: the factory keys the page token and the bridge's
        // window name off it, so the maps must too.
        let label = &config.label;
        if lock_or_recover(&self.windows).contains_key(label) {
            return Err(Error::Runtime(format!("window {label:?} already exists")));
        }
        let id = self.handle.create_window(
            WindowAttributes::default()
                .with_label(label)
                .with_title(config.title.clone())
                .with_size(config.width, config.height)
                .with_resizable(config.resizable)
                .with_min_size(config.min_width, config.min_height),
        )?;
        {
            // Checked again under the lock: the check above may have raced
            // another create for the same label, and the loser must not
            // overwrite the winner's entry. Its window is closed instead, so
            // the lock is not held across the runtime call.
            let mut windows = lock_or_recover(&self.windows);
            if windows.contains_key(label) {
                drop(windows);
                let _ = self.handle.close_window(id);
                return Err(Error::Runtime(format!("window {label:?} already exists")));
            }
            windows.insert(label.to_string(), id);
        }
        // A window without a webview has no bridge, no IPC and no protocol:
        // create both, as the configured windows do.
        let attrs = (self.webview_factory)(config);
        match self.handle.create_webview(id, attrs) {
            Ok(webview) => {
                lock_or_recover(&self.webviews).insert(label.to_string(), webview);
                Ok(id)
            }
            Err(error) => {
                // Do not leave a bare native window behind, and drop only
                // this window's entries: a concurrent create may have
                // replaced the label already.
                let _ = self.handle.close_window(id);
                let mut windows = lock_or_recover(&self.windows);
                if windows.get(label) == Some(&id) {
                    windows.remove(label);
                    // The token lives exactly as long as the window entry:
                    // no page ever saw this one.
                    lock_or_recover(&self.page_tokens).remove(label);
                }
                Err(Error::from(error))
            }
        }
    }

    /// The window id of `label`, or an error naming the unknown label.
    fn window(&self, label: &str) -> Result<WindowId, Error> {
        resolve_window(&lock_or_recover(&self.windows), label)
    }

    /// Changes the title of the window `label`.
    pub fn set_title(&self, label: &str, title: &str) -> Result<(), Error> {
        self.handle
            .set_window_title(self.window(label)?, title)
            .map_err(Error::from)
    }

    /// Gives the window `label` focus.
    pub fn focus(&self, label: &str) -> Result<(), Error> {
        self.handle.focus_window(self.window(label)?);
        Ok(())
    }

    /// Applies one [`WindowAction`] to the window `label`: size, position,
    /// visibility, zoom state or fullscreen.
    pub fn window_action(&self, label: &str, action: WindowAction) -> Result<(), Error> {
        self.handle
            .window_action(self.window(label)?, action)
            .map_err(Error::from)
    }

    /// Sets the inner (content) size of the window `label`, in logical pixels.
    pub fn set_size(&self, label: &str, width: u32, height: u32) -> Result<(), Error> {
        self.window_action(label, WindowAction::SetSize { width, height })
    }

    /// Sets (or clears, with `None`) the minimum inner size of `label`.
    pub fn set_min_size(
        &self,
        label: &str,
        width: Option<u32>,
        height: Option<u32>,
    ) -> Result<(), Error> {
        self.window_action(label, WindowAction::SetMinSize { width, height })
    }

    /// Sets (or clears, with `None`) the maximum inner size of `label`.
    pub fn set_max_size(
        &self,
        label: &str,
        width: Option<u32>,
        height: Option<u32>,
    ) -> Result<(), Error> {
        self.window_action(label, WindowAction::SetMaxSize { width, height })
    }

    /// Moves the window `label` to `(x, y)`, the outer corner, logical pixels.
    pub fn set_position(&self, label: &str, x: i32, y: i32) -> Result<(), Error> {
        self.window_action(label, WindowAction::SetPosition { x, y })
    }

    /// Centers the window `label` on its monitor.
    pub fn center(&self, label: &str) -> Result<(), Error> {
        self.window_action(label, WindowAction::Center)
    }

    /// Shows (or hides) the window `label`.
    pub fn set_visible(&self, label: &str, visible: bool) -> Result<(), Error> {
        self.window_action(
            label,
            if visible {
                WindowAction::Show
            } else {
                WindowAction::Hide
            },
        )
    }

    /// Minimizes the window `label`, or restores it when `minimized` is false.
    pub fn set_minimized(&self, label: &str, minimized: bool) -> Result<(), Error> {
        self.window_action(
            label,
            if minimized {
                WindowAction::Minimize
            } else {
                WindowAction::Unminimize
            },
        )
    }

    /// Maximizes the window `label`, or restores it when `maximized` is false.
    pub fn set_maximized(&self, label: &str, maximized: bool) -> Result<(), Error> {
        self.window_action(
            label,
            if maximized {
                WindowAction::Maximize
            } else {
                WindowAction::Unmaximize
            },
        )
    }

    /// Enters or leaves borderless fullscreen for the window `label`.
    pub fn set_fullscreen(&self, label: &str, fullscreen: bool) -> Result<(), Error> {
        self.window_action(label, WindowAction::SetFullscreen(fullscreen))
    }

    /// Opens or closes the web inspector of the window `label`'s webview.
    ///
    /// Debug builds only (it is a no-op API in release: the runtime reports
    /// an error there), matching wry's own `devtools` gating.
    pub fn set_devtools(&self, label: &str, open: bool) -> Result<(), Error> {
        let webview = *lock_or_recover(&self.webviews)
            .get(label)
            .ok_or_else(|| Error::Runtime(format!("unknown window {label:?}")))?;
        self.handle.set_devtools(webview, open).map_err(Error::from)
    }

    /// The app's data directory, from the config identifier, created if
    /// missing: `~/Library/Application Support/<id>` on macOS,
    /// `$XDG_DATA_HOME/<id>` (or `~/.local/share/<id>`) on Linux, and
    /// `%APPDATA%/<id>` on Windows.
    pub fn app_data_dir(&self) -> Result<std::path::PathBuf, Error> {
        let identifier = identifier()
            .ok_or_else(|| Error::Runtime("no app config available for app_data_dir".into()))?;
        let dir = data_dir(&identifier)
            .ok_or_else(|| Error::Runtime("no home or data directory in the environment".into()))?;
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    // ---- Prism patch 0002: browser content webviews ------------------------

    /// Creates a webview inside the window `window_label` with app-supplied
    /// attributes — a browser tab, a lock screen overlay. Unlike the
    /// configured windows' webviews it has no IPC bridge and no page token
    /// unless `attrs` supplies handlers: the app owns whatever
    /// authentication its own pages need.
    pub fn create_content_webview(
        &self,
        window_label: &str,
        attrs: WebviewAttributes,
    ) -> Result<WebviewId, Error> {
        let window_id = *lock_or_recover(&self.windows)
            .get(window_label)
            .ok_or_else(|| Error::Runtime(format!("unknown window {window_label:?}")))?;
        Ok(self.handle.create_webview(window_id, attrs)?)
    }

    /// Prism patch 0002: the webview created for the window `label` (the
    /// chrome in a browser app), if the window exists.
    pub fn webview_for_window(&self, label: &str) -> Option<WebviewId> {
        Some(*lock_or_recover(&self.webviews).get(label)?)
    }

    /// Prism patch 0002: evaluates `js` in a content webview. The prism://
    /// page bridge uses it to resolve invoke promises and to ask for the
    /// page title after a load finishes.
    pub fn evaluate_script(&self, webview: WebviewId, js: &str) -> Result<(), Error> {
        self.handle.evaluate_script(webview, js)?;
        Ok(())
    }

    /// Shows or hides `webview` without closing it: its session, history and
    /// scroll position survive. This is tab switching and the lock screen.
    pub fn set_webview_visible(&self, webview: WebviewId, visible: bool) -> Result<(), Error> {
        self.handle.set_webview_visible(webview, visible)?;
        Ok(())
    }

    /// Loads `url` in `webview`, keeping its session history.
    pub fn navigate_webview(&self, webview: WebviewId, url: &str) -> Result<(), Error> {
        self.handle.navigate_webview(webview, url)?;
        Ok(())
    }

    /// Closes `webview` and drops its session.
    pub fn close_content_webview(&self, webview: WebviewId) -> Result<(), Error> {
        self.handle.close_webview(webview)?;
        Ok(())
    }

    /// Goes back one entry in `webview`'s session history (Linux).
    pub fn webview_back(&self, webview: WebviewId) -> Result<(), Error> {
        self.handle.webview_back(webview)?;
        Ok(())
    }

    /// Goes forward one entry in `webview`'s session history (Linux).
    pub fn webview_forward(&self, webview: WebviewId) -> Result<(), Error> {
        self.handle.webview_forward(webview)?;
        Ok(())
    }

    /// Sets `webview`'s zoom level, `1.0` = default (Linux).
    pub fn set_webview_zoom(&self, webview: WebviewId, zoom: f64) -> Result<(), Error> {
        self.handle.set_webview_zoom(webview, zoom)?;
        Ok(())
    }

    /// Returns the URL `webview` currently shows.
    pub fn webview_url(&self, webview: WebviewId) -> Result<String, Error> {
        Ok(self.handle.webview_url(webview)?)
    }

    /// Repacks `webview` in its GtkBox (Linux): `expand` fills leftover
    /// space, `height_request` pins a fixed height.
    pub fn set_webview_packing(
        &self,
        webview: WebviewId,
        expand: bool,
        height_request: Option<i32>,
    ) -> Result<(), Error> {
        self.handle
            .set_webview_packing(webview, expand, height_request)?;
        Ok(())
    }

    /// Closes the window `label`, ending the app when it was the last one.
    pub fn close(&self, label: &str) -> Result<(), Error> {
        // Forgot before the close, under one lock, so a concurrent
        // `create_window` cannot reinsert the label and then lose it when
        // the runtime prunes the closed window: its entries are already
        // gone here, and the runtime's prune-by-label finds nothing new.
        let id = lock_or_recover(&self.windows)
            .remove(label)
            .ok_or_else(|| Error::Runtime(format!("unknown window {label:?}")))?;
        // The webview and its token die with the window.
        lock_or_recover(&self.webviews).remove(label);
        lock_or_recover(&self.page_tokens).remove(label);
        match self.handle.close_window(id) {
            // The runtime already dropped it (a concurrent close): done.
            Err(RuntimeError::Window(_)) => Ok(()),
            result => result.map_err(Error::from),
        }
    }
}

/// A lock's guard, ignoring poisoning: a panic while holding it leaves the
/// guarded map consistent, so recovering beats panicking the whole app.
#[cfg(feature = "wry")]
fn lock_or_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The config identifier of the app being run, set once by [`App::run_wry`]:
/// the data directory is keyed off it.
#[cfg(feature = "wry")]
static APP_IDENTIFIER: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The identifier of the running app's config, when one was set.
#[cfg(feature = "wry")]
fn identifier() -> Option<String> {
    APP_IDENTIFIER.get().cloned()
}

/// The platform data directory of the app `identifier` names.
///
/// Linux honors `XDG_DATA_HOME` (falling back to `~/.local/share`), macOS uses
/// `~/Library/Application Support`, Windows `%APPDATA%`. `None` when the
/// platform variable and home directory are both missing.
fn data_dir(identifier: &str) -> Option<std::path::PathBuf> {
    data_dir_from(
        identifier,
        std::env::var_os("XDG_DATA_HOME"),
        std::env::var_os("HOME"),
        std::env::var_os("APPDATA"),
    )
}

/// [`data_dir`] over explicit environment values, so the platform layouts are
/// testable on any host.
fn data_dir_from(
    identifier: &str,
    xdg_data_home: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
    appdata: Option<std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    let base = if cfg!(target_os = "macos") {
        home.map(|home| {
            std::path::Path::new(&home)
                .join("Library")
                .join("Application Support")
        })
    } else if cfg!(target_os = "windows") {
        appdata.map(std::path::PathBuf::from)
    } else {
        xdg_data_home
            .map(std::path::PathBuf::from)
            .or_else(|| home.map(|home| std::path::Path::new(&home).join(".local").join("share")))
    };
    Some(base?.join(identifier))
}

/// The window id of `label` in `windows`, or an error naming the label.
#[cfg(feature = "wry")]
fn resolve_window(windows: &HashMap<String, WindowId>, label: &str) -> Result<WindowId, Error> {
    windows
        .get(label)
        .copied()
        .ok_or_else(|| Error::Runtime(format!("unknown window {label:?}")))
}

/// Whether a delivery error means the webview no longer exists. The wry
/// runtime reports a missing webview as `RuntimeError::UnknownWebview`; any
/// other error (a script error, GTK failure) is transient for the map.
fn webview_gone(error: &rattlekit_runtime::RuntimeError) -> bool {
    matches!(error, rattlekit_runtime::RuntimeError::UnknownWebview(_))
}

/// Delivers to every registered webview, dropping only the ones the runtime
/// no longer has (their window closed), and reports whether any was reached.
fn delivered<E>(
    map: &mut HashMap<String, WebviewId>,
    mut send: impl FnMut(WebviewId) -> Result<(), E>,
    gone: impl Fn(&E) -> bool,
) -> bool {
    let mut any = false;
    map.retain(|_, webview| match send(*webview) {
        Ok(()) => {
            any = true;
            true
        }
        Err(error) => !gone(&error),
    });
    any
}

/// Delivers to one window's webview, dropping it only when the runtime no
/// longer has it. `None` when the label is not registered; `Some(false)` when
/// its webview is gone or the send failed transiently.
fn targeted<E>(
    map: &mut HashMap<String, WebviewId>,
    label: &str,
    send: impl FnOnce(WebviewId) -> Result<(), E>,
    gone: impl Fn(&E) -> bool,
) -> Option<bool> {
    let webview = *map.get(label)?;
    match send(webview) {
        Ok(()) => Some(true),
        Err(error) => {
            if gone(&error) {
                map.remove(label);
            }
            Some(false)
        }
    }
}

/// The dev server URL: the runtime env `rattlekit dev` sets wins over
/// `build.devUrl`; an empty value counts as unset. Only a debug build uses
/// it (`debug`): a release binary never loads (or trusts) a dev origin.
fn dev_url_from(env: Option<String>, config: Option<String>) -> Option<String> {
    // An empty env value is unset, so it falls back to the config.
    let unset_if_empty = |url: Option<String>| url.filter(|url| !url.is_empty());
    unset_if_empty(env).or_else(|| unset_if_empty(config))
}

/// The dev server URL to actually load: [`dev_url_from`], gated on `debug`.
fn dev_url(configured: Option<String>, debug: bool) -> Option<String> {
    configured.filter(|_| debug)
}

/// The initial webview URL: the dev server when one is configured, else
/// the embedded assets served over `rattlekit://`.
fn webview_url(dev_url: Option<&str>) -> String {
    dev_url
        .filter(|url| !url.is_empty())
        .map_or_else(|| "rattlekit://localhost/".to_string(), str::to_owned)
}

/// Whether `url` is absolute (`scheme://…`), as opposed to a page path
/// relative to the asset root.
fn is_absolute_url(url: &str) -> bool {
    url.split_once("://")
        .is_some_and(|(scheme, _)| !scheme.is_empty() && !scheme.contains('/'))
}

/// Checks a `WindowConfig::url`: an absolute URL needs an authority, and a
/// relative path must stay inside the asset root (no `..`, empty or drive
/// segments, and no leading slash, `\` or NUL). The asset handler rejects
/// these at request time (`assets::sanitize_path`); a window URL is fixed, so
/// it is rejected up front instead.
pub(crate) fn validate_window_url(url: &str) -> Result<(), String> {
    if is_absolute_url(url) {
        return if rattlekit_runtime::origin_of(url).is_some() {
            Ok(())
        } else {
            Err("absolute url has no origin".into())
        };
    }
    let path = url.split(['?', '#']).next().unwrap_or(url);
    // Decode first: the asset server does, so `a/%2e%2e/b.html` must be
    // refused here rather than 404 into a blank window at request time.
    let Ok(decoded) = percent_encoding::percent_decode_str(path).decode_utf8() else {
        return Err("url is not valid UTF-8 percent-encoded".into());
    };
    let path = decoded.as_ref();
    if path.contains(['\\', '\0']) {
        return Err("url must not contain a backslash or NUL".into());
    }
    if path.starts_with('/') {
        return Err("relative url must not start with '/'".into());
    }
    if path.trim_end_matches('/').contains("//") {
        return Err("relative url must not contain an empty segment".into());
    }
    if let Some(segment) = path
        .split('/')
        .find(|segment| *segment == ".." || segment.contains(':'))
    {
        return Err(format!("segment {segment:?} escapes the asset root"));
    }
    Ok(())
}

/// The URL one window loads, when its `WindowConfig` sets one: a page path
/// resolves against the dev server when one is active for this build (the
/// page is served from there), else against the app's asset root; an absolute
/// URL is loaded as is, but only on an origin the app navigates to (its own
/// or the dev server). Anything else is refused and the caller keeps the app
/// URL.
fn window_url(url: Option<&str>, dev_origin: Option<&str>) -> Option<String> {
    let url = url.filter(|url| !url.is_empty())?;
    if is_absolute_url(url) {
        if trusted_origin(url, dev_origin) {
            return Some(url.to_string());
        }
        eprintln!("rattlekit: ignoring window url {url:?}: origin not allowed");
        return None;
    }
    let path = url.trim_start_matches("./");
    // The dev server serves the whole frontend in development, so a relative
    // page is one of its routes. Without one (release, or no devUrl), the
    // page is an embedded asset. Always the rattlekit:// form without a dev
    // origin: on Windows wry rewrites exactly that prefix to
    // http://rattlekit.localhost before the protocol handler sees it, and an
    // http:// URL written here would bypass the handler.
    let base = dev_origin.unwrap_or(APP_ORIGIN);
    Some(format!("{}/{path}", base.trim_end_matches('/')))
}

/// The app's own origin, in the scheme the custom protocol is registered
/// under. `app_origins` also lists Windows' rewritten http form, which is
/// what the webview reports after the rewrite.
const APP_ORIGIN: &str = "rattlekit://localhost";

/// A fresh page token: 16 random bytes as hex. The bridge echoes it on every
/// invoke, which a foreign frame that never ran the initialization script
/// cannot know.
#[cfg(feature = "wry")]
fn page_token() -> String {
    // The OS RNG, not a fast PRNG: the token is a security boundary, so it
    // must be unpredictable, not merely unique.
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the OS random source is available");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The token of `label`'s page, creating it on first use: one token per
/// window, not per webview, so a webview recreated for a label keeps the
/// token its page already has. `close` removes it, so a new window under a
/// reused label gets a fresh one.
#[cfg(feature = "wry")]
fn page_token_for(tokens: &Mutex<HashMap<String, String>>, label: &str) -> String {
    lock_or_recover(tokens)
        .entry(label.to_string())
        .or_insert_with(page_token)
        .clone()
}

/// Whether the IPC handler takes a raw message: an oversized one always, so
/// the pool can answer it with an error reply (`raw_token` refuses to scan
/// it, so a token check first would drop it silently), and the rest only with
/// a matching page token.
fn ipc_accepted(body: &str, expected: Option<&str>, sent: Option<&str>) -> bool {
    body.len() > ipc::MAX_MESSAGE_BYTES || token_matches(expected, sent)
}

/// Whether a message's `sent` token is the `expected` one for its page. Both
/// must be present and equal: a missing token never matches, and a page
/// without a token accepts nothing.
fn token_matches(expected: Option<&str>, sent: Option<&str>) -> bool {
    let (Some(expected), Some(sent)) = (expected, sent) else {
        return false;
    };
    // The token is a secret: compare every byte, whatever the length or the
    // first mismatch, so timing leaks neither.
    let (expected, sent) = (expected.as_bytes(), sent.as_bytes());
    let diff = expected
        .iter()
        .zip(sent)
        .fold(0u8, |diff, (a, b)| diff | (a ^ b));
    (expected.len() == sent.len()) & (diff == 0)
}

/// The initialization script that tells the bridge which window it runs in
/// and the token to send with every invoke. Both are JSON string literals, so
/// a quote in either cannot break out of the script.
///
/// Guarded to the top frame: initialization scripts run in subframes too, and
/// a frame the app did not author (a cross-origin embed) must not see the
/// token. A subframe therefore never gets one, and its messages are dropped.
fn window_script(label: &str, token: &str) -> String {
    format!(
        "if (window === window.top) {{\n\
         window.__RATTLEKIT_WINDOW__ = {{ label: {} }};\n\
         window.__RATTLEKIT_TOKEN__ = {};\n\
         }}",
        ipc::js_str(label),
        ipc::js_str(token)
    )
}

/// The event script, limited to pages on `origins`: it runs in whatever page
/// the webview currently shows, and a page that navigated off the trusted
/// origins must not receive the event. `location.origin` is unforgeable, so
/// page script cannot redirect the check.
fn event_script(script: &str, origins: &[String]) -> String {
    let allowed = origins
        .iter()
        .map(|origin| {
            format!(
                "location.origin.toLowerCase() === {}",
                ipc::js_str(&origin.to_ascii_lowercase())
            )
        })
        .collect::<Vec<_>>()
        .join(" || ");
    format!("if ({allowed}) {{ {script} }}")
}

/// The origins the embedded app is served from. wry serves a custom
/// protocol as `http://<scheme>.localhost` on Windows and as
/// `<scheme>://localhost` elsewhere, so this is the one place that knows
/// the platform's app origin.
fn app_origins() -> &'static [&'static str] {
    if cfg!(windows) {
        &["http://rattlekit.localhost"]
    } else {
        &["rattlekit://localhost"]
    }
}

/// Whether `uri` may talk over the bridge: one of the app's own origins
/// exactly (any case), or the dev server origin when one is configured. The
/// origins are compared whole: a bare `rattlekit:` prefix is not trusted.
///
/// What `uri` is depends on the platform: the posting frame's URL on macOS
/// and Windows, the webview's current top-level page on Linux (wry builds the
/// IPC request from `webview.uri()` there). So on Linux this bounds the page
/// the webview shows, not the frame that posted, and the page token is the
/// per-message check; on the other two it is per-frame. Hiding the token from
/// a same-origin frame would mean merging it into the bridge script instead
/// of a global, which is not a small change.
fn trusted_origin(uri: &str, dev_origin: Option<&str>) -> bool {
    let origin = rattlekit_runtime::origin_of(uri);
    let matches = |allowed: &str| {
        origin
            .as_deref()
            .is_some_and(|origin| origin.eq_ignore_ascii_case(allowed))
    };
    app_origins().iter().any(|origin| matches(origin)) || dev_origin.is_some_and(matches)
}

/// The webview of `window`, if that window is open.
fn webview_for(map: &HashMap<String, WebviewId>, window: &str) -> Option<WebviewId> {
    map.get(window).copied()
}

/// Serve one `rattlekit://` request through the asset resolver.
#[cfg(feature = "wry")]
fn serve(
    request: rattlekit_runtime::AssetRequest,
    resolver: &AssetResolver,
    config: &Config,
) -> rattlekit_runtime::AssetResponse {
    let rest = request
        .uri
        .split_once("://")
        .map_or(request.uri.as_str(), |(_, rest)| rest);
    let (host, path) = rest
        .split_once('/')
        .map_or((rest, "/"), |(host, path)| (host, path));
    let local = assets::AssetRequest::new(request.method, host, format!("/{path}"));
    let response = assets::handle(&local, resolver, config);
    rattlekit_runtime::AssetResponse {
        status: response.status,
        headers: response.headers,
        body: response.body,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn an_oversized_message_reaches_the_pool_whatever_its_token() {
        // `raw_token` refuses to scan an oversized body, so it yields no
        // token: the message must still be accepted, or the pool never
        // answers it with the oversized error reply.
        let raw = format!(
            r#"{{"id":1,"command":"c","payload":"{}"}}"#,
            "x".repeat(ipc::MAX_MESSAGE_BYTES)
        );
        assert!(raw.len() > ipc::MAX_MESSAGE_BYTES);
        assert_eq!(ipc::raw_token(&raw), None);
        assert!(ipc_accepted(&raw, Some("ab"), None));

        // A small message still needs the matching token.
        let small = r#"{"id":1,"command":"c","payload":null}"#;
        assert!(ipc_accepted(small, Some("ab"), Some("ab")));
        assert!(!ipc_accepted(small, Some("ab"), None));
        assert!(!ipc_accepted(small, Some("ab"), Some("cd")));
        assert!(!ipc_accepted(small, None, Some("ab")));
    }

    #[test]
    fn delivery_prunes_closed_webviews() {
        let mut map = HashMap::new();
        map.insert("main".to_string(), WebviewId(0));
        map.insert("closed".to_string(), WebviewId(1));

        // The runtime no longer knows webview 1: it is pruned, and 0 still
        // counts as delivered.
        let mut seen = Vec::new();
        let ok = delivered(
            &mut map,
            |webview| {
                seen.push(webview);
                if webview == WebviewId(1) {
                    Err(rattlekit_runtime::RuntimeError::UnknownWebview(webview))
                } else {
                    Ok(())
                }
            },
            webview_gone,
        );
        assert!(ok);
        assert_eq!(seen.len(), 2);
        assert_eq!(map.get("main"), Some(&WebviewId(0)));
        assert!(!map.contains_key("closed"));

        // A transient failure keeps the window; only a gone webview is pruned.
        let mut map = HashMap::new();
        map.insert("main".to_string(), WebviewId(0));
        let ok = delivered(
            &mut map,
            |_| {
                Err::<(), _>(rattlekit_runtime::RuntimeError::Webview(
                    "script error".into(),
                ))
            },
            webview_gone,
        );
        assert!(!ok);
        assert_eq!(map.get("main"), Some(&WebviewId(0)));

        // Nothing left to deliver to.
        let mut empty = HashMap::new();
        assert!(!delivered(&mut empty, |_| Ok::<(), ()>(()), |_: &()| false));
    }

    #[test]
    fn targeting_delivers_to_one_window() {
        let mut map = HashMap::new();
        map.insert("main".to_string(), WebviewId(0));
        map.insert("settings".to_string(), WebviewId(1));

        // Only the addressed window is reached.
        let mut seen = Vec::new();
        let ok = targeted(
            &mut map,
            "settings",
            |webview| {
                seen.push(webview);
                Ok::<(), &str>(())
            },
            |_| false,
        );
        assert_eq!(ok, Some(true));
        assert_eq!(seen, vec![WebviewId(1)]);

        // An unknown label never sends.
        let mut sent = false;
        let ok = targeted(
            &mut map,
            "closed",
            |_| {
                sent = true;
                Ok::<(), &str>(())
            },
            |_| false,
        );
        assert_eq!(ok, None);
        assert!(!sent);

        // A gone webview is pruned; a transient failure keeps the window.
        let ok = targeted(
            &mut map,
            "main",
            |webview| Err::<(), _>(rattlekit_runtime::RuntimeError::UnknownWebview(webview)),
            webview_gone,
        );
        assert_eq!(ok, Some(false));
        assert!(!map.contains_key("main"));
        let ok = targeted(
            &mut map,
            "settings",
            |_| {
                Err::<(), _>(rattlekit_runtime::RuntimeError::Webview(
                    "script error".into(),
                ))
            },
            webview_gone,
        );
        assert_eq!(ok, Some(false));
        assert!(map.contains_key("settings"));
    }

    #[cfg(feature = "wry")]
    struct NoopBackend;

    #[cfg(feature = "wry")]
    impl rattlekit_runtime::RuntimeBackend for NoopBackend {
        fn set_webview_visible(
            &self,
            _webview: WebviewId,
            _visible: bool,
        ) -> Result<(), RuntimeError> {
            Ok(())
        }
        fn navigate_webview(&self, _webview: WebviewId, _url: &str) -> Result<(), RuntimeError> {
            Ok(())
        }
        fn close_webview(&self, _webview: WebviewId) -> Result<(), RuntimeError> {
            Ok(())
        }
        fn webview_back(&self, _webview: WebviewId) -> Result<(), RuntimeError> {
            Ok(())
        }
        fn webview_forward(&self, _webview: WebviewId) -> Result<(), RuntimeError> {
            Ok(())
        }
        fn set_webview_zoom(&self, _webview: WebviewId, _zoom: f64) -> Result<(), RuntimeError> {
            Ok(())
        }
        fn webview_url(&self, _webview: WebviewId) -> Result<String, RuntimeError> {
            Err(RuntimeError::UnknownWebview(WebviewId(0)))
        }
        fn set_webview_packing(
            &self,
            _webview: WebviewId,
            _expand: bool,
            _height_request: Option<i32>,
        ) -> Result<(), RuntimeError> {
            Ok(())
        }

        fn create_window(
            &self,
            _attrs: rattlekit_runtime::WindowAttributes,
        ) -> Result<WindowId, rattlekit_runtime::RuntimeError> {
            Ok(WindowId(0))
        }
        fn create_webview(
            &self,
            _window: WindowId,
            _attrs: rattlekit_runtime::WebviewAttributes,
        ) -> Result<WebviewId, rattlekit_runtime::RuntimeError> {
            Ok(WebviewId(0))
        }
        fn set_window_title(
            &self,
            _window: WindowId,
            _title: &str,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn window_action(
            &self,
            _window: WindowId,
            _action: rattlekit_runtime::WindowAction,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn set_devtools(
            &self,
            _webview: WebviewId,
            _open: bool,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn set_close_hook(
            &self,
            _hook: rattlekit_runtime::CloseHook,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn focus_window(&self, _window: WindowId) {}
        fn close_window(&self, _window: WindowId) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn run_on_main_thread(
            &self,
            _f: Box<dyn FnOnce() + Send>,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn evaluate_script(
            &self,
            _webview: WebviewId,
            _js: &str,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn event_proxy(&self) -> rattlekit_runtime::EventProxy {
            rattlekit_runtime::EventProxy::new(|_| Ok(()))
        }
    }

    #[cfg(feature = "wry")]
    fn test_factory(page_tokens: Arc<Mutex<HashMap<String, String>>>) -> WebviewFactory {
        use rattlekit_runtime::{AssetRequest, AssetResponse, CustomProtocol};
        Arc::new(
            move |window: &rattlekit_config::config::WindowConfig| WebviewAttributes {
                url: "rattlekit://localhost/".into(),
                initialization_script: vec![
                    window_script(&window.label, &page_token_for(&page_tokens, &window.label)),
                    assets::BRIDGE_JS.into(),
                ],
                ipc_handler: Some(Box::new(|_: rattlekit_runtime::IpcMessage| {})),
                custom_protocols: vec![CustomProtocol {
                    name: "rattlekit".into(),
                    handler: Arc::new(|_: AssetRequest| AssetResponse {
                        status: 404,
                        headers: Vec::new(),
                        body: std::borrow::Cow::Borrowed(&[]),
                    }),
                }],
                allowed_origins: Vec::new(),
                external_origins: Vec::new(),
                ..Default::default()
            },
        )
    }

    #[cfg(feature = "wry")]
    fn app_handle(windows: HashMap<String, WindowId>) -> AppHandle {
        let page_tokens = Arc::new(Mutex::new(HashMap::new()));
        AppHandle {
            handle: RuntimeHandle::new(Arc::new(NoopBackend)),
            windows: Arc::new(Mutex::new(windows)),
            webviews: Arc::new(Mutex::new(HashMap::new())),
            webview_factory: test_factory(Arc::clone(&page_tokens)),
            page_tokens,
        }
    }

    #[test]
    #[cfg(feature = "wry")]
    fn a_created_window_gets_its_webview() {
        use rattlekit_config::config::WindowConfig;
        let handle = app_handle(HashMap::new());
        let window = WindowConfig {
            label: "settings".into(),
            ..WindowConfig::default()
        };
        handle.create_window(&window).expect("create");
        // Both maps describe the window, so the bridge and IPC reach it.
        assert!(handle
            .windows
            .lock()
            .expect("windows")
            .contains_key("settings"));
        assert!(handle
            .webviews
            .lock()
            .expect("webviews")
            .contains_key("settings"));
        // One label per window: a second create is refused, and nothing is
        // created for it.
        assert!(handle.create_window(&window).is_err());
        // The factory yields the attributes a webview needs: the bridge
        // script and the custom protocol.
        let attrs = (handle.webview_factory)(&window);
        assert!(attrs
            .initialization_script
            .iter()
            .any(|script| script.contains("__RATTLEKIT_WINDOW__")));
        assert_eq!(attrs.custom_protocols.len(), 1);
        assert_eq!(attrs.custom_protocols[0].name, "rattlekit");
    }

    /// A backend whose window creation holds until both racers are inside it,
    /// so the label check and the insert interleave the worst way.
    #[cfg(feature = "wry")]
    struct BarrierBackend {
        entered: std::sync::Barrier,
        next: std::sync::atomic::AtomicU32,
        closed: Mutex<Vec<WindowId>>,
    }

    #[cfg(feature = "wry")]
    impl rattlekit_runtime::RuntimeBackend for BarrierBackend {
        fn create_window(
            &self,
            _attrs: rattlekit_runtime::WindowAttributes,
        ) -> Result<WindowId, rattlekit_runtime::RuntimeError> {
            let id = WindowId(self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst));
            // Both creates pass AppHandle's label check before either inserts.
            self.entered.wait();
            Ok(id)
        }
        fn create_webview(
            &self,
            _window: WindowId,
            _attrs: rattlekit_runtime::WebviewAttributes,
        ) -> Result<WebviewId, rattlekit_runtime::RuntimeError> {
            Ok(WebviewId(0))
        }
        fn set_window_title(
            &self,
            _window: WindowId,
            _title: &str,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn window_action(
            &self,
            _window: WindowId,
            _action: rattlekit_runtime::WindowAction,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn set_devtools(
            &self,
            _webview: WebviewId,
            _open: bool,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn set_close_hook(
            &self,
            _hook: rattlekit_runtime::CloseHook,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn focus_window(&self, _window: WindowId) {}
        fn close_window(&self, window: WindowId) -> Result<(), rattlekit_runtime::RuntimeError> {
            self.closed.lock().expect("closed").push(window);
            Ok(())
        }
        fn run_on_main_thread(
            &self,
            _f: Box<dyn FnOnce() + Send>,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn evaluate_script(
            &self,
            _webview: WebviewId,
            _js: &str,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn event_proxy(&self) -> rattlekit_runtime::EventProxy {
            rattlekit_runtime::EventProxy::new(|_| Ok(()))
        }
    }

    #[test]
    #[cfg(feature = "wry")]
    fn concurrent_creates_for_one_label_have_one_winner() {
        use rattlekit_config::config::WindowConfig;
        let backend = Arc::new(BarrierBackend {
            entered: std::sync::Barrier::new(2),
            next: std::sync::atomic::AtomicU32::new(0),
            closed: Mutex::new(Vec::new()),
        });
        let page_tokens = Arc::new(Mutex::new(HashMap::new()));
        let handle = AppHandle {
            handle: RuntimeHandle::new(backend.clone()),
            windows: Arc::new(Mutex::new(HashMap::new())),
            webviews: Arc::new(Mutex::new(HashMap::new())),
            webview_factory: test_factory(Arc::clone(&page_tokens)),
            page_tokens,
        };
        let window = WindowConfig {
            label: "main".into(),
            ..WindowConfig::default()
        };
        let results = std::thread::scope(|scope| {
            let first = scope.spawn(|| handle.create_window(&window));
            let second = scope.spawn(|| handle.create_window(&window));
            [
                first.join().expect("thread"),
                second.join().expect("thread"),
            ]
        });
        // One create owns the label; the other is refused, and its window is
        // closed instead of overwriting the winner's entry.
        let winner = results
            .iter()
            .find_map(|result| result.as_ref().ok().copied())
            .expect("one winner");
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        let windows = handle.windows.lock().expect("windows");
        assert_eq!(windows.get("main"), Some(&winner));
        drop(windows);
        let loser = WindowId(1 - winner.0);
        assert_eq!(backend.closed.lock().expect("closed").as_slice(), &[loser]);
    }

    #[test]
    #[cfg(feature = "wry")]
    fn closing_a_window_makes_its_label_unknown() {
        let handle = app_handle(HashMap::from([("main".to_string(), WindowId(0))]));
        assert!(handle.focus("main").is_ok());
        handle.close("main").expect("close");
        for error in [
            handle.focus("main").unwrap_err(),
            handle.set_title("main", "x").unwrap_err(),
            handle.close("main").unwrap_err(),
        ] {
            assert!(error.to_string().contains("main"), "{error}");
        }
    }

    /// A backend that records the window actions and devtools calls it got,
    /// so the AppHandle wrappers can be checked without a real window.
    #[cfg(feature = "wry")]
    #[derive(Default)]
    struct RecordingBackend {
        actions: Mutex<Vec<(WindowId, rattlekit_runtime::WindowAction)>>,
        devtools: Mutex<Vec<(WebviewId, bool)>>,
    }

    #[cfg(feature = "wry")]
    impl rattlekit_runtime::RuntimeBackend for RecordingBackend {
        fn create_window(
            &self,
            _attrs: rattlekit_runtime::WindowAttributes,
        ) -> Result<WindowId, rattlekit_runtime::RuntimeError> {
            Ok(WindowId(0))
        }
        fn create_webview(
            &self,
            _window: WindowId,
            _attrs: rattlekit_runtime::WebviewAttributes,
        ) -> Result<WebviewId, rattlekit_runtime::RuntimeError> {
            Ok(WebviewId(0))
        }
        fn set_window_title(
            &self,
            _window: WindowId,
            _title: &str,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn window_action(
            &self,
            window: WindowId,
            action: rattlekit_runtime::WindowAction,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            self.actions.lock().expect("actions").push((window, action));
            Ok(())
        }
        fn set_devtools(
            &self,
            webview: WebviewId,
            open: bool,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            self.devtools
                .lock()
                .expect("devtools")
                .push((webview, open));
            Ok(())
        }
        fn set_close_hook(
            &self,
            _hook: rattlekit_runtime::CloseHook,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn focus_window(&self, _window: WindowId) {}
        fn close_window(&self, _window: WindowId) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn run_on_main_thread(
            &self,
            _f: Box<dyn FnOnce() + Send>,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn evaluate_script(
            &self,
            _webview: WebviewId,
            _js: &str,
        ) -> Result<(), rattlekit_runtime::RuntimeError> {
            Ok(())
        }
        fn event_proxy(&self) -> rattlekit_runtime::EventProxy {
            rattlekit_runtime::EventProxy::new(|_| Ok(()))
        }
    }

    #[test]
    #[cfg(feature = "wry")]
    fn window_controls_reach_the_backend_by_label() {
        use rattlekit_runtime::WindowAction;
        let backend = Arc::new(RecordingBackend::default());
        let page_tokens = Arc::new(Mutex::new(HashMap::new()));
        let handle = AppHandle {
            handle: RuntimeHandle::new(backend.clone()),
            windows: Arc::new(Mutex::new(HashMap::from([(
                "main".to_string(),
                WindowId(7),
            )]))),
            webviews: Arc::new(Mutex::new(HashMap::from([(
                "main".to_string(),
                WebviewId(3),
            )]))),
            webview_factory: test_factory(Arc::clone(&page_tokens)),
            page_tokens,
        };
        handle.set_size("main", 640, 480).expect("size");
        handle
            .set_min_size("main", Some(320), Some(240))
            .expect("min");
        handle.center("main").expect("center");
        handle.set_visible("main", false).expect("hide");
        handle.set_minimized("main", true).expect("minimize");
        handle.set_maximized("main", true).expect("maximize");
        handle.set_fullscreen("main", true).expect("fullscreen");
        assert_eq!(
            *backend.actions.lock().expect("actions"),
            [
                (
                    WindowId(7),
                    WindowAction::SetSize {
                        width: 640,
                        height: 480
                    }
                ),
                (
                    WindowId(7),
                    WindowAction::SetMinSize {
                        width: Some(320),
                        height: Some(240)
                    }
                ),
                (WindowId(7), WindowAction::Center),
                (WindowId(7), WindowAction::Hide),
                (WindowId(7), WindowAction::Minimize),
                (WindowId(7), WindowAction::Maximize),
                (WindowId(7), WindowAction::SetFullscreen(true)),
            ]
        );
        // An unknown label is refused before reaching the runtime.
        assert!(handle.set_size("nope", 1, 1).is_err());

        handle.set_devtools("main", true).expect("devtools");
        assert_eq!(
            *backend.devtools.lock().expect("devtools"),
            [(WebviewId(3), true)]
        );
        assert!(handle.set_devtools("nope", true).is_err());
    }

    #[test]
    fn app_data_dir_is_keyed_by_identifier_and_platform_layout() {
        use std::ffi::OsString;
        let home = Some(OsString::from("/home/u"));
        let xdg = Some(OsString::from("/data"));
        let appdata = Some(OsString::from("C:\\Users\\u\\AppData\\Roaming"));
        let dir = data_dir_from(
            "com.example.app",
            xdg.clone(),
            home.clone(),
            appdata.clone(),
        )
        .expect("a base dir");
        assert!(dir.ends_with("com.example.app"), "{dir:?}");
        if cfg!(target_os = "macos") {
            assert_eq!(
                dir,
                std::path::Path::new("/home/u/Library/Application Support/com.example.app")
            );
        } else if cfg!(target_os = "windows") {
            assert!(dir.starts_with("C:\\Users\\u\\AppData\\Roaming"));
        } else {
            // XDG_DATA_HOME wins; without it, ~/.local/share is the fallback.
            assert_eq!(dir, std::path::Path::new("/data/com.example.app"));
            assert_eq!(
                data_dir_from("com.example.app", None, home, appdata),
                Some(std::path::Path::new("/home/u/.local/share/com.example.app").into())
            );
        }
        // No home and no platform variable: no directory to name.
        assert_eq!(data_dir_from("com.example.app", None, None, None), None);
    }

    #[test]
    #[cfg(feature = "wry")]
    fn closing_a_window_drops_its_token() {
        let handle = app_handle(HashMap::from([("main".to_string(), WindowId(0))]));
        handle
            .page_tokens
            .lock()
            .expect("tokens")
            .insert("main".into(), "token".into());
        handle.close("main").expect("close");
        // A closed page's token can never match again.
        assert!(!handle
            .page_tokens
            .lock()
            .expect("tokens")
            .contains_key("main"));
    }

    #[test]
    #[cfg(feature = "wry")]
    fn poisoned_window_map_is_recovered() {
        let windows = Arc::new(Mutex::new(HashMap::from([(
            "main".to_string(),
            WindowId(0),
        )])));
        let poisoned = Arc::clone(&windows);
        let _ = std::thread::spawn(move || {
            let _guard = poisoned.lock().expect("lock");
            panic!("poison the window map");
        })
        .join();
        assert!(windows.is_poisoned());
        let page_tokens = Arc::new(Mutex::new(HashMap::new()));
        let handle = AppHandle {
            handle: RuntimeHandle::new(Arc::new(NoopBackend)),
            windows,
            webviews: Arc::new(Mutex::new(HashMap::new())),
            webview_factory: test_factory(Arc::clone(&page_tokens)),
            page_tokens,
        };
        assert!(handle.focus("main").is_ok());
    }

    #[test]
    fn window_urls_resolve_per_window() {
        use rattlekit_config::config::WindowConfig;
        let dev = Some("http://localhost:5173");
        let attrs = |url: Option<&str>, label: &str, origin: Option<&str>| {
            let window = WindowConfig {
                label: label.into(),
                url: url.map(str::to_owned),
                ..WindowConfig::default()
            };
            // What the app's per-window attribute builder computes.
            (
                window_url(window.url.as_deref(), origin).unwrap_or_else(|| webview_url(origin)),
                window_script(&window.label, "test-token"),
            )
        };

        // Two windows, two urls: in development a relative page is a route on
        // the dev server, and an absolute url on its origin loads as is.
        let (main_url, main_script) = attrs(Some("settings.html"), "main", dev);
        let (dev_url, dev_script) = attrs(Some("http://localhost:5173/app"), "dev", dev);
        let (default_url, _) = attrs(None, "plain", dev);
        assert_eq!(main_url, "http://localhost:5173/settings.html");
        assert_eq!(dev_url, "http://localhost:5173/app");
        assert_eq!(default_url, "http://localhost:5173");
        // Without a dev server a relative page is an embedded asset.
        assert_eq!(
            window_url(Some("settings.html"), None).as_deref(),
            Some("rattlekit://localhost/settings.html")
        );
        assert_eq!(
            window_url(Some("./deep/page.html"), None).as_deref(),
            Some("rattlekit://localhost/deep/page.html")
        );
        // Each window's script names its own label.
        assert!(main_script.contains("\"main\""), "{main_script}");
        assert!(dev_script.contains("\"dev\""), "{dev_script}");

        // An absolute url off the allowed origins keeps the app url.
        assert_eq!(window_url(Some("https://evil.example/"), dev), None);
        assert_eq!(window_url(Some("http://localhost:5173/"), None), None);
    }

    #[test]
    fn window_script_escapes_the_label_and_token() {
        let script = window_script("main", "abc123");
        assert!(
            script.starts_with("if (window === window.top) {"),
            "{script}"
        );
        assert!(script.ends_with('}'), "{script}");
        assert_eq!(
            script,
            "if (window === window.top) {\n\
             window.__RATTLEKIT_WINDOW__ = { label: \"main\" };\n\
             window.__RATTLEKIT_TOKEN__ = \"abc123\";\n\
             }"
        );
        // Quotes stay inside the JSON string literals.
        let script = window_script(r#"a"b\c"#, r#"t"k\e"#);
        let label_line = script.lines().nth(1).expect("label line");
        let literal = label_line
            .trim()
            .strip_prefix("window.__RATTLEKIT_WINDOW__ = { label: ")
            .and_then(|rest| rest.strip_suffix(" };"))
            .expect("script shape");
        let label: serde_json::Value = serde_json::from_str(literal).expect("json literal");
        assert_eq!(label, serde_json::Value::String(r#"a"b\c"#.into()));
        let token_line = script.lines().nth(2).expect("token line");
        let literal = token_line
            .trim()
            .strip_prefix("window.__RATTLEKIT_TOKEN__ = ")
            .and_then(|rest| rest.strip_suffix(";"))
            .expect("script shape");
        let token: serde_json::Value = serde_json::from_str(literal).expect("json literal");
        assert_eq!(token, serde_json::Value::String(r#"t"k\e"#.into()));
        // The two line separators are legal raw in JSON but end a JS line
        // inside a string, so they must be escaped.
        let script = window_script("a\u{2028}b\u{2029}c", "t");
        assert!(!script.contains('\u{2028}'), "{script}");
        assert!(!script.contains('\u{2029}'), "{script}");
        assert!(script.contains("a\\u2028b\\u2029c"), "{script}");
    }

    #[test]
    fn a_page_message_needs_its_own_token() {
        // The right token is accepted, a wrong or missing one is not.
        assert!(token_matches(Some("abc"), Some("abc")));
        assert!(!token_matches(Some("abc"), Some("abd")));
        assert!(!token_matches(Some("abc"), None));
        // A page without a token accepts nothing, not even an empty token.
        assert!(!token_matches(None, Some("")));
        assert!(!token_matches(None, None));
    }

    #[cfg(feature = "wry")]
    #[test]
    fn a_label_keeps_one_page_token() {
        let tokens = Mutex::new(HashMap::new());
        let first = page_token_for(&tokens, "main");
        // A webview recreated for the same label keeps the page's token.
        assert_eq!(page_token_for(&tokens, "main"), first);
        // Another label is another page, with its own token.
        assert_ne!(page_token_for(&tokens, "settings"), first);
        // A closed window's token is gone, so a reused label starts over.
        tokens.lock().expect("tokens").remove("main");
        assert_ne!(page_token_for(&tokens, "main"), first);
    }

    #[test]
    fn events_reach_trusted_origins_only() {
        let origins = vec!["rattlekit://localhost".to_string()];
        let script = event_script("deliver()", &origins);
        // The delivery is guarded by the page's own origin, lowercased so a
        // case difference cannot skip the app.
        assert!(script
            .starts_with("if (location.origin.toLowerCase() === \"rattlekit://localhost\") {"));
        assert!(script.ends_with("deliver() }"));
        assert!(!script.contains("https://evil.example"));
    }

    #[cfg(feature = "wry")]
    #[test]
    fn page_tokens_are_random_hex() {
        let first = page_token();
        assert_eq!(first.len(), 32);
        assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));
        // 128 random bits: two tokens colliding would mean the RNG is fixed.
        assert_ne!(first, page_token());
    }

    #[test]
    fn window_url_validation_stays_in_the_asset_root() {
        assert!(validate_window_url("settings.html").is_ok());
        assert!(validate_window_url("deep/page.html?v=1").is_ok());
        assert!(validate_window_url("http://localhost:5173/").is_ok());
        // Encoded traversal is refused like the plain form.
        assert!(validate_window_url("a/%2e%2e/b.html").is_err());
        assert!(validate_window_url("%2e%2e/secret.html").is_err());
        assert!(validate_window_url("a%2F..%2Fb.html").is_err());
        // A space is fine once decoded.
        assert!(validate_window_url("a%20b.html").is_ok());
        for bad in [
            "../secret.html",
            "a/../../b.html",
            "/index.html",
            "a//b.html",
            "C:/x",
            r"a\b.html",
        ] {
            assert!(validate_window_url(bad).is_err(), "{bad} must be rejected");
        }
        // `..` inside a name is not a traversal segment.
        assert!(validate_window_url("a..b.html").is_ok());
    }

    #[test]
    fn dev_url_wins_over_embedded_assets() {
        assert_eq!(
            webview_url(Some("http://localhost:5173")),
            "http://localhost:5173"
        );
        assert_eq!(webview_url(None), "rattlekit://localhost/");
        assert_eq!(webview_url(Some("")), "rattlekit://localhost/");
    }

    #[test]
    fn env_dev_url_wins_over_config() {
        let env = Some("http://localhost:5173".to_string());
        let config = Some("http://localhost:4000".to_string());
        assert_eq!(
            dev_url_from(env.clone(), config).as_deref(),
            Some("http://localhost:5173")
        );
        assert_eq!(
            dev_url_from(None, Some("http://localhost:4000".into())).as_deref(),
            Some("http://localhost:4000")
        );
        assert_eq!(dev_url_from(None, None), None);
        assert_eq!(dev_url_from(Some(String::new()), None), None);
        // An empty env value is unset, so the config still applies.
        assert_eq!(
            dev_url_from(Some(String::new()), Some("http://localhost:4000".into())).as_deref(),
            Some("http://localhost:4000")
        );
    }

    #[test]
    fn dev_url_is_ignored_in_release() {
        let configured = Some("http://localhost:5173".to_string());
        assert_eq!(
            dev_url(configured.clone(), true).as_deref(),
            Some("http://localhost:5173")
        );
        assert_eq!(dev_url(configured, false), None);
        assert_eq!(dev_url(None, true), None);
    }

    #[test]
    fn bridge_trusts_app_origin_and_configured_dev_origin() {
        let dev = Some("http://localhost:5173");
        // The platform's real app origin, exactly, in any case.
        for origin in app_origins() {
            assert!(
                trusted_origin(&format!("{origin}/index.html"), dev),
                "{origin}"
            );
            assert!(
                trusted_origin(&origin.to_ascii_uppercase(), None),
                "{origin}"
            );
        }
        // A bare scheme prefix is not an origin.
        assert!(!trusted_origin("rattlekit:evil", None));
        assert!(!trusted_origin("rattlekit:/x", None));
        assert!(!trusted_origin("rattlekit://evil/index.html", None));
        // Neither is another host under the app's scheme or a look-alike
        // `.localhost` name.
        assert!(!trusted_origin("http://rattlekit.evil/index.html", None));
        assert!(!trusted_origin("http://evil.localhost/index.html", None));
        // The dev origin matches exactly, path or not.
        assert!(trusted_origin("http://localhost:5173/", dev));
        assert!(trusted_origin("http://localhost:5173", dev));
        assert!(!trusted_origin("http://localhost:51730/", dev));
        assert!(!trusted_origin("http://localhost:5173.evil.com/", dev));
        assert!(!trusted_origin("https://example.com/", dev));
        // Production: only the app origin.
        assert!(!trusted_origin("http://localhost:5173/", None));
    }

    #[test]
    #[cfg(feature = "wry")]
    fn window_labels_resolve_to_runtime_ids() {
        let windows = HashMap::from([
            ("main".to_string(), WindowId(0)),
            ("settings".to_string(), WindowId(1)),
        ]);
        assert_eq!(resolve_window(&windows, "main").unwrap(), WindowId(0));
        assert_eq!(resolve_window(&windows, "settings").unwrap(), WindowId(1));
        assert!(resolve_window(&windows, "closed").is_err());
        assert!(resolve_window(&HashMap::new(), "main").is_err());
    }

    #[test]
    fn webviews_are_tracked_per_window() {
        let mut map = HashMap::new();
        map.insert("main".to_string(), WebviewId(0));
        map.insert("settings".to_string(), WebviewId(1));

        // A message from window 2 resolves to window 2's webview.
        assert_eq!(webview_for(&map, "settings"), Some(WebviewId(1)));
        assert_eq!(webview_for(&map, "main"), Some(WebviewId(0)));
        assert_eq!(webview_for(&map, "closed"), None);
    }

    #[test]
    #[cfg(feature = "wry")]
    fn pool_drain_waits_for_commands_and_reports_stuck_ones() {
        use rattlekit_runtime::DrainWork;

        // A queued command finishes inside the timeout: nothing is left.
        let pool = crate::ipc::WorkerPool::new(1, |_, _| {});
        assert!(pool.submit(|| std::thread::sleep(std::time::Duration::from_millis(50))));
        let mut drain = PoolDrain(Some(Arc::new(pool)));
        assert_eq!(drain.drain(std::time::Duration::from_secs(5)), 0);

        // A stuck command outlives the timeout: it is reported, not waited on.
        let stuck_pool = Arc::new(crate::ipc::WorkerPool::new(1, |_, _| {}));
        let (_release, stuck) = std::sync::mpsc::channel::<()>();
        assert!(stuck_pool.submit(move || {
            let _ = stuck.recv();
        }));
        let mut drain = PoolDrain(Some(Arc::clone(&stuck_pool)));
        let start = std::time::Instant::now();
        assert_eq!(drain.drain(std::time::Duration::from_millis(50)), 1);
        assert!(start.elapsed() < std::time::Duration::from_secs(5));

        // A second drain has nothing left to wait for.
        assert_eq!(drain.drain(std::time::Duration::from_millis(50)), 0);
        // Dropping the stuck pool would join the stuck worker forever.
        std::mem::forget(stuck_pool);
    }
}
