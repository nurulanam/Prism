//! Builder that assembles an application.

use crate::acl::Acl;
use crate::app::{App, Context};
use crate::assets::AssetResolver;
use crate::error::Error;
use crate::ipc::{CommandHandler, Invoke, InvokeError, InvokeResponse};
use crate::manager::Manager;

#[cfg(feature = "wry")]
use crate::app::AppHandle;
#[cfg(feature = "wry")]
use std::sync::Arc;

/// One setup hook, run before the event loop starts. It gets the app's
/// [`AppHandle`] and [`Manager`].
#[cfg(feature = "wry")]
pub type SetupHook = Arc<dyn Fn(&AppHandle, &Manager) + Send + Sync>;

/// One exit hook, run after the worker drain.
#[cfg(feature = "wry")]
pub type ExitHook = Arc<dyn Fn(&Manager) + Send + Sync>;

/// One close-requested hook: `true` lets the window `label` close.
#[cfg(feature = "wry")]
pub type CloseRequestedHook = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// One deferred [`Builder::manage`] insert into the final manager.
type StateInsert = Box<dyn FnOnce(&Manager) + Send + Sync>;

/// Assembles an [`App`] from a [`Context`], an invoke handler, state and an
/// asset source.
#[derive(Default)]
pub struct Builder {
    invoke_handler: Option<Box<dyn CommandHandler + Send + Sync>>,
    asset_resolver: Option<AssetResolver>,
    manager: Manager,
    /// State from [`Builder::manage`], inserted into `manager` in `build` so a
    /// later [`Builder::manager`] cannot drop it.
    pending_state: Vec<StateInsert>,
    capabilities_dir: Option<std::path::PathBuf>,
    workers: Option<usize>,
    /// Exit hooks, run in registration order after the worker drain.
    #[cfg(feature = "wry")]
    on_exit: Vec<ExitHook>,
    /// Setup hooks, run in registration order before the event loop starts.
    #[cfg(feature = "wry")]
    on_setup: Vec<SetupHook>,
    /// Decides whether a window may close: `true` lets it.
    #[cfg(feature = "wry")]
    close_requested: Option<CloseRequestedHook>,
}

impl Builder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the handler for commands invoked from the frontend.
    pub fn invoke_handler<H>(mut self, handler: H) -> Self
    where
        H: CommandHandler + Send + Sync + 'static,
    {
        self.invoke_handler = Some(Box::new(handler));
        self
    }

    /// Makes `value` available to commands through
    /// [`Manager::state`](crate::Manager::state), keyed by its type.
    ///
    /// The value is inserted when the app is built, into whatever manager
    /// [`Builder::manager`] selected, so the call order of the two does not
    /// matter.
    pub fn manage<T: Send + Sync + 'static>(mut self, value: T) -> Self {
        self.pending_state
            .push(Box::new(move |manager: &Manager| manager.add_state(value)));
        self
    }

    /// Uses an existing state store, so a handler closure built with the same
    /// (cloned) [`Manager`] reads what [`Builder::manage`] would insert.
    pub fn manager(mut self, manager: Manager) -> Self {
        self.manager = manager;
        self
    }

    /// Overrides where assets are served from (embedded assets by default).
    pub fn asset_resolver(mut self, resolver: AssetResolver) -> Self {
        self.asset_resolver = Some(resolver);
        self
    }

    /// Overrides where capability files referenced by the config are read
    /// from. An explicit override wins over embedded capabilities; without
    /// one the capabilities embedded by `generate_context!` are used, and a
    /// config with no capabilities at all gets a deny-all allowlist (never a
    /// disk fallback, in debug or release). A release build that references
    /// a capability it did not embed is an error.
    pub fn capabilities_dir(mut self, dir: impl Into<std::path::PathBuf>) -> Self {
        self.capabilities_dir = Some(dir.into());
        self
    }

    /// Runs `f` when the app exits, after the worker pool is drained.
    ///
    /// Hooks run in registration order. `f` gets the [`Manager`], so it can
    /// read the app's state (the same state commands see). The drain waits at
    /// most 5 seconds for in-flight commands; a command still running after
    /// that is logged and the hooks run anyway.
    #[cfg(feature = "wry")]
    pub fn on_exit<F>(mut self, f: F) -> Self
    where
        F: Fn(&Manager) + Send + Sync + 'static,
    {
        self.on_exit.push(Arc::new(f));
        self
    }

    /// Runs `f` before any window is created and before the event loop starts.
    ///
    /// Hooks run in registration order and get the [`AppHandle`] and the
    /// app's [`Manager`], so a hook can register state or load data the
    /// commands then see. No window exists yet, so
    /// [`AppHandle::create_window`] from a hook is queued and applied when the
    /// loop starts; retitling or focusing an existing window from a hook
    /// fails until the configured windows are open.
    #[cfg(feature = "wry")]
    pub fn on_setup<F>(mut self, f: F) -> Self
    where
        F: Fn(&AppHandle, &Manager) + Send + Sync + 'static,
    {
        self.on_setup.push(Arc::new(f));
        self
    }

    /// Decides whether a window may close: `true` lets it, `false` keeps it
    /// open. `f` gets the window's label.
    ///
    /// Installed on the runtime before the event loop starts; a later call
    /// replaces an earlier one. The hook runs on the runtime's loop thread,
    /// so it must return promptly: a dialog blocks the UI until answered.
    #[cfg(feature = "wry")]
    pub fn on_close_requested<F>(mut self, f: F) -> Self
    where
        F: Fn(&str) -> bool + Send + Sync + 'static,
    {
        self.close_requested = Some(Arc::new(f));
        self
    }

    /// Sets how many worker threads run commands off the UI thread. Default
    /// [`WORKERS`](crate::ipc::WORKERS) (2); `0` is clamped to 1.
    pub fn workers(mut self, workers: usize) -> Self {
        self.workers = Some(workers.max(1));
        self
    }

    pub fn build(self, context: Context) -> Result<App, Error> {
        // Fail before any window opens: the webview map is keyed by label.
        for (index, window) in context.config().app.windows.iter().enumerate() {
            if window.label.is_empty() {
                return Err(Error::Config(rattlekit_config::ConfigError::InvalidWindow(
                    format!("window {index} has an empty label"),
                )));
            }
            if context.config().app.windows[..index]
                .iter()
                .any(|earlier| earlier.label == window.label)
            {
                return Err(Error::Config(rattlekit_config::ConfigError::InvalidWindow(
                    format!("duplicate window label {:?}", window.label),
                )));
            }
            if let Some(url) = &window.url {
                if let Err(reason) = crate::app::validate_window_url(url) {
                    return Err(Error::Config(rattlekit_config::ConfigError::InvalidWindow(
                        format!("window {:?} url {url:?}: {reason}", window.label),
                    )));
                }
            }
        }
        let asset_resolver = self
            .asset_resolver
            .unwrap_or(AssetResolver::Embedded(context.assets()));
        // Lookup is a binary search: an unsorted table would silently 404.
        if let AssetResolver::Embedded(entries) = &asset_resolver {
            if !crate::assets::embedded_is_sorted(entries) {
                return Err(Error::InvalidConfig(
                    "embedded assets must be sorted by path (generate_context! sorts them)".into(),
                ));
            }
        }
        // An explicit directory wins; otherwise resolve the configured
        // capabilities from what `generate_context!` embedded.
        //
        // Inline capabilities are never embedded, so the embedded branch is
        // keyed on the config having any entry, not on a non-empty table:
        // `Acl::from_embedded` resolves inline entries itself and errors only
        // on a reference that is missing from the table.
        let has_capabilities = !context.config().app.security.capabilities.is_empty();
        let acl = match self.capabilities_dir {
            Some(dir) => Acl::from_config(context.config(), &dir)?,
            // A config that lists capabilities must have them embedded, in
            // debug as in release: a reference missing from the table is an
            // error, never a disk lookup or a silent allow.
            None if has_capabilities => {
                Acl::from_embedded(context.capabilities(), context.config())?
            }
            // No capabilities at all: deny everything, in release as in debug.
            None => Acl::default(),
        };
        // After the manager is final: `manage` before `manager` must survive.
        for insert in self.pending_state {
            insert(&self.manager);
        }
        let app = App::new(
            context,
            self.invoke_handler.unwrap_or_else(|| Box::new(deny_all)),
            asset_resolver,
            acl,
            self.manager,
            self.workers.unwrap_or(crate::ipc::WORKERS),
        );
        #[cfg(feature = "wry")]
        let app = app.with_hooks(self.on_setup, self.on_exit, self.close_requested);
        Ok(app)
    }

    /// Builds the app and runs it.
    pub fn run(self, context: Context) -> Result<(), Error> {
        self.build(context)?.run()
    }
}

/// Default handler: nothing is allowed without an explicit handler.
fn deny_all(_invoke: Invoke) -> InvokeResponse {
    Err(InvokeError::CommandNotFound)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rattlekit_config::config::Config;

    static ASSETS: &[(&str, &[u8])] = &[("/index.html", b"<html></html>")];

    fn context() -> Context {
        let config: Config = serde_json::from_str(
            r#"{"productName":"t","version":"0.0.1","identifier":"com.example.t",
                "app":{"security":{"capabilities":["default"]}}}"#,
        )
        .unwrap();
        Context::new(config, ASSETS, &[])
    }

    fn capabilities_dir(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("rattlekit-builder-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("default.json"),
            r#"{"identifier":"default","windows":["main"],"permissions":["allow-greet"]}"#,
        )
        .unwrap();
        dir
    }

    #[test]
    fn no_capabilities_gets_a_deny_all_acl() {
        // No capabilities listed, nothing embedded, no override: the app
        // still builds (in release as in debug) and allows nothing.
        let config: Config = serde_json::from_str(
            r#"{"productName":"t","version":"0.0.1","identifier":"com.example.t","app":{}}"#,
        )
        .unwrap();
        let app = Builder::new()
            .build(Context::new(config, ASSETS, &[]))
            .unwrap();
        assert!(!app.acl().resolve("main", "greet"));
        assert!(!app.acl().resolve("*", "greet"));
    }

    #[test]
    fn a_listed_capability_must_be_embedded() {
        // The config references `default`, nothing was embedded and no dir was
        // set: an error naming it, never a silent deny or a disk fallback.
        let err = Builder::new()
            .build(context())
            .map(|_| ())
            .unwrap_err()
            .to_string();
        assert!(err.contains("default"), "{err}");
        assert!(err.contains("not embedded"), "{err}");
    }

    #[cfg(feature = "wry")]
    #[test]
    fn on_close_requested_keeps_the_hook() {
        let builder = Builder::new().on_close_requested(|label| label != "quitting");
        let hook = builder.close_requested.as_ref().expect("hook");
        assert!(!hook("quitting"));
        assert!(hook("main"));
    }

    #[test]
    fn workers_knob_defaults_to_two_and_clamps_zero() {
        assert_eq!(Builder::new().workers, None);
        assert_eq!(Builder::new().workers(4).workers, Some(4));
        // 0 would spawn no worker at all: clamped to 1.
        assert_eq!(Builder::new().workers(0).workers, Some(1));
        let dir = capabilities_dir("workers");
        Builder::new()
            .capabilities_dir(&dir)
            .workers(4)
            .build(context())
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn window_urls_are_validated_at_build() {
        let context = |windows: &str| {
            let config: Config = serde_json::from_str(&format!(
                r#"{{"productName":"t","version":"0.0.1","identifier":"com.example.t",
                    "app":{{"windows":{windows},"security":{{"capabilities":["default"]}}}}}}"#
            ))
            .unwrap();
            Context::new(config, ASSETS, &[])
        };
        let dir = capabilities_dir("window-url");
        let build = |windows: &str| {
            Builder::new()
                .capabilities_dir(&dir)
                .build(context(windows))
                .map(|_| ())
        };

        // A relative page and an absolute URL are fine; escaping is not.
        assert!(build(r#"[{"label":"main"}, {"label":"settings","url":"settings.html"}]"#).is_ok());
        assert!(build(r#"[{"label":"main","url":"http://localhost:5173/"}]"#).is_ok());
        assert!(build(r#"[{"label":"main","url":"../secret.html"}]"#).is_err());
        assert!(build(r#"[{"label":"main","url":"/index.html"}]"#).is_err());
        assert!(build(r#"[{"label":"main","url":"a//b.html"}]"#).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn manage_before_manager_keeps_both() {
        // `manager` used to replace the builder's manager and drop earlier
        // `manage` values; now the values are inserted at build time.
        let dir = capabilities_dir("manage");
        let shared = Manager::new();
        shared.add_state(7u32);
        let app = Builder::new()
            .manage("early")
            .manager(shared)
            .manage(1u64)
            .capabilities_dir(&dir)
            .build(context())
            .unwrap();
        assert_eq!(*app.manager().state::<&str>(), "early");
        assert_eq!(*app.manager().state::<u32>(), 7);
        assert_eq!(*app.manager().state::<u64>(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn inline_capability_builds_without_embedded_files() {
        // Inline capabilities are never embedded: a config holding only
        // inline entries must still build in a release (no capabilities dir).
        let config: Config = serde_json::from_str(
            r#"{"productName":"t","version":"0.0.1","identifier":"com.example.t",
                "app":{"security":{"capabilities":[
                    {"identifier":"inline","windows":["main"],"permissions":["allow-greet"]}
                ]}}}"#,
        )
        .unwrap();
        let app = Builder::new()
            .build(Context::new(config, ASSETS, &[]))
            .unwrap();
        assert!(app.acl().resolve("main", "greet"));
        assert!(!app.acl().resolve("main", "other"));
    }

    #[test]
    fn capability_reference_resolves_from_the_capabilities_dir() {
        let dir = capabilities_dir("resolve");
        let app = Builder::new()
            .capabilities_dir(&dir)
            .build(context())
            .unwrap();
        assert!(app.acl().resolve("main", "greet"));
        assert!(!app.acl().resolve("main", "other"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
