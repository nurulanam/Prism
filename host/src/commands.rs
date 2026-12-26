// Copyright 2026 The Prism Authors. GPL-3.0-or-later.
//
//! The command dispatcher shared by two surfaces:
//! - the chrome UI, through the typed `prism_invoke` rattlekit command
//!   (capability-checked, bridge-authenticated);
//! - prism:// pages, through the token-gated page bridge (`bridge.rs`).
//!
//! One dispatcher, one audit point. Sensitive settings commands honor the
//! Settings (Shield) Lock: with it on, they need the current PIN inline.

use crate::lockui;
use crate::state::{self, PrismState};
use prism_lock::{AutoLockPolicy, UnlockMethod};
use prism_lock::LockReason;
use rattlekit::AppHandle;
use serde_json::{json, Value};
use std::sync::Arc;

/// The shared dispatcher. Returns the full state snapshot after mutations so
/// the chrome updates in one round trip; events cover the other direction.
pub fn dispatch(
    cmd: &str,
    payload: Value,
    state: &Arc<PrismState>,
    handle: &AppHandle,
) -> Result<Value, String> {
    match cmd {
        // -- startup ----------------------------------------------------------
        "browser.init" => {
            browser_init(state, handle)?;
            Ok(state::snapshot(state))
        }

        // -- tabs -------------------------------------------------------------
        "tabs.new" => {
            let url = payload
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let after = payload.get("after").and_then(Value::as_u64);
            let tab = state::open_tab(&url, after, true)?;
            Ok(json!({ "id": tab, "snapshot": state::snapshot(state) }))
        }
        "tabs.close" => {
            let id = payload.get("id").and_then(Value::as_u64).ok_or("missing id")?;
            state::close_tab(state, handle, id)?;
            Ok(state::snapshot(state))
        }
        "tabs.activate" => {
            let id = payload.get("id").and_then(Value::as_u64).ok_or("missing id")?;
            {
                let mut model = state.model.lock().unwrap();
                model.activate(id);
            }
            state::show_tab(state, handle, id)?;
            state::emit_tabs();
            Ok(state::snapshot(state))
        }
        "tabs.pin" => {
            let id = payload.get("id").and_then(Value::as_u64).ok_or("missing id")?;
            let pinned = payload.get("pinned").and_then(Value::as_bool).unwrap_or(true);
            state.model.lock().unwrap().set_pinned(id, pinned);
            state::emit_tabs();
            Ok(state::snapshot(state))
        }
        "tabs.group" => {
            let id = payload.get("id").and_then(Value::as_u64).ok_or("missing id")?;
            let group = payload
                .get("group")
                .and_then(Value::as_str)
                .map(|g| g.to_string());
            state.model.lock().unwrap().set_group(id, group);
            state::emit_tabs();
            Ok(state::snapshot(state))
        }

        // -- navigation -------------------------------------------------------
        "nav.url" => {
            let id = payload.get("id").and_then(Value::as_u64);
            let url = payload
                .get("url")
                .and_then(Value::as_str)
                .ok_or("missing url")?
                .to_string();
            nav_url(state, handle, id, &url)?;
            Ok(state::snapshot(state))
        }
        "nav.back" => {
            let webview = webview_for(state, &payload)?;
            handle
                .webview_back(webview)
                .map_err(|error| error.to_string())?;
            Ok(state::snapshot(state))
        }
        "nav.forward" => {
            let webview = webview_for(state, &payload)?;
            handle
                .webview_forward(webview)
                .map_err(|error| error.to_string())?;
            Ok(state::snapshot(state))
        }
        "nav.reload" => {
            let id = payload.get("id").and_then(Value::as_u64);
            let url = current_url(state, id)?;
            nav_url(state, handle, id, &url)?;
            Ok(state::snapshot(state))
        }
        "zoom.set" => {
            let webview = webview_for(state, &payload)?;
            let level = payload
                .get("level")
                .and_then(Value::as_f64)
                .unwrap_or(1.0)
                .clamp(0.25, 4.0);
            handle
                .set_webview_zoom(webview, level)
                .map_err(|error| error.to_string())?;
            Ok(state::snapshot(state))
        }

        // -- Browser Lock -------------------------------------------------------
        "lock.now" => {
            lockui::engage(state, handle, LockReason::User)?;
            Ok(state::snapshot(state))
        }
        "lock.attempt" => {
            let pin = payload.get("pin").and_then(Value::as_str).unwrap_or_default();
            let method = match payload.get("method").and_then(Value::as_str) {
                Some("master-password") => UnlockMethod::MasterPassword,
                Some("system-auth") => UnlockMethod::SystemAuth,
                _ => UnlockMethod::Pin,
            };
            let unlocked = lockui::attempt_unlock(state, handle, method, pin)?;
            Ok(json!({ "unlocked": unlocked, "snapshot": state::snapshot(state) }))
        }
        "lock.set-pin" => {
            require_settings_unlocked(state, &payload)?;
            let pin = payload.get("pin").and_then(Value::as_str).unwrap_or_default();
            let current = payload.get("current").and_then(Value::as_str);
            lockui::set_pin(state, pin, current)?;
            Ok(state::snapshot(state))
        }
        "lock.clear-pin" => {
            require_settings_unlocked(state, &payload)?;
            let current = payload
                .get("current")
                .and_then(Value::as_str)
                .unwrap_or_default();
            lockui::clear_pin(state, current)?;
            Ok(state::snapshot(state))
        }
        "lock.configure" => {
            require_settings_unlocked(state, &payload)?;
            let mut settings = state.settings.lock().unwrap();
            if let Some(minutes) = payload.get("minutes").and_then(Value::as_u64) {
                settings.autolock.minutes = (minutes.min(u16::MAX as u64)) as u16;
            }
            if let Some(on) = payload.get("lock_private_on_minimize").and_then(Value::as_bool) {
                settings.autolock.lock_private_on_minimize = on;
            }
            if let Some(on) = payload.get("wipe_on_repeated_failure").and_then(Value::as_bool) {
                settings.autolock.wipe_on_repeated_failure = on;
            }
            if let Some(on) = payload.get("settings_lock").and_then(Value::as_bool) {
                settings.settings_lock = on;
            }
            drop(settings);
            // The rate limiter's wipe policy follows the setting live.
            let wipe = state.settings.lock().unwrap().autolock.wipe_on_repeated_failure;
            state.lock.lock().unwrap().limiter = prism_lock::RateLimiter::new(wipe);
            state::save_settings(state);
            Ok(state::snapshot(state))
        }

        // -- Shield -------------------------------------------------------------
        "shield.configure" => {
            require_settings_unlocked(state, &payload)?;
            let mut settings = state.settings.lock().unwrap();
            if let Some(on) = payload.get("enabled").and_then(Value::as_bool) {
                settings.shield_enabled = on;
            }
            if let Some(on) = payload.get("https_only").and_then(Value::as_bool) {
                settings.https_only = on;
            }
            drop(settings);
            {
                let mut shield = state.shield.lock().unwrap();
                let settings = state.settings.lock().unwrap();
                shield.enabled = settings.shield_enabled;
                shield.https_only = settings.https_only;
            }
            state::save_settings(state);
            Ok(state::snapshot(state))
        }
        "shield.stats" => Ok(json!({ "stats": state.shield.lock().unwrap().stats })),

        // -- settings (search) ------------------------------------------------
        // The default omnibox search engine. Not Settings-Lock sensitive: it
        // is a preference, not a privacy boundary. Keys map to URL prefixes
        // here so the stored value stays a ready-to-format URL.
        "settings.search-engine" => {
            let engine = payload
                .get("engine")
                .and_then(Value::as_str)
                .ok_or("missing engine")?;
            let mut settings = state.settings.lock().unwrap();
            settings.search = match engine {
                "duckduckgo" => "https://duckduckgo.com/?q=",
                "google" => "https://www.google.com/search?q=",
                "bing" => "https://www.bing.com/search?q=",
                other => return Err(format!("unknown search engine {other:?}")),
            }
            .to_string();
            state::save_settings(state);
            Ok(state::snapshot(state))
        }

        // -- pages --------------------------------------------------------------
        "page.title" => {
            let id = payload.get("id").and_then(Value::as_u64);
            let title = payload
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if let Some(id) = id.or(state.model.lock().unwrap().active_id()) {
                state.model.lock().unwrap().set_title(id, title);
                let _ = handle.set_title("main", &format!("{title} — Prism"));
                state::emit_tabs();
            }
            Ok(state::snapshot(state))
        }
        "ui.open-page" => {
            // Settings / shield dashboard / new tab open as tabs of their own.
            let page = payload
                .get("page")
                .and_then(Value::as_str)
                .ok_or("missing page")?;
            let url = format!("prism://localhost/{page}");
            state::open_tab(&url, None, true)?;
            Ok(state::snapshot(state))
        }
        "session.save" => {
            state::save_session_on_exit();
            Ok(json!({ "saved": true }))
        }
        "state.sync" => Ok(state::snapshot(state)),
        _ => Err(format!("unknown command {cmd:?}")),
    }
}

/// The dispatcher as a closure for the page-bridge workers. Takes the
/// `Arc<AppHandle>` (`AppHandle` is not `Clone`).
pub fn dispatcher(
    handle: Arc<AppHandle>,
) -> Arc<dyn Fn(&str, Value) -> Result<Value, String> + Send + Sync> {
    Arc::new(move |cmd, payload| {
        let state = state::global();
        dispatch(cmd, payload, state, &handle)
    })
}

/// First chrome round trip: repack the chrome strip, restore the session
/// (content webviews for saved tabs), show the last active tab.
fn browser_init(state: &Arc<PrismState>, handle: &AppHandle) -> Result<(), String> {
    {
        let mut views = state.views.lock().unwrap();
        if views.chrome.is_none() {
            views.chrome = handle.webview_for_window("main");
        }
    }
    let chrome = state.views.lock().unwrap().chrome.ok_or("no chrome webview")?;
    // The chrome strip: fixed 88 logical px, everything below is content.
    handle
        .set_webview_packing(chrome, false, Some(88))
        .map_err(|error| error.to_string())?;

    let already_restored = !state.views.lock().unwrap().tabs.is_empty();
    if !already_restored {
        let saved: Vec<(u64, String)> = {
            let model = state.model.lock().unwrap();
            model
                .tabs()
                .iter()
                .map(|t| (t.id, t.url.clone()))
                .collect()
        };
        if saved.is_empty() {
            // Fresh profile: one new tab page.
            state::open_tab("", None, true)?;
        } else {
            for (tab_id, url) in saved {
                state::create_tab_webview(state, handle, tab_id, &url)?;
            }
            let active = state.model.lock().unwrap().active_id();
            if let Some(active) = active {
                state::show_tab(state, handle, active)?;
            }
        }
    }
    state::emit_tabs();
    state::diag("browser.init ok");
    Ok(())
}

fn nav_url(
    state: &Arc<PrismState>,
    handle: &AppHandle,
    tab_id: Option<u64>,
    raw_url: &str,
) -> Result<(), String> {
    let id = tab_id.or_else(|| state.model.lock().unwrap().active_id());
    let id = id.ok_or("no tab")?;
    // Omnibox behaviour: bare words become a search, URLs navigate.
    let url = normalize_url(state, raw_url);
    let final_url = state::https_only_url(&url);
    // Shield decides before a single byte moves.
    if !state::decide_navigation(&final_url) {
        return Err(format!("blocked by Prism Shield: {final_url}"));
    }
    let webview = state
        .views
        .lock()
        .unwrap()
        .tabs
        .get(&id)
        .copied()
        .ok_or("no webview for tab")?;
    handle
        .navigate_webview(webview, &final_url)
        .map_err(|error| error.to_string())?;
    state.model.lock().unwrap().commit_url(id, final_url);
    state::emit_tabs();
    Ok(())
}

/// Omnibox normalisation: a scheme or dotted host navigates, everything
/// else goes to the configured search engine (no Google by default).
fn normalize_url(state: &Arc<PrismState>, raw: &str) -> String {
    let raw = raw.trim();
    if raw.is_empty()
        || raw.starts_with("prism://")
        || raw.starts_with("about:")
    {
        return raw.to_string();
    }
    let looks_like_url = raw.contains("://")
        || (raw.contains('.')
            && !raw.contains(' ')
            && raw
                .split('/')
                .next()
                .map(|host| host.split('.').all(|part| !part.is_empty()))
                .unwrap_or(false));
    if looks_like_url && !raw.contains("://") {
        return format!("https://{raw}");
    }
    if looks_like_url {
        return raw.to_string();
    }
    let search = state.settings.lock().unwrap().search.clone();
    format!("{search}{}", urlencoding_lite(raw))
}

/// Minimal percent-encoding for the search query (spaces, &, +, #, %).
fn urlencoding_lite(query: &str) -> String {
    let mut out = String::with_capacity(query.len());
    for byte in query.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Settings (Shield) Lock: with it on, sensitive commands must carry the
/// current PIN inline (`payload.pin`). Changing the lock settings themselves
/// is exactly what it protects (spec §7.7).
fn require_settings_unlocked(state: &Arc<PrismState>, payload: &Value) -> Result<(), String> {
    let settings_lock = state.settings.lock().unwrap().settings_lock;
    if !settings_lock {
        return Ok(());
    }
    let pin = payload.get("pin").and_then(Value::as_str).unwrap_or_default();
    let lock = state.lock.lock().unwrap();
    let ok = lock
        .pin_hash
        .as_ref()
        .map(|hash| hash.verify(pin))
        .unwrap_or(false);
    if ok {
        Ok(())
    } else {
        Err("this setting is locked: unlock with your PIN first".into())
    }
}

fn webview_for(state: &Arc<PrismState>, payload: &Value) -> Result<rattlekit_runtime::WebviewId, String> {
    let id = payload.get("id").and_then(Value::as_u64);
    let tab = id.or_else(|| state.model.lock().unwrap().active_id());
    let tab = tab.ok_or("no tab")?;
    state
        .views
        .lock()
        .unwrap()
        .tabs
        .get(&tab)
        .copied()
        .ok_or_else(|| "no webview for tab".to_string())
}

fn current_url(state: &Arc<PrismState>, tab_id: Option<u64>) -> Result<String, String> {
    let id = tab_id.or_else(|| state.model.lock().unwrap().active_id());
    let id = id.ok_or("no tab")?;
    state
        .model
        .lock()
        .unwrap()
        .tab(id)
        .map(|t| t.url.clone())
        .ok_or_else(|| "no tab".to_string())
}

// AutoLockPolicy is re-exported in the signature surface for documentation.
#[allow(unused)]
fn _policy_shape(_: AutoLockPolicy) {}
