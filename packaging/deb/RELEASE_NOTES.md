One browser. Infinite shapes. Maximum security.

**Phase 0:** Rust host on RattleKit + WebKitGTK (the OS webview — no bundled engine, ~1 MB packaged).

## Highlights

- **Built-in Browser Lock** — one keystroke (Ctrl+Shift+L) locks the session: every window hides, media pauses, the window title blanks. Nothing reloads on unlock.
  - Auto-lock on idle (default 15 min) and on system sleep (logind)
  - PIN unlock — Argon2id hash in the OS keyring, never plaintext
  - Settings (Shield) Lock — sensitive settings need the PIN to change
- **Prism Shield** — tracker/ad navigation blocking with the offline default list (130 hosts), HTTPS-Only mode, live privacy dashboard
- **Tabs** — session restore, pinned tabs, groups; prism:// new tab / shield / settings pages
- **Very light** — no bundled engine: WebKitGTK comes from your distro, and engine security fixes ship with it

## Install (Ubuntu / Debian)

```bash
sudo apt install ./prism-browser_0.1.0_amd64.deb
```

## Honest limits (Phase 0)

- Browser Lock protects the **session**, not the disk — root/physical access defeats it
- Blocking is navigation-level; sub-resource/scriptlet filtering lands in Phase 2
- PIN is the only unlock method so far; master password / system auth arrive in Phase 1
- Single profile, single window; shortcuts work when the chrome strip has focus

## Build from source

Needs `libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, then `cargo build --release -p prism-host`.
