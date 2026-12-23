# Prism Architecture (Rust + RattleKit)

> Revision 2 — the engine decision changed from "Chromium fork" to
> **Rust + RattleKit + OS webview** (owner decision, 2026-12-23). This file
> replaces the Chromium-based architecture doc; `docs/DECISIONS.md` logs why.

```
┌────────────────────────────────────────────────────────────────┐
│  tao window (one "main" window, GtkBox vertical layout)        │
│  ┌──────────────────────────────────────────────────────────┐  │
│  │ chrome webview  — 88 px strip (ui/index.html, embedded)  │  │
│  │   tabs · toolbar · omnibox · lock button                 │  │
│  ├──────────────────────────────────────────────────────────┤  │
│  │ content webviews — one WebKitGTK webview per tab         │  │
│  │   visible: the active tab; hidden: all others            │  │
│  │   (sessions, scroll, forms, media survive hiding)        │  │
│  ├──────────────────────────────────────────────────────────┤  │
│  │ lock overlay webview — prism://lock, full window,        │  │
│  │   shown while locked; everything else hidden             │  │
│  └──────────────────────────────────────────────────────────┘  │
├────────────────────────────────────────────────────────────────┤
│  HOST (Rust, rattlekit Builder)                                │
│   commands.rs  one dispatcher, two surfaces (chrome, pages)    │
│   state.rs     tab model ⇄ webview map, shield, settings       │
│   lockui.rs    lock choreography, autolock, login1 sleep       │
│   bridge.rs    prism:// page bridge (token-gated, workers)     │
│   pages.rs     prism:// pages, per-webview tokens              │
├────────────────────────────────────────────────────────────────┤
│  PURE CRATES (unit-tested)                                     │
│   prism-lock   Argon2id PIN hashing · rate limiter · machine   │
│   prism-shield blocklist engine · HTTPS upgrades · stats       │
│   prism-tabs   tab model · session JSON                        │
├────────────────────────────────────────────────────────────────┤
│  FRAMEWORK: RattleKit 0.0.1, vendored @ 8445ec0 + 2 patches    │
│  RUNTIME:   wry/tao → WebKitGTK 4.1 (from your distro)         │
└────────────────────────────────────────────────────────────────┘
```

## 1. Window layout trick

wry packs every webview into the window's **vertical GtkBox**. RattleKit
creates the chrome webview (index.html) first; Prism repacks it to a fixed
88 px strip (`set_webview_packing(chrome, expand=false, height=88)`) and
creates content webviews after it — they fill the remaining space. Tab
switching is `set_webview_visible` toggling; the lock screen is "hide
everything, show the overlay". GTK redistributes space on resize. No
compositing tricks, no CEF.

## 2. Two IPC surfaces, one dispatcher

| Surface | Transport | Auth |
|---|---|---|
| Chrome (`ui/index.html`) | RattleKit bridge (`window.rattlekit.invoke`) | capability file (`allow-prism_invoke` — `allow-` + the command name verbatim, underscores included) + page token, dev-origin strictness |
| prism:// pages (newtab, shield, settings, lock) | Prism's own mini-bridge (`window.__PRISM__.invoke`) | per-webview token injected **only** into pages the `prism://` protocol serves; fetched pages never hold it |

Both call the same `commands::dispatch` — one audit point. The page bridge
responds via `evaluate_script` **only when the webview is still on
prism://**, so a page that navigated away mid-request can never receive a
command result into hostile JS.

Web pages (http/https) get **no IPC handler at all** — their webviews are
created without one, so they cannot invoke anything.

## 3. Browser Lock flow

```
Ctrl+Shift+L ─▶ commands::dispatch("lock.now")
                 └▶ lockui::engage()
                      ├─ pause media on every tab (evaluate_script)
                      ├─ hide every content webview + chrome
                      ├─ show prism://lock overlay (full window)
                      ├─ blank window title (Alt-Tab/taskbar safe)
                      └─ LockStateMachine.lock(User)  (prism-lock crate)

PIN entered ─▶ prism://lock page ─▶ token bridge ─▶ worker thread
                 └▶ RateLimiter.begin_attempt()   (cooldown gate)
                 └▶ CredentialHash.verify()       (Argon2id, ~100 ms)
                      ├─ ok: release() — unhide, restore title, reset
                      └─ fail: record_failure() → Retry|PinDisabled|
                               Wait(30 s)|Wipe(optional, off)

idle 15 min ─▶ autolock thread (Mutter/ScreenSaver idle time) ─▶ engage(Idle)
suspend    ─▶ login1 PrepareForSleep (zbus) ─▶ engage(Sleep)
```

PIN hash: Argon2id (19 MiB, t=2) → JSON in the **OS keyring** (Secret
Service) via the `keyring` crate — never in preferences, never plaintext.
`master-password` and `system-auth` providers are plumbed end to end and
honestly report "not available in this build" (Phase 1: polkit/PAM agent).

## 4. Prism Shield flow

Every navigation and window.open goes through `decide_navigation`:
blocklist suffix match (default list embedded, offline-first) → blocked
decisions update the dashboard counters and push `prism:shield` events.
HTTPS-Only rewrites `http://` before load. MVP scope is navigation-level;
sub-resource/scriptlet blocking lands in Phase 2 via WebKitGTK's
`WebKitUserContentFilterStore` (the same content-filter model Safari uses).

## 5. Framework patch series

`framework/` = RattleKit @ `8445ec0a0080503f7c87be750d6b0635c45a603f`
+ `framework/patches/0001` (runtime webview ops) + `0002` (AppHandle
wrappers). `scripts/vendor-check.sh` (and CI) rebuild upstream+patches and
diff against `framework/` — the build uses the patched tree, the patches
remain the single source of truth for what Prism changed upstream.

Why these ops exist: a browser needs what an app shell doesn't —
per-webview packing (chrome strip vs filling content), visibility toggling
(tabs, lock screen), navigation, close, history, zoom, current URL, and a
per-webview navigation policy (the upstream default hands http(s) to the OS
browser — correct for apps, wrong for a browser).

## 6. Data layout

```
~/.local/share/com.prism.Browser/   settings.json · session.json
Secret Service (keyring)            session-pin → Argon2id PHC string
WebKitGTK profile                   WebKit's own data dirs per web context
```

## 7. Known MVP limitations (honest, tracked)

- Shortcuts (Ctrl+T / Ctrl+Shift+L) work when the chrome strip has focus;
  content-webview global accelerators need a RattleKit window-accelerator
  hook (upstream candidate patch 0003).
- `nav.reload` re-navigates the current URL (new history entry), not a true
  WebKit reload; upgrade via `webkit_web_view_reload` in a platform op.
- One profile, one window. Multi-profile, multi-window: Phase 1.
- Blocking is navigation-level only (see §4).
- Master password / system auth unlock: plumbing done, providers Phase 1.
