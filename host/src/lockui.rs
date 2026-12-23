// Copyright 2026 The Prism Authors. GPL-3.0-or-later.
//
//! The Browser Lock choreography: engage, unlock, auto-lock and the system
//! observers. Behaviour contract: `docs/BROWSER_LOCK.md`.
//!
//! What "locked" means here, concretely:
//! - every content webview and the chrome strip is hidden (session kept:
//!   tabs, scroll, forms, media position — nothing reloads);
//! - a full-window lock overlay (our own prism://lock page) takes over;
//! - media is paused on every tab (WebKit keeps playing audio when hidden);
//! - the window title is blanked so Alt-Tab and taskbar previews show
//!   nothing about the session.
//!
//! Honest limits: this locks the session, not the disk. A user with root or
//! physical access defeats it. Screenshot prevention is best-effort and
//! desktop-dependent.

use crate::state::{self, PrismState};
use prism_lock::{
    CredentialHash, FailureOutcome, LockReason, LockState, UnlockMethod, validate_pin,
};
use rattlekit::{AppHandle, Manager};
use rattlekit_runtime::WebviewId;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

/// Engages the lock on every Prism window at once (one keystroke, one
/// profile in this build — per-profile locks are Phase 1).
pub fn engage(state: &PrismState, handle: &AppHandle, reason: LockReason) -> Result<(), String> {
    let newly_locked = {
        let mut lock = state.lock.lock().unwrap();
        lock.machine.lock(reason)
    };
    if !newly_locked {
        return Ok(()); // already locked: keep the original reason
    }

    // Pause media on every tab, then hide all content and the chrome.
    let tabs: Vec<WebviewId> = {
        let views = state.views.lock().unwrap();
        views.tabs.values().copied().collect()
    };
    for webview in &tabs {
        pause_media(handle, *webview);
        let _ = handle.set_webview_visible(*webview, false);
    }
    if let Some(chrome) = state.views.lock().unwrap().chrome {
        let _ = handle.set_webview_visible(chrome, false);
    }

    // The lock overlay: created once, full-window, above everything.
    let overlay = state::ensure_lock_webview(state, handle)?;
    handle
        .set_webview_visible(overlay, true)
        .map_err(|error| error.to_string())?;
    handle
        .evaluate_script(
            overlay,
            &format!(
                "window.__PRISM__ && window.__PRISM__.onLock && window.__PRISM__.onLock({})",
                serde_json::to_string(&reason).unwrap_or_default()
            ),
        )
        .map_err(|error| error.to_string())?;

    // Blank the window title: Alt-Tab and taskbar previews learn nothing.
    let _ = handle.set_title("main", "Prism");
    let _ = handle.set_title("main", "");

    state::emit_lock(true, Some(reason));
    Ok(())
}

/// Attempts an unlock. Runs on a page-bridge worker thread: argon2 (~100 ms
/// on low-end hardware) never blocks the UI.
pub fn attempt_unlock(
    state: &Arc<PrismState>,
    handle: &AppHandle,
    method: UnlockMethod,
    credential: &str,
) -> Result<bool, String> {
    // Cooldown gate (10+ failures).
    if let Err(delay) = state.lock.lock().unwrap().limiter.begin_attempt() {
        emit_failure(FailureOutcome::Wait(delay));
        return Err(format!("wait {} ms before trying again", delay.as_millis()));
    }

    let verified = {
        let lock = state.lock.lock().unwrap();
        match method {
            UnlockMethod::Pin => lock
                .pin_hash
                .as_ref()
                .map(|hash| hash.verify(credential))
                .unwrap_or(false),
            // The master-password and system-auth providers are wired end to
            // end but return "not available" in this build — honest limits
            // are part of the spec (docs/BROWSER_LOCK.md §Status).
            UnlockMethod::MasterPassword | UnlockMethod::SystemAuth => {
                return Err("this unlock method is not available in this build yet".into());
            }
        }
    };

    if verified {
        release(state, handle);
        Ok(true)
    } else {
        let outcome = state.lock.lock().unwrap().limiter.record_failure();
        emit_failure(outcome);
        match outcome {
            FailureOutcome::Wipe => {
                // Optional, labelled, off by default. It wipes the *session*
                // (tabs), never profile data like passwords or history.
                let mut model = state.model.lock().unwrap();
                while let Some(tab) = model.tabs().first().map(|t| t.id) {
                    model.close(tab);
                }
                drop(model);
                let _ = engage(state, handle, LockReason::User);
            }
            _ => {}
        }
        Ok(false)
    }
}

/// Releases the lock: back to the exact session. Nothing reloads.
fn release(state: &Arc<PrismState>, handle: &AppHandle) {
    {
        let mut lock = state.lock.lock().unwrap();
        lock.limiter.record_success();
        lock.machine.unlock();
    }
    let views = state.views.lock().unwrap();
    if let Some(overlay) = views.lock {
        let _ = handle.set_webview_visible(overlay, false);
    }
    if let Some(chrome) = views.chrome {
        let _ = handle.set_webview_visible(chrome, true);
    }
    if let Some(showing) = views.showing {
        if let Some(id) = views.tabs.get(&showing) {
            let _ = handle.set_webview_visible(*id, true);
        }
    }
    drop(views);
    let _ = handle.set_title("main", "Prism");
    state::emit_lock(false, None);
}

fn emit_failure(outcome: FailureOutcome) {
    let payload = match outcome {
        FailureOutcome::Retry => json!({ "outcome": "retry" }),
        FailureOutcome::PinDisabled => json!({
            "outcome": "pin-disabled",
            "message": "Too many attempts. Unlock with your master password or system password instead (not available in this build)."
        }),
        FailureOutcome::Wait(delay) => json!({
            "outcome": "wait",
            "seconds": delay.as_secs()
        }),
        FailureOutcome::Wipe => json!({ "outcome": "wipe" }),
    };
    let _ = rattlekit::event::emit_to_frontend("prism:lock-failure", payload);
}

/// Pauses audio/video on a tab. Best effort: some pages play audio through
/// workers; hiding the webview stops rendering either way.
fn pause_media(handle: &AppHandle, webview: WebviewId) {
    let _ = handle.evaluate_script(
        webview,
        "document.querySelectorAll('audio,video').forEach(function(m){try{m.pause()}catch(e){}})",
    );
}

/// Sets (or replaces) the PIN: validated, Argon2id-hashed, stored only in
/// the OS keyring. Replacing requires the current PIN.
pub fn set_pin(state: &Arc<PrismState>, pin: &str, current: Option<&str>) -> Result<(), String> {
    let lock = state.lock.lock().unwrap();
    if lock.pin_hash.is_some() {
        let current = current.ok_or("enter your current PIN to change it")?;
        let ok = lock
            .pin_hash
            .as_ref()
            .map(|hash| hash.verify(current))
            .unwrap_or(false);
        if !ok {
            return Err("current PIN is wrong".into());
        }
    }
    drop(lock);
    validate_pin(pin).map_err(|e| e.to_string())?;
    let hash = CredentialHash::new(pin).map_err(|e| e.to_string())?;
    state::store_keyring_pin_public(&hash)?;
    state.lock.lock().unwrap().pin_hash = Some(hash);
    Ok(())
}

/// Removes the PIN (requires the current PIN).
pub fn clear_pin(state: &Arc<PrismState>, current: &str) -> Result<(), String> {
    let lock = state.lock.lock().unwrap();
    let ok = lock
        .pin_hash
        .as_ref()
        .map(|hash| hash.verify(current))
        .unwrap_or(false);
    if !ok {
        return Err("current PIN is wrong".into());
    }
    drop(lock);
    state::delete_keyring_pin_public()?;
    state.lock.lock().unwrap().pin_hash = None;
    Ok(())
}

/// Idle auto-lock: polls the desktop session's idle time every 10 s against
/// the configured threshold (default 15 min, spec §7.7). Holds the cheap
/// `Manager` clone and resolves the `AppHandle` when it needs one.
pub fn start_autolock_thread(manager: Manager) {
    std::thread::Builder::new()
        .name("prism-autolock".into())
        .spawn(move || loop {
            std::thread::sleep(Duration::from_secs(10));
            let state = state::global();
            let handle = manager.state::<AppHandle>();
            let (locked, threshold) = {
                let lock = state.lock.lock().unwrap();
                let settings = state.settings.lock().unwrap();
                (
                    lock.machine.state() == LockState::Locked,
                    settings.autolock.idle_threshold(),
                )
            };
            if locked || !state.settings.lock().unwrap().autolock.is_idle_lock_enabled() {
                continue;
            }
            if let Some(idle) = session_idle_ms() {
                if idle >= threshold.as_millis() as u64 {
                    let _ = engage(state, &handle, LockReason::Idle);
                }
            }
        })
        .expect("spawn autolock thread");
}

/// Locks on suspend/shutdown via `org.freedesktop.login1` `PrepareForSleep`.
/// Locking the desktop also locks Prism — and Prism never depends on the
/// desktop lock being enabled.
pub fn start_login1_thread(manager: Manager) {
    std::thread::Builder::new()
        .name("prism-login1".into())
        .spawn(move || {
            let Ok(conn) = zbus::blocking::Connection::system() else {
                return; // no systemd logind: auto-lock on sleep is off
            };
            let proxy = match zbus::blocking::Proxy::new(
                &conn,
                "org.freedesktop.login1",
                "/org/freedesktop/login1",
                "org.freedesktop.login1.Manager",
            ) {
                Ok(proxy) => proxy,
                Err(_) => return,
            };
            let Ok(signals) = proxy.receive_signal("PrepareForSleep") else {
                return;
            };
            for signal in signals {
                let Ok(signal) = signal else { continue };
                // args: (b start) — going to sleep. Any parse trouble locks
                // anyway: the safe side of a failed parse is "locked".
                let going_to_sleep = signal
                    .body()
                    .deserialize::<(bool,)>()
                    .map(|(start)| start)
                    .unwrap_or(true);
                if going_to_sleep {
                    let handle = manager.state::<AppHandle>();
                    let _ = engage(state::global(), &handle, LockReason::Sleep);
                }
            }
        })
        .expect("spawn login1 thread");
}

/// Idle milliseconds from the desktop session. GNOME (Mutter) first, then
/// the freedesktop ScreenSaver interface (KDE, others); `None` when neither
/// answers — auto-lock then simply stays off, never wrongly locks.
fn session_idle_ms() -> Option<u64> {
    let conn = zbus::blocking::Connection::session().ok()?;
    // GNOME: org.gnome.Mutter.IdleMonitor.GetIdletime -> t
    if let Ok(proxy) = zbus::blocking::Proxy::new(
        &conn,
        "org.gnome.Mutter.IdleMonitor",
        "/org/gnome/Mutter/IdleMonitor/Core",
        "org.gnome.Mutter.IdleMonitor",
    ) {
        if let Ok(idle) = proxy.call::<_, _, u64>("GetIdletime", &()) {
            return Some(idle);
        }
    }
    // freedesktop: org.freedesktop.ScreenSaver.GetSessionIdleTime -> u
    if let Ok(proxy) = zbus::blocking::Proxy::new(
        &conn,
        "org.freedesktop.ScreenSaver",
        "/org/freedesktop/ScreenSaver",
        "org.freedesktop.ScreenSaver",
    ) {
        if let Ok(idle) = proxy.call::<_, _, u32>("GetSessionIdleTime", &()) {
            return Some(idle as u64);
        }
    }
    None
}
