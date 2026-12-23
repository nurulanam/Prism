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

Download `prism-browser_<version>_amd64.deb` from the assets below, then:

```bash
sudo apt install ./prism-browser_<version>_amd64.deb
```

## Troubleshooting

- **Blank window (0.1.0/0.1.1)?** 0.1.2 fixes the root cause (the app-shell
  webview could never become visible). If 0.1.0 stayed blank, also remove
  the profile 0.1.0 installed:
  `sudo rm -f /etc/apparmor.d/opt.prism-browser.prism && sudo apparmor_parser -R /etc/apparmor.d/opt.prism-browser.prism`
- **Diagnostics:** run `prism` from a terminal; look for `[prism]` lines.
- Package name: `prism-browser` (was `prism-host` in 0.1.0); the command is `prism`.

## Honest limits (Phase 0)

- Browser Lock protects the **session**, not the disk — root/physical access defeats it
- Blocking is navigation-level; sub-resource/scriptlet filtering lands in Phase 2
- PIN is the only unlock method so far; master password / system auth arrive in Phase 1
- Single profile, single window; shortcuts work when the chrome strip has focus

## Uninstall

```bash
sudo apt purge -y prism-browser   # 0.1.0 was packaged as `prism-host`
sudo apparmor_parser -R /etc/apparmor.d/opt.prism-browser.prism 2>/dev/null || true
rm -rf ~/.local/share/com.prism.Browser ~/.cache/com.prism.Browser   # optional
```

**Upgrading from 0.1.0:** purge it first — 0.1.1 owns the same paths, so
installing over it fails with a dpkg file conflict.

## Build from source

Needs `libwebkit2gtk-4.1-dev`, `libgtk-3-dev`, then `cargo build --release -p prism-host`.
