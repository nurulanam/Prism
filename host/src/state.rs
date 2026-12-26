// Copyright 2026 The Prism Authors. GPL-3.0-or-later.
//
//! Prism host state: the tab model, the webview map, the lock runtime, the
//! shield engine and the settings store, plus the pieces other threads need
//! (globals for page-load and autolock threads, session persistence).

use crate::bridge;
use crate::lockui;
use crate::pages;
use prism_lock::{
    AutoLockPolicy, CredentialHash, LockReason, LockStateMachine, RateLimiter,
};
use prism_shield::{Blocklist, Decision, ShieldStats};
use prism_tabs::TabModel;
use rattlekit::{AppHandle, Manager};
use rattlekit_runtime::WebviewId;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

pub static STATE: OnceLock<Arc<PrismState>> = OnceLock::new();
// `AppHandle` is not `Clone`; the cheap cloneable handle is the `Manager`,
// which resolves to an `Arc<AppHandle>` (registered before setup hooks run).
static MANAGER: OnceLock<Manager> = OnceLock::new();

/// Sentinel tab id for the lock overlay (never part of the tab model).
pub const LOCK_TAB: u64 = u64::MAX;

/// The profile dir, computed the same way before and after [`PrismState::init`]
/// (the logger writes to it from `main` before any state exists).
fn profile_dir() -> PathBuf {
    let identifier = "com.prism.Browser";
    // Linux/BSD: $XDG_DATA_HOME/<identifier> (default ~/.local/share/...).
    // Windows: %APPDATA%\<identifier> (roaming, like other apps).
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .map(|base| base.join(identifier))
            .unwrap_or_else(|| PathBuf::from("C:/ProgramData/prism"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
            .map(|base| base.join(identifier))
            .unwrap_or_else(|| PathBuf::from("/tmp/prism"))
    }
}

/// One diagnostic channel, two sinks: `prism.log` in the profile dir first
/// (always readable afterwards), then stderr best-effort. On a Windows GUI
/// binary stderr can be an invalid handle and `eprintln!` PANICS on a failed
/// write — which once killed the process *and* stopped the panic hook from
/// leaving a trace. Here nothing may panic: the file write is first, the
/// stderr write is best-effort with the error discarded.
pub fn diag(message: &str) {
    use std::io::Write;
    let path = profile_dir().join("prism.log");
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(file, "[{stamp}] [prism] {message}");
    }
    let _ = writeln!(std::io::stderr(), "[prism] {message}");
}

/// Mutable lock runtime pieces.
pub struct LockRuntime {
    pub machine: LockStateMachine,
    pub limiter: RateLimiter,
    /// `None` until the user sets a PIN; loaded from the OS keyring at init.
    pub pin_hash: Option<CredentialHash>,
}

/// Shield runtime: which lists are on and the live dashboard counters.
pub struct ShieldRuntime {
    pub enabled: bool,
    pub https_only: bool,
    pub list: Blocklist,
    pub stats: ShieldStats,
}

/// Persisted settings (`settings.json` next to the session file).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    pub autolock: AutoLockPolicy,
    pub shield_enabled: bool,
    pub https_only: bool,
    /// Lock sensitive settings (shield level, lock config) behind the PIN.
    pub settings_lock: bool,
    /// Which webviews were active when the app last closed.
    #[serde(default)]
    pub search: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            autolock: AutoLockPolicy::default(),
            shield_enabled: true,
            https_only: true,
            settings_lock: false,
            search: "https://duckduckgo.com/?q=".into(),
        }
    }
}

/// Webview ids the host owns. The chrome is RattleKit's managed webview;
/// content webviews and the lock overlay are ours.
#[derive(Default)]
pub struct Views {
    pub chrome: Option<WebviewId>,
    pub tabs: HashMap<u64, WebviewId>,
    pub lock: Option<WebviewId>,
    /// The tab shown right now (its webview is visible).
    pub showing: Option<u64>,
}

pub struct PrismState {
    pub model: Mutex<TabModel>,
    pub views: Mutex<Views>,
    pub lock: Mutex<LockRuntime>,
    pub shield: Mutex<ShieldRuntime>,
    pub settings: Mutex<Settings>,
    pub data_dir: PathBuf,
}

impl PrismState {
    /// Loads settings, session and blocklist; registers the globals.
    pub fn init() -> Arc<Self> {
        // Data dir from the app identifier; rattlekit creates it on demand,
        // but we need it now for settings/session. Same layout the early
        // logger uses ([`profile_dir`]).
        let data_dir = profile_dir();
        let _ = fs::create_dir_all(&data_dir);

        let settings: Settings = fs::read_to_string(data_dir.join("settings.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();

        let session = fs::read_to_string(data_dir.join("session.json"))
            .ok()
            .map(|text| TabModel::from_session_json(&text))
            .unwrap_or_default();

        let list = Blocklist::parse(include_str!("../../crates/prism-shield/assets/hosts.txt"));
        let limiter = RateLimiter::new(settings.autolock.wipe_on_repeated_failure);
        let pin_hash = keyring_pin();

        let state = Arc::new(Self {
            model: Mutex::new(session),
            views: Mutex::new(Views::default()),
            lock: Mutex::new(LockRuntime {
                machine: LockStateMachine::new(),
                limiter,
                pin_hash,
            }),
            shield: Mutex::new(ShieldRuntime {
                enabled: settings.shield_enabled,
                https_only: settings.https_only,
                list,
                stats: ShieldStats::default(),
            }),
            settings: Mutex::new(settings),
            data_dir,
        });
        let _ = STATE.set(Arc::clone(&state));
        state
    }
}

/// The managed state, for threads that cannot receive it another way
/// (page-load handlers, autolock, sleep observer).
pub fn global() -> &'static Arc<PrismState> {
    STATE.get().expect("state initialised in main")
}

/// The app handle, installed by the setup hook before the loop starts.
pub fn app_handle() -> Option<Arc<AppHandle>> {
    MANAGER.get().map(|manager| manager.state::<AppHandle>())
}

/// Called from the setup hook: stores the handle and starts the system
/// observers (autolock idle timer, sleep/suspend signal).
pub fn install_app_handle(manager: &Manager) {
    let _ = MANAGER.set(manager.clone());
    // The prism:// page bridge: workers answer page invokes off the UI
    // thread, sharing the chrome's command dispatcher.
    let handle = manager.state::<AppHandle>();
    bridge::start_workers(Arc::clone(&handle), crate::commands::dispatcher(handle));
    // Idle and sleep observation ride D-Bus (Mutter IdleMonitor, logind
    // PrepareForSleep) — Linux only. Windows 0.1.x has no auto-lock; manual
    // Browser Lock (Ctrl+Shift+L) works everywhere.
    #[cfg(target_os = "linux")]
    {
        lockui::start_autolock_thread(manager.clone());
        lockui::start_login1_thread(manager.clone());
    }
}

/// Exit hook: persist the session so restore is instant and lossless.
pub fn save_session_on_exit() {
    let state = global();
    let json = state.model.lock().unwrap().to_session_json();
    let _ = write_atomic(&state.data_dir.join("session.json"), json.as_bytes());
}

pub fn save_settings(state: &PrismState) {
    let settings = state.settings.lock().unwrap().clone();
    let json = serde_json::to_string_pretty(&settings).unwrap_or_default();
    let _ = write_atomic(&state.data_dir.join("settings.json"), json.as_bytes());
}

fn write_atomic(path: &PathBuf, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)
}

// ---- keyring ---------------------------------------------------------------

const KEYRING_SERVICE: &str = "com.prism.Browser";

/// Reads the PIN hash from the OS keyring (Secret Service). Missing or
/// unreadable entries mean "no PIN set" — the browser must never fail to
/// start because the keyring is unavailable.
fn keyring_pin() -> Option<CredentialHash> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, "session-pin").ok()?;
    let stored = entry.get_password().ok()?;
    serde_json::from_str(&stored).ok()
}

/// Public keyring surface for `lockui` (wraps the private helpers).
pub fn store_keyring_pin_public(hash: &CredentialHash) -> Result<(), String> {
    store_keyring_pin(hash)
}

/// Public keyring surface for `lockui`.
pub fn delete_keyring_pin_public() -> Result<(), String> {
    delete_keyring_pin()
}

fn store_keyring_pin(hash: &CredentialHash) -> Result<(), String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, "session-pin")
        .map_err(|e| e.to_string())?;
    entry
        .set_password(&serde_json::to_string(hash).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())
}

fn delete_keyring_pin() -> Result<(), String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, "session-pin")
        .map_err(|e| e.to_string())?;
    entry.delete_credential().map_err(|e| e.to_string())
}

// ---- webview lifecycle -----------------------------------------------------

/// Creates the webview for a tab: prism:// pages get the token bridge,
/// fetched pages get the Shield navigation policy and a new-window handler
/// that opens tabs. The webview starts hidden; the caller shows one.
pub fn create_tab_webview(
    state: &PrismState,
    handle: &AppHandle,
    tab_id: u64,
    url: &str,
) -> Result<WebviewId, String> {
    let token = pages::new_token();
    let slot = Arc::new(Mutex::new(None::<WebviewId>));
    let attrs = rattlekit_runtime::WebviewAttributes {
        url: url.to_string(),
        initialization_script: vec![pages_bridge_init_js()],
        ipc_handler: Some(bridge::ipc_handler_for(&token, Arc::clone(&slot))),
        custom_protocols: vec![pages::protocol_for(&token)],
        navigation_handler: Some(Box::new(|url: &str| decide_navigation(url))),
        page_load_handler: Some(Box::new(move |event| on_page_load(tab_id, event))),
        new_window_handler: Some(Box::new(|url: &str| {
            // Target=_blank / window.open become new Prism tabs, matching
            // browser behaviour; the requesting webview opens nothing.
            let _ = rattlekit::event::emit_to_frontend(
                "prism:newwindow",
                json!({ "url": url }),
            );
            let _ = open_tab(url, None, false);
        })),
        expand: true,
        height_request: None,
        visible: false,
        ..Default::default()
    };
    let id = handle
        .create_content_webview("main", attrs)
        .map_err(|error| error.to_string())?;
    *slot.lock().unwrap() = Some(id);
    state.views.lock().unwrap().tabs.insert(tab_id, id);
    Ok(id)
}

/// Creates (once) and returns the lock overlay webview: full-window, its
/// own prism://lock page and token bridge. Created hidden.
pub fn ensure_lock_webview(state: &PrismState, handle: &AppHandle) -> Result<WebviewId, String> {
    if let Some(existing) = state.views.lock().unwrap().lock.clone() {
        return Ok(existing);
    }
    let token = pages::new_token();
    let slot = Arc::new(Mutex::new(None::<WebviewId>));
    let attrs = rattlekit_runtime::WebviewAttributes {
        url: "prism://localhost/lock".to_string(),
        initialization_script: vec![pages_bridge_init_js()],
        ipc_handler: Some(bridge::ipc_handler_for(&token, Arc::clone(&slot))),
        custom_protocols: vec![pages::protocol_for(&token)],
        expand: true,
        height_request: None,
        visible: false,
        ..Default::default()
    };
    let id = handle
        .create_content_webview("main", attrs)
        .map_err(|error| error.to_string())?;
    *slot.lock().unwrap() = Some(id);
    state.views.lock().unwrap().lock = Some(id);
    Ok(id)
}

/// The initialization script every content webview gets: the prism:// page
/// bridge (token-free until the protocol handler injects it into our pages).
fn pages_bridge_init_js() -> String {
    format!(
        "(() => {{\n{}\n}})();",
        include_str!("../../ui/prism-bridge.js")
    )
}

// ---- navigation policy (runs on the UI thread: keep it short) --------------

/// The Shield decides every navigation and new-window request. Runs on the
/// UI thread: one short lock, then the event emit after the lock drops.
pub fn decide_navigation(url: &str) -> bool {
    let state = global();
    let block = {
        let mut shield = state.shield.lock().unwrap();
        if !shield.enabled {
            return true;
        }
        match shield.list.decide(url) {
            Decision::Allow => None,
            Decision::Block { host, category } => {
                shield.stats.record(&host, category);
                Some((host, category, shield.stats.total_blocked))
            }
        }
    };
    match block {
        None => true,
        Some((host, category, total)) => {
            let _ = rattlekit::event::emit_to_frontend(
                "prism:shield",
                json!({ "host": host, "category": category.label(), "total": total }),
            );
            false
        }
    }
}

/// HTTPS-Only: rewrites http:// to https:// when enabled (per-site
/// exceptions are a Phase 2 setting).
pub fn https_only_url(url: &str) -> String {
    let state = global();
    let https_only = state.settings.lock().unwrap().https_only;
    if https_only {
        if let Some(upgraded) = prism_shield::https_upgrade(url) {
            return upgraded;
        }
    }
    url.to_string()
}

/// Page-load reports from the runtime: update the tab, push the title query.
fn on_page_load(tab_id: u64, event: rattlekit_runtime::PageLoadEvent) {
    let state = global();
    let url = event.url.clone();
    if !event.started {
        state.model.lock().unwrap().commit_url(tab_id, url.clone());
    }
    let _ = rattlekit::event::emit_to_frontend(
        "prism:nav",
        json!({ "id": tab_id, "url": url, "started": event.started }),
    );
    if event.started {
        diag(&format!("tab {tab_id} load started: {url}"));
        return;
    }
    diag(&format!("tab {tab_id} loaded: {url}"));
    // Finished: ask the page for its title through the token-checked bridge.
    let webview = state.views.lock().unwrap().tabs.get(&tab_id).copied();
    if let (Some(handle), Some(webview)) = (app_handle(), webview) {
        let _ = handle.evaluate_script(
            webview,
            "window.__PRISM__ && window.__PRISM__.send('page.title', document.title)",
        );
    }
}

// ---- tab/webview operations (shared by chrome commands and pages) ----------

/// Opens a tab (default: the new tab page), creates its webview, activates
/// it and pushes the tab strip. `after` places the new tab in the strip.
pub fn open_tab(url: &str, after: Option<u64>, show_now: bool) -> Result<u64, String> {
    let state = global();
    let handle = app_handle().ok_or("app not ready")?;
    let final_url = if url.is_empty() {
        "prism://localhost/newtab".to_string()
    } else {
        https_only_url(url)
    };
    let tab_id = {
        let mut model = state.model.lock().unwrap();
        model.open(final_url.clone(), after)
    };
    let id = create_tab_webview(&state, &handle, tab_id, &final_url)?;
    diag(&format!("tab {tab_id} created: {final_url}"));
    if show_now {
        show_tab(&state, &handle, tab_id)?;
    }
    emit_tabs();
    Ok(tab_id)
}

/// Switches the visible content webview to `tab_id`.
pub fn show_tab(state: &PrismState, handle: &AppHandle, tab_id: u64) -> Result<(), String> {
    let mut views = state.views.lock().unwrap();
    if let Some(current) = views.showing {
        if let Some(id) = views.tabs.get(&current) {
            let _ = handle.set_webview_visible(*id, false);
        }
    }
    let next = views
        .tabs
        .get(&tab_id)
        .copied()
        .ok_or("no webview for tab")?;
    handle
        .set_webview_visible(next, true)
        .map_err(|error| error.to_string())?;
    views.showing = Some(tab_id);
    let _ = handle.focus("main");
    Ok(())
}

/// Closes a tab: webview first, then model. Returns the tab to activate.
pub fn close_tab(state: &PrismState, handle: &AppHandle, tab_id: u64) -> Result<Option<u64>, String> {
    let webview = state.views.lock().unwrap().tabs.remove(&tab_id);
    if let Some(id) = webview {
        let _ = handle.close_content_webview(id);
    }
    let next = state.model.lock().unwrap().close(tab_id);
    if let Some(next) = next {
        show_tab(state, handle, next)?;
    }
    emit_tabs();
    Ok(next)
}

/// The full tab strip for the chrome (and for `state.sync`).
pub fn tabs_snapshot(state: &PrismState) -> serde_json::Value {
    let model = state.model.lock().unwrap();
    json!({
        "tabs": model.tabs(),
        "active": model.active_id(),
    })
}

/// Pushes the tab strip to the chrome.
pub fn emit_tabs() {
    let state = global();
    let _ = rattlekit::event::emit_to_frontend("prism:tabs", tabs_snapshot(state));
}

/// Pushes the lock state to whatever is listening (the chrome; while locked
/// the lock page drives itself through its bridge).
pub fn emit_lock(locked: bool, reason: Option<LockReason>) {
    let _ = rattlekit::event::emit_to_frontend(
        "prism:lock",
        json!({
            "locked": locked,
            "reason": reason,
            "message": reason.map(LockReason::message),
        }),
    );
}

/// The full snapshot `state.sync` returns to the chrome.
pub fn snapshot(state: &PrismState) -> serde_json::Value {
    let lock = state.lock.lock().unwrap();
    let shield = state.shield.lock().unwrap();
    let settings = state.settings.lock().unwrap();
    let views = state.views.lock().unwrap();
    json!({
        "tabs": tabs_snapshot(state),
        "lock": {
            "locked": lock.machine.state() == prism_lock::LockState::Locked,
            "pin_set": lock.pin_hash.is_some(),
            "autolock": settings.autolock,
            "settings_lock": settings.settings_lock,
        },
        "shield": {
            "enabled": shield.enabled,
            "https_only": shield.https_only,
            "hosts": shield.list.len(),
            "stats": shield.stats,
        },
        "chrome_ready": views.chrome.is_some(),
        "search": settings.search,
    })
}
